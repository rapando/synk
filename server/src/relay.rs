//! The iroh relay, run inside the server process (PROTOCOL D4, §2 "Relay", §8.2 "Relay
//! access"; risk R7). This is the only module in `server/` that imports `iroh-relay`
//! (and `iroh-base` for its endpoint id type).
//!
//! - **Access**: [`SynkRelayAccess`] admits an endpoint only if its id (proven by the relay
//!   handshake) is the current transport key of a registered, non-released device;
//!   otherwise the client sees `RelayStatus::auth_denied_reason() ==
//!   Some("not a registered device")`; a registered device whose account is not
//!   approved is refused with `Some("not approved")`. Connection attempts are rate limited per key (and
//!   per client IP when `SYNK_TRUST_FORWARDED_FOR` is set and a proxy sends
//!   `X-Forwarded-For`).
//! - **Presence**: admitted and closed connections feed [`crate::presence`].
//! - **Revocation**: certificate rotation and release close the device's live relay
//!   connections at once ([`RelayLink::disconnect_device`]); the next connect with the old
//!   key is refused. A connect that races a rotation (admitted with the old key just
//!   before the new one was stored) is closed by the audit that re-checks every live
//!   connection's key each `SYNK_RELAY_AUDIT_SECS` (default 60 s).
//! - **Listeners** (own ports, apart from the API): plain HTTP (`SYNK_RELAY_HTTP_ADDR`),
//!   HTTPS when the relay terminates TLS itself (`SYNK_RELAY_HTTPS_ADDR`), and QUIC
//!   address discovery on UDP (`SYNK_RELAY_QUIC_ADDR`, clients expect port 7842). TLS
//!   certificates: none, self-signed (development), or PEM files reloaded from disk
//!   (production). See PROTOCOL §8.2 "Relay deployment".
//! - **Logs**: iroh-relay puts endpoint-id prefixes in DEBUG/TRACE events and in an INFO
//!   span, so [`cap_dependency_logs`] holds the iroh crates at WARN whatever `SYNK_LOG`
//!   says.

use std::collections::HashMap;
use std::fmt;
use std::net::{IpAddr, SocketAddr};
use std::num::NonZeroU32;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use iroh_base::EndpointId;
use iroh_relay::server::clients::Clients;
use iroh_relay::server::{
    Access, AccessControl, CertConfig, ClientRateLimit, ClientRequest, ConnectionId, QuicConfig,
    RelayConfig, Server, ServerConfig, TlsConfig, reloading_resolver,
};
use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
use synk_proto::api::AccountStatus;
use synk_proto::identity::{DeviceKey, TransportKey};
use tracing_subscriber::EnvFilter;

use crate::client_ip::ClientIp;
use crate::config::{RelayCert, RelaySettings};
use crate::db;
use crate::presence;
use crate::state::AppState;

/// Denial reason for a key that is not the current transport key of a registered device.
pub const DENY_UNREGISTERED: &str = "not a registered device";
/// Denial reason for a registered device whose account is not approved (pending,
/// rejected, or disabled).
pub const DENY_NOT_APPROVED: &str = "not approved";
/// Denial reason when the per-key or per-IP connect limit is reached.
pub const DENY_RATE_LIMITED: &str = "too many connection attempts";
/// Denial reason when the database could not be asked.
pub const DENY_UNAVAILABLE: &str = "relay access check unavailable";

/// Capacity of the relay's public-key cache.
const KEY_CACHE_CAPACITY: usize = 65_536;

/// Log targets held at WARN by [`cap_dependency_logs`]: iroh-relay logs endpoint-id
/// prefixes (transport keys) at DEBUG/TRACE and in its INFO `client-connection-actor`
/// span; the others are its transport layers (and the iroh client in tests).
pub const QUIET_LOG_TARGETS: &[&str] = &[
    "iroh",
    "iroh_relay",
    "iroh_base",
    "iroh_metrics",
    "noq",
    "noq_proto",
    "noq_udp",
    "tokio_websockets",
    "portmapper",
    "netwatch",
];

