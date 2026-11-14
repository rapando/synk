//! `id`, `recv`, `send`, and `transfers`: direct transfers between two `synk-cli`
//! processes.
//!
//! Identity (`--identity PATH`): the engine's key store (`synk_core::KeyStore`) in a
//! directory (0700, files 0600; task 22 replaced the earlier JSON identity file): a
//! software P-256 device key, the Ed25519 transport key, and the X25519 hold key. A key
//! store registered with a server (server mode's `<state-dir>/keys`) uses the server's
//! certificate, so the relay admits it; otherwise the device key signs a certificate
//! (generation 1) at every start. Peers verify it against the device key pinned from
//! the card.
//!
//! Card (JSON): `{"device_key": …, "addr": PeerAddr}` — what the server's contact list
//! and presence will provide later (tasks 7–8). A process writes its card with
//! `--card-out` at every start (its address changes with each start) and reads the
//! other side's card again before every dial, so either side finds the other after a
//! restart.
//!
//! With `--state-dir DIR` transfers are durable (`docs/PROTOCOL.md` §6): `recv` and
//! `send` started again with the same directory continue what was interrupted, from
//! the last verified leaf. Without it nothing survives the process.

use std::collections::{HashMap, HashSet};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use data_encoding::BASE64URL_NOPAD;
use serde::{Deserialize, Serialize};
use synk_core::keystore::DEVICE_KEY_ITEM;
use synk_core::store::{FaultHook, OutgoingStatus, WriteStep};
use synk_core::{
    AddressBook, ContactPolicy, DeviceSigner, Direction, Engine, EngineConfig, FileSecretStore,
    FileStore, KeyStore, KeyStoreError, LocalIdentity, MemoryStore, SecretStore,
    SoftwareDeviceSigner, StoredTransfer, TransferEvent, TransferObserver, TransferState,
    TransferStore,
};
use synk_proto::api::PeerAddr;
use synk_proto::chunking::LeafLayout;
use synk_proto::identity::{DeviceKey, TransportKey};
use synk_proto::ids::TransferId;

/// Test hook: `SYNK_TEST_CRASH_STATE_WRITE=<step>:<n>` aborts the process at that step
/// of the n-th write of a `state.cbor` (steps: `temp-written`, `temp-synced`,
/// `renamed`, `dir-synced`). Used by the kill-during-state-write tests.
const CRASH_ENV: &str = "SYNK_TEST_CRASH_STATE_WRITE";

/// How long `recv` and `send` wait at the end for the last acknowledgement.
const FINAL_ACK_WAIT: Duration = Duration::from_secs(5);

/// Runs a transfer command and returns the process exit code.
pub fn main(args: &[String]) -> i32 {
    let result = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(anyhow::Error::from)
        .and_then(|rt| rt.block_on(run(args)));
    match result {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("Error: {e:#}");
            1
        }
    }
}

/// Options shared by `recv` and `send`.
struct Common {
    identity: PathBuf,
    relay: Option<String>,
    state_dir: Option<PathBuf>,
    card_out: Option<String>,
    checkpoint: Option<Duration>,
    /// `--tuning key=value,...` (repeatable).
    tuning: Vec<String>,
}

fn take_common(rest: &mut Vec<String>) -> Result<Common> {
    Ok(Common {
        identity: PathBuf::from(take(rest, "--identity")?.context("--identity FILE is required")?),
        relay: take(rest, "--relay")?,
        state_dir: take(rest, "--state-dir")?.map(PathBuf::from),
        card_out: take(rest, "--card-out")?,
        checkpoint: take(rest, "--checkpoint-ms")?
            .map(|v| {
                v.parse::<u64>()
                    .context("--checkpoint-ms takes milliseconds")
            })
            .transpose()?
            .map(Duration::from_millis),
        tuning: std::iter::from_fn(|| take(rest, "--tuning").transpose()).collect::<Result<_>>()?,
    })
}

