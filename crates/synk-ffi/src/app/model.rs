//! The app's view of everything, kept in Rust: transfers (running ones and history),
//! contacts, link and identity state. Engine and link events are applied here as they
//! arrive; the UI gets [`AppEvent`]s built from this state, never the raw events.
//!
//! **Coalescing and throttling.** Applying an event only marks what changed (a
//! transfer, the contact list, the link, the identity). [`Model::take_events`] then
//! builds one event per changed thing from the current state, at most one per
//! transfer per [`MIN_EMIT_INTERVAL`] (≤ 10/s per transfer). What waits is a set of
//! marks, not a queue of events, so memory stays bounded by the number of transfers
//! however slow the UI is. One-off notices (online/offline, key change) are kept in a
//! short bounded queue; presence notices for the same contact replace each other, and
//! an overflow turns into one `Resync` (take a new snapshot).
//!
//! Everything here is plain state with explicit time arguments, so it is tested
//! without an engine.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use synk_core::events::held_hours_left;
use synk_core::history::{
    FileOutcome, HistoryDirection, HistoryFile, HistoryOutcome, HistoryRecord,
};
use synk_core::link::{ContactStatus, ContactsView, LinkState};
use synk_core::{PauseReason, RelayState, Route, TransferEvent, TransferState};
use synk_proto::api::{AccountStatus, TransferReportRequest};
use synk_proto::identity::DeviceKey;
use synk_proto::ids::{AlbumId, TransferId};
use synk_proto::peer::{DeferReason, ErrorCode};
use synk_proto::username::Username;

use super::errors::{
    INTERRUPTED, UNKNOWN, code_name, code_text, history_code_text, is_key_warning,
};
use crate::api::types::{
    AccountStatusKind, AlbumView, AppEvent, AppEventKind, AppSnapshot, ContactList,
    ContactStatusKind, ContactView, FileView, IdentityKind, IdentityStatus, LinkStateKind,
    LinkStatus, PauseKind, Phase, RelayStateKind, RouteKind, SynkError, TransferDetails,
    TransferDirection, TransferStatus, TransferView, WaitingView,
};

/// Shortest spacing of two events about one transfer.
pub(crate) const MIN_EMIT_INTERVAL: Duration = Duration::from_millis(100);
/// Most one-off notices kept for the UI before they collapse into a `Resync`.
pub(crate) const MAX_NOTICES: usize = 64;
/// The verification leaf (PROTOCOL §5): "verified parts" in Transfer details.
const LEAF_BYTES: u64 = 1 << synk_proto::chunking::LEAF_LOG2_V1;
/// Shortest interval between two speed samples.
const SPEED_SAMPLE: Duration = Duration::from_millis(250);

/// Unix milliseconds now.
pub(crate) fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

fn to_i64(n: u64) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

/// Transfer id as shown to Dart.
pub(crate) fn id_text(id: &TransferId) -> String {
    id.to_base64()
}

/// No time-left estimate before the current moving stretch is this old...
const ETA_MIN_ELAPSED: Duration = Duration::from_secs(5);
/// ...and has moved this many verified bytes (four parts).
const ETA_MIN_BYTES: u64 = 4 * LEAF_BYTES;
/// The average since start (or since the last route change) joins the estimate once
/// it covers this long.
const ETA_MIN_AVERAGE: Duration = Duration::from_secs(2);
/// Share of the smoothed recent rate in the estimate; the rest is the average.
const ETA_RECENT_WEIGHT: f64 = 0.5;
/// Longer estimates are not shown (a near-stall says nothing useful).
const ETA_MAX_SECS: f64 = 7.0 * 24.0 * 3600.0;

/// Smoothed speed and time-left estimate from progress samples of one moving stretch
/// (reset whenever the transfer stops moving).
#[derive(Debug, Default, Clone)]
pub(crate) struct Speed {
    last: Option<(Instant, u64)>,
    /// Exponential moving average of the sampled rate (bytes/s).
    rate: Option<f64>,
    /// First sample of this stretch.
    start: Option<(Instant, u64)>,
    /// Baseline of the average: the stretch start, or the sample before the last
    /// route change (the old route's rate says little about the new one).
    base: Option<(Instant, u64)>,
}

impl Speed {
    fn sample(&mut self, at: Instant, done: u64) {
        match self.last {
            None => {
                self.last = Some((at, done));
                self.start = Some((at, done));
                self.base = Some((at, done));
            }
            Some((t0, d0)) => {
                let dt = at.saturating_duration_since(t0);
                if dt < SPEED_SAMPLE {
                    return;
                }
                #[allow(clippy::cast_precision_loss)]
                let inst = done.saturating_sub(d0) as f64 / dt.as_secs_f64();
                self.rate = Some(match self.rate {
                    None => inst,
                    Some(r) => 0.3 * inst + 0.7 * r,
                });
                self.last = Some((at, done));
            }
        }
    }

    /// The route changed: the average restarts from the latest sample.
    fn route_changed(&mut self) {
        if self.last.is_some() {
            self.base = self.last;
        }
    }

    fn reset(&mut self) {
        *self = Self::default();
    }

    /// Seconds left for `left` bytes: hidden until the stretch is
    /// [`ETA_MIN_ELAPSED`] old and moved [`ETA_MIN_BYTES`]; then the smoothed recent
    /// rate blended with the average since [`Self::base`], so it does not jump with
    /// every sample.
    fn eta_secs(&self, left: u64) -> Option<i64> {
        let (t_start, d_start) = self.start?;
        let (t_last, d_last) = self.last?;
        let recent = self.rate?;
        if t_last.saturating_duration_since(t_start) < ETA_MIN_ELAPSED
            || d_last.saturating_sub(d_start) < ETA_MIN_BYTES
        {
            return None;
        }
        let average = self.base.and_then(|(t_base, d_base)| {
            let dt = t_last.saturating_duration_since(t_base);
            #[allow(clippy::cast_precision_loss)]
            (dt >= ETA_MIN_AVERAGE).then(|| d_last.saturating_sub(d_base) as f64 / dt.as_secs_f64())
        });
        let rate = match average {
            Some(a) => ETA_RECENT_WEIGHT * recent + (1.0 - ETA_RECENT_WEIGHT) * a,
            None => recent,
        };
        eta_from(left, rate)
    }
}