/// Adds `target=warn` for every [`QUIET_LOG_TARGETS`] entry, replacing a directive for
/// the same target from `SYNK_LOG`.
pub fn cap_dependency_logs(mut filter: EnvFilter) -> EnvFilter {
    for target in QUIET_LOG_TARGETS {
        if let Ok(directive) = format!("{target}=warn").parse() {
            filter = filter.add_directive(directive);
        }
    }
    filter
}

/// One admitted relay connection.
#[derive(Clone, Copy)]
struct Conn {
    /// Process-unique id handed to presence.
    key: u64,
    /// `devices.id`.
    device: i64,
    device_key: DeviceKey,
    endpoint: EndpointId,
}

#[derive(Default)]
struct LinkInner {
    clients: OnceLock<Clients>,
    next: AtomicU64,
    conns: Mutex<HashMap<ConnectionId, Conn>>,
}

/// The server's handle on live relay connections: which device each belongs to, and
/// the relay's client registry for closing them. Without a running relay (disabled, or
/// tests that do not start one) it tracks nothing and closes nothing.
#[derive(Clone, Default)]
pub struct RelayLink(Arc<LinkInner>);

impl fmt::Debug for RelayLink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RelayLink")
            .field("running", &self.0.clients.get().is_some())
            .field("connections", &self.connections())
            .finish()
    }
}

impl RelayLink {
    fn lock(&self) -> MutexGuard<'_, HashMap<ConnectionId, Conn>> {
        self.0.conns.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn register(
        &self,
        id: ConnectionId,
        endpoint: EndpointId,
        device: i64,
        device_key: DeviceKey,
    ) -> u64 {
        let key = self.0.next.fetch_add(1, Ordering::Relaxed);
        self.lock().insert(
            id,
            Conn {
                key,
                device,
                device_key,
                endpoint,
            },
        );
        key
    }

    fn unregister(&self, id: ConnectionId) -> Option<Conn> {
        self.lock().remove(&id)
    }

    /// Live relay connections.
    pub fn connections(&self) -> usize {
        self.lock().len()
    }

    /// Live relay connections of `device`.
    pub fn connections_of(&self, device: i64) -> usize {
        self.lock().values().filter(|c| c.device == device).count()
    }

    /// Closes the relay connections of `device`, except those authenticated as `keep`
    /// (its current transport key). Returns how many were closed. Closing is
    /// asynchronous; presence follows when the relay reports each disconnect.
    pub fn disconnect_device(&self, device: i64, keep: Option<&TransportKey>) -> usize {
        let doomed: Vec<(ConnectionId, EndpointId)> = self
            .lock()
            .iter()
            .filter(|(_, c)| {
                c.device == device && keep.is_none_or(|k| c.endpoint.as_bytes() != k.as_bytes())
            })
            .map(|(id, c)| (*id, c.endpoint))
            .collect();
        doomed
            .into_iter()
            .filter(|(id, endpoint)| self.close(*id, *endpoint))
            .count()
    }

    fn close(&self, id: ConnectionId, endpoint: EndpointId) -> bool {
        self.0
            .clients
            .get()
            .is_some_and(|clients| clients.disconnect(endpoint, Some(id)))
    }
}

/// [`AccessControl`] for the Synk relay.
#[derive(Debug)]
pub struct SynkRelayAccess {
    state: AppState,
}

impl SynkRelayAccess {
    /// Access control backed by `state` (database, presence, rate limits).
    pub fn new(state: AppState) -> Self {
        Self { state }
    }

    fn deny(reason: &str) -> Access {
        Access::Deny {
            reason: Some(reason.to_owned()),
        }
    }
}

