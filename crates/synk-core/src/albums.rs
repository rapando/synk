//! Shared albums (`docs/PROTOCOL.md` §4.6, SPEC §7 "Albums").
//!
//! An album is a named group of contacts that can all send files into it. Its owner (the
//! creator) is the only one who changes it; every change raises `version` and the owner
//! sends the full state ([`AlbumSync`]) to each member, again whenever a member connects
//! (so an offline member catches up), and a tombstone to each member that was removed.
//! A member that leaves tells the owner ([`AlbumLeave`]) and forgets the album at once.
//!
//! [`AlbumBook`] is the pure state and every rule (no I/O, no clock, no network);
//! [`AlbumStore`] keeps it in one CBOR file replaced atomically; [`AlbumService`] puts
//! the two behind the engine's [`AlbumHooks`]. Pinning is a local preference and is never
//! sent. The file bytes of a send into an album travel exactly like any other send.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde::{Deserialize, Serialize};
use synk_proto::codec::{from_cbor, to_cbor};
use synk_proto::identity::DeviceKey;
use synk_proto::ids::AlbumId;
use synk_proto::peer::{ALBUM_MEMBERS_MAX, ALBUM_NAME_MAX_CHARS, AlbumLeave, AlbumSync};
use synk_proto::username::Username;

use crate::identity::random_bytes;
use crate::keystore::write_private_atomic;

/// Version written into the album file. A file with a newer version is left alone
/// (never overwritten) and reported.
pub const ALBUMS_VERSION: u16 = 1;

/// Most albums that can be pinned at once (a local preference).
pub const MAX_PINNED: usize = 2;

/// Why an album operation was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum AlbumError {
    /// The name is empty or longer than 40 characters once trimmed.
    #[error("an album name has 1 to 40 characters")]
    InvalidName,
    /// No such album here.
    #[error("unknown album")]
    Unknown,
    /// Not allowed for this person or these members.
    #[error("not allowed in this album")]
    NotAllowed,
    /// Two albums are pinned already.
    #[error("at most 2 albums can be pinned")]
    PinLimit,
    /// Storage failed (the message is in [`AlbumStoreError`]).
    #[error("storage")]
    Storage,
}

/// Trimmed name, or [`AlbumError::InvalidName`].
pub fn checked_name(name: &str) -> Result<String, AlbumError> {
    let name = name.trim();
    let n = name.chars().count();
    if n == 0 || n > ALBUM_NAME_MAX_CHARS || name.chars().any(char::is_control) {
        return Err(AlbumError::InvalidName);
    }
    Ok(name.to_string())
}

/// One album as this device holds it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Album {
    /// Stable id.
    pub id: AlbumId,
    /// Name.
    pub name: String,
    /// The creator.
    pub owner: Username,
    /// Everyone, owner included.
    pub members: Vec<Username>,
    /// Unix seconds.
    pub created_at: i64,
    /// Owner's change counter (starts at 1).
    pub version: u64,
    /// Local preference: shown first. Never synced.
    #[serde(default)]
    pub pinned: bool,
}

/// Album state of this device, in the album file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AlbumBook {
    /// Albums this device is in (as owner or member).
    #[serde(default)]
    albums: BTreeMap<AlbumId, Album>,
    /// Owner: people removed from an album (or from a deleted one) who have not yet been
    /// sent the tombstone: album → usernames.
    #[serde(default)]
    owed: BTreeMap<AlbumId, Vec<Username>>,
    /// Owner: deleted albums whose last state is still owed to `owed` (name, version).
    #[serde(default)]
    deleted: BTreeMap<AlbumId, Album>,
    /// Member: albums this device left; the owner has not confirmed yet (album → owner).
    /// Syncs for them are ignored and the leave is repeated whenever the owner connects.
    #[serde(default)]
    leaving: BTreeMap<AlbumId, Username>,
}

/// A message to send to a contact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AlbumMessage {
    /// Owner → member.
    Sync(AlbumSync),
    /// Member → owner.
    Leave(AlbumLeave),
}

/// What changed on this device, for the UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AlbumChange {
    /// An album appeared or changed.
    Updated(AlbumId),
    /// An album is gone from this device.
    Removed(AlbumId),
}

