//! Album rules (`docs/PROTOCOL.md` §4.6): who may say what, version order, catch-up,
//! the pin limit, send planning, and the album file.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use super::*;

fn u(name: &str) -> Username {
    Username::parse(name).expect("valid username")
}

fn names(list: &[&str]) -> Vec<Username> {
    list.iter().map(|n| u(n)).collect()
}

fn sync_of(out: &[(Username, AlbumMessage)], to: &str) -> Option<AlbumSync> {
    out.iter().find_map(|(who, m)| match m {
        AlbumMessage::Sync(s) if *who == u(to) => Some(s.clone()),
        _ => None,
    })
}

/// `anna` owns "Family" with `ben` and `cleo`.
fn family() -> (AlbumBook, Album) {
    let mut book = AlbumBook::default();
    let (album, out) = book
        .create(&u("anna"), "  Family ", &names(&["ben", "cleo"]), 1_000)
        .expect("created");
    assert_eq!(album.name, "Family", "trimmed");
    assert_eq!(
        album.members,
        names(&["anna", "ben", "cleo"]),
        "owner first"
    );
    assert_eq!(album.version, 1);
    assert_eq!(out.len(), 2, "one sync per other member");
    (book, album)
}

#[test]
fn names_are_trimmed_and_limited() {
    assert_eq!(checked_name("  Trip "), Ok("Trip".to_string()));
    assert_eq!(checked_name("   "), Err(AlbumError::InvalidName));
    assert_eq!(checked_name(&"é".repeat(41)), Err(AlbumError::InvalidName));
    assert!(checked_name(&"é".repeat(40)).is_ok());
    assert_eq!(checked_name("a\nb"), Err(AlbumError::InvalidName));
}

#[test]
fn a_member_accepts_a_sync_from_the_owner_only() {
    let (mut owner_book, album) = family();
    let sync = AlbumBook::sync_of(&album, false);
    let mut ben = AlbumBook::default();

    // From the owner, listing ben: accepted.
    let applied = ben.apply_sync(&u("ben"), &u("anna"), sync.clone());
    assert_eq!(applied.changes, vec![AlbumChange::Updated(album.id)]);
    assert_eq!(ben.get(&album.id).map(|a| a.name.as_str()), Some("Family"));

    // From a contact that is not the album's owner (cleo relaying it): ignored.
    let mut other = AlbumBook::default();
    let applied = other.apply_sync(&u("ben"), &u("cleo"), sync.clone());
    assert_eq!(applied, Applied::default());
    assert!(other.list().is_empty());

    // Not listing the receiver: ignored.
    let mut dan = AlbumBook::default();
    assert_eq!(
        dan.apply_sync(&u("dan"), &u("anna"), sync.clone()),
        Applied::default()
    );
    assert!(dan.list().is_empty());

    // A sender claiming to be the owner of an album it does not own cannot take it over.
    let mut hijack = sync.clone();
    hijack.owner = u("cleo");
    hijack.version = 9;
    assert_eq!(
        ben.apply_sync(&u("ben"), &u("cleo"), hijack),
        Applied::default()
    );
    assert_eq!(ben.get(&album.id).map(|a| a.owner.clone()), Some(u("anna")));

    // Malformed states are ignored: owner not a member, a bad name, version 0.
    let mut bad = sync.clone();
    bad.version = 2;
    bad.members = names(&["ben", "cleo"]);
    assert_eq!(
        ben.apply_sync(&u("ben"), &u("anna"), bad),
        Applied::default()
    );
    let mut bad = sync.clone();
    bad.version = 2;
    bad.name = " ".into();
    assert_eq!(
        ben.apply_sync(&u("ben"), &u("anna"), bad),
        Applied::default()
    );
    let mut bad = sync;
    bad.version = 0;
    assert_eq!(
        ben.apply_sync(&u("ben"), &u("anna"), bad),
        Applied::default()
    );

    // Nothing above changed the owner's own book either.
    assert_eq!(owner_book.list().len(), 1);
    let _ = &mut owner_book;
}

