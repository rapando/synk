//! Server events (PROTOCOL §8.1, §8.2 "Events"): [`ServerEvent`]s pushed to a device's
//! open `GET /v1/events` WebSocket connections (`routes/events.rs`).
//!
//! Delivery is best effort and live only: an event for a device with no open
//! connection is dropped, and nothing is replayed after a reconnect. Instead every
//! connection starts with a `PresenceSnapshot`, and a client re-reads its contacts
//! (and, task 10, its holds) after connecting.
//!
//! Each connection has a bounded queue ([`crate::config::EventSettings::queue`]).
//! Publishing never waits: when a queue is full the connection is closed with
//! [`CloseReason::TooSlow`] (the client reconnects and gets a fresh snapshot), so one
//! slow or dead client never delays events for anyone else.
//!
//! The bus sits behind [`EventBus`] so it can move out of the process (PostgreSQL
//! `LISTEN/NOTIFY`, one channel per instance, each instance delivering to its own
//! connections). This build has one implementation, [`MemoryEventBus`]: a single
//! server instance.
//!
//! Hooks for other areas: contacts and invites call [`contacts_connected`] and
//! [`contact_removed`], certificate rotation calls [`cert_rotated`], the release job
//! calls [`devices_released`]. The hold store (task 9) calls [`Events::publish_to`]
//! with `HoldReady` / `HoldDelivered` / `HoldExpired`, or the typed helpers
//! [`Events::hold_ready`], [`Events::hold_delivered`], [`Events::hold_expired`]
//! (also available as the hold store's `HoldNotifier`).

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, Weak};

use synk_proto::api::{AccountStatus, HoldStatus, ServerEvent, event_close};
use synk_proto::identity::{DeviceCert, DeviceKey};
use synk_proto::ids::HoldId;
use tokio::sync::mpsc;

use crate::db;
use crate::db::devices::Released;
use crate::holds::HoldNotifier;
use crate::presence;
use crate::state::AppState;

/// Why the server ended an event connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseReason {
    /// Session expired or deleted, or the device was released.
    SessionEnded,
    /// The connection's queue overflowed.
    TooSlow,
    /// A newer connection of the same device took its place.
    Replaced,
}

impl CloseReason {
    /// WebSocket close code ([`event_close`]).
    pub fn code(self) -> u16 {
        match self {
            Self::SessionEnded => event_close::SESSION_ENDED,
            Self::TooSlow => event_close::TOO_SLOW,
            Self::Replaced => event_close::REPLACED,
        }
    }

    /// Close frame text.
    pub fn text(self) -> &'static str {
        match self {
            Self::SessionEnded => "session ended",
            Self::TooSlow => "too slow",
            Self::Replaced => "replaced",
        }
    }
}

/// One event connection's view of the bus. Dropping it unsubscribes.
pub struct Subscription {
    rx: mpsc::Receiver<Arc<ServerEvent>>,
    reason: Arc<OnceLock<CloseReason>>,
    on_drop: Option<Box<dyn FnOnce() + Send>>,
}

impl fmt::Debug for Subscription {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Subscription")
            .field("closed", &self.reason.get())
            .finish_non_exhaustive()
    }
}

impl Subscription {
    /// A subscription reading `rx`. The bus sets `reason` before it drops the sending
    /// side; `on_drop` unregisters it.
    pub fn new(
        rx: mpsc::Receiver<Arc<ServerEvent>>,
        reason: Arc<OnceLock<CloseReason>>,
        on_drop: Box<dyn FnOnce() + Send>,
    ) -> Self {
        Self {
            rx,
            reason,
            on_drop: Some(on_drop),
        }
    }

    /// The next event, or `None` once the bus closed this subscription (see
    /// [`Self::close_reason`]).
    pub async fn recv(&mut self) -> Option<Arc<ServerEvent>> {
        self.rx.recv().await
    }

    /// Why the bus closed this subscription, if it did.
    pub fn close_reason(&self) -> Option<CloseReason> {
        self.reason.get().copied()
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        if let Some(f) = self.on_drop.take() {
            f();
        }
    }
}

