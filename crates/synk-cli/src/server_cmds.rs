//! `register`, `login`, `rotate`, `contacts`, `invite`, and `hold` against a Synk server, with
//! software keys kept in a local key directory. CLI and test use only: the app's device key lives in secure
//! hardware (task 14); here it is a P-256 PKCS#8 file.
//!
//! Key directory layout (created by `register` when missing, files mode 0600 on Unix):
//! - `device.p8`: P-256 device key (PKCS#8);
//! - `transport.p8`: Ed25519 transport key (PKCS#8);
//! - `hold.key`: X25519 hold secret (32 bytes);
//! - `cert.json`: the current `DeviceCert`;
//! - `session`: the last session token (base64url). Never printed.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use ring::rand::SystemRandom;
use ring::signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, Ed25519KeyPair, KeyPair as _};
use synk_proto::FromBase64;
use synk_proto::api::{
    AddContactRequest, Contact, ContactState, LoginChallengeRequest, LoginRequest,
    RegisterChallengeRequest, RegisterRequest, RemoveContactRequest, RotateCertRequest,
    SessionResponse,
};
use synk_proto::identity::{
    DEVICE_CERT_VERSION, DeviceCert, DeviceKey, EcdsaSignature, Ed25519Signature, HoldKey,
    TransportKey, cert_signing_bytes, login_proof_bytes, registration_proof_bytes,
    rotation_proof_bytes,
};
use synk_proto::ids::{InviteId, InviteToken, SessionToken};
use synk_proto::username::Username;

use crate::server_client::ServerClient;
// Holds (task 9).
use synk_proto::api::{CreateHoldRequest, HoldStatus};
use synk_proto::chunking::LEAF_LOG2_V1;
use synk_proto::ids::HoldId;

