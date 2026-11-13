//! SPIKE (task 2): throwaway two-process file transfer over iroh. Task 3 replaces it.
//!
//! It exists to prove the choices in `docs/PROTOCOL.md` against iroh 1.4.1:
//!
//! - an endpoint with no n0 services (`presets::Minimal`, no address lookup, relay off
//!   or our own relay) dialled by endpoint id plus addresses handed over out of band,
//!   as the Synk server will broker them;
//! - ALPN `synk/1`, a control stream with length-prefixed CBOR from `synk-proto`, and
//!   several receiver-opened lanes carrying binary leaf frames in parallel;
//! - per-leaf BLAKE3 verification against a manifest checked against the root, then a
//!   whole-file check, before `<name>.synkpart` is renamed.
//! - with feature `spike-relay`: a self-hosted iroh relay that admits only listed
//!   endpoint ids, and a transfer through it.
//!
//! Not done here on purpose: certificates and `Hello`, resume, compression, cancel,
//! multiple files, adaptive lanes. Code quality is spike quality.

use std::collections::VecDeque;
use std::net::SocketAddr;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use iroh::endpoint::{Connection, RecvStream, SendStream, presets};
use iroh::{Endpoint, EndpointAddr, EndpointId, RelayMode, TransportAddr};
use synk_proto::chunking::{CV_LEN, LEAF_LOG2_V1, LeafLayout};
use synk_proto::codec::{decode_control, decode_lane_request, encode_frame, frame_len};
use synk_proto::ids::TransferId;
use synk_proto::peer::{
    Accept, ControlMessage, Delivered, DeliveredAck, Encoding, FileEntry, FrameHeader, FrameKind,
    LaneRequest, LeafRange, LeafRequest, ManifestRequest, Offer,
};
use synk_proto::{ALPN, Hash};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

use crate::tree::{TreeBuilder, verify_leaf, verify_manifest};

/// Spike failure.
#[derive(Debug, thiserror::Error)]
pub enum SpikeError {
    /// Network or iroh error.
    #[error("network: {0}")]
    Net(String),
    /// Local file error.
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    /// Peer sent something unexpected.
    #[error("protocol: {0}")]
    Protocol(String),
    /// Data did not verify.
    #[error("verification failed: {0}")]
    Verify(String),
    /// Bad ticket or arguments.
    #[error("usage: {0}")]
    Usage(String),
}

fn net<E: std::fmt::Display>(e: E) -> SpikeError {
    SpikeError::Net(e.to_string())
}

fn proto<E: std::fmt::Display>(e: E) -> SpikeError {
    SpikeError::Protocol(e.to_string())
}

/// What a spike run did.
#[derive(Debug, Clone)]
pub struct SpikeReport {
    /// File sent or received.
    pub file: PathBuf,
    /// Bytes.
    pub size: u64,
    /// BLAKE3 root, hex.
    pub root_hex: String,
    /// Leaves of 256 KiB.
    pub leaves: u64,
    /// Parallel lanes used.
    pub lanes: usize,
    /// Time from connection to delivery.
    pub elapsed: Duration,
    /// Selected network path at the end ("direct …" or "relay …").
    pub path: String,
    /// Paths seen during the transfer.
    pub paths_seen: Vec<String>,
}

impl SpikeReport {
    /// Throughput in MiB/s.
    pub fn mib_per_sec(&self) -> f64 {
        self.size as f64 / (1024.0 * 1024.0) / self.elapsed.as_secs_f64().max(1e-9)
    }
}

/// Receiver options.
#[derive(Debug, Clone)]
pub struct RecvOptions {
    /// Where the file is saved.
    pub out_dir: PathBuf,
    /// Parallel lanes.
    pub lanes: usize,
    /// Leaves per request.
    pub leaves_per_request: u64,
    /// Run a local relay (feature `spike-relay`) and allow the ids in this file.
    pub relay_allow_file: Option<PathBuf>,
    /// With a relay: disable direct IP paths so data must go through the relay.
    pub relay_only: bool,
}

