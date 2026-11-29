//! Networking layer of the engine (`docs/PROTOCOL.md` §2, §4.1).
//!
//! This module is the only place in the whole codebase allowed to import
//! `iroh` (or any iroh-* crate). Everything else talks to the network through
//! the types this module exposes ([`Node`], [`Conn`], [`SendHalf`], [`RecvHalf`]), so
//! iroh can be upgraded or replaced here without touching the rest of the engine, the
//! FFI surface, or the server.
//!
//! - Endpoint: `presets::Minimal` (no n0 services, no public address lookup), identity =
//!   the transport key, ALPN `synk/1`, relay off unless a Synk relay URL is configured.
//! - Contact check: [`EndpointHooks`] refuse dialling a non-contact and close any
//!   connection whose authenticated remote id is not a contact's transport key with
//!   close code [`CloseCode::NotContact`]. `Hello` then binds the id to the pinned device
//!   key (engine, `session`).
//! - Route: the selected path of the connection (`is_ip` → Direct, `is_relay` →
//!   Relayed), re-read on every path event.
//!
//! Test fault injection ([`NetFaults`], test builds only): cut the connection when the
//! bytes read by an endpoint cross chosen offsets.
//!
//! Transport settings come from [`TransportTuning`] (PROTOCOL §2 "Transport tuning"):
//! keep-alive every 2 s on the connection and 1 s on each path; a silent path is
//! dropped after 3 s when another one (the relay) is left, and the connection after
//! 15 s, so a peer that vanished without closing (process kill, power loss) is noticed
//! within about 15 s unless it reconnects first, which replaces the old connection at
//! once (engine `session`). noq never times out sooner than 3 × PTO, so slow,
//! high-latency links (the `edge` profile) are not cut by these values. The selected
//! path's statistics ([`Conn::path_sample`]) feed the engine's adaptive policy.
//!
//! [`Node::address_losses`] tells the engine when one of this endpoint's addresses is
//! gone, so it can replace connections it accepted (only a dialling side can move a
//! QUIC connection to a new address).
//!
//! `Endpoint::network_change` is exposed for the platform layer (task 17: Android
//! reports connectivity changes that iroh cannot see from native code).

pub mod guest_http;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use iroh::endpoint::{
    AfterHandshakeOutcome, BeforeConnectOutcome, ConnectError, Connection, ConnectionError,
    ControllerFactory, EndpointHooks, IdleTimeout, Incoming, PathEventStream, PathId,
    QuicTransportConfig, ReadError, ReadExactError, RecvStream, SendStream, VarInt, WriteError,
    presets,
};
use iroh::{Endpoint, EndpointAddr, PublicKey, RelayMode, RelayUrl, SecretKey, TransportAddr};
use n0_future::StreamExt;
use synk_proto::ALPN;
use synk_proto::api::PeerAddr;
use synk_proto::identity::TransportKey;

use crate::contacts::ContactPolicy;
use crate::events::Route;
use crate::identity::TransportSecret;

/// Application close codes (`docs/PROTOCOL.md` §4.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseCode {
    /// Normal close.
    Normal = 0,
    /// The peer is not a contact.
    NotContact = 1,
    /// No common protocol version.
    ProtocolVersion = 2,
    /// Bad `Hello` (certificate, order, or encoding).
    BadHello = 3,
}

impl CloseCode {
    fn from_code(code: u64) -> Option<Self> {
        match code {
            0 => Some(Self::Normal),
            1 => Some(Self::NotContact),
            2 => Some(Self::ProtocolVersion),
            3 => Some(Self::BadHello),
            _ => None,
        }
    }
}

/// Network failures. Detail strings never contain keys or payload bytes.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum NetError {
    /// The endpoint could not be created.
    #[error("could not start the network endpoint: {0}")]
    Bind(String),
    /// A peer address could not be parsed.
    #[error("bad peer address: {0}")]
    BadAddress(String),
    /// Dialling failed before a connection existed (unreachable, timed out, refused).
    #[error("could not connect: {0}")]
    Connect(String),
    /// The peer (or this side) closed the connection with an application close code.
    #[error("connection closed with code {code}: {reason}")]
    Closed {
        /// Raw close code.
        code: u64,
        /// Close reason text from the closer.
        reason: String,
    },
    /// The connection was lost (timeout, reset, network gone).
    #[error("connection lost: {0}")]
    Lost(String),
    /// The peer reset a stream.
    #[error("stream reset by peer")]
    StreamReset,
    /// A stream ended in the middle of a frame.
    #[error("stream ended early")]
    Truncated,
}