/// Result of applying a message from a peer.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Applied {
    /// UI changes.
    pub changes: Vec<AlbumChange>,
    /// Messages to send as a consequence (to usernames).
    pub out: Vec<(Username, AlbumMessage)>,
}

impl AlbumBook {
    /// All albums, unsorted by name (the UI sorts).
    pub fn list(&self) -> Vec<Album> {
        self.albums.values().cloned().collect()
    }

    /// One album.
    pub fn get(&self, id: &AlbumId) -> Option<&Album> {
        self.albums.get(id)
    }

    fn pinned_count(&self) -> usize {
        self.albums.values().filter(|a| a.pinned).count()
    }

    fn sync_of(album: &Album, deleted: bool) -> AlbumSync {
        AlbumSync {
            album: album.id,
            version: album.version,
            name: album.name.clone(),
            owner: album.owner.clone(),
            members: album.members.clone(),
            created_at: album.created_at,
            deleted,
        }
    }

    fn owned(&self, id: &AlbumId, me: &Username) -> Result<&Album, AlbumError> {
        let a = self.albums.get(id).ok_or(AlbumError::Unknown)?;
        if &a.owner == me {
            Ok(a)
        } else {
            Err(AlbumError::NotAllowed)
        }
    }

    /// The messages that tell every current member about the album.
    fn to_members(album: &Album, me: &Username) -> Vec<(Username, AlbumMessage)> {
        album
            .members
            .iter()
            .filter(|m| *m != me)
            .map(|m| (m.clone(), AlbumMessage::Sync(Self::sync_of(album, false))))
            .collect()
    }

    fn clean_members(me: &Username, members: &[Username]) -> Result<Vec<Username>, AlbumError> {
        let mut set: BTreeSet<Username> = members.iter().cloned().collect();
        set.remove(me);
        if set.len() + 1 > ALBUM_MEMBERS_MAX {
            return Err(AlbumError::NotAllowed);
        }
        let mut out = vec![me.clone()];
        out.extend(set);
        Ok(out)
    }

    /// Creates an album owned by `me` with `members` (the owner is added).
    pub fn create(
        &mut self,
        me: &Username,
        name: &str,
        members: &[Username],
        now: i64,
    ) -> Result<(Album, Vec<(Username, AlbumMessage)>), AlbumError> {
        let name = checked_name(name)?;
        let members = Self::clean_members(me, members)?;
        let id = AlbumId(random_bytes().map_err(|_| AlbumError::Storage)?);
        let album = Album {
            id,
            name,
            owner: me.clone(),
            members,
            created_at: now,
            version: 1,
            pinned: false,
        };
        let out = Self::to_members(&album, me);
        self.albums.insert(id, album.clone());
        Ok((album, out))
    }

    /// Owner: renames.
    pub fn rename(
        &mut self,
        me: &Username,
        id: &AlbumId,
        name: &str,
    ) -> Result<(Album, Vec<(Username, AlbumMessage)>), AlbumError> {
        let name = checked_name(name)?;
        self.owned(id, me)?;
        let a = self.albums.get_mut(id).ok_or(AlbumError::Unknown)?;
        a.name = name;
        a.version += 1;
        let a = a.clone();
        Ok((a.clone(), Self::to_members(&a, me)))
    }

    /// Owner: replaces the member list (the owner stays). Removed members are owed a
    /// tombstone.
    pub fn set_members(
        &mut self,
        me: &Username,
        id: &AlbumId,
        members: &[Username],
    ) -> Result<(Album, Vec<(Username, AlbumMessage)>), AlbumError> {
        self.owned(id, me)?;
        let members = Self::clean_members(me, members)?;
        let a = self.albums.get_mut(id).ok_or(AlbumError::Unknown)?;
        let removed: Vec<Username> = a
            .members
            .iter()
            .filter(|m| !members.contains(m))
            .cloned()
            .collect();
        a.members = members;
        a.version += 1;
        let a = a.clone();
        let mut out = Self::to_members(&a, me);
        for r in removed {
            out.push((r.clone(), AlbumMessage::Sync(Self::sync_of(&a, true))));
            self.owed.entry(*id).or_default().push(r);
        }
        // Someone re-added is no longer owed a tombstone.
        if let Some(owed) = self.owed.get_mut(id) {
            owed.retain(|u| !a.members.contains(u));
        }
        Ok((a.clone(), out))
    }

