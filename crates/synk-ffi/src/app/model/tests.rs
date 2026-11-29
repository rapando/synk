//! Event merging, coalescing, throttling, and state mapping, without an engine.

use synk_core::link::{ContactInfo, ContactsView};
use synk_core::{Direction, FileSummary};
use synk_proto::api::WaitingAdd;

use super::*;

const PEER: DeviceKey = DeviceKey([4; 65]);

fn tid(n: u8) -> TransferId {
    TransferId([n; 16])
}

fn model() -> Model {
    let mut m = Model::new(identity_status(Some("me".into()), false, None));
    m.usernames.insert(PEER, "bob".into());
    m
}

fn added(id: TransferId, direction: Direction, sizes: &[u64]) -> TransferEvent {
    TransferEvent::Added {
        id,
        direction,
        peer: PEER,
        files: sizes
            .iter()
            .enumerate()
            .map(|(i, s)| FileSummary {
                name: format!("f{i}.bin"),
                size: *s,
            })
            .collect(),
        note: Some("hello".into()),
        album: None,
    }
}

fn state(id: TransferId, state: TransferState) -> TransferEvent {
    TransferEvent::State { id, state }
}

fn progress(id: TransferId, done: u64, total: u64) -> TransferEvent {
    TransferEvent::Progress { id, done, total }
}

fn updates(events: &[AppEvent]) -> Vec<&TransferView> {
    events
        .iter()
        .filter(|e| e.kind == AppEventKind::TransferUpdated)
        .filter_map(|e| e.transfer.as_ref())
        .collect()
}

#[test]
fn a_new_send_is_announced_persisted_and_shown_in_ui_words() {
    let mut m = model();
    let t0 = Instant::now();
    let persist = m.apply(added(tid(1), Direction::Outgoing, &[10, 20]), t0, 1000);
    assert_eq!(persist.len(), 1);
    assert_eq!(persist[0].outcome, HistoryOutcome::Active);
    assert_eq!(persist[0].created_at, 1000);
    assert!(
        m.apply(state(tid(1), TransferState::Sending), t0, 1001)
            .is_empty()
    );
    let (events, next) = m.take_events(t0);
    assert_eq!(next, None);
    let v = updates(&events);
    assert_eq!(v.len(), 1, "one event for both changes");
    assert_eq!(v[0].id, id_text(&tid(1)));
    assert_eq!(v[0].peer.as_deref(), Some("bob"));
    assert_eq!(v[0].status.phase, Phase::Sending);
    assert_eq!(v[0].total_bytes, 30);
    assert_eq!(v[0].note.as_deref(), Some("hello"));
    assert!(v[0].live);
    assert!(v[0].files.iter().all(|f| f.phase == Phase::Sending));
}

#[test]
fn progress_is_coalesced_and_throttled_per_transfer() {
    let mut m = model();
    let t0 = Instant::now();
    m.apply(added(tid(1), Direction::Incoming, &[1000]), t0, 0);
    m.apply(added(tid(2), Direction::Incoming, &[1000]), t0, 0);
    let (first, _) = m.take_events(t0);
    assert_eq!(updates(&first).len(), 2);

    // A burst of 100 progress events for one transfer within 50 ms.
    for i in 0..100u64 {
        m.apply(
            progress(tid(1), i * 10, 1000),
            t0 + Duration::from_micros(i * 500),
            1,
        );
    }
    let t1 = t0 + Duration::from_millis(50);
    let (held, next) = m.take_events(t1);
    assert!(updates(&held).is_empty(), "within 100 ms of the last event");
    assert_eq!(next, Some(t0 + MIN_EMIT_INTERVAL));
    // The other transfer is not held back by this one.
    m.apply(progress(tid(2), 5, 1000), t1, 2);
    let t2 = t0 + Duration::from_millis(100);
    let (out, next) = m.take_events(t2);
    let v = updates(&out);
    assert_eq!(v.len(), 2);
    let one = v.iter().find(|t| t.id == id_text(&tid(1))).expect("t1");
    assert_eq!(one.done_bytes, 990, "only the latest progress is sent");
    assert_eq!(next, None);

    // Over one simulated second of continuous progress, at most 10 events per transfer.
    let mut sent = 0;
    for ms in (0..1000u64).step_by(5) {
        let at = t2 + Duration::from_millis(ms);
        m.apply(progress(tid(1), 1000 + ms, 5000), at, 3);
        sent += updates(&m.take_events(at).0).len();
    }
    assert!(sent <= 10, "{sent} events in one second");
    assert!(sent >= 9, "{sent} events: progress still flows");
}

#[test]
fn memory_stays_bounded_without_a_listener() {
    let mut m = model();
    let t0 = Instant::now();
    m.apply(added(tid(1), Direction::Incoming, &[10]), t0, 0);
    for i in 0..10_000u64 {
        m.apply(progress(tid(1), i % 10, 10), t0, 0);
        m.notice(Notice::ContactOnline(format!("user{}", i % 3)));
    }
    assert_eq!(m.out.dirty.len(), 1);
    assert!(
        m.out.notices.len() <= 3,
        "presence notices replace each other"
    );
    m.discard_events();
    assert!(m.out.dirty.is_empty() && m.out.notices.is_empty());
    let (events, _) = m.take_events(t0);
    assert!(events.is_empty());
}

