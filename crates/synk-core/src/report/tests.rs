//! Outbox behaviour with a recording sink and an explicit clock: no network.

use std::collections::VecDeque;
use std::io;
use std::sync::{Arc, Mutex};

use synk_proto::api::{ReportDirection, ReportOutcome, ReportRoute};

use super::*;

const NOW: i64 = 1_800_000_000;

#[derive(Clone, Default)]
struct Recorder {
    sent: Arc<Mutex<Vec<TransferReportRequest>>>,
    script: Arc<Mutex<VecDeque<Result<(), ReportFailure>>>>,
}

impl Recorder {
    fn script(&self, answers: impl IntoIterator<Item = Result<(), ReportFailure>>) {
        lock(&self.script).extend(answers);
    }

    fn ids(&self) -> Vec<TransferId> {
        lock(&self.sent).iter().map(|r| r.transfer_id).collect()
    }
}

impl ReportSink for Recorder {
    async fn send(&self, report: &TransferReportRequest) -> Result<(), ReportFailure> {
        lock(&self.sent).push(report.clone());
        lock(&self.script).pop_front().unwrap_or(Ok(()))
    }
}

fn dir(tag: &str) -> PathBuf {
    let n = u64::from_be_bytes(crate::identity::random_bytes().expect("rng"));
    std::env::temp_dir().join(format!("synk-report-{tag}-{n:016x}"))
}

fn tid(n: u16) -> TransferId {
    let mut b = [0u8; 16];
    b[..2].copy_from_slice(&n.to_be_bytes());
    TransferId(b)
}

fn report(n: u16) -> TransferReportRequest {
    TransferReportRequest {
        transfer_id: tid(n),
        direction: ReportDirection::Sent,
        peer: None,
        file_name: "secret-name.pdf".into(),
        size_bytes: 10,
        route: ReportRoute::Direct,
        started_at: NOW,
        finished_at: NOW + 1,
        duration_ms: 1000,
        avg_bytes_per_sec: Some(10),
        outcome: ReportOutcome::Delivered,
    }
}

fn open(d: &Path, sink: &Recorder) -> ReportQueue<Recorder> {
    ReportQueue::open(d, sink.clone()).expect("open")
}

const TRANSIENT: Result<(), ReportFailure> = Err(ReportFailure::Transient {
    retry_after_secs: None,
});

#[test]
fn file_ids_are_stable_distinct_and_pinned() {
    let t = TransferId([7; 16]);
    assert_eq!(file_transfer_id(&t, 0), file_transfer_id(&t, 0));
    assert_ne!(file_transfer_id(&t, 0), file_transfer_id(&t, 1));
    assert_ne!(
        file_transfer_id(&t, 0),
        file_transfer_id(&TransferId([8; 16]), 0)
    );
    assert_ne!(file_transfer_id(&t, 0), t);
    // Pinned: PROTOCOL §8.2 documents this derivation; changing it breaks pairing
    // between versions.
    assert_eq!(
        hex(&file_transfer_id(&TransferId([0; 16]), 0)),
        PINNED_ZERO_ZERO
    );
}

const PINNED_ZERO_ZERO: &str = "2b309675064a9ceacf9f4b65d00b2fd3";

#[tokio::test]
async fn a_report_is_sent_once_and_leaves_the_outbox() {
    let d = dir("once");
    let rec = Recorder::default();
    let q = open(&d, &rec);
    q.enqueue(vec![report(1)]);
    let s = q.step(NOW).await;
    assert!(s.attempted);
    assert_eq!(s.next_due, None);
    assert_eq!(rec.ids(), vec![tid(1)]);
    assert_eq!(q.pending(), 0);
    assert!(!q.step(NOW + 1).await.attempted);
    let _ = std::fs::remove_dir_all(&d);
}

#[tokio::test]
async fn the_outbox_survives_a_restart_and_is_sent_later() {
    let d = dir("restart");
    let rec = Recorder::default();
    rec.script([TRANSIENT]);
    {
        let q = open(&d, &rec);
        q.enqueue(vec![report(1), report(2)]);
        let s = q.step(NOW).await;
        assert!(s.attempted);
        assert_eq!(q.outbox_ids().len(), 2);
    }
    // A new process: the same reports are there, the sink is reachable now.
    let rec2 = Recorder::default();
    let q = open(&d, &rec2);
    assert_eq!(q.outbox_ids(), vec![tid(1), tid(2)]);
    let later = NOW + BASE_BACKOFF_SECS + 1;
    assert!(q.step(later).await.attempted);
    assert!(q.step(later).await.attempted);
    assert_eq!(rec2.ids(), vec![tid(1), tid(2)]);
    assert_eq!(q.pending(), 0);
    // And the empty outbox is what is on disk.
    let q = open(&d, &rec2);
    assert_eq!(q.pending(), 0);
    let _ = std::fs::remove_dir_all(&d);
}

