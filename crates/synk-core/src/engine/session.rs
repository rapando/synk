//! One authenticated connection per contact (`docs/PROTOCOL.md` §4.1–§4.2).
//!
//! After the contact hook (in `net`), each side sends `Hello` on the control stream
//! (dialer first) and checks the peer's: common protocol version, certificate valid under
//! the pinned device key, certifying exactly the connection's endpoint id, generation not
//! rolled back. Only then does the session exist; it carries control messages for every
//! transfer between the two devices and accepts lanes the peer opens to pull our files.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use synk_proto::identity::DeviceKey;
use synk_proto::ids::TransferId;
use synk_proto::peer::{CancelAck, ControlMessage, ErrorCode, Hello, PeerError, ResumeAck};
use synk_proto::{MIN_PROTOCOL_VERSION, PROTOCOL_VERSION, negotiate_version};
use tokio::sync::mpsc;

use super::receive::{self, InMsg};
use super::send::{self, OutMsg};
use super::{Inner, TransferError, lock};
use crate::events::{Route, TransferEvent};
use crate::identity::check_peer_cert;
use crate::net::{CloseCode, Conn, NetError, RecvHalf, SendHalf};
use crate::wire::{Incoming, WireError, read_control, write_frame};

/// Time allowed for the `Hello` exchange.
const HELLO_TIMEOUT: Duration = Duration::from_secs(10);

/// A live, verified connection to one contact's device.
#[derive(Debug)]
pub(crate) struct Session {
    /// The contact's pinned device key (verified through `Hello`).
    pub peer: DeviceKey,
    conn: Conn,
    tx: mpsc::UnboundedSender<ControlMessage>,
    route: std::sync::Mutex<Option<Route>>,
    closed: AtomicBool,
}

impl Session {
    /// Queues a control message (dropped if the connection is gone).
    pub(crate) fn send(&self, msg: ControlMessage) {
        let _ = self.tx.send(msg);
    }

    /// Queues an error report.
    pub(crate) fn send_error(&self, id: Option<TransferId>, code: ErrorCode, detail: &str) {
        self.send(ControlMessage::Error(PeerError {
            transfer_id: id,
            code,
            detail: detail.to_string(),
        }));
    }

    pub(crate) fn conn(&self) -> &Conn {
        &self.conn
    }

    pub(crate) fn route(&self) -> Option<Route> {
        *lock(&self.route)
    }

    pub(crate) fn is_open(&self) -> bool {
        !self.closed.load(Ordering::SeqCst)
    }

    pub(crate) fn close_normal(&self, reason: &str) {
        self.conn.close(CloseCode::Normal, reason);
    }
}

/// Accepts incoming connections until the endpoint closes.
pub(crate) async fn accept_loop(inner: Arc<Inner>) {
    while let Some(incoming) = inner.node.accept().await {
        let inner2 = inner.clone();
        inner.spawn(async move {
            // A refused or failed handshake has no transfer to report to.
            if let Ok(conn) = incoming.finish().await {
                let _ = establish(&inner2, conn, None).await;
            }
        });
    }
}

/// The live session with `peer`, dialling it if there is none.
pub(crate) async fn session_for(
    inner: &Arc<Inner>,
    peer: DeviceKey,
) -> Result<Arc<Session>, TransferError> {
    if let Some(s) = live(inner, &peer) {
        return Ok(s);
    }
    let dial_lock = lock(&inner.dial_locks)
        .entry(peer)
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
        .clone();
    let _guard = dial_lock.lock().await;
    if let Some(s) = live(inner, &peer) {
        return Ok(s);
    }
    let addr =
        inner.cfg.addresses.lookup(&peer).ok_or_else(|| {
            TransferError::Net(NetError::Connect("no address for contact".into()))
        })?;
    let conn = inner.node.dial(&addr).await.map_err(TransferError::Net)?;
    establish(inner, conn, Some(peer)).await
}

fn live(inner: &Inner, peer: &DeviceKey) -> Option<Arc<Session>> {
    lock(&inner.sessions)
        .get(peer)
        .filter(|s| s.is_open())
        .cloned()
}