    /// Leaves an album. Owner: deletes it for everyone (tombstones to all members).
    /// Member: forgets it and tells the owner. Returns the messages and whether the
    /// album was the owner's.
    pub fn leave(
        &mut self,
        me: &Username,
        id: &AlbumId,
    ) -> Result<Vec<(Username, AlbumMessage)>, AlbumError> {
        let a = self.albums.remove(id).ok_or(AlbumError::Unknown)?;
        if &a.owner == me {
            let mut gone = a.clone();
            gone.version += 1;
            let sync = Self::sync_of(&gone, true);
            let others: Vec<Username> = a.members.iter().filter(|m| *m != me).cloned().collect();
            let out = others
                .iter()
                .map(|m| (m.clone(), AlbumMessage::Sync(sync.clone())))
                .collect();
            if !others.is_empty() {
                self.owed.entry(*id).or_default().extend(others);
                self.deleted.insert(*id, gone);
            }
            Ok(out)
        } else {
            self.leaving.insert(*id, a.owner.clone());
            Ok(vec![(
                a.owner,
                AlbumMessage::Leave(AlbumLeave { album: *id }),
            )])
        }
    }

    /// Pins or unpins (local).
    pub fn set_pinned(&mut self, id: &AlbumId, pinned: bool) -> Result<Album, AlbumError> {
        if pinned
            && !self.albums.get(id).ok_or(AlbumError::Unknown)?.pinned
            && self.pinned_count() >= MAX_PINNED
        {
            return Err(AlbumError::PinLimit);
        }
        let a = self.albums.get_mut(id).ok_or(AlbumError::Unknown)?;
        a.pinned = pinned;
        Ok(a.clone())
    }

    /// May `sender` file a send into `id`, as seen by this device (receiving side)?
    pub fn lists_member(&self, id: &AlbumId, sender: &Username) -> bool {
        self.albums
            .get(id)
            .is_some_and(|a| a.members.contains(sender))
    }

    /// Sending side: `me` and `peer` must both be members. Returns the other members
    /// (excluding `me` and `peer`) the send fans out to.
    pub fn fan_out(
        &self,
        me: &Username,
        id: &AlbumId,
        peer: &Username,
    ) -> Result<Vec<Username>, AlbumError> {
        let a = self.albums.get(id).ok_or(AlbumError::Unknown)?;
        if !a.members.contains(me) || !a.members.contains(peer) || peer == me {
            return Err(AlbumError::NotAllowed);
        }
        Ok(a.members
            .iter()
            .filter(|m| *m != me && *m != peer)
            .cloned()
            .collect())
    }

    /// Applies an [`AlbumSync`] from `from` (a connected contact), for `me`.
    pub fn apply_sync(&mut self, me: &Username, from: &Username, s: AlbumSync) -> Applied {
        let mut applied = Applied::default();
        if &s.owner != from || from == me || s.version == 0 {
            return applied;
        }
        if self.leaving.get(&s.album) == Some(from) {
            // Left here; this is the owner's confirmation (it dropped us) or a stale
            // sync from before it heard.
            if s.deleted || !s.members.contains(me) {
                self.leaving.remove(&s.album);
            }
            return applied;
        }
        if s.deleted {
            // Only the owner of an album this device holds can take it away.
            if self.albums.get(&s.album).is_some_and(|a| &a.owner == from) {
                self.albums.remove(&s.album);
                applied.changes.push(AlbumChange::Removed(s.album));
            }
            return applied;
        }
        let name = match checked_name(&s.name) {
            Ok(n) if n == s.name => n,
            _ => return applied,
        };
        let distinct: BTreeSet<&Username> = s.members.iter().collect();
        if s.members.len() > ALBUM_MEMBERS_MAX
            || distinct.len() != s.members.len()
            || !s.members.contains(&s.owner)
        {
            return applied;
        }
        match self.albums.get(&s.album) {
            Some(held) if &held.owner != from => return applied,
            Some(held) if s.version <= held.version => return applied,
            Some(_) if !s.members.contains(me) => {
                // The owner removed this device (its tombstone was missed).
                self.albums.remove(&s.album);
                applied.changes.push(AlbumChange::Removed(s.album));
                return applied;
            }
            None if !s.members.contains(me) => return applied,
            _ => {}
        }
        let pinned = self.albums.get(&s.album).is_some_and(|a| a.pinned);
        self.albums.insert(
            s.album,
            Album {
                id: s.album,
                name,
                owner: s.owner,
                members: s.members,
                created_at: s.created_at,
                version: s.version,
                pinned,
            },
        );
        applied.changes.push(AlbumChange::Updated(s.album));
        applied
    }