#[test]
fn notice_overflow_becomes_one_resync() {
    let mut m = model();
    for i in 0..(MAX_NOTICES + 5) {
        m.notice(Notice::KeyChanged(format!("user{i}")));
    }
    // Duplicates are dropped.
    let (events, _) = m.take_events(Instant::now());
    assert_eq!(events[0].kind, AppEventKind::Resync);
    assert!(events.len() <= MAX_NOTICES + 1);
    let seqs: Vec<i64> = events.iter().map(|e| e.seq).collect();
    assert!(seqs.windows(2).all(|w| w[0] < w[1]), "seq increases");

    let mut m = model();
    m.notice(Notice::KeyChanged("a".into()));
    m.notice(Notice::KeyChanged("a".into()));
    m.notice(Notice::ContactOnline("b".into()));
    m.notice(Notice::ContactOffline("b".into()));
    let (events, _) = m.take_events(Instant::now());
    let kinds: Vec<_> = events
        .iter()
        .map(|e| (e.kind, e.username.clone()))
        .collect();
    assert_eq!(
        kinds,
        vec![
            (AppEventKind::KeyChanged, Some("a".into())),
            (AppEventKind::ContactOffline, Some("b".into())),
        ]
    );
}

#[test]
fn snapshot_seq_covers_every_event_sent() {
    let mut m = model();
    let t0 = Instant::now();
    m.apply(added(tid(1), Direction::Outgoing, &[1]), t0, 0);
    m.set_link_state(LinkState::Online);
    let (events, _) = m.take_events(t0);
    let max = events.iter().map(|e| e.seq).max().expect("events");
    let snap = m.snapshot();
    assert_eq!(snap.seq, max);
    assert_eq!(snap.link.state, LinkStateKind::Online);
    assert_eq!(snap.transfers.len(), 1);
    // Later changes get higher numbers.
    m.apply(
        state(tid(1), TransferState::Delivered),
        t0 + MIN_EMIT_INTERVAL,
        5,
    );
    let (later, _) = m.take_events(t0 + MIN_EMIT_INTERVAL);
    assert!(later.iter().all(|e| e.seq > snap.seq));
}

#[test]
fn terminal_states_are_persisted_with_file_outcomes() {
    let mut m = model();
    let t0 = Instant::now();
    m.apply(added(tid(1), Direction::Incoming, &[5, 7]), t0, 0);
    m.apply(state(tid(1), TransferState::Receiving), t0, 1);
    let p = m.apply(
        TransferEvent::FileDone {
            id: tid(1),
            file_index: 0,
            path: Some("/save/f0.bin".into()),
        },
        t0,
        2,
    );
    assert_eq!(p[0].files[0].outcome, FileOutcome::Done);
    m.apply(progress(tid(1), 9, 12), t0, 3);
    let v = m.view(&tid(1)).expect("view");
    assert_eq!(v.files[0].phase, Phase::Saved);
    assert_eq!(v.files[0].saved_path.as_deref(), Some("/save/f0.bin"));
    assert_eq!(v.files[0].done_bytes, 5);
    assert_eq!(v.files[1].phase, Phase::Receiving);
    assert_eq!(
        v.files[1].done_bytes, 4,
        "the rest is attributed to the next file"
    );
    let p = m.apply(state(tid(1), TransferState::Saved), t0, 9);
    assert_eq!(p[0].outcome, HistoryOutcome::Saved);
    assert_eq!(p[0].finished_at, Some(9));
    assert!(p[0].files.iter().all(|f| f.outcome == FileOutcome::Done));
    let v = m.view(&tid(1)).expect("view");
    assert_eq!(v.status.phase, Phase::Saved);
    assert!(v.files.iter().all(|f| f.phase == Phase::Saved));
    assert_eq!(v.done_bytes, 12);
}

#[test]
fn engine_states_map_to_spec_words() {
    let t0 = Instant::now();
    let cases = [
        (
            TransferState::Paused(PauseReason::Offline),
            Phase::Paused,
            PauseKind::Offline,
        ),
        (
            TransferState::Paused(PauseReason::User),
            Phase::Paused,
            PauseKind::User,
        ),
        (
            TransferState::Paused(PauseReason::Error(ErrorCode::Paused)),
            Phase::Paused,
            PauseKind::PeerPaused,
        ),
        (
            TransferState::Paused(PauseReason::Error(ErrorCode::StorageFull)),
            Phase::Paused,
            PauseKind::Error,
        ),
        (
            TransferState::Paused(PauseReason::Deferred(DeferReason::LowStorage)),
            Phase::Paused,
            PauseKind::LowStorage,
        ),
        (
            TransferState::Failed(ErrorCode::NotContact),
            Phase::Failed,
            PauseKind::None,
        ),
        (
            TransferState::Cancelled { by_peer: true },
            Phase::Cancelled,
            PauseKind::None,
        ),
        (TransferState::Delivered, Phase::Delivered, PauseKind::None),
    ];
    for (s, phase, pause) in cases {
        let mut m = model();
        m.apply(added(tid(1), Direction::Outgoing, &[1]), t0, 0);
        m.apply(state(tid(1), s), t0, 1);
        let v = m.view(&tid(1)).expect("view");
        assert_eq!((v.status.phase, v.status.pause), (phase, pause), "{s:?}");
        assert!(v.files.iter().all(|f| f.phase == phase), "{s:?}");
    }
    let mut m = model();
    m.apply(added(tid(1), Direction::Outgoing, &[1]), t0, 0);
    m.apply(
        state(tid(1), TransferState::Failed(ErrorCode::BadCertificate)),
        t0,
        1,
    );
    let v = m.view(&tid(1)).expect("view");
    assert!(v.status.key_warning);
    assert_eq!(v.status.error_code.as_deref(), Some("bad_certificate"));
    m.apply(
        state(
            tid(1),
            TransferState::Paused(PauseReason::Error(ErrorCode::StorageFull)),
        ),
        t0,
        1,
    );
    let v = m.view(&tid(1)).expect("view");
    assert_eq!(v.status.error_code.as_deref(), Some("storage_full"));
}