/// Whole seconds to move `left` bytes at `rate` bytes/s; `None` for a rate that is not
/// a positive number or an estimate beyond [`ETA_MAX_SECS`]. Never negative.
fn eta_from(left: u64, rate: f64) -> Option<i64> {
    if left == 0 {
        return Some(0);
    }
    if !rate.is_finite() || rate <= 0.0 {
        return None;
    }
    #[allow(clippy::cast_precision_loss)]
    let secs = (left as f64 / rate).ceil();
    #[allow(clippy::cast_possible_truncation)]
    (secs.is_finite() && secs <= ETA_MAX_SECS).then(|| secs.max(0.0) as i64)
}

/// Stage marks of one transfer in this run (Unix milliseconds), taken from existing
/// engine events: the engine reports no stage timings itself. Not kept in the history.
#[derive(Debug, Default, Clone)]
pub(crate) struct Stages {
    /// First `Sending`/`Receiving` in this run, and the verified bytes then.
    moving_since: Option<(i64, u64)>,
    /// First progress past that point: verified bytes started to move.
    first_bytes_at: Option<i64>,
    /// Every byte verified.
    all_verified_at: Option<i64>,
    /// Delivered or Saved.
    finished_at: Option<i64>,
}

impl Stages {
    fn moving(&mut self, at: i64, done: u64) {
        if self.moving_since.is_none() {
            self.moving_since = Some((at, done));
        }
    }

    fn progress(&mut self, at: i64, done: u64, total: u64) {
        let Some((_, base)) = self.moving_since else {
            return;
        };
        if self.first_bytes_at.is_none() && done > base {
            self.first_bytes_at = Some(at);
        }
        if self.first_bytes_at.is_some() && self.all_verified_at.is_none() && done >= total {
            self.all_verified_at = Some(at);
        }
    }

    fn finished(&mut self, at: i64) {
        if self.first_bytes_at.is_some() && self.all_verified_at.is_none() {
            self.all_verified_at = Some(at);
        }
        if self.all_verified_at.is_some() && self.finished_at.is_none() {
            self.finished_at = Some(at);
        }
    }

    /// Milliseconds from start to first verified bytes (hashing, offer, accept,
    /// connecting), of moving verified bytes, and from the last verified byte to
    /// Delivered/Saved (final checks, save, receiver's confirmation). Each is `None`
    /// until both ends of it were seen in this run; pauses inside a stage count.
    fn durations(&self) -> (Option<i64>, Option<i64>, Option<i64>) {
        let span = |a: Option<i64>, b: Option<i64>| Some(b?.saturating_sub(a?).max(0));
        (
            span(self.moving_since.map(|(t, _)| t), self.first_bytes_at),
            span(self.first_bytes_at, self.all_verified_at),
            span(self.all_verified_at, self.finished_at),
        )
    }
}

/// One transfer: its durable record plus what this run knows.
#[derive(Debug, Clone)]
pub(crate) struct Entry {
    /// What is kept in the history.
    pub rec: HistoryRecord,
    /// The engine reported it in this run.
    pub live: bool,
    /// Engine state, while live.
    pub state: Option<TransferState>,
    pub route: Option<Route>,
    pub route_since: Option<i64>,
    pub compression: Option<(u64, u64)>,
    /// Held route: bytes moved through the hold store, and in total.
    pub hold: Option<(u64, u64)>,
    /// Held: Unix milliseconds the held copy is deleted.
    pub held_expires_at: Option<i64>,
    /// Held: the hours left last marked for the UI ([`Model::refresh_held`]).
    pub held_hours_shown: Option<u32>,
    pub speed: Speed,
    /// Stage timings seen in this run.
    pub stages: Stages,
    pub updated_at: i64,
}

impl Entry {
    fn total(&self) -> u64 {
        self.rec.files.iter().map(|f| f.size).sum()
    }
}

/// A one-off notice for the UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Notice {
    ContactOnline(String),
    ContactOffline(String),
    KeyChanged(String),
    IdentityInvalidated,
    GuestWaiting(crate::api::types::GuestOfferView),
    GuestGone(String),
    GuestEnded,
}

impl Notice {
    fn presence_of(&self) -> Option<&str> {
        match self {
            Notice::ContactOnline(u) | Notice::ContactOffline(u) => Some(u),
            _ => None,
        }
    }
}

/// What changed since the last [`Model::take_events`].
#[derive(Debug, Default)]
struct Outbox {
    /// Changed transfers in first-change order (and as a set).
    dirty: Vec<TransferId>,
    dirty_set: HashSet<TransferId>,
    removed: Vec<TransferId>,
    /// When each transfer's last event left.
    last_sent: HashMap<TransferId, Instant>,
    contacts: bool,
    albums_changed: Vec<AlbumId>,
    albums_removed: Vec<AlbumId>,
    link: bool,
    identity: bool,
    notices: VecDeque<Notice>,
    overflowed: bool,
}

impl Outbox {
    fn mark(&mut self, id: TransferId) {
        if self.dirty_set.insert(id) {
            self.dirty.push(id);
        }
    }

    fn notice(&mut self, n: Notice) {
        if let Some(who) = n.presence_of() {
            // Only the latest presence of a contact matters.
            self.notices.retain(|old| old.presence_of() != Some(who));
        } else if self.notices.contains(&n) {
            return;
        }
        if self.notices.len() >= MAX_NOTICES {
            match self.notices.iter().position(|o| o.presence_of().is_some()) {
                Some(i) => {
                    self.notices.remove(i);
                }
                None => {
                    self.overflowed = true;
                    self.notices.clear();
                }
            }
        }
        self.notices.push_back(n);
    }