impl AccessControl for SynkRelayAccess {
    async fn on_connect(&self, request: &ClientRequest) -> Access {
        let state = &self.state;
        let limits = &state.config.rate_limits;
        if let Some(ip) = forwarded_ip(state, request)
            && state
                .limiter
                .check("relay_connect_ip", limits.relay_connect_ip, &ip.key())
                .is_err()
        {
            return Self::deny(DENY_RATE_LIMITED);
        }
        let key = TransportKey::from_bytes(*request.endpoint_id().as_bytes());
        if state
            .limiter
            .check(
                "relay_connect_key",
                limits.relay_connect_key,
                key.as_bytes(),
            )
            .is_err()
        {
            return Self::deny(DENY_RATE_LIMITED);
        }
        match db::devices::active_by_transport_key(&state.db, &key).await {
            Ok(Some((device, _, status))) if status != AccountStatus::Approved => {
                tracing::info!(device_id = device, "relay connection refused: not approved");
                Self::deny(DENY_NOT_APPROVED)
            }
            Ok(Some((device, device_key, _))) => {
                let conn = state.relay.register(
                    request.connection_id(),
                    request.endpoint_id(),
                    device,
                    device_key,
                );
                if state
                    .presence
                    .store()
                    .connected(device, conn, key, state.now())
                {
                    presence::announce_later(state, device, device_key);
                }
                tracing::info!(device_id = device, "relay connection admitted");
                Access::Allow
            }
            Ok(None) => {
                tracing::info!("relay connection refused: not a registered device");
                Self::deny(DENY_UNREGISTERED)
            }
            // Logged by the error conversion.
            Err(_) => Self::deny(DENY_UNAVAILABLE),
        }
    }

    fn on_disconnect(&self, _endpoint_id: EndpointId, connection_id: ConnectionId) {
        let state = &self.state;
        let Some(c) = state.relay.unregister(connection_id) else {
            return;
        };
        if state
            .presence
            .store()
            .disconnected(c.device, c.key, state.now())
        {
            presence::announce_later(state, c.device, c.device_key);
        }
        tracing::info!(device_id = c.device, "relay connection closed");
    }
}

/// The client IP from the last `X-Forwarded-For` entry, when the proxy is trusted.
/// Without a proxy the relay hook does not see the peer address.
fn forwarded_ip(state: &AppState, request: &ClientRequest) -> Option<ClientIp> {
    if !state.config.trust_forwarded_for {
        return None;
    }
    request
        .headers()
        .get_all("x-forwarded-for")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .filter_map(|s| s.trim().parse::<IpAddr>().ok())
        .next_back()
        .map(ClientIp)
}

/// A running relay. Dropping it stops the relay; [`Self::shutdown`] stops it gracefully.
#[derive(Debug)]
pub struct RelayServer {
    server: Server,
    audit: AbortOnDrop,
}

/// Aborts the task when dropped.
#[derive(Debug)]
struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl RelayServer {
    /// Plain-HTTP listener (the relay itself, or only the captive-portal probe when the
    /// relay terminates TLS).
    pub fn http_addr(&self) -> Option<SocketAddr> {
        self.server.http_addr()
    }

    /// HTTPS listener, when the relay terminates TLS itself.
    pub fn https_addr(&self) -> Option<SocketAddr> {
        self.server.https_addr()
    }

    /// QUIC address discovery (UDP), when enabled.
    pub fn quic_addr(&self) -> Option<SocketAddr> {
        self.server.quic_addr()
    }

    /// Closes every relay connection and stops the listeners.
    pub async fn shutdown(self) {
        drop(self.audit);
        if let Err(e) = self.server.shutdown().await {
            tracing::warn!(error = %e, "relay shutdown");
        }
    }
}