#[test]
fn the_mobile_data_question_shows_only_while_metered() {
    let mut m = model();
    let t0 = Instant::now();
    m.apply(added(tid(1), Direction::Incoming, &[200_000_000]), t0, 0);
    m.apply(
        state(
            tid(1),
            TransferState::Paused(PauseReason::Deferred(DeferReason::WaitingForWifi)),
        ),
        t0,
        1,
    );
    m.set_metered(true);
    let v = m.view(&tid(1)).expect("view");
    assert_eq!(v.status.pause, PauseKind::WaitingForWifi);
    assert!(v.status.needs_decision);
    assert_eq!(m.waiting_for_wifi(), vec![tid(1)]);
    m.set_metered(false);
    assert!(!m.view(&tid(1)).expect("view").status.needs_decision);
    // The sender of such a send only sees that it waits.
    let mut m = model();
    m.set_metered(true);
    m.apply(added(tid(2), Direction::Outgoing, &[1]), t0, 0);
    m.apply(
        state(
            tid(2),
            TransferState::Paused(PauseReason::Deferred(DeferReason::WaitingForWifi)),
        ),
        t0,
        1,
    );
    assert!(!m.view(&tid(2)).expect("view").status.needs_decision);
    assert!(m.waiting_for_wifi().is_empty());
}

#[test]
fn restart_keeps_history_and_marks_lost_sends_interrupted() {
    let t0 = Instant::now();
    let mut before = model();
    let mut records = Vec::new();
    records.extend(before.apply(added(tid(1), Direction::Outgoing, &[3]), t0, 10));
    records.extend(before.apply(added(tid(2), Direction::Incoming, &[4]), t0, 11));
    records.extend(before.apply(added(tid(3), Direction::Outgoing, &[5]), t0, 12));
    let done = before.apply(state(tid(3), TransferState::Delivered), t0, 13);
    records.retain(|r| r.id != tid(3));
    records.extend(done);

    let mut m = model();
    m.load_history(records);
    // Before the engine runs, unfinished sends wait.
    let v = m.view(&tid(1)).expect("view");
    assert_eq!(
        (v.status.phase, v.status.pause),
        (Phase::Paused, PauseKind::Offline)
    );
    assert!(!v.live);
    // The engine announces only tid(1).
    let persist = m.engine_started(
        vec![
            added(tid(1), Direction::Outgoing, &[3]),
            state(tid(1), TransferState::Paused(PauseReason::Offline)),
        ],
        t0,
        20,
    );
    let ids: Vec<TransferId> = persist.iter().map(|r| r.id).collect();
    assert!(ids.contains(&tid(2)));
    let one = m.view(&tid(1)).expect("view");
    assert!(one.live);
    assert_eq!(one.created_at, 10, "the first appearance is kept");
    let two = m.view(&tid(2)).expect("view");
    assert_eq!(two.status.phase, Phase::Failed);
    assert_eq!(two.status.error_code.as_deref(), Some("interrupted"));
    let three = m.view(&tid(3)).expect("view");
    assert_eq!(three.status.phase, Phase::Delivered);
    assert_eq!(three.finished_at, Some(13));
    // Oldest first.
    let order: Vec<String> = m.views().into_iter().map(|v| v.id).collect();
    assert_eq!(
        order,
        vec![id_text(&tid(1)), id_text(&tid(2)), id_text(&tid(3))]
    );

    // An engine stop makes running sends wait again.
    m.engine_stopped();
    assert!(!m.view(&tid(1)).expect("view").live);
}

#[test]
fn only_finished_sends_can_be_deleted() {
    let t0 = Instant::now();
    let mut m = model();
    m.apply(added(tid(1), Direction::Outgoing, &[1]), t0, 0);
    m.apply(added(tid(2), Direction::Outgoing, &[1]), t0, 0);
    m.apply(
        state(tid(2), TransferState::Cancelled { by_peer: false }),
        t0,
        1,
    );
    let _ = m.take_events(t0);
    assert_eq!(m.delete(&[tid(1), tid(2), tid(9)]), vec![tid(2)]);
    assert!(m.has(&tid(1)) && !m.has(&tid(2)));
    let (events, _) = m.take_events(t0 + MIN_EMIT_INTERVAL);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].kind, AppEventKind::TransferRemoved);
    assert_eq!(events[0].transfer_id, Some(id_text(&tid(2))));
}

#[test]
fn send_again_needs_the_sources() {
    let t0 = Instant::now();
    let mut m = model();
    // Sources may be recorded before or after the engine's `Added`.
    m.set_sources(tid(1), vec!["/a".into()]);
    m.apply(added(tid(1), Direction::Outgoing, &[1]), t0, 0);
    m.apply(added(tid(2), Direction::Outgoing, &[1]), t0, 0);
    let p = m.set_sources(tid(2), vec!["/b".into()]);
    assert_eq!(p[0].files[0].source_path, Some("/b".into()));
    m.apply(
        state(tid(1), TransferState::Failed(ErrorCode::SourceChanged)),
        t0,
        1,
    );
    assert!(m.view(&tid(1)).expect("view").can_send_again);
    assert_eq!(
        m.send_again(&tid(1)),
        Some((
            "bob".into(),
            vec!["/a".into()],
            // The path's own name is "a", the offered one "f0.bin".
            vec![Some("f0.bin".into())],
            Some("hello".into())
        ))
    );
    assert!(
        !m.view(&tid(2)).expect("view").can_send_again,
        "still running"
    );
    assert_eq!(m.send_again(&tid(2)), None);
}

