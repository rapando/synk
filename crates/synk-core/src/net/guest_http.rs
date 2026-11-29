//! The local HTTP listener of guest receive (`docs/PROTOCOL.md` §13.1). No iroh here:
//! plain TCP on one private IPv4 address, served by `hyper` 1 (HTTP/1 only; the crate
//! already in the build through `reqwest` and the server's `axum`; it does the HTTP
//! parsing, so none is hand-written).
//!
//! This module owns the transport limits: at most [`MAX_CONNECTIONS`] open connections
//! and [`MAX_PER_SOURCE`] per source address, [`HEADER_TIMEOUT`] to send request headers,
//! [`BODY_IDLE_TIMEOUT`] without a byte of a request body, idle keep-alive connections
//! closed after [`KEEP_ALIVE_IDLE`], bodies of at most [`MAX_JSON_BODY`] or
//! [`GuestService::max_chunk_body`] bytes, and the security headers on every response. What a request
//! means is decided by a [`GuestService`] (`crate::guest`).
//!
//! The listener never logs a request path, because the path holds the link token.

use std::collections::HashMap;
use std::convert::Infallible;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::header::{HeaderName, HeaderValue};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use tokio::net::TcpListener;
use tokio::sync::watch;

/// Open connections, all sources together.
pub const MAX_CONNECTIONS: usize = 16;
/// Open connections from one source address.
pub const MAX_PER_SOURCE: usize = 4;
/// Time a client has to send the request headers.
pub const HEADER_TIMEOUT: Duration = Duration::from_secs(5);
/// Time a request body may stay silent.
pub const BODY_IDLE_TIMEOUT: Duration = Duration::from_secs(30);
/// A keep-alive connection with no request in progress is closed after this.
pub const KEEP_ALIVE_IDLE: Duration = Duration::from_secs(10);
/// Largest JSON body.
pub const MAX_JSON_BODY: usize = 1 << 20;

/// `Content-Security-Policy` of every response (§13.1).
pub const CSP: &str = "default-src 'self'; connect-src 'self'; worker-src 'self' blob:; script-src 'self' 'wasm-unsafe-eval'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'";

/// What the service sees of a request before its body is read.
#[derive(Debug, Clone)]
pub struct RequestHead {
    /// Request method.
    pub method: Method,
    /// Path as sent (no query handling: a query makes the path unknown to the service).
    pub path: String,
    /// Whether the request had a query string.
    pub has_query: bool,
    /// `Host`, when sent exactly once.
    pub host: Option<String>,
    /// `Origin`, when sent (`Some` also for `null`).
    pub origin: Option<String>,
    /// `Content-Type`.
    pub content_type: Option<String>,
    /// `X-Synk-Auth`.
    pub auth: Option<String>,
    /// `X-Synk-Last: 1`.
    pub last: bool,
    /// The connecting address.
    pub peer: SocketAddr,
    /// The address this listener is bound to.
    pub local: SocketAddr,
}

/// A service answer. The listener adds the security headers.
#[derive(Debug, Clone)]
pub struct Reply {
    /// Status code.
    pub status: u16,
    /// `Content-Type`, when there is a body.
    pub content_type: &'static str,
    /// Extra headers (`Location`, `X-Synk-Mac`).
    pub headers: Vec<(&'static str, String)>,
    /// Body.
    pub body: Bytes,
}

impl Reply {
    /// A JSON answer.
    pub fn json(status: u16, body: Vec<u8>) -> Self {
        Self {
            status,
            content_type: "application/json",
            headers: Vec::new(),
            body: Bytes::from(body),
        }
    }
}

/// What a listener serves.
pub trait GuestService: Send + Sync + 'static {
    /// The access checks, before any body is read. `Err` is the answer.
    fn admit(&self, head: &RequestHead) -> Result<(), Reply>;
    /// Largest `PUT` body: 24-byte nonce, a full chunk, 16-byte tag, for the chunk size the
    /// receiver chose (PROTOCOL §13.1).
    fn max_chunk_body(&self) -> usize;
    /// The request, after [`GuestService::admit`] passed.
    fn handle(
        &self,
        head: RequestHead,
        body: Bytes,
    ) -> impl std::future::Future<Output = Reply> + Send;
}

