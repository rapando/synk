//! Object storage for held files (PROTOCOL §7.3; synk-server skill "Hold store rules").
//!
//! The hold store keeps ciphertext only. [`HoldStorage`] is the small interface the
//! handlers and the sweeper use; it has two implementations:
//!
//! - [`S3Storage`]: any S3-compatible service (target: Vultr Object Storage), through
//!   the Apache Arrow `object_store` crate with a custom endpoint and path-style
//!   addressing (configurable);
//! - [`FsStorage`]: a local directory, for development and tests.
//!
//! Keys are `<prefix>/<hold id, 32 hex digits>/header` and `…/s<segment index>`: nothing
//! identifying (no names, no device keys, no transfer ids). Uploads arrive as a stream
//! of exactly the declared length ([`HoldStorage::put_stream`], checked by
//! [`exact_len`]): the filesystem backend writes it through a small buffer to a
//! temporary file, the S3 backend keeps the received pieces as they are (no
//! concatenated copy) for one atomic `PUT`. A failed, short, long, or dropped upload
//! leaves no object. Downloads are streamed (a ranged read never loads more than the
//! range, in small pieces).

use std::fmt;
use std::future::Future;
use std::io;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;

use anyhow::{Context, Result};
use bytes::Bytes;
use futures_util::{Stream, StreamExt, TryStreamExt};
use object_store::aws::{AmazonS3, AmazonS3Builder};
use object_store::path::Path as ObjectPath;
use object_store::{GetOptions, GetRange, ObjectStore, ObjectStoreExt, PutPayload};
use synk_proto::ids::HoldId;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

/// A boxed `Send` future (the trait is used as `dyn HoldStorage`).
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;
/// A streamed object body.
pub type ByteStream = Pin<Box<dyn Stream<Item = io::Result<Bytes>> + Send>>;

/// One object of a hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ObjectName {
    /// The `HeldHeaderEnvelope`.
    Header,
    /// Segment (server "chunk") `n`.
    Segment(u64),
}

impl ObjectName {
    fn file_name(self) -> String {
        match self {
            Self::Header => "header".to_owned(),
            Self::Segment(i) => format!("s{i}"),
        }
    }

    fn parse(name: &str) -> Option<Self> {
        if name == "header" {
            return Some(Self::Header);
        }
        let digits = name.strip_prefix('s')?;
        // Canonical decimal only, so every object has exactly one name.
        if digits.is_empty() || (digits.len() > 1 && digits.starts_with('0')) {
            return None;
        }
        digits.parse().ok().map(Self::Segment)
    }
}

/// `<hold id hex>/<name>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ObjectKey {
    /// The hold.
    pub hold: HoldId,
    /// Which object.
    pub name: ObjectName,
}

impl ObjectKey {
    /// The header of `hold`.
    pub fn header(hold: HoldId) -> Self {
        Self {
            hold,
            name: ObjectName::Header,
        }
    }

    /// Segment `index` of `hold`.
    pub fn segment(hold: HoldId, index: u64) -> Self {
        Self {
            hold,
            name: ObjectName::Segment(index),
        }
    }
}