    /// Applies an [`AlbumLeave`] from `from`, for `me` (the owner): drops `from` from the
    /// members and tells everyone.
    pub fn apply_leave(&mut self, me: &Username, from: &Username, l: AlbumLeave) -> Applied {
        let mut applied = Applied::default();
        let Some(a) = self.albums.get_mut(&l.album) else {
            // Already dropped (a repeated leave): answer with the tombstone again.
            if let Some(owed) = self.owed.get(&l.album)
                && owed.contains(from)
                && let Some(d) = self.deleted.get(&l.album)
            {
                applied
                    .out
                    .push((from.clone(), AlbumMessage::Sync(Self::sync_of(d, true))));
            }
            return applied;
        };
        if &a.owner != me || !a.members.contains(from) || from == me {
            return applied;
        }
        a.members.retain(|m| m != from);
        a.version += 1;
        let a = a.clone();
        applied.out = Self::to_members(&a, me);
        applied
            .out
            .push((from.clone(), AlbumMessage::Sync(Self::sync_of(&a, true))));
        self.owed.entry(a.id).or_default().push(from.clone());
        applied.changes.push(AlbumChange::Updated(a.id));
        applied
    }

    /// What `user` is sent when its device connects: albums it is a member of, tombstones
    /// owed to it, and the leaves it is owed from this device.
    pub fn on_connect(&mut self, me: &Username, user: &Username) -> Vec<AlbumMessage> {
        let mut out = Vec::new();
        for a in self.albums.values() {
            if &a.owner == me && a.members.contains(user) && user != me {
                out.push(AlbumMessage::Sync(Self::sync_of(a, false)));
            }
        }
        // A tombstone is sent once per connection and forgotten: a member that missed
        // it still removes the album on the next higher-version sync it gets.
        let ids: Vec<AlbumId> = self.owed.keys().copied().collect();
        for id in ids {
            let Some(owed) = self.owed.get_mut(&id) else {
                continue;
            };
            if let Some(pos) = owed.iter().position(|u| u == user) {
                let last = self
                    .deleted
                    .get(&id)
                    .or_else(|| self.albums.get(&id))
                    .cloned();
                if let Some(last) = last {
                    out.push(AlbumMessage::Sync(Self::sync_of(&last, true)));
                    owed.remove(pos);
                }
            }
            if owed.is_empty() {
                self.owed.remove(&id);
                self.deleted.remove(&id);
            }
        }
        for (id, owner) in &self.leaving {
            if owner == user {
                out.push(AlbumMessage::Leave(AlbumLeave { album: *id }));
            }
        }
        out
    }
}

/// Failure reading or writing the album file.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("albums: {0}")]
pub struct AlbumStoreError(pub String);

#[derive(Serialize, Deserialize)]
struct AlbumFile {
    version: u16,
    book: AlbumBook,
}

/// The album file (`albums.cbor`): the whole [`AlbumBook`], replaced atomically.
#[derive(Debug, Clone)]
pub struct AlbumStore {
    path: PathBuf,
}

impl AlbumStore {
    /// The store in `dir` (created if needed).
    pub fn open(dir: &Path) -> Result<Self, AlbumStoreError> {
        fs::create_dir_all(dir)
            .map_err(|e| AlbumStoreError(format!("creating the directory: {e}")))?;
        Ok(Self {
            path: dir.join("albums.cbor"),
        })
    }

    /// Loads the book; a missing file is an empty book (the state of every install made
    /// before albums existed). A file written by a newer version is refused.
    pub fn load(&self) -> Result<AlbumBook, AlbumStoreError> {
        let bytes = match fs::read(&self.path) {
            Ok(b) => b,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(AlbumBook::default()),
            Err(e) => return Err(AlbumStoreError(format!("reading: {e}"))),
        };
        let file: AlbumFile =
            from_cbor(&bytes).map_err(|e| AlbumStoreError(format!("decoding: {e}")))?;
        if file.version > ALBUMS_VERSION {
            return Err(AlbumStoreError(format!(
                "written by a newer version ({})",
                file.version
            )));
        }
        Ok(file.book)
    }