impl NetError {
    /// The [`CloseCode`] if the connection was closed with a known application code.
    pub fn close_code(&self) -> Option<CloseCode> {
        match self {
            NetError::Closed { code, .. } => CloseCode::from_code(*code),
            _ => None,
        }
    }
}

fn from_connection_error(e: &ConnectionError) -> NetError {
    match e {
        ConnectionError::ApplicationClosed(close) => NetError::Closed {
            code: close.error_code.into_inner(),
            reason: String::from_utf8_lossy(&close.reason).into_owned(),
        },
        other => NetError::Lost(other.to_string()),
    }
}

fn from_read_error(e: &ReadError) -> NetError {
    match e {
        ReadError::Reset(_) => NetError::StreamReset,
        ReadError::ConnectionLost(c) => from_connection_error(c),
        other => NetError::Lost(other.to_string()),
    }
}

fn from_write_error(e: &WriteError) -> NetError {
    match e {
        WriteError::Stopped(_) => NetError::StreamReset,
        WriteError::ConnectionLost(c) => from_connection_error(c),
        other => NetError::Lost(other.to_string()),
    }
}

fn from_connect_error(e: &ConnectError) -> NetError {
    match e {
        ConnectError::Connection { source, .. } => from_connection_error(source),
        ConnectError::Connecting { source, .. } => match source {
            iroh::endpoint::ConnectingError::ConnectionError { source, .. } => {
                from_connection_error(source)
            }
            other => NetError::Connect(other.to_string()),
        },
        other => NetError::Connect(other.to_string()),
    }
}

fn transport_key(id: &PublicKey) -> TransportKey {
    TransportKey(*id.as_bytes())
}

/// Refuses connections to and from anyone who is not a contact (PROTOCOL §2).
#[derive(Debug)]
struct ContactHooks {
    contacts: Arc<dyn ContactPolicy>,
}

impl EndpointHooks for ContactHooks {
    async fn before_connect<'a>(
        &'a self,
        remote_addr: &'a EndpointAddr,
        _alpn: &'a [u8],
    ) -> BeforeConnectOutcome {
        let remote = transport_key(&remote_addr.id);
        match self.contacts.check_transport(&remote).await {
            Some(_) => BeforeConnectOutcome::Accept,
            None => BeforeConnectOutcome::Reject,
        }
    }

    async fn after_handshake<'a>(&'a self, conn: &'a Connection) -> AfterHandshakeOutcome {
        // May ask the server on a miss (a contact that just rotated its keys).
        let remote = transport_key(&conn.remote_id());
        match self.contacts.check_transport(&remote).await {
            Some(_) => AfterHandshakeOutcome::accept(),
            None => AfterHandshakeOutcome::Reject {
                error_code: VarInt::from_u32(CloseCode::NotContact as u32),
                reason: b"not a contact".to_vec(),
            },
        }
    }
}

/// Congestion controller of every connection (PROTOCOL §2 "Transport tuning").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Congestion {
    /// CUBIC (RFC 9438), noq's default. Loss-based: under random loss its window
    /// follows the Mathis limit (≈ 1.2 × MSS / (RTT × √loss)), which is what bounds
    /// `4g` (1 %) and `lossy-wifi` (8 % bursty) in the task 11 baseline.
    #[default]
    Cubic,
    /// NewReno (RFC 9002), the reference loss-based controller.
    NewReno,
    /// BBRv3: model-based, much less sensitive to random loss. Marked experimental in
    /// noq 1.4.0; available for measurements (`--tuning congestion=bbr`) and not the
    /// default until the network-testing profiles say so.
    Bbr,
}