async fn run(args: &[String]) -> Result<()> {
    let Some((cmd, rest)) = args.split_first() else {
        bail!("no command");
    };
    let mut rest = rest.to_vec();
    match cmd.as_str() {
        "id" => {
            let identity = PathBuf::from(
                take(&mut rest, "--identity")?.context("--identity FILE is required")?,
            );
            let card = take(&mut rest, "--card")?;
            no_more(&rest)?;
            id(&identity, card.as_deref()).await
        }
        "recv" => {
            let common = take_common(&mut rest)?;
            let from = take(&mut rest, "--from")?.context("--from CARD is required")?;
            let out = take(&mut rest, "--out")?.unwrap_or_else(|| "synk-received".into());
            let keep = take_switch(&mut rest, "--keep");
            no_more(&rest)?;
            recv(common, PathBuf::from(from), PathBuf::from(out), keep).await
        }
        "send" => {
            let common = take_common(&mut rest)?;
            let to = take(&mut rest, "--to")?.context("--to CARD is required")?;
            let note = take(&mut rest, "--note")?;
            let serve_log = take(&mut rest, "--serve-log")?.map(PathBuf::from);
            let serve_delay = take(&mut rest, "--serve-delay-us")?
                .map(|v| {
                    v.parse::<u64>()
                        .context("--serve-delay-us takes microseconds")
                })
                .transpose()?
                .map(Duration::from_micros);
            if rest.iter().any(|a| a.starts_with("--")) {
                bail!("unknown option in {rest:?}\n{}", crate::USAGE);
            }
            if rest.is_empty() && common.state_dir.is_none() {
                bail!("give the files to send\n{}", crate::USAGE);
            }
            let files = rest.iter().map(PathBuf::from).collect();
            let serve = ServeOptions {
                log: serve_log,
                delay: serve_delay,
            };
            send(common, PathBuf::from(to), files, note, serve).await
        }
        "transfers" => {
            let dir = take(&mut rest, "--state-dir")?.context("--state-dir DIR is required")?;
            no_more(&rest)?;
            transfers(Path::new(&dir))
        }
        _ => bail!("{}", crate::USAGE),
    }
}

/// What a contact needs to know about a device.
#[derive(Debug, Serialize, Deserialize)]
struct Card {
    device_key: DeviceKey,
    addr: PeerAddr,
}

struct Identity {
    signer: SoftwareDeviceSigner,
    keys: KeyStore,
}

impl Identity {
    fn load_or_create(path: &Path) -> Result<Self> {
        if path.is_file() {
            bail!(
                "{} is a file: --identity is now a key-store directory (synk-cli id \
                 --identity DIR, or a server-mode <state-dir>/keys)",
                path.display()
            );
        }
        let secrets: Arc<dyn SecretStore> = Arc::new(FileSecretStore::open(path)?);
        let created = secrets.read(DEVICE_KEY_ITEM)?.is_none();
        let signer = SoftwareDeviceSigner::load_or_create(secrets.as_ref())?;
        let shared: Arc<dyn DeviceSigner> =
            Arc::new(SoftwareDeviceSigner::from_pkcs8(signer.pkcs8())?);
        let keys = KeyStore::open(secrets, shared)?;
        if created {
            eprintln!("created identity {}", path.display());
        }
        Ok(Self { signer, keys })
    }

    fn local(&self) -> Result<LocalIdentity> {
        match self.keys.identity() {
            Ok(id) => Ok(id),
            Err(KeyStoreError::NotRegistered) => Ok(self.keys.offline_identity(&self.signer)?),
            Err(e) => Err(e.into()),
        }
    }

    /// Card without addresses (the receiver only needs the keys of a sender).
    fn card(&self) -> Result<Card> {
        Ok(Card {
            device_key: self.keys.device_key(),
            addr: PeerAddr {
                transport_key: self.local()?.cert().transport_key,
                relay_url: None,
                direct_addrs: Vec::new(),
            },
        })
    }
}

/// Writes atomically, so a process polling for the file never reads half of it.
fn write_card(path: &str, card: &Card) -> Result<()> {
    let tmp = format!("{path}.tmp.{}", std::process::id());
    std::fs::write(&tmp, serde_json::to_string_pretty(card)?)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

fn read_card(path: &Path) -> Result<Card> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("reading card {}", path.display()))?;
    serde_json::from_str(&text).with_context(|| format!("card {}", path.display()))
}