    fn clear(&mut self) {
        let last_sent = std::mem::take(&mut self.last_sent);
        *self = Self {
            last_sent,
            ..Self::default()
        };
    }
}

/// The app state.
#[derive(Debug)]
pub(crate) struct Model {
    /// Transfer reports for files that just finished; taken by [`Model::take_reports`].
    reports: Vec<TransferReportRequest>,
    seq: u64,
    transfers: HashMap<TransferId, Entry>,
    /// Source paths of sends whose `Added` has not arrived yet.
    sources: HashMap<TransferId, Vec<PathBuf>>,
    /// Sends marked as album-only copies whose `Added` has not arrived yet.
    album_only: HashSet<TransferId>,
    /// Albums this device is in, by id.
    albums: HashMap<AlbumId, AlbumView>,
    contacts: ContactList,
    usernames: HashMap<DeviceKey, String>,
    link: LinkStatus,
    identity: IdentityStatus,
    metered: bool,
    out: Outbox,
}

/// Records to write to the history after a change.
pub(crate) type Persist = Vec<HistoryRecord>;

fn outcome_of(state: TransferState) -> Option<HistoryOutcome> {
    match state {
        TransferState::Delivered => Some(HistoryOutcome::Delivered),
        TransferState::Saved => Some(HistoryOutcome::Saved),
        TransferState::Failed(code) => Some(HistoryOutcome::Failed { code }),
        TransferState::Cancelled { by_peer } => Some(HistoryOutcome::Cancelled { by_peer }),
        TransferState::Expired => Some(HistoryOutcome::Expired),
        TransferState::Sending
        | TransferState::Receiving
        | TransferState::Paused(_)
        | TransferState::Held { .. } => None,
    }
}

impl Model {
    pub(crate) fn new(identity: IdentityStatus) -> Self {
        Self {
            reports: Vec::new(),
            seq: 0,
            transfers: HashMap::new(),
            sources: HashMap::new(),
            album_only: HashSet::new(),
            albums: HashMap::new(),
            contacts: ContactList::default(),
            usernames: HashMap::new(),
            link: LinkStatus {
                state: LinkStateKind::NotStarted,
                relay: RelayStateKind::Unknown,
                relay_detail: None,
                engine_running: false,
                engine_error: None,
            },
            identity,
            metered: false,
            out: Outbox::default(),
        }
    }

    /// History loaded at start (nothing is live yet).
    pub(crate) fn load_history(&mut self, records: Vec<HistoryRecord>) {
        for rec in records {
            let id = rec.id;
            let updated_at = rec.finished_at.unwrap_or(rec.created_at);
            self.transfers.insert(
                id,
                Entry {
                    rec,
                    live: false,
                    state: None,
                    route: None,
                    route_since: None,
                    compression: None,
                    hold: None,
                    held_expires_at: None,
                    held_hours_shown: None,
                    speed: Speed::default(),
                    stages: Stages::default(),
                    updated_at,
                },
            );
        }
    }

    /// Transfer reports for the files that finished since the last call.
    pub(crate) fn take_reports(&mut self) -> Vec<TransferReportRequest> {
        std::mem::take(&mut self.reports)
    }