/// Ticket: `<endpoint id hex>@<ip:port>,<ip:port>[|<relay url>]`.
fn make_ticket(ep: &Endpoint, relay: Option<&str>) -> String {
    let mut addrs: Vec<SocketAddr> = ep.addr().ip_addrs().copied().collect();
    for s in ep.bound_sockets() {
        if s.ip().is_unspecified() {
            let loopback = if s.is_ipv4() {
                SocketAddr::from(([127, 0, 0, 1], s.port()))
            } else {
                SocketAddr::from((std::net::Ipv6Addr::LOCALHOST, s.port()))
            };
            if !addrs.contains(&loopback) {
                addrs.push(loopback);
            }
        }
    }
    let list: Vec<String> = addrs.iter().map(|a| a.to_string()).collect();
    let mut t = format!("{}@{}", ep.id(), list.join(","));
    if let Some(r) = relay {
        t.push('|');
        t.push_str(r);
    }
    t
}

fn parse_ticket(ticket: &str) -> Result<(EndpointAddr, Option<String>), SpikeError> {
    let (main, relay) = match ticket.trim().split_once('|') {
        Some((m, r)) => (m, Some(r.to_string())),
        None => (ticket.trim(), None),
    };
    let (id, addrs) = main
        .split_once('@')
        .ok_or_else(|| SpikeError::Usage("ticket needs <id>@<addrs>".into()))?;
    let id = EndpointId::from_str(id).map_err(|e| SpikeError::Usage(e.to_string()))?;
    let mut parts = Vec::new();
    for a in addrs.split(',').filter(|a| !a.is_empty()) {
        let sa: SocketAddr = a
            .parse()
            .map_err(|_| SpikeError::Usage(format!("bad addr {a}")))?;
        parts.push(TransportAddr::Ip(sa));
    }
    Ok((EndpointAddr::from_parts(id, parts), relay))
}

async fn write_frame<T: serde::Serialize>(s: &mut SendStream, msg: &T) -> Result<(), SpikeError> {
    let frame = encode_frame(msg).map_err(proto)?;
    s.write_all(&frame).await.map_err(net)
}

/// Reads one length-prefixed frame body; `None` on a clean end of stream.
async fn read_frame(r: &mut RecvStream) -> Result<Option<Vec<u8>>, SpikeError> {
    let mut prefix = [0u8; 4];
    match r.read_exact(&mut prefix).await {
        Ok(()) => {}
        Err(iroh::endpoint::ReadExactError::FinishedEarly(0)) => return Ok(None),
        Err(e) => return Err(net(e)),
    }
    let len = frame_len(prefix).map_err(proto)?;
    let mut body = vec![0u8; len];
    r.read_exact(&mut body).await.map_err(net)?;
    Ok(Some(body))
}

async fn read_control(r: &mut RecvStream) -> Result<ControlMessage, SpikeError> {
    let body = read_frame(r)
        .await?
        .ok_or_else(|| SpikeError::Protocol("control stream ended".into()))?;
    decode_control(&body).map_err(proto)
}

fn describe_paths(conn: &Connection) -> (String, Vec<String>) {
    let mut selected = String::from("none");
    let mut all = Vec::new();
    for p in conn.paths().iter() {
        let kind = if p.is_relay() { "relay" } else { "direct" };
        let d = format!("{kind} {:?} rtt {:?}", p.remote_addr(), p.rtt());
        if p.is_selected() {
            selected = d.clone();
        }
        all.push(d);
    }
    (selected, all)
}

#[cfg(feature = "spike-relay")]
mod relay {
    //! In-process relay admitting only endpoint ids listed in a file, standing in for
    //! "registered devices" in the server's database.

    use std::path::PathBuf;
    use std::sync::Arc;

    use iroh_relay::server::{Access, AccessControl, ClientRequest};

    #[derive(Debug)]
    pub(super) struct AllowFile(pub(super) PathBuf);

    impl AccessControl for AllowFile {
        async fn on_connect(&self, request: &ClientRequest) -> Access {
            let id = request.endpoint_id().to_string();
            let allowed = std::fs::read_to_string(&self.0)
                .map(|s| s.lines().any(|l| l.trim() == id))
                .unwrap_or(false);
            if allowed {
                Access::Allow
            } else {
                Access::Deny {
                    reason: Some("not a registered device".into()),
                }
            }
        }
    }

