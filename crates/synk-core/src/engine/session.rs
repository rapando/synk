//! One authenticated connection per contact (`docs/PROTOCOL.md` §4.1–§4.2).
//!
//! After the contact hook (in `net`), each side sends `Hello` on the control stream
//! (dialer first) and checks the peer's: common protocol version, certificate valid under
//! the pinned device key, certifying exactly the connection's endpoint id, generation not
//! rolled back (the highest generation seen is kept in the store). Only then does the
//! session exist; it carries control messages for every transfer between the two devices
//! and accepts lanes the peer opens to pull our files.
//!
//! Reconnecting: a transfer that needs its peer calls [`want_session`]. One loop per
//! peer dials with exponential backoff until a session exists (either side may have
//! dialled) or nothing needs the peer any more. Every new session is announced to all
//! transfers with that peer (`SessionUp`), after the unacknowledged `Cancel`s were
//! re-sent on it; what each transfer then sends (`Offer`, `Resume`, `Delivered`) is in
//! [`super::send`] and [`super::receive`].

use std::ops::ControlFlow;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use synk_proto::api::PeerAddr;
use synk_proto::identity::{DeviceKey, TransportKey};
use synk_proto::ids::TransferId;
use synk_proto::peer::{
    CancelAck, ControlMessage, DeliveredAck, ErrorCode, FEATURE_ALBUMS, Hello, PeerError, ResumeAck,
};
use synk_proto::{MIN_PROTOCOL_VERSION, PROTOCOL_VERSION, negotiate_version};
use tokio::sync::mpsc;

use super::receive::{self, InMsg};
use super::send::{self, OutMsg};
use super::{Inner, TransferError, lock};
use crate::albums::AlbumMessage;
use crate::contacts::PeerStatus;
use crate::events::{Route, TransferEvent};
use crate::identity::check_peer_cert;
use crate::net::{CloseCode, Conn, NetError, RecvHalf, SendHalf};
use crate::wire::{Incoming, WireError, read_control, write_frame};

/// Time allowed for the `Hello` exchange.
const HELLO_TIMEOUT: Duration = Duration::from_secs(10);

/// Time allowed for one dial (QUIC handshake included) before the next attempt.
const DIAL_TIMEOUT: Duration = Duration::from_secs(20);

/// Control messages a session may have queued for the peer (security review L3). A peer
/// that keeps sending while it never reads its control stream (every `Cancel`,
/// `Resume`, or malformed frame earns a reply) would otherwise grow this side's memory
/// without bound once QUIC flow control stops the writer. A healthy peer reads as fast
/// as it is written to, so the queue stays short; the bound is far above the burst a
/// session start produces (one or two messages per transfer and tombstone with the
/// peer), and its memory is small (replies are tens of bytes). On overflow the session
/// is closed (code 0, "control queue full"); both sides' transfers pause and reconnect
/// as after any connection loss.
pub(crate) const CONTROL_QUEUE_CAP: usize = 16_384;

/// Close reason for a session whose control queue overflowed.
pub(crate) const CONTROL_QUEUE_FULL: &str = "control queue full";

/// A live, verified connection to one contact's device.
#[derive(Debug)]
pub(crate) struct Session {
    /// The contact's pinned device key (verified through `Hello`).
    pub peer: DeviceKey,
    /// The peer's process instance from its `Hello` (0 = not stated).
    peer_instance: u64,
    /// The peer's `Hello` lists [`FEATURE_ALBUMS`].
    albums: bool,
    /// The connection's name: the dialer's `Hello.session` (0 = the peer dialled and
    /// did not name it).
    id: u64,
    /// The earlier session the dialer of this connection gave up on (`Hello.replaces`;
    /// 0 = none).
    replaces: u64,
    conn: Conn,
    tx: mpsc::Sender<ControlMessage>,
    route: std::sync::Mutex<Option<Route>>,
    closed: AtomicBool,
}