fn hold_dir(hold: &HoldId) -> String {
    let mut s = String::with_capacity(32);
    for b in hold.as_bytes() {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

/// A storage failure. Messages carry no secrets (object keys are random ids).
#[derive(Debug, thiserror::Error)]
pub enum StorageError {
    /// The object does not exist.
    #[error("object not found")]
    NotFound,
    /// No storage backend was configured for this server instance.
    #[error("hold storage is not configured")]
    Unconfigured,
    /// The backend failed.
    #[error("storage backend: {0}")]
    Backend(String),
    /// The upload body failed to arrive or had the wrong length (`InvalidData`);
    /// nothing was stored.
    #[error("upload body: {0}")]
    Body(io::Error),
}

impl StorageError {
    /// A [`StorageError::Body`] for a body of the wrong length.
    fn wrong_length(expected: u64) -> io::Error {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("body must be exactly {expected} bytes"),
        )
    }
}

/// Passes `body` through, failing it with `InvalidData` as soon as it has carried more
/// than `len` bytes (the excess is never yielded and nothing more is read), or at its
/// end when it carried fewer. Once it has failed it ends.
pub fn exact_len(body: ByteStream, len: u64) -> ByteStream {
    Box::pin(futures_util::stream::try_unfold(
        (Some(body), 0u64),
        move |(body, seen)| async move {
            let Some(mut body) = body else {
                return Ok(None);
            };
            match body.next().await {
                Some(Ok(piece)) => {
                    let seen = seen.saturating_add(piece.len() as u64);
                    if seen > len {
                        return Err(StorageError::wrong_length(len));
                    }
                    Ok(Some((piece, (Some(body), seen))))
                }
                Some(Err(e)) => Err(e),
                None if seen == len => Ok(None),
                None => Err(StorageError::wrong_length(len)),
            }
        },
    ))
}

/// Reads all of `body` (through [`exact_len`]) and drops it, for a repeat upload of an
/// object that is already stored.
pub async fn drain_exact(body: ByteStream, len: u64) -> Result<(), StorageError> {
    let mut body = exact_len(body, len);
    while let Some(piece) = body.next().await {
        piece.map_err(StorageError::Body)?;
    }
    Ok(())
}

impl From<io::Error> for StorageError {
    fn from(e: io::Error) -> Self {
        if e.kind() == io::ErrorKind::NotFound {
            Self::NotFound
        } else {
            Self::Backend(e.to_string())
        }
    }
}

impl From<object_store::Error> for StorageError {
    fn from(e: object_store::Error) -> Self {
        match e {
            object_store::Error::NotFound { .. } => Self::NotFound,
            other => Self::Backend(other.to_string()),
        }
    }
}

/// Where held ciphertext lives. Every method is idempotent: `put` replaces, `delete_hold`
/// of a hold with no objects succeeds.
pub trait HoldStorage: Send + Sync + fmt::Debug + 'static {
    /// Stores `data` under `key`, replacing any previous object. When this returns `Ok`
    /// the object is durable and readable.
    fn put(&self, key: ObjectKey, data: Bytes) -> BoxFuture<'_, Result<(), StorageError>>;

    /// Stores `body`, which must carry exactly `len` bytes, under `key`, replacing any
    /// previous object. A body error or a wrong length fails with
    /// [`StorageError::Body`]; on any failure, or if the future is dropped, the previous
    /// object (if any) is unchanged and no partial object is ever readable.
    ///
    /// The default collects the body (one buffer of `len` bytes) and calls [`put`];
    /// the built-in backends override it.
    ///
    /// [`put`]: HoldStorage::put
    fn put_stream(
        &self,
        key: ObjectKey,
        len: u64,
        body: ByteStream,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async move {
            let cap = usize::try_from(len)
                .map_err(|_| StorageError::Body(StorageError::wrong_length(len)))?;
            let mut buf = bytes::BytesMut::with_capacity(cap);
            let mut body = exact_len(body, len);
            while let Some(piece) = body.next().await {
                buf.extend_from_slice(&piece.map_err(StorageError::Body)?);
            }
            self.put(key, buf.freeze()).await
        })
    }

    /// Streams the object, or `range` of it (which the caller has checked lies inside the
    /// object).
    fn get(
        &self,
        key: ObjectKey,
        range: Option<Range<u64>>,
    ) -> BoxFuture<'_, Result<ByteStream, StorageError>>;

    /// The objects stored for `hold`, sorted.
    fn list(&self, hold: HoldId) -> BoxFuture<'_, Result<Vec<ObjectName>, StorageError>>;

    /// Deletes every object of `hold`; returns how many were found.
    fn delete_hold(&self, hold: HoldId) -> BoxFuture<'_, Result<u64, StorageError>>;
}

/// Stand-in for a server built without storage ([`crate::AppState::new`]): every call
/// fails with [`StorageError::Unconfigured`] (the hold endpoints answer 503).
#[derive(Debug, Clone, Copy, Default)]
pub struct Unconfigured;

impl HoldStorage for Unconfigured {
    fn put(&self, _: ObjectKey, _: Bytes) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async { Err(StorageError::Unconfigured) })
    }
    fn put_stream(
        &self,
        _: ObjectKey,
        _: u64,
        _: ByteStream,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async { Err(StorageError::Unconfigured) })
    }
    fn get(
        &self,
        _: ObjectKey,
        _: Option<Range<u64>>,
    ) -> BoxFuture<'_, Result<ByteStream, StorageError>> {
        Box::pin(async { Err(StorageError::Unconfigured) })
    }
    fn list(&self, _: HoldId) -> BoxFuture<'_, Result<Vec<ObjectName>, StorageError>> {
        Box::pin(async { Err(StorageError::Unconfigured) })
    }
    fn delete_hold(&self, _: HoldId) -> BoxFuture<'_, Result<u64, StorageError>> {
        Box::pin(async { Err(StorageError::Unconfigured) })
    }
}