    pub(super) async fn start(
        allow: PathBuf,
    ) -> Result<(iroh::RelayMap, String, iroh_relay::server::Server), super::SpikeError> {
        let (map, url, server) =
            iroh::test_utils::run_relay_server_with_access(false, Arc::new(AllowFile(allow)))
                .await
                .map_err(super::net)?;
        Ok((map, url.to_string(), server))
    }
}

async fn bind(
    accept: bool,
    relay: Option<iroh::RelayMap>,
    ip: bool,
) -> Result<Endpoint, SpikeError> {
    // Minimal = crypto provider only: no n0 DNS/pkarr address lookup, no n0 relays.
    let mut b = Endpoint::builder(presets::Minimal).relay_mode(match relay {
        Some(map) => RelayMode::Custom(map),
        None => RelayMode::Disabled,
    });
    if !ip {
        b = b.clear_ip_transports();
    }
    #[cfg(feature = "spike-relay")]
    {
        // The spike relay uses a self-signed certificate.
        b = b.ca_tls_config(iroh_relay::tls::CaTlsConfig::insecure_skip_verify());
    }
    if accept {
        b = b.alpns(vec![ALPN.to_vec()]);
    }
    b.bind().await.map_err(net)
}

/// Runs the receiving side: binds, reports the ticket through `on_ticket`, accepts one
/// connection, and pulls the offered file.
pub async fn receive(
    opts: RecvOptions,
    on_ticket: impl FnOnce(&str),
) -> Result<SpikeReport, SpikeError> {
    #[cfg(feature = "spike-relay")]
    let relay = match &opts.relay_allow_file {
        Some(allow) => Some(relay::start(allow.clone()).await?),
        None => None,
    };
    #[cfg(not(feature = "spike-relay"))]
    if opts.relay_allow_file.is_some() {
        return Err(SpikeError::Usage(
            "relay mode needs --features spike-relay".into(),
        ));
    }
    #[cfg(feature = "spike-relay")]
    let (relay_map, relay_url) = match &relay {
        Some((map, url, _server)) => (Some(map.clone()), Some(url.clone())),
        None => (None, None),
    };
    #[cfg(not(feature = "spike-relay"))]
    let (relay_map, relay_url): (Option<iroh::RelayMap>, Option<String>) = (None, None);

    let ep = bind(true, relay_map.clone(), !opts.relay_only).await?;
    if let (Some(allow), true) = (&opts.relay_allow_file, relay_map.is_some()) {
        // Register ourselves with the relay, then wait until it accepted us.
        let mut f = tokio::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(allow)
            .await?;
        f.write_all(format!("{}\n", ep.id()).as_bytes()).await?;
        f.sync_all().await?;
        tokio::time::timeout(Duration::from_secs(10), ep.online())
            .await
            .map_err(|_| SpikeError::Net("relay did not accept the receiver".into()))?;
    }
    on_ticket(&make_ticket(&ep, relay_url.as_deref()));

    let incoming = ep
        .accept()
        .await
        .ok_or_else(|| SpikeError::Net("endpoint closed".into()))?;
    let conn = incoming.accept().map_err(net)?.await.map_err(net)?;
    let started = Instant::now();
    let (mut ctl_send, mut ctl_recv) = conn.accept_bi().await.map_err(net)?;
    let offer = match read_control(&mut ctl_recv).await? {
        ControlMessage::Offer(o) => o,
        other => {
            return Err(SpikeError::Protocol(format!(
                "expected offer, got {other:?}"
            )));
        }
    };
    let [file] = offer.files.as_slice() else {
        return Err(SpikeError::Protocol(
            "spike handles exactly one file".into(),
        ));
    };
    let layout = LeafLayout::new(file.size, file.leaf_log2).map_err(proto)?;
    // Spike-grade name handling: keep only the final component.
    let name = Path::new(&file.name)
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.starts_with('.'))
        .ok_or_else(|| SpikeError::Protocol("bad file name".into()))?
        .to_string();
    let final_path = opts.out_dir.join(&name);
    let part_path = opts.out_dir.join(format!("{name}.synkpart"));
    tokio::fs::create_dir_all(&opts.out_dir).await?;
    let part = tokio::fs::File::create(&part_path).await?;
    part.set_len(file.size).await?;
    drop(part);
    write_frame(
        &mut ctl_send,
        &ControlMessage::Accept(Accept {
            transfer_id: offer.transfer_id,
        }),
    )
    .await?;

    let manifest = if layout.leaf_count() >= 2 {
        fetch_manifest(&conn, offer.transfer_id, &layout).await?
    } else {
        Vec::new()
    };
    verify_manifest(&layout, &manifest, &file.root)
        .map_err(|e| SpikeError::Verify(e.to_string()))?;

    let mut batches = VecDeque::new();
    let mut start = 0;
    while start < layout.leaf_count() {
        let end = (start + opts.leaves_per_request.max(1)).min(layout.leaf_count());
        batches.push_back(start..end);
        start = end;
    }
    let queue = Arc::new(Mutex::new(batches));
    let shared = Arc::new(LaneShared {
        transfer_id: offer.transfer_id,
        layout,
        root: file.root,
        manifest,
        part_path: part_path.clone(),
    });
    let mut tasks = tokio::task::JoinSet::new();
    let lanes = opts.lanes.max(1);
    for _ in 0..lanes {
        tasks.spawn(pull_lane(conn.clone(), shared.clone(), queue.clone()));
    }
    let mut paths_seen = Vec::new();
    while let Some(res) = tasks.join_next().await {
        res.map_err(net)??;
        let (_, all) = describe_paths(&conn);
        paths_seen.extend(all);
    }

    // Whole-file check from disk, independent of the per-leaf checks.
    let disk_root = hash_whole_file(&part_path).await?;
    if disk_root != file.root {
        return Err(SpikeError::Verify("whole-file root mismatch".into()));
    }
    tokio::fs::rename(&part_path, &final_path).await?;

    write_frame(
        &mut ctl_send,
        &ControlMessage::Delivered(Delivered {
            transfer_id: offer.transfer_id,
            files: vec![0],
        }),
    )
    .await?;
    match read_control(&mut ctl_recv).await? {
        ControlMessage::DeliveredAck(_) => {}
        other => return Err(SpikeError::Protocol(format!("expected ack, got {other:?}"))),
    }
    let elapsed = started.elapsed();
    let (path, _) = describe_paths(&conn);
    paths_seen.sort();
    paths_seen.dedup();
    conn.close(0u32.into(), b"delivered");
    ep.close().await;
    Ok(SpikeReport {
        file: final_path,
        size: file.size,
        root_hex: hex(file.root.as_bytes()),
        leaves: layout.leaf_count(),
        lanes,
        elapsed,
        path,
        paths_seen,
    })
}