/// QUIC transport settings of the endpoint (PROTOCOL §2 "Transport tuning").
///
/// Defaults are conservative and chosen for the network-testing profiles; task 19 tunes
/// them with measurements.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TransportTuning {
    /// Keep-alive after this much silence on the connection. 2 s: costs one small
    /// packet per 2 s only while nothing else is sent (iroh's default is 5 s), and
    /// several fit in `idle_timeout`.
    pub keep_alive: Duration,
    /// Keep-alive after this much silence on each path. 1 s: three fit in `path_idle`,
    /// so a few lost packets (5 % loss on `edge`) never abandon a healthy idle path.
    pub path_keep_alive: Duration,
    /// A path that received nothing for this long is abandoned when another path is
    /// left (the relay): this is how long a dead direct path holds a transfer up before
    /// the relay carries it. 3 s (task 5: 6 s; iroh: 15 s). noq waits at least 3 × PTO
    /// anyway, so a link whose round trip balloons (`edge`, 500 ms plus queueing) is not
    /// cut early, and noq never abandons the last path this way: a direct-only
    /// connection is ended by `idle_timeout` alone, so short outages (`flapping`, 5 s)
    /// do not cost it.
    pub path_idle: Duration,
    /// The connection closes after this long without receiving anything on any path.
    /// 15 s (task 5: 8 s; iroh: 30 s): when the relay is the only working path its leg
    /// is TCP, and TCP under bursty loss backs off its retransmissions (200 ms doubling:
    /// 6 lost in a row stall it for about 12.6 s); the connection must outlive that. A
    /// peer that vanished is noticed this late at worst; a restarted one replaces the
    /// connection at once, and so does a peer that gave up on it (engine `session`).
    pub idle_timeout: Duration,
    /// Flow-control credit per stream (one lane). 2 MiB: a lane's whole pipeline of the
    /// largest default request (2 × 4 leaves) is on the wire without waiting for a
    /// window update; above the bandwidth-delay product of every profile per lane.
    pub stream_receive_window: u64,
    /// Flow-control credit for the whole connection. 16 MiB: twice the in-flight cap of
    /// a pull (32 leaves, 8 MiB) plus manifests, and a bound on what a peer can make
    /// this side buffer (noq's default is unlimited).
    pub receive_window: u64,
    /// Bytes sent and not yet acknowledged, per connection. 16 MiB, matching the
    /// receive window (noq's default is 10 MB).
    pub send_window: u64,
    /// Congestion controller. CUBIC (noq's default) until BBR is measured.
    pub congestion: Congestion,
}

impl Default for TransportTuning {
    fn default() -> Self {
        Self {
            keep_alive: Duration::from_secs(2),
            path_keep_alive: Duration::from_secs(1),
            path_idle: Duration::from_secs(3),
            idle_timeout: Duration::from_secs(15),
            stream_receive_window: 2 << 20,
            receive_window: 16 << 20,
            send_window: 16 << 20,
            congestion: Congestion::Cubic,
        }
    }
}

impl TransportTuning {
    /// The iroh transport configuration (iroh's multipath and NAT-traversal settings
    /// kept).
    fn quic_config(&self) -> Result<QuicTransportConfig, NetError> {
        let bad = |what: &str| NetError::Bind(format!("transport tuning: {what} out of range"));
        let idle = IdleTimeout::try_from(self.idle_timeout).map_err(|_| bad("idle_timeout"))?;
        let stream =
            VarInt::from_u64(self.stream_receive_window).map_err(|_| bad("stream window"))?;
        let conn = VarInt::from_u64(self.receive_window).map_err(|_| bad("receive window"))?;
        if self.keep_alive.is_zero() || self.keep_alive >= self.idle_timeout {
            return Err(bad("keep_alive"));
        }
        if self.path_keep_alive.is_zero() || self.path_keep_alive >= self.path_idle {
            return Err(bad("path_keep_alive"));
        }
        let congestion: Arc<dyn ControllerFactory + Send + Sync> = match self.congestion {
            Congestion::Cubic => Arc::new(noq_proto::congestion::CubicConfig::default()),
            Congestion::NewReno => Arc::new(noq_proto::congestion::NewRenoConfig::default()),
            Congestion::Bbr => Arc::new(noq_proto::congestion::Bbr3Config::default()),
        };
        Ok(QuicTransportConfig::builder()
            .keep_alive_interval(self.keep_alive)
            .default_path_keep_alive_interval(self.path_keep_alive)
            .default_path_max_idle_timeout(self.path_idle)
            .max_idle_timeout(Some(idle))
            .stream_receive_window(stream)
            .receive_window(conn)
            .send_window(self.send_window)
            .congestion_controller_factory(congestion)
            .build())
    }
}

