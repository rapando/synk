//! The server-backed [`ContactPolicy`] and [`AddressBook`] (`docs/PROTOCOL.md` §2 "Who
//! may connect", "Addressing"; §3.3 pinning).
//!
//! Contacts come from `GET /v1/contacts`, `ContactConnected`, invite accepts and mutual
//! adds; presence from the event stream's `PresenceSnapshot` and `ContactOnline` /
//! `ContactOffline`, falling back to `GET /v1/presence/{key}` while the stream is down.
//!
//! **Pinning.** The first device key seen for a username is pinned (connection time) and
//! written to `<state>/link/contacts.cbor` before anything uses it (every pin change is
//! written durably first, then installed: `Shared::update_pins`). A contact's certificate is accepted only if
//! it verifies under the pinned key and its generation is not lower than the highest
//! accepted (rollback refused). A different device key for a pinned username blocks the
//! contact ([`PeerStatus::KeyChanged`], a [`LinkEvent::KeyChanged`]) until the person
//! removes the contact (which forgets the pin) and connects again. A contact the server
//! removed (the other side removed us, or the account was released) keeps its pin but
//! is no longer connected: its sessions are closed and its transfers end
//! `Failed(NotContact)`; a later connection under the same key restores it silently,
//! under another key it is a key change.
//!
//! The pins are loaded at start-up, so the engine accepts and dials known contacts
//! before the server answers (offline start); the server only adds, updates, or removes.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde::{Deserialize, Serialize};
use synk_proto::api::{Contact, ContactList, PeerAddr, PresenceResponse, WaitingAdd};
use synk_proto::codec::{from_cbor, to_cbor};
use synk_proto::identity::{DeviceCert, DeviceKey, TransportKey};
use synk_proto::username::Username;

use super::{ContactInfo, ContactStatus, ContactsView, LinkEvent, Shared};
use crate::contacts::{AddressBook, ContactPolicy, LookupFuture, PeerStatus};
use crate::keystore::write_private_atomic;

const CONTACTS_VERSION: u16 = 1;

/// One pinned contact, as stored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct StoredContact {
    pub username: Username,
    /// The pinned device key.
    pub device_key: DeviceKey,
    /// The newest certificate accepted under the pin.
    pub cert: DeviceCert,
    /// Unix seconds the connection was made (server's `since`).
    pub since: i64,
    /// Connected now (false: removed by the server; the pin is kept).
    pub connected: bool,
    /// Another device key the server presented for this username (blocked).
    #[serde(default)]
    pub presented_key: Option<DeviceKey>,
    /// Marked as one of the person's own devices ("my devices", SPEC §5). Local only;
    /// kept with the pin, so removing the contact forgets it too.
    #[serde(default)]
    pub mine: bool,
    /// Transport keys of certificates this pin replaced with newer ones (the latest
    /// [`MAX_RETIRED_KEYS`]). Presence never vouches for them (security review L2): a
    /// lying server cannot make an old, possibly stolen key pass the connection hook.
    #[serde(default)]
    pub retired: Vec<TransportKey>,
}

/// Retired transport keys remembered per contact.
const MAX_RETIRED_KEYS: usize = 8;

impl StoredContact {
    fn usable(&self) -> bool {
        self.connected && self.presented_key.is_none()
    }

    /// Takes a newer certificate; the old transport key is retired.
    fn replace_cert(&mut self, cert: &DeviceCert) {
        let old = self.cert.transport_key;
        if old != cert.transport_key && !self.retired.contains(&old) {
            self.retired.push(old);
            if self.retired.len() > MAX_RETIRED_KEYS {
                self.retired.remove(0);
            }
        }
        self.retired.retain(|k| *k != cert.transport_key);
        self.cert = cert.clone();
    }
}

#[derive(Serialize, Deserialize)]
struct ContactsDoc {
    version: u16,
    contacts: Vec<StoredContact>,
}

/// A contact's presence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Presence {
    pub online: bool,
    pub addr: Option<PeerAddr>,
}

/// What the directory knows. The pins (`contacts`) change only through
/// `Shared::update_pins`: a copy is changed, written to disk, and only then installed,
/// so nothing uses a pin that a crash could still lose.
#[derive(Debug, Default, Clone)]
pub(crate) struct DirState {
    contacts: HashMap<Username, StoredContact>,
    presence: HashMap<DeviceKey, Presence>,
    /// The event stream is connected and its snapshot applied: offline means offline.
    pub presence_live: bool,
    waiting: Vec<WaitingAdd>,
    /// Bumped at every change of `contacts` (a write is needed).
    version: u64,
}