    /// Applies one engine event. Returns the records to persist.
    pub(crate) fn apply(&mut self, ev: TransferEvent, now: Instant, at: i64) -> Persist {
        let id = ev.id();
        if let TransferEvent::Added {
            direction,
            peer,
            files,
            note,
            album,
            ..
        } = &ev
        {
            let username = self
                .usernames
                .get(peer)
                .and_then(|u| Username::parse(u).ok());
            let sources = self.sources.remove(&id);
            let entry = self.transfers.entry(id).or_insert_with(|| Entry {
                rec: HistoryRecord {
                    id,
                    direction: (*direction).into(),
                    peer: *peer,
                    peer_username: None,
                    files: Vec::new(),
                    note: None,
                    outcome: HistoryOutcome::Active,
                    created_at: at,
                    finished_at: None,
                    done_bytes: 0,
                    album: None,
                    album_only: false,
                },
                live: true,
                state: None,
                route: None,
                route_since: None,
                compression: None,
                hold: None,
                held_expires_at: None,
                held_hours_shown: None,
                speed: Speed::default(),
                stages: Stages::default(),
                updated_at: at,
            });
            entry.live = true;
            entry.rec.direction = (*direction).into();
            entry.rec.peer = *peer;
            if username.is_some() {
                entry.rec.peer_username = username;
            }
            entry.rec.note.clone_from(note);
            if album.is_some() {
                entry.rec.album = *album;
            }
            if self.album_only.remove(&id) {
                entry.rec.album_only = true;
            }
            // Keep what the record knows about files the engine still has.
            let old = std::mem::take(&mut entry.rec.files);
            entry.rec.files = files
                .iter()
                .enumerate()
                .map(|(i, f)| {
                    let prev = old.get(i).filter(|p| p.size == f.size);
                    HistoryFile {
                        name: f.name.clone(),
                        size: f.size,
                        outcome: prev.map(|p| p.outcome).unwrap_or_default(),
                        saved_path: prev.and_then(|p| p.saved_path.clone()),
                        source_path: sources
                            .as_ref()
                            .and_then(|s| s.get(i).cloned())
                            .or_else(|| prev.and_then(|p| p.source_path.clone())),
                    }
                })
                .collect();
            entry.rec.outcome = HistoryOutcome::Active;
            entry.rec.finished_at = None;
            entry.updated_at = at;
            let rec = entry.rec.clone();
            self.out.mark(id);
            return vec![rec];
        }
        let Some(entry) = self.transfers.get_mut(&id) else {
            return Vec::new();
        };
        if !entry.live {
            // An event for a transfer the engine has not announced in this run.
            return Vec::new();
        }
        entry.updated_at = at;
        self.out.mark(id);
        let persist = match ev {
            TransferEvent::Added { .. } => false,
            TransferEvent::State { state, .. } => {
                entry.state = Some(state);
                let held = match state {
                    TransferState::Held { expires_at } => Some(expires_at),
                    TransferState::Sending
                    | TransferState::Receiving
                    | TransferState::Paused(_)
                    | TransferState::Delivered
                    | TransferState::Saved
                    | TransferState::Failed(_)
                    | TransferState::Expired
                    | TransferState::Cancelled { .. } => None,
                };
                entry.held_expires_at = held.map(|e| e.saturating_mul(1000));
                entry.held_hours_shown = held.map(|e| held_hours_left(e, at / 1000));
                if matches!(state, TransferState::Sending | TransferState::Receiving) {
                    entry.stages.moving(at, entry.rec.done_bytes);
                } else {
                    entry.speed.reset();
                }
                if matches!(state, TransferState::Delivered | TransferState::Saved) {
                    entry.stages.finished(at);
                }
                match outcome_of(state) {
                    Some(outcome) => {
                        let first_end = !entry.rec.outcome.is_final();
                        entry.rec.outcome = outcome;
                        entry.rec.finished_at = Some(at);
                        if matches!(outcome, HistoryOutcome::Delivered | HistoryOutcome::Saved) {
                            for f in &mut entry.rec.files {
                                if f.outcome == FileOutcome::Pending {
                                    f.outcome = FileOutcome::Done;
                                }
                            }
                            entry.rec.done_bytes = entry
                                .rec
                                .files
                                .iter()
                                .filter(|f| f.outcome == FileOutcome::Done)
                                .map(|f| f.size)
                                .sum();
                        }
                        if first_end {
                            self.reports.extend(entry.file_reports(state, at));
                        }
                        true
                    }
                    None => false,
                }
            }
            TransferEvent::Progress { done, .. } => {
                entry.rec.done_bytes = done;
                entry.speed.sample(now, done);
                let total = entry.total();
                entry.stages.progress(at, done, total);
                false
            }
            TransferEvent::FileDone {
                file_index, path, ..
            } => {
                if let Some(f) = entry.rec.files.get_mut(file_index as usize) {
                    f.outcome = FileOutcome::Done;
                    if path.is_some() {
                        f.saved_path = path;
                    }
                }
                true
            }
            TransferEvent::FileFailed {
                file_index, code, ..
            } => {
                if let Some(f) = entry.rec.files.get_mut(file_index as usize) {
                    f.outcome = FileOutcome::Failed { code };
                }
                true
            }
            TransferEvent::Route { route, .. } => {
                if entry.route != Some(route) {
                    if entry.route.is_some() {
                        entry.speed.route_changed();
                    }
                    entry.route = Some(route);
                    entry.route_since = Some(at);
                }
                false
            }
            TransferEvent::Compression {
                raw_bytes,
                wire_bytes,
                ..
            } => {
                entry.compression = Some((raw_bytes, wire_bytes));
                false
            }
            TransferEvent::HoldProgress { done, total, .. } => {
                entry.hold = Some((done, total));
                false
            }
        };
        if persist {
            vec![entry.rec.clone()]
        } else {
            Vec::new()
        }
    }

    /// "Held · N h left" counts down without engine events: marks the held sends whose
    /// whole hours left changed since they were last marked (`now`: Unix seconds).
    /// Called about once a minute.
    pub(crate) fn refresh_held(&mut self, now: i64) {
        for (id, e) in &mut self.transfers {
            let Some(TransferState::Held { expires_at }) = e.state.filter(|_| e.live) else {
                continue;
            };
            let hours = held_hours_left(expires_at, now);
            if e.held_hours_shown != Some(hours) {
                e.held_hours_shown = Some(hours);
                self.out.mark(*id);
            }
        }
    }

    /// The engine stopped (shutdown, restart, reset): nothing is live any more.
    pub(crate) fn engine_stopped(&mut self) {
        for (id, e) in &mut self.transfers {
            if e.live {
                e.live = false;
                e.state = None;
                e.speed.reset();
                self.out.mark(*id);
            }
        }
    }

    /// The engine started and announced its stored transfers (`restored`). Unfinished
    /// history it did not announce is marked interrupted.
    pub(crate) fn engine_started(
        &mut self,
        restored: Vec<TransferEvent>,
        now: Instant,
        at: i64,
    ) -> Persist {
        let mut persist = Vec::new();
        for ev in restored {
            persist.extend(self.apply(ev, now, at));
        }
        for (id, e) in &mut self.transfers {
            if !e.live && e.rec.outcome == HistoryOutcome::Active {
                e.rec.outcome = HistoryOutcome::Interrupted;
                e.rec.finished_at = Some(at);
                e.updated_at = at;
                persist.push(e.rec.clone());
                self.out.mark(*id);
            }
        }
        persist
    }

    /// Where an outgoing send's files are read from (for "Send again").
    pub(crate) fn set_sources(&mut self, id: TransferId, paths: Vec<PathBuf>) -> Persist {
        match self.transfers.get_mut(&id) {
            Some(e) => {
                for (f, p) in e.rec.files.iter_mut().zip(paths) {
                    f.source_path = Some(p);
                }
                vec![e.rec.clone()]
            }
            None => {
                self.sources.insert(id, paths);
                Vec::new()
            }
        }
    }

    /// Marks a send as a copy sent to another album member (hidden from chats).
    pub(crate) fn mark_album_only(&mut self, id: TransferId) -> Persist {
        match self.transfers.get_mut(&id) {
            Some(e) => {
                e.rec.album_only = true;
                self.out.mark(id);
                vec![e.rec.clone()]
            }
            None => {
                self.album_only.insert(id);
                Vec::new()
            }
        }
    }