// --- configuration ---

/// A secret string whose `Debug` is redacted.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(pub String);

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

/// S3-compatible storage settings (`SYNK_S3_*`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct S3Config {
    /// Endpoint URL, e.g. `https://ewr1.vultrobjects.com`.
    pub endpoint: String,
    /// Region name used for signing (any value the provider accepts).
    pub region: String,
    /// Bucket.
    pub bucket: String,
    /// Access key id.
    pub access_key_id: Secret,
    /// Secret access key.
    pub secret_access_key: Secret,
    /// Path-style addressing (`https://endpoint/bucket/key`) instead of virtual-hosted.
    pub path_style: bool,
    /// Allow a plain `http://` endpoint (local test servers only).
    pub allow_http: bool,
    /// Key prefix inside the bucket.
    pub prefix: String,
}

/// Which backend (`SYNK_HOLD_STORAGE`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StorageConfig {
    /// `fs`: a local directory (`SYNK_HOLD_FS_ROOT`).
    Filesystem {
        /// Root directory.
        root: PathBuf,
    },
    /// `s3`: an S3-compatible service.
    S3(S3Config),
}

/// Builds the configured backend. Makes no network call.
pub fn from_config(config: &StorageConfig) -> Result<Arc<dyn HoldStorage>> {
    Ok(match config {
        StorageConfig::Filesystem { root } => Arc::new(FsStorage::new(root)),
        StorageConfig::S3(s3) => Arc::new(S3Storage::new(s3)?),
    })
}

// --- local filesystem ---

/// Objects as files under `root/<prefix>/<hold>/<name>`. Writes go to a temporary file
/// that is synced and renamed, so a reader never sees a partial object.
#[derive(Debug, Clone)]
pub struct FsStorage {
    root: PathBuf,
}

/// Read size for streamed downloads.
const READ_CHUNK: usize = 64 * 1024;

/// Write buffer for streamed uploads (batches the body's small pieces into fewer
/// writes; the most an upload holds in memory on the filesystem backend).
const WRITE_BUFFER: usize = 256 * 1024;

/// A temporary upload file, removed when dropped unless [`TempFile::keep`] was called
/// (covers errors and a cancelled upload future alike).
struct TempFile {
    path: Option<PathBuf>,
}

impl TempFile {
    fn keep(mut self) {
        self.path = None;
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            // Synchronous: this may run while the runtime is dropping the future.
            let _ = std::fs::remove_file(path);
        }
    }
}

impl FsStorage {
    /// A store rooted at `root` (created on first write).
    pub fn new(root: impl AsRef<Path>) -> Self {
        Self {
            root: root.as_ref().join("holds"),
        }
    }

    fn dir(&self, hold: &HoldId) -> PathBuf {
        self.root.join(hold_dir(hold))
    }

    fn path(&self, key: &ObjectKey) -> PathBuf {
        self.dir(&key.hold).join(key.name.file_name())
    }

    async fn put_file(&self, key: ObjectKey, data: Bytes) -> Result<(), StorageError> {
        let len = data.len() as u64;
        let body: ByteStream = Box::pin(futures_util::stream::once(async move { Ok(data) }));
        self.put_file_stream(key, len, body).await
    }

    /// Writes `body` to a temporary file in the hold's directory (never a valid object
    /// name, see [`ObjectName::parse`]), syncs it, and renames it into place only once
    /// exactly `len` bytes have arrived.
    async fn put_file_stream(
        &self,
        key: ObjectKey,
        len: u64,
        body: ByteStream,
    ) -> Result<(), StorageError> {
        let dir = self.dir(&key.hold);
        tokio::fs::create_dir_all(&dir).await?;
        let suffix = crate::crypto::random::<8>()
            .map_err(|e| StorageError::Backend(e.to_string()))?
            .iter()
            .fold(String::new(), |s, b| s + &format!("{b:02x}"));
        let tmp_path = dir.join(format!(".{}.{suffix}.tmp", key.name.file_name()));
        let file = tokio::fs::File::create(&tmp_path).await?;
        let tmp = TempFile {
            path: Some(tmp_path.clone()),
        };
        let mut out = tokio::io::BufWriter::with_capacity(WRITE_BUFFER, file);
        let mut body = exact_len(body, len);
        while let Some(piece) = body.next().await {
            out.write_all(&piece.map_err(StorageError::Body)?).await?;
        }
        out.flush().await?;
        let file = out.into_inner();
        file.sync_all().await?;
        drop(file);
        tokio::fs::rename(&tmp_path, self.path(&key)).await?;
        tmp.keep();
        // Make the rename durable.
        tokio::fs::File::open(&dir).await?.sync_all().await?;
        Ok(())
    }