/// Routes events to the open connections of a device. `device` is `devices.id`.
/// Implementations never block the publisher.
pub trait EventBus: Send + Sync + fmt::Debug + 'static {
    /// Opens a subscription for `device`.
    fn subscribe(&self, device: i64) -> Subscription;

    /// Queues `event` for every open connection of `device`; a connection whose queue is
    /// full is closed with [`CloseReason::TooSlow`].
    fn publish_to(&self, device: i64, event: ServerEvent);

    /// Closes every connection of `device` with `reason`.
    fn close_device(&self, device: i64, reason: CloseReason);

    /// Whether `device` has an open connection (task 18: such a device is not woken by
    /// push; it hears `HoldReady` over the connection). A bus spread over several
    /// instances must answer for all of them.
    fn is_connected(&self, device: i64) -> bool;
}

/// The bus as the rest of the server uses it. Cheap to clone.
#[derive(Debug, Clone)]
pub struct Events(Arc<dyn EventBus>);

impl Events {
    /// Wraps a bus.
    pub fn new(bus: Arc<dyn EventBus>) -> Self {
        Self(bus)
    }

    /// Single-instance, in-memory bus: `queue` events per connection, at most
    /// `max_per_device` connections per device (the oldest is replaced).
    pub fn in_memory(queue: usize, max_per_device: usize) -> Self {
        Self::new(Arc::new(MemoryEventBus::new(queue, max_per_device)))
    }

    /// See [`EventBus::subscribe`].
    pub fn subscribe(&self, device: i64) -> Subscription {
        self.0.subscribe(device)
    }

    /// See [`EventBus::publish_to`]. This is the call other server areas use.
    pub fn publish_to(&self, device: i64, event: ServerEvent) {
        self.0.publish_to(device, event);
    }

    /// See [`EventBus::close_device`].
    pub fn close_device(&self, device: i64, reason: CloseReason) {
        self.0.close_device(device, reason);
    }

    /// See [`EventBus::is_connected`].
    pub fn is_connected(&self, device: i64) -> bool {
        self.0.is_connected(device)
    }

    /// `HoldReady` to the receiver: a hold for it finished uploading (task 9: call after
    /// the completing transaction commits).
    pub fn hold_ready(&self, receiver_device: i64, hold: &HoldStatus) {
        self.publish_to(
            receiver_device,
            ServerEvent::HoldReady { hold: hold.clone() },
        );
    }

    /// `HoldDelivered` to the sender: the receiver confirmed the hold, with its receipt.
    pub fn hold_delivered(&self, sender_device: i64, hold_id: HoldId, receipt: &[u8]) {
        self.publish_to(
            sender_device,
            ServerEvent::HoldDelivered {
                hold_id,
                receipt: Some(synk_proto::ByteBuf(receipt.to_vec())),
            },
        );
    }

    /// `HoldExpired` to the sender: the hold expired unclaimed or its upload was dropped.
    pub fn hold_expired(&self, sender_device: i64, hold_id: HoldId) {
        self.publish_to(sender_device, ServerEvent::HoldExpired { hold_id });
    }
}

/// The hold store's notifier interface, delivered as events.
impl HoldNotifier for Events {
    fn hold_ready(&self, receiver_device: i64, hold: &HoldStatus) {
        Events::hold_ready(self, receiver_device, hold);
    }

    fn hold_delivered(&self, sender_device: i64, hold_id: HoldId, receipt: &[u8]) {
        Events::hold_delivered(self, sender_device, hold_id, receipt);
    }

    fn hold_expired(&self, sender_device: i64, hold_id: HoldId) {
        Events::hold_expired(self, sender_device, hold_id);
    }
}