    /// Replaces the album list with `list` (the album layer's state) and queues an event
    /// for each album that changed or went away.
    pub(crate) fn set_albums(&mut self, list: Vec<synk_core::albums::Album>) {
        let mut next: HashMap<AlbumId, AlbumView> = HashMap::new();
        for a in list {
            next.insert(
                a.id,
                AlbumView {
                    id: a.id.to_base64(),
                    name: a.name,
                    owner: a.owner.to_string(),
                    members: a.members.iter().map(ToString::to_string).collect(),
                    pinned: a.pinned,
                    created_at: a.created_at.saturating_mul(1000),
                },
            );
        }
        for (id, view) in &next {
            if self.albums.get(id) != Some(view) && !self.out.albums_changed.contains(id) {
                self.out.albums_changed.push(*id);
            }
        }
        for id in self.albums.keys() {
            if !next.contains_key(id) && !self.out.albums_removed.contains(id) {
                self.out.albums_removed.push(*id);
            }
        }
        self.albums = next;
    }

    /// One album's view.
    pub(crate) fn album_view(&self, id: &AlbumId) -> Option<AlbumView> {
        self.albums.get(id).cloned()
    }

    pub(crate) fn set_contacts(&mut self, view: &ContactsView) -> Persist {
        let contacts = ContactList {
            contacts: view
                .contacts
                .iter()
                .map(|c| ContactView {
                    username: c.username.to_string(),
                    online: c.online,
                    is_mine: c.mine,
                    status: match c.status {
                        ContactStatus::Connected => ContactStatusKind::Connected,
                        ContactStatus::KeyChanged { .. } => ContactStatusKind::KeyChanged,
                        ContactStatus::Removed => ContactStatusKind::Removed,
                    },
                    since: c.since.saturating_mul(1000),
                })
                .collect(),
            waiting: view
                .waiting
                .iter()
                .map(|w| WaitingView {
                    username: w.username.to_string(),
                    since: w.since.saturating_mul(1000),
                })
                .collect(),
        };
        for c in &view.contacts {
            self.usernames.insert(c.device_key, c.username.to_string());
        }
        if contacts != self.contacts {
            self.contacts = contacts;
            self.out.contacts = true;
        }
        // Sends whose peer had no known name get it now.
        let mut persist = Vec::new();
        for (id, e) in &mut self.transfers {
            if e.rec.peer_username.is_none()
                && let Some(name) = self.usernames.get(&e.rec.peer)
            {
                e.rec.peer_username = Username::parse(name).ok();
                self.out.mark(*id);
                persist.push(e.rec.clone());
            }
        }
        persist
    }

    pub(crate) fn contacts(&self) -> &ContactList {
        &self.contacts
    }

    pub(crate) fn set_link_state(&mut self, s: LinkState) {
        let state = match s {
            LinkState::Connecting => LinkStateKind::Connecting,
            LinkState::Online => LinkStateKind::Online,
            LinkState::Offline => LinkStateKind::Offline,
            LinkState::Unauthorised => LinkStateKind::Unauthorised,
            LinkState::Replaced => LinkStateKind::Replaced,
            LinkState::Stopped => LinkStateKind::Stopped,
        };
        self.set_link(|l| l.state = state);
    }

    pub(crate) fn set_relay(&mut self, r: &RelayState) {
        let (relay, detail) = match r {
            RelayState::Disabled => (RelayStateKind::Disabled, None),
            RelayState::Connecting => (RelayStateKind::Connecting, None),
            RelayState::Connected => (RelayStateKind::Connected, None),
            RelayState::Refused(why) => (RelayStateKind::Refused, Some(why.clone())),
        };
        self.set_link(|l| {
            l.relay = relay;
            l.relay_detail = detail;
        });
    }

    pub(crate) fn set_engine(&mut self, running: bool, error: Option<SynkError>) {
        self.set_link(|l| {
            l.engine_running = running;
            l.engine_error = error;
            if !running {
                l.relay = RelayStateKind::Unknown;
                l.relay_detail = None;
            }
        });
    }

    /// Back to "no link" (reset).
    pub(crate) fn link_reset(&mut self) {
        self.set_link(|l| {
            l.state = LinkStateKind::NotStarted;
            l.relay = RelayStateKind::Unknown;
            l.relay_detail = None;
            l.engine_running = false;
            l.engine_error = None;
        });
    }

    fn set_link(&mut self, f: impl FnOnce(&mut LinkStatus)) {
        let mut next = self.link.clone();
        f(&mut next);
        if next != self.link {
            self.link = next;
            self.out.link = true;
        }
    }

    pub(crate) fn set_identity(&mut self, identity: IdentityStatus) {
        if identity != self.identity {
            self.identity = identity;
            self.out.identity = true;
        }
    }

    pub(crate) fn identity(&self) -> &IdentityStatus {
        &self.identity
    }

    pub(crate) fn notice(&mut self, n: Notice) {
        self.out.notice(n);
    }

    pub(crate) fn set_metered(&mut self, metered: bool) {
        if self.metered != metered {
            self.metered = metered;
            // `needs_decision` is shown only while it applies.
            let ids: Vec<TransferId> = self.transfers.keys().copied().collect();
            for id in ids {
                self.out.mark(id);
            }
        }
    }

    /// Incoming sends deferred for Wi-Fi.
    pub(crate) fn waiting_for_wifi(&self) -> Vec<TransferId> {
        self.transfers
            .iter()
            .filter(|(_, e)| {
                e.live
                    && e.rec.direction == HistoryDirection::Incoming
                    && e.state
                        == Some(TransferState::Paused(PauseReason::Deferred(
                            DeferReason::WaitingForWifi,
                        )))
            })
            .map(|(id, _)| *id)
            .collect()
    }

    pub(crate) fn peer_of(&self, id: &TransferId) -> Option<DeviceKey> {
        self.transfers.get(id).map(|e| e.rec.peer)
    }

    /// What "Send again" needs: the peer's username, the source paths, the names the
    /// receiver saw (`None` where it was the file's own name), the note.
    #[allow(clippy::type_complexity)]
    /// The album a send was filed in (for "Send again").
    pub(crate) fn album_of(&self, id: &TransferId) -> Option<AlbumId> {
        self.transfers.get(id).and_then(|e| e.rec.album)
    }