/// A bound listener. Dropping it does not close it; call [`GuestListener::close`].
#[derive(Debug)]
pub struct GuestListener {
    addr: SocketAddr,
    close: watch::Sender<bool>,
}

impl GuestListener {
    /// Binds `iface` on a random port and serves `service` until [`close`](Self::close).
    pub async fn bind<S: GuestService>(iface: Ipv4Addr, service: Arc<S>) -> io::Result<Self> {
        let listener = TcpListener::bind(SocketAddr::new(IpAddr::V4(iface), 0)).await?;
        let addr = listener.local_addr()?;
        let (close, closed) = watch::channel(false);
        tokio::spawn(accept_loop(listener, addr, service, closed));
        Ok(Self { addr, close })
    }

    /// The bound address and port.
    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    /// Stops accepting and drops every open connection.
    pub fn close(&self) {
        self.close.send_replace(true);
    }
}

#[derive(Debug, Default)]
struct Conns {
    total: usize,
    per_source: HashMap<IpAddr, usize>,
}

struct ConnGuard {
    conns: Arc<Mutex<Conns>>,
    ip: IpAddr,
}

impl Drop for ConnGuard {
    fn drop(&mut self) {
        let mut c = self.conns.lock().unwrap_or_else(|e| e.into_inner());
        c.total = c.total.saturating_sub(1);
        if let Some(n) = c.per_source.get_mut(&self.ip) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                c.per_source.remove(&self.ip);
            }
        }
    }
}

async fn accept_loop<S: GuestService>(
    listener: TcpListener,
    local: SocketAddr,
    service: Arc<S>,
    mut closed: watch::Receiver<bool>,
) {
    let conns = Arc::new(Mutex::new(Conns::default()));
    loop {
        let accepted = tokio::select! {
            r = listener.accept() => r,
            _ = closed.wait_for(|c| *c) => return,
        };
        let (stream, peer) = match accepted {
            Ok(x) => x,
            Err(_) => {
                // Out of descriptors or a reset while accepting: back off briefly.
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            }
        };
        let guard = {
            let mut c = conns.lock().unwrap_or_else(|e| e.into_inner());
            let from_source = c.per_source.get(&peer.ip()).copied().unwrap_or(0);
            if c.total >= MAX_CONNECTIONS || from_source >= MAX_PER_SOURCE {
                continue; // dropped: the stream closes
            }
            c.total += 1;
            *c.per_source.entry(peer.ip()).or_insert(0) += 1;
            ConnGuard {
                conns: conns.clone(),
                ip: peer.ip(),
            }
        };
        // Small requests and answers (polls, 204s) must not wait for Nagle's timer.
        let _ = stream.set_nodelay(true);
        let service = service.clone();
        let closed = closed.clone();
        tokio::spawn(async move {
            serve_connection(stream, peer, local, service, closed).await;
            drop(guard);
        });
    }
}

/// Activity of one connection, for the idle watchdog.
struct Activity {
    started: Instant,
    in_flight: AtomicUsize,
    /// Milliseconds since `started` of the last request start or end.
    last_ms: AtomicU64,
}

impl Activity {
    fn touch(&self) {
        let ms = u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX);
        self.last_ms.store(ms, Ordering::Relaxed);
    }
}