/// What applying one server `Contact` did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Applied {
    /// Newly pinned, or connected again under the pinned key.
    Connected,
    /// Already connected; the certificate may have been updated.
    Unchanged,
    /// The username presents another device key than the pinned one.
    KeyChanged {
        pinned: DeviceKey,
        presented: DeviceKey,
    },
    /// The certificate does not verify or is not for the stated device key: ignored.
    Invalid,
}

impl DirState {
    fn by_device(&self, device: &DeviceKey) -> Option<&StoredContact> {
        self.contacts.values().find(|c| c.device_key == *device)
    }

    fn by_device_mut(&mut self, device: &DeviceKey) -> Option<&mut StoredContact> {
        self.contacts.values_mut().find(|c| c.device_key == *device)
    }

    fn changed(&mut self) {
        self.version += 1;
    }

    /// Applies a contact the server reports as connected (PROTOCOL §3.3 pinning).
    pub(crate) fn apply_contact(&mut self, c: &Contact) -> Applied {
        if c.cert.device_key != c.device_key || c.cert.verify_self_signature().is_err() {
            return Applied::Invalid;
        }
        let applied = match self.contacts.get_mut(&c.username) {
            Some(entry) if entry.device_key == c.device_key => {
                let was = entry.usable();
                let mut changed = false;
                if !entry.connected || entry.presented_key.is_some() {
                    entry.connected = true;
                    entry.presented_key = None;
                    entry.since = c.since;
                    changed = true;
                }
                // Generation rollback is refused: the newest accepted certificate stays.
                if c.cert.generation > entry.cert.generation {
                    entry.replace_cert(&c.cert);
                    changed = true;
                }
                let applied = if was {
                    Applied::Unchanged
                } else {
                    Applied::Connected
                };
                (applied, changed)
            }
            Some(entry) => {
                let pinned = entry.device_key;
                let new = entry.presented_key != Some(c.device_key) || !entry.connected;
                entry.presented_key = Some(c.device_key);
                entry.connected = true;
                let applied = Applied::KeyChanged {
                    pinned,
                    presented: c.device_key,
                };
                if new {
                    (applied, true)
                } else {
                    (Applied::Unchanged, false)
                }
            }
            None => {
                self.contacts.insert(
                    c.username.clone(),
                    StoredContact {
                        username: c.username.clone(),
                        device_key: c.device_key,
                        cert: c.cert.clone(),
                        since: c.since,
                        connected: true,
                        presented_key: None,
                        mine: false,
                        retired: Vec::new(),
                    },
                );
                (Applied::Connected, true)
            }
        };
        if applied.1 {
            self.changed();
        }
        applied.0
    }

    /// The server's full list: applies every contact and disconnects the ones that are
    /// gone. Returns the events and the device keys to cut off.
    pub(crate) fn reconcile(&mut self, list: &ContactList) -> (Vec<LinkEvent>, Vec<DeviceKey>) {
        let mut events = Vec::new();
        let mut cut = Vec::new();
        let mut changed = false;
        let listed: HashSet<&Username> = list.contacts.iter().map(|c| &c.username).collect();
        for c in &list.contacts {
            match self.apply_contact(c) {
                Applied::Connected => changed = true,
                Applied::KeyChanged { pinned, presented } => {
                    changed = true;
                    cut.push(pinned);
                    events.push(LinkEvent::KeyChanged {
                        username: c.username.clone(),
                        pinned,
                        presented,
                    });
                }
                Applied::Unchanged | Applied::Invalid => {}
            }
        }
        let gone: Vec<Username> = self
            .contacts
            .values()
            .filter(|c| c.connected && !listed.contains(&c.username))
            .map(|c| c.username.clone())
            .collect();
        if !gone.is_empty() {
            for name in gone {
                if let Some(entry) = self.contacts.get_mut(&name) {
                    entry.connected = false;
                    entry.presented_key = None;
                    cut.push(entry.device_key);
                }
            }
            changed = true;
            self.changed();
        }
        if self.waiting != list.waiting {
            self.waiting = list.waiting.clone();
            changed = true;
        }
        if changed {
            events.push(LinkEvent::ContactsChanged);
        }
        (events, cut)
    }