/// Network settings for [`Node::bind`].
#[derive(Debug, Clone)]
pub(crate) struct NetConfig {
    /// Transport identity.
    pub secret: TransportSecret,
    /// Synk relay URL; `None` = no relay (direct only).
    pub relay_url: Option<String>,
    /// Contact check for the endpoint hooks.
    pub contacts: Arc<dyn ContactPolicy>,
    /// QUIC transport settings.
    pub transport: TransportTuning,
    /// No IP transports: every path goes through the relay (task 22; a network where
    /// direct UDP is blocked, and the relayed-route tests).
    pub relay_only: bool,
    /// How long `bind` waits for the relay to accept this endpoint.
    pub relay_wait: Duration,
    /// Test-only switches.
    #[cfg(test)]
    pub test: NetTestOptions,
}

/// Test-only endpoint switches.
#[cfg(test)]
#[derive(Debug, Clone, Default)]
pub(crate) struct NetTestOptions {
    /// No IP transports: every path goes through the relay.
    pub relay_only: bool,
    /// Accept the test relay's self-signed certificate.
    pub insecure_relay_tls: bool,
    /// Connection cuts at chosen byte offsets of what this endpoint reads.
    pub faults: Option<Arc<NetFaults>>,
}

/// Fault injection for tests: drops the connection when the bytes this endpoint has
/// read from its streams (all connections, control and lanes) cross the next offset in
/// `cuts`. The read that crosses the offset fails as a lost connection and its bytes
/// are discarded, like a link that dies in the middle of a leaf.
#[cfg(test)]
#[derive(Debug, Default)]
pub(crate) struct NetFaults {
    read: std::sync::atomic::AtomicU64,
    cuts: std::sync::Mutex<std::collections::VecDeque<u64>>,
    done: std::sync::atomic::AtomicU64,
}

#[cfg(test)]
impl NetFaults {
    /// Cuts the connection at each of these read offsets (ascending).
    pub(crate) fn cut_at(&self, offsets: impl IntoIterator<Item = u64>) {
        let mut cuts = self
            .cuts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cuts.extend(offsets);
        cuts.make_contiguous().sort_unstable();
    }

    /// Cuts made so far.
    pub(crate) fn cuts_done(&self) -> u64 {
        self.done.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Counts `n` bytes read; true if the connection must be cut now.
    fn on_read(&self, n: usize) -> bool {
        use std::sync::atomic::Ordering;
        let total = self.read.fetch_add(n as u64, Ordering::SeqCst) + n as u64;
        let mut cuts = self
            .cuts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if cuts.front().is_some_and(|c| *c <= total) {
            // One cut per crossing, however many offsets the read passed.
            while cuts.front().is_some_and(|c| *c <= total) {
                cuts.pop_front();
            }
            self.done.fetch_add(1, Ordering::SeqCst);
            return true;
        }
        false
    }
}

#[cfg(test)]
impl NetTestOptions {
    fn apply(self, mut builder: iroh::endpoint::Builder) -> iroh::endpoint::Builder {
        if self.relay_only {
            builder = builder.clear_ip_transports();
        }
        if self.insecure_relay_tls {
            builder = builder.ca_tls_config(iroh::tls::CaTlsConfig::insecure_skip_verify());
        }
        builder
    }
}

/// This device's endpoint.
#[derive(Debug, Clone)]
pub struct Node {
    ep: Endpoint,
    /// The configured relay, if any.
    relay: Option<RelayUrl>,
    #[cfg(test)]
    faults: Option<Arc<NetFaults>>,
}

impl Node {
    /// Binds the endpoint. With a relay URL, waits up to `relay_wait` (0 = not at all)
    /// for the relay to accept this endpoint. Nothing needs that wait: dials go out on
    /// direct addresses at once whatever the relay does, and [`Node::addr`] names the
    /// configured relay before it is connected. It only makes the first status a
    /// settled one. The relay never makes this fail: unreachable (the server is away)
    /// or refusing this device ("not a registered device", or its access check is
    /// down), the endpoint runs without it, iroh keeps trying with backoff, and
    /// [`Node::status`] reports [`RelayState::Connecting`] or [`RelayState::Refused`].
    ///
    /// Why not wait by default: the relay is "online" only after iroh's first net
    /// report, which waits up to 3 s for QUIC address discovery on the relay's UDP port
    /// (more where UDP is blocked); a send started right after start-up would pay that
    /// before its first byte (task 11 baseline: about 3 s with a relay configured).
    pub(crate) async fn bind(cfg: NetConfig) -> Result<Self, NetError> {
        let relay = match &cfg.relay_url {
            Some(url) => Some(
                url.parse::<RelayUrl>()
                    .map_err(|e| NetError::BadAddress(e.to_string()))?,
            ),
            None => None,
        };
        let builder = Endpoint::builder(presets::Minimal)
            .secret_key(SecretKey::from_bytes(&cfg.secret.to_bytes()))
            .alpns(vec![ALPN.to_vec()])
            .transport_config(cfg.transport.quic_config()?)
            .relay_mode(match &relay {
                Some(url) => RelayMode::custom([url.clone()]),
                None => RelayMode::Disabled,
            })
            .hooks(ContactHooks {
                contacts: cfg.contacts.clone(),
            });
        let builder = if cfg.relay_only {
            builder.clear_ip_transports()
        } else {
            builder
        };
        #[cfg(test)]
        let faults = cfg.test.faults.clone();
        #[cfg(test)]
        let builder = cfg.test.apply(builder);
        let ep = builder
            .bind()
            .await
            .map_err(|e| NetError::Bind(e.to_string()))?;
        if relay.is_some() && !cfg.relay_wait.is_zero() {
            use iroh::Watcher;
            // Until connected, explicitly refused, or out of time; whichever is first.
            let mut statuses = ep.home_relay_status().stream();
            let refused = async {
                while let Some(s) = statuses.next().await {
                    if s.iter().any(|r| r.auth_denied_reason().is_some()) {
                        break;
                    }
                }
            };
            let _ = tokio::time::timeout(cfg.relay_wait, async {
                tokio::select! {
                    () = ep.online() => {}
                    () = refused => {}
                }
            })
            .await;
        }
        Ok(Self {
            ep,
            relay,
            #[cfg(test)]
            faults,
        })
    }

