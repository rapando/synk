//! [`EngineControl`]: a weak handle on a running engine for the server link (task 22)
//! and the platform layer.
//!
//! The link learns of contacts coming online, being removed, and of network changes;
//! through this handle it asks the engine to dial a peer now, to cut a peer off, and it
//! reads the endpoint's address and relay state to publish presence. The handle does
//! not keep the engine alive: once the [`Engine`] is shut down or dropped every call is
//! a no-op.

use std::sync::{Arc, Weak};

use synk_proto::api::PeerAddr;
use synk_proto::identity::DeviceKey;
use tokio::sync::Notify;

use super::{Engine, Inner, lock, session};
use crate::net::{CloseCode, NetChanges, NetStatus};

/// A weak handle on a running [`Engine`]. Cheap to clone.
#[derive(Debug, Clone)]
pub struct EngineControl {
    inner: Weak<Inner>,
}

impl Engine {
    /// A handle for the server link and the platform layer.
    pub fn control(&self) -> EngineControl {
        EngineControl {
            inner: Arc::downgrade(&self.inner),
        }
    }
}

impl Inner {
    /// The wake-up of `peer`'s reconnect loop.
    pub(crate) fn peer_nudge(&self, peer: &DeviceKey) -> Arc<Notify> {
        lock(&self.peer_nudges)
            .entry(*peer)
            .or_insert_with(|| Arc::new(Notify::new()))
            .clone()
    }
}

impl EngineControl {
    fn live(&self) -> Option<Arc<Inner>> {
        self.inner.upgrade().filter(|i| !i.stopping())
    }

    /// True if both handles are for the same engine.
    pub fn is_same(&self, other: &EngineControl) -> bool {
        Weak::ptr_eq(&self.inner, &other.inner)
    }

    /// True while the engine runs.
    pub fn is_running(&self) -> bool {
        self.live().is_some()
    }

    /// Dials `peer` now if a transfer or a cancellation is waiting for it, instead of
    /// waiting out the reconnect backoff (the contact came online, or has a new
    /// address: a dial in progress switches to it).
    pub fn retry_peer(&self, peer: &DeviceKey) {
        if let Some(inner) = self.live() {
            // A dial in progress takes the wake-up (and the newer address); otherwise
            // `notify_one` keeps it for the reconnect loop.
            inner.peer_nudge(peer).notify_one();
            session::want_session_if_needed(&inner, *peer);
        }
    }

    /// Dials every disconnected peer now (network back).
    pub fn retry_now(&self) {
        if let Some(inner) = self.live() {
            inner.nudge.notify_waiters();
        }
    }

    /// Closes the connection with `peer` (it is no longer a contact). Its transfers try
    /// to reconnect, find that the peer is not a contact, and end
    /// `Failed(NotContact)`; the peer sees the close code "not a contact".
    pub fn disconnect_peer(&self, peer: &DeviceKey) {
        if let Some(inner) = self.live()
            && let Some(s) = session::live_session(&inner, peer)
        {
            s.conn().close(CloseCode::NotContact, "not a contact");
        }
    }

    /// A contact rotated its keys (`ContactCertRotated`, or a newer certificate from the
    /// contact list): a live session with it that still runs on another transport key
    /// than `cert` certifies is closed (security review L5), so it re-authenticates
    /// with the new key; a key the contact gave up may have been stolen. Its transfers
    /// pause and reconnect, and `Hello` then has to present the new certificate.
    pub fn peer_cert_rotated(&self, cert: &synk_proto::identity::DeviceCert) {
        if let Some(inner) = self.live()
            && let Some(s) = session::live_session(&inner, &cert.device_key)
            && s.conn().remote() != cert.transport_key
        {
            s.close_normal("peer keys rotated");
        }
    }

    /// This device's current address, for presence.
    pub fn addr(&self) -> Option<PeerAddr> {
        self.live().map(|i| i.node.addr())
    }

    /// The endpoint's address and relay connection.
    pub fn net_status(&self) -> Option<NetStatus> {
        self.live().map(|i| i.node.status())
    }

    /// Changes of [`EngineControl::net_status`] from now on.
    pub fn net_changes(&self) -> Option<NetChanges> {
        self.live().map(|i| i.node.changes())
    }

    /// A hold event from the server (`HoldReady`, `HoldDelivered`, `HoldExpired`), for
    /// the held route. Other events are ignored.
    pub fn hold_event(&self, event: &synk_proto::api::ServerEvent) {
        if let Some(inner) = self.live()
            && let Some(rt) = &inner.hold
        {
            rt.server_event(event.clone());
        }
    }

    /// The server link (re)connected: presence is current and the hold store reachable.
    /// The engine re-reads its holds (events are not replayed) and continues uploads
    /// and downloads that waited for the server.
    pub fn link_connected(&self) {
        if let Some(inner) = self.live()
            && let Some(rt) = &inner.hold
        {
            rt.link_up();
        }
    }

    /// The contact `peer` came online or went offline (presence). Offline starts the
    /// upload of sends waiting for it; online is also announced with
    /// [`EngineControl::retry_peer`].
    pub fn peer_presence(&self, peer: &DeviceKey, online: bool) {
        if let Some(inner) = self.live()
            && let Some(rt) = &inner.hold
        {
            rt.presence(*peer, online);
        }
    }

    /// Tells the network layer that connectivity may have changed (platform callback,
    /// task 17) and dials disconnected peers now.
    pub async fn network_change(&self) {
        let Some(inner) = self.live() else {
            return;
        };
        inner.node.network_change().await;
        inner.nudge.notify_waiters();
    }
}