    /// `ContactRemoved{device_key}`: the pair is no longer connected. Returns true if a
    /// connected contact was affected.
    pub(crate) fn remove_device(&mut self, device: &DeviceKey) -> bool {
        let mut hit = false;
        for c in self.contacts.values_mut() {
            if (c.device_key == *device || c.presented_key == Some(*device)) && c.connected {
                c.connected = false;
                c.presented_key = None;
                hit = true;
            }
        }
        if hit {
            self.changed();
        }
        hit
    }

    /// Forgets the pin (the person removed the contact).
    pub(crate) fn forget(&mut self, username: &Username) -> Option<StoredContact> {
        let gone = self.contacts.remove(username);
        self.waiting.retain(|w| w.username != *username);
        if gone.is_some() {
            self.changed();
        }
        gone
    }

    /// Marks or unmarks a pinned contact as one of the person's own devices. Returns
    /// `None` if `username` is not pinned, otherwise whether anything changed.
    pub(crate) fn set_mine(&mut self, username: &Username, mine: bool) -> Option<bool> {
        let entry = self.contacts.get_mut(username)?;
        if entry.mine == mine {
            return Some(false);
        }
        entry.mine = mine;
        self.changed();
        Some(true)
    }

    /// A newer certificate for a pinned, usable contact (rotation event or `Hello`).
    /// Returns true if it was taken.
    pub(crate) fn update_cert(&mut self, cert: &DeviceCert) -> bool {
        if cert.verify_self_signature().is_err() {
            return false;
        }
        let Some(entry) = self.by_device_mut(&cert.device_key) else {
            return false;
        };
        if !entry.usable() || cert.generation <= entry.cert.generation {
            return false;
        }
        entry.replace_cert(cert);
        self.changed();
        true
    }

    /// Takes the pins and waiting list of `next` (presence stays as it is now).
    pub(crate) fn install_pins(&mut self, next: DirState) {
        self.contacts = next.contacts;
        self.waiting = next.waiting;
        self.version = next.version;
    }

    /// The pin version (changes when the pins must be written).
    pub(crate) fn version(&self) -> u64 {
        self.version
    }

    /// True if [`DirState::update_cert`] would take `cert`.
    pub(crate) fn cert_is_newer(&self, cert: &DeviceCert) -> bool {
        self.by_device(&cert.device_key)
            .is_some_and(|e| e.usable() && cert.generation > e.cert.generation)
    }

    /// Replaces the presence cache with a snapshot. Returns the devices that are online
    /// now and were not before.
    pub(crate) fn apply_snapshot(&mut self, contacts: &[PresenceResponse]) -> Vec<DeviceKey> {
        let before: HashSet<DeviceKey> = self
            .presence
            .iter()
            .filter(|(_, p)| p.online)
            .map(|(d, _)| *d)
            .collect();
        self.presence = contacts
            .iter()
            .map(|p| {
                (
                    p.device_key,
                    Presence {
                        online: p.online,
                        addr: p.addr.clone(),
                    },
                )
            })
            .collect();
        self.presence_live = true;
        self.presence
            .iter()
            .filter(|(d, p)| p.online && !before.contains(d))
            .map(|(d, _)| *d)
            .collect()
    }

    /// One contact's presence. Returns true if it came online (it was not before).
    pub(crate) fn set_presence(&mut self, device: DeviceKey, presence: Presence) -> bool {
        let was = self.presence.get(&device).is_some_and(|p| p.online);
        let now = presence.online;
        self.presence.insert(device, presence);
        now && !was
    }

    pub(crate) fn is_online(&self, device: &DeviceKey) -> bool {
        self.presence.get(device).is_some_and(|p| p.online)
    }

    pub(crate) fn username_of(&self, device: &DeviceKey) -> Option<Username> {
        self.by_device(device).map(|c| c.username.clone())
    }

    /// The newest certificate accepted under the pin of the connected, unblocked
    /// contact with this device key (held route: the receiver's hold key, the sender's
    /// transport key).
    pub(crate) fn cert_of(&self, device: &DeviceKey) -> Option<DeviceCert> {
        self.by_device(device)
            .filter(|c| c.usable())
            .map(|c| c.cert.clone())
    }

    pub(crate) fn contact(&self, username: &Username) -> Option<ContactInfo> {
        self.contacts.get(username).map(|c| self.info(c))
    }