    /// The transport key (endpoint id).
    pub fn transport_key(&self) -> TransportKey {
        transport_key(&self.ep.id())
    }

    /// Current address for brokering: endpoint id, home relay (the configured one
    /// until iroh has chosen it: there is only one), direct addresses (plus loopback for
    /// wildcard sockets, so two processes on one machine find each other).
    pub fn addr(&self) -> PeerAddr {
        let addr = self.ep.addr();
        let mut direct: Vec<SocketAddr> = addr.ip_addrs().copied().collect();
        for s in self.ep.bound_sockets() {
            if s.ip().is_unspecified() {
                let loopback = if s.is_ipv4() {
                    SocketAddr::from(([127, 0, 0, 1], s.port()))
                } else {
                    SocketAddr::from((std::net::Ipv6Addr::LOCALHOST, s.port()))
                };
                if !direct.contains(&loopback) {
                    direct.push(loopback);
                }
            }
        }
        PeerAddr {
            transport_key: self.transport_key(),
            relay_url: addr
                .relay_urls()
                .next()
                .or(self.relay.as_ref())
                .map(|u| u.to_string()),
            direct_addrs: direct.iter().map(SocketAddr::to_string).collect(),
        }
    }

    /// Dials a peer and completes the QUIC/TLS handshake.
    pub(crate) async fn dial(&self, addr: &PeerAddr) -> Result<Conn, NetError> {
        let id = PublicKey::from_bytes(addr.transport_key.as_bytes())
            .map_err(|e| NetError::BadAddress(e.to_string()))?;
        let mut parts = Vec::new();
        for a in &addr.direct_addrs {
            match a.parse::<SocketAddr>() {
                Ok(sa) => parts.push(TransportAddr::Ip(sa)),
                Err(_) => return Err(NetError::BadAddress(format!("bad socket address {a}"))),
            }
        }
        let mut target = EndpointAddr::from_parts(id, parts);
        if let Some(url) = &addr.relay_url {
            let url = url
                .parse::<RelayUrl>()
                .map_err(|e| NetError::BadAddress(e.to_string()))?;
            target = target.with_relay_url(url);
        }
        let conn = self
            .ep
            .connect(target, ALPN)
            .await
            .map_err(|e| from_connect_error(&e))?;
        Ok(Conn {
            inner: conn,
            #[cfg(test)]
            faults: self.faults.clone(),
        })
    }

    /// Waits for the next incoming connection attempt; `None` once the endpoint closed.
    pub(crate) async fn accept(&self) -> Option<IncomingConn> {
        self.ep.accept().await.map(|incoming| IncomingConn {
            incoming,
            #[cfg(test)]
            faults: self.faults.clone(),
        })
    }