#[test]
fn the_higher_version_wins() {
    let (mut owner, album) = family();
    let mut ben = AlbumBook::default();
    ben.apply_sync(&u("ben"), &u("anna"), AlbumBook::sync_of(&album, false));

    let (v2, out) = owner
        .rename(&u("anna"), &album.id, "Family 2")
        .expect("renamed");
    let (v3, out3) = owner
        .rename(&u("anna"), &album.id, "Family 3")
        .expect("renamed");
    assert_eq!((v2.version, v3.version), (2, 3));
    let s2 = sync_of(&out, "ben").expect("sync to ben");
    let s3 = sync_of(&out3, "ben").expect("sync to ben");

    // Arrives out of order: 3 first, then the older 2 and a repeat of 3.
    assert_eq!(
        ben.apply_sync(&u("ben"), &u("anna"), s3.clone())
            .changes
            .len(),
        1
    );
    assert_eq!(
        ben.apply_sync(&u("ben"), &u("anna"), s2),
        Applied::default()
    );
    assert_eq!(
        ben.apply_sync(&u("ben"), &u("anna"), s3),
        Applied::default()
    );
    assert_eq!(
        ben.get(&album.id).map(|a| a.name.as_str()),
        Some("Family 3")
    );
}

#[test]
fn an_offline_member_catches_up_when_it_connects() {
    let (mut owner, album) = family();
    // Ben never saw the first sync, nor the rename or the new member.
    owner
        .rename(&u("anna"), &album.id, "Family+")
        .expect("renamed");
    owner
        .set_members(&u("anna"), &album.id, &names(&["ben", "cleo", "dan"]))
        .expect("members");

    let on_connect = owner.on_connect(&u("anna"), &u("ben"));
    assert_eq!(on_connect.len(), 1);
    let AlbumMessage::Sync(s) = on_connect.into_iter().next().expect("one") else {
        panic!("a sync");
    };
    assert_eq!(
        (s.version, s.name.as_str(), s.deleted),
        (3, "Family+", false)
    );

    let mut ben = AlbumBook::default();
    ben.apply_sync(&u("ben"), &u("anna"), s);
    let held = ben.get(&album.id).expect("held now");
    assert_eq!(held.members, names(&["anna", "ben", "cleo", "dan"]));
    // `dan` may be nobody ben knows: the name is kept as it is.

    // Someone that is in no album is sent nothing.
    assert!(owner.on_connect(&u("anna"), &u("eve")).is_empty());
}

#[test]
fn removing_a_member_tombstones_it_now_and_on_its_next_connection() {
    let (mut owner, album) = family();
    let (after, out) = owner
        .set_members(&u("anna"), &album.id, &names(&["ben"]))
        .expect("members");
    assert_eq!(after.members, names(&["anna", "ben"]));
    let tomb = sync_of(&out, "cleo").expect("cleo is told");
    assert!(tomb.deleted);

    let mut cleo = AlbumBook::default();
    cleo.apply_sync(&u("cleo"), &u("anna"), AlbumBook::sync_of(&album, false));
    assert!(cleo.get(&album.id).is_some());
    // Cleo was offline: the tombstone comes with the next connection, once.
    let msgs = owner.on_connect(&u("anna"), &u("cleo"));
    let [AlbumMessage::Sync(t)] = msgs.as_slice() else {
        panic!("one tombstone, got {msgs:?}");
    };
    assert!(t.deleted);
    let applied = cleo.apply_sync(&u("cleo"), &u("anna"), t.clone());
    assert_eq!(applied.changes, vec![AlbumChange::Removed(album.id)]);
    assert!(cleo.list().is_empty());
    assert!(
        owner.on_connect(&u("anna"), &u("cleo")).is_empty(),
        "sent once"
    );

    // Only the owner can change it.
    assert_eq!(
        owner.rename(&u("ben"), &album.id, "Mine").map(|_| ()),
        Err(AlbumError::NotAllowed)
    );
    assert_eq!(
        owner.set_members(&u("ben"), &album.id, &[]).map(|_| ()),
        Err(AlbumError::NotAllowed)
    );
}

#[test]
fn a_tombstone_only_removes_an_album_from_its_owner() {
    let (_, album) = family();
    let mut ben = AlbumBook::default();
    ben.apply_sync(&u("ben"), &u("anna"), AlbumBook::sync_of(&album, false));
    let mut tomb = AlbumBook::sync_of(&album, true);
    tomb.version = 9;
    tomb.owner = u("cleo");
    assert_eq!(
        ben.apply_sync(&u("ben"), &u("cleo"), tomb),
        Applied::default()
    );
    assert!(ben.get(&album.id).is_some());
    // A tombstone for an album ben never held does nothing.
    let mut stranger = AlbumBook::default();
    assert_eq!(
        stranger.apply_sync(&u("ben"), &u("anna"), AlbumBook::sync_of(&album, true)),
        Applied::default()
    );
}

