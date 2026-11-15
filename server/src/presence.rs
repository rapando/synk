//! Presence (PROTOCOL §8.2 "Presence"; SPEC §6 "Presence / brokering").
//!
//! A device is **online** while its endpoint holds at least one connection to the relay
//! ([`crate::relay`] calls [`PresenceStore::connected`] / [`PresenceStore::disconnected`]
//! from the relay's access hooks). `PUT /v1/presence` stores the device's latest
//! [`PeerAddr`]. Only connected contacts ever see either (`GET /v1/presence/{key}`,
//! `ContactOnline` / `ContactOffline` events).
//!
//! Address lifetime: an address is served only while the device is online. One that
//! was published while offline, or left behind by a disconnect, is kept for
//! `SYNK_PRESENCE_ADDR_TTL_SECS` (default 5 min) so a quick relay reconnect does not
//! lose it, then dropped. An address whose transport key is not the key the device is
//! connected with (a certificate rotation in between) is never served; the device's
//! connected key and the relay URL are served instead until it publishes again.
//!
//! State sits behind [`PresenceStore`] so it can move out of the process (for example
//! PostgreSQL `LISTEN/NOTIFY` with a local view per instance, see PROTOCOL §8.2). This
//! build has one implementation, [`MemoryPresence`]: one server instance, state lost
//! on restart (clients reconnect to the relay, which rebuilds it within seconds).

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use synk_proto::api::{PeerAddr, PresenceResponse, ServerEvent};
use synk_proto::identity::{DeviceKey, TransportKey};

use crate::db;
use crate::db::contacts::ConnectedContact;
use crate::state::AppState;

/// Above this many tracked devices, offline entries past their TTL are pruned.
const PRUNE_AT: usize = 10_000;

/// Reachability of one device as presence reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PresenceState {
    /// Connected to the relay.
    pub online: bool,
    /// Where to reach it; `Some` exactly when online.
    pub addr: Option<PeerAddr>,
}

/// Presence state. Every method is quick and never blocks on I/O, so it may be called
/// from the relay's synchronous disconnect hook. `device` is `devices.id`; `conn` is a
/// process-unique id for one relay connection.
pub trait PresenceStore: Send + Sync + fmt::Debug + 'static {
    /// A relay connection of `device`, authenticated as `transport_key`, opened. Returns
    /// true when the device was offline before (it just came online).
    fn connected(&self, device: i64, conn: u64, transport_key: TransportKey, now: i64) -> bool;

    /// Relay connection `conn` of `device` closed. Returns true when it was the device's
    /// last one (it just went offline).
    fn disconnected(&self, device: i64, conn: u64, now: i64) -> bool;

    /// Stores the address `device` published.
    fn publish(&self, device: i64, addr: PeerAddr, now: i64);

    /// Drops the published address (its transport key was rotated away).
    fn clear_addr(&self, device: i64);

    /// Forgets everything about `device` (released).
    fn forget(&self, device: i64);

    /// The device's current presence.
    fn get(&self, device: i64, now: i64) -> PresenceState;
}

/// Presence plus the lock that orders presence events (see [`announce`]).
#[derive(Debug, Clone)]
pub struct Presence {
    store: Arc<dyn PresenceStore>,
    order: Arc<Mutex<()>>,
}

impl Presence {
    /// Wraps a store.
    pub fn new(store: Arc<dyn PresenceStore>) -> Self {
        Self {
            store,
            order: Arc::default(),
        }
    }

    /// Single-instance, in-memory presence. `relay_url` is what an online device that has
    /// not published an address is reachable at.
    pub fn in_memory(addr_ttl_secs: i64, relay_url: Option<String>) -> Self {
        Self::new(Arc::new(MemoryPresence::new(addr_ttl_secs, relay_url)))
    }

    /// The store.
    pub fn store(&self) -> &dyn PresenceStore {
        self.store.as_ref()
    }

    /// Held while a device's presence is read and its event queued, so that the last
    /// event a contact receives about a device always reflects its latest state.
    fn order(&self) -> MutexGuard<'_, ()> {
        self.order.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The API view of `device`.
    pub fn response(&self, device: i64, device_key: DeviceKey, now: i64) -> PresenceResponse {
        let p = self.store.get(device, now);
        PresenceResponse {
            device_key,
            online: p.online,
            addr: p.addr,
        }
    }
}