/// Devices `a` and `b` just became connected (mutual add or invite accept): each gets
/// `ContactConnected` with the other, then the other's `ContactOnline` if it is online.
pub async fn contacts_connected(state: &AppState, a: i64, b: i64) {
    for (me, other) in [(a, b), (b, a)] {
        let contact = match connected_contact(state, me, other).await {
            Ok(Some(c)) => c,
            // Removed again in the meantime, or a database error (already logged).
            Ok(None) | Err(()) => continue,
        };
        let key = contact.device_key;
        state
            .events
            .publish_to(me, ServerEvent::ContactConnected { contact });
        presence::tell_if_online(state, me, other, key);
    }
}

async fn connected_contact(
    state: &AppState,
    me: i64,
    other: i64,
) -> Result<Option<synk_proto::api::Contact>, ()> {
    let mut conn = state.db.acquire().await.map_err(|e| {
        tracing::warn!(kind = crate::error::db_error_kind(&e), "contact event lost");
    })?;
    let rows = db::contacts::connected_rows(&mut conn, me, Some(other))
        .await
        .map_err(|_| tracing::warn!("contact event lost"))?;
    Ok(rows.into_iter().next().map(|c| c.contact))
}

/// The connection between `a` (who removed it, with device key `a_key`) and `b` was
/// removed: both get `ContactRemoved` with the other's device key.
pub async fn contact_removed(state: &AppState, a: i64, a_key: DeviceKey, b: i64) {
    state
        .events
        .publish_to(b, ServerEvent::ContactRemoved { device_key: a_key });
    match db::devices::device_key_of(&state.db, b).await {
        Ok(Some(b_key)) => state
            .events
            .publish_to(a, ServerEvent::ContactRemoved { device_key: b_key }),
        Ok(None) | Err(_) => tracing::warn!(device_id = a, "contact removed event lost"),
    }
}

/// `device` rotated its certificate to `cert`: its connected contacts get
/// `ContactCertRotated`, its published address (for the old key) is dropped, and relay
/// connections still using another transport key are closed.
pub async fn cert_rotated(state: &AppState, device: i64, cert: &DeviceCert) {
    match db::contacts::connected_contacts_of(&state.db, device).await {
        Ok(contacts) => {
            for c in contacts {
                state.events.publish_to(
                    c.device_id,
                    ServerEvent::ContactCertRotated { cert: cert.clone() },
                );
            }
        }
        Err(_) => tracing::warn!(device_id = device, "certificate rotation event lost"),
    }
    state.presence.store().clear_addr(device);
    let dropped = state
        .relay
        .disconnect_device(device, Some(&cert.transport_key));
    if dropped > 0 {
        tracing::info!(
            device_id = device,
            connections = dropped,
            "relay connections of a rotated-away key closed"
        );
    }
}

/// The administrator approved a username recovery: the device row now has the new
/// keys. Its connected contacts get `ContactCertRotated` with the new certificate (a
/// different device key, so their client blocks with the key-change warning), the old
/// key's published address and relay connections are dropped, and its event streams are
/// closed (its sessions were deleted). Senders of holds that were deleted get
/// `HoldExpired`.
pub async fn recovery_approved(state: &AppState, done: &crate::db::recovery::Approved) {
    cert_rotated(state, done.device_id, &done.cert).await;
    state.presence.store().forget(done.device_id);
    state
        .events
        .close_device(done.device_id, CloseReason::SessionEnded);
    for (sender, hold) in &done.open_holds {
        state.events.hold_expired(*sender, *hold);
    }
}

/// The administrator changed `device`'s account status to `status` (PROTOCOL §8.2
/// "Account approval"): its event connections get `AccountStatus`. A device that is no
/// longer approved loses its relay connections (its contacts see it go offline) and
/// its published address; a disabled one (whose sessions were just deleted) also has
/// its event connections closed with `SESSION_ENDED` after that event.
pub fn account_status_changed(state: &AppState, device: i64, status: AccountStatus) {
    state
        .events
        .publish_to(device, ServerEvent::AccountStatus { status });
    if status != AccountStatus::Approved {
        state.presence.store().clear_addr(device);
        let closed = state.relay.disconnect_device(device, None);
        if closed > 0 {
            tracing::info!(
                device_id = device,
                connections = closed,
                "relay connections of an account that is no longer approved closed"
            );
        }
    }
    if status == AccountStatus::Disabled {
        state.events.close_device(device, CloseReason::SessionEnded);
    }
}

