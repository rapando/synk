//! Blocking file operations of a transfer. Callers run them on tokio's blocking pool
//! (`spawn_blocking`); nothing here holds more than one leaf in memory.

use std::collections::HashSet;
use std::fs::File;
use std::io::{self, Read};
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, Ordering};

use synk_proto::Hash;
use synk_proto::chunking::{CV_LEN, IndexSet, LeafLayout};

use crate::names::{PART_SUFFIX, unique_name};
use crate::store::ManifestRead;
use crate::tree::{TreeBuilder, leaf_cv, root_from_manifest, verify_manifest};

/// Modification time as seconds and nanoseconds since the Unix epoch.
pub(crate) type Mtime = (i64, u32);

/// A byte budget for partial-file writes: the file layer's stand-in for a full disk in
/// tests. Writes fail with `StorageFull` once the budget is used up, exactly as the
/// operating system reports a full volume.
#[derive(Debug)]
pub(crate) struct WriteQuota(AtomicI64);

impl WriteQuota {
    /// A quota of `bytes`.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn new(bytes: u64) -> Self {
        Self(AtomicI64::new(i64::try_from(bytes).unwrap_or(i64::MAX)))
    }

    /// Adds `bytes` of free space.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn add(&self, bytes: u64) {
        self.0
            .fetch_add(i64::try_from(bytes).unwrap_or(i64::MAX), Ordering::SeqCst);
    }

    /// Bytes left in the budget.
    pub(crate) fn remaining(&self) -> u64 {
        u64::try_from(self.0.load(Ordering::SeqCst)).unwrap_or(0)
    }

    fn take(&self, bytes: usize) -> io::Result<()> {
        let n = i64::try_from(bytes).unwrap_or(i64::MAX);
        if self.0.fetch_sub(n, Ordering::SeqCst) < n {
            self.0.fetch_add(n, Ordering::SeqCst);
            return Err(io::Error::from(io::ErrorKind::StorageFull));
        }
        Ok(())
    }
}

fn mtime_of(meta: &std::fs::Metadata) -> Option<Mtime> {
    let nanos = u32::try_from(meta.mtime_nsec()).ok()?;
    Some((meta.mtime(), nanos))
}

/// Size and modification time of a regular file.
pub(crate) fn source_meta(path: &Path) -> io::Result<(u64, Option<Mtime>)> {
    let meta = std::fs::metadata(path)?;
    if !meta.is_file() {
        return Err(io::Error::new(io::ErrorKind::NotFound, "not a file"));
    }
    Ok((meta.len(), mtime_of(&meta)))
}

/// A hashed source file.
#[derive(Debug)]
pub(crate) struct HashedFile {
    /// Leaf layout (size, leaf size).
    pub layout: LeafLayout,
    /// `BLAKE3(file)`.
    pub root: Hash,
    /// Leaf CVs (empty for files of at most one leaf).
    pub manifest: Vec<u8>,
    /// Modification time, Unix seconds.
    pub modified_at: Option<i64>,
    /// Modification time with nanoseconds, for the change check after a restart.
    pub mtime: Option<Mtime>,
}

fn tree_error(e: crate::tree::TreeError) -> io::Error {
    io::Error::other(e.to_string())
}

/// Reads `path` once, leaf by leaf, building root and manifest.
pub(crate) fn hash_file(path: &Path, leaf_log2: u8) -> io::Result<HashedFile> {
    let mut file = File::open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a file"));
    }
    let layout = LeafLayout::new(meta.len(), leaf_log2)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e.to_string()))?;
    let mut builder = TreeBuilder::new(layout);
    let mut buf = vec![0u8; layout.leaf_size() as usize];
    for i in 0..layout.leaf_count() {
        let len = layout.leaf_len(i).unwrap_or(0) as usize;
        file.read_exact(&mut buf[..len])?;
        builder.push_leaf(&buf[..len]).map_err(tree_error)?;
    }
    let (root, manifest) = builder.finish().map_err(tree_error)?;
    let modified_at = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .and_then(|d| i64::try_from(d.as_secs()).ok());
    Ok(HashedFile {
        layout,
        root,
        manifest,
        modified_at,
        mtime: mtime_of(&meta),
    })
}

/// Reads leaf `index` into `buf` (resized to the leaf length).
pub(crate) fn read_leaf(
    file: &File,
    layout: &LeafLayout,
    index: u64,
    buf: &mut Vec<u8>,
) -> io::Result<()> {
    let range = layout
        .leaf_range(index)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "leaf out of range"))?;
    buf.resize((range.end - range.start) as usize, 0);
    file.read_exact_at(buf, range.start)
}