/// The one contact of a CLI process, read from its card file. The keys are pinned when
/// the process starts; the address is read again at every look-up, which is how a
/// restarted peer (new port) is found: the card file plays the part of presence.
#[derive(Debug)]
struct CardDirectory {
    path: PathBuf,
    device: DeviceKey,
    transport: TransportKey,
    last: Mutex<PeerAddr>,
}

impl CardDirectory {
    fn new(path: &Path) -> Result<Self> {
        let card = read_card(path)?;
        Ok(Self {
            path: path.to_path_buf(),
            device: card.device_key,
            transport: card.addr.transport_key,
            last: Mutex::new(card.addr),
        })
    }
}

impl ContactPolicy for CardDirectory {
    fn pinned_device(&self, transport: &TransportKey) -> Option<DeviceKey> {
        (self.transport == *transport).then_some(self.device)
    }
}

impl AddressBook for CardDirectory {
    fn lookup(&self, device: &DeviceKey) -> Option<PeerAddr> {
        if *device != self.device {
            return None;
        }
        let mut last = self.last.lock().unwrap_or_else(|e| e.into_inner());
        // Only an address for the pinned keys is taken over.
        if let Ok(card) = read_card(&self.path)
            && card.device_key == self.device
            && card.addr.transport_key == self.transport
        {
            *last = card.addr;
        }
        // A card without addresses (keys only) cannot be dialled.
        (last.relay_url.is_some() || !last.direct_addrs.is_empty()).then(|| last.clone())
    }
}

async fn id(identity: &Path, card: Option<&str>) -> Result<()> {
    let id = Identity::load_or_create(identity)?;
    let c = id.card()?;
    println!(
        "device key {}",
        BASE64URL_NOPAD.encode(c.device_key.as_bytes())
    );
    println!(
        "transport key {}",
        BASE64URL_NOPAD.encode(c.addr.transport_key.as_bytes())
    );
    if let Some(path) = card {
        write_card(path, &c)?;
        println!("card {path}");
    }
    Ok(())
}

/// The store of a CLI process: durable with `--state-dir`, in memory without.
enum Store {
    Memory(Arc<MemoryStore>),
    File(Arc<FileStore>),
}

impl Store {
    fn open(state_dir: Option<&Path>) -> Result<Self> {
        match state_dir {
            None => Ok(Store::Memory(Arc::new(MemoryStore::new()))),
            Some(dir) => {
                let mut store = FileStore::open(dir)?;
                if let Some(hook) = crash_hook()? {
                    store = store.with_fault_hook(hook);
                }
                Ok(Store::File(Arc::new(store)))
            }
        }
    }

    fn engine_store(&self) -> Arc<dyn TransferStore> {
        match self {
            Store::Memory(s) => s.clone(),
            Store::File(s) => s.clone(),
        }
    }

    /// Transfers with anything recorded.
    fn ids(&self) -> Vec<TransferId> {
        match self {
            Store::Memory(s) => s.transfer_ids(),
            Store::File(s) => s.transfer_ids(),
        }
    }