#[test]
fn contacts_and_transfer_peers_follow_the_link() {
    let t0 = Instant::now();
    let mut m = Model::new(identity_status(None, false, None));
    m.apply(added(tid(1), Direction::Incoming, &[1]), t0, 0);
    assert_eq!(m.view(&tid(1)).expect("view").peer, None);
    let _ = m.take_events(t0);
    let signer = synk_core::SoftwareDeviceSigner::generate().expect("signer");
    let cert = synk_core::LocalIdentity::certify(
        &signer,
        synk_core::TransportSecret::generate().expect("t"),
        &synk_core::HoldSecret::generate().expect("h"),
        1,
        1,
    )
    .expect("cert")
    .cert()
    .clone();
    let view = ContactsView {
        contacts: vec![ContactInfo {
            username: Username::parse("bob").expect("name"),
            device_key: PEER,
            cert,
            since: 7,
            online: true,
            status: ContactStatus::Connected,
            mine: true,
        }],
        waiting: vec![WaitingAdd {
            username: Username::parse("carol").expect("name"),
            since: 8,
        }],
    };
    let persist = m.set_contacts(&view);
    assert_eq!(persist.len(), 1, "the peer's name is recorded");
    assert_eq!(m.view(&tid(1)).expect("view").peer.as_deref(), Some("bob"));
    let c = &m.contacts().contacts[0];
    assert!(c.online && c.is_mine);
    assert_eq!(c.since, 7000);
    assert_eq!(m.contacts().waiting[0].username, "carol");
    let (events, _) = m.take_events(t0 + MIN_EMIT_INTERVAL);
    let kinds: Vec<AppEventKind> = events.iter().map(|e| e.kind).collect();
    assert_eq!(
        kinds,
        vec![AppEventKind::ContactsChanged, AppEventKind::TransferUpdated]
    );
    // The same list again changes nothing.
    assert!(m.set_contacts(&view).is_empty());
    assert!(m.take_events(t0 + MIN_EMIT_INTERVAL * 3).0.is_empty());
}

#[test]
fn details_report_speed_parts_and_compression() {
    let t0 = Instant::now();
    let mut m = model();
    let size = 4 * LEAF_BYTES + 1;
    m.apply(added(tid(1), Direction::Incoming, &[size]), t0, 0);
    m.apply(state(tid(1), TransferState::Receiving), t0, 0);
    m.apply(progress(tid(1), 0, size), t0, 0);
    m.apply(
        progress(tid(1), LEAF_BYTES * 2, size),
        t0 + Duration::from_secs(1),
        1,
    );
    m.apply(
        TransferEvent::Compression {
            id: tid(1),
            raw_bytes: 1000,
            wire_bytes: 400,
        },
        t0,
        1,
    );
    m.apply(
        TransferEvent::Route {
            id: tid(1),
            route: Route::Relayed,
        },
        t0,
        5,
    );
    let d = m.details(&tid(1)).expect("details");
    #[allow(clippy::cast_precision_loss)]
    let expected = (LEAF_BYTES * 2) as f64;
    assert_eq!(d.speed_bytes_per_sec, Some(expected));
    assert_eq!(d.eta_secs, None, "no time left in the first seconds");
    assert_eq!((d.verified_parts, d.total_parts), (2, 5));
    assert_eq!(d.compression_saved_bytes, Some(600));
    assert_eq!((d.route, d.route_since), (RouteKind::Relayed, Some(5)));
    // No speed once paused.
    m.apply(
        state(tid(1), TransferState::Paused(PauseReason::Offline)),
        t0,
        6,
    );
    let d = m.details(&tid(1)).expect("details");
    assert_eq!((d.speed_bytes_per_sec, d.eta_secs), (None, None));
}

/// Feeds an incoming send of `total` bytes: one progress event per 500 ms from `t`
/// (seconds after `t0`), at `rate(i)` bytes/s for sample `i`; returns the bytes done
/// and the ETA after each sample.
fn feed(
    m: &mut Model,
    t0: Instant,
    from_ms: u64,
    done: &mut u64,
    total: u64,
    samples: usize,
    rate: impl Fn(usize) -> u64,
) -> Vec<Option<i64>> {
    let mut out = Vec::new();
    for i in 0..samples {
        *done = (*done + rate(i) / 2).min(total);
        let ms = from_ms + 500 * (i as u64 + 1);
        m.apply(
            progress(tid(1), *done, total),
            t0 + Duration::from_millis(ms),
            i64::try_from(ms).unwrap_or(i64::MAX),
        );
        out.push(m.details(&tid(1)).expect("details").eta_secs);
    }
    out
}

const MB: u64 = 1_000_000;

#[test]
fn time_left_is_hidden_at_first() {
    let t0 = Instant::now();
    let mut m = model();
    let total = 1000 * MB;
    m.apply(added(tid(1), Direction::Incoming, &[total]), t0, 0);
    m.apply(state(tid(1), TransferState::Receiving), t0, 0);
    m.apply(progress(tid(1), 0, total), t0, 0);
    let mut done = 0;
    // 4.5 s of samples: still hidden.
    let etas = feed(&mut m, t0, 0, &mut done, total, 9, |_| 10 * MB);
    assert!(etas.iter().all(Option::is_none), "{etas:?}");
    // From 5 s on it is shown: ~995 MB left at 10 MB/s.
    let etas = feed(&mut m, t0, 4500, &mut done, total, 2, |_| 10 * MB);
    let eta = etas[1].expect("shown after 5 s");
    assert!((90..=110).contains(&eta), "{eta}");
}

#[test]
fn time_left_needs_some_bytes_moved() {
    let t0 = Instant::now();
    let mut m = model();
    let total = 1000 * MB;
    m.apply(added(tid(1), Direction::Incoming, &[total]), t0, 0);
    m.apply(state(tid(1), TransferState::Receiving), t0, 0);
    m.apply(progress(tid(1), 0, total), t0, 0);
    let mut done = 0;
    // 10 s at a trickle: fewer than ETA_MIN_BYTES moved.
    let etas = feed(&mut m, t0, 0, &mut done, total, 20, |_| 1000);
    assert!(done < ETA_MIN_BYTES);
    assert!(etas.iter().all(Option::is_none), "{etas:?}");
}