#[test]
fn the_owner_deleting_removes_it_for_everyone_and_a_member_leaving_only_locally() {
    let (mut owner, album) = family();
    let mut ben = AlbumBook::default();
    ben.apply_sync(&u("ben"), &u("anna"), AlbumBook::sync_of(&album, false));

    // Ben leaves: gone locally at once, the owner is told.
    let out = ben.leave(&u("ben"), &album.id).expect("left");
    assert_eq!(
        out,
        vec![(
            u("anna"),
            AlbumMessage::Leave(AlbumLeave { album: album.id })
        )]
    );
    assert!(ben.list().is_empty());
    // The owner's older state arriving again does not bring it back.
    assert_eq!(
        ben.apply_sync(&u("ben"), &u("anna"), AlbumBook::sync_of(&album, false)),
        Applied::default()
    );
    assert!(ben.list().is_empty());
    // Anna not heard yet: the leave is repeated when she connects.
    assert_eq!(
        ben.on_connect(&u("ben"), &u("anna")),
        vec![AlbumMessage::Leave(AlbumLeave { album: album.id })]
    );

    // Anna drops ben and tells everyone; ben's tombstone ends the repeating.
    let applied = owner.apply_leave(&u("anna"), &u("ben"), AlbumLeave { album: album.id });
    let held = owner.get(&album.id).expect("still there");
    assert_eq!(
        (held.members.clone(), held.version),
        (names(&["anna", "cleo"]), 2)
    );
    let tomb = sync_of(&applied.out, "ben").expect("ben is told");
    assert!(tomb.deleted);
    assert!(sync_of(&applied.out, "cleo").is_some_and(|s| !s.deleted && s.version == 2));
    ben.apply_sync(&u("ben"), &u("anna"), tomb);
    assert!(ben.on_connect(&u("ben"), &u("anna")).is_empty());

    // A leave from a non-member, or for an album that is not the receiver's, does nothing.
    assert_eq!(
        owner.apply_leave(&u("anna"), &u("dan"), AlbumLeave { album: album.id }),
        Applied::default()
    );
    assert_eq!(
        owner.apply_leave(&u("cleo"), &u("anna"), AlbumLeave { album: album.id }),
        Applied::default()
    );

    // The owner "leaving" deletes it for everyone left.
    let out = owner.leave(&u("anna"), &album.id).expect("deleted");
    assert!(owner.list().is_empty());
    assert_eq!(out.len(), 1);
    assert!(sync_of(&out, "cleo").is_some_and(|s| s.deleted));
    assert_eq!(owner.leave(&u("anna"), &album.id), Err(AlbumError::Unknown));
}

#[test]
fn a_member_removed_by_a_newer_sync_loses_the_album() {
    let (mut owner, album) = family();
    let mut cleo = AlbumBook::default();
    cleo.apply_sync(&u("cleo"), &u("anna"), AlbumBook::sync_of(&album, false));
    let (_, out) = owner
        .set_members(&u("anna"), &album.id, &names(&["ben"]))
        .expect("members");
    // The tombstone is lost; a later plain sync without cleo arrives instead.
    let mut s = sync_of(&out, "ben").expect("ben's sync");
    s.version += 1;
    let applied = cleo.apply_sync(&u("cleo"), &u("anna"), s);
    assert_eq!(applied.changes, vec![AlbumChange::Removed(album.id)]);
}

#[test]
fn at_most_two_albums_can_be_pinned_and_the_pin_stays_local() {
    let mut book = AlbumBook::default();
    let me = u("anna");
    let ids: Vec<AlbumId> = ["One", "Two", "Three"]
        .iter()
        .map(|n| book.create(&me, n, &[], 1).expect("created").0.id)
        .collect();
    assert!(book.set_pinned(&ids[0], true).expect("pinned").pinned);
    assert!(book.set_pinned(&ids[1], true).is_ok());
    assert_eq!(book.set_pinned(&ids[2], true), Err(AlbumError::PinLimit));
    // Pinning one that is pinned is no change; unpinning frees a place.
    assert!(book.set_pinned(&ids[0], true).is_ok());
    assert!(!book.set_pinned(&ids[0], false).expect("unpinned").pinned);
    assert!(book.set_pinned(&ids[2], true).is_ok());
    assert_eq!(
        book.set_pinned(&AlbumId([9; 16]), true),
        Err(AlbumError::Unknown)
    );

    // A sync keeps the local pin, and the pin never goes on the wire.
    let mut owner = AlbumBook::default();
    let (a, _) = owner
        .create(&u("anna"), "Trip", &names(&["ben"]), 1)
        .expect("c");
    let mut ben = AlbumBook::default();
    ben.apply_sync(&u("ben"), &u("anna"), AlbumBook::sync_of(&a, false));
    ben.set_pinned(&a.id, true).expect("pinned");
    let (_, out) = owner.rename(&u("anna"), &a.id, "Trips").expect("renamed");
    ben.apply_sync(&u("ben"), &u("anna"), sync_of(&out, "ben").expect("sync"));
    assert!(
        ben.get(&a.id)
            .is_some_and(|x| x.pinned && x.name == "Trips")
    );
    assert!(owner.get(&a.id).is_some_and(|x| !x.pinned));
}