/// The release job released these devices: their former contacts get
/// `ContactRemoved`, and their relay and event connections are closed.
pub fn devices_released(state: &AppState, released: &[Released]) {
    for r in released {
        for &c in &r.contacts {
            state.events.publish_to(
                c,
                ServerEvent::ContactRemoved {
                    device_key: r.device_key,
                },
            );
        }
        state.relay.disconnect_device(r.id, None);
        state.presence.store().forget(r.id);
        state.events.close_device(r.id, CloseReason::SessionEnded);
    }
}

/// One open connection in [`MemoryEventBus`].
#[derive(Debug)]
struct Sub {
    id: u64,
    tx: mpsc::Sender<Arc<ServerEvent>>,
    reason: Arc<OnceLock<CloseReason>>,
}

impl Sub {
    /// Records why and drops the sender, which ends the connection's `recv`.
    fn close(self, reason: CloseReason) {
        let _ = self.reason.set(reason);
    }
}

#[derive(Debug, Default)]
struct BusState {
    next_id: u64,
    devices: HashMap<i64, Vec<Sub>>,
}

#[derive(Debug)]
struct BusInner {
    queue: usize,
    max_per_device: usize,
    state: Mutex<BusState>,
}

impl BusInner {
    fn lock(&self) -> MutexGuard<'_, BusState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// In-memory [`EventBus`] for a single server instance.
#[derive(Debug, Clone)]
pub struct MemoryEventBus(Arc<BusInner>);

impl MemoryEventBus {
    /// `queue` events buffered per connection (at least 1); at most `max_per_device`
    /// connections per device (at least 1).
    pub fn new(queue: usize, max_per_device: usize) -> Self {
        Self(Arc::new(BusInner {
            queue: queue.max(1),
            max_per_device: max_per_device.max(1),
            state: Mutex::default(),
        }))
    }

    /// Open connections (for tests and metrics).
    pub fn connections(&self) -> usize {
        self.0.lock().devices.values().map(Vec::len).sum()
    }
}

impl EventBus for MemoryEventBus {
    fn subscribe(&self, device: i64) -> Subscription {
        let (tx, rx) = mpsc::channel(self.0.queue);
        let reason = Arc::new(OnceLock::new());
        let id = {
            let mut st = self.0.lock();
            st.next_id += 1;
            let id = st.next_id;
            let subs = st.devices.entry(device).or_default();
            while subs.len() >= self.0.max_per_device {
                subs.remove(0).close(CloseReason::Replaced);
            }
            subs.push(Sub {
                id,
                tx,
                reason: reason.clone(),
            });
            id
        };
        let bus: Weak<BusInner> = Arc::downgrade(&self.0);
        Subscription::new(
            rx,
            reason,
            Box::new(move || {
                if let Some(bus) = bus.upgrade() {
                    let mut st = bus.lock();
                    if let Some(subs) = st.devices.get_mut(&device) {
                        subs.retain(|s| s.id != id);
                        if subs.is_empty() {
                            st.devices.remove(&device);
                        }
                    }
                }
            }),
        )
    }

    fn publish_to(&self, device: i64, event: ServerEvent) {
        let mut st = self.0.lock();
        let Some(subs) = st.devices.get_mut(&device) else {
            return;
        };
        let event = Arc::new(event);
        let mut kept = Vec::with_capacity(subs.len());
        for sub in subs.drain(..) {
            match sub.tx.try_send(event.clone()) {
                Ok(()) => kept.push(sub),
                Err(mpsc::error::TrySendError::Full(_)) => {
                    tracing::info!(device_id = device, "event queue full, connection closed");
                    sub.close(CloseReason::TooSlow);
                }
                // The connection is already gone; its drop hook removes it too.
                Err(mpsc::error::TrySendError::Closed(_)) => {}
            }
        }
        if kept.is_empty() {
            st.devices.remove(&device);
        } else {
            *subs = kept;
        }
    }