    async fn get_file(
        &self,
        key: ObjectKey,
        range: Option<Range<u64>>,
    ) -> Result<ByteStream, StorageError> {
        let mut f = tokio::fs::File::open(self.path(&key)).await?;
        let len = f.metadata().await?.len();
        let range = range.unwrap_or(0..len);
        if range.start > range.end || range.end > len {
            return Err(StorageError::Backend("range outside the object".into()));
        }
        f.seek(io::SeekFrom::Start(range.start)).await?;
        let remaining = range.end - range.start;
        let stream = futures_util::stream::try_unfold((f, remaining), |(mut f, left)| async move {
            if left == 0 {
                return Ok(None);
            }
            let want = usize::try_from(left).unwrap_or(READ_CHUNK).min(READ_CHUNK);
            let mut buf = vec![0u8; want];
            let n = f.read(&mut buf).await?;
            if n == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "object shorter than expected",
                ));
            }
            buf.truncate(n);
            Ok(Some((Bytes::from(buf), (f, left - n as u64))))
        });
        Ok(Box::pin(stream))
    }

    async fn list_dir(&self, hold: HoldId) -> Result<Vec<ObjectName>, StorageError> {
        let mut out = Vec::new();
        let mut rd = match tokio::fs::read_dir(self.dir(&hold)).await {
            Ok(rd) => rd,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(out),
            Err(e) => return Err(e.into()),
        };
        while let Some(entry) = rd.next_entry().await? {
            if let Some(name) = entry.file_name().to_str().and_then(ObjectName::parse) {
                out.push(name);
            }
        }
        out.sort();
        Ok(out)
    }

    async fn delete_dir(&self, hold: HoldId) -> Result<u64, StorageError> {
        let found = self.list_dir(hold).await?.len() as u64;
        match tokio::fs::remove_dir_all(self.dir(&hold)).await {
            Ok(()) => Ok(found),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(found),
            Err(e) => Err(e.into()),
        }
    }
}

impl HoldStorage for FsStorage {
    fn put(&self, key: ObjectKey, data: Bytes) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(self.put_file(key, data))
    }
    fn put_stream(
        &self,
        key: ObjectKey,
        len: u64,
        body: ByteStream,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(self.put_file_stream(key, len, body))
    }
    fn get(
        &self,
        key: ObjectKey,
        range: Option<Range<u64>>,
    ) -> BoxFuture<'_, Result<ByteStream, StorageError>> {
        Box::pin(self.get_file(key, range))
    }
    fn list(&self, hold: HoldId) -> BoxFuture<'_, Result<Vec<ObjectName>, StorageError>> {
        Box::pin(self.list_dir(hold))
    }
    fn delete_hold(&self, hold: HoldId) -> BoxFuture<'_, Result<u64, StorageError>> {
        Box::pin(self.delete_dir(hold))
    }
}

// --- S3-compatible ---

/// An S3-compatible bucket through `object_store` (SigV4, retries with backoff).
#[derive(Debug)]
pub struct S3Storage {
    store: AmazonS3,
    prefix: String,
}

impl S3Storage {
    /// Builds the client (no network call). Credentials come from `config` only, never
    /// from the process environment or instance metadata.
    pub fn new(config: &S3Config) -> Result<Self> {
        // reqwest is built without a bundled TLS provider; use ring, like the rest of
        // the workspace. A provider installed earlier wins.
        let _ = rustls::crypto::ring::default_provider().install_default();
        let store = AmazonS3Builder::new()
            .with_endpoint(&config.endpoint)
            .with_region(&config.region)
            .with_bucket_name(&config.bucket)
            .with_access_key_id(&config.access_key_id.0)
            .with_secret_access_key(&config.secret_access_key.0)
            .with_virtual_hosted_style_request(!config.path_style)
            .with_allow_http(config.allow_http)
            .build()
            // The builder's message names the missing or bad setting, never a value.
            .context("configuring S3 hold storage")?;
        Ok(Self {
            store,
            prefix: config.prefix.trim_matches('/').to_owned(),
        })
    }