#[derive(Debug)]
struct LaneShared {
    transfer_id: TransferId,
    layout: LeafLayout,
    root: Hash,
    manifest: Vec<u8>,
    part_path: PathBuf,
}

async fn fetch_manifest(
    conn: &Connection,
    transfer_id: TransferId,
    layout: &LeafLayout,
) -> Result<Vec<u8>, SpikeError> {
    let (mut send, mut recv) = conn.open_bi().await.map_err(net)?;
    write_frame(
        &mut send,
        &LaneRequest::Manifest(ManifestRequest {
            transfer_id,
            file_index: 0,
            start: 0,
            end: layout.leaf_count(),
        }),
    )
    .await?;
    send.finish().map_err(net)?;
    let mut hdr = [0u8; FrameHeader::LEN];
    recv.read_exact(&mut hdr).await.map_err(net)?;
    let h = FrameHeader::decode(&hdr).map_err(proto)?;
    if h.kind != FrameKind::Manifest
        || h.index != 0
        || u64::from(h.raw_len) != layout.manifest_len()
        || h.wire_len != h.raw_len
    {
        return Err(SpikeError::Protocol(format!("bad manifest frame {h:?}")));
    }
    let mut cvs = vec![0u8; h.raw_len as usize];
    recv.read_exact(&mut cvs).await.map_err(net)?;
    Ok(cvs)
}

