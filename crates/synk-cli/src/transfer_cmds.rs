//! `id`, `recv`, and `send`: direct transfers between two `synk-cli` processes.
//!
//! Identity file (JSON, mode 0600, CLI/test only): a software P-256 device key (PKCS#8),
//! the Ed25519 transport seed, and the X25519 hold secret, all base64url. The device key
//! signs a fresh certificate (generation 1) at every start; peers verify it against the
//! device key pinned from the card.
//!
//! Card (JSON): `{"device_key": …, "addr": PeerAddr}` — what the server's contact list
//! and presence will provide later (tasks 7–8).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use data_encoding::BASE64URL_NOPAD;
use serde::{Deserialize, Serialize};
use synk_core::{
    DeviceSigner, Direction, Engine, EngineConfig, HoldSecret, LocalIdentity, MemoryDirectory,
    MemoryStore, SoftwareDeviceSigner, TransferEvent, TransferState, TransportSecret,
};
use synk_proto::api::PeerAddr;
use synk_proto::identity::DeviceKey;
use synk_proto::ids::TransferId;

/// Runs `id`, `recv`, or `send` and returns the process exit code.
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

async fn run(args: &[String]) -> Result<()> {
    let Some((cmd, rest)) = args.split_first() else {
        bail!("no command");
    };
    let mut rest = rest.to_vec();
    let identity =
        PathBuf::from(take(&mut rest, "--identity")?.context("--identity FILE is required")?);
    match cmd.as_str() {
        "id" => {
            let card = take(&mut rest, "--card")?;
            no_more(&rest)?;
            id(&identity, card.as_deref()).await
        }
        "recv" => {
            let from = take(&mut rest, "--from")?.context("--from CARD is required")?;
            let out = take(&mut rest, "--out")?.unwrap_or_else(|| "synk-received".into());
            let card_out = take(&mut rest, "--card-out")?;
            let relay = take(&mut rest, "--relay")?;
            let keep = take_switch(&mut rest, "--keep");
            no_more(&rest)?;
            recv(
                &identity,
                Path::new(&from),
                PathBuf::from(out),
                card_out,
                relay,
                keep,
            )
            .await
        }
        "send" => {
            let to = take(&mut rest, "--to")?.context("--to CARD is required")?;
            let note = take(&mut rest, "--note")?;
            let relay = take(&mut rest, "--relay")?;
            if rest.is_empty() || rest.iter().any(|a| a.starts_with("--")) {
                bail!("give the files to send\n{}", crate::USAGE);
            }
            let files = rest.iter().map(PathBuf::from).collect();
            send(&identity, Path::new(&to), files, note, relay).await
        }
        _ => bail!("{}", crate::USAGE),
    }
}

/// Secrets of a software identity.
#[derive(Serialize, Deserialize)]
struct IdentityFile {
    device_pkcs8: String,
    transport: String,
    hold: String,
}

/// What a contact needs to know about a device.
#[derive(Debug, Serialize, Deserialize)]
struct Card {
    device_key: DeviceKey,
    addr: PeerAddr,
}

struct Identity {
    signer: SoftwareDeviceSigner,
    transport: TransportSecret,
    hold: HoldSecret,
}

fn decode32(text: &str, what: &str) -> Result<[u8; 32]> {
    let bytes = BASE64URL_NOPAD
        .decode(text.as_bytes())
        .with_context(|| format!("{what} is not base64url"))?;
    bytes
        .try_into()
        .map_err(|_| anyhow::anyhow!("{what} must be 32 bytes"))
}

impl Identity {
    fn load_or_create(path: &Path) -> Result<Self> {
        if path.exists() {
            let text = std::fs::read_to_string(path)
                .with_context(|| format!("reading {}", path.display()))?;
            let f: IdentityFile = serde_json::from_str(&text).context("identity file")?;
            let pkcs8 = BASE64URL_NOPAD
                .decode(f.device_pkcs8.as_bytes())
                .context("device key")?;
            return Ok(Self {
                signer: SoftwareDeviceSigner::from_pkcs8(&pkcs8)?,
                transport: TransportSecret::from_bytes(decode32(&f.transport, "transport key")?),
                hold: HoldSecret::from_bytes(decode32(&f.hold, "hold key")?),
            });
        }
        let id = Self {
            signer: SoftwareDeviceSigner::generate()?,
            transport: TransportSecret::generate()?,
            hold: HoldSecret::generate()?,
        };
        let f = IdentityFile {
            device_pkcs8: BASE64URL_NOPAD.encode(id.signer.pkcs8()),
            transport: BASE64URL_NOPAD.encode(&id.transport.to_bytes()),
            hold: BASE64URL_NOPAD.encode(&id.hold.to_bytes()),
        };
        write_private(path, serde_json::to_string_pretty(&f)?.as_bytes())?;
        eprintln!("created identity {}", path.display());
        Ok(id)
    }

    fn local(&self) -> Result<LocalIdentity> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        Ok(LocalIdentity::certify(
            &self.signer,
            self.transport.clone(),
            &self.hold,
            1,
            now,
        )?)
    }

    /// Card without addresses (the receiver only needs the keys of a sender).
    fn card(&self) -> Result<Card> {
        Ok(Card {
            device_key: self.signer.device_key(),
            addr: PeerAddr {
                transport_key: self.transport.public()?,
                relay_url: None,
                direct_addrs: Vec::new(),
            },
        })
    }
}

fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts
        .open(path)
        .with_context(|| format!("creating {}", path.display()))?;
    f.write_all(bytes)?;
    f.sync_all()?;
    Ok(())
}

/// Writes atomically, so a process polling for the file never reads half of it.
fn write_card(path: &str, card: &Card) -> Result<()> {
    let tmp = format!("{path}.tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(card)?)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

fn read_card(path: &Path) -> Result<Card> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("reading card {}", path.display()))?;
    serde_json::from_str(&text).with_context(|| format!("card {}", path.display()))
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

async fn start(
    identity: &Path,
    contact: &Card,
    save_dir: PathBuf,
    relay: Option<String>,
) -> Result<(Engine, synk_core::EventReceiver, Arc<MemoryStore>)> {
    let id = Identity::load_or_create(identity)?;
    let dir = Arc::new(MemoryDirectory::new());
    dir.insert(contact.device_key, contact.addr.clone());
    let store = Arc::new(MemoryStore::new());
    let mut cfg = EngineConfig::new(id.local()?, dir, save_dir);
    cfg.store = store.clone();
    cfg.relay_url = relay;
    let (engine, events) = Engine::start(cfg).await?;
    Ok((engine, events, store))
}

async fn recv(
    identity: &Path,
    from: &Path,
    out: PathBuf,
    card_out: Option<String>,
    relay: Option<String>,
    keep: bool,
) -> Result<()> {
    let sender = read_card(from)?;
    let (engine, mut events, store) = start(identity, &sender, out.clone(), relay).await?;
    let card = Card {
        device_key: engine.device_key(),
        addr: engine.addr(),
    };
    println!("listening: {}", serde_json::to_string(&card.addr)?);
    if let Some(path) = &card_out {
        write_card(path, &card)?;
    }
    println!("saving to {}", out.display());
    let mut printer = Printer::default();
    while let Some(ev) = events.recv().await {
        let ended = printer.print(&ev);
        if ended && !keep {
            break;
        }
    }
    // Let the sender's `DeliveredAck` arrive (it clears the receiver's record).
    for _ in 0..50 {
        if store.transfer_ids().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    engine.shutdown().await;
    printer.result()
}

async fn send(
    identity: &Path,
    to: &Path,
    files: Vec<PathBuf>,
    note: Option<String>,
    relay: Option<String>,
) -> Result<()> {
    let receiver = read_card(to)?;
    let tmp = std::env::temp_dir().join("synk-cli-unused-save-dir");
    let (engine, mut events, _store) = start(identity, &receiver, tmp, relay).await?;
    let id = engine.send(receiver.device_key, files, note).await?;
    let mut printer = Printer::default();
    while let Some(ev) = events.recv().await {
        if printer.print(&ev) && event_id(&ev) == id {
            break;
        }
    }
    // Give the final `DeliveredAck` a moment to leave before closing the connection.
    tokio::time::sleep(Duration::from_millis(300)).await;
    engine.shutdown().await;
    printer.result()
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

fn event_id(ev: &TransferEvent) -> TransferId {
    match ev {
        TransferEvent::Added { id, .. }
        | TransferEvent::State { id, .. }
        | TransferEvent::Progress { id, .. }
        | TransferEvent::FileDone { id, .. }
        | TransferEvent::Route { id, .. } => *id,
    }
}

fn short(id: &TransferId) -> String {
    id.as_bytes()[..4]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn mib(bytes: u64) -> f64 {
    bytes as f64 / (1024.0 * 1024.0)
}

/// Prints events; remembers when each transfer started and how it ended.
#[derive(Default)]
struct Printer {
    started: HashMap<TransferId, (Instant, u64)>,
    last_progress: HashMap<TransferId, Instant>,
    failed: Option<String>,
}

impl Printer {
    /// Prints `ev`; returns true when it is a terminal state.
    fn print(&mut self, ev: &TransferEvent) -> bool {
        let id = event_id(ev);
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
                println!("[{tag}] state {state:?}");
                if state.is_terminal() {
                    if let Some((t0, total)) = self.started.get(&id) {
                        let secs = t0.elapsed().as_secs_f64();
                        println!(
                            "[{tag}] {:.1} MiB in {secs:.2} s = {:.1} MiB/s (including hashing and connecting)",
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
                let now = Instant::now();
                let due = self
                    .last_progress
                    .get(&id)
                    .is_none_or(|t| now.duration_since(*t) >= Duration::from_secs(1));
                if due || done == total {
                    self.last_progress.insert(id, now);
                    let pct = if *total == 0 {
                        100.0
                    } else {
                        *done as f64 * 100.0 / *total as f64
                    };
                    println!(
                        "[{tag}] {pct:5.1}% ({:.1}/{:.1} MiB)",
                        mib(*done),
                        mib(*total)
                    );
                }
            }
            TransferEvent::FileDone {
                file_index, path, ..
            } => match path {
                Some(p) => println!("[{tag}] file {file_index} saved: {}", p.display()),
                None => println!("[{tag}] file {file_index} delivered"),
            },
            TransferEvent::Route { route, .. } => println!("[{tag}] route {route:?}"),
        }
        false
    }

    fn result(self) -> Result<()> {
        match self.failed {
            Some(e) => bail!(e),
            None => Ok(()),
        }
    }
}