    fn hold_path(&self, hold: &HoldId) -> ObjectPath {
        let dir = hold_dir(hold);
        if self.prefix.is_empty() {
            ObjectPath::from(dir)
        } else {
            ObjectPath::from(format!("{}/{dir}", self.prefix))
        }
    }

    fn path(&self, key: &ObjectKey) -> ObjectPath {
        self.hold_path(&key.hold).join(key.name.file_name())
    }

    async fn put_object(&self, key: ObjectKey, data: Bytes) -> Result<(), StorageError> {
        self.store
            .put(&self.path(&key), PutPayload::from_bytes(data))
            .await?;
        Ok(())
    }

    /// A single `PUT` needs the whole signed body up front (multipart parts are at
    /// least 5 MiB, larger than a segment), so the pieces are kept as received, without
    /// concatenating them, and sent once exactly `len` bytes have arrived. The `PUT` is
    /// atomic: a failed or dropped upload stores nothing.
    async fn put_object_stream(
        &self,
        key: ObjectKey,
        len: u64,
        body: ByteStream,
    ) -> Result<(), StorageError> {
        let pieces: Vec<Bytes> = exact_len(body, len)
            .try_collect()
            .await
            .map_err(StorageError::Body)?;
        self.store
            .put(&self.path(&key), pieces.into_iter().collect::<PutPayload>())
            .await?;
        Ok(())
    }

    async fn get_object(
        &self,
        key: ObjectKey,
        range: Option<Range<u64>>,
    ) -> Result<ByteStream, StorageError> {
        let opts = GetOptions {
            range: range.map(GetRange::Bounded),
            ..GetOptions::default()
        };
        let result = self.store.get_opts(&self.path(&key), opts).await?;
        Ok(Box::pin(result.into_stream().map_err(io::Error::other)))
    }

    async fn list_objects(&self, hold: HoldId) -> Result<Vec<ObjectName>, StorageError> {
        let prefix = self.hold_path(&hold);
        let metas: Vec<_> = self.store.list(Some(&prefix)).try_collect().await?;
        let mut out: Vec<ObjectName> = metas
            .iter()
            .filter_map(|m| m.location.filename().and_then(ObjectName::parse))
            .collect();
        out.sort();
        Ok(out)
    }

    async fn delete_objects(&self, hold: HoldId) -> Result<u64, StorageError> {
        let prefix = self.hold_path(&hold);
        let paths: Vec<ObjectPath> = self
            .store
            .list(Some(&prefix))
            .map_ok(|m| m.location)
            .try_collect()
            .await?;
        let found = paths.len() as u64;
        if found == 0 {
            return Ok(0);
        }
        let input = futures_util::stream::iter(paths.into_iter().map(Ok)).boxed();
        let mut results = self.store.delete_stream(input);
        while let Some(r) = results.next().await {
            match r {
                Ok(_) | Err(object_store::Error::NotFound { .. }) => {}
                Err(e) => return Err(e.into()),
            }
        }
        Ok(found)
    }
}