#[test]
fn sends_into_an_album_need_both_people_in_it() {
    let (book, album) = family();
    let me = u("anna");
    // Anna sends to ben: the copy also goes to cleo.
    assert_eq!(
        book.fan_out(&me, &album.id, &u("ben")),
        Ok(names(&["cleo"]))
    );
    // From a member's point of view, ben sends to anna: anna and cleo... but not ben.
    assert_eq!(
        book.fan_out(&u("ben"), &album.id, &u("anna")),
        Ok(names(&["cleo"]))
    );
    // The peer must be a member; the sender too; and not oneself.
    assert_eq!(
        book.fan_out(&me, &album.id, &u("dan")),
        Err(AlbumError::NotAllowed)
    );
    assert_eq!(
        book.fan_out(&u("dan"), &album.id, &u("ben")),
        Err(AlbumError::NotAllowed)
    );
    assert_eq!(
        book.fan_out(&me, &album.id, &me),
        Err(AlbumError::NotAllowed)
    );
    assert_eq!(
        book.fan_out(&me, &AlbumId([1; 16]), &u("ben")),
        Err(AlbumError::Unknown)
    );
    // A tag is honoured for members only.
    assert!(book.lists_member(&album.id, &u("ben")));
    assert!(!book.lists_member(&album.id, &u("dan")));
    assert!(!book.lists_member(&AlbumId([1; 16]), &u("ben")));
}

#[test]
fn only_the_owner_changes_an_album_and_members_are_bounded() {
    let (mut book, album) = family();
    assert_eq!(
        book.rename(&u("anna"), &album.id, "").map(|_| ()),
        Err(AlbumError::InvalidName)
    );
    let many: Vec<Username> = (0..ALBUM_MEMBERS_MAX)
        .map(|i| u(&format!("user{i:03}")))
        .collect();
    assert_eq!(
        book.set_members(&u("anna"), &album.id, &many).map(|_| ()),
        Err(AlbumError::NotAllowed)
    );
    assert_eq!(book.get(&album.id).map(|a| a.version), Some(1), "unchanged");
}

// ---- the file and the service ----

fn temp(tag: &str) -> std::path::PathBuf {
    let n = u64::from_be_bytes(random_bytes().expect("rng"));
    let dir = std::env::temp_dir().join(format!("synk-albums-{tag}-{n:016x}"));
    std::fs::create_dir_all(&dir).expect("temp dir");
    dir
}