    pub(crate) fn send_again(
        &self,
        id: &TransferId,
    ) -> Option<(String, Vec<PathBuf>, Vec<Option<String>>, Option<String>)> {
        let e = self.transfers.get(id)?;
        let view = self.view_of(e);
        if !view.can_send_again {
            return None;
        }
        let paths = e
            .rec
            .files
            .iter()
            .map(|f| f.source_path.clone())
            .collect::<Option<Vec<_>>>()?;
        let names = e
            .rec
            .files
            .iter()
            .zip(&paths)
            .map(|(f, p)| {
                (p.file_name().map(|n| n.to_string_lossy()).as_deref() != Some(&f.name))
                    .then(|| f.name.clone())
            })
            .collect();
        Some((view.peer?, paths, names, e.rec.note.clone()))
    }

    /// Deletes finished sends from the model. Returns those removed; running ones and
    /// unknown ids are left alone.
    pub(crate) fn delete(&mut self, ids: &[TransferId]) -> Vec<TransferId> {
        let mut gone = Vec::new();
        for id in ids {
            let removable = self
                .transfers
                .get(id)
                .is_some_and(|e| e.rec.outcome.is_final());
            if removable {
                self.transfers.remove(id);
                self.out.dirty_set.remove(id);
                self.out.dirty.retain(|d| d != id);
                self.out.last_sent.remove(id);
                self.out.removed.push(*id);
                gone.push(*id);
            }
        }
        gone
    }

    pub(crate) fn has(&self, id: &TransferId) -> bool {
        self.transfers.contains_key(id)
    }

    /// Status of an entry in the UI vocabulary.
    fn status(&self, e: &Entry) -> TransferStatus {
        let incoming = e.rec.direction == HistoryDirection::Incoming;
        let mut st = TransferStatus {
            phase: if incoming {
                Phase::Receiving
            } else {
                Phase::Sending
            },
            pause: PauseKind::None,
            error_code: None,
            error_message: None,
            by_peer: false,
            held_hours_left: None,
            needs_decision: false,
            key_warning: false,
        };
        let failed = |st: &mut TransferStatus, code: ErrorCode| {
            st.phase = Phase::Failed;
            st.error_code = Some(code_name(code).to_owned());
            st.error_message = Some(code_text(code).to_owned());
            st.key_warning = is_key_warning(code);
        };
        match (e.live, e.state, e.rec.outcome) {
            (true, Some(state), _) => match state {
                TransferState::Sending => st.phase = Phase::Sending,
                TransferState::Receiving => st.phase = Phase::Receiving,
                TransferState::Paused(reason) => {
                    st.phase = Phase::Paused;
                    st.pause = match reason {
                        PauseReason::Offline => PauseKind::Offline,
                        PauseReason::User => PauseKind::User,
                        PauseReason::Deferred(DeferReason::WaitingForWifi) => {
                            st.needs_decision = incoming;
                            PauseKind::WaitingForWifi
                        }
                        PauseReason::Deferred(DeferReason::LowStorage) => PauseKind::LowStorage,
                        PauseReason::Deferred(DeferReason::Other) => PauseKind::Offline,
                        PauseReason::Error(ErrorCode::Paused) => {
                            st.by_peer = true;
                            PauseKind::PeerPaused
                        }
                        PauseReason::Error(code) => {
                            st.error_code = Some(code_name(code).to_owned());
                            st.error_message = Some(code_text(code).to_owned());
                            PauseKind::Error
                        }
                    };
                }
                TransferState::Held { expires_at } => {
                    st.phase = Phase::Held;
                    st.held_hours_left = Some(held_hours_left(expires_at, now_ms() / 1000));
                }
                TransferState::Delivered => st.phase = Phase::Delivered,
                TransferState::Saved => st.phase = Phase::Saved,
                TransferState::Expired => st.phase = Phase::Expired,
                TransferState::Failed(code) => failed(&mut st, code),
                TransferState::Cancelled { by_peer } => {
                    st.phase = Phase::Cancelled;
                    st.by_peer = by_peer;
                }
            },
            // Announced, no state yet.
            (true, None, HistoryOutcome::Active) => {}
            // Unfinished, the engine is not running (yet): it waits.
            (false, _, HistoryOutcome::Active) => {
                st.phase = Phase::Paused;
                st.pause = PauseKind::Offline;
            }
            (_, _, HistoryOutcome::Delivered) => st.phase = Phase::Delivered,
            (_, _, HistoryOutcome::Saved) => st.phase = Phase::Saved,
            (_, _, HistoryOutcome::Failed { code }) => failed(&mut st, code),
            (_, _, HistoryOutcome::Cancelled { by_peer }) => {
                st.phase = Phase::Cancelled;
                st.by_peer = by_peer;
            }
            (_, _, HistoryOutcome::Expired) => st.phase = Phase::Expired,
            (_, _, HistoryOutcome::Interrupted) => {
                st.phase = Phase::Failed;
                st.error_code = Some(INTERRUPTED.to_owned());
                st.error_message = Some(history_code_text(INTERRUPTED).to_owned());
            }
            (_, _, HistoryOutcome::Unknown) => {
                st.phase = Phase::Failed;
                st.error_code = Some(UNKNOWN.to_owned());
                st.error_message = Some(history_code_text(UNKNOWN).to_owned());
            }
        }
        // `needs_decision` is the mobile-data question; it no longer applies on Wi-Fi.
        st.needs_decision &= self.metered;
        st
    }