    /// Writes the book durably.
    pub fn save(&self, book: &AlbumBook) -> Result<(), AlbumStoreError> {
        let bytes = to_cbor(&AlbumFile {
            version: ALBUMS_VERSION,
            book: book.clone(),
        })
        .map_err(|e| AlbumStoreError(e.to_string()))?;
        write_private_atomic(&self.path, &bytes)
            .map_err(|e| AlbumStoreError(format!("writing: {e}")))
    }
}

/// What the album service needs to know about people and devices.
pub trait AlbumPeers: Send + Sync + fmt::Debug {
    /// This account's username.
    fn me(&self) -> Option<Username>;
    /// The username of a connected contact's device (`None` for anyone else, including
    /// a contact whose key changed).
    fn username_of(&self, device: &DeviceKey) -> Option<Username>;
    /// The device of a connected contact.
    fn device_of(&self, user: &Username) -> Option<DeviceKey>;
}

/// What the engine asks of the album layer.
pub trait AlbumHooks: Send + Sync + fmt::Debug {
    /// An offer from `peer` carries an album tag: honour it?
    fn accepts_tag(&self, peer: &DeviceKey, album: &AlbumId) -> bool;
    /// A control message arrived from `peer`. Returns what to send in answer.
    fn on_message(&self, peer: &DeviceKey, msg: AlbumMessage) -> Vec<(DeviceKey, AlbumMessage)>;
    /// A session with `peer` (which speaks albums) came up. Returns what to send it.
    fn session_up(&self, peer: &DeviceKey) -> Vec<AlbumMessage>;
}

type Listener = Box<dyn Fn(Vec<AlbumChange>) + Send + Sync>;

/// The album layer of one account: book + file + the people lookup.
pub struct AlbumService {
    book: Mutex<AlbumBook>,
    store: AlbumStore,
    peers: Arc<dyn AlbumPeers>,
    listener: Mutex<Option<Listener>>,
}

