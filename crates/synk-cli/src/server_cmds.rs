//! Server mode: everything runs from `--server URL` and `--state-dir DIR` through the
//! engine's server link (`synk_core::link`, task 22).
//!
//! State directory (created on first use; app-private):
//! - `keys/` — the key store (`synk_core::keystore::FileSecretStore`, directory 0700,
//!   files 0600): a software P-256 device key (CLI and tests only; on a device it is in
//!   hardware), the transport and hold keys, certificate, username, and session. Never
//!   printed.
//! - `link/contacts.cbor` — pinned contacts.
//! - `transfers/`, `peers/` — durable transfer state (`FileStore`, PROTOCOL §6).
//!
//! `--keys DIR` is accepted as another name for `--state-dir DIR`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use synk_core::link::{
    AddOutcome, ContactInfo, ContactStatus, EventFrame, HoldRole, LinkConfig, LinkEvent,
    LinkEvents, ServerLink, TlsRoots, parse_invite,
};
use synk_core::{
    DeviceDescriptor, Engine, EventReceiver, FileSecretStore, FileStore, KeyStore, RecoveryOutcome,
    SecretStore, SoftwareDeviceSigner, StoredTransfer, TransferEvent,
};
use synk_proto::FromBase64;
use synk_proto::api::{CreateHoldRequest, HoldStatus};
use synk_proto::chunking::LEAF_LOG2_V1;
use synk_proto::identity::DeviceKey;
use synk_proto::ids::{HoldId, InviteId, TransferId};
use synk_proto::username::Username;

use crate::transfer_cmds::Printer;

