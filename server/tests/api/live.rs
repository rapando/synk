//! Task 8 test helpers that need live network clients: the server's relay
//! ([`TestRelay`]), real iroh endpoints on it ([`relay_endpoint`]), and the event
//! WebSocket ([`EventClient`]). No tests here, so `tests/logs.rs` can include it too.

use std::time::Duration;

use futures_util::StreamExt as _;
use iroh::endpoint::presets;
use iroh::{Endpoint, EndpointAddr, RelayMode, RelayUrl, SecretKey, TransportAddr, Watcher as _};
use synk_proto::api::{PROTOCOL_HEADER, ServerEvent, paths};
use synk_proto::ids::SessionToken;
use synk_server::config::{Config, RelayCert};
use synk_server::relay::RelayServer;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::{self, Message};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

use crate::support::TestServer;

/// How long a test waits for something that should happen.
pub const WAIT: Duration = Duration::from_secs(15);

/// ALPN of the test endpoints' echo protocol.
pub const TEST_ALPN: &[u8] = b"synk-test/echo";

/// Relay settings for tests: HTTPS and QUIC address discovery with a self-signed
/// certificate, ephemeral ports, no periodic audit (tests call it).
pub fn tls_relay(c: &mut Config) {
    c.relay.http_addr = ([127, 0, 0, 1], 0).into();
    c.relay.https_addr = Some(([127, 0, 0, 1], 0).into());
    c.relay.quic_addr = Some(([127, 0, 0, 1], 0).into());
    c.relay.cert = RelayCert::SelfSigned;
    c.relay.public_url = Some(PUBLIC_RELAY_URL.into());
    c.relay.audit_secs = 3600;
}

/// `SYNK_RELAY_PUBLIC_URL` in [`tls_relay`]: what presence reports for an online device
/// that published no address.
pub const PUBLIC_RELAY_URL: &str = "https://relay.synk.test";

/// Plain-HTTP relay (development, or behind a TLS-terminating proxy), no QUIC.
pub fn plain_relay(c: &mut Config) {
    c.relay.http_addr = ([127, 0, 0, 1], 0).into();
    c.relay.https_addr = None;
    c.relay.quic_addr = None;
    c.relay.cert = RelayCert::None;
    c.relay.audit_secs = 3600;
}

/// The server's relay, started on the test server's state.
#[derive(Debug)]
pub struct TestRelay {
    _server: RelayServer,
    /// What clients connect to.
    pub url: String,
    /// QUIC address discovery port, if enabled.
    pub quic_port: Option<u16>,
}

impl TestRelay {
    pub async fn start(srv: &TestServer) -> Self {
        let server = synk_server::relay::spawn(&srv.state)
            .await
            .expect("relay starts");
        let url = match server.https_addr() {
            Some(a) => format!("https://{a}"),
            None => format!("http://{}", server.http_addr().expect("http listener")),
        };
        let quic_port = server.quic_addr().map(|a| a.port());
        Self {
            _server: server,
            url,
            quic_port,
        }
    }

    pub fn relay_url(&self) -> RelayUrl {
        self.url.parse().expect("relay URL")
    }

    /// A relay-only iroh endpoint on this relay with transport key `seed`. It starts
    /// connecting at once; see [`wait_online`] and [`wait_denied`].
    pub async fn endpoint(&self, seed: [u8; 32]) -> Endpoint {
        let mut relay = iroh::RelayConfig::from(self.relay_url());
        match self.quic_port {
            Some(port) => {
                if let Some(q) = relay.quic.as_mut() {
                    q.port = port;
                }
            }
            None => relay.quic = None,
        }
        let map: iroh::RelayMap = relay.into();
        Endpoint::builder(presets::Minimal)
            .secret_key(SecretKey::from_bytes(&seed))
            .alpns(vec![TEST_ALPN.to_vec()])
            .relay_mode(RelayMode::Custom(map))
            .clear_ip_transports()
            .ca_tls_config(iroh::tls::CaTlsConfig::insecure_skip_verify())
            .bind()
            .await
            .expect("endpoint binds")
    }
}

/// A random transport key seed that no device registered.
pub fn stranger_seed() -> [u8; 32] {
    synk_server::crypto::random().expect("rng")
}

/// Waits until the endpoint is connected to its relay.
pub async fn wait_online(ep: &Endpoint) {
    tokio::time::timeout(WAIT, ep.online())
        .await
        .expect("endpoint connects to the relay");
}