/// One receiver lane: take a batch, request it, verify and write each leaf. Keeps two
/// requests in flight so the lane does not idle for a round trip between batches.
async fn pull_lane(
    conn: Connection,
    s: Arc<LaneShared>,
    queue: Arc<Mutex<VecDeque<Range<u64>>>>,
) -> Result<(), SpikeError> {
    const DEPTH: usize = 2;
    let next_batch = || queue.lock().ok().and_then(|mut q| q.pop_front());
    let Some(first) = next_batch() else {
        return Ok(());
    };
    let (mut send, mut recv) = conn.open_bi().await.map_err(net)?;
    let mut out = tokio::fs::OpenOptions::new()
        .write(true)
        .open(&s.part_path)
        .await?;
    let mut inflight = VecDeque::new();
    let mut pending = Some(first);
    loop {
        while inflight.len() < DEPTH {
            let Some(batch) = pending.take().or_else(next_batch) else {
                break;
            };
            let req = LaneRequest::Leaves(LeafRequest {
                transfer_id: s.transfer_id,
                items: vec![LeafRange {
                    file_index: 0,
                    start: batch.start,
                    end: batch.end,
                }],
                zstd: false,
            });
            write_frame(&mut send, &req).await?;
            inflight.push_back(batch);
        }
        let Some(batch) = inflight.pop_front() else {
            break;
        };
        for index in batch {
            let mut hdr = [0u8; FrameHeader::LEN];
            recv.read_exact(&mut hdr).await.map_err(net)?;
            let h = FrameHeader::decode(&hdr).map_err(proto)?;
            let leaf_len = s
                .layout
                .leaf_len(index)
                .ok_or_else(|| SpikeError::Protocol("leaf out of range".into()))?;
            if h.kind != FrameKind::Leaf
                || h.encoding != Encoding::Raw
                || h.file_index != 0
                || h.index != index
                || u64::from(h.raw_len) != leaf_len
                || h.wire_len != h.raw_len
            {
                return Err(SpikeError::Protocol(format!("unexpected frame {h:?}")));
            }
            let mut data = vec![0u8; leaf_len as usize];
            recv.read_exact(&mut data).await.map_err(net)?;
            let ok = verify_leaf(&s.layout, index, &data, &s.manifest, &s.root)
                .map_err(|e| SpikeError::Verify(e.to_string()))?;
            if !ok {
                return Err(SpikeError::Verify(format!("leaf {index} hash mismatch")));
            }
            out.seek(std::io::SeekFrom::Start(index << s.layout.leaf_log2()))
                .await?;
            out.write_all(&data).await?;
        }
    }
    out.flush().await?;
    out.sync_data().await?;
    send.finish().map_err(net)?;
    Ok(())
}