#[test]
fn time_left_is_stable_under_a_noisy_rate() {
    let t0 = Instant::now();
    let mut m = model();
    let total = 2000 * MB;
    m.apply(added(tid(1), Direction::Incoming, &[total]), t0, 0);
    m.apply(state(tid(1), TransferState::Receiving), t0, 0);
    m.apply(progress(tid(1), 0, total), t0, 0);
    let mut done = 0;
    // Alternating 4 and 16 MB/s (average 10 MB/s) for 30 s.
    let noisy = |i: usize| if i.is_multiple_of(2) { 4 * MB } else { 16 * MB };
    let etas = feed(&mut m, t0, 0, &mut done, total, 60, noisy);
    let shown: Vec<i64> = etas.iter().skip(20).map(|e| e.expect("shown")).collect();
    for w in shown.windows(2) {
        // One sample (500 ms) later the estimate moves by well under the 4x swing of
        // the instantaneous rate.
        let (a, b) = (w[0] as f64, w[1] as f64);
        assert!((a - b).abs() / a < 0.25, "{a} -> {b} in {shown:?}");
    }
    // And it is near the truth: bytes left at the 10 MB/s average.
    let truth = (total - done) / (10 * MB);
    let last = *shown.last().expect("some") as u64;
    assert!(last.abs_diff(truth) * 4 <= truth, "{last} vs {truth}");
}

#[test]
fn time_left_recovers_after_a_pause_and_a_stall() {
    let t0 = Instant::now();
    let mut m = model();
    let total = 2000 * MB;
    m.apply(added(tid(1), Direction::Incoming, &[total]), t0, 0);
    m.apply(state(tid(1), TransferState::Receiving), t0, 0);
    m.apply(progress(tid(1), 0, total), t0, 0);
    let mut done = 0;
    feed(&mut m, t0, 0, &mut done, total, 20, |_| 10 * MB);
    // Paused: hidden, and hidden again for the first seconds after resuming.
    m.apply(
        state(tid(1), TransferState::Paused(PauseReason::Offline)),
        t0 + Duration::from_secs(10),
        10_000,
    );
    assert_eq!(m.details(&tid(1)).expect("details").eta_secs, None);
    m.apply(
        state(tid(1), TransferState::Receiving),
        t0 + Duration::from_secs(60),
        60_000,
    );
    m.apply(
        progress(tid(1), done, total),
        t0 + Duration::from_secs(60),
        60_000,
    );
    // Resumed at 20 MB/s: the old 10 MB/s does not linger.
    let etas = feed(&mut m, t0, 60_000, &mut done, total, 20, |_| 20 * MB);
    assert!(etas[..9].iter().all(Option::is_none), "{etas:?}");
    let eta = etas[19].expect("shown") as u64;
    let truth = (total - done) / (20 * MB);
    assert!(eta.abs_diff(truth) * 5 <= truth, "{eta} vs {truth}");
    // A stall without a pause (no bytes for 5 s) then 20 MB/s again: the estimate
    // comes back near the truth within a few seconds.
    let at = 70_000;
    let etas = feed(&mut m, t0, at, &mut done, total, 10, |_| 0);
    assert!(etas.iter().all(|e| e.is_none_or(|s| s >= 0)), "{etas:?}");
    let etas = feed(&mut m, t0, at + 5000, &mut done, total, 16, |_| 20 * MB);
    let eta = etas[15].expect("shown") as u64;
    let truth = (total - done) / (20 * MB);
    assert!(eta.abs_diff(truth) * 2 <= truth, "{eta} vs {truth}");
}

#[test]
fn a_route_change_restarts_the_average() {
    let t0 = Instant::now();
    let mut m = model();
    let total = 4000 * MB;
    m.apply(added(tid(1), Direction::Incoming, &[total]), t0, 0);
    m.apply(state(tid(1), TransferState::Receiving), t0, 0);
    let route = |r| TransferEvent::Route {
        id: tid(1),
        route: r,
    };
    m.apply(route(Route::Direct), t0, 0);
    m.apply(progress(tid(1), 0, total), t0, 0);
    let mut done = 0;
    // 60 s Direct at 50 MB/s, then Relayed at 2 MB/s.
    feed(&mut m, t0, 0, &mut done, total, 120, |_| 50 * MB);
    m.apply(route(Route::Relayed), t0 + Duration::from_secs(60), 60_000);
    let etas = feed(&mut m, t0, 60_000, &mut done, total, 20, |_| 2 * MB);
    assert!(etas.iter().all(|e| e.is_some_and(|s| s >= 0)), "{etas:?}");
    // 10 s later the estimate follows the relayed rate, not the 60 s Direct average.
    let eta = etas[19].expect("shown") as u64;
    let truth = (total - done) / (2 * MB);
    assert!(eta.abs_diff(truth) * 2 <= truth, "{eta} vs {truth}");
    let d = m.details(&tid(1)).expect("details");
    assert_eq!(d.route, RouteKind::Relayed, "shown beside the estimate");
}

#[test]
fn eta_from_is_never_negative_or_nan() {
    assert_eq!(eta_from(0, 0.0), Some(0));
    assert_eq!(eta_from(0, f64::NAN), Some(0));
    assert_eq!(eta_from(100, 0.0), None);
    assert_eq!(eta_from(100, -5.0), None);
    assert_eq!(eta_from(100, f64::NAN), None);
    assert_eq!(eta_from(100, f64::INFINITY), None);
    assert_eq!(eta_from(u64::MAX, 1e-9), None, "beyond a week is not shown");
    assert_eq!(eta_from(100, f64::MIN_POSITIVE), None);
    assert_eq!(eta_from(100, 50.0), Some(2));
    assert_eq!(eta_from(101, 50.0), Some(3));
}