impl HoldStorage for S3Storage {
    fn put(&self, key: ObjectKey, data: Bytes) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(self.put_object(key, data))
    }
    fn put_stream(
        &self,
        key: ObjectKey,
        len: u64,
        body: ByteStream,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(self.put_object_stream(key, len, body))
    }
    fn get(
        &self,
        key: ObjectKey,
        range: Option<Range<u64>>,
    ) -> BoxFuture<'_, Result<ByteStream, StorageError>> {
        Box::pin(self.get_object(key, range))
    }
    fn list(&self, hold: HoldId) -> BoxFuture<'_, Result<Vec<ObjectName>, StorageError>> {
        Box::pin(self.list_objects(hold))
    }
    fn delete_hold(&self, hold: HoldId) -> BoxFuture<'_, Result<u64, StorageError>> {
        Box::pin(self.delete_objects(hold))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn object_names_round_trip_and_are_canonical() {
        for n in [
            ObjectName::Header,
            ObjectName::Segment(0),
            ObjectName::Segment(1192),
        ] {
            assert_eq!(ObjectName::parse(&n.file_name()), Some(n));
        }
        for bad in ["s", "s01", "s-1", "x1", ".s1.ab.tmp", "header.tmp", "s1x"] {
            assert_eq!(ObjectName::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn keys_hold_only_the_id_and_index() {
        let id = HoldId([0xab; 16]);
        assert_eq!(hold_dir(&id), "ab".repeat(16));
        let s3 = S3Storage::new(&S3Config {
            endpoint: "http://127.0.0.1:9".into(),
            region: "us-east-1".into(),
            bucket: "b".into(),
            access_key_id: Secret("k".into()),
            secret_access_key: Secret("s".into()),
            path_style: true,
            allow_http: true,
            prefix: "/holds/".into(),
        })
        .expect("builds without network");
        assert_eq!(
            s3.path(&ObjectKey::segment(id, 7)).as_ref(),
            format!("holds/{}/s7", "ab".repeat(16))
        );
    }

    fn pieces(parts: Vec<&'static [u8]>) -> ByteStream {
        Box::pin(futures_util::stream::iter(
            parts.into_iter().map(|p| Ok(Bytes::from_static(p))),
        ))
    }

    /// A fresh filesystem store and its root (removed by the caller).
    fn temp_store() -> (FsStorage, PathBuf) {
        let suffix = crate::crypto::random::<8>()
            .expect("rng")
            .iter()
            .fold(String::new(), |s, b| s + &format!("{b:02x}"));
        let root = std::env::temp_dir().join(format!("synk-storage-test-{suffix}"));
        (FsStorage::new(&root), root)
    }

    /// Every entry in the hold's directory, temporary files included.
    fn dir_entries(store: &FsStorage, hold: &HoldId) -> Vec<String> {
        match std::fs::read_dir(store.dir(hold)) {
            Ok(rd) => {
                let mut v: Vec<String> = rd
                    .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
                    .collect();
                v.sort();
                v
            }
            Err(_) => Vec::new(),
        }
    }

    async fn read(store: &FsStorage, key: ObjectKey) -> Vec<u8> {
        let s = store.get(key, None).await.expect("get");
        let v: Vec<Bytes> = s.try_collect().await.expect("read");
        v.concat()
    }

    #[tokio::test]
    async fn exact_len_passes_the_exact_size_and_fails_short_or_long_bodies() {
        let ok: Vec<Bytes> = exact_len(pieces(vec![b"ab", b"cd"]), 4)
            .try_collect()
            .await
            .expect("exact");
        assert_eq!(ok.concat(), b"abcd");

        let short: io::Result<Vec<Bytes>> =
            exact_len(pieces(vec![b"ab", b"c"]), 4).try_collect().await;
        assert_eq!(short.expect_err("short").kind(), io::ErrorKind::InvalidData);

        // Fails on the piece that crosses the limit; later pieces are never read.
        let read_after = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = read_after.clone();
        let body: ByteStream = Box::pin(
            futures_util::stream::iter(vec![
                Ok(Bytes::from_static(b"abc")),
                Ok(Bytes::from_static(b"de")),
            ])
            .chain(futures_util::stream::once(async move {
                flag.store(true, std::sync::atomic::Ordering::SeqCst);
                Ok(Bytes::from_static(b"f"))
            })),
        );
        let mut s = exact_len(body, 4);
        assert_eq!(s.next().await.expect("item").expect("ok"), &b"abc"[..]);
        let e = s.next().await.expect("item").expect_err("fails");
        assert_eq!(e.kind(), io::ErrorKind::InvalidData);
        assert!(s.next().await.is_none(), "ends after failing");
        assert!(!read_after.load(std::sync::atomic::Ordering::SeqCst));

        // A body error passes through as is.
        let broken: ByteStream = Box::pin(futures_util::stream::iter(vec![
            Ok(Bytes::from_static(b"ab")),
            Err(io::Error::other("reset")),
        ]));
        let e = drain_exact(broken, 4).await.expect_err("fails");
        assert!(matches!(e, StorageError::Body(ref e) if e.kind() == io::ErrorKind::Other));
    }

    #[tokio::test]
    async fn fs_put_stream_stores_exact_bodies_and_nothing_on_failure() {
        let (store, root) = temp_store();
        let hold = HoldId([7; 16]);
        let key = ObjectKey::segment(hold, 0);

        // Exact size: stored and readable.
        store
            .put_stream(key, 5, pieces(vec![b"he", b"llo"]))
            .await
            .expect("exact");
        assert_eq!(read(&store, key).await, b"hello");

        // Short and long bodies fail with Body(InvalidData), leave the stored object as
        // it was, and leave no temporary file.
        for body in [pieces(vec![b"wor"]), pieces(vec![b"wor", b"ld!"])] {
            let e = store.put_stream(key, 5, body).await.expect_err("fails");
            assert!(
                matches!(e, StorageError::Body(ref e) if e.kind() == io::ErrorKind::InvalidData),
                "{e}"
            );
            assert_eq!(read(&store, key).await, b"hello");
            assert_eq!(dir_entries(&store, &hold), vec!["s0".to_owned()]);
        }

        // A short body for a new object stores nothing at all.
        let other = ObjectKey::segment(hold, 1);
        assert!(
            store
                .put_stream(other, 5, pieces(vec![b"ab"]))
                .await
                .is_err()
        );
        assert!(matches!(
            store.get(other, None).await,
            Err(StorageError::NotFound)
        ));
        assert_eq!(
            store.list(hold).await.expect("list"),
            vec![ObjectName::Segment(0)]
        );
        assert_eq!(dir_entries(&store, &hold), vec!["s0".to_owned()]);

        assert!(matches!(
            Unconfigured.put_stream(other, 1, pieces(vec![b"a"])).await,
            Err(StorageError::Unconfigured)
        ));

        // The trait's default (collecting) `put_stream` applies the same checks.
        #[derive(Debug)]
        struct PutOnly(FsStorage);
        impl HoldStorage for PutOnly {
            fn put(&self, key: ObjectKey, data: Bytes) -> BoxFuture<'_, Result<(), StorageError>> {
                self.0.put(key, data)
            }
            fn get(
                &self,
                key: ObjectKey,
                range: Option<Range<u64>>,
            ) -> BoxFuture<'_, Result<ByteStream, StorageError>> {
                self.0.get(key, range)
            }
            fn list(&self, hold: HoldId) -> BoxFuture<'_, Result<Vec<ObjectName>, StorageError>> {
                self.0.list(hold)
            }
            fn delete_hold(&self, hold: HoldId) -> BoxFuture<'_, Result<u64, StorageError>> {
                self.0.delete_hold(hold)
            }
        }
        let wrapped = PutOnly(store.clone());
        assert!(matches!(
            wrapped.put_stream(other, 5, pieces(vec![b"ab"])).await,
            Err(StorageError::Body(_))
        ));
        assert!(matches!(
            wrapped
                .put_stream(other, 2, pieces(vec![b"ab", b"c"]))
                .await,
            Err(StorageError::Body(_))
        ));
        assert!(matches!(
            store.get(other, None).await,
            Err(StorageError::NotFound)
        ));
        wrapped
            .put_stream(other, 3, pieces(vec![b"ab", b"c"]))
            .await
            .expect("default exact");
        assert_eq!(read(&store, other).await, b"abc");
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn fs_aborted_upload_leaves_nothing() {
        let (store, root) = temp_store();
        let store = Arc::new(store);
        let hold = HoldId([9; 16]);
        let key = ObjectKey::segment(hold, 3);
        // Half the body arrives, then the client goes silent; the upload is dropped
        // (as when the connection closes and the handler future is cancelled).
        let (got_first, first) = tokio::sync::oneshot::channel::<()>();
        let mut got_first = Some(got_first);
        let body: ByteStream = Box::pin(
            futures_util::stream::iter(vec![Ok(Bytes::from(vec![1u8; 300 * 1024]))]).chain(
                futures_util::stream::poll_fn(move |_| {
                    if let Some(tx) = got_first.take() {
                        let _ = tx.send(());
                    }
                    std::task::Poll::Pending
                }),
            ),
        );
        let task = {
            let store = store.clone();
            tokio::spawn(async move { store.put_stream(key, 600 * 1024, body).await })
        };
        first.await.expect("first half written");
        // The temporary file exists while the upload is in flight...
        assert_eq!(dir_entries(&store, &hold).len(), 1);
        assert!(store.list(hold).await.expect("list").is_empty());
        task.abort();
        assert!(task.await.expect_err("fails").is_cancelled());
        // ...and is gone once it is dropped; no object was stored.
        assert!(dir_entries(&store, &hold).is_empty());
        assert!(matches!(
            store.get(key, None).await,
            Err(StorageError::NotFound)
        ));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn secrets_are_redacted() {
        assert_eq!(format!("{:?}", Secret("hunter2".into())), "<redacted>");
    }
}