/// Runs the sending side: hashes the file, dials the ticket, offers, serves lanes until
/// the receiver reports delivery.
///
/// With a relay ticket, `register` appends this endpoint's id to the relay's allow
/// file first (standing in for device registration on the server). Without it the
/// relay must refuse the sender.
pub async fn send(
    ticket: &str,
    path: &Path,
    register: Option<&Path>,
) -> Result<SpikeReport, SpikeError> {
    let (addr, relay_url) = parse_ticket(ticket)?;
    let size = tokio::fs::metadata(path).await?.len();
    let layout = LeafLayout::new(size, LEAF_LOG2_V1).map_err(proto)?;
    let (root, manifest) = hash_tree(path.to_path_buf(), layout).await?;

    #[cfg(feature = "spike-relay")]
    let (relay_map, addr) = match &relay_url {
        Some(url) => {
            let url: iroh::RelayUrl = url.parse().map_err(|e| SpikeError::Usage(format!("{e}")))?;
            // Dial by id + relay only: any direct path must come from hole punching.
            let map = iroh::RelayMap::from_iter([url.clone()]);
            (Some(map), EndpointAddr::new(addr.id).with_relay_url(url))
        }
        None => (None, addr),
    };
    #[cfg(not(feature = "spike-relay"))]
    let relay_map: Option<iroh::RelayMap> = match relay_url {
        Some(_) => {
            return Err(SpikeError::Usage(
                "relay ticket needs --features spike-relay".into(),
            ));
        }
        None => None,
    };

    let uses_relay = relay_map.is_some();
    let ep = bind(false, relay_map, true).await?;
    if uses_relay {
        if let Some(allow) = register {
            let mut f = tokio::fs::OpenOptions::new()
                .append(true)
                .open(allow)
                .await?;
            f.write_all(format!("{}\n", ep.id()).as_bytes()).await?;
            f.sync_all().await?;
        }
        if tokio::time::timeout(Duration::from_secs(8), ep.online())
            .await
            .is_err()
        {
            use iroh::Watcher;
            let reasons: Vec<String> = ep
                .home_relay_status()
                .get()
                .iter()
                .map(|r| match r.auth_denied_reason() {
                    Some(reason) => format!("{}: denied ({reason})", r.url()),
                    None => format!("{}: not connected", r.url()),
                })
                .collect();
            ep.close().await;
            return Err(SpikeError::Net(format!(
                "relay refused this endpoint: {}",
                reasons.join("; ")
            )));
        }
    }
    let conn = ep.connect(addr, ALPN).await.map_err(net)?;
    let started = Instant::now();
    let (mut ctl_send, mut ctl_recv) = conn.open_bi().await.map_err(net)?;
    let transfer_id = TransferId(random_id());
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("file")
        .to_string();
    write_frame(
        &mut ctl_send,
        &ControlMessage::Offer(Offer {
            transfer_id,
            sent_at: unix_now(),
            files: vec![FileEntry {
                name,
                size,
                root,
                leaf_log2: LEAF_LOG2_V1,
                modified_at: None,
            }],
            note: None,
        }),
    )
    .await?;
    match read_control(&mut ctl_recv).await? {
        ControlMessage::Accept(a) if a.transfer_id == transfer_id => {}
        other => {
            return Err(SpikeError::Protocol(format!(
                "expected accept, got {other:?}"
            )));
        }
    }

    let shared = Arc::new(ServeShared {
        layout,
        root,
        manifest,
        path: path.to_path_buf(),
        transfer_id,
    });
    let server = tokio::spawn(serve_lanes(conn.clone(), shared));
    let mut paths_seen = describe_paths(&conn).1;
    match read_control(&mut ctl_recv).await? {
        ControlMessage::Delivered(d) if d.transfer_id == transfer_id => {
            write_frame(
                &mut ctl_send,
                &ControlMessage::DeliveredAck(DeliveredAck {
                    transfer_id,
                    files: d.files,
                }),
            )
            .await?;
        }
        other => return Err(SpikeError::Protocol(format!("unexpected {other:?}"))),
    }
    let elapsed = started.elapsed();
    let (path_desc, all) = describe_paths(&conn);
    paths_seen.extend(all);
    paths_seen.sort();
    paths_seen.dedup();
    // The receiver closes once it has the ack.
    let _ = tokio::time::timeout(Duration::from_secs(5), conn.closed()).await;
    server.abort();
    ep.close().await;
    Ok(SpikeReport {
        file: path.to_path_buf(),
        size,
        root_hex: hex(root.as_bytes()),
        leaves: layout.leaf_count(),
        lanes: 0,
        elapsed,
        path: path_desc,
        paths_seen,
    })
}

#[derive(Debug)]
struct ServeShared {
    layout: LeafLayout,
    root: Hash,
    manifest: Vec<u8>,
    path: PathBuf,
    transfer_id: TransferId,
}

async fn serve_lanes(conn: Connection, s: Arc<ServeShared>) {
    while let Ok((send, recv)) = conn.accept_bi().await {
        let s = s.clone();
        tokio::spawn(async move {
            if let Err(e) = serve_lane(send, recv, s).await {
                eprintln!("spike: lane ended: {e}");
            }
        });
    }
}