fn hello(inner: &Inner) -> Hello {
    let mut app_version = crate::engine_version();
    app_version.truncate(64);
    Hello {
        protocol_version: PROTOCOL_VERSION,
        min_protocol_version: MIN_PROTOCOL_VERSION,
        cert: inner.cfg.identity.cert().clone(),
        app_version,
        features: Vec::new(),
    }
}

/// Refuses the session: tells the peer why (best effort) and closes.
async fn refuse(
    conn: &Conn,
    send: &mut SendHalf,
    code: ErrorCode,
    close: CloseCode,
    detail: &str,
) -> TransferError {
    let msg = ControlMessage::Error(PeerError {
        transfer_id: None,
        code,
        detail: detail.to_string(),
    });
    let _ = write_frame(send, &msg).await;
    conn.close(close, detail);
    TransferError::Refused(code)
}

/// Runs the `Hello` exchange on a new connection and starts the session. `expected` is
/// the device we dialled (`None` for incoming connections).
async fn establish(
    inner: &Arc<Inner>,
    conn: Conn,
    expected: Option<DeviceKey>,
) -> Result<Arc<Session>, TransferError> {
    let remote = conn.remote();
    let Some(pinned) = inner.cfg.contacts.pinned_device(&remote) else {
        conn.close(CloseCode::NotContact, "not a contact");
        return Err(TransferError::Refused(ErrorCode::NotContact));
    };
    if expected.is_some_and(|e| e != pinned) {
        conn.close(CloseCode::BadHello, "unexpected device");
        return Err(TransferError::Refused(ErrorCode::BadCertificate));
    }
    let dialer = expected.is_some();
    let exchange = async {
        let (mut send, mut recv) = if dialer {
            conn.open().await
        } else {
            conn.accept().await
        }
        .map_err(TransferError::Net)?;
        if dialer {
            write_frame(&mut send, &ControlMessage::Hello(hello(inner))).await?;
        }
        let peer_hello = match read_control(&mut recv).await {
            Ok(Incoming::Msg(ControlMessage::Hello(h))) => h,
            Ok(Incoming::Msg(ControlMessage::Error(e))) => return Err(TransferError::Peer(e.code)),
            Err(WireError::Net(n)) => return Err(TransferError::Net(n)),
            _ => {
                let detail = "expected hello";
                let code = ErrorCode::BadMessage;
                return Err(refuse(&conn, &mut send, code, CloseCode::BadHello, detail).await);
            }
        };
        if negotiate_version(peer_hello.protocol_version, peer_hello.min_protocol_version).is_none()
        {
            let (code, close) = (ErrorCode::ProtocolVersion, CloseCode::ProtocolVersion);
            return Err(refuse(&conn, &mut send, code, close, "no common version").await);
        }
        let highest = lock(&inner.generations).get(&pinned).copied();
        if let Err(e) = check_peer_cert(&peer_hello.cert, &pinned, &remote, highest) {
            let code = ErrorCode::BadCertificate;
            return Err(refuse(&conn, &mut send, code, CloseCode::BadHello, &e.to_string()).await);
        }
        {
            let mut g = lock(&inner.generations);
            let entry = g.entry(pinned).or_insert(peer_hello.cert.generation);
            *entry = (*entry).max(peer_hello.cert.generation);
        }
        if !dialer {
            write_frame(&mut send, &ControlMessage::Hello(hello(inner))).await?;
        }
        Ok((send, recv))
    };
    let (send, recv) = match tokio::time::timeout(HELLO_TIMEOUT, exchange).await {
        Ok(r) => r?,
        Err(_) => {
            conn.close(CloseCode::BadHello, "hello timed out");
            return Err(TransferError::Net(NetError::Lost("hello timed out".into())));
        }
    };

    let (tx, rx) = mpsc::unbounded_channel();
    let session = Arc::new(Session {
        peer: pinned,
        route: std::sync::Mutex::new(conn.route()),
        conn,
        tx,
        closed: AtomicBool::new(false),
    });
    let session = register(inner, session, send, recv, rx);
    Ok(session)
}