/// Starts the relay described by `state.config.relay` and connects it to `state`
/// (access checks, presence, revocation).
pub async fn spawn(state: &AppState) -> Result<RelayServer> {
    let settings = &state.config.relay;
    let tls = server_tls(settings).await?;

    let mut relay = RelayConfig::new(settings.http_addr);
    if let Some(addr) = settings.https_addr {
        let server_config = tls
            .clone()
            .context("SYNK_RELAY_HTTPS_ADDR needs SYNK_RELAY_CERT")?;
        relay.tls = Some(TlsConfig::new(addr, CertConfig::Manual { server_config }));
    }
    if let Some(bytes_per_second) = settings.client_rx_bytes_per_sec.and_then(NonZeroU32::new) {
        let mut limit = ClientRateLimit::new(bytes_per_second);
        limit.max_burst_bytes = settings.client_rx_burst_bytes.and_then(NonZeroU32::new);
        relay.limits.client_rx = Some(limit);
    }
    relay.key_cache_capacity = Some(KEY_CACHE_CAPACITY);
    relay.access = Arc::new(SynkRelayAccess::new(state.clone()));

    let mut config = ServerConfig::default();
    config.relay = Some(relay);
    if let Some(addr) = settings.quic_addr {
        let mut quic = QuicConfig::new(addr);
        quic.server_config = Some(
            tls.clone()
                .context("SYNK_RELAY_QUIC_ADDR needs SYNK_RELAY_CERT")?,
        );
        config.quic = Some(quic);
    }

    let server = Server::spawn(config)
        .await
        .map_err(|e| anyhow!("starting the relay: {e}"))?;
    if let Some(service) = server.relay_service() {
        // Set once per state: a second relay on the same state is not supported.
        let _ = state.relay.0.clients.set(service.clients().clone());
    }
    let audit = tokio::spawn(audit_loop(
        state.clone(),
        Duration::from_secs(settings.audit_secs.max(1)),
    ));
    tracing::info!(
        http = ?server.http_addr(),
        https = ?server.https_addr(),
        quic = ?server.quic_addr(),
        "relay listening"
    );
    Ok(RelayServer {
        server,
        audit: AbortOnDrop(audit),
    })
}

/// The TLS server configuration for HTTPS and QUIC address discovery, if a certificate
/// is configured. ring is the crypto provider, like everywhere else.
async fn server_tls(settings: &RelaySettings) -> Result<Option<rustls::ServerConfig>> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let builder = || -> Result<_> {
        Ok(
            rustls::ServerConfig::builder_with_provider(provider.clone())
                .with_safe_default_protocol_versions()
                .context("TLS protocol versions")?
                .with_no_client_auth(),
        )
    };
    match &settings.cert {
        RelayCert::None => Ok(None),
        RelayCert::SelfSigned => {
            let generated = rcgen::generate_simple_self_signed(vec![
                "localhost".to_owned(),
                "127.0.0.1".to_owned(),
                "::1".to_owned(),
            ])
            .context("generating a self-signed relay certificate")?;
            let cert = generated.cert.der().clone();
            let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
                generated.signing_key.serialize_der(),
            ));
            let config = builder()?
                .with_single_cert(vec![cert], key)
                .context("self-signed relay certificate")?;
            Ok(Some(config))
        }
        RelayCert::Files { cert, key } => {
            let resolver = reloading_resolver(
                &provider,
                cert.clone(),
                key.clone(),
                Duration::from_secs(settings.cert_reload_secs.max(1)),
            )
            .await
            .map_err(|e| anyhow!("loading the relay certificate and key: {e}"))?;
            Ok(Some(builder()?.with_cert_resolver(resolver)))
        }
    }
}

async fn audit_loop(state: AppState, every: Duration) {
    let mut tick = tokio::time::interval(every);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    tick.tick().await;
    loop {
        tick.tick().await;
        audit_once(&state).await;
    }
}

/// Closes every live relay connection whose key is no longer the current transport key
/// of an active, approved device (rotated away, released, or disabled while
/// connecting). Returns how many.
pub async fn audit_once(state: &AppState) -> usize {
    let conns: Vec<(ConnectionId, Conn)> =
        state.relay.lock().iter().map(|(id, c)| (*id, *c)).collect();
    if conns.is_empty() {
        return 0;
    }
    let mut devices: Vec<i64> = conns.iter().map(|(_, c)| c.device).collect();
    devices.sort_unstable();
    devices.dedup();
    let Ok(current) = db::devices::current_transport_keys(&state.db, &devices).await else {
        return 0;
    };
    let current: HashMap<i64, TransportKey> = current.into_iter().collect();
    let closed = conns
        .into_iter()
        .filter(|(_, c)| {
            current
                .get(&c.device)
                .is_none_or(|k| k.as_bytes() != c.endpoint.as_bytes())
        })
        .filter(|(id, c)| state.relay.close(*id, c.endpoint))
        .count();
    if closed > 0 {
        tracing::info!(connections = closed, "relay audit closed stale connections");
    }
    closed
}