/// Writes leaf data at its offset.
pub(crate) fn write_at(
    file: &File,
    offset: u64,
    data: &[u8],
    quota: Option<&WriteQuota>,
) -> io::Result<()> {
    if let Some(q) = quota {
        q.take(data.len())?;
    }
    file.write_all_at(data, offset)
}

/// Checks one leaf against the file's manifest (or, for a single-leaf file, its root).
/// `manifest` must already be verified against `root`.
pub(crate) fn leaf_matches(
    layout: &LeafLayout,
    index: u64,
    data: &[u8],
    manifest: Option<&dyn ManifestRead>,
    root: &Hash,
) -> io::Result<bool> {
    if layout.leaf_count() == 1 {
        if index != 0 || data.len() as u64 != layout.size() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "leaf out of range",
            ));
        }
        return Ok(blake3::hash(data).as_bytes() == root.as_bytes());
    }
    let manifest = manifest
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no manifest for the file"))?;
    let expected = manifest.cv(index)?;
    Ok(leaf_cv(layout, index, data).map_err(tree_error)?.as_bytes() == &expected)
}

/// Reads a stored manifest completely and checks it against the root. `false` when it
/// is short, unreadable, or does not hash to `root`.
pub(crate) fn stored_manifest_ok(
    layout: &LeafLayout,
    manifest: &dyn ManifestRead,
    root: &Hash,
) -> bool {
    let mut cvs = Vec::new();
    manifest.read(0, layout.leaf_count(), &mut cvs).is_ok()
        && cvs.len() as u64 == layout.leaf_count() * CV_LEN
        && verify_manifest(layout, &cvs, root).is_ok()
}

/// Re-hashes a complete partial file from disk, leaf by leaf (PROTOCOL §5 "whole file
/// is checked against the root before rename"). Returns the leaves that do not match
/// their manifest CV (empty = the file hashes to `root`).
///
/// Each leaf is hashed once: its CV is compared with the manifest and the same CVs,
/// all computed from the bytes on disk, are merged into the root that is compared
/// with `root`.
pub(crate) fn check_part(
    path: &Path,
    layout: &LeafLayout,
    manifest: Option<&dyn ManifestRead>,
    root: &Hash,
) -> io::Result<Vec<u64>> {
    let file = File::open(path)?;
    if file.metadata()?.len() != layout.size() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "partial file has the wrong size",
        ));
    }
    let n = layout.leaf_count();
    let mut buf = Vec::with_capacity(layout.leaf_size() as usize);
    let mut bad = Vec::new();
    let disk_root = if n < 2 {
        // No manifest: the file (empty or one leaf) is its own root.
        if n == 1 {
            read_leaf(&file, layout, 0, &mut buf)?;
        }
        let disk_root = Hash(*blake3::hash(&buf).as_bytes());
        if n == 1 && disk_root != *root {
            bad.push(0);
        }
        disk_root
    } else {
        let manifest = manifest.ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "no manifest for the file")
        })?;
        let mut cvs = Vec::with_capacity(layout.manifest_len() as usize);
        for i in 0..n {
            read_leaf(&file, layout, i, &mut buf)?;
            let cv = leaf_cv(layout, i, &buf).map_err(tree_error)?;
            if cv.as_bytes() != &manifest.cv(i)? {
                bad.push(i);
            }
            cvs.extend_from_slice(cv.as_bytes());
        }
        root_from_manifest(layout, &cvs).map_err(tree_error)?
    };
    if disk_root == *root {
        return Ok(Vec::new());
    }
    if bad.is_empty() {
        // Cannot happen with a manifest verified against `root`; refuse to save anyway.
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "whole-file hash mismatch",
        ));
    }
    Ok(bad)
}

/// Reads the given leaves of a partial file and returns those that verify. Used after a
/// restart for leaves that were requested but never recorded as verified: a leaf that
/// cannot be read or does not match is simply not in the result.
pub(crate) fn verified_on_disk(
    path: &Path,
    layout: &LeafLayout,
    manifest: Option<&dyn ManifestRead>,
    root: &Hash,
    leaves: &IndexSet,
) -> io::Result<IndexSet> {
    let mut good = IndexSet::new();
    if leaves.is_empty() {
        return Ok(good);
    }
    let file = File::open(path)?;
    let mut buf = Vec::with_capacity(layout.leaf_size() as usize);
    for range in leaves.ranges() {
        for i in range.start..range.end.min(layout.leaf_count()) {
            if read_leaf(&file, layout, i, &mut buf).is_ok()
                && leaf_matches(layout, i, &buf, manifest, root)?
            {
                good.insert(i);
            }
        }
    }
    Ok(good)
}