#[test]
fn stage_durations_come_from_existing_events() {
    let t0 = Instant::now();
    let mut m = model();
    let size = 8 * LEAF_BYTES;
    m.apply(added(tid(1), Direction::Outgoing, &[size]), t0, 1_000);
    m.apply(state(tid(1), TransferState::Sending), t0, 1_000);
    let d = m.details(&tid(1)).expect("details");
    assert_eq!(
        (d.preparing_ms, d.sending_ms, d.finishing_ms),
        (None, None, None)
    );
    m.apply(progress(tid(1), 0, size), t0, 3_000);
    m.apply(progress(tid(1), LEAF_BYTES, size), t0, 4_000);
    let d = m.details(&tid(1)).expect("details");
    assert_eq!((d.preparing_ms, d.sending_ms), (Some(3_000), None));
    m.apply(progress(tid(1), size, size), t0, 9_000);
    m.apply(state(tid(1), TransferState::Delivered), t0, 9_500);
    let d = m.details(&tid(1)).expect("details");
    assert_eq!(
        (d.preparing_ms, d.sending_ms, d.finishing_ms),
        (Some(3_000), Some(5_000), Some(500))
    );
}

#[test]
fn link_and_identity_changes_are_sent_once() {
    let mut m = model();
    m.set_link_state(LinkState::Online);
    m.set_link_state(LinkState::Online);
    m.set_relay(&RelayState::Refused("not a registered device".into()));
    m.set_identity(identity_status(None, true, None));
    let (events, _) = m.take_events(Instant::now());
    let kinds: Vec<AppEventKind> = events.iter().map(|e| e.kind).collect();
    assert_eq!(
        kinds,
        vec![AppEventKind::IdentityChanged, AppEventKind::LinkChanged]
    );
    let link = events[1].link.as_ref().expect("link");
    assert_eq!(link.relay, RelayStateKind::Refused);
    assert_eq!(
        link.relay_detail.as_deref(),
        Some("not a registered device")
    );
    assert_eq!(
        events[0].identity.as_ref().map(|i| i.kind),
        Some(IdentityKind::KeyInvalidated)
    );
}

#[test]
fn the_held_route_maps_to_held_and_expired() {
    let t0 = Instant::now();
    let mut m = model();
    m.apply(added(tid(1), Direction::Outgoing, &[10]), t0, 0);
    m.set_sources(tid(1), vec!["/a".into()]);
    m.apply(
        TransferEvent::Route {
            id: tid(1),
            route: Route::Held,
        },
        t0,
        1,
    );
    m.apply(
        TransferEvent::HoldProgress {
            id: tid(1),
            done: 4,
            total: 10,
        },
        t0,
        1,
    );
    let expires = now_ms() / 1000 + 5 * 3600 - 10;
    let p = m.apply(
        state(
            tid(1),
            TransferState::Held {
                expires_at: expires,
            },
        ),
        t0,
        2,
    );
    assert!(p.is_empty(), "held is not final");
    let v = m.view(&tid(1)).expect("view");
    assert_eq!(v.status.phase, Phase::Held);
    assert_eq!(v.status.held_hours_left, Some(5));
    assert_eq!(v.route, RouteKind::Held);
    assert_eq!(v.files[0].phase, Phase::Held);
    assert_eq!(v.files[0].held_hours_left, Some(5));
    let d = m.details(&tid(1)).expect("details");
    assert_eq!((d.hold_done_bytes, d.hold_total_bytes), (Some(4), Some(10)));
    assert_eq!(d.held_expires_at, Some(expires * 1000));

    let p = m.apply(state(tid(1), TransferState::Expired), t0, 3);
    assert_eq!(p[0].outcome, HistoryOutcome::Expired);
    let v = m.view(&tid(1)).expect("view");
    assert_eq!(v.status.phase, Phase::Expired);
    assert!(v.can_send_again, "Expired offers Send again");
    assert!(
        m.details(&tid(1))
            .expect("details")
            .held_expires_at
            .is_none()
    );

    // A quota refusal is a plain failure with its own code.
    m.apply(added(tid(2), Direction::Outgoing, &[1]), t0, 0);
    m.apply(
        state(tid(2), TransferState::Failed(ErrorCode::QuotaExceeded)),
        t0,
        1,
    );
    let v = m.view(&tid(2)).expect("view");
    assert_eq!(v.status.error_code.as_deref(), Some("quota_exceeded"));
    assert!(!v.status.key_warning);
}

#[test]
fn held_hours_count_down_and_failures_carry_text() {
    let t0 = Instant::now();
    let mut m = model();
    m.apply(added(tid(1), Direction::Outgoing, &[10]), t0, 0);
    let start = 1_000_000;
    let expires = start + 3 * 3600;
    m.apply(
        state(
            tid(1),
            TransferState::Held {
                expires_at: expires,
            },
        ),
        t0,
        start * 1000,
    );
    let _ = m.take_events(t0);
    // Same hour: nothing to send.
    m.refresh_held(start + 60);
    assert!(updates(&m.take_events(t0 + MIN_EMIT_INTERVAL).0).is_empty());
    // One hour later the UI gets the transfer again.
    m.refresh_held(start + 3600);
    assert_eq!(
        updates(&m.take_events(t0 + MIN_EMIT_INTERVAL * 2).0).len(),
        1
    );
    // A send that is not held is never re-marked.
    m.apply(state(tid(1), TransferState::Sending), t0, start * 1000);
    let _ = m.take_events(t0 + MIN_EMIT_INTERVAL * 3);
    m.refresh_held(start + 7200);
    assert!(updates(&m.take_events(t0 + MIN_EMIT_INTERVAL * 4).0).is_empty());

    // Quota refusal: Failed, with the limits in the text, on the send and its files.
    m.apply(added(tid(2), Direction::Outgoing, &[1, 2]), t0, 0);
    m.apply(
        state(tid(2), TransferState::Failed(ErrorCode::QuotaExceeded)),
        t0,
        1,
    );
    let v = m.view(&tid(2)).expect("view");
    assert_eq!(v.status.phase, Phase::Failed);
    let text = v.status.error_message.clone().expect("text");
    assert!(
        text.contains("5 GB per file") && text.contains("20 GB"),
        "{text}"
    );
    assert_eq!(v.files[1].error_message.as_deref(), Some(text.as_str()));
    // A paused send has no error text unless an error paused it.
    m.apply(added(tid(3), Direction::Incoming, &[1]), t0, 0);
    m.apply(
        state(tid(3), TransferState::Paused(PauseReason::Offline)),
        t0,
        1,
    );
    assert!(
        m.view(&tid(3))
            .expect("view")
            .status
            .error_message
            .is_none()
    );
}