    fn close_device(&self, device: i64, reason: CloseReason) {
        let removed = self.0.lock().devices.remove(&device);
        for sub in removed.into_iter().flatten() {
            sub.close(reason);
        }
    }

    fn is_connected(&self, device: i64) -> bool {
        self.0
            .lock()
            .devices
            .get(&device)
            .is_some_and(|subs| subs.iter().any(|s| !s.tx.is_closed()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(n: u8) -> ServerEvent {
        ServerEvent::ContactOffline {
            device_key: DeviceKey([n; 65]),
        }
    }

    #[tokio::test]
    async fn delivers_only_to_the_addressed_device() {
        let bus = MemoryEventBus::new(8, 4);
        let mut a = bus.subscribe(1);
        let mut b = bus.subscribe(2);
        bus.publish_to(1, ev(1));
        bus.publish_to(3, ev(3)); // nobody listening: dropped
        assert_eq!(a.recv().await.as_deref(), Some(&ev(1)));
        bus.publish_to(2, ev(2));
        assert_eq!(b.recv().await.as_deref(), Some(&ev(2)));
        assert!(a.rx.try_recv().is_err(), "nothing else for device 1");
    }

    #[tokio::test]
    async fn a_full_queue_closes_only_that_connection() {
        let bus = MemoryEventBus::new(2, 4);
        let mut slow = bus.subscribe(1);
        let mut fast = bus.subscribe(1);
        for n in 0..3 {
            bus.publish_to(1, ev(n));
            // The fast one keeps up.
            assert_eq!(fast.recv().await.as_deref(), Some(&ev(n)));
        }
        // The slow one got the first two, then was closed instead of blocking anyone.
        assert_eq!(slow.recv().await.as_deref(), Some(&ev(0)));
        assert_eq!(slow.recv().await.as_deref(), Some(&ev(1)));
        assert!(slow.recv().await.is_none());
        assert_eq!(slow.close_reason(), Some(CloseReason::TooSlow));
        assert_eq!(fast.close_reason(), None);
        assert_eq!(bus.connections(), 1);
    }

    #[tokio::test]
    async fn oldest_connection_is_replaced_and_drop_unsubscribes() {
        let bus = MemoryEventBus::new(4, 2);
        let mut first = bus.subscribe(1);
        let second = bus.subscribe(1);
        let _third = bus.subscribe(1);
        assert!(first.recv().await.is_none());
        assert_eq!(first.close_reason(), Some(CloseReason::Replaced));
        assert_eq!(bus.connections(), 2);
        drop(second);
        assert_eq!(bus.connections(), 1);
    }

    #[tokio::test]
    async fn close_device_ends_its_connections() {
        let bus = MemoryEventBus::new(4, 4);
        let mut a = bus.subscribe(1);
        let mut other = bus.subscribe(2);
        bus.close_device(1, CloseReason::SessionEnded);
        assert!(a.recv().await.is_none());
        assert_eq!(a.close_reason(), Some(CloseReason::SessionEnded));
        bus.publish_to(2, ev(2));
        assert_eq!(other.recv().await.as_deref(), Some(&ev(2)));
    }

    #[tokio::test]
    async fn is_connected_follows_open_subscriptions() {
        let bus = MemoryEventBus::new(4, 4);
        assert!(!bus.is_connected(1));
        let a = bus.subscribe(1);
        assert!(bus.is_connected(1));
        assert!(!bus.is_connected(2));
        drop(a);
        assert!(!bus.is_connected(1));
        let _b = bus.subscribe(1);
        bus.close_device(1, CloseReason::SessionEnded);
        assert!(!bus.is_connected(1));
    }

    #[test]
    fn close_codes_match_the_protocol() {
        assert_eq!(CloseReason::SessionEnded.code(), 4001);
        assert_eq!(CloseReason::TooSlow.code(), 4008);
        assert_eq!(CloseReason::Replaced.code(), 4009);
    }
}