/// Sends `device`'s current presence (`ContactOnline` with its address, or
/// `ContactOffline`) to each of its connected contacts. Called after every change:
/// relay connect and disconnect, and a published address while online.
///
/// The contact list is read first; then, under the order lock, the *current* state is
/// read and queued. Two announcements racing for the same device therefore cannot leave
/// a contact with the older state last.
pub async fn announce(state: &AppState, device: i64, device_key: DeviceKey) {
    let contacts = match db::contacts::connected_contacts_of(&state.db, device).await {
        Ok(c) => c,
        Err(_) => {
            // Logged by the error conversion; contacts catch up at the next change or
            // when their event connection starts again (snapshot).
            tracing::warn!(device_id = device, "presence not announced");
            return;
        }
    };
    if contacts.is_empty() {
        return;
    }
    let _order = state.presence.order();
    let event = presence_event(&state.presence, device, device_key, state.now());
    for c in &contacts {
        state.events.publish_to(c.device_id, event.clone());
    }
}

/// [`announce`] on a new task, for synchronous callers (the relay's disconnect hook).
pub fn announce_later(state: &AppState, device: i64, device_key: DeviceKey) {
    let Ok(rt) = tokio::runtime::Handle::try_current() else {
        tracing::warn!(device_id = device, "no runtime: presence not announced");
        return;
    };
    let state = state.clone();
    rt.spawn(async move { announce(&state, device, device_key).await });
}

/// Sends `to` the presence of `about` (who just became `to`'s contact), if online.
pub fn tell_if_online(state: &AppState, to: i64, about: i64, about_key: DeviceKey) {
    let _order = state.presence.order();
    if let event @ ServerEvent::ContactOnline { .. } =
        presence_event(&state.presence, about, about_key, state.now())
    {
        state.events.publish_to(to, event);
    }
}

/// The presence of each contact, for the first frame of an event connection. Contacts
/// whose account is not approved (disabled) are left out: they are invisible in
/// presence.
pub fn snapshot(state: &AppState, contacts: &[ConnectedContact]) -> Vec<PresenceResponse> {
    let _order = state.presence.order();
    let now = state.now();
    contacts
        .iter()
        .filter(|c| c.approved)
        .map(|c| {
            state
                .presence
                .response(c.device_id, c.contact.device_key, now)
        })
        .collect()
}

fn presence_event(
    presence: &Presence,
    device: i64,
    device_key: DeviceKey,
    now: i64,
) -> ServerEvent {
    match presence.store.get(device, now) {
        PresenceState {
            online: true,
            addr: Some(addr),
        } => ServerEvent::ContactOnline { device_key, addr },
        _ => ServerEvent::ContactOffline { device_key },
    }
}

/// One device's entry in [`MemoryPresence`].
#[derive(Debug, Default)]
struct Entry {
    /// Open relay connections and the transport key each authenticated with, oldest
    /// first.
    conns: Vec<(u64, TransportKey)>,
    /// Last published address.
    addr: Option<PeerAddr>,
    /// Last publish or last disconnect (Unix seconds); the TTL counts from here.
    touched: i64,
}

impl Entry {
    fn expired(&self, ttl: i64, now: i64) -> bool {
        self.conns.is_empty() && now >= self.touched.saturating_add(ttl)
    }
}

/// In-memory [`PresenceStore`] for a single server instance.
pub struct MemoryPresence {
    addr_ttl_secs: i64,
    relay_url: Option<String>,
    devices: Mutex<HashMap<i64, Entry>>,
}

impl fmt::Debug for MemoryPresence {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MemoryPresence")
            .field("devices", &self.lock().len())
            .finish_non_exhaustive()
    }
}