    pub(crate) fn device_of(&self, username: &Username) -> Option<DeviceKey> {
        self.contacts
            .get(username)
            .filter(|c| c.usable())
            .map(|c| c.device_key)
    }

    fn info(&self, c: &StoredContact) -> ContactInfo {
        let status = match (c.connected, c.presented_key) {
            (_, Some(presented)) => ContactStatus::KeyChanged { presented },
            (true, None) => ContactStatus::Connected,
            (false, None) => ContactStatus::Removed,
        };
        ContactInfo {
            username: c.username.clone(),
            device_key: c.device_key,
            cert: c.cert.clone(),
            since: c.since,
            online: c.usable() && self.is_online(&c.device_key),
            status,
            mine: c.mine,
        }
    }

    pub(crate) fn view(&self) -> ContactsView {
        let mut contacts: Vec<ContactInfo> = self
            .contacts
            .values()
            .filter(|c| c.connected || c.presented_key.is_some())
            .map(|c| self.info(c))
            .collect();
        contacts.sort_by(|a, b| a.username.cmp(&b.username));
        ContactsView {
            contacts,
            waiting: self.waiting.clone(),
        }
    }

    /// The contact whose certified transport key is `transport`, or whose live presence
    /// reports it (a rotation whose certificate has not arrived yet; `Hello` then proves
    /// it). Presence never vouches for a key this pin already replaced (security review
    /// L2); and `Hello` refuses any certificate older than [`DirState::highest_generation`].
    fn pinned_device(&self, transport: &TransportKey) -> Option<DeviceKey> {
        self.contacts
            .values()
            .filter(|c| c.usable())
            .find(|c| {
                c.cert.transport_key == *transport
                    || (!c.retired.contains(transport)
                        && self.presence.get(&c.device_key).is_some_and(|p| {
                            p.online
                                && p.addr
                                    .as_ref()
                                    .is_some_and(|a| a.transport_key == *transport)
                        }))
            })
            .map(|c| c.device_key)
    }

    /// Whether the certificate pinned for `device` names `transport`. Presence may vouch
    /// for a key (a rotation in flight) but does not prove who holds it (security review
    /// F-1).
    fn certifies(&self, device: &DeviceKey, transport: &TransportKey) -> bool {
        self.by_device(device)
            .is_some_and(|c| c.cert.transport_key == *transport)
    }

    /// The generation of the newest certificate pinned for `device`.
    pub(crate) fn highest_generation(&self, device: &DeviceKey) -> Option<u32> {
        self.by_device(device).map(|c| c.cert.generation)
    }

    fn peer_status(&self, device: &DeviceKey) -> PeerStatus {
        match self.by_device(device) {
            Some(c) if c.presented_key.is_some() => PeerStatus::KeyChanged,
            Some(c) if c.connected => PeerStatus::Contact,
            _ => PeerStatus::NotContact,
        }
    }

    fn lookup(&self, device: &DeviceKey, relay_url: Option<&str>) -> Option<PeerAddr> {
        let c = self.by_device(device).filter(|c| c.usable())?;
        let p = self.presence.get(device).filter(|p| p.online)?;
        Some(p.addr.clone().unwrap_or_else(|| PeerAddr {
            transport_key: c.cert.transport_key,
            relay_url: relay_url.map(str::to_owned),
            direct_addrs: Vec::new(),
        }))
    }

    fn doc(&self) -> ContactsDoc {
        let mut contacts: Vec<StoredContact> = self.contacts.values().cloned().collect();
        contacts.sort_by(|a, b| a.username.cmp(&b.username));
        ContactsDoc {
            version: CONTACTS_VERSION,
            contacts,
        }
    }
}

/// Loads `contacts.cbor`; a missing or damaged file starts empty (pins are re-learned
/// from the server, which is the first-contact trust anyway, R12).
pub(crate) fn load(path: &Path) -> DirState {
    let mut state = DirState::default();
    if let Ok(bytes) = std::fs::read(path)
        && let Ok(doc) = from_cbor::<ContactsDoc>(&bytes)
    {
        for c in doc.contacts {
            // A damaged entry is dropped rather than trusted.
            if c.cert.device_key == c.device_key && c.cert.verify_self_signature().is_ok() {
                state.contacts.insert(c.username.clone(), c);
            }
        }
    }
    state
}