/// True when the file at `path` has exactly `layout.size()` bytes hashing to `root`.
pub(crate) fn file_matches(path: &Path, layout: &LeafLayout, root: &Hash) -> io::Result<bool> {
    let mut file = File::open(path)?;
    if file.metadata()?.len() != layout.size() {
        return Ok(false);
    }
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; layout.leaf_size() as usize];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize().as_bytes() == root.as_bytes())
}

/// Path of the partial file for `name` in `dir`.
pub(crate) fn part_path(dir: &Path, name: &str) -> PathBuf {
    dir.join(format!("{name}{PART_SUFFIX}"))
}

/// Creates the partial file for `name`, failing if it already exists, sized to `size`.
pub(crate) fn create_part(dir: &Path, name: &str, size: u64) -> io::Result<()> {
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(part_path(dir, name))?;
    file.set_len(size)
}

/// Makes the data of a partial file durable.
pub(crate) fn sync_part(dir: &Path, name: &str) -> io::Result<()> {
    File::open(part_path(dir, name))?.sync_all()
}

/// Makes the data of a partial file durable if the file still exists (it may have been
/// saved under its final name, which syncs it first).
pub(crate) fn sync_part_if_present(dir: &Path, name: &str) -> io::Result<()> {
    match sync_part(dir, name) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

/// The final name to try for the partial file of `name`: `name` itself unless a file
/// took it meanwhile, then `name (n).ext`. Names in `taken` (lower case) are skipped.
pub(crate) fn final_candidate(dir: &Path, name: &str, taken: &HashSet<String>) -> String {
    if !taken.contains(&name.to_lowercase()) && !dir.join(name).exists() {
        return name.to_string();
    }
    let mut taken = taken.clone();
    taken.insert(name.to_lowercase());
    unique_name(dir, name, &taken)
}

/// Moves the partial file of `name` to `target` without ever replacing an existing
/// file. `Ok(false)` when `target` exists (the caller picks another name). The caller
/// syncs the partial file before and the directory after.
pub(crate) fn move_part(dir: &Path, name: &str, target: &str) -> io::Result<bool> {
    let part = part_path(dir, name);
    let target = dir.join(target);
    // A hard link fails if the target exists, so this never overwrites.
    match std::fs::hard_link(&part, &target) {
        Ok(()) => {
            std::fs::remove_file(&part)?;
            Ok(true)
        }
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(false),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Err(e),
        Err(_) => {
            // File systems without hard links (FAT/exFAT): check, then rename.
            if target.exists() {
                return Ok(false);
            }
            std::fs::rename(&part, &target)?;
            Ok(true)
        }
    }
}

/// True when both paths exist and name the same file (same device and inode): the
/// partial file was linked to its final name but not yet unlinked.
pub(crate) fn same_file(a: &Path, b: &Path) -> bool {
    match (std::fs::metadata(a), std::fs::metadata(b)) {
        (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
        _ => false,
    }
}

/// Directory fsync so creations, links, and removals in it are durable. File systems
/// that cannot sync a directory are tolerated.
pub(crate) fn sync_dir(dir: &Path) -> io::Result<()> {
    match File::open(dir)?.sync_all() {
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::InvalidInput | io::ErrorKind::Unsupported
            ) =>
        {
            Ok(())
        }
        other => other,
    }
}

/// Removes a partial file; a missing file is fine.
pub(crate) fn remove_part(dir: &Path, name: &str) -> io::Result<()> {
    match std::fs::remove_file(part_path(dir, name)) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Bytes available to this user on the file system holding `dir`.
pub(crate) fn available_space(dir: &Path) -> io::Result<u64> {
    let s = rustix::fs::statvfs(dir).map_err(io::Error::from)?;
    Ok(s.f_bavail.saturating_mul(s.f_frsize))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let n = u64::from_be_bytes(crate::identity::random_bytes().expect("rng"));
        let dir = std::env::temp_dir().join(format!("synk-files-{tag}-{n:x}"));
        std::fs::create_dir_all(&dir).expect("dir");
        dir
    }

    #[test]
    fn check_part_finds_the_bad_leaf() {
        let dir = temp_dir("check");
        let data: Vec<u8> = (0..5 * 1024 + 3).map(|i| (i * 7 % 251) as u8).collect();
        let src = dir.join("src");
        std::fs::write(&src, &data).expect("write");
        let h = hash_file(&src, 10).expect("hash");
        assert_eq!(h.root.as_bytes(), blake3::hash(&data).as_bytes());
        let cv = crate::tree::leaf_cv(&h.layout, 1, &data[1024..2048]).expect("cv");
        assert_eq!(cv.as_bytes(), &h.manifest[32..64]);

        create_part(&dir, "x", data.len() as u64).expect("part");
        let part = part_path(&dir, "x");
        let f = std::fs::OpenOptions::new()
            .write(true)
            .open(&part)
            .expect("open");
        write_at(&f, 0, &data, None).expect("write");
        let store = crate::store::MemoryStore::new();
        let id = synk_proto::ids::TransferId([1; 16]);
        crate::store::TransferStore::save_manifest(&store, id, 0, &h.manifest).expect("save");
        let manifest = crate::store::TransferStore::manifest(&store, id, 0)
            .expect("load")
            .expect("present");
        assert!(stored_manifest_ok(&h.layout, manifest.as_ref(), &h.root));
        assert!(!stored_manifest_ok(
            &h.layout,
            manifest.as_ref(),
            &Hash([0; 32])
        ));
        let m = Some(manifest.as_ref());
        assert_eq!(
            check_part(&part, &h.layout, m, &h.root).expect("check"),
            Vec::<u64>::new()
        );
        assert!(file_matches(&part, &h.layout, &h.root).expect("hash"));
        write_at(&f, 2048 + 5, &[0xff], None).expect("corrupt");
        assert_eq!(
            check_part(&part, &h.layout, m, &h.root).expect("check"),
            vec![2]
        );
        assert!(!file_matches(&part, &h.layout, &h.root).expect("hash"));
        // Only the leaves asked about are read; the corrupt one is not in the result.
        let mut ask = IndexSet::new();
        ask.insert_range(1..4);
        let good = verified_on_disk(&part, &h.layout, m, &h.root, &ask).expect("recheck");
        assert_eq!(good.ranges(), &[1..2, 3..4]);
        std::fs::remove_dir_all(&dir).expect("cleanup");
    }

    #[test]
    fn finalize_never_overwrites() {
        let dir = temp_dir("final");
        std::fs::write(dir.join("a.txt"), b"existing").expect("write");
        create_part(&dir, "a.txt", 3).expect("part");
        sync_part(&dir, "a.txt").expect("sync");
        // The plain name is taken: moving there is refused, the next candidate works.
        assert!(!move_part(&dir, "a.txt", "a.txt").expect("refused"));
        let candidate = final_candidate(&dir, "a.txt", &HashSet::new());
        assert_eq!(candidate, "a (1).txt");
        assert!(move_part(&dir, "a.txt", &candidate).expect("moved"));
        sync_dir(&dir).expect("sync dir");
        assert_eq!(std::fs::read(dir.join("a.txt")).expect("read"), b"existing");
        assert!(dir.join("a (1).txt").exists());
        assert!(!part_path(&dir, "a.txt").exists());
        sync_part_if_present(&dir, "a.txt").expect("missing part is fine");
        // A free name is its own candidate, unless another file of the batch took it.
        create_part(&dir, "c", 1).expect("part");
        assert_eq!(final_candidate(&dir, "c", &HashSet::new()), "c");
        let taken: HashSet<String> = ["c".to_string()].into_iter().collect();
        assert_eq!(final_candidate(&dir, "c", &taken), "c (1)");
        // Linked but not yet unlinked: both names are the same file.
        std::fs::hard_link(part_path(&dir, "c"), dir.join("c")).expect("link");
        assert!(same_file(&part_path(&dir, "c"), &dir.join("c")));
        assert!(!same_file(&part_path(&dir, "c"), &dir.join("a.txt")));
        remove_part(&dir, "c").expect("remove");
        assert!(create_part(&dir, "b", 1).is_ok());
        assert!(
            create_part(&dir, "b", 1).is_err(),
            "create_new refuses an existing part"
        );
        remove_part(&dir, "b").expect("remove");
        remove_part(&dir, "b").expect("missing is fine");
        assert!(available_space(&dir).expect("statvfs") > 0);
        std::fs::remove_dir_all(&dir).expect("cleanup");
    }

    #[test]
    fn quota_refuses_writes_like_a_full_disk() {
        let dir = temp_dir("quota");
        create_part(&dir, "q", 10).expect("part");
        let f = std::fs::OpenOptions::new()
            .write(true)
            .open(part_path(&dir, "q"))
            .expect("open");
        let quota = WriteQuota::new(6);
        write_at(&f, 0, b"1234", Some(&quota)).expect("fits");
        let full = write_at(&f, 4, b"5678", Some(&quota)).expect_err("over quota");
        assert_eq!(full.kind(), io::ErrorKind::StorageFull);
        quota.add(2);
        write_at(&f, 4, b"5678", Some(&quota)).expect("fits after freeing");
        std::fs::remove_dir_all(&dir).expect("cleanup");
    }
}