    /// Closes every connection and the endpoint.
    pub(crate) async fn close(&self) {
        self.ep.close().await;
    }
}

/// A connection attempt that has not finished its handshake.
#[derive(Debug)]
pub(crate) struct IncomingConn {
    incoming: Incoming,
    #[cfg(test)]
    faults: Option<Arc<NetFaults>>,
}

impl IncomingConn {
    /// Completes the handshake (the contact hook runs here).
    pub(crate) async fn finish(self) -> Result<Conn, NetError> {
        let accepting = self
            .incoming
            .accept()
            .map_err(|e| from_connection_error(&e))?;
        let conn = accepting
            .await
            .map_err(|e| NetError::Connect(e.to_string()))?;
        Ok(Conn {
            inner: conn,
            #[cfg(test)]
            faults: self.faults,
        })
    }
}

/// An authenticated connection to a contact's device.
#[derive(Debug, Clone)]
pub(crate) struct Conn {
    inner: Connection,
    #[cfg(test)]
    faults: Option<Arc<NetFaults>>,
}

impl Conn {
    /// The peer's authenticated transport key.
    pub(crate) fn remote(&self) -> TransportKey {
        transport_key(&self.inner.remote_id())
    }

    /// Opens a bidirectional stream.
    pub(crate) async fn open(&self) -> Result<(SendHalf, RecvHalf), NetError> {
        let (s, r) = self
            .inner
            .open_bi()
            .await
            .map_err(|e| from_connection_error(&e))?;
        Ok((SendHalf(s), self.recv_half(r)))
    }

    /// Accepts the next bidirectional stream the peer opened.
    pub(crate) async fn accept(&self) -> Result<(SendHalf, RecvHalf), NetError> {
        let (s, r) = self
            .inner
            .accept_bi()
            .await
            .map_err(|e| from_connection_error(&e))?;
        Ok((SendHalf(s), self.recv_half(r)))
    }

    fn recv_half(&self, stream: RecvStream) -> RecvHalf {
        RecvHalf {
            stream,
            #[cfg(test)]
            faults: self.faults.clone().map(|f| (self.inner.clone(), f)),
        }
    }

    /// Closes the connection with an application code.
    pub(crate) fn close(&self, code: CloseCode, reason: &str) {
        self.inner
            .close(VarInt::from_u32(code as u32), reason.as_bytes());
    }

    /// Resolves when the connection is closed, with the reason.
    pub(crate) async fn closed(&self) -> NetError {
        from_connection_error(&self.inner.closed().await)
    }

    /// Route of the currently selected path, if any path is selected.
    pub(crate) fn route(&self) -> Option<Route> {
        let paths = self.inner.paths();
        let selected = paths.iter().find(|p| p.is_selected())?;
        if selected.is_relay() {
            Some(Route::Relayed)
        } else if selected.is_ip() {
            Some(Route::Direct)
        } else {
            None
        }
    }

    /// Statistics of the currently selected path, if any path is selected. The counters
    /// are cumulative for that path; callers take differences between samples.
    pub(crate) fn path_sample(&self) -> Option<PathSample> {
        let paths = self.inner.paths();
        let selected = paths.iter().find(|p| p.is_selected())?;
        let stats = selected.stats();
        Some(PathSample {
            path: PathKey(selected.id()),
            relayed: selected.is_relay(),
            rtt: stats.rtt,
            received_bytes: stats.udp_rx.bytes,
            sent_packets: stats.sent_packets,
            lost_packets: stats.lost_packets,
            congestion_events: stats.congestion_events,
        })
    }

    /// Notifications of path changes (open, close, selection).
    pub(crate) fn path_changes(&self) -> PathChanges {
        PathChanges(self.inner.path_events())
    }

    /// True when this side dialled the connection.
    pub(crate) fn is_dialer(&self) -> bool {
        matches!(self.inner.side(), iroh::endpoint::Side::Client)
    }
}

/// Identifies one path of a connection (opaque outside this module).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PathKey(PathId);

/// What noq reports for the selected path (iroh 1.4.1 `Path::stats`, noq `PathStats`).
///
/// The packet counters are this side's: `lost_packets` counts packets *this* side sent
/// that were declared lost. On the receiver of a transfer those are mostly requests and
/// flow-control updates, so loss is seen in the reverse direction only (and assumed
/// symmetric by the adaptive policy).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PathSample {
    /// Which path is selected.
    pub path: PathKey,
    /// The path goes through the relay.
    pub relayed: bool,
    /// Smoothed round-trip time estimate.
    pub rtt: Duration,
    /// UDP payload bytes received on this path so far.
    pub received_bytes: u64,
    /// Ack-eliciting packets sent on this path so far.
    pub sent_packets: u64,
    /// Of those, declared lost.
    pub lost_packets: u64,
    /// Congestion events so far.
    pub congestion_events: u64,
}