/// The pins file. Written atomically and durably (temp file, fsync, rename, directory
/// fsync) before a change is installed in memory.
pub(crate) struct PinFile {
    path: PathBuf,
    /// Tests: runs in the blocking pool just before the write (can block or fail it).
    #[cfg(test)]
    pub(crate) hook: Mutex<Option<WriteHook>>,
}

/// Test hook of [`PinFile`].
#[cfg(test)]
pub(crate) type WriteHook = Arc<dyn Fn() -> std::io::Result<()> + Send + Sync>;

impl fmt::Debug for PinFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "PinFile({})", self.path.display())
    }
}

impl PinFile {
    pub(crate) fn new(path: PathBuf) -> Self {
        Self {
            path,
            #[cfg(test)]
            hook: Mutex::new(None),
        }
    }

    /// Writes the pins of `state` and waits until they are durable.
    pub(crate) async fn write(&self, state: &DirState) -> std::io::Result<()> {
        let bytes = to_cbor(&state.doc()).map_err(|e| std::io::Error::other(e.to_string()))?;
        let path = self.path.clone();
        #[cfg(test)]
        let hook = lock(&self.hook).clone();
        tokio::task::spawn_blocking(move || {
            #[cfg(test)]
            if let Some(hook) = hook {
                hook()?;
            }
            write_private_atomic(&path, &bytes)
        })
        .await
        .map_err(|e| std::io::Error::other(e.to_string()))?
    }
}

/// The engine's contact policy and address book, backed by the server link. Create it
/// with [`super::ServerLink::directory`].
#[derive(Clone)]
pub struct ServerDirectory(pub(crate) Arc<Shared>);

impl fmt::Debug for ServerDirectory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let n = lock(&self.0.dir).contacts.len();
        write!(f, "ServerDirectory({n} pinned contacts)")
    }
}

pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl ContactPolicy for ServerDirectory {
    fn pinned_device(&self, transport: &TransportKey) -> Option<DeviceKey> {
        lock(&self.0.dir).pinned_device(transport)
    }

    fn check_transport<'a>(
        &'a self,
        transport: &'a TransportKey,
    ) -> LookupFuture<'a, Option<DeviceKey>> {
        Box::pin(async move {
            if let Some(d) = self.pinned_device(transport) {
                return Some(d);
            }
            // Unknown key: maybe a contact rotated and we missed the event. Re-read the
            // contact list (rate-limited), then decide.
            self.0.refresh_on_miss().await;
            self.pinned_device(transport)
        })
    }

    fn peer_status(&self, device: &DeviceKey) -> PeerStatus {
        lock(&self.0.dir).peer_status(device)
    }

    fn highest_generation(&self, device: &DeviceKey) -> Option<u32> {
        lock(&self.0.dir).highest_generation(device)
    }

    fn certifies(&self, device: &DeviceKey, transport: &TransportKey) -> bool {
        lock(&self.0.dir).certifies(device, transport)
    }

    fn cert_verified(&self, cert: &DeviceCert) {
        // The engine already keeps the generation (`peers/`); the directory takes the
        // certificate once it is on disk.
        let newer = lock(&self.0.dir).cert_is_newer(cert);
        if !newer {
            return;
        }
        let shared = self.0.clone();
        let cert = cert.clone();
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            rt.spawn(async move {
                if let Ok(true) = shared.update_pins(|st| st.update_cert(&cert)).await {
                    shared.emit(LinkEvent::ContactsChanged);
                }
            });
        }
    }
}

impl AddressBook for ServerDirectory {
    fn lookup(&self, device: &DeviceKey) -> Option<PeerAddr> {
        lock(&self.0.dir).lookup(device, self.0.cfg.relay_url.as_deref())
    }

    fn resolve<'a>(&'a self, device: &'a DeviceKey) -> LookupFuture<'a, Option<PeerAddr>> {
        Box::pin(async move {
            {
                let st = lock(&self.0.dir);
                if let Some(addr) = st.lookup(device, self.0.cfg.relay_url.as_deref()) {
                    return Some(addr);
                }
                // While the event stream is live its presence is authoritative.
                if st.presence_live || st.peer_status(device) != PeerStatus::Contact {
                    return None;
                }
            }
            self.0.fetch_presence(device).await;
            self.lookup(device)
        })
    }
}

#[cfg(test)]
mod tests {
    use synk_proto::api::ContactList;