/// Usage lines for `main`'s help text.
pub const USAGE: &str = "server mode (every command takes --server URL --state-dir DIR):
  synk-cli register USERNAME [--device-id ID] [--device-name NAME]
      (--device-id: the platform-stable id behind the device fingerprint; without it
      no device record is sent. The app supplies the real one)
  synk-cli recover USERNAME [--wait] [--device-id ID] [--device-name NAME]
      (username recovery: asks the administrator to give the taken USERNAME to this
      state directory's new device key; prints the request id. --wait polls every 2 s
      until it is decided; an approval logs in)
  synk-cli recover-status                (polls the open request once)
  synk-cli recover-cancel                (withdraws the open request)
  synk-cli login
  synk-cli whoami
  synk-cli rotate                       (new transport + hold key, generation + 1)
  synk-cli contacts add|remove USERNAME
  synk-cli contacts list
  synk-cli invite create|list
  synk-cli invite cancel INVITE_ID
  synk-cli invite preview|accept TOKEN_OR_LINK
  synk-cli send @USERNAME [FILE...] [--note TEXT] [--wait]
      (no files: continue the unfinished sends of the state directory. A receiver
      that is offline gets the files through the server's hold store, end-to-end
      encrypted: the command ends once they are held there, or with --wait when
      they are delivered or expired)
  synk-cli recv [--out DIR] [--count N]  (accepts from contacts until stopped, or N
      transfers ended; files held on the server for this device are fetched too)
  synk-cli transfers --state-dir DIR
    --relay URL      the server's relay (default: https://relay.<domain> for an
                     https://api.<domain> server; required otherwise for send, recv,
                     presence publish)
    --relay-only     send/recv: no direct paths, everything through the relay
    --allow-plain-http
                     accept http:// server and relay URLs to any host (a lab or
                     container server). Without it, plain http is refused except for
                     loopback (release builds) or private networks (debug builds)
  debug:
  synk-cli hold create --to DEVICE_KEY --size N --header-len N
  synk-cli hold put-header|get-header HOLD_ID FILE
  synk-cli hold put-chunk HOLD_ID INDEX FILE
  synk-cli hold get-chunk HOLD_ID INDEX FILE [--range bytes=A-B]
  synk-cli hold status|complete|cancel HOLD_ID
  synk-cli hold delivered HOLD_ID RECEIPT_FILE   (the receiver's signed receipt)
  synk-cli hold list sender|receiver
      (opaque bytes from and to files; encryption is the engine's job)
  synk-cli presence publish [--seconds N]   (online on the relay, address published)
  synk-cli presence get @USERNAME|DEVICE_KEY
  synk-cli events [--count N]               (one JSON event per line)";

/// True when `args` are a server-mode command.
pub fn handles(args: &[String]) -> bool {
    let cmd = args.first().map(String::as_str);
    let has_server = args.iter().any(|a| a == "--server");
    match cmd {
        Some(
            "register" | "recover" | "recover-status" | "recover-cancel" | "login" | "whoami"
            | "rotate" | "contacts" | "invite" | "hold" | "presence" | "events",
        ) => true,
        // Without --server, send and recv are the card mode (transfer_cmds).
        Some("send" | "recv") => has_server,
        _ => false,
    }
}

/// Runs the command on its own runtime and returns the process exit code.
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

/// Options every server command takes.
struct Common {
    server: String,
    state_dir: PathBuf,
    relay: Option<String>,
    /// `--allow-plain-http` ([`LinkConfig::allow_plain_http`]).
    allow_plain_http: bool,
}

/// `https://api.<domain>` → `https://relay.<domain>` (the deployment's naming,
/// PROTOCOL §8.2 "Relay deployment").
fn default_relay(server: &str) -> Option<String> {
    let rest = server.strip_prefix("https://api.")?;
    let host = rest.trim_end_matches('/');
    Some(format!("https://relay.{host}"))
}

impl Common {
    fn take(rest: &mut Vec<String>) -> Result<Self> {
        let server = take(rest, "--server")?.context("--server URL is required")?;
        let state = match (take(rest, "--state-dir")?, take(rest, "--keys")?) {
            (Some(d), None) | (None, Some(d)) => d,
            (Some(_), Some(_)) => bail!("give --state-dir or --keys, not both"),
            (None, None) => bail!("--state-dir DIR is required"),
        };
        let relay = take(rest, "--relay")?.or_else(|| default_relay(&server));
        let allow_plain_http = take_switch(rest, "--allow-plain-http");
        Ok(Self {
            server,
            state_dir: PathBuf::from(state),
            relay,
            allow_plain_http,
        })
    }

    /// Opens the key store and the link (no network yet).
    fn open(&self) -> Result<(ServerLink, LinkEvents)> {
        std::fs::create_dir_all(&self.state_dir)
            .with_context(|| format!("creating {}", self.state_dir.display()))?;
        let secrets: Arc<dyn SecretStore> =
            Arc::new(FileSecretStore::open(self.state_dir.join("keys"))?);
        let signer = Arc::new(SoftwareDeviceSigner::load_or_create(secrets.as_ref())?);
        let keys = KeyStore::open(secrets, signer)?;
        let mut cfg = LinkConfig::new(self.server.clone(), self.state_dir.join("link"));
        cfg.relay_url = self.relay.clone();
        cfg.allow_plain_http = self.allow_plain_http;
        // The CLI trusts what the operating system trusts (a local CA for the
        // deploy/ stack); the engine's default is the compiled-in roots.
        cfg.tls_roots = TlsRoots::System;
        Ok(ServerLink::open(cfg, keys)?)
    }
}

/// Runs a server-mode command; `args[0]` is the command.
pub async fn run(args: &[String]) -> Result<()> {
    let Some((cmd, rest)) = args.split_first() else {
        bail!("no command");
    };
    let mut rest = rest.to_vec();
    let sub = if matches!(cmd.as_str(), "contacts" | "invite" | "hold" | "presence")
        && rest.first().is_some_and(|a| !a.starts_with("--"))
    {
        Some(rest.remove(0))
    } else {
        None
    };
    let common = Common::take(&mut rest)?;
    let (link, events) = common.open()?;
    let result = match cmd.as_str() {
        "register" => {
            let device = take_descriptor(&mut rest)?;
            let [name] = rest.as_slice() else {
                bail!("usage:\n{USAGE}");
            };
            let name = link.register(name, &device).await?;
            println!("registered @{name}");
            print_me(&link);
            Ok(())
        }
        "recover" => {
            let device = take_descriptor(&mut rest)?;
            let wait = take_switch(&mut rest, "--wait");
            let [name] = rest.as_slice() else {
                bail!("usage:\n{USAGE}");
            };
            let pending = link.recover_start(name, &device).await?;
            println!(
                "recovery requested for @{} (request id {}, expires at {} Unix seconds)",
                pending.username,
                pending.recovery_id.to_base64(),
                pending.expires_at
            );
            if wait {
                loop {
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    if report_recovery(&link, link.recover_status().await?) {
                        break;
                    }
                }
            }
            Ok(())
        }
        "recover-status" if rest.is_empty() => {
            report_recovery(&link, link.recover_status().await?);
            Ok(())
        }
        "recover-cancel" if rest.is_empty() => {
            report_recovery(&link, link.recover_cancel().await?);
            Ok(())
        }
        "login" if rest.is_empty() => {
            link.login().await?;
            let name = link
                .keys()
                .username()
                .map(|u| u.to_string())
                .unwrap_or_default();
            println!("logged in as @{name}");
            print_me(&link);
            Ok(())
        }
        "whoami" if rest.is_empty() => {
            match link.keys().username() {
                Some(name) => println!("@{name}"),
                None => println!("not registered"),
            }
            if let Some(r) = link.pending_recovery() {
                println!(
                    "recovery request for @{} is waiting (request id {})",
                    r.username,
                    r.recovery_id.to_base64()
                );
            }
            print_me(&link);
            Ok(())
        }
        "rotate" if rest.is_empty() => {
            let cert = link.rotate_keys().await?;
            println!("rotated to certificate generation {}", cert.generation);
            Ok(())
        }
        "contacts" => contacts(&link, sub.as_deref(), &rest).await,
        "invite" => invite(&link, sub.as_deref(), &rest).await,
        "hold" => hold(&link, sub.as_deref(), rest).await,
        "presence" => presence(&link, events, &common, sub.as_deref(), rest).await,
        "events" => raw_events(&link, rest).await,
        "send" => send(&link, events, &common, rest).await,
        "recv" => recv(&link, events, &common, rest).await,
        _ => bail!("usage:\n{USAGE}"),
    };
    link.shutdown().await;
    result
}

/// The device descriptor of this CLI: `--device-id` (the stable id; empty without it,
/// so a registration sends no device record and a recovery a random fingerprint),
/// `--device-name`; platform `other`, model `synk-cli`, OS the host's.
fn take_descriptor(rest: &mut Vec<String>) -> Result<DeviceDescriptor> {
    Ok(DeviceDescriptor {
        platform: "other".into(),
        stable_id: take(rest, "--device-id")?.unwrap_or_default(),
        model: "synk-cli".into(),
        os: std::env::consts::OS.into(),
        name: take(rest, "--device-name")?.unwrap_or_else(|| "synk-cli".into()),
    })
}

/// Prints where a recovery request stands; true when it is decided.
fn report_recovery(link: &ServerLink, outcome: RecoveryOutcome) -> bool {
    match outcome {
        RecoveryOutcome::Pending => {
            println!("recovery pending: waiting for the administrator");
            false
        }
        RecoveryOutcome::Approved(name) => {
            println!("recovery approved: @{name} is now this device's");
            print_me(link);
            true
        }
        RecoveryOutcome::Rejected => {
            println!("recovery rejected by the administrator");
            true
        }
        RecoveryOutcome::Closed => {
            println!("recovery closed (withdrawn, replaced, or expired)");
            true
        }
    }
}

fn print_me(link: &ServerLink) {
    println!("device key {}", link.keys().device_key().to_base64());
    if let Some(cert) = link.keys().cert() {
        println!("certificate generation {}", cert.generation);
    }
    if let Some(s) = link.keys().session() {
        println!("session expires at {} (Unix seconds)", s.expires_at);
    }
}

fn print_contact(c: &ContactInfo) {
    let status = match c.status {
        ContactStatus::Connected if c.online => "online".to_string(),
        ContactStatus::Connected => "offline".to_string(),
        ContactStatus::KeyChanged { presented } => format!(
            "BLOCKED: presents another device key {}",
            presented.to_base64()
        ),
        ContactStatus::Removed => "removed".to_string(),
    };
    println!("  @{} since {} ({status})", c.username, c.since);
    println!("    device key {}", c.device_key.to_base64());
    println!("    certificate generation {}", c.cert.generation);
}

async fn contacts(link: &ServerLink, sub: Option<&str>, rest: &[String]) -> Result<()> {
    let one = |rest: &[String]| -> Result<String> {
        match rest {
            [name] => Ok(name.clone()),
            _ => bail!("usage:\n{USAGE}"),
        }
    };
    match sub {
        Some("add") => match link.add_contact(&one(rest)?).await? {
            AddOutcome::Connected(c) => {
                println!("connected");
                print_contact(&c);
            }
            AddOutcome::Waiting => println!("waiting"),
        },
        Some("remove") => {
            link.remove_contact(&one(rest)?).await?;
            println!("removed");
        }
        Some("list") if rest.is_empty() => {
            let view = link.refresh_contacts().await?;
            println!("connected: {}", view.contacts.len());
            for c in &view.contacts {
                print_contact(c);
            }
            println!("waiting: {}", view.waiting.len());
            for w in &view.waiting {
                println!("  @{} (since {})", w.username, w.since);
            }
        }
        _ => bail!("usage:\n{USAGE}"),
    }
    Ok(())
}

async fn invite(link: &ServerLink, sub: Option<&str>, rest: &[String]) -> Result<()> {
    let one = |rest: &[String]| -> Result<String> {
        match rest {
            [v] => Ok(v.clone()),
            _ => bail!("usage:\n{USAGE}"),
        }
    };
    match sub {
        Some("create") if rest.is_empty() => {
            let inv = link.create_invite().await?;
            println!("invite {}", inv.invite_id.to_base64());
            println!("expires at {} (Unix seconds)", inv.expires_at);
            // The link is the bearer secret; it is shown once, here, for sharing.
            if let Some(l) = &inv.link {
                println!("link {l}");
            }
            println!("app link {}", inv.app_link);
        }
        Some("list") if rest.is_empty() => {
            let list = link.invites().await?;
            println!("open invites: {}", list.len());
            for i in &list {
                println!(
                    "  {} created {} expires {}",
                    i.invite_id.to_base64(),
                    i.created_at,
                    i.expires_at
                );
            }
        }
        Some("cancel") => {
            let id = InviteId::from_base64(one(rest)?.trim()).context("invalid invite id")?;
            link.cancel_invite(&id).await?;
            println!("cancelled");
        }
        Some("preview") => {
            let token = parse_invite(&one(rest)?)?;
            let p = link.preview_invite(&token).await?;
            println!("invite from @{}", p.username);
            println!("  device key {}", p.device_key.to_base64());
            println!("  certificate generation {}", p.cert.generation);
        }
        Some("accept") => {
            let token = parse_invite(&one(rest)?)?;
            let c = link.accept_invite(&token).await?;
            println!("connected");
            print_contact(&c);
        }
        _ => bail!("usage:\n{USAGE}"),
    }
    Ok(())
}

/// `hold SUB`: drives the hold store with opaque bytes from and to files.
async fn hold(link: &ServerLink, sub: Option<&str>, mut rest: Vec<String>) -> Result<()> {
    let session = link.session().await?;
    let client = link.client();
    let id = |s: &str| HoldId::from_base64(s.trim()).context("invalid hold id");
    let index = |s: &str| s.trim().parse::<u64>().context("invalid segment index");
    match (sub, rest.as_slice()) {
        (Some("create"), _) => {
            let to = take(&mut rest, "--to")?.context("--to DEVICE_KEY is required")?;
            let size = take(&mut rest, "--size")?.context("--size N is required")?;
            let header_len =
                take(&mut rest, "--header-len")?.context("--header-len N is required")?;
            if !rest.is_empty() {
                bail!("usage:\n{USAGE}");
            }
            let req = CreateHoldRequest {
                receiver_device_key: DeviceKey::from_base64(to.trim())
                    .context("invalid device key")?,
                size: size.parse().context("invalid --size")?,
                leaf_log2: LEAF_LOG2_V1,
                header_len: header_len.parse().context("invalid --header-len")?,
            };
            print_hold(&client.create_hold(&session, &req).await?);
        }
        (Some("put-header"), [h, file]) => {
            let bytes = std::fs::read(file).with_context(|| format!("reading {file}"))?;
            client
                .put_hold_object(&session, &id(h)?, None, bytes)
                .await?;
            println!("header stored");
        }
        (Some("put-chunk"), [h, i, file]) => {
            let bytes = std::fs::read(file).with_context(|| format!("reading {file}"))?;
            client
                .put_hold_object(&session, &id(h)?, Some(index(i)?), bytes)
                .await?;
            println!("segment {} stored", index(i)?);
        }
        (Some("get-header"), [h, file]) => {
            let bytes = client
                .get_hold_object(&session, &id(h)?, None, None)
                .await?;
            std::fs::write(file, &bytes).with_context(|| format!("writing {file}"))?;
            println!("header: {} bytes", bytes.len());
        }
        (Some("get-chunk"), _) => {
            let range = take(&mut rest, "--range")?;
            let [h, i, file] = rest.as_slice() else {
                bail!("usage:\n{USAGE}");
            };
            let bytes = client
                .get_hold_object(&session, &id(h)?, Some(index(i)?), range.as_deref())
                .await?;
            std::fs::write(file, &bytes).with_context(|| format!("writing {file}"))?;
            println!("segment {}: {} bytes", index(i)?, bytes.len());
        }
        (Some("status"), [h]) => print_hold(&client.hold_status(&session, &id(h)?).await?),
        (Some("complete"), [h]) => print_hold(&client.complete_hold(&session, &id(h)?).await?),
        (Some("delivered"), [h, file]) => {
            let receipt = std::fs::read(file).with_context(|| format!("reading {file}"))?;
            let req = synk_proto::api::HoldDeliveredRequest {
                receipt: synk_proto::ByteBuf(receipt),
            };
            client.hold_delivered(&session, &id(h)?, &req).await?;
            println!("delivered");
        }
        (Some("cancel"), [h]) => {
            client.cancel_hold(&session, &id(h)?).await?;
            println!("cancelled");
        }
        (Some("list"), [role]) => {
            let role = match role.as_str() {
                "sender" => HoldRole::Sender,
                "receiver" => HoldRole::Receiver,
                _ => bail!("usage:\n{USAGE}"),
            };
            let list = client.holds(&session, role).await?;
            println!("holds: {}", list.holds.len());
            for st in &list.holds {
                print_hold(st);
            }
        }
        _ => bail!("usage:\n{USAGE}"),
    }
    Ok(())
}

fn print_hold(st: &HoldStatus) {
    println!("hold {}", st.hold_id.to_base64());
    println!("  state {:?}", st.state);
    println!("  size {} in {} segments", st.size, st.chunk_count);
    println!(
        "  uploaded {} of {}, header {}",
        st.uploaded.count(),
        st.chunk_count,
        if st.header_uploaded { "yes" } else { "no" }
    );
    let missing = st.uploaded.missing(st.chunk_count);
    if !missing.is_empty() {
        let list: Vec<String> = missing
            .iter()
            .map(|r| format!("{}..{}", r.start, r.end))
            .collect();
        println!("  missing {}", list.join(", "));
    }
    println!("  receiver {}", st.receiver_device_key.to_base64());
    if let Some(e) = st.expires_at {
        println!("  expires at {e} (Unix seconds)");
    }
}

/// A running engine with the link attached.
struct Running {
    engine: Engine,
    events: EventReceiver,
}

/// Starts the engine for this state directory, attached to the link.
async fn start_engine(
    link: &ServerLink,
    common: &Common,
    save_dir: PathBuf,
    relay_only: bool,
) -> Result<Running> {
    if common.relay.is_none() {
        bail!("--relay URL is required for this server (presence is the relay connection)");
    }
    let mut cfg = link.engine_config(save_dir)?;
    cfg.store = Arc::new(FileStore::open(&common.state_dir)?);
    cfg.relay_only = relay_only;
    let (engine, events) = Engine::start(cfg).await?;
    link.attach(engine.control());
    link.start();
    Ok(Running { engine, events })
}

/// Prints a link event; `true` if it is worth a line.
fn print_link_event(ev: &LinkEvent) {
    match ev {
        LinkEvent::State(s) => println!("[link] {s:?}"),
        LinkEvent::Relay(r) => println!("[link] relay {r:?}"),
        LinkEvent::ContactsChanged => println!("[link] contacts changed"),
        LinkEvent::AccountStatus(s) => println!("[link] account {}", s.as_str()),
        LinkEvent::RecoveryChanged => println!("[link] recovery request changed"),
        LinkEvent::ContactOnline { username, .. } => println!("[link] @{username} online"),
        LinkEvent::ContactOffline { username, .. } => println!("[link] @{username} offline"),
        LinkEvent::KeyChanged { username, .. } => {
            println!("[link] WARNING: @{username} presents a different device key; blocked")
        }
        LinkEvent::KeysRotated { generation } => {
            println!("[link] keys rotated to generation {generation}; restart to use them")
        }
    }
}

/// `presence publish|get`.
async fn presence(
    link: &ServerLink,
    mut events: LinkEvents,
    common: &Common,
    sub: Option<&str>,
    mut rest: Vec<String>,
) -> Result<()> {
    match sub {
        Some("publish") => {
            let seconds = take(&mut rest, "--seconds")?
                .map(|s| s.parse::<u64>())
                .transpose()
                .context("invalid --seconds")?;
            if !rest.is_empty() {
                bail!("usage:\n{USAGE}");
            }
            let save_dir = common.state_dir.join("presence-unused");
            let running = start_engine(link, common, save_dir, false).await?;
            println!("online through {}", common.relay.as_deref().unwrap_or(""));
            let printer = async {
                while let Some(ev) = events.recv().await {
                    print_link_event(&ev);
                }
            };
            match seconds {
                Some(s) => {
                    let _ = tokio::time::timeout(Duration::from_secs(s), printer).await;
                }
                None => {
                    println!("stop the process to go offline");
                    printer.await;
                }
            }
            running.engine.shutdown().await;
            println!("offline");
            Ok(())
        }
        Some("get") => {
            let [who] = rest.as_slice() else {
                bail!("usage:\n{USAGE}");
            };
            let device_key = match DeviceKey::from_base64(who.trim()) {
                Ok(k) => k,
                Err(_) => {
                    link.refresh_contacts().await?;
                    link.device_of(who.trim())?
                }
            };
            let session = link.session().await?;
            let p = link.client().presence(&session, &device_key).await?;
            println!("{}", if p.online { "online" } else { "offline" });
            if let Some(addr) = &p.addr {
                println!("  address {}", serde_json::to_string(addr)?);
            }
            Ok(())
        }
        _ => bail!("usage:\n{USAGE}"),
    }
}

/// `events`: prints each server event as one JSON line until the server closes the
/// stream, `--count N` events arrived, or the process is stopped.
async fn raw_events(link: &ServerLink, mut rest: Vec<String>) -> Result<()> {
    let count = take(&mut rest, "--count")?
        .map(|s| s.parse::<usize>())
        .transpose()
        .context("invalid --count")?;
    if !rest.is_empty() {
        bail!("usage:\n{USAGE}");
    }
    let session = link.session().await?;
    let mut stream = link.client().events(&session).await?;
    let mut seen = 0usize;
    while let Some(frame) = stream.next().await {
        match frame? {
            EventFrame::Event(ev) => {
                println!("{}", serde_json::to_string(&ev)?);
                seen += 1;
                if count.is_some_and(|c| seen >= c) {
                    return Ok(());
                }
            }
            EventFrame::KeepAlive => {}
            EventFrame::Closed(Some((code, reason))) => {
                println!("closed by the server: {code} {reason}");
                return Ok(());
            }
            EventFrame::Closed(None) => {
                println!("closed by the server");
                return Ok(());
            }
        }
    }
    println!("connection lost");
    Ok(())
}

/// Unfinished outgoing transfers of the state directory.
fn unfinished_sends(state_dir: &Path) -> Result<Vec<TransferId>> {
    if !state_dir.join("transfers").is_dir() {
        return Ok(Vec::new());
    }
    Ok(FileStore::open(state_dir)?
        .snapshot()?
        .into_iter()
        .filter_map(|t| match t {
            StoredTransfer::Outgoing { id, state, .. }
                if state.as_ref().is_none_or(|s| s.cancel.is_none()) =>
            {
                Some(id)
            }
            StoredTransfer::Preparing { id, .. } => Some(id),
            _ => None,
        })
        .collect())
}

/// `send @USERNAME [FILE...] [--note TEXT] [--relay-only]`.
async fn send(
    link: &ServerLink,
    mut link_events: LinkEvents,
    common: &Common,
    mut rest: Vec<String>,
) -> Result<()> {
    let note = take(&mut rest, "--note")?;
    let relay_only = take_switch(&mut rest, "--relay-only");
    let wait = take_switch(&mut rest, "--wait");
    if rest.iter().any(|a| a.starts_with("--")) {
        bail!("unknown option in {rest:?}\n{USAGE}");
    }
    let Some((to, files)) = rest.split_first() else {
        bail!("usage:\n{USAGE}");
    };
    let to = Username::parse(to).context("invalid username")?;
    // The contact list first: the peer's device key and pinned certificate.
    if let Err(e) = link.refresh_contacts().await {
        eprintln!("could not refresh contacts ({e}); using the pinned ones");
    }
    let peer = link.device_of(to.as_str())?;
    let mut waiting: std::collections::HashSet<TransferId> =
        unfinished_sends(&common.state_dir)?.into_iter().collect();
    let save_dir = common.state_dir.join("unused-save-dir");
    let mut running = start_engine(link, common, save_dir, relay_only).await?;
    if !files.is_empty() {
        let paths = files
            .iter()
            .map(|f| std::path::absolute(f).unwrap_or_else(|_| PathBuf::from(f)))
            .collect();
        let id = running.engine.send(peer, paths, note).await?;
        waiting.insert(id);
    } else if waiting.is_empty() {
        running.engine.shutdown().await;
        bail!("nothing to send and nothing unfinished in the state directory");
    }
    let mut printer = Printer::default();
    while !waiting.is_empty() {
        tokio::select! {
            ev = running.events.recv() => {
                let Some(ev) = ev else { break };
                if printer.print(&ev) {
                    waiting.remove(&ev.id());
                }
                // Held: the files wait on the server for the receiver; nothing more
                // happens here until it fetches them (or 24 h pass).
                if !wait
                    && let TransferEvent::State {
                        id,
                        state: synk_core::TransferState::Held { .. },
                    } = &ev
                {
                    waiting.remove(id);
                }
            }
            Some(lev) = link_events.recv() => print_link_event(&lev),
        }
    }
    // Let the last acknowledgement leave before the connection closes.
    tokio::time::sleep(Duration::from_millis(300)).await;
    running.engine.shutdown().await;
    printer.result()
}

/// `recv [--out DIR] [--count N] [--relay-only]`: accepts from every contact.
async fn recv(
    link: &ServerLink,
    mut link_events: LinkEvents,
    common: &Common,
    mut rest: Vec<String>,
) -> Result<()> {
    let out = PathBuf::from(take(&mut rest, "--out")?.unwrap_or_else(|| "synk-received".into()));
    let count = take(&mut rest, "--count")?
        .map(|s| s.parse::<usize>())
        .transpose()
        .context("invalid --count")?;
    let relay_only = take_switch(&mut rest, "--relay-only");
    if !rest.is_empty() {
        bail!("unexpected arguments {rest:?}\n{USAGE}");
    }
    let mut running = start_engine(link, common, out.clone(), relay_only).await?;
    let me = link
        .keys()
        .username()
        .map(|u| u.to_string())
        .unwrap_or_default();
    println!("receiving as @{me} into {}", out.display());
    let mut printer = Printer::default();
    let mut ended = 0usize;
    loop {
        tokio::select! {
            ev = running.events.recv() => {
                let Some(ev) = ev else { break };
                if let TransferEvent::Added { peer, .. } = &ev {
                    let from = link
                        .contacts()
                        .contacts
                        .into_iter()
                        .find(|c| c.device_key == *peer)
                        .map(|c| format!("@{}", c.username))
                        .unwrap_or_else(|| "an unknown device".into());
                    println!("[{}] from {from}", short(&ev.id()));
                }
                if printer.print(&ev) {
                    ended += 1;
                    if count.is_some_and(|c| ended >= c) {
                        break;
                    }
                }
            }
            Some(lev) = link_events.recv() => print_link_event(&lev),
            _ = tokio::signal::ctrl_c() => break,
        }
    }
    // Let the sender's acknowledgement of the delivery arrive.
    tokio::time::sleep(Duration::from_millis(500)).await;
    running.engine.shutdown().await;
    printer.result()
}

fn short(id: &TransferId) -> String {
    id.as_bytes()[..4]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Pulls `--flag value` out of `args`.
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allow_plain_http_is_an_explicit_server_mode_switch() {
        let parse = |a: &[&str]| {
            let mut rest: Vec<String> = a.iter().map(|s| (*s).to_owned()).collect();
            let common = Common::take(&mut rest).expect("common");
            (common, rest)
        };
        let (c, rest) = parse(&[
            "--server",
            "http://10.77.3.10:8080",
            "--state-dir",
            "d",
            "x",
        ]);
        assert!(!c.allow_plain_http);
        assert_eq!(rest, ["x"]);
        let (c, rest) = parse(&[
            "--allow-plain-http",
            "--server",
            "http://10.77.3.10:8080",
            "--state-dir",
            "d",
            "--relay",
            "http://10.77.3.10:3340",
            "x",
        ]);
        assert!(c.allow_plain_http);
        assert_eq!(rest, ["x"]);
        // Without the switch a plain-http lab server is refused (release builds) or
        // only allowed because it is a private address (debug builds); a public host
        // is refused in both until the operator opts in.
        let dir = std::env::temp_dir().join(format!("synk-cli-plain-{}", std::process::id()));
        let state = dir.to_string_lossy().into_owned();
        let (c, _) = parse(&["--server", "http://api.example.com", "--state-dir", &state]);
        let refused = c.open().err().map(|e| format!("{e:#}")).unwrap_or_default();
        assert!(refused.contains("https://"), "{refused}");
        let (c, _) = parse(&[
            "--server",
            "http://api.example.com",
            "--state-dir",
            &state,
            "--allow-plain-http",
        ]);
        assert!(c.open().is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn relay_defaults_from_the_api_host() {
        assert_eq!(
            default_relay("https://api.synk.example").as_deref(),
            Some("https://relay.synk.example")
        );
        assert_eq!(default_relay("http://127.0.0.1:8080"), None);
    }

    #[test]
    fn send_and_recv_are_server_mode_only_with_a_server() {
        let v = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(handles(&v(&["send", "--server", "x", "@bob", "f"])));
        assert!(!handles(&v(&["send", "--identity", "i", "--to", "c", "f"])));
        assert!(handles(&v(&["contacts", "list"])));
        assert!(!handles(&v(&["transfers", "--state-dir", "d"])));
    }
}