/// Adds the session to the table and starts its tasks. If a live session with the same
/// peer exists (both sides dialled at once), both devices keep the connection dialled
/// by the lower transport key and close the other. Returns the session kept.
fn register(
    inner: &Arc<Inner>,
    session: Arc<Session>,
    send: SendHalf,
    recv: RecvHalf,
    rx: mpsc::UnboundedReceiver<ControlMessage>,
) -> Arc<Session> {
    {
        let mut table = lock(&inner.sessions);
        if let Some(old) = table.get(&session.peer).filter(|s| s.is_open()).cloned() {
            let lower_dials = inner.node.transport_key() < session.conn.remote();
            if session.conn.is_dialer() != lower_dials {
                session.close_normal("duplicate connection");
                return old;
            }
            old.close_normal("duplicate connection");
        }
        table.insert(session.peer, session.clone());
    }
    inner.spawn(write_loop(send, rx));
    inner.spawn(read_loop(inner.clone(), session.clone(), recv));
    inner.spawn(lane_loop(inner.clone(), session.clone()));
    inner.spawn(route_loop(inner.clone(), session.clone()));
    inner.spawn(close_watch(inner.clone(), session.clone()));
    session
}

async fn write_loop(mut send: SendHalf, mut rx: mpsc::UnboundedReceiver<ControlMessage>) {
    while let Some(msg) = rx.recv().await {
        if write_frame(&mut send, &msg).await.is_err() {
            break;
        }
    }
    send.finish();
}

async fn read_loop(inner: Arc<Inner>, s: Arc<Session>, mut recv: RecvHalf) {
    loop {
        match read_control(&mut recv).await {
            Ok(Incoming::Msg(msg)) => dispatch(&inner, &s, msg),
            Ok(Incoming::Unknown(ty)) => {
                let ty: String = ty.chars().take(64).collect();
                s.send_error(
                    None,
                    ErrorCode::Unsupported,
                    &format!("unknown message type {ty}"),
                );
            }
            Ok(Incoming::End) | Err(WireError::Net(_)) => break,
            Err(WireError::Decode(synk_proto::codec::DecodeError::TooLarge(_))) => {
                // The frame was not read, so the stream cannot be resynchronised.
                s.close_normal("control frame too large");
                break;
            }
            Err(_) => s.send_error(None, ErrorCode::BadMessage, "malformed message"),
        }
    }
}

/// Routes a control message to the transfer it concerns. Messages are accepted only
/// for transfers with this peer.
fn dispatch(inner: &Arc<Inner>, s: &Arc<Session>, msg: ControlMessage) {
    let to_out = |id: TransferId, m: OutMsg| -> bool {
        match inner.outgoing(&id).filter(|t| t.peer == s.peer) {
            Some(t) => {
                t.send(m);
                true
            }
            None => false,
        }
    };
    let to_in = |id: TransferId, m: InMsg| -> bool {
        match inner.incoming(&id).filter(|t| t.peer == s.peer) {
            Some(t) => {
                t.send(m);
                true
            }
            None => false,
        }
    };
    match msg {
        ControlMessage::Hello(_) => s.send_error(None, ErrorCode::BadMessage, "unexpected hello"),
        ControlMessage::Offer(o) => receive::on_offer(inner, s, o),
        ControlMessage::Accept(a) => {
            to_out(a.transfer_id, OutMsg::Accept);
        }
        ControlMessage::Defer(d) => {
            to_out(d.transfer_id, OutMsg::Defer(d.reason));
        }
        ControlMessage::Decline(d) => {
            to_out(d.transfer_id, OutMsg::Decline(d.code));
        }
        ControlMessage::Progress(p) => {
            to_out(p.transfer_id, OutMsg::Progress(p.files));
        }
        ControlMessage::Delivered(d) => {
            if !to_out(d.transfer_id, OutMsg::Delivered(d.files)) {
                let detail = "delivered for an unknown transfer";
                s.send_error(Some(d.transfer_id), ErrorCode::UnknownTransfer, detail);
            }
        }
        ControlMessage::DeliveredAck(a) => {
            to_in(a.transfer_id, InMsg::DeliveredAck(a.files));
        }
        ControlMessage::Resume(r) => {
            // Task 4 resumes from durable state; until then nothing survives a
            // disconnect, so every resume is for a transfer this side cannot continue.
            s.send(ControlMessage::ResumeAck(ResumeAck {
                transfer_id: r.transfer_id,
                error: Some(ErrorCode::UnknownTransfer),
                unavailable: Vec::new(),
            }));
        }
        // This side never sends `Resume` before task 4.
        ControlMessage::ResumeAck(_) => {}
        ControlMessage::Cancel(c) => {
            let id = c.transfer_id;
            if !to_out(id, OutMsg::PeerCancel(c.clone())) && !to_in(id, InMsg::PeerCancel(c)) {
                // Already gone here: acknowledge so the peer can drop its tombstone.
                s.send(ControlMessage::CancelAck(CancelAck { transfer_id: id }));
            }
        }
        ControlMessage::CancelAck(a) => inner.on_cancel_ack(a.transfer_id, &s.peer),
        ControlMessage::Error(e) => {
            if let Some(id) = e.transfer_id
                && !to_out(id, OutMsg::PeerError(e.code))
            {
                to_in(id, InMsg::PeerError(e.code));
            }
        }
    }
}