impl Session {
    /// Queues a control message (dropped if the connection is gone). A full queue
    /// (the peer stopped reading, [`CONTROL_QUEUE_CAP`]) closes the session.
    pub(crate) fn send(&self, msg: ControlMessage) {
        match self.tx.try_send(msg) {
            Ok(()) | Err(mpsc::error::TrySendError::Closed(_)) => {}
            Err(mpsc::error::TrySendError::Full(_)) => {
                if !self.closed.swap(true, Ordering::SeqCst) {
                    tracing::warn!(
                        "peer session closed: {CONTROL_QUEUE_FULL} ({CONTROL_QUEUE_CAP} messages unread)"
                    );
                }
                self.close_normal(CONTROL_QUEUE_FULL);
            }
        }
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
                let _ = establish(&inner2, conn, None, 0).await;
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
    let (conn, addr) = dial(inner, peer).await?;
    if let Some(s) = live(inner, &peer) {
        // The peer connected to us while we were dialling. Its session is in use;
        // finishing this one too would only make the two devices pick one of them
        // and interrupt whatever runs on the other.
        conn.close(CloseCode::Normal, "duplicate connection");
        return Ok(s);
    }
    // Whatever session this device last had with the peer is gone here; the peer may
    // not have noticed yet (PROTOCOL §4.1).
    let replaces = lock(&inner.last_sessions).get(&peer).copied().unwrap_or(0);
    let remote = conn.remote();
    establish(inner, conn, Some(peer), replaces)
        .await
        .map_err(|e| screen_refusal(inner, peer, &addr, &remote, e))
}

/// Detail of the lost connection a refusal from an unproven endpoint becomes.
const UNPROVEN_REFUSAL: &str = "refused by an endpoint not proven to be the contact";

/// Detail of a dial skipped because the only address known refused earlier.
const DISTRUSTED_ADDRESS: &str = "the contact's address refused without proving its identity";

/// Security review F-1: a refusal on a dialled connection (a close code, an `Error`
/// before the peer's `Hello` verified, a `Hello` that fails its checks, another
/// contact's device answering) ends the transfers with `peer` only if the endpoint
/// that refused is `peer`: its transport key `remote` is the one the certificate kept
/// with the pin certifies. A key that only presence vouches for (a server can name any)
/// proves nothing, so the refusal is a lost connection instead (transfers Paused, the
/// unacknowledged cancellations kept, retries with backoff), and `addr` is not dialled
/// again until the address book reports another address for `peer`.
///
/// Once the peer's `Hello` verified, `remote` is certified by it; nothing after that
/// point in [`establish`] refuses on the dialling side.
fn screen_refusal(
    inner: &Inner,
    peer: DeviceKey,
    addr: &PeerAddr,
    remote: &TransportKey,
    e: TransferError,
) -> TransferError {
    if !e.state().is_terminal() || inner.cfg.contacts.certifies(&peer, remote) {
        return e;
    }
    tracing::warn!(
        code = ?e.code(),
        "a contact's address refused the connection without proving to be that contact; \
         not dialling it again until the contact's address changes"
    );
    lock(&inner.distrusted).insert(peer, addr.clone());
    TransferError::Net(NetError::Lost(UNPROVEN_REFUSAL.into()))
}

/// True if `addr` is the address of `peer` that refused without proving to be `peer`
/// ([`screen_refusal`]). Any other address means the address book changed, and the
/// earlier one is forgotten.
fn distrusted(inner: &Inner, peer: &DeviceKey, addr: &PeerAddr) -> bool {
    let mut table = lock(&inner.distrusted);
    match table.get(peer) {
        Some(bad) if bad == addr => true,
        Some(_) => {
            table.remove(peer);
            false
        }
        None => false,
    }
}

/// Looks the peer up and dials it (QUIC/TLS handshake, no `Hello` yet).
///
/// A newer address of the peer that arrives during the dial (the server link's
/// [`super::EngineControl::retry_peer`]: the contact came online, published other
/// addresses, or rotated its key) replaces the address being dialled at once. A peer
/// that comes online is first announced with its relay alone and publishes its direct
/// addresses a moment later; a dial over a relay this device is not connected to yet
/// cannot finish before the transport gives up (15 s), and the direct address would
/// otherwise wait for that.
///
/// Returns the connection and the address it was made to. A refusal before the
/// connection exists goes through [`screen_refusal`]; an address that refused that way
/// is not dialled until the address book reports another one.
async fn dial(inner: &Arc<Inner>, peer: DeviceKey) -> Result<(Conn, PeerAddr), TransferError> {
    // Removed or blocked contacts are never dialled (task 22): their transfers end.
    match inner.cfg.contacts.peer_status(&peer) {
        PeerStatus::Contact => {}
        PeerStatus::NotContact => return Err(TransferError::Refused(ErrorCode::NotContact)),
        PeerStatus::KeyChanged => return Err(TransferError::Refused(ErrorCode::BadCertificate)),
    }
    // Listening before the look-up, so no announcement falls in between.
    let nudge = inner.peer_nudge(&peer);
    let newer = nudge.notified();
    tokio::pin!(newer);
    newer.as_mut().enable();
    let mut addr =
        inner.cfg.addresses.resolve(&peer).await.ok_or_else(|| {
            TransferError::Net(NetError::Connect("no address for contact".into()))
        })?;
    if distrusted(inner, &peer, &addr) {
        // A lost connection: the reconnect loop backs off, and the server link wakes it
        // when the contact's address changes (`retry_peer`).
        return Err(TransferError::Net(NetError::Connect(
            DISTRUSTED_ADDRESS.into(),
        )));
    }
    let mut woken = false;
    let result = loop {
        #[cfg(test)]
        inner.cfg.hooks.dials.fetch_add(1, Ordering::SeqCst);
        let next = {
            let attempt = tokio::time::timeout(DIAL_TIMEOUT, inner.node.dial(&addr));
            tokio::pin!(attempt);
            loop {
                tokio::select! {
                    r = &mut attempt => break ControlFlow::Break(r),
                    () = &mut newer => {
                        newer.set(nudge.notified());
                        newer.as_mut().enable();
                        woken = true;
                        if let Some(latest) = inner.cfg.addresses.lookup(&peer)
                            && latest != addr
                            && !distrusted(inner, &peer, &latest)
                        {
                            break ControlFlow::Continue(latest);
                        }
                    }
                }
            }
        };
        match next {
            ControlFlow::Break(r) => break r,
            ControlFlow::Continue(latest) => {
                tracing::debug!("the peer has a newer address; dialling that instead");
                addr = latest;
            }
        }
    };
    let e = match result {
        Ok(Ok(conn)) => return Ok((conn, addr)),
        Ok(Err(e)) => e,
        Err(_) => NetError::Connect("timed out".into()),
    };
    if woken {
        // The reconnect loop retries at once after a wake-up during its dial; this dial
        // took it, so it is handed on.
        nudge.notify_one();
    }
    // A close code here comes from the endpoint holding the dialled transport key.
    let remote = addr.transport_key;
    Err(screen_refusal(
        inner,
        peer,
        &addr,
        &remote,
        TransferError::Net(e),
    ))
}

/// This device lost an address while it was the accepting side of `old`. Only the
/// dialling side of a QUIC connection can move it to a new address: the peer would keep
/// sending to the old one until a timeout. So this side dials the peer and the new
/// connection replaces `old` on both devices (`Hello.replaces`, PROTOCOL §4.1). If the
/// dial fails, `old` stays; should it die, the reconnect loop takes over.
pub(crate) fn replace_session(inner: &Arc<Inner>, old: Arc<Session>) {
    let inner2 = inner.clone();
    inner.spawn(async move {
        let inner = inner2;
        let peer = old.peer;
        let dial_lock = lock(&inner.dial_locks)
            .entry(peer)
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone();
        let _guard = dial_lock.lock().await;
        // Replaced, or closed (the reconnect loop has it) in the meantime.
        if !live(&inner, &peer).is_some_and(|s| Arc::ptr_eq(&s, &old)) {
            return;
        }
        let (conn, addr) = match dial(&inner, peer).await {
            Ok(dialled) => dialled,
            Err(e) => {
                tracing::debug!("replacement dial failed: {e}");
                return;
            }
        };
        if !live(&inner, &peer).is_some_and(|s| Arc::ptr_eq(&s, &old)) {
            // The peer dialled us meanwhile, or `old` closed and was replaced.
            conn.close(CloseCode::Normal, "duplicate connection");
            return;
        }
        let remote = conn.remote();
        if let Err(e) = establish(&inner, conn, Some(peer), old.id).await {
            // Only to remember an address that refused without proving to be the peer.
            let _ = screen_refusal(&inner, peer, &addr, &remote, e);
        }
    });
}

/// Replaces every session this device accepted and still needs, after it lost a local
/// address (it left a network, or its address changed): see [`replace_session`].
pub(crate) fn on_address_lost(inner: &Arc<Inner>) {
    let accepted: Vec<Arc<Session>> = lock(&inner.sessions)
        .values()
        .filter(|s| s.is_open() && !s.conn.is_dialer())
        .cloned()
        .collect();
    for s in accepted {
        if wanted(inner, &s.peer) || !transfers_on(inner, &s).is_empty() {
            replace_session(inner, s);
        }
    }
}

/// Watches this device's addresses until the endpoint closes; see [`on_address_lost`].
pub(crate) async fn address_watch(inner: Arc<Inner>) {
    let mut losses = inner.node.address_losses();
    while losses.next().await {
        on_address_lost(&inner);
    }
}

/// True while something needs a connection to `peer`: a transfer waiting to continue,
/// or a cancellation the peer has not acknowledged.
fn wanted(inner: &Inner, peer: &DeviceKey) -> bool {
    inner.outgoing_with(peer).iter().any(|t| t.wants_session())
        || inner.incoming_with(peer).iter().any(|t| t.wants_session())
        || lock(&inner.tombstones).values().any(|t| t.peer == *peer)
        || lock(&inner.album_owed).contains(peer)
}

/// [`want_session`] if anything waits for `peer` (a contact came online).
pub(crate) fn want_session_if_needed(inner: &Arc<Inner>, peer: DeviceKey) {
    if wanted(inner, &peer) {
        want_session(inner, peer);
    }
}

/// Makes sure a connection to `peer` is being established: starts the peer's reconnect
/// loop unless a session is live or the loop already runs. The caller learns of the
/// result through `SessionUp`, `Unreachable`, or `DialFailed`.
pub(crate) fn want_session(inner: &Arc<Inner>, peer: DeviceKey) {
    if inner.stopping() || live(inner, &peer).is_some() {
        return;
    }
    if !lock(&inner.reconnecting).insert(peer) {
        return;
    }
    let inner2 = inner.clone();
    inner.spawn(async move { reconnect(inner2, peer).await });
}

/// `delay` with ±20% jitter, so two devices that lost each other do not dial in step.
fn jittered(delay: Duration) -> Duration {
    let r = crate::identity::random_bytes::<1>()
        .map(|b| u32::from(b[0]))
        .unwrap_or(128);
    delay.mul_f64(0.8 + f64::from(r) / 255.0 * 0.4)
}

async fn reconnect(inner: Arc<Inner>, peer: DeviceKey) {
    let retry = inner.cfg.retry;
    let mut delay = retry.reconnect_min;
    loop {
        if live(&inner, &peer).is_some() || !wanted(&inner, &peer) {
            break;
        }
        match session_for(&inner, peer).await {
            // `register` already told the transfers.
            Ok(_) => break,
            Err(e) if e.state().is_terminal() => {
                // Not a contact any more, bad certificate, no common version: retrying
                // cannot help, and cancellations for this peer can never be confirmed.
                let code = e.code().unwrap_or(ErrorCode::Internal);
                for t in inner.outgoing_with(&peer) {
                    t.send(OutMsg::DialFailed(code));
                }
                for t in inner.incoming_with(&peer) {
                    t.send(InMsg::DialFailed(code));
                }
                inner.drop_tombstones_for(&peer);
                break;
            }
            Err(_) => {
                for t in inner.outgoing_with(&peer) {
                    t.send(OutMsg::Unreachable);
                }
                for t in inner.incoming_with(&peer) {
                    t.send(InMsg::Unreachable);
                }
            }
        }
        // Registered before sleeping, so a nudge during the dial is not lost.
        let nudged = inner.nudge.notified();
        // The contact came online (server link): a wake-up during the dial is kept.
        let peer_nudge = inner.peer_nudge(&peer);
        tokio::select! {
            () = tokio::time::sleep(jittered(delay)) => {
                delay = (delay * 2).min(retry.reconnect_max);
            }
            () = nudged => delay = retry.reconnect_min,
            () = peer_nudge.notified() => delay = retry.reconnect_min,
        }
    }
    lock(&inner.reconnecting).remove(&peer);
    // Something may have asked between the last check and the removal.
    if live(&inner, &peer).is_none() && wanted(&inner, &peer) {
        want_session(&inner, peer);
    }
}

fn album_frame(m: AlbumMessage) -> ControlMessage {
    match m {
        AlbumMessage::Sync(s) => ControlMessage::AlbumSync(s),
        AlbumMessage::Leave(l) => ControlMessage::AlbumLeave(l),
    }
}

/// An album message from the peer: handed to the album layer, which ignores it unless
/// the sender is allowed to say it; its answers go out at once.
fn album_in(inner: &Arc<Inner>, s: &Arc<Session>, m: AlbumMessage) {
    if let Some(hooks) = &inner.cfg.albums {
        let out = hooks.on_message(&s.peer, m);
        deliver_album(inner, out);
    }
}

/// Sends album messages to their devices: at once on a live session that speaks albums;
/// otherwise the device is dialled (`wanted`) and told when its session comes up.
pub(crate) fn deliver_album(inner: &Arc<Inner>, out: Vec<(DeviceKey, AlbumMessage)>) {
    for (peer, m) in out {
        match live(inner, &peer) {
            Some(s) if s.albums => s.send(album_frame(m)),
            Some(_) => {}
            None => {
                // `session_up` sends the album state, so the message itself is dropped.
                lock(&inner.album_owed).insert(peer);
                want_session(inner, peer);
            }
        }
    }
}

fn live(inner: &Inner, peer: &DeviceKey) -> Option<Arc<Session>> {
    lock(&inner.sessions)
        .get(peer)
        .filter(|s| s.is_open())
        .cloned()
}

fn hello(inner: &Inner, session: u64, replaces: u64) -> Hello {
    let mut app_version = crate::engine_version();
    app_version.truncate(64);
    Hello {
        protocol_version: PROTOCOL_VERSION,
        min_protocol_version: MIN_PROTOCOL_VERSION,
        cert: inner.cfg.identity.cert().clone(),
        app_version,
        features: if inner.cfg.albums.is_some() {
            vec![FEATURE_ALBUMS.to_string()]
        } else {
            Vec::new()
        },
        instance: inner.instance,
        session,
        replaces,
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
/// the device we dialled (`None` for incoming connections); `replaces` is the session
/// with it that this side gave up on (dialer only, 0 = none).
async fn establish(
    inner: &Arc<Inner>,
    conn: Conn,
    expected: Option<DeviceKey>,
    replaces: u64,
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
    // The dialer names the connection.
    let own_id = if dialer {
        let bytes = crate::identity::random_bytes()
            .map_err(|e| TransferError::Io(std::io::Error::other(e.to_string())))?;
        u64::from_be_bytes(bytes).max(1)
    } else {
        0
    };
    let exchange = async {
        let (mut send, mut recv) = if dialer {
            conn.open().await
        } else {
            conn.accept().await
        }
        .map_err(TransferError::Net)?;
        if dialer {
            let hello = hello(inner, own_id, replaces);
            write_frame(&mut send, &ControlMessage::Hello(hello)).await?;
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
        // The highest generation seen survives restarts: an old certificate (and the
        // transport key it certifies) stays refused after a kill or reboot.
        let cached = lock(&inner.generations).get(&pinned).copied();
        let stored = match cached {
            Some(g) => Some(g),
            None => inner
                .store_op(move |s| s.peer_generation(&pinned))
                .await
                .map_err(TransferError::Store)?,
        };
        // A rotation the contact policy already knows of (the server's
        // `ContactCertRotated`, kept with the pin) raises the floor too, even before any
        // `Hello` carried it (security review L2).
        let highest = stored.max(inner.cfg.contacts.highest_generation(&pinned));
        if let Err(e) = check_peer_cert(&peer_hello.cert, &pinned, &remote, highest) {
            let code = ErrorCode::BadCertificate;
            return Err(refuse(&conn, &mut send, code, CloseCode::BadHello, &e.to_string()).await);
        }
        let generation = peer_hello.cert.generation;
        if stored != Some(generation) {
            // Durable before the session is used.
            inner
                .store_op(move |s| s.save_peer_generation(&pinned, generation))
                .await
                .map_err(TransferError::Store)?;
        }
        note_generation(inner, pinned, generation);
        // A newer certificate learned from `Hello` (a rotation the server link has not
        // reported yet) is kept by the contact policy.
        inner.cfg.contacts.cert_verified(&peer_hello.cert);
        if !dialer {
            #[cfg(test)]
            {
                let stall = lock(&inner.cfg.hooks.hello_stall).take();
                if let Some(stall) = stall {
                    tokio::time::sleep(stall).await;
                }
            }
            write_frame(&mut send, &ControlMessage::Hello(hello(inner, 0, 0))).await?;
        }
        Ok((send, recv, peer_hello))
    };
    #[cfg(test)]
    let hello_timeout = lock(&inner.cfg.hooks.hello_timeout).unwrap_or(HELLO_TIMEOUT);
    #[cfg(not(test))]
    let hello_timeout = HELLO_TIMEOUT;
    let (send, recv, peer_hello) = match tokio::time::timeout(hello_timeout, exchange).await {
        Ok(r) => r?,
        Err(_) => {
            // A lost connection, not a bad `Hello`: code 3 would tell the peer its
            // certificate was refused (a Block code), and it would give its transfers
            // with this device up. With code 0 both sides retry (PROTOCOL §4.1).
            conn.close(CloseCode::Normal, "hello timed out");
            return Err(TransferError::Net(NetError::Lost("hello timed out".into())));
        }
    };

    let (id, replaces) = if dialer {
        (own_id, replaces)
    } else {
        (peer_hello.session, peer_hello.replaces)
    };
    let (tx, rx) = mpsc::channel(CONTROL_QUEUE_CAP);
    let session = Arc::new(Session {
        peer: pinned,
        peer_instance: peer_hello.instance,
        albums: peer_hello.features.iter().any(|f| f == FEATURE_ALBUMS),
        id,
        replaces,
        route: std::sync::Mutex::new(conn.route()),
        conn,
        tx,
        closed: AtomicBool::new(false),
    });
    let session = register(inner, session, send, recv, rx);
    Ok(session)
}

/// Raises the cached highest generation seen for `device` to `generation`; it never
/// goes down (security review F-4). Two connections verified at once with different
/// generations (an old, stolen key racing the real one) would otherwise leave the cache
/// below the store (`save_peer_generation` keeps the maximum) until the next restart.
pub(crate) fn note_generation(inner: &Inner, device: DeviceKey, generation: u32) {
    lock(&inner.generations)
        .entry(device)
        .and_modify(|g| *g = (*g).max(generation))
        .or_insert(generation);
}

/// Adds the session to the table and starts its tasks. Returns the session kept.
///
/// If a live session with the same peer exists there are three cases (PROTOCOL §4.1):
/// the new connection comes from a restarted peer (its `Hello` carries another process
/// instance), so the old connection is dead and the new one replaces it; its dialer
/// names the old session as given up (`Hello.replaces`: the old one closed on the
/// dialer's side without this side noticing, or the dialer moved to another address),
/// so it replaces the old one too; or both sides dialled at once, and both devices keep
/// the connection dialled by the lower transport key and close the other.
fn register(
    inner: &Arc<Inner>,
    session: Arc<Session>,
    send: SendHalf,
    recv: RecvHalf,
    rx: mpsc::Receiver<ControlMessage>,
) -> Arc<Session> {
    {
        let mut table = lock(&inner.sessions);
        if let Some(old) = table.get(&session.peer).filter(|s| s.is_open()).cloned() {
            let restarted = session.peer_instance != 0
                && old.peer_instance != 0
                && session.peer_instance != old.peer_instance;
            let given_up = old.id != 0 && session.replaces == old.id;
            let lower_dials = inner.node.transport_key() < session.conn.remote();
            if !restarted && !given_up && session.conn.is_dialer() != lower_dials {
                session.close_normal("duplicate connection");
                return old;
            }
            old.close_normal(if restarted {
                "replaced after restart"
            } else if given_up {
                "replaced"
            } else {
                "duplicate connection"
            });
        }
        table.insert(session.peer, session.clone());
        lock(&inner.last_sessions).insert(session.peer, session.id);
    }
    // Before the read loop starts, so these are ahead of anything the peer sends:
    // cancellations the peer has not acknowledged, then the news of the session.
    let tombstones: Vec<_> = lock(&inner.tombstones)
        .iter()
        .filter(|(_, t)| t.peer == session.peer)
        .map(|(id, t)| (*id, t.cancel))
        .collect();
    for (id, cancel) in tombstones {
        session.send(Inner::cancel_message(id, &cancel));
    }
    if session.albums
        && let Some(hooks) = &inner.cfg.albums
    {
        lock(&inner.album_owed).remove(&session.peer);
        for m in hooks.session_up(&session.peer) {
            session.send(album_frame(m));
        }
    }
    for t in inner.outgoing_with(&session.peer) {
        t.send(OutMsg::SessionUp(session.clone()));
    }
    for t in inner.incoming_with(&session.peer) {
        t.send(InMsg::SessionUp(session.clone()));
    }
    inner.spawn(write_loop(send, rx));
    inner.spawn(read_loop(inner.clone(), session.clone(), recv));
    inner.spawn(lane_loop(inner.clone(), session.clone()));
    inner.spawn(route_loop(inner.clone(), session.clone()));
    inner.spawn(close_watch(inner.clone(), session.clone()));
    session
}

async fn write_loop(mut send: SendHalf, mut rx: mpsc::Receiver<ControlMessage>) {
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
            if !to_out(d.transfer_id, OutMsg::Delivered(d.files.clone())) {
                // Delivery was recorded and the transfer forgotten, but our
                // `DeliveredAck` got lost: acknowledge again so the receiver can drop
                // its state (PROTOCOL §4.4 "Delivery").
                s.send(ControlMessage::DeliveredAck(DeliveredAck {
                    transfer_id: d.transfer_id,
                    files: d.files,
                }));
            }
        }
        ControlMessage::DeliveredAck(a) => {
            to_in(a.transfer_id, InMsg::DeliveredAck(a.files));
        }
        ControlMessage::Resume(r) => {
            let id = r.transfer_id;
            if !to_out(id, OutMsg::Resume(r.files)) {
                // Cancelled here (the `Cancel` was re-sent when this session started),
                // or never known / long finished.
                let error = if inner.tombstone(&id).is_some_and(|t| t.peer == s.peer) {
                    ErrorCode::Cancelled
                } else {
                    ErrorCode::UnknownTransfer
                };
                s.send(ControlMessage::ResumeAck(ResumeAck {
                    transfer_id: id,
                    error: Some(error),
                    unavailable: Vec::new(),
                }));
            }
        }
        ControlMessage::ResumeAck(a) => {
            to_in(a.transfer_id, InMsg::ResumeAck(a));
        }
        ControlMessage::Cancel(c) => {
            let id = c.transfer_id;
            if !to_out(id, OutMsg::PeerCancel(c.clone())) && !to_in(id, InMsg::PeerCancel(c)) {
                // Already gone here: acknowledge so the peer can drop its tombstone.
                s.send(ControlMessage::CancelAck(CancelAck { transfer_id: id }));
            }
        }
        ControlMessage::CancelAck(a) => inner.on_cancel_ack(a.transfer_id, &s.peer),
        ControlMessage::AlbumSync(m) => album_in(inner, s, AlbumMessage::Sync(m)),
        ControlMessage::AlbumLeave(m) => album_in(inner, s, AlbumMessage::Leave(m)),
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

/// On close: forget the session and tell the peer's transfers. They pause and ask for
/// a new session; a transfer already on a newer session ignores the message.
async fn close_watch(inner: Arc<Inner>, s: Arc<Session>) {
    let _ = s.conn.closed().await;
    s.closed.store(true, Ordering::SeqCst);
    {
        let mut table = lock(&inner.sessions);
        if table.get(&s.peer).is_some_and(|x| Arc::ptr_eq(x, &s)) {
            table.remove(&s.peer);
        }
    }
    for t in inner.outgoing_with(&s.peer) {
        t.send(OutMsg::ConnectionLost(s.clone()));
    }
    for t in inner.incoming_with(&s.peer) {
        t.send(InMsg::ConnectionLost(s.clone()));
    }
    // Unacknowledged cancellations still need the peer.
    if wanted(&inner, &s.peer) {
        want_session(&inner, s.peer);
    }
}

/// The live session with `peer`, if any.
pub(crate) fn live_session(inner: &Inner, peer: &DeviceKey) -> Option<Arc<Session>> {
    live(inner, peer)
}

/// Test fault: this side's copy of every session times out while the peer's stays
/// alive (a connection that died one way). The QUIC connection is left open; this side
/// only stops using it, exactly as after its own idle timeout.
#[cfg(test)]
pub(crate) fn lose_sessions_one_way(inner: &Arc<Inner>) {
    let sessions: Vec<Arc<Session>> = lock(&inner.sessions).drain().map(|(_, s)| s).collect();
    for s in sessions {
        s.closed.store(true, Ordering::SeqCst);
        for t in inner.outgoing_with(&s.peer) {
            t.send(OutMsg::ConnectionLost(s.clone()));
        }
        for t in inner.incoming_with(&s.peer) {
            t.send(InMsg::ConnectionLost(s.clone()));
        }
        if wanted(inner, &s.peer) {
            want_session(inner, s.peer);
        }
    }
}

/// True when this side dialled the live session with `peer`.
#[cfg(test)]
pub(crate) fn dialled_session_with(inner: &Inner, peer: &DeviceKey) -> Option<bool> {
    live(inner, peer).map(|s| s.conn.is_dialer())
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