impl fmt::Debug for AlbumService {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("AlbumService")
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl AlbumService {
    /// Opens the service over `dir`.
    pub fn open(dir: &Path, peers: Arc<dyn AlbumPeers>) -> Result<Arc<Self>, AlbumStoreError> {
        let store = AlbumStore::open(dir)?;
        let book = store.load()?;
        Ok(Arc::new(Self {
            book: Mutex::new(book),
            store,
            peers,
            listener: Mutex::new(None),
        }))
    }

    /// Called with the changes made by messages from peers.
    pub fn on_change(&self, f: impl Fn(Vec<AlbumChange>) + Send + Sync + 'static) {
        *lock(&self.listener) = Some(Box::new(f));
    }

    fn me(&self) -> Result<Username, AlbumError> {
        self.peers.me().ok_or(AlbumError::NotAllowed)
    }

    /// Runs `f` on the book and saves it if `f` succeeded. A save failure is an error
    /// and the in-memory change is rolled back.
    fn change<T>(
        &self,
        f: impl FnOnce(&mut AlbumBook, &Username) -> Result<T, AlbumError>,
    ) -> Result<T, AlbumError> {
        let me = self.me()?;
        let mut book = lock(&self.book);
        let before = book.clone();
        let r = f(&mut book, &me)?;
        if let Err(e) = self.store.save(&book) {
            tracing::warn!("{e}");
            *book = before;
            return Err(AlbumError::Storage);
        }
        Ok(r)
    }

    /// All albums.
    pub fn list(&self) -> Vec<Album> {
        lock(&self.book).list()
    }

    /// One album.
    pub fn get(&self, id: &AlbumId) -> Option<Album> {
        lock(&self.book).get(id).cloned()
    }

    /// Creates an album; the messages are returned for [`crate::Engine::send_album`].
    pub fn create(
        &self,
        name: &str,
        members: &[Username],
    ) -> Result<(Album, Vec<(DeviceKey, AlbumMessage)>), AlbumError> {
        // Members must be connected contacts.
        if members.iter().any(|m| self.peers.device_of(m).is_none()) {
            return Err(AlbumError::NotAllowed);
        }
        let now = crate::report::unix_now();
        let (a, out) = self.change(|b, me| b.create(me, name, members, now))?;
        Ok((a, self.route(out)))
    }

    /// Owner: renames.
    pub fn rename(
        &self,
        id: &AlbumId,
        name: &str,
    ) -> Result<(Album, Vec<(DeviceKey, AlbumMessage)>), AlbumError> {
        let (a, out) = self.change(|b, me| b.rename(me, id, name))?;
        Ok((a, self.route(out)))
    }

    /// Owner: sets the members. People not already in the album must be connected
    /// contacts.
    pub fn set_members(
        &self,
        id: &AlbumId,
        members: &[Username],
    ) -> Result<(Album, Vec<(DeviceKey, AlbumMessage)>), AlbumError> {
        let held = self.get(id).ok_or(AlbumError::Unknown)?;
        if members
            .iter()
            .any(|m| !held.members.contains(m) && self.peers.device_of(m).is_none())
        {
            return Err(AlbumError::NotAllowed);
        }
        let (a, out) = self.change(|b, me| b.set_members(me, id, members))?;
        Ok((a, self.route(out)))
    }

    /// Leaves (owner: deletes).
    pub fn leave(&self, id: &AlbumId) -> Result<Vec<(DeviceKey, AlbumMessage)>, AlbumError> {
        let out = self.change(|b, me| b.leave(me, id))?;
        Ok(self.route(out))
    }

    /// Pins or unpins.
    pub fn set_pinned(&self, id: &AlbumId, pinned: bool) -> Result<Album, AlbumError> {
        self.change(|b, _| b.set_pinned(id, pinned))
    }

    /// Validates a send of `peer` into `id` and returns the other members' devices to
    /// fan out to (members that are not connected contacts are skipped).
    pub fn plan_send(
        &self,
        id: &AlbumId,
        peer: &Username,
    ) -> Result<Vec<(Username, DeviceKey)>, AlbumError> {
        let me = self.me()?;
        let others = lock(&self.book).fan_out(&me, id, peer)?;
        Ok(others
            .into_iter()
            .filter_map(|u| self.peers.device_of(&u).map(|d| (u, d)))
            .collect())
    }

    /// Messages for members that are contacts now; others catch up when they connect.
    fn route(&self, out: Vec<(Username, AlbumMessage)>) -> Vec<(DeviceKey, AlbumMessage)> {
        out.into_iter()
            .filter_map(|(u, m)| self.peers.device_of(&u).map(|d| (d, m)))
            .collect()
    }

    fn notify(&self, changes: Vec<AlbumChange>) {
        if !changes.is_empty()
            && let Some(f) = lock(&self.listener).as_ref()
        {
            f(changes);
        }
    }
}

impl AlbumHooks for AlbumService {
    fn accepts_tag(&self, peer: &DeviceKey, album: &AlbumId) -> bool {
        self.peers
            .username_of(peer)
            .is_some_and(|u| lock(&self.book).lists_member(album, &u))
    }

    fn on_message(&self, peer: &DeviceKey, msg: AlbumMessage) -> Vec<(DeviceKey, AlbumMessage)> {
        let (Some(me), Some(from)) = (self.peers.me(), self.peers.username_of(peer)) else {
            return Vec::new();
        };
        let applied = {
            let mut book = lock(&self.book);
            let before = book.clone();
            let applied = match msg {
                AlbumMessage::Sync(s) => book.apply_sync(&me, &from, s),
                AlbumMessage::Leave(l) => book.apply_leave(&me, &from, l),
            };
            if *book != before
                && let Err(e) = self.store.save(&book)
            {
                tracing::warn!("{e}");
                *book = before;
                return Vec::new();
            }
            applied
        };
        self.notify(applied.changes);
        self.route(applied.out)
    }

    fn session_up(&self, peer: &DeviceKey) -> Vec<AlbumMessage> {
        let (Some(me), Some(user)) = (self.peers.me(), self.peers.username_of(peer)) else {
            return Vec::new();
        };
        let mut book = lock(&self.book);
        let before = book.clone();
        let out = book.on_connect(&me, &user);
        if *book != before
            && let Err(e) = self.store.save(&book)
        {
            tracing::warn!("{e}");
            *book = before;
        }
        out
    }
}

#[cfg(test)]
mod tests;