    /// Waits a little for the store to empty (the last acknowledgement to arrive).
    async fn drain(&self) {
        let deadline = Instant::now() + FINAL_ACK_WAIT;
        while !self.ids().is_empty() && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}

/// The fault hook requested with [`CRASH_ENV`], if any.
fn crash_hook() -> Result<Option<FaultHook>> {
    let Ok(spec) = std::env::var(CRASH_ENV) else {
        return Ok(None);
    };
    let (step, nth) = spec
        .split_once(':')
        .with_context(|| format!("{CRASH_ENV} is <step>:<n>"))?;
    let step = match step {
        "temp-written" => WriteStep::TempWritten,
        "temp-synced" => WriteStep::TempSynced,
        "renamed" => WriteStep::Renamed,
        "dir-synced" => WriteStep::DirSynced,
        other => bail!("{CRASH_ENV}: unknown step {other:?}"),
    };
    let nth: usize = nth
        .parse()
        .with_context(|| format!("{CRASH_ENV}: bad count"))?;
    let writes = AtomicUsize::new(0);
    Ok(Some(Arc::new(move |path: &Path, at: WriteStep| {
        if path.file_name().is_some_and(|n| n == "state.cbor") {
            if at == WriteStep::TempWritten {
                writes.fetch_add(1, Ordering::SeqCst);
            }
            if at == step && writes.load(Ordering::SeqCst) == nth {
                eprintln!("{CRASH_ENV}: aborting at {at:?} of state write {nth}");
                std::process::abort();
            }
        }
        Ok(())
    })))
}

/// Measurement options of `send`.
struct ServeOptions {
    /// Append one line per leaf handed to the network: `<transfer> <file> <leaf> <bytes>`.
    log: Option<PathBuf>,
    /// Sleep this long per leaf (a crude bandwidth limit for tests).
    delay: Option<Duration>,
}

/// Writes the serve log. Each line is one `write` on a file opened for appending, so
/// what was logged before a `SIGKILL` is in the file.
#[derive(Debug)]
struct ServeLog {
    file: Option<Mutex<std::fs::File>>,
    delay: Option<Duration>,
}

impl TransferObserver for ServeLog {
    fn leaf_served(&self, id: TransferId, file_index: u32, leaf: u64, bytes: u64) {
        if let Some(file) = &self.file {
            let line = format!("{} {file_index} {leaf} {bytes}\n", hex(id.as_bytes()));
            let mut file = file.lock().unwrap_or_else(|e| e.into_inner());
            // A measurement: failing to log must not disturb the transfer.
            let _ = file.write_all(line.as_bytes());
        }
        if let Some(delay) = self.delay {
            std::thread::sleep(delay);
        }
    }
}

async fn start(
    common: &Common,
    contact_card: &Path,
    save_dir: PathBuf,
    serve: Option<ServeOptions>,
) -> Result<(Engine, synk_core::EventReceiver, Store, DeviceKey)> {
    let id = Identity::load_or_create(&common.identity)?;
    let directory = Arc::new(CardDirectory::new(contact_card)?);
    let peer = directory.device;
    let store = Store::open(common.state_dir.as_deref())?;
    let mut cfg = EngineConfig::new(id.local()?, directory, save_dir);
    cfg.store = store.engine_store();
    cfg.relay_url = common.relay.clone();
    if let Some(interval) = common.checkpoint {
        cfg.checkpoint.interval = interval;
    }
    for pairs in &common.tuning {
        cfg.tuning.apply(pairs).context("--tuning")?;
    }
    if let Some(serve) = serve
        && (serve.log.is_some() || serve.delay.is_some())
    {
        let file = match &serve.log {
            Some(path) => Some(Mutex::new(
                std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(path)
                    .with_context(|| format!("opening {}", path.display()))?,
            )),
            None => None,
        };
        cfg.observer = Some(Arc::new(ServeLog {
            file,
            delay: serve.delay,
        }));
    }
    let (engine, events) = Engine::start(cfg).await?;
    if let Some(path) = &common.card_out {
        let card = Card {
            device_key: engine.device_key(),
            addr: engine.addr(),
        };
        write_card(path, &card)?;
    }
    Ok((engine, events, store, peer))
}

async fn recv(common: Common, from: PathBuf, out: PathBuf, keep: bool) -> Result<()> {
    let (engine, mut events, store, _) = start(&common, &from, out.clone(), None).await?;
    println!("listening: {}", serde_json::to_string(&engine.addr())?);
    println!("saving to {}", out.display());
    let mut printer = Printer::default();
    while let Some(ev) = events.recv().await {
        let ended = printer.print(&ev);
        if ended && !keep {
            break;
        }
    }
    // Let the sender's `DeliveredAck` arrive (it clears the receiver's record). With a
    // state directory an acknowledgement that is still missing is asked for again at
    // the next start.
    store.drain().await;
    engine.shutdown().await;
    printer.result()
}

async fn send(
    common: Common,
    to: PathBuf,
    files: Vec<PathBuf>,
    note: Option<String>,
    serve: ServeOptions,
) -> Result<()> {
    // What an earlier run with this state directory left unfinished.
    let pending: Vec<(TransferId, Vec<PathBuf>)> = match &common.state_dir {
        Some(dir) => FileStore::open(dir)?
            .snapshot()?
            .into_iter()
            .filter_map(|t| match t {
                StoredTransfer::Outgoing { id, record, state }
                    if state.as_ref().is_none_or(|s| s.cancel.is_none()) =>
                {
                    let sources = record
                        .sources
                        .iter()
                        .filter_map(|s| s.reference.path.clone())
                        .collect();
                    Some((id, sources))
                }
                // Stopped while hashing: the engine hashes it again and offers it.
                StoredTransfer::Preparing { id, intent } => {
                    let sources = intent
                        .sources
                        .iter()
                        .filter_map(|s| s.path.clone())
                        .collect();
                    Some((id, sources))
                }
                _ => None,
            })
            .collect(),
        None => Vec::new(),
    };
    let tmp = std::env::temp_dir().join("synk-cli-unused-save-dir");
    let (engine, mut events, store, peer) = start(&common, &to, tmp, Some(serve)).await?;
    let mut waiting: HashSet<TransferId> = pending.iter().map(|(id, _)| *id).collect();
    // The same files as an unfinished send: that send is continued, not started again.
    let wanted: Vec<PathBuf> = files.iter().map(|f| absolute(f)).collect();
    let resumed = pending
        .iter()
        .find(|(_, sources)| !wanted.is_empty() && *sources == wanted);
    match resumed {
        Some((id, _)) => println!("[{}] continuing the unfinished send", short(id)),
        None if !files.is_empty() => {
            let id = engine.send(peer, wanted, note).await?;
            waiting.insert(id);
        }
        None if waiting.is_empty() => {
            engine.shutdown().await;
            bail!("nothing to send and nothing unfinished in the state directory");
        }
        None => {}
    }
    let mut printer = Printer::default();
    while !waiting.is_empty() {
        let Some(ev) = events.recv().await else {
            break;
        };
        if printer.print(&ev) {
            waiting.remove(&ev.id());
        }
    }
    // Give the final `DeliveredAck` a moment to leave before closing the connection,
    // and a cancellation the chance to be confirmed.
    tokio::time::sleep(Duration::from_millis(300)).await;
    store.drain().await;
    engine.shutdown().await;
    printer.result()
}

/// The path as the engine records it: absolute, so a restart from another directory
/// finds the same file.
fn absolute(path: &Path) -> PathBuf {
    std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Lists what a state directory holds, without changing it.
pub(crate) fn transfers(dir: &Path) -> Result<()> {
    if !dir.is_dir() {
        bail!("{} is not a directory", dir.display());
    }
    let stored = FileStore::open(dir)?.snapshot()?;
    if stored.is_empty() {
        println!("no transfers");
        return Ok(());
    }
    for transfer in stored {
        match transfer {
            StoredTransfer::Outgoing { id, record, state } => {
                let total: u64 = record.offer.files.iter().map(|f| f.size).sum();
                let (done, status) = match &state {
                    None => (0, "offered".to_string()),
                    Some(s) => {
                        let done = record
                            .offer
                            .files
                            .iter()
                            .zip(&s.files)
                            .map(|(f, fs)| {
                                if fs.delivered {
                                    f.size
                                } else {
                                    verified_bytes(f.size, f.leaf_log2, &fs.verified)
                                }
                            })
                            .sum();
                        let status = if s.cancel.is_some() {
                            "cancelled, peer not told yet".to_string()
                        } else if s.paused {
                            "paused".to_string()
                        } else if let Some(held) = held_status(&record.offer.files, &s.files) {
                            held
                        } else {
                            match s.status {
                                OutgoingStatus::Offered => "offered",
                                OutgoingStatus::Accepted => "sending",
                                OutgoingStatus::Deferred => "deferred by the receiver",
                                OutgoingStatus::Delivered => "delivered",
                            }
                            .to_string()
                        };
                        (done, status)
                    }
                };
                println!(
                    "{} send    {:>3} file(s) {:>10.1}/{:.1} MiB  {status}  to {:?}",
                    hex(id.as_bytes()),
                    record.offer.files.len(),
                    mib(done),
                    mib(total),
                    record.peer
                );
            }
            StoredTransfer::Incoming { id, record, state } => {
                let total: u64 = record.offer.files.iter().map(|f| f.size).sum();
                let done: u64 = match &state {
                    None => 0,
                    Some(s) => record
                        .offer
                        .files
                        .iter()
                        .zip(&s.files)
                        .map(|(f, fs)| {
                            if fs.saved.is_some() {
                                f.size
                            } else {
                                verified_bytes(f.size, f.leaf_log2, &fs.verified)
                            }
                        })
                        .sum(),
                };
                let status = match &state {
                    Some(s) if s.cancel.is_some() => "cancelled, peer not told yet",
                    Some(s) if s.paused => "paused",
                    Some(s) if s.files.iter().all(|f| f.saved.is_some()) => {
                        "saved, sender not told yet"
                    }
                    _ if !record.accepted() => "deferred",
                    _ => "receiving",
                };
                println!(
                    "{} receive {:>3} file(s) {:>10.1}/{:.1} MiB  {status}  from {:?}  into {}",
                    hex(id.as_bytes()),
                    record.offer.files.len(),
                    mib(done),
                    mib(total),
                    record.peer,
                    record.save_dir.display()
                );
            }
            StoredTransfer::Preparing { id, intent } => {
                println!(
                    "{} send    {:>3} file(s)  stopped while hashing (hashed again at the next start)  to {:?}",
                    hex(id.as_bytes()),
                    intent.sources.len(),
                    intent.peer
                );
            }
        }
    }
    Ok(())
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_secs()).ok())
        .unwrap_or(0)
}