#[tokio::test]
async fn a_queued_report_is_not_lost_by_flush_before_a_kill() {
    let d = dir("flush");
    let rec = Recorder::default();
    let q = open(&d, &rec);
    q.enqueue(vec![report(5)]);
    q.flush(NOW).await;
    drop(q);
    assert_eq!(open(&d, &rec).outbox_ids(), vec![tid(5)]);
    let _ = std::fs::remove_dir_all(&d);
}

#[tokio::test]
async fn transient_failures_back_off_and_pause_everything() {
    let d = dir("backoff");
    let rec = Recorder::default();
    rec.script([TRANSIENT, TRANSIENT]);
    let q = open(&d, &rec);
    q.enqueue(vec![report(1), report(2)]);
    let s = q.step(NOW).await;
    assert_eq!(s.next_due, Some(NOW + backoff(1)));
    // Nothing is tried while paused, not even the other report.
    assert!(!q.step(NOW + 1).await.attempted);
    assert_eq!(rec.ids().len(), 1);
    // Second failure doubles the wait.
    let t2 = NOW + backoff(1);
    let s = q.step(t2).await;
    assert!(s.attempted);
    assert_eq!(s.next_due, Some(t2 + backoff(2)));
    assert_eq!(backoff(2), 2 * backoff(1));
    // Capped.
    assert_eq!(backoff(50), MAX_BACKOFF_SECS);
    // Then it goes through, oldest first.
    let t3 = t2 + backoff(2);
    assert!(q.step(t3).await.attempted);
    assert!(q.step(t3).await.attempted);
    assert_eq!(rec.ids(), vec![tid(1), tid(1), tid(1), tid(2)]);
    assert_eq!(q.pending(), 0);
    let _ = std::fs::remove_dir_all(&d);
}

#[tokio::test]
async fn a_rate_limit_waits_at_least_as_long_as_the_server_asks() {
    let d = dir("429");
    let rec = Recorder::default();
    rec.script([Err(ReportFailure::Transient {
        retry_after_secs: Some(600),
    })]);
    let q = open(&d, &rec);
    q.enqueue(vec![report(1)]);
    let s = q.step(NOW).await;
    assert_eq!(s.next_due, Some(NOW + 600));
    assert!(!q.step(NOW + 599).await.attempted);
    assert!(q.step(NOW + 600).await.attempted);
    assert_eq!(q.pending(), 0);
    // An absurd retry-after is capped.
    rec.script([Err(ReportFailure::Transient {
        retry_after_secs: Some(u32::MAX),
    })]);
    q.enqueue(vec![report(2)]);
    let s = q.step(NOW + 1000).await;
    assert_eq!(s.next_due, Some(NOW + 1000 + MAX_BACKOFF_SECS));
    let _ = std::fs::remove_dir_all(&d);
}

#[tokio::test]
async fn a_refused_report_is_dropped_and_the_next_one_goes() {
    let d = dir("refused");
    let rec = Recorder::default();
    rec.script([Err(ReportFailure::Rejected)]);
    let q = open(&d, &rec);
    q.enqueue(vec![report(1), report(2)]);
    assert!(q.step(NOW).await.attempted);
    assert_eq!(q.outbox_ids(), vec![tid(2)]);
    assert!(q.step(NOW).await.attempted);
    assert_eq!(rec.ids(), vec![tid(1), tid(2)]);
    assert_eq!(q.pending(), 0);
    let _ = std::fs::remove_dir_all(&d);
}

#[tokio::test]
async fn a_report_that_never_gets_through_is_dropped_after_max_attempts() {
    let d = dir("attempts");
    let rec = Recorder::default();
    rec.script(std::iter::repeat_n(TRANSIENT, MAX_ATTEMPTS as usize));
    let q = open(&d, &rec);
    q.enqueue(vec![report(1)]);
    let mut now = NOW;
    for _ in 0..MAX_ATTEMPTS {
        assert!(q.step(now).await.attempted);
        now += MAX_BACKOFF_SECS;
    }
    assert_eq!(q.pending(), 0);
    let _ = std::fs::remove_dir_all(&d);
}

#[tokio::test]
async fn a_report_is_never_queued_twice_even_after_it_was_sent_or_a_restart() {
    let d = dir("dedupe");
    let rec = Recorder::default();
    let q = open(&d, &rec);
    q.enqueue(vec![report(1), report(1)]);
    q.step(NOW).await;
    assert_eq!(rec.ids(), vec![tid(1)]);
    // The engine announces the finished transfer again after a restart.
    drop(q);
    let q = open(&d, &rec);
    q.enqueue(vec![report(1)]);
    assert!(!q.step(NOW + 5).await.attempted);
    assert_eq!(rec.ids().len(), 1);
    let _ = std::fs::remove_dir_all(&d);
}