/// Serves lanes the peer opens to pull files we offered.
async fn lane_loop(inner: Arc<Inner>, s: Arc<Session>) {
    while let Ok((send, recv)) = s.conn.accept().await {
        inner.spawn(send::serve_lane(inner.clone(), s.clone(), send, recv));
    }
}

/// Reports the route of every transfer on this session whenever the selected path
/// changes.
async fn route_loop(inner: Arc<Inner>, s: Arc<Session>) {
    let mut changes = s.conn.path_changes();
    loop {
        let route = s.conn.route();
        let changed = {
            let mut current = lock(&s.route);
            let changed = *current != route;
            *current = route;
            changed
        };
        if let (true, Some(route)) = (changed, route) {
            for id in transfers_on(&inner, &s) {
                inner.emit(TransferEvent::Route { id, route });
            }
        }
        if !changes.next().await {
            break;
        }
    }
}

/// Ids of transfers currently bound to `s`.
fn transfers_on(inner: &Inner, s: &Arc<Session>) -> Vec<TransferId> {
    let mut ids: Vec<TransferId> = lock(&inner.outgoing)
        .values()
        .filter(|t| t.is_on(s))
        .map(|t| t.id)
        .collect();
    ids.extend(
        lock(&inner.incoming)
            .values()
            .filter(|t| t.is_on(s))
            .map(|t| t.id),
    );
    ids
}

/// On close: forget the session and tell its transfers (they pause; task 4 reconnects).
async fn close_watch(inner: Arc<Inner>, s: Arc<Session>) {
    let _ = s.conn.closed().await;
    s.closed.store(true, Ordering::SeqCst);
    {
        let mut table = lock(&inner.sessions);
        if table.get(&s.peer).is_some_and(|x| Arc::ptr_eq(x, &s)) {
            table.remove(&s.peer);
        }
    }
    let outgoing: Vec<_> = lock(&inner.outgoing).values().cloned().collect();
    for t in outgoing.iter().filter(|t| t.is_on(&s)) {
        t.send(OutMsg::ConnectionLost);
    }
    let incoming: Vec<_> = lock(&inner.incoming).values().cloned().collect();
    for t in incoming.iter().filter(|t| t.is_on(&s)) {
        t.send(InMsg::ConnectionLost);
    }
}

/// Binds a transfer to a session: stores it in `slot`, emits the current route, and
/// returns `false` if the session already closed (the caller treats that as lost).
pub(crate) fn bind(
    inner: &Inner,
    id: TransferId,
    slot: &std::sync::Mutex<Option<Arc<Session>>>,
    s: &Arc<Session>,
) -> bool {
    *lock(slot) = Some(s.clone());
    if let Some(route) = s.route() {
        inner.emit(TransferEvent::Route { id, route });
    }
    // Checked after storing, so either this sees the close or `close_watch` sees us.
    s.is_open()
}