/// What the hold store has of a send, if it has anything: "held · N h left" once every
/// file still to deliver is complete there, the upload's progress before, and "expired"
/// when the time has passed (the engine confirms that with the server when it runs).
fn held_status(
    files: &[synk_proto::peer::FileEntry],
    states: &[synk_core::store::OutgoingFileState],
) -> Option<String> {
    let waiting: Vec<_> = files
        .iter()
        .zip(states)
        .filter(|(_, s)| !s.delivered && s.failed.is_none())
        .collect();
    if !waiting.iter().any(|(_, s)| s.hold.is_some()) {
        return None;
    }
    let expiries: Option<Vec<i64>> = waiting
        .iter()
        .map(|(_, s)| s.hold.as_ref().and_then(|h| h.expires_at))
        .collect();
    match expiries.and_then(|e| e.into_iter().min()) {
        Some(at) if at <= unix_now() => {
            Some("expired on the server (run send to confirm; then send again)".to_string())
        }
        Some(at) => Some(format!(
            "held · {} h left",
            synk_core::events::held_hours_left(at, unix_now())
        )),
        None => {
            let (mut up, mut total) = (0u64, 0u64);
            for (f, s) in &waiting {
                total += f.size;
                if let (Some(h), Ok(layout)) = (&s.hold, LeafLayout::new(f.size, f.leaf_log2)) {
                    up += if h.ready() {
                        f.size
                    } else {
                        h.uploaded
                            .ranges()
                            .iter()
                            .flat_map(|r| r.clone())
                            .filter_map(|seg| layout.segment_leaves(seg))
                            .flatten()
                            .filter_map(|leaf| layout.leaf_len(leaf))
                            .sum()
                    };
                }
            }
            Some(format!(
                "uploading to the hold store ({:.1}/{:.1} MiB there)",
                mib(up),
                mib(total)
            ))
        }
    }
}