    use super::*;
    use crate::identity::{HoldSecret, LocalIdentity, SoftwareDeviceSigner, TransportSecret};

    fn cert(signer: &SoftwareDeviceSigner, generation: u32) -> DeviceCert {
        LocalIdentity::certify(
            signer,
            TransportSecret::generate().expect("t"),
            &HoldSecret::generate().expect("h"),
            generation,
            1,
        )
        .expect("cert")
        .cert()
        .clone()
    }

    fn contact(name: &str, cert: &DeviceCert) -> Contact {
        Contact {
            username: Username::parse(name).expect("name"),
            device_key: cert.device_key,
            cert: cert.clone(),
            since: 5,
        }
    }

    use crate::identity::DeviceSigner as _;

    #[test]
    fn pins_at_first_sight_refuses_rollback_and_blocks_a_new_key() {
        let mut st = DirState::default();
        let bob = SoftwareDeviceSigner::generate().expect("signer");
        let c2 = cert(&bob, 2);
        assert_eq!(st.apply_contact(&contact("bob", &c2)), Applied::Connected);
        assert_eq!(st.pinned_device(&c2.transport_key), Some(bob.device_key()));
        assert_eq!(st.peer_status(&bob.device_key()), PeerStatus::Contact);

        // Generation 1 after 2: rollback, ignored.
        let c1 = cert(&bob, 1);
        assert_eq!(st.apply_contact(&contact("bob", &c1)), Applied::Unchanged);
        assert_eq!(st.pinned_device(&c1.transport_key), None);
        assert_eq!(st.pinned_device(&c2.transport_key), Some(bob.device_key()));

        // Generation 3 is taken.
        let c3 = cert(&bob, 3);
        assert!(st.update_cert(&c3));
        assert_eq!(st.pinned_device(&c3.transport_key), Some(bob.device_key()));
        assert!(!st.update_cert(&c2), "older generation refused");

        // Another device key for @bob: blocked.
        let mallory = SoftwareDeviceSigner::generate().expect("signer");
        let m1 = cert(&mallory, 1);
        assert_eq!(
            st.apply_contact(&contact("bob", &m1)),
            Applied::KeyChanged {
                pinned: bob.device_key(),
                presented: mallory.device_key()
            }
        );
        assert_eq!(st.peer_status(&bob.device_key()), PeerStatus::KeyChanged);
        assert_eq!(st.pinned_device(&c3.transport_key), None);
        assert_eq!(st.pinned_device(&m1.transport_key), None);
        // Reported once.
        assert_eq!(st.apply_contact(&contact("bob", &m1)), Applied::Unchanged);

        // A certificate that does not verify is ignored.
        let mut bad = cert(&bob, 9);
        bad.generation = 10;
        assert_eq!(st.apply_contact(&contact("carol", &bad)), Applied::Invalid);
    }

    #[test]
    fn reconcile_disconnects_missing_contacts_and_keeps_their_pin() {
        let mut st = DirState::default();
        let bob = SoftwareDeviceSigner::generate().expect("signer");
        let c = cert(&bob, 1);
        st.apply_contact(&contact("bob", &c));
        let (events, cut) = st.reconcile(&ContactList {
            contacts: vec![],
            waiting: vec![],
        });
        assert_eq!(cut, vec![bob.device_key()]);
        assert!(events.contains(&LinkEvent::ContactsChanged));
        assert_eq!(st.peer_status(&bob.device_key()), PeerStatus::NotContact);
        assert!(st.view().contacts.is_empty());
        // Same key again: connected silently.
        let (events, cut) = st.reconcile(&ContactList {
            contacts: vec![contact("bob", &c)],
            waiting: vec![],
        });
        assert!(cut.is_empty());
        assert_eq!(events, vec![LinkEvent::ContactsChanged]);
        assert_eq!(st.peer_status(&bob.device_key()), PeerStatus::Contact);
    }