#[test]
fn account_status_is_part_of_the_identity_and_its_changes_are_sent() {
    let me = |a| identity_status(Some("me".into()), false, a);
    assert_eq!(me(None).account, AccountStatusKind::Unknown);
    assert_eq!(
        me(Some(AccountStatus::Pending)).account,
        AccountStatusKind::Pending
    );
    assert_eq!(
        me(Some(AccountStatus::Approved)).account,
        AccountStatusKind::Approved
    );
    assert_eq!(
        me(Some(AccountStatus::Rejected)).account,
        AccountStatusKind::Rejected
    );
    assert_eq!(
        me(Some(AccountStatus::Disabled)).account,
        AccountStatusKind::Disabled
    );
    assert_eq!(
        me(Some(AccountStatus::Unknown)).account,
        AccountStatusKind::Unknown
    );
    // Not registered, or a key that is gone: no account to speak of.
    assert_eq!(
        identity_status(None, false, Some(AccountStatus::Approved)).account,
        AccountStatusKind::Unknown
    );
    assert_eq!(
        identity_status(Some("me".into()), true, Some(AccountStatus::Approved)).account,
        AccountStatusKind::Unknown
    );

    let mut m = Model::new(me(Some(AccountStatus::Pending)));
    m.set_identity(me(Some(AccountStatus::Pending)));
    let (events, _) = m.take_events(Instant::now());
    assert!(events.is_empty(), "no change, no event");
    m.set_identity(me(Some(AccountStatus::Approved)));
    let (events, _) = m.take_events(Instant::now());
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].kind, AppEventKind::IdentityChanged);
    assert_eq!(
        events[0].identity.as_ref().map(|i| i.account),
        Some(AccountStatusKind::Approved)
    );
    assert_eq!(m.snapshot().identity.account, AccountStatusKind::Approved);
}

#[test]
fn send_again_keeps_the_chosen_name() {
    let t0 = Instant::now();
    let mut m = model();
    m.set_sources(tid(1), vec!["/x/IMG_1.jpg".into(), "/x/b.txt".into()]);
    m.apply(
        TransferEvent::Added {
            id: tid(1),
            direction: Direction::Outgoing,
            peer: PEER,
            files: vec![
                FileSummary {
                    name: "Holiday.jpg".into(),
                    size: 1,
                },
                FileSummary {
                    name: "b.txt".into(),
                    size: 1,
                },
            ],
            note: None,
            album: None,
        },
        t0,
        0,
    );
    m.apply(
        state(tid(1), TransferState::Failed(ErrorCode::SourceChanged)),
        t0,
        1,
    );
    let (_, paths, names, _) = m.send_again(&tid(1)).expect("again");
    assert_eq!(paths.len(), 2);
    // The renamed file keeps its name; the other is offered under its own.
    assert_eq!(names, vec![Some("Holiday.jpg".to_string()), None]);
}

// ---- transfer reports (PROTOCOL §8.2) ----

mod reports {
    use synk_core::report::file_transfer_id;
    use synk_proto::api::{ReportDirection, ReportOutcome, ReportRoute};

    use super::*;

    fn run(m: &mut Model, id: TransferId, dir: Direction, sizes: &[u64], t0: Instant) {
        m.apply(added(id, dir, sizes), t0, 1_000_000);
        let st = if dir == Direction::Outgoing {
            TransferState::Sending
        } else {
            TransferState::Receiving
        };
        m.apply(state(id, st), t0, 1_000_000);
    }

    fn done(id: TransferId, i: u32) -> TransferEvent {
        TransferEvent::FileDone {
            id,
            file_index: i,
            path: None,
        }
    }

    #[test]
    fn a_delivered_send_gives_one_report_per_file_with_the_stable_ids() {
        let mut m = model();
        let t0 = Instant::now();
        let id = tid(1);
        run(&mut m, id, Direction::Outgoing, &[1000, 3000], t0);
        m.apply(
            TransferEvent::Route {
                id,
                route: Route::Relayed,
            },
            t0,
            1_000_100,
        );
        m.apply(progress(id, 1, 4000), t0, 1_001_000);
        m.apply(progress(id, 4000, 4000), t0, 1_005_000);
        m.apply(done(id, 0), t0, 1_005_000);
        m.apply(done(id, 1), t0, 1_005_000);
        assert!(
            m.take_reports().is_empty(),
            "nothing before a terminal state"
        );
        m.apply(state(id, TransferState::Delivered), t0, 1_006_000);
        let r = m.take_reports();
        assert_eq!(r.len(), 2);
        assert_eq!(r[0].transfer_id, file_transfer_id(&id, 0));
        assert_eq!(r[1].transfer_id, file_transfer_id(&id, 1));
        assert_ne!(r[0].transfer_id, r[1].transfer_id);
        for x in &r {
            assert_eq!(x.direction, ReportDirection::Sent);
            assert_eq!(x.outcome, ReportOutcome::Delivered);
            assert_eq!(x.route, ReportRoute::Relayed);
            assert_eq!(
                x.peer.as_ref().map(|p| p.to_string()).as_deref(),
                Some("bob")
            );
            assert_eq!(x.started_at, 1000);
            assert_eq!(x.finished_at, 1006);
        }
        assert_eq!((r[0].file_name.as_str(), r[0].size_bytes), ("f0.bin", 1000));
        // Moving time 1.001 s .. 1.005 s is 4000 ms; a file gets its share by size.
        assert_eq!(r[0].duration_ms, 1000);
        assert_eq!(r[1].duration_ms, 3000);
        assert_eq!(r[0].avg_bytes_per_sec, Some(1000));
        assert_eq!(r[1].avg_bytes_per_sec, Some(1000));
        assert!(m.take_reports().is_empty(), "taken once");
    }