/// Bytes of a file covered by its verified leaves.
fn verified_bytes(size: u64, leaf_log2: u8, verified: &synk_proto::chunking::IndexSet) -> u64 {
    let Ok(layout) = LeafLayout::new(size, leaf_log2) else {
        return 0;
    };
    verified
        .ranges()
        .iter()
        .flat_map(|r| r.clone())
        .filter_map(|leaf| layout.leaf_len(leaf))
        .sum()
}

fn take(args: &mut Vec<String>, flag: &str) -> Result<Option<String>> {
    match args.iter().position(|a| a == flag) {
        None => Ok(None),
        Some(i) => {
            if i + 1 >= args.len() {
                bail!("{flag} needs a value");
            }
            let v = args.remove(i + 1);
            args.remove(i);
            Ok(Some(v))
        }
    }
}

fn take_switch(args: &mut Vec<String>, flag: &str) -> bool {
    match args.iter().position(|a| a == flag) {
        Some(i) => {
            args.remove(i);
            true
        }
        None => false,
    }
}

fn no_more(args: &[String]) -> Result<()> {
    if args.is_empty() {
        Ok(())
    } else {
        bail!("unexpected arguments {args:?}\n{}", crate::USAGE)
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn short(id: &TransferId) -> String {
    hex(&id.as_bytes()[..4])
}

fn mib(bytes: u64) -> f64 {
    bytes as f64 / (1024.0 * 1024.0)
}

/// Prints events; remembers when each transfer started and how it ended.
///
/// Every progress event is printed with its exact byte count (`<done>/<total> bytes`):
/// the engine reports progress only after it is durable, so the last line printed
/// before a kill is a lower bound of what the next start finds.
#[derive(Default)]
pub(crate) struct Printer {
    started: HashMap<TransferId, (Instant, u64)>,
    failed: Option<String>,
}

impl Printer {
    /// Prints `ev`; returns true when it is a terminal state.
    pub(crate) fn print(&mut self, ev: &TransferEvent) -> bool {
        let id = ev.id();
        let tag = short(&id);
        match ev {
            TransferEvent::Added {
                direction,
                files,
                note,
                ..
            } => {
                let total: u64 = files.iter().map(|f| f.size).sum();
                let dir = match direction {
                    Direction::Outgoing => "sending",
                    Direction::Incoming => "receiving",
                };
                println!(
                    "[{tag}] {dir} {} file(s), {:.1} MiB{}",
                    files.len(),
                    mib(total),
                    note.as_ref()
                        .map(|n| format!(", note: {n}"))
                        .unwrap_or_default()
                );
                self.started.insert(id, (Instant::now(), total));
            }
            TransferEvent::State { state, .. } => {
                match state {
                    TransferState::Held { expires_at } => println!(
                        "[{tag}] state Held · {} h left (on the server until {expires_at}, Unix seconds)",
                        synk_core::events::held_hours_left(*expires_at, unix_now())
                    ),
                    _ => println!("[{tag}] state {state:?}"),
                }
                if state.is_terminal() {
                    if let Some((t0, total)) = self.started.get(&id) {
                        let secs = t0.elapsed().as_secs_f64();
                        println!(
                            "[{tag}] {:.1} MiB in {secs:.2} s = {:.1} MiB/s (this run, including hashing and connecting)",
                            mib(*total),
                            mib(*total) / secs.max(1e-9)
                        );
                    }
                    if !matches!(state, TransferState::Delivered | TransferState::Saved) {
                        self.failed = Some(format!("transfer ended {state:?}"));
                    }
                    return true;
                }
            }
            TransferEvent::Progress { done, total, .. } => {
                let pct = if *total == 0 {
                    100.0
                } else {
                    *done as f64 * 100.0 / *total as f64
                };
                println!("[{tag}] progress {done}/{total} bytes ({pct:.1}%)");
            }
            TransferEvent::FileDone {
                file_index, path, ..
            } => match path {
                Some(p) => println!("[{tag}] file {file_index} saved: {}", p.display()),
                None => println!("[{tag}] file {file_index} delivered"),
            },
            TransferEvent::FileFailed {
                file_index, code, ..
            } => println!("[{tag}] file {file_index} failed: {code:?}"),
            TransferEvent::Route { route, .. } => println!("[{tag}] route {route:?}"),
            TransferEvent::Compression {
                raw_bytes,
                wire_bytes,
                ..
            } => println!("[{tag}] leaves {raw_bytes} bytes, {wire_bytes} on the wire"),
            TransferEvent::HoldProgress { done, total, .. } => {
                println!("[{tag}] hold store {done}/{total} bytes")
            }
        }
        false
    }

    pub(crate) fn result(self) -> Result<()> {
        match self.failed {
            Some(e) => bail!(e),
            None => Ok(()),
        }
    }
}