async fn serve_connection<S: GuestService>(
    stream: tokio::net::TcpStream,
    peer: SocketAddr,
    local: SocketAddr,
    service: Arc<S>,
    mut closed: watch::Receiver<bool>,
) {
    let activity = Arc::new(Activity {
        started: Instant::now(),
        in_flight: AtomicUsize::new(0),
        last_ms: AtomicU64::new(0),
    });
    let svc_activity = activity.clone();
    let svc = service_fn(move |req: Request<Incoming>| {
        let service = service.clone();
        let activity = svc_activity.clone();
        async move {
            activity.in_flight.fetch_add(1, Ordering::Relaxed);
            activity.touch();
            let reply = answer(&*service, req, peer, local).await;
            activity.in_flight.fetch_sub(1, Ordering::Relaxed);
            activity.touch();
            Ok::<_, Infallible>(build_response(reply))
        }
    });
    let conn = http1::Builder::new()
        .timer(TokioTimer::new())
        .header_read_timeout(HEADER_TIMEOUT)
        .keep_alive(true)
        .serve_connection(TokioIo::new(stream), svc);
    tokio::pin!(conn);
    let mut tick = tokio::time::interval(Duration::from_millis(500));
    loop {
        tokio::select! {
            _ = conn.as_mut() => return,
            _ = closed.wait_for(|c| *c) => return,
            _ = tick.tick() => {
                let idle_ms = u64::try_from(activity.started.elapsed().as_millis())
                    .unwrap_or(u64::MAX)
                    .saturating_sub(activity.last_ms.load(Ordering::Relaxed));
                if activity.in_flight.load(Ordering::Relaxed) == 0
                    && idle_ms >= u64::try_from(KEEP_ALIVE_IDLE.as_millis()).unwrap_or(u64::MAX)
                {
                    return;
                }
            }
        }
    }
}

fn header_text(req: &Request<Incoming>, name: &str) -> Option<String> {
    let mut all = req.headers().get_all(name).iter();
    let first = all.next()?;
    if all.next().is_some() {
        return None; // repeated headers are never valid for the ones we read
    }
    first.to_str().ok().map(str::to_owned)
}

async fn answer<S: GuestService>(
    service: &S,
    req: Request<Incoming>,
    peer: SocketAddr,
    local: SocketAddr,
) -> Reply {
    let head = RequestHead {
        method: req.method().clone(),
        path: req.uri().path().to_owned(),
        has_query: req.uri().query().is_some(),
        host: header_text(&req, "host"),
        origin: header_text(&req, "origin"),
        content_type: header_text(&req, "content-type"),
        auth: header_text(&req, "x-synk-auth"),
        last: header_text(&req, "x-synk-last").as_deref() == Some("1"),
        peer,
        local,
    };
    let admitted = service.admit(&head);
    let limit = if head.method == Method::PUT {
        service.max_chunk_body()
    } else {
        MAX_JSON_BODY
    };
    let too_large = || Reply::json(413, br#"{"error":"too_large"}"#.to_vec());
    let declared = req
        .headers()
        .get(hyper::header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok());
    if declared.is_some_and(|n| n > limit as u64) {
        return admitted.err().unwrap_or_else(too_large);
    }
    // The body is read (within the limits) even when the request was refused: answering
    // and closing with unread data would reset the connection and the page would see a
    // network error instead of the answer.
    let mut body = req.into_body();
    let mut data = Vec::new();
    loop {
        match tokio::time::timeout(BODY_IDLE_TIMEOUT, body.frame()).await {
            Err(_) | Ok(Some(Err(_))) => {
                return admitted
                    .err()
                    .unwrap_or_else(|| Reply::json(408, br#"{"error":"ended"}"#.to_vec()));
            }
            Ok(None) => break,
            Ok(Some(Ok(frame))) => {
                if let Some(chunk) = frame.data_ref() {
                    if data.len() + chunk.len() > limit {
                        return admitted.err().unwrap_or_else(too_large);
                    }
                    data.extend_from_slice(chunk);
                }
            }
        }
    }
    if let Err(reply) = admitted {
        return reply;
    }
    service.handle(head, Bytes::from(data)).await
}

fn build_response(reply: Reply) -> Response<Full<Bytes>> {
    let mut resp = Response::new(Full::new(reply.body));
    *resp.status_mut() =
        StatusCode::from_u16(reply.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let h = resp.headers_mut();
    let mut put = |name: &'static str, value: &str| {
        if let (Ok(n), Ok(v)) = (
            HeaderName::from_bytes(name.as_bytes()),
            HeaderValue::from_str(value),
        ) {
            h.insert(n, v);
        }
    };
    put("content-type", reply.content_type);
    put("cache-control", "no-store");
    put("referrer-policy", "no-referrer");
    put("x-content-type-options", "nosniff");
    put("content-security-policy", CSP);
    for (name, value) in &reply.headers {
        put(name, value);
    }
    resp
}