/// Path change notifications for one connection.
#[derive(Debug)]
pub(crate) struct PathChanges(PathEventStream);

impl PathChanges {
    /// Waits for the next change; `false` once the connection is closed.
    pub(crate) async fn next(&mut self) -> bool {
        self.0.next().await.is_some()
    }
}

/// Sending half of a stream.
#[derive(Debug)]
pub(crate) struct SendHalf(SendStream);

impl SendHalf {
    /// Writes all of `buf`.
    pub(crate) async fn write_all(&mut self, buf: &[u8]) -> Result<(), NetError> {
        self.0
            .write_all(buf)
            .await
            .map_err(|e| from_write_error(&e))
    }

    /// Ends the stream cleanly after the written data.
    pub(crate) fn finish(&mut self) {
        // Already finished or reset: nothing left to do.
        let _ = self.0.finish();
    }
}

/// Receiving half of a stream.
#[derive(Debug)]
pub(crate) struct RecvHalf {
    stream: RecvStream,
    #[cfg(test)]
    faults: Option<(Connection, Arc<NetFaults>)>,
}

impl RecvHalf {
    /// Test fault injection: counts the bytes just read and cuts the connection when a
    /// configured offset was crossed.
    #[cfg(test)]
    fn injected_cut(&self, n: usize) -> Result<(), NetError> {
        if let Some((conn, faults)) = &self.faults
            && faults.on_read(n)
        {
            conn.close(
                VarInt::from_u32(CloseCode::Normal as u32),
                b"fault injection",
            );
            return Err(NetError::Lost("fault injection".into()));
        }
        Ok(())
    }

    /// Fills `buf` completely.
    pub(crate) async fn read_exact(&mut self, buf: &mut [u8]) -> Result<(), NetError> {
        match self.stream.read_exact(buf).await {
            Ok(()) => {
                #[cfg(test)]
                self.injected_cut(buf.len())?;
                Ok(())
            }
            Err(ReadExactError::FinishedEarly(_)) => Err(NetError::Truncated),
            Err(ReadExactError::ReadError(e)) => Err(from_read_error(&e)),
        }
    }

    /// Fills `buf` completely, or returns `false` if the stream ended cleanly before its
    /// first byte (end of a frame sequence).
    pub(crate) async fn read_exact_or_end(&mut self, buf: &mut [u8]) -> Result<bool, NetError> {
        match self.stream.read_exact(buf).await {
            Ok(()) => {
                #[cfg(test)]
                self.injected_cut(buf.len())?;
                Ok(true)
            }
            Err(ReadExactError::FinishedEarly(0)) => Ok(false),
            Err(ReadExactError::FinishedEarly(_)) => Err(NetError::Truncated),
            Err(ReadExactError::ReadError(e)) => Err(from_read_error(&e)),
        }
    }
}

// --- Network status for the server link (task 22): presence publishing, relay state ---

/// Connection state of the Synk relay for this endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RelayState {
    /// No relay configured (direct paths only; the device is never "online" for the
    /// server, which counts relay connections).
    Disabled,
    /// Connecting or reconnecting to the relay.
    Connecting,
    /// Connected: the device is online for its contacts and reachable through the relay.
    Connected,
    /// The relay refused this device, with the relay's reason. The Synk relay answers
    /// "not a registered device" when the transport key is not the current key of a
    /// registered device (not registered yet, rotated elsewhere, or released). iroh keeps
    /// retrying with backoff; it will not succeed with the same key.
    Refused(String),
}

/// What the server link needs to know about this endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetStatus {
    /// The address to publish (`PUT /v1/presence`).
    pub addr: PeerAddr,
    /// The relay connection.
    pub relay: RelayState,
}

/// Notifications of changes of [`NetStatus`] (addresses or relay connection).
pub struct NetChanges {
    addr: std::pin::Pin<Box<dyn n0_future::Stream<Item = ()> + Send>>,
    relay: std::pin::Pin<Box<dyn n0_future::Stream<Item = ()> + Send>>,
}