async fn serve_lane(
    mut send: SendStream,
    mut recv: RecvStream,
    s: Arc<ServeShared>,
) -> Result<(), SpikeError> {
    let mut file = tokio::fs::File::open(&s.path).await?;
    while let Some(body) = read_frame(&mut recv).await? {
        match decode_lane_request(&body).map_err(proto)? {
            LaneRequest::Manifest(m) => {
                if m.transfer_id != s.transfer_id || m.file_index != 0 {
                    return Err(SpikeError::Protocol("unknown transfer".into()));
                }
                let cvs = s
                    .manifest
                    .get((m.start * CV_LEN) as usize..(m.end * CV_LEN) as usize)
                    .ok_or_else(|| SpikeError::Protocol("manifest range".into()))?;
                let len = u32::try_from(cvs.len()).map_err(proto)?;
                let h = FrameHeader {
                    kind: FrameKind::Manifest,
                    encoding: Encoding::Raw,
                    file_index: 0,
                    index: m.start,
                    raw_len: len,
                    wire_len: len,
                };
                send.write_all(&h.encode()).await.map_err(net)?;
                send.write_all(cvs).await.map_err(net)?;
            }
            LaneRequest::Leaves(req) => {
                if req.transfer_id != s.transfer_id {
                    return Err(SpikeError::Protocol("unknown transfer".into()));
                }
                for item in req.items {
                    for index in item.start..item.end {
                        let range = s
                            .layout
                            .leaf_range(index)
                            .ok_or_else(|| SpikeError::Protocol("leaf range".into()))?;
                        let mut data = vec![0u8; (range.end - range.start) as usize];
                        file.seek(std::io::SeekFrom::Start(range.start)).await?;
                        file.read_exact(&mut data).await?;
                        // The sender re-checks every leaf against its own manifest, so
                        // a file changed on disk is detected instead of sent.
                        let ok = verify_leaf(&s.layout, index, &data, &s.manifest, &s.root)
                            .map_err(|e| SpikeError::Verify(e.to_string()))?;
                        if !ok {
                            return Err(SpikeError::Verify("source file changed".into()));
                        }
                        let len = u32::try_from(data.len()).map_err(proto)?;
                        let h = FrameHeader {
                            kind: FrameKind::Leaf,
                            encoding: Encoding::Raw,
                            file_index: item.file_index,
                            index,
                            raw_len: len,
                            wire_len: len,
                        };
                        send.write_all(&h.encode()).await.map_err(net)?;
                        send.write_all(&data).await.map_err(net)?;
                    }
                }
            }
        }
    }
    send.finish().map_err(net)?;
    Ok(())
}

/// Reads the file once, leaf by leaf, building the root and manifest.
async fn hash_tree(path: PathBuf, layout: LeafLayout) -> Result<(Hash, Vec<u8>), SpikeError> {
    tokio::task::spawn_blocking(move || {
        use std::io::Read;
        let mut f = std::fs::File::open(&path)?;
        let mut b = TreeBuilder::new(layout);
        let mut buf = vec![0u8; layout.leaf_size() as usize];
        for i in 0..layout.leaf_count() {
            let len = layout.leaf_len(i).unwrap_or(0) as usize;
            f.read_exact(&mut buf[..len])?;
            b.push_leaf(&buf[..len])
                .map_err(|e| SpikeError::Verify(e.to_string()))?;
        }
        b.finish().map_err(|e| SpikeError::Verify(e.to_string()))
    })
    .await
    .map_err(net)?
}

/// Plain streaming BLAKE3 of a whole file.
async fn hash_whole_file(path: &Path) -> Result<Hash, SpikeError> {
    let path = path.to_path_buf();
    tokio::task::spawn_blocking(move || {
        use std::io::Read;
        let mut f = std::fs::File::open(&path)?;
        let mut h = blake3::Hasher::new();
        let mut buf = vec![0u8; 1 << 20];
        loop {
            let n = f.read(&mut buf)?;
            if n == 0 {
                break;
            }
            h.update(&buf[..n]);
        }
        Ok(Hash(*h.finalize().as_bytes()))
    })
    .await
    .map_err(net)?
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Spike-grade id: BLAKE3 of time and a fresh iroh key (no extra RNG dependency).
fn random_id() -> [u8; 16] {
    let key = iroh::SecretKey::generate();
    let mut h = blake3::Hasher::new();
    h.update(&key.to_bytes());
    h.update(&unix_now().to_be_bytes());
    let mut out = [0u8; 16];
    out.copy_from_slice(&h.finalize().as_bytes()[..16]);
    out
}