    #[test]
    fn lookup_needs_presence_and_presence_can_vouch_for_a_new_transport_key() {
        let mut st = DirState::default();
        let bob = SoftwareDeviceSigner::generate().expect("signer");
        let c = cert(&bob, 1);
        st.apply_contact(&contact("bob", &c));
        assert_eq!(st.lookup(&bob.device_key(), None), None);
        let rotated = TransportKey([7; 32]);
        st.apply_snapshot(&[PresenceResponse {
            device_key: bob.device_key(),
            online: true,
            addr: Some(PeerAddr {
                transport_key: rotated,
                relay_url: Some("http://relay".into()),
                direct_addrs: vec![],
            }),
        }]);
        assert_eq!(
            st.lookup(&bob.device_key(), None).map(|a| a.transport_key),
            Some(rotated)
        );
        assert_eq!(st.pinned_device(&rotated), Some(bob.device_key()));
        // Vouched for, not certified: a refusal from it does not end transfers (F-1).
        assert!(!st.certifies(&bob.device_key(), &rotated));
        assert!(st.certifies(&bob.device_key(), &c.transport_key));
        // A stranger's presence never makes it a contact.
        let stranger = DeviceKey([4; 65]);
        st.set_presence(
            stranger,
            Presence {
                online: true,
                addr: None,
            },
        );
        assert_eq!(st.peer_status(&stranger), PeerStatus::NotContact);
        assert_eq!(st.lookup(&stranger, None), None);
    }

    /// Security review L2: once a newer certificate is pinned, presence no longer vouches
    /// for the transport key it replaced, and the pin reports its generation as the
    /// `Hello` floor. A key nobody has certified yet (a rotation in flight) still may.
    #[test]
    fn presence_never_vouches_for_a_replaced_transport_key() {
        let mut st = DirState::default();
        let bob = SoftwareDeviceSigner::generate().expect("signer");
        let (c1, c2) = (cert(&bob, 1), cert(&bob, 2));
        st.apply_contact(&contact("bob", &c1));
        assert_eq!(st.highest_generation(&bob.device_key()), Some(1));
        // `ContactCertRotated` to generation 2.
        assert!(st.update_cert(&c2));
        assert_eq!(st.highest_generation(&bob.device_key()), Some(2));
        let reports = |st: &mut DirState, key| {
            st.set_presence(
                bob.device_key(),
                Presence {
                    online: true,
                    addr: Some(PeerAddr {
                        transport_key: key,
                        relay_url: None,
                        direct_addrs: vec![],
                    }),
                },
            );
        };
        // A lying presence entry for the old key: refused at the hook.
        reports(&mut st, c1.transport_key);
        assert_eq!(st.pinned_device(&c1.transport_key), None);
        assert_eq!(st.pinned_device(&c2.transport_key), Some(bob.device_key()));
        // A key no certificate named yet is still let through to `Hello`.
        let next = cert(&bob, 3).transport_key;
        reports(&mut st, next);
        assert_eq!(st.pinned_device(&next), Some(bob.device_key()));
        // The same through the contact list (`apply_contact`), and kept on disk.
        let mut st2 = DirState::default();
        st2.apply_contact(&contact("bob", &c1));
        st2.apply_contact(&contact("bob", &c2));
        reports(&mut st2, c1.transport_key);
        assert_eq!(st2.pinned_device(&c1.transport_key), None);
        let doc: ContactsDoc = from_cbor(&to_cbor(&st2.doc()).expect("enc")).expect("dec");
        assert_eq!(doc.contacts[0].retired, vec![c1.transport_key]);
        // An older pins file (no `retired` field) still loads.
        assert!(
            from_cbor::<StoredContact>(
                &to_cbor(&OldContact {
                    username: Username::parse("bob").expect("name"),
                    device_key: bob.device_key(),
                    cert: c1.clone(),
                    since: 1,
                    connected: true,
                })
                .expect("enc")
            )
            .is_ok_and(|c| c.retired.is_empty())
        );
    }

    #[derive(Serialize)]
    struct OldContact {
        username: Username,
        device_key: DeviceKey,
        cert: DeviceCert,
        since: i64,
        connected: bool,
    }

    #[test]
    fn pins_round_trip_through_the_file() {
        let dir = std::env::temp_dir().join(format!(
            "synk-pins-{}",
            u64::from_be_bytes(crate::identity::random_bytes().expect("rng"))
        ));
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("contacts.cbor");
        let mut st = DirState::default();
        let bob = SoftwareDeviceSigner::generate().expect("signer");
        st.apply_contact(&contact("bob", &cert(&bob, 1)));
        let pins = PinFile::new(path.clone());
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("runtime");
        rt.block_on(pins.write(&st)).expect("write");
        let back = load(&path);
        assert_eq!(back.peer_status(&bob.device_key()), PeerStatus::Contact);
        assert_eq!(back.doc().contacts, st.doc().contacts);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