/// Waits until the relay refused the endpoint and returns the reason.
pub async fn wait_denied(ep: &Endpoint) -> String {
    let mut status = ep.home_relay_status();
    tokio::time::timeout(WAIT, async {
        loop {
            if let Some(reason) = status
                .get()
                .iter()
                .find_map(|s| s.auth_denied_reason().map(str::to_owned))
            {
                return reason;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("relay denies the endpoint")
}

/// True while the endpoint holds a relay connection.
pub fn relay_connected(ep: &Endpoint) -> bool {
    ep.home_relay_status()
        .get()
        .iter()
        .any(|s| s.is_connected())
}

/// Waits until `cond` holds (polling every 50 ms).
pub async fn wait_for(what: &str, mut cond: impl FnMut() -> bool) {
    tokio::time::timeout(WAIT, async {
        while !cond() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {what}"));
}

/// Serves the echo protocol on `ep` (one connection, one stream) in the background.
pub fn serve_echo(ep: Endpoint) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let incoming = ep.accept().await.expect("incoming connection");
        let conn = incoming.accept().expect("accept").await.expect("handshake");
        let (mut send, mut recv) = conn.accept_bi().await.expect("stream");
        let data = recv.read_to_end(1 << 22).await.expect("read");
        send.write_all(&data).await.expect("write");
        send.finish().expect("finish");
        conn.closed().await;
    })
}

/// Dials `to` through the relay only, sends `data` on the echo protocol, returns the
/// answer.
pub async fn echo_through_relay(
    from: &Endpoint,
    to: &Endpoint,
    relay: &TestRelay,
    data: &[u8],
) -> Vec<u8> {
    let addr = EndpointAddr::from_parts(to.id(), [TransportAddr::Relay(relay.relay_url())]);
    let conn = tokio::time::timeout(WAIT, from.connect(addr, TEST_ALPN))
        .await
        .expect("connect in time")
        .expect("connect");
    let (mut send, mut recv) = conn.open_bi().await.expect("stream");
    send.write_all(data).await.expect("write");
    send.finish().expect("finish");
    let back = tokio::time::timeout(WAIT, recv.read_to_end(1 << 22))
        .await
        .expect("echo in time")
        .expect("read");
    let paths = conn.paths();
    for path in &paths {
        assert!(path.is_relay(), "only relayed paths: {path:?}");
    }
    conn.close(0u32.into(), b"done");
    back
}

/// What [`EventClient::next`] saw.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Next {
    Event(Box<ServerEvent>),
    /// The server closed (close code, if any) or the connection dropped (`None`).
    Closed(Option<u16>),
    /// Nothing within the wait.
    Quiet,
}

/// A `/v1/events` WebSocket client.
#[derive(Debug)]
pub struct EventClient {
    ws: WebSocketStream<MaybeTlsStream<TcpStream>>,
}

impl EventClient {
    /// Opens the event stream; `Err(status)` when the upgrade is refused.
    pub async fn connect(srv: &TestServer, session: Option<&SessionToken>) -> Result<Self, u16> {
        let url = format!("{}{}", srv.base.replacen("http", "ws", 1), paths::EVENTS);
        let mut req = url.into_client_request().expect("request");
        req.headers_mut()
            .insert(PROTOCOL_HEADER, HeaderValue::from_static("1"));
        if let Some(s) = session {
            req.headers_mut().insert(
                "authorization",
                HeaderValue::from_str(&format!("Bearer {}", s.to_base64())).expect("header"),
            );
        }
        match tokio_tungstenite::connect_async(req).await {
            Ok((ws, _)) => Ok(Self { ws }),
            Err(tungstenite::Error::Http(res)) => Err(res.status().as_u16()),
            Err(e) => panic!("WebSocket connect failed: {e}"),
        }
    }

    /// Connects and returns the client with its first frame (the snapshot).
    pub async fn connect_ok(srv: &TestServer, session: &SessionToken) -> (Self, ServerEvent) {
        let mut c = Self::connect(srv, Some(session))
            .await
            .expect("event stream opens");
        let first = c.event().await;
        assert!(
            matches!(first, ServerEvent::PresenceSnapshot { .. }),
            "first frame is the snapshot: {first:?}"
        );
        (c, first)
    }

    /// The next event or close, waiting up to `wait`.
    pub async fn next_within(&mut self, wait: Duration) -> Next {
        let read = async {
            loop {
                match self.ws.next().await {
                    Some(Ok(Message::Text(t))) => {
                        return Next::Event(Box::new(
                            serde_json::from_str(t.as_str()).expect("event JSON"),
                        ));
                    }
                    Some(Ok(Message::Close(frame))) => {
                        return Next::Closed(frame.map(|f| u16::from(f.code)));
                    }
                    Some(Ok(_)) => {}
                    Some(Err(_)) | None => return Next::Closed(None),
                }
            }
        };
        tokio::time::timeout(wait, read)
            .await
            .unwrap_or(Next::Quiet)
    }

    /// The next event (panics on close or timeout).
    pub async fn event(&mut self) -> ServerEvent {
        match self.next_within(WAIT).await {
            Next::Event(e) => *e,
            other => panic!("expected an event, got {other:?}"),
        }
    }

    /// Asserts that no event arrives for `wait`.
    pub async fn quiet(&mut self, wait: Duration) {
        match self.next_within(wait).await {
            Next::Quiet => {}
            other => panic!("expected no event, got {other:?}"),
        }
    }

    /// Skips events until the stream closes; returns the close code.
    pub async fn closed(&mut self) -> Option<u16> {
        loop {
            match self.next_within(WAIT).await {
                Next::Event(_) => {}
                Next::Closed(code) => return code,
                Next::Quiet => panic!("expected the stream to close"),
            }
        }
    }
}