#[tokio::test]
async fn the_outbox_is_capped_and_aged() {
    let d = dir("caps");
    let rec = Recorder::default();
    // Everything fails, so nothing leaves.
    rec.script(std::iter::repeat_n(TRANSIENT, 4));
    let q = open(&d, &rec);
    let total = u16::try_from(MAX_OUTBOX).expect("small") + 10;
    q.enqueue((0..total).map(report).collect());
    q.flush(NOW).await;
    let ids = q.outbox_ids();
    assert_eq!(ids.len(), MAX_OUTBOX);
    // The oldest ten were dropped.
    assert!(!ids.contains(&tid(0)) && !ids.contains(&tid(9)));
    assert!(ids.contains(&tid(10)) && ids.contains(&tid(total - 1)));
    // Age: beyond seven days everything goes unsent.
    let sent_before = rec.ids().len();
    let s = q.step(NOW + MAX_AGE_SECS + 1).await;
    assert!(!s.attempted);
    assert_eq!(q.pending(), 0);
    assert_eq!(rec.ids().len(), sent_before);
    // Exactly seven days is still fine.
    q.enqueue(vec![report(2000)]);
    q.flush(NOW).await;
    assert_eq!(q.pending(), 1);
    q.flush(NOW + MAX_AGE_SECS).await;
    assert_eq!(q.pending(), 1);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_damaged_outbox_file_starts_empty() {
    let d = dir("damaged");
    std::fs::create_dir_all(&d).expect("dir");
    std::fs::write(d.join(FILE_NAME), b"not cbor at all").expect("write");
    let q = open(&d, &Recorder::default());
    assert_eq!(q.pending(), 0);
    let _ = std::fs::remove_dir_all(&d);
}

#[tokio::test]
async fn the_worker_sends_in_the_background_and_stops() {
    let d = dir("worker");
    let rec = Recorder::default();
    let q = Arc::new(open(&d, &rec));
    let (stop, rx) = watch::channel(false);
    let task = tokio::spawn(q.clone().run(rx));
    q.enqueue(vec![report(1)]);
    for _ in 0..200 {
        if !rec.ids().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(rec.ids(), vec![tid(1)]);
    stop.send(true).expect("stop");
    task.await.expect("worker");
    assert_eq!(q.pending(), 0);
    let _ = std::fs::remove_dir_all(&d);
}

/// Collects every formatted log line.
#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<u8>>>);

impl io::Write for Capture {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        lock(&self.0).extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Capture {
    type Writer = Capture;
    fn make_writer(&'a self) -> Capture {
        self.clone()
    }
}

#[test]
fn nothing_logged_names_a_file_or_a_peer() {
    let cap = Capture::default();
    let sub = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_writer(cap.clone())
        .finish();
    let d = dir("logs");
    tracing::subscriber::with_default(sub, || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("rt");
        rt.block_on(async {
            let rec = Recorder::default();
            rec.script([Err(ReportFailure::Rejected), TRANSIENT, TRANSIENT]);
            let q = open(&d, &rec);
            let mut a = report(1);
            a.peer = Some(synk_proto::username::Username::parse("alice.private").expect("name"));
            q.enqueue(vec![a, report(2)]);
            q.step(NOW).await; // refused
            q.step(NOW).await; // postponed
            // Too old.
            q.step(NOW + MAX_AGE_SECS + 1).await;
            // Full.
            let total = u16::try_from(MAX_OUTBOX).expect("small") + 3;
            q.enqueue((10..10 + total).map(report).collect());
            q.step(NOW + MAX_AGE_SECS + 2).await;
        });
    });
    let log = String::from_utf8(lock(&cap.0).clone()).expect("utf8");
    assert!(log.contains("report"), "something was logged: {log}");
    assert!(!log.contains("secret-name"), "{log}");
    assert!(!log.contains("alice"), "{log}");
    assert!(!log.contains(".pdf"), "{log}");
    let _ = std::fs::remove_dir_all(&d);
}

#[tokio::test]
async fn coming_online_cancels_the_waiting_times() {
    let d = dir("online");
    let rec = Recorder::default();
    rec.script([TRANSIENT]);
    let q = open(&d, &rec);
    q.enqueue(vec![report(1)]);
    q.step(NOW).await;
    assert!(!q.step(NOW + 1).await.attempted);
    q.retry_now();
    assert!(q.step(NOW + 1).await.attempted);
    assert_eq!(q.pending(), 0);
    let _ = std::fs::remove_dir_all(&d);
}