/// Usage lines for `main`'s help text.
pub const USAGE: &str = "  synk-cli register --server URL --keys DIR USERNAME
  synk-cli login --server URL --keys DIR
  synk-cli rotate --server URL --keys DIR        (new transport + hold key, generation + 1)
  synk-cli contacts add|remove --server URL --keys DIR USERNAME
  synk-cli contacts list --server URL --keys DIR
  synk-cli invite create|list --server URL --keys DIR
  synk-cli invite cancel --server URL --keys DIR INVITE_ID
  synk-cli invite preview|accept --server URL --keys DIR TOKEN_OR_LINK
  synk-cli hold create --server URL --keys DIR --to DEVICE_KEY --size N --header-len N
  synk-cli hold put-header|get-header --server URL --keys DIR HOLD_ID FILE
  synk-cli hold put-chunk --server URL --keys DIR HOLD_ID INDEX FILE
  synk-cli hold get-chunk --server URL --keys DIR HOLD_ID INDEX FILE [--range bytes=A-B]
  synk-cli hold status|complete|delivered|cancel --server URL --keys DIR HOLD_ID
  synk-cli hold list --server URL --keys DIR sender|receiver
      (opaque bytes from and to files; encryption is the engine's job)
  synk-cli presence publish --server URL --keys DIR --relay URL [--seconds N]
      (this device online on the relay with its address published, until stopped)
  synk-cli presence get --server URL --keys DIR @USERNAME|DEVICE_KEY
  synk-cli events --server URL --keys DIR [--count N]   (one JSON event per line)";

/// True when `args[0]` is one of these commands.
pub fn handles(args: &[String]) -> bool {
    matches!(
        args.first().map(String::as_str),
        Some(
            "register"
                | "login"
                | "rotate"
                | "contacts"
                | "invite"
                | "hold"
                | "presence"
                | "events"
        )
    )
}

/// Runs the command on its own runtime and returns the process exit code, so `main`
/// needs only a two-line hook.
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

/// Runs `register`, `login`, `rotate`, `contacts SUB`, or `invite SUB`; `args[0]` is the
/// command.
pub async fn run(args: &[String]) -> Result<()> {
    let Some((cmd, rest)) = args.split_first() else {
        bail!("no command");
    };
    let mut rest = rest.to_vec();
    let sub = if matches!(cmd.as_str(), "contacts" | "invite" | "hold" | "presence")
        && !rest.is_empty()
    {
        Some(rest.remove(0))
    } else {
        None
    };
    let server = take(&mut rest, "--server")?.context("--server URL is required")?;
    let keys = PathBuf::from(take(&mut rest, "--keys")?.context("--keys DIR is required")?);
    let client = ServerClient::new(&server)?;
    match cmd.as_str() {
        "register" => {
            let [name] = rest.as_slice() else {
                bail!("usage:\n{USAGE}");
            };
            register(&client, &keys, name).await
        }
        "login" if rest.is_empty() => login(&client, &keys).await,
        "rotate" if rest.is_empty() => rotate(&client, &keys).await,
        "contacts" => contacts(&client, &keys, sub.as_deref(), &rest).await,
        "invite" => invite(&client, &keys, sub.as_deref(), &rest).await,
        "hold" => hold(&client, &keys, sub.as_deref(), rest).await,
        "presence" => presence(&client, &keys, sub.as_deref(), rest).await,
        "events" => events(&client, &keys, rest).await,
        _ => bail!("usage:\n{USAGE}"),
    }
}

async fn contacts(
    client: &ServerClient,
    dir: &Path,
    sub: Option<&str>,
    rest: &[String],
) -> Result<()> {
    let session = Keys::load(dir)?.load_session()?;
    let username = |rest: &[String]| -> Result<synk_proto::username::Username> {
        let [name] = rest else {
            bail!("usage:\n{USAGE}");
        };
        Username::parse(name.trim_start_matches('@')).context("invalid username")
    };
    match sub {
        Some("add") => {
            let username = username(rest)?;
            let r = client
                .add_contact(&session, &AddContactRequest { username })
                .await?;
            match (r.state, r.contact) {
                (ContactState::Connected, Some(c)) => {
                    println!("connected");
                    print_contact(&c);
                }
                _ => println!("waiting"),
            }
        }
        Some("remove") => {
            let username = username(rest)?;
            client
                .remove_contact(&session, &RemoveContactRequest { username })
                .await?;
            println!("removed");
        }
        Some("list") if rest.is_empty() => {
            let list = client.contacts(&session).await?;
            println!("connected: {}", list.contacts.len());
            for c in &list.contacts {
                print_contact(c);
            }
            println!("waiting: {}", list.waiting.len());
            for w in &list.waiting {
                println!("  @{} (since {})", w.username, w.since);
            }
        }
        _ => bail!("usage:\n{USAGE}"),
    }
    Ok(())
}

async fn invite(
    client: &ServerClient,
    dir: &Path,
    sub: Option<&str>,
    rest: &[String],
) -> Result<()> {
    let session = Keys::load(dir)?.load_session()?;
    let one = |rest: &[String]| -> Result<String> {
        match rest {
            [v] => Ok(v.clone()),
            _ => bail!("usage:\n{USAGE}"),
        }
    };
    match sub {
        Some("create") if rest.is_empty() => {
            let inv = client.create_invite(&session).await?;
            println!("invite {}", inv.invite_id.to_base64());
            println!("expires at {} (Unix seconds)", inv.expires_at);
            if let Some(link) = &inv.link {
                println!("link {link}");
            }
            // The link is the bearer secret; it is shown once, here, for sharing.
            println!("app link {}", inv.app_link);
        }
        Some("list") if rest.is_empty() => {
            let list = client.invites(&session).await?;
            println!("open invites: {}", list.invites.len());
            for i in &list.invites {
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
            client.cancel_invite(&session, &id).await?;
            println!("cancelled");
        }
        Some("preview") => {
            let token = parse_invite(&one(rest)?)?;
            let p = client.preview_invite(&session, &token).await?;
            println!("invite from @{}", p.username);
            println!("  device key {}", p.device_key.to_base64());
            println!("  certificate generation {}", p.cert.generation);
        }
        Some("accept") => {
            let token = parse_invite(&one(rest)?)?;
            let r = client.accept_invite(&session, &token).await?;
            println!("connected");
            print_contact(&r.contact);
        }
        _ => bail!("usage:\n{USAGE}"),
    }
    Ok(())
}

/// `hold SUB` (task 9): drives the hold store with opaque bytes from and to files.
async fn hold(
    client: &ServerClient,
    dir: &Path,
    sub: Option<&str>,
    mut rest: Vec<String>,
) -> Result<()> {
    let session = Keys::load(dir)?.load_session()?;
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
            let st = client.create_hold(&session, &req).await?;
            print_hold(&st);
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
        (Some("delivered"), [h]) => {
            client.hold_delivered(&session, &id(h)?).await?;
            println!("delivered");
        }
        (Some("cancel"), [h]) => {
            client.cancel_hold(&session, &id(h)?).await?;
            println!("cancelled");
        }
        (Some("list"), [role]) if matches!(role.as_str(), "sender" | "receiver") => {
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

/// A bare token, `synk://i/<token>`, or `https://<domain>/i/<token>`.
fn parse_invite(text: &str) -> Result<InviteToken> {
    let text = text.trim();
    let token = text.rsplit_once("/i/").map_or(text, |(_, t)| t);
    InviteToken::from_base64(token.trim_end_matches('/')).context("invalid invite token or link")
}

fn print_contact(c: &Contact) {
    println!("  @{} since {}", c.username, c.since);
    println!("    device key {}", c.device_key.to_base64());
    println!("    certificate generation {}", c.cert.generation);
}

async fn register(client: &ServerClient, dir: &Path, name: &str) -> Result<()> {
    let username = Username::parse(name).context("invalid username")?;
    let keys = Keys::load_or_create(dir)?;
    let ch = client
        .register_challenge(&RegisterChallengeRequest {
            username: username.clone(),
            device_key: keys.device_key(),
        })
        .await?;
    let cert = keys.cert(1)?;
    let proof = keys.device_sign(&registration_proof_bytes(&ch.nonce, &username, &cert))?;
    let session = client
        .register(&RegisterRequest {
            challenge_id: ch.challenge_id,
            username,
            cert,
            proof,
        })
        .await?;
    keys.save_session(&session)?;
    println!("registered @{}", session.username);
    print_session(&session);
    Ok(())
}

async fn login(client: &ServerClient, dir: &Path) -> Result<()> {
    let keys = Keys::load(dir)?;
    let transport_key = keys.transport_key();
    let ch = client
        .login_challenge(&LoginChallengeRequest { transport_key })
        .await?;
    let signature = keys.login_sign(&login_proof_bytes(&ch.nonce, &transport_key))?;
    let session = client
        .login(&LoginRequest {
            challenge_id: ch.challenge_id,
            transport_key,
            signature,
        })
        .await?;
    keys.save_session(&session)?;
    println!("logged in as @{}", session.username);
    print_session(&session);
    Ok(())
}

async fn rotate(client: &ServerClient, dir: &Path) -> Result<()> {
    let keys = Keys::load(dir)?;
    let session = keys.load_session()?;
    let current: DeviceCert = serde_json::from_slice(
        &std::fs::read(dir.join(CERT)).context("reading cert.json (log in first)")?,
    )?;
    let new_keys = keys.with_new_software_keys()?;
    let cert = new_keys.cert(current.generation + 1)?;
    let ch = client.cert_challenge(&session).await?;
    let proof = new_keys.device_sign(&rotation_proof_bytes(&ch.nonce, &cert))?;
    client
        .rotate_cert(
            &session,
            &RotateCertRequest {
                challenge_id: ch.challenge_id,
                cert: cert.clone(),
                proof,
            },
        )
        .await?;
    new_keys.save_software_keys()?;
    write_private(&dir.join(CERT), &serde_json::to_vec_pretty(&cert)?)?;
    println!("rotated to certificate generation {}", cert.generation);
    Ok(())
}

fn print_session(s: &SessionResponse) {
    println!("certificate generation {}", s.cert.generation);
    println!("session expires at {} (Unix seconds)", s.expires_at);
}

const DEVICE: &str = "device.p8";
const TRANSPORT: &str = "transport.p8";
const HOLD: &str = "hold.key";
const CERT: &str = "cert.json";
const SESSION: &str = "session";

#[derive(Debug)]
struct Keys {
    dir: PathBuf,
    rng: SystemRandom,
    device: EcdsaKeyPair,
    transport_pkcs8: Vec<u8>,
    transport: Ed25519KeyPair,
    hold_secret: [u8; 32],
}

impl Keys {
    fn load_or_create(dir: &Path) -> Result<Self> {
        if dir.join(DEVICE).exists() {
            return Self::load(dir);
        }
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        let rng = SystemRandom::new();
        let device = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng)
            .map_err(|_| anyhow::anyhow!("generating the device key"))?;
        write_private(&dir.join(DEVICE), device.as_ref())?;
        let keys = Self::load_device(dir, rng)?.with_new_software_keys()?;
        keys.save_software_keys()?;
        Ok(keys)
    }

    fn load(dir: &Path) -> Result<Self> {
        let mut keys = Self::load_device(dir, SystemRandom::new())?;
        keys.transport_pkcs8 =
            std::fs::read(dir.join(TRANSPORT)).context("reading transport.p8")?;
        keys.transport = Ed25519KeyPair::from_pkcs8(&keys.transport_pkcs8)
            .map_err(|_| anyhow::anyhow!("transport.p8 is not an Ed25519 PKCS#8 key"))?;
        let hold = std::fs::read(dir.join(HOLD)).context("reading hold.key")?;
        keys.hold_secret = hold
            .try_into()
            .map_err(|_| anyhow::anyhow!("hold.key must be 32 bytes"))?;
        Ok(keys)
    }

    /// The device key plus placeholder software keys (replaced by the caller).
    fn load_device(dir: &Path, rng: SystemRandom) -> Result<Self> {
        let pkcs8 = std::fs::read(dir.join(DEVICE))
            .with_context(|| format!("reading {} (register first)", dir.join(DEVICE).display()))?;
        let device = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &pkcs8, &rng)
            .map_err(|_| anyhow::anyhow!("device.p8 is not a P-256 PKCS#8 key"))?;
        let (transport_pkcs8, transport) = new_ed25519(&rng)?;
        Ok(Self {
            dir: dir.to_owned(),
            rng,
            device,
            transport_pkcs8,
            transport,
            hold_secret: [0; 32],
        })
    }

    /// Same device key, fresh transport and hold keys (not yet saved).
    fn with_new_software_keys(mut self) -> Result<Self> {
        (self.transport_pkcs8, self.transport) = new_ed25519(&self.rng)?;
        ring::rand::SecureRandom::fill(&self.rng, &mut self.hold_secret)
            .map_err(|_| anyhow::anyhow!("random number generator failed"))?;
        Ok(self)
    }

    fn save_software_keys(&self) -> Result<()> {
        write_private(&self.dir.join(TRANSPORT), &self.transport_pkcs8)?;
        write_private(&self.dir.join(HOLD), &self.hold_secret)
    }

    fn device_key(&self) -> DeviceKey {
        DeviceKey::from_slice(self.device.public_key().as_ref()).unwrap_or(DeviceKey([0; 65]))
    }

    fn transport_key(&self) -> TransportKey {
        TransportKey::from_slice(self.transport.public_key().as_ref())
            .unwrap_or(TransportKey([0; 32]))
    }

    fn hold_key(&self) -> HoldKey {
        HoldKey(curve25519_dalek::MontgomeryPoint::mul_base_clamped(self.hold_secret).to_bytes())
    }

    fn device_sign(&self, msg: &[u8]) -> Result<EcdsaSignature> {
        let sig = self
            .device
            .sign(&self.rng, msg)
            .map_err(|_| anyhow::anyhow!("signing with the device key"))?;
        Ok(EcdsaSignature::from_der(sig.as_ref().to_vec())?)
    }

    fn login_sign(&self, msg: &[u8]) -> Result<Ed25519Signature> {
        Ok(Ed25519Signature::from_slice(
            self.transport.sign(msg).as_ref(),
        )?)
    }

    fn cert(&self, generation: u32) -> Result<DeviceCert> {
        let (dk, tk, hk) = (self.device_key(), self.transport_key(), self.hold_key());
        let issued_at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
            .unwrap_or(0);
        let bytes = cert_signing_bytes(DEVICE_CERT_VERSION, &dk, &tk, &hk, generation, issued_at);
        Ok(DeviceCert {
            version: DEVICE_CERT_VERSION,
            device_key: dk,
            transport_key: tk,
            hold_key: hk,
            generation,
            issued_at,
            signature: self.device_sign(&bytes)?,
        })
    }

    fn save_session(&self, s: &SessionResponse) -> Result<()> {
        write_private(&self.dir.join(SESSION), s.session.to_base64().as_bytes())?;
        write_private(&self.dir.join(CERT), &serde_json::to_vec_pretty(&s.cert)?)
    }

    fn load_session(&self) -> Result<SessionToken> {
        let text =
            std::fs::read_to_string(self.dir.join(SESSION)).context("no session; log in first")?;
        SessionToken::from_base64(text.trim()).context("session file is corrupt")
    }
}

fn new_ed25519(rng: &SystemRandom) -> Result<(Vec<u8>, Ed25519KeyPair)> {
    let pkcs8 = Ed25519KeyPair::generate_pkcs8(rng)
        .map_err(|_| anyhow::anyhow!("generating the transport key"))?;
    let pair = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref())
        .map_err(|_| anyhow::anyhow!("parsing the transport key"))?;
    Ok((pkcs8.as_ref().to_vec(), pair))
}

/// Writes `bytes` to `path` readable by the owner only (Unix), via a temp file + rename.
fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    let tmp = path.with_extension("tmp");
    {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
        let mut f = opts
            .open(&tmp)
            .with_context(|| format!("writing {}", tmp.display()))?;
        std::io::Write::write_all(&mut f, bytes)?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path).with_context(|| format!("writing {}", path.display()))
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

// --- presence and events (task 8) ---

/// `presence publish|get` (task 8).
async fn presence(
    client: &ServerClient,
    dir: &Path,
    sub: Option<&str>,
    mut rest: Vec<String>,
) -> Result<()> {
    let keys = Keys::load(dir)?;
    let session = keys.load_session()?;
    match sub {
        Some("publish") => {
            let relay = take(&mut rest, "--relay")?.context("--relay URL is required")?;
            let seconds = take(&mut rest, "--seconds")?
                .map(|s| s.parse::<u64>())
                .transpose()
                .context("invalid --seconds")?;
            if !rest.is_empty() {
                bail!("usage:\n{USAGE}");
            }
            go_online(client, &keys, &session, &relay, seconds).await
        }
        Some("get") => {
            let [who] = rest.as_slice() else {
                bail!("usage:\n{USAGE}");
            };
            let device_key = resolve_device(client, &session, who).await?;
            let p = client.presence(&session, &device_key).await?;
            if p.online {
                println!("online");
            } else {
                println!("offline");
            }
            if let Some(addr) = &p.addr {
                println!("  address {}", serde_json::to_string(addr)?);
            }
            Ok(())
        }
        _ => bail!("usage:\n{USAGE}"),
    }
}

/// Connects an endpoint with this device's transport key to `relay` (the device is
/// online while it stays connected), publishes the endpoint's address, and stays
/// online for `seconds`, or until the process is stopped.
async fn go_online(
    client: &ServerClient,
    keys: &Keys,
    session: &SessionToken,
    relay: &str,
    seconds: Option<u64>,
) -> Result<()> {
    let generation = std::fs::read(keys.dir.join(CERT))
        .ok()
        .and_then(|b| serde_json::from_slice::<DeviceCert>(&b).ok())
        .map_or(1, |c| c.generation);
    let signer = synk_core::SoftwareDeviceSigner::from_pkcs8(
        &std::fs::read(keys.dir.join(DEVICE)).context("reading device.p8")?,
    )?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0);
    let identity = synk_core::LocalIdentity::certify(
        &signer,
        synk_core::TransportSecret::from_bytes(keys.transport_seed()?),
        &synk_core::HoldSecret::from_bytes(keys.hold_secret),
        generation,
        now,
    )?;
    let save_dir = std::env::temp_dir().join(format!("synk-cli-presence-{}", std::process::id()));
    let mut cfg = synk_core::EngineConfig::new(
        identity,
        std::sync::Arc::new(synk_core::MemoryDirectory::new()),
        save_dir.clone(),
    );
    cfg.relay_url = Some(relay.to_owned());
    let (engine, _events) = synk_core::Engine::start(cfg).await?;
    let addr = engine.addr();
    client.publish_presence(session, &addr).await?;
    println!("online through {relay}");
    println!("published {}", serde_json::to_string(&addr)?);
    match seconds {
        Some(s) => tokio::time::sleep(std::time::Duration::from_secs(s)).await,
        None => {
            println!("stop the process to go offline");
            std::future::pending::<()>().await;
        }
    }
    engine.shutdown().await;
    let _ = std::fs::remove_dir_all(&save_dir);
    println!("offline");
    Ok(())
}