#[test]
fn a_store_without_a_file_is_empty_and_what_was_saved_comes_back() {
    let dir = temp("store");
    let store = AlbumStore::open(&dir).expect("open");
    assert_eq!(store.load().expect("empty"), AlbumBook::default());
    let (mut book, album) = family();
    book.set_pinned(&album.id, true).expect("pinned");
    book.leave(&u("anna"), &album.id).expect("deleted");
    let (kept, _) = book
        .create(&u("anna"), "Kept", &names(&["ben"]), 5)
        .expect("created");
    store.save(&book).expect("saved");
    assert_eq!(store.load().expect("loaded"), book);
    assert!(book.get(&kept.id).is_some());

    // A file from a newer version is refused, not overwritten by this one.
    let newer = to_cbor(&AlbumFile {
        version: ALBUMS_VERSION + 1,
        book: AlbumBook::default(),
    })
    .expect("encodes");
    std::fs::write(dir.join("albums.cbor"), newer).expect("write");
    assert!(store.load().is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

/// A file written by the first version of this store, before `owed`, `deleted`, and
/// `leaving` existed, still loads (fields default).
#[test]
fn an_older_album_file_loads_with_defaults() {
    #[derive(Serialize)]
    struct OldBook {
        albums: BTreeMap<AlbumId, Album>,
    }
    #[derive(Serialize)]
    struct OldFile {
        version: u16,
        book: OldBook,
    }
    let (book, album) = family();
    let _ = book;
    let bytes = to_cbor(&OldFile {
        version: 1,
        book: OldBook {
            albums: BTreeMap::from([(album.id, album.clone())]),
        },
    })
    .expect("encodes");
    let dir = temp("older");
    std::fs::write(dir.join("albums.cbor"), bytes).expect("write");
    let loaded = AlbumStore::open(&dir).expect("open").load().expect("loads");
    assert_eq!(loaded.list(), vec![album]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[derive(Debug)]
struct Peers {
    me: Username,
    users: Mutex<HashMap<DeviceKey, Username>>,
}

impl Peers {
    fn new(me: &str, others: &[(&str, u8)]) -> Arc<Self> {
        Arc::new(Self {
            me: u(me),
            users: Mutex::new(
                others
                    .iter()
                    .map(|(n, k)| (DeviceKey([*k; 65]), u(n)))
                    .collect(),
            ),
        })
    }
}

impl AlbumPeers for Peers {
    fn me(&self) -> Option<Username> {
        Some(self.me.clone())
    }
    fn username_of(&self, d: &DeviceKey) -> Option<Username> {
        lock(&self.users).get(d).cloned()
    }
    fn device_of(&self, user: &Username) -> Option<DeviceKey> {
        lock(&self.users)
            .iter()
            .find_map(|(d, n)| (n == user).then_some(*d))
    }
}

fn dev(k: u8) -> DeviceKey {
    DeviceKey([k; 65])
}

#[test]
fn the_service_persists_routes_and_plans_sends() {
    let dir = temp("service");
    let peers = Peers::new("anna", &[("ben", 2), ("cleo", 3)]);
    let svc = AlbumService::open(&dir, peers.clone()).expect("open");

    // Members must be connected contacts.
    assert_eq!(
        svc.create("Family", &names(&["ben", "zed"])).map(|_| ()),
        Err(AlbumError::NotAllowed)
    );
    let (album, out) = svc
        .create("Family", &names(&["ben", "cleo"]))
        .expect("created");
    let mut to: Vec<u8> = out.iter().map(|(d, _)| d.0[0]).collect();
    to.sort_unstable();
    assert_eq!(to, vec![2, 3], "a sync to each member's device");

    // Sends: ben's copy plus a fan-out to cleo; someone who is not a contact is skipped.
    let plan = svc.plan_send(&album.id, &u("ben")).expect("planned");
    assert_eq!(plan, vec![(u("cleo"), dev(3))]);
    assert_eq!(
        svc.plan_send(&album.id, &u("dan")),
        Err(AlbumError::NotAllowed)
    );

    // Pinning is saved, and a reopened service sees everything.
    svc.set_pinned(&album.id, true).expect("pinned");
    drop(svc);
    let again = AlbumService::open(&dir, peers).expect("reopen");
    let held = again.get(&album.id).expect("kept");
    assert!(held.pinned);
    assert_eq!(held.members.len(), 3);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_service_accepts_messages_from_the_owner_device_only() {
    let owner_dir = temp("owner");
    let member_dir = temp("member");
    let owner = AlbumService::open(&owner_dir, Peers::new("anna", &[("ben", 2), ("cleo", 3)]))
        .expect("owner");
    // Ben knows anna (device 1) and cleo (device 3).
    let ben = AlbumService::open(&member_dir, Peers::new("ben", &[("anna", 1), ("cleo", 3)]))
        .expect("ben");
    let changes = Arc::new(Mutex::new(Vec::new()));
    let seen = changes.clone();
    ben.on_change(move |c| lock(&seen).extend(c));

    let (album, out) = owner
        .create("Family", &names(&["ben", "cleo"]))
        .expect("created");
    let to_ben = out
        .into_iter()
        .find_map(|(d, m)| (d == dev(2)).then_some(m))
        .expect("message for ben");

    // From cleo's device: not the owner: ignored. From a stranger device: ignored.
    assert!(ben.on_message(&dev(3), to_ben.clone()).is_empty());
    assert!(ben.on_message(&dev(9), to_ben.clone()).is_empty());
    assert!(ben.list().is_empty());
    // From the owner's device: accepted and reported.
    ben.on_message(&dev(1), to_ben);
    assert_eq!(ben.list().len(), 1);
    assert_eq!(lock(&changes).as_slice(), &[AlbumChange::Updated(album.id)]);

    // Tags: ben honours his own members only.
    assert!(ben.accepts_tag(&dev(1), &album.id), "anna is in it");
    assert!(ben.accepts_tag(&dev(3), &album.id), "cleo is in it");
    assert!(!ben.accepts_tag(&dev(9), &album.id), "a stranger");
    assert!(
        !ben.accepts_tag(&dev(1), &AlbumId([7; 16])),
        "unknown album"
    );

    // Connect catch-up: anna's service gives ben's device the current state.
    owner.rename(&album.id, "Family 2").expect("renamed");
    let msgs = owner.session_up(&dev(2));
    assert_eq!(msgs.len(), 1);
    let _ = std::fs::remove_dir_all(&owner_dir);
    let _ = std::fs::remove_dir_all(&member_dir);
}