    fn view_of(&self, e: &Entry) -> TransferView {
        let status = self.status(e);
        let incoming = e.rec.direction == HistoryDirection::Incoming;
        let done_phase = if incoming {
            Phase::Saved
        } else {
            Phase::Delivered
        };
        let done_files: u64 = e
            .rec
            .files
            .iter()
            .filter(|f| f.outcome == FileOutcome::Done)
            .map(|f| f.size)
            .sum();
        let mut remaining = e.rec.done_bytes.saturating_sub(done_files);
        let files = e
            .rec
            .files
            .iter()
            .enumerate()
            .map(|(i, f)| {
                let (phase, done, code, message) = match f.outcome {
                    FileOutcome::Done => (done_phase, f.size, None, None),
                    FileOutcome::Failed { code } => (
                        Phase::Failed,
                        0,
                        Some(code_name(code).to_owned()),
                        Some(code_text(code).to_owned()),
                    ),
                    FileOutcome::Pending | FileOutcome::Unknown => {
                        if matches!(status.phase, Phase::Delivered | Phase::Saved) {
                            (status.phase, f.size, None, None)
                        } else {
                            let d = remaining.min(f.size);
                            remaining -= d;
                            if status.phase == Phase::Failed {
                                (
                                    status.phase,
                                    d,
                                    status.error_code.clone(),
                                    status.error_message.clone(),
                                )
                            } else {
                                (status.phase, d, None, None)
                            }
                        }
                    }
                };
                FileView {
                    index: u32::try_from(i).unwrap_or(u32::MAX),
                    name: f.name.clone(),
                    size: to_i64(f.size),
                    phase,
                    held_hours_left: status.held_hours_left.filter(|_| phase == Phase::Held),
                    error_code: code,
                    error_message: message,
                    done_bytes: to_i64(done),
                    saved_path: f
                        .saved_path
                        .as_ref()
                        .map(|p| p.to_string_lossy().into_owned()),
                }
            })
            .collect();
        let peer = e
            .rec
            .peer_username
            .as_ref()
            .map(Username::to_string)
            .or_else(|| self.usernames.get(&e.rec.peer).cloned());
        let can_send_again = !incoming
            && matches!(
                status.phase,
                Phase::Failed | Phase::Cancelled | Phase::Expired
            )
            && peer.is_some()
            && !e.rec.files.is_empty()
            && e.rec.files.iter().all(|f| f.source_path.is_some());
        TransferView {
            id: id_text(&e.rec.id),
            peer,
            direction: if incoming {
                TransferDirection::Incoming
            } else {
                TransferDirection::Outgoing
            },
            files,
            note: e.rec.note.clone(),
            route: match e.route {
                None => RouteKind::Unknown,
                Some(Route::Direct) => RouteKind::Direct,
                Some(Route::Relayed) => RouteKind::Relayed,
                Some(Route::Held) => RouteKind::Held,
            },
            done_bytes: to_i64(e.rec.done_bytes),
            total_bytes: to_i64(e.total()),
            created_at: e.rec.created_at,
            updated_at: e.updated_at,
            finished_at: e.rec.finished_at,
            live: e.live,
            can_send_again,
            is_guest: synk_core::guest::is_guest_peer(&e.rec.peer),
            album_id: e.rec.album.map(|a| a.to_base64()),
            album_only: e.rec.album_only,
            status,
        }
    }

    pub(crate) fn view(&self, id: &TransferId) -> Option<TransferView> {
        self.transfers.get(id).map(|e| self.view_of(e))
    }

    /// Every send, oldest first.
    pub(crate) fn views(&self) -> Vec<TransferView> {
        let mut entries: Vec<&Entry> = self.transfers.values().collect();
        entries.sort_by(|a, b| {
            a.rec
                .created_at
                .cmp(&b.rec.created_at)
                .then_with(|| a.rec.id.as_bytes().cmp(b.rec.id.as_bytes()))
        });
        entries.into_iter().map(|e| self.view_of(e)).collect()
    }

    pub(crate) fn details(&self, id: &TransferId) -> Option<TransferDetails> {
        let e = self.transfers.get(id)?;
        let transfer = self.view_of(e);
        let moving = matches!(transfer.status.phase, Phase::Sending | Phase::Receiving);
        let speed = e.speed.rate.filter(|r| moving && *r > 0.0);
        let left = e.total().saturating_sub(e.rec.done_bytes);
        let eta = e.speed.eta_secs(left).filter(|_| moving);
        let (preparing_ms, sending_ms, finishing_ms) = e.stages.durations();
        let parts = |bytes: u64| bytes.div_ceil(LEAF_BYTES);
        let total_parts: u64 = e.rec.files.iter().map(|f| parts(f.size)).sum();
        let verified_parts: u64 = transfer
            .files
            .iter()
            .map(|f| {
                let done = u64::try_from(f.done_bytes).unwrap_or(0);
                let size = u64::try_from(f.size).unwrap_or(0);
                if done >= size {
                    parts(size)
                } else {
                    done / LEAF_BYTES
                }
            })
            .sum();
        Some(TransferDetails {
            speed_bytes_per_sec: speed,
            eta_secs: eta,
            route: transfer.route,
            route_since: e.route_since,
            raw_bytes: e.compression.map(|(raw, _)| to_i64(raw)),
            wire_bytes: e.compression.map(|(_, wire)| to_i64(wire)),
            compression_saved_bytes: e
                .compression
                .map(|(raw, wire)| to_i64(raw.saturating_sub(wire))),
            hold_done_bytes: e.hold.map(|(d, _)| to_i64(d)),
            hold_total_bytes: e.hold.map(|(_, t)| to_i64(t)),
            held_expires_at: e.held_expires_at,
            verified_bytes: to_i64(e.rec.done_bytes),
            verified_parts: to_i64(verified_parts),
            total_parts: to_i64(total_parts),
            preparing_ms,
            sending_ms,
            finishing_ms,
            transfer,
        })
    }

    pub(crate) fn snapshot(&self) -> AppSnapshot {
        AppSnapshot {
            seq: to_i64(self.seq),
            identity: self.identity.clone(),
            link: self.link.clone(),
            contacts: self.contacts.clone(),
            transfers: self.views(),
            albums: self.album_views(),
            metered: self.metered,
        }
    }