impl MemoryPresence {
    /// Addresses of offline devices are dropped `addr_ttl_secs` after their last publish
    /// or disconnect; `relay_url` is served for an online device without an address.
    pub fn new(addr_ttl_secs: i64, relay_url: Option<String>) -> Self {
        Self {
            addr_ttl_secs,
            relay_url,
            devices: Mutex::default(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<i64, Entry>> {
        self.devices.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn prune(&self, map: &mut HashMap<i64, Entry>, now: i64) {
        if map.len() > PRUNE_AT {
            map.retain(|_, e| !e.expired(self.addr_ttl_secs, now));
        }
    }
}

impl PresenceStore for MemoryPresence {
    fn connected(&self, device: i64, conn: u64, transport_key: TransportKey, now: i64) -> bool {
        let mut map = self.lock();
        let e = map.entry(device).or_default();
        let was_offline = e.conns.is_empty();
        if was_offline && e.expired(self.addr_ttl_secs, now) {
            e.addr = None;
        }
        e.conns.push((conn, transport_key));
        was_offline
    }

    fn disconnected(&self, device: i64, conn: u64, now: i64) -> bool {
        let mut map = self.lock();
        let Some(e) = map.get_mut(&device) else {
            return false;
        };
        let before = e.conns.len();
        e.conns.retain(|(c, _)| *c != conn);
        let went_offline = before > 0 && e.conns.is_empty();
        if went_offline {
            e.touched = now;
        }
        self.prune(&mut map, now);
        went_offline
    }

    fn publish(&self, device: i64, addr: PeerAddr, now: i64) {
        let mut map = self.lock();
        let e = map.entry(device).or_default();
        e.addr = Some(addr);
        e.touched = now;
        self.prune(&mut map, now);
    }

    fn clear_addr(&self, device: i64) {
        if let Some(e) = self.lock().get_mut(&device) {
            e.addr = None;
        }
    }

    fn forget(&self, device: i64) {
        self.lock().remove(&device);
    }

    fn get(&self, device: i64, _now: i64) -> PresenceState {
        let map = self.lock();
        let Some(e) = map.get(&device) else {
            return PresenceState {
                online: false,
                addr: None,
            };
        };
        // The newest connection's key is the one the device uses now.
        let Some((_, key)) = e.conns.last() else {
            return PresenceState {
                online: false,
                addr: None,
            };
        };
        let addr = match &e.addr {
            Some(a) if a.transport_key == *key => a.clone(),
            _ => PeerAddr {
                transport_key: *key,
                relay_url: self.relay_url.clone(),
                direct_addrs: Vec::new(),
            },
        };
        PresenceState {
            online: true,
            addr: Some(addr),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RELAY: &str = "https://relay.example";

    fn addr(key: u8, direct: &str) -> PeerAddr {
        PeerAddr {
            transport_key: TransportKey([key; 32]),
            relay_url: Some(RELAY.into()),
            direct_addrs: vec![direct.into()],
        }
    }

    fn store() -> MemoryPresence {
        MemoryPresence::new(300, Some(RELAY.into()))
    }

    #[test]
    fn online_while_any_relay_connection_is_open() {
        let p = store();
        assert!(!p.get(1, 0).online);
        assert!(p.connected(1, 10, TransportKey([1; 32]), 0));
        assert!(
            !p.connected(1, 11, TransportKey([1; 32]), 0),
            "second connection"
        );
        assert!(!p.disconnected(1, 10, 5), "one connection left");
        assert!(p.get(1, 5).online);
        assert!(p.disconnected(1, 11, 6), "last connection");
        assert_eq!(
            p.get(1, 6),
            PresenceState {
                online: false,
                addr: None
            }
        );
        assert!(!p.disconnected(1, 11, 7), "unknown connection");
        assert!(!p.disconnected(2, 1, 7), "unknown device");
    }

    #[test]
    fn serves_the_published_address_only_while_online() {
        let p = store();
        p.publish(1, addr(1, "10.0.0.1:1"), 0);
        assert_eq!(p.get(1, 0).addr, None, "offline");
        p.connected(1, 10, TransportKey([1; 32]), 1);
        assert_eq!(p.get(1, 1).addr, Some(addr(1, "10.0.0.1:1")));
        p.publish(1, addr(1, "10.0.0.2:2"), 2);
        assert_eq!(p.get(1, 2).addr, Some(addr(1, "10.0.0.2:2")));
    }

    #[test]
    fn falls_back_to_the_relay_without_an_address_for_the_connected_key() {
        let p = store();
        p.connected(1, 10, TransportKey([1; 32]), 0);
        let fallback = PeerAddr {
            transport_key: TransportKey([1; 32]),
            relay_url: Some(RELAY.into()),
            direct_addrs: vec![],
        };
        assert_eq!(p.get(1, 0).addr, Some(fallback.clone()));
        // An address for another (rotated-away) key is not served.
        p.publish(1, addr(9, "10.0.0.9:9"), 1);
        assert_eq!(p.get(1, 1).addr, Some(fallback.clone()));
        p.publish(1, addr(1, "10.0.0.1:1"), 2);
        p.clear_addr(1);
        assert_eq!(p.get(1, 2).addr, Some(fallback));
    }

    #[test]
    fn addresses_of_offline_devices_expire() {
        let p = store();
        p.connected(1, 10, TransportKey([1; 32]), 0);
        p.publish(1, addr(1, "10.0.0.1:1"), 0);
        p.disconnected(1, 10, 100);
        // Back within the TTL: the address is still there.
        p.connected(1, 11, TransportKey([1; 32]), 399);
        assert_eq!(p.get(1, 399).addr, Some(addr(1, "10.0.0.1:1")));
        p.disconnected(1, 11, 400);
        // Back after the TTL: dropped.
        p.connected(1, 12, TransportKey([1; 32]), 700);
        assert_eq!(p.get(1, 700).addr.map(|a| a.direct_addrs), Some(vec![]));
    }

    #[test]
    fn forget_drops_everything() {
        let p = store();
        p.connected(1, 10, TransportKey([1; 32]), 0);
        p.forget(1);
        assert!(!p.get(1, 0).online);
        // A late disconnect of the forgotten connection is harmless.
        assert!(!p.disconnected(1, 10, 1));
    }
}