impl std::fmt::Debug for NetChanges {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("NetChanges")
    }
}

impl NetChanges {
    /// Waits for the next change; `false` once the endpoint is gone.
    pub async fn changed(&mut self) -> bool {
        tokio::select! {
            a = self.addr.next() => a.is_some(),
            r = self.relay.next() => r.is_some(),
        }
    }
}

/// Notifications that an address of one of this device's own network interfaces is
/// gone: the device left a network, or its address on it changed
/// ([`Node::address_losses`]).
pub(crate) struct AddressLosses {
    addrs: std::pin::Pin<Box<dyn n0_future::Stream<Item = Vec<std::net::IpAddr>> + Send>>,
    /// The advertised addresses that belonged to a local interface when last seen.
    local: Vec<std::net::IpAddr>,
}

impl std::fmt::Debug for AddressLosses {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AddressLosses")
    }
}

/// True if `ip` is an address of one of this device's interfaces: a socket can be
/// bound to it. Addresses learned from outside (QUIC address discovery behind a NAT,
/// a port mapping) cannot, so a net report that misses one is never taken for a lost
/// network.
fn is_interface_addr(ip: std::net::IpAddr) -> bool {
    std::net::UdpSocket::bind(SocketAddr::new(ip, 0)).is_ok()
}

impl AddressLosses {
    /// Waits until an interface address that was advertised is gone from the
    /// advertised addresses and from the interfaces; `false` once the endpoint closed.
    /// New addresses alone are no loss (a second network joined).
    pub(crate) async fn next(&mut self) -> bool {
        while let Some(now) = self.addrs.next().await {
            let lost = self
                .local
                .iter()
                .any(|ip| !now.contains(ip) && !is_interface_addr(*ip));
            self.local = now
                .into_iter()
                .filter(|ip| is_interface_addr(*ip))
                .collect();
            if lost {
                return true;
            }
        }
        false
    }
}

impl Node {
    /// Losses of this device's interface addresses from now on.
    ///
    /// iroh notices interface and address changes itself (netlink, the system's route
    /// socket; Android needs [`Node::network_change`]) and lets the paths a *dialling*
    /// side has move to the new address. An accepting side cannot open paths (QUIC
    /// multipath: only the client may), so its peer keeps sending to the old address;
    /// the engine then dials the peer to replace such connections (engine `session`).
    /// Without a relay the advertised addresses update at once; with one, after iroh's
    /// next net report.
    pub(crate) fn address_losses(&self) -> AddressLosses {
        use iroh::Watcher;
        let ips = |addr: &EndpointAddr| -> Vec<std::net::IpAddr> {
            addr.ip_addrs().map(SocketAddr::ip).collect()
        };
        let mut watcher = self.ep.watch_addr();
        let local = ips(&watcher.get())
            .into_iter()
            .filter(|ip| is_interface_addr(*ip))
            .collect();
        AddressLosses {
            addrs: Box::pin(watcher.stream_updates_only().map(move |a| ips(&a))),
            local,
        }
    }

    /// Current address and relay connection.
    pub(crate) fn status(&self) -> NetStatus {
        use iroh::Watcher;
        let relay = if self.relay.is_none() {
            RelayState::Disabled
        } else {
            let statuses = self.ep.home_relay_status().get();
            if statuses.iter().any(|s| s.is_connected()) {
                RelayState::Connected
            } else if let Some(reason) = statuses.iter().find_map(|s| s.auth_denied_reason()) {
                RelayState::Refused(reason.to_owned())
            } else {
                RelayState::Connecting
            }
        };
        NetStatus {
            addr: self.addr(),
            relay,
        }
    }

    /// Changes of [`Node::status`] from now on.
    pub(crate) fn changes(&self) -> NetChanges {
        use iroh::Watcher;
        NetChanges {
            addr: Box::pin(self.ep.watch_addr().stream_updates_only().map(|_| ())),
            relay: Box::pin(
                self.ep
                    .home_relay_status()
                    .stream_updates_only()
                    .map(|_| ()),
            ),
        }
    }

    /// Tells iroh the network may have changed (Android connectivity callbacks, task 17).
    pub(crate) async fn network_change(&self) {
        self.ep.network_change().await;
    }
}

#[cfg(test)]
pub(crate) mod tests;