    fn album_views(&self) -> Vec<AlbumView> {
        let mut v: Vec<AlbumView> = self.albums.values().cloned().collect();
        v.sort_by(|a, b| a.id.cmp(&b.id));
        v
    }

    fn event(&mut self, kind: AppEventKind) -> AppEvent {
        self.seq += 1;
        AppEvent {
            kind,
            seq: to_i64(self.seq),
            transfer: None,
            transfer_id: None,
            contacts: None,
            username: None,
            link: None,
            identity: None,
            guest_offer: None,
            guest_batch: None,
            album: None,
            album_id: None,
        }
    }

    /// Nobody listens: forget what changed (a new listener starts from a snapshot).
    pub(crate) fn discard_events(&mut self) {
        self.out.clear();
    }

    /// The events that may leave now, and when the next held-back one may.
    pub(crate) fn take_events(&mut self, now: Instant) -> (Vec<AppEvent>, Option<Instant>) {
        let mut events = Vec::new();
        if std::mem::take(&mut self.out.overflowed) {
            events.push(self.event(AppEventKind::Resync));
        }
        if std::mem::take(&mut self.out.identity) {
            let mut ev = self.event(AppEventKind::IdentityChanged);
            ev.identity = Some(self.identity.clone());
            events.push(ev);
        }
        if std::mem::take(&mut self.out.link) {
            let mut ev = self.event(AppEventKind::LinkChanged);
            ev.link = Some(self.link.clone());
            events.push(ev);
        }
        if std::mem::take(&mut self.out.contacts) {
            let mut ev = self.event(AppEventKind::ContactsChanged);
            ev.contacts = Some(self.contacts.clone());
            events.push(ev);
        }
        for id in std::mem::take(&mut self.out.albums_changed) {
            if let Some(view) = self.albums.get(&id).cloned() {
                let mut ev = self.event(AppEventKind::AlbumUpdated);
                ev.album = Some(view);
                events.push(ev);
            }
        }
        for id in std::mem::take(&mut self.out.albums_removed) {
            let mut ev = self.event(AppEventKind::AlbumRemoved);
            ev.album_id = Some(id.to_base64());
            events.push(ev);
        }
        for id in std::mem::take(&mut self.out.removed) {
            let mut ev = self.event(AppEventKind::TransferRemoved);
            ev.transfer_id = Some(id_text(&id));
            events.push(ev);
        }
        let mut next: Option<Instant> = None;
        let dirty = std::mem::take(&mut self.out.dirty);
        self.out.dirty_set.clear();
        for id in dirty {
            let due = self
                .out
                .last_sent
                .get(&id)
                .map(|t| *t + MIN_EMIT_INTERVAL)
                .filter(|due| *due > now);
            if let Some(due) = due {
                // Too soon after the last one: keep the mark, send the latest state later.
                self.out.mark(id);
                next = Some(next.map_or(due, |n| n.min(due)));
                continue;
            }
            let Some(view) = self.view(&id) else {
                continue;
            };
            let mut ev = self.event(AppEventKind::TransferUpdated);
            ev.transfer = Some(view);
            events.push(ev);
            self.out.last_sent.insert(id, now);
        }
        // Forget send times that can no longer hold anything back.
        self.out
            .last_sent
            .retain(|_, t| now.saturating_duration_since(*t) < MIN_EMIT_INTERVAL);
        for n in std::mem::take(&mut self.out.notices) {
            let (kind, user) = match n {
                Notice::ContactOnline(u) => (AppEventKind::ContactOnline, Some(u)),
                Notice::ContactOffline(u) => (AppEventKind::ContactOffline, Some(u)),
                Notice::KeyChanged(u) => (AppEventKind::KeyChanged, Some(u)),
                Notice::IdentityInvalidated => (AppEventKind::IdentityInvalidated, None),
                Notice::GuestWaiting(o) => {
                    let mut ev = self.event(AppEventKind::GuestWaiting);
                    ev.guest_offer = Some(o);
                    events.push(ev);
                    continue;
                }
                Notice::GuestGone(b) => {
                    let mut ev = self.event(AppEventKind::GuestGone);
                    ev.guest_batch = Some(b);
                    events.push(ev);
                    continue;
                }
                Notice::GuestEnded => (AppEventKind::GuestEnded, None),
            };
            let mut ev = self.event(kind);
            ev.username = user;
            if kind == AppEventKind::IdentityInvalidated {
                ev.identity = Some(self.identity.clone());
            }
            events.push(ev);
        }
        (events, next)
    }
}

/// The identity status for a username (or none) and the invalidated flag.
pub(crate) fn identity_status(
    username: Option<String>,
    invalidated: bool,
    account: Option<AccountStatus>,
) -> IdentityStatus {
    match (invalidated, username) {
        (true, _) => IdentityStatus {
            kind: IdentityKind::KeyInvalidated,
            username: None,
            account: AccountStatusKind::Unknown,
            pending_recovery: None,
        },
        (false, Some(u)) => IdentityStatus {
            kind: IdentityKind::Registered,
            username: Some(u),
            account: account_kind(account),
            pending_recovery: None,
        },
        (false, None) => IdentityStatus {
            kind: IdentityKind::Unregistered,
            username: None,
            account: AccountStatusKind::Unknown,
            pending_recovery: None,
        },
    }
}

/// The bridge form of an account status.
pub(crate) fn account_kind(status: Option<AccountStatus>) -> AccountStatusKind {
    match status {
        None | Some(AccountStatus::Unknown) => AccountStatusKind::Unknown,
        Some(AccountStatus::Pending) => AccountStatusKind::Pending,
        Some(AccountStatus::Approved) => AccountStatusKind::Approved,
        Some(AccountStatus::Rejected) => AccountStatusKind::Rejected,
        Some(AccountStatus::Disabled) => AccountStatusKind::Disabled,
    }
}

mod report;

#[cfg(test)]
mod tests;