    #[test]
    fn sender_and_receiver_derive_the_same_ids_and_report_their_own_side() {
        let (mut s, mut r) = (model(), model());
        let t0 = Instant::now();
        let id = tid(2);
        run(&mut s, id, Direction::Outgoing, &[5, 6], t0);
        run(&mut r, id, Direction::Incoming, &[5, 6], t0);
        for m in [&mut s, &mut r] {
            m.apply(done(id, 0), t0, 1_002_000);
            m.apply(done(id, 1), t0, 1_002_000);
        }
        s.apply(state(id, TransferState::Delivered), t0, 1_003_000);
        r.apply(state(id, TransferState::Saved), t0, 1_003_000);
        let (a, b) = (s.take_reports(), r.take_reports());
        assert_eq!(a.len(), 2);
        assert_eq!(
            a.iter().map(|x| x.transfer_id).collect::<Vec<_>>(),
            b.iter().map(|x| x.transfer_id).collect::<Vec<_>>()
        );
        assert!(a.iter().all(|x| x.direction == ReportDirection::Sent));
        assert!(b.iter().all(|x| x.direction == ReportDirection::Received));
        assert!(b.iter().all(|x| x.outcome == ReportOutcome::Saved));
        assert!(b.iter().all(|x| x.peer.is_some()));
    }

    #[test]
    fn a_failed_file_and_the_rest_are_reported_each_with_its_own_outcome() {
        let mut m = model();
        let t0 = Instant::now();
        let id = tid(3);
        run(&mut m, id, Direction::Incoming, &[10, 20, 30], t0);
        m.apply(done(id, 0), t0, 1_001_000);
        m.apply(
            TransferEvent::FileFailed {
                id,
                file_index: 1,
                code: ErrorCode::SourceChanged,
            },
            t0,
            1_001_000,
        );
        m.apply(
            state(id, TransferState::Failed(ErrorCode::VerificationFailed)),
            t0,
            1_002_000,
        );
        let r = m.take_reports();
        let o: Vec<_> = r.iter().map(|x| x.outcome).collect();
        assert_eq!(
            o,
            vec![
                ReportOutcome::Saved,
                ReportOutcome::Failed,
                ReportOutcome::Failed
            ]
        );
        assert!(r[1].avg_bytes_per_sec.is_none());
    }

    #[test]
    fn cancelled_before_start_is_not_reported_but_after_start_it_is() {
        let t0 = Instant::now();
        let mut m = model();
        m.apply(added(tid(4), Direction::Outgoing, &[10]), t0, 1_000_000);
        m.apply(
            state(tid(4), TransferState::Cancelled { by_peer: false }),
            t0,
            1_000_500,
        );
        assert!(m.take_reports().is_empty());

        run(&mut m, tid(5), Direction::Outgoing, &[10], t0);
        m.apply(progress(tid(5), 3, 10), t0, 1_000_800);
        m.apply(
            state(tid(5), TransferState::Cancelled { by_peer: true }),
            t0,
            1_001_000,
        );
        let r = m.take_reports();
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].outcome, ReportOutcome::Cancelled);
    }

    #[test]
    fn expired_held_sends_report_expired_on_the_held_route_and_zero_duration_has_no_speed() {
        let t0 = Instant::now();
        let mut m = model();
        run(&mut m, tid(6), Direction::Outgoing, &[10], t0);
        m.apply(
            TransferEvent::Route {
                id: tid(6),
                route: Route::Held,
            },
            t0,
            1_000_000,
        );
        m.apply(state(tid(6), TransferState::Expired), t0, 1_000_000);
        let r = m.take_reports();
        assert_eq!(r[0].outcome, ReportOutcome::Expired);
        assert_eq!(r[0].route, ReportRoute::Held);
        assert_eq!(r[0].duration_ms, 0);
        assert!(r[0].avg_bytes_per_sec.is_none());

        // Delivered in no time at all: no speed either.
        run(&mut m, tid(7), Direction::Outgoing, &[10], t0);
        m.apply(done(tid(7), 0), t0, 1_000_000);
        m.apply(state(tid(7), TransferState::Delivered), t0, 1_000_000);
        let r = m.take_reports();
        assert_eq!(r[0].outcome, ReportOutcome::Delivered);
        assert!(r[0].avg_bytes_per_sec.is_none());
    }

    #[test]
    fn a_repeated_terminal_state_is_reported_once_and_names_are_cleaned() {
        let t0 = Instant::now();
        let mut m = model();
        let id = tid(8);
        m.apply(
            TransferEvent::Added {
                id,
                direction: Direction::Outgoing,
                peer: PEER,
                files: vec![
                    FileSummary {
                        name: "a\u{7}b\n.txt".into(),
                        size: 1,
                    },
                    FileSummary {
                        name: "\u{1}".into(),
                        size: 1,
                    },
                ],
                note: None,
                album: None,
            },
            t0,
            1_000_000,
        );
        m.apply(state(id, TransferState::Sending), t0, 1_000_000);
        m.apply(state(id, TransferState::Delivered), t0, 1_001_000);
        m.apply(state(id, TransferState::Delivered), t0, 1_002_000);
        let r = m.take_reports();
        assert_eq!(r.len(), 1, "a name with nothing left is not reported");
        assert_eq!(r[0].file_name, "ab.txt");
        assert_eq!(r[0].transfer_id, file_transfer_id(&id, 0));
        assert_eq!(
            r[0].peer.as_ref().map(|p| p.to_string()).as_deref(),
            Some("bob")
        );
    }
}