/// A contact's device key from `@username` (via the contact list) or a base64url key.
async fn resolve_device(
    client: &ServerClient,
    session: &SessionToken,
    who: &str,
) -> Result<DeviceKey> {
    if let Ok(key) = DeviceKey::from_base64(who.trim()) {
        return Ok(key);
    }
    let name = Username::parse(who.trim().trim_start_matches('@')).context("invalid username")?;
    let list = client.contacts(session).await?;
    list.contacts
        .iter()
        .find(|c| c.username == name)
        .map(|c| c.device_key)
        .with_context(|| format!("@{name} is not a connected contact"))
}

/// `events` (task 8): prints each server event as one JSON line until the server
/// closes the stream, `--count N` events arrived, or the process is stopped.
async fn events(client: &ServerClient, dir: &Path, mut rest: Vec<String>) -> Result<()> {
    use crate::server_client::EventFrame;
    let count = take(&mut rest, "--count")?
        .map(|s| s.parse::<usize>())
        .transpose()
        .context("invalid --count")?;
    if !rest.is_empty() {
        bail!("usage:\n{USAGE}");
    }
    let session = Keys::load(dir)?.load_session()?;
    let mut stream = client.events(&session).await?;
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

impl Keys {
    /// The Ed25519 seed inside `transport.p8` (ring's PKCS#8 v2 layout: a 16-byte
    /// prefix, the 32-byte seed, then the public key), for the engine's endpoint.
    fn transport_seed(&self) -> Result<[u8; 32]> {
        let p = &self.transport_pkcs8;
        let seed: [u8; 32] = p
            .get(16..48)
            .and_then(|s| s.try_into().ok())
            .context("transport.p8 is not ring's Ed25519 PKCS#8 layout")?;
        if p.len() < 32 || p[p.len() - 32..] != self.transport_key().0 {
            bail!("transport.p8 is not ring's Ed25519 PKCS#8 layout");
        }
        Ok(seed)
    }
}
