//! Adaptive request sizing (`docs/PROTOCOL.md` §5 "Adaptive size vs fixed tree").
//!
//! A pure state machine, no I/O and no clock: the receiver's pull feeds it one
//! [`Sample`] of measurements every `Tuning::adapt_interval` and applies the [`Plan`] it
//! answers with to the running pull (lane count, leaves per request, pipeline depth).
//! The verification leaf never changes; only how many leaves are asked for at once.
//!
//! # Rules
//!
//! The link rate (the larger of the bytes arriving on the selected path and the raw leaf
//! bytes verified, per second, smoothed) puts the pull in one of five levels. A level is
//! a lane count and a request size:
//!
//! | Level | Rate | Time per leaf | Lanes × leaves × depth | In flight |
//! |---|---|---|---|---|
//! | 0 crawl | < 64 KiB/s | > 4 s | 1 × 1 × 2 | 2 leaves, 512 KiB |
//! | 1 slow | 64 KiB/s – 1 MiB/s | 0.25 – 4 s | 2 × 1 × 2 | 4 leaves, 1 MiB |
//! | 2 medium | 1 – 8 MiB/s | 31 – 250 ms | 4 × 2 × 2 | 16 leaves, 4 MiB |
//! | 3 fast | 8 – 64 MiB/s | 4 – 31 ms | 4 × 4 × 2 | 32 leaves, 8 MiB |
//! | 4 local | ≥ 64 MiB/s | < 4 ms | 8 × 2 × 2 | 32 leaves, 8 MiB |
//!
//! Why: on a slow link a leaf takes seconds, so what matters is how much is lost when the
//! link drops (every lane has a leaf half received, and requests in flight are sent
//! again) and how soon progress becomes durable. Few lanes and one leaf per request keep
//! both small (`edge`: about 20 s of data at risk instead of 5 minutes with 8 MiB in
//! flight). On fast links the transfer is bound by CPU (reading, compressing, hashing,
//! writing one leaf at a time per lane), so more lanes run more of that in parallel.
//! Request size beyond a few leaves buys nothing once requests are pipelined.
//!
//! Adjustments on top of the level:
//!
//! - **Loss.** Smoothed loss of this side's packets ≥ 4 % (left again below 2 %)
//!   doubles the lanes: a retransmission then holds up one lane's leaf, not all of them.
//!   The receiver only sees loss of what it sends (requests, flow-control updates), so
//!   this assumes a symmetric path; stalls cover the rest.
//! - **Round-trip time.** The pipeline is deepened (2 → 4) until the requests queued
//!   behind the one being served cover 1.25 × the bandwidth-delay product, so the sender
//!   never idles while a new request travels. This is also the way out of a plan that
//!   limits its own rate on a long path.
//! - **Cap.** lanes × depth × leaves never exceeds `max_in_flight` (default 32 leaves =
//!   8 MiB, PROTOCOL §5): depth, then request size, then lanes give way. This bounds the
//!   bytes sent twice after an interruption whatever the policy does.
//!
//! Hysteresis and bounded steps: one level per decision; up only after the rate was
//! 25 % above the level's upper bound for 3 samples in a row (1 while starting: the pull
//! starts at level 1 and climbs quickly), down after 2 samples 25 % below its lower
//! bound; after a change the plan is held for 2 samples. A stall (requests outstanding
//! and nothing arriving for 4 × RTT, at least 2 s) steps down at once. A change of the
//! selected path (Direct ↔ Relayed, new address) drops the old measurements and lets
//! the first samples on the new path step down without waiting.

use std::time::Duration;

/// Most lanes per pull (PROTOCOL §5: 1..16).
pub(crate) const MAX_LANES: usize = 16;
/// Deepest request pipeline per lane.
pub(crate) const MAX_DEPTH: usize = 4;
/// Most leaves per request (`MAX_LEAVES_PER_LEAF_REQUEST`).
pub(crate) const MAX_LEAVES: u64 = synk_proto::peer::MAX_LEAVES_PER_LEAF_REQUEST;

/// Lane count, request size, and pipeline depth of a pull.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Plan {
    /// Parallel lanes.
    pub lanes: usize,
    /// Leaves per request (a byte budget of this many full leaves: small files share).
    pub leaves_per_request: u64,
    /// Requests in flight per lane.
    pub depth: usize,
}

impl Default for Plan {
    fn default() -> Self {
        Self {
            lanes: 1,
            leaves_per_request: 1,
            depth: 1,
        }
    }
}

impl Plan {
    /// Leaves requested and not yet received, at most.
    pub(crate) fn in_flight(&self) -> u64 {
        self.lanes as u64 * self.depth as u64 * self.leaves_per_request
    }

    /// The plan clamped to the protocol's limits and to `max_in_flight` leaves.
    pub(crate) fn bounded(mut self, max_in_flight: u64) -> Self {
        self.lanes = self.lanes.clamp(1, MAX_LANES);
        self.leaves_per_request = self.leaves_per_request.clamp(1, MAX_LEAVES);
        self.depth = self.depth.clamp(1, MAX_DEPTH);
        let cap = max_in_flight.max(1);
        while self.in_flight() > cap {
            if self.depth > 2 {
                self.depth -= 1;
            } else if self.leaves_per_request > 1 {
                self.leaves_per_request /= 2;
            } else if self.lanes > 1 {
                self.lanes /= 2;
            } else {
                self.depth = 1;
                break;
            }
        }
        self
    }
}

/// One round of measurements, taken over `elapsed`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Sample {
    /// Length of the window.
    pub elapsed: Duration,
    /// Raw leaf bytes verified in the window.
    pub raw_bytes: u64,
    /// Bytes received on the selected path in the window, if known.
    pub path_bytes: Option<u64>,
    /// Smoothed round-trip time of the selected path, if known.
    pub rtt: Option<Duration>,
    /// Ack-eliciting packets this side sent in the window.
    pub sent_packets: u64,
    /// Of those, declared lost.
    pub lost_packets: u64,
    /// Requests were outstanding during the whole window (otherwise the rate says
    /// nothing about the link).
    pub busy: bool,
    /// How long nothing has arrived while requests were outstanding.
    pub quiet: Duration,
    /// The selected path changed since the previous sample.
    pub path_changed: bool,
}

/// Upper rate bound of levels 0..=3 (bytes per second); level 4 has none.
const LEVEL_TOP: [f64; 4] = [
    64.0 * 1024.0,
    1024.0 * 1024.0,
    8.0 * 1024.0 * 1024.0,
    64.0 * 1024.0 * 1024.0,
];

/// (lanes, leaves per request) per level; depth is 2 unless the round trip asks for more.
const LEVEL_PLAN: [(usize, u64); 5] = [(1, 1), (2, 1), (4, 2), (4, 4), (8, 2)];

/// The level the pull starts at (1 MiB in flight; climbs within a few samples).
pub(crate) const START_LEVEL: usize = 1;

/// Rate must be this far beyond a bound to count as a vote.
const MARGIN: f64 = 1.25;
/// Votes needed to go up (after the start) and down.
const UP_VOTES: u32 = 3;
const DOWN_VOTES: u32 = 2;
/// Samples a new plan is held before the next change (a stall overrides it).
const DWELL: u32 = 2;
/// Samples after a path change in which one down vote is enough.
const FRESH: u32 = 2;
/// Loss above this marks the path lossy; below `LOSS_EXIT` it is clean again. Far
/// enough apart that `3g` (2 %) stays clean and `edge` (5 %) stays lossy despite the
/// noise of a 50-packet window.
const LOSS_ENTER: f64 = 0.04;
const LOSS_EXIT: f64 = 0.02;
/// Packets needed before a loss ratio is believed.
const LOSS_MIN_PACKETS: u64 = 50;
/// Smoothing of rate (faster when it falls, so a collapsing link is followed quickly),
/// round trip, and loss (which starts from 0, so one unlucky window is not enough).
const ALPHA_RATE: f64 = 0.3;
const ALPHA_RATE_DOWN: f64 = 0.5;
const ALPHA_RTT: f64 = 0.3;
const ALPHA_LOSS: f64 = 0.2;
/// Shortest silence that counts as a stall, and the round-trip multiple above it.
const STALL_MIN: Duration = Duration::from_secs(2);
const STALL_RTTS: u32 = 4;
/// Full leaf (v1, 256 KiB).
const LEAF_BYTES: f64 = (1u64 << synk_proto::chunking::LEAF_LOG2_V1) as f64;

fn ewma(old: Option<f64>, new: f64, alpha: f64) -> f64 {
    match old {
        Some(o) => o + alpha * (new - o),
        None => new,
    }
}

/// The adaptive policy of one incoming transfer.
#[derive(Debug, Clone)]
pub(crate) struct Policy {
    max_in_flight: u64,
    plan: Plan,
    level: usize,
    /// Smoothed link rate, bytes per second.
    rate: Option<f64>,
    /// Smoothed round trip, seconds.
    rtt: Option<f64>,
    /// Smoothed loss ratio.
    loss: Option<f64>,
    lossy: bool,
    /// Packets counted towards the next loss update.
    pending_sent: u64,
    pending_lost: u64,
    up_votes: u32,
    down_votes: u32,
    depth_votes: u32,
    dwell: u32,
    fresh: u32,
    starting: bool,
}

impl Policy {
    /// A policy starting at [`START_LEVEL`], never above `max_in_flight` leaves.
    pub(crate) fn new(max_in_flight: u64) -> Self {
        let mut p = Self {
            max_in_flight,
            plan: Plan {
                lanes: 1,
                leaves_per_request: 1,
                depth: 2,
            },
            level: START_LEVEL,
            rate: None,
            rtt: None,
            loss: Some(0.0),
            lossy: false,
            pending_sent: 0,
            pending_lost: 0,
            up_votes: 0,
            down_votes: 0,
            depth_votes: 0,
            dwell: 0,
            fresh: 0,
            starting: true,
        };
        p.plan = p.plan_for(p.level, 2);
        p
    }

    /// The current plan.
    pub(crate) fn plan(&self) -> Plan {
        self.plan
    }

    /// The current level (0 crawl … 4 local).
    #[cfg(test)]
    pub(crate) fn level(&self) -> usize {
        self.level
    }

    fn plan_for(&self, level: usize, depth: usize) -> Plan {
        let (lanes, leaves) = LEVEL_PLAN[level.min(LEVEL_PLAN.len() - 1)];
        let lanes = if self.lossy { lanes * 2 } else { lanes };
        Plan {
            lanes,
            leaves_per_request: leaves,
            depth,
        }
        .bounded(self.max_in_flight)
    }

    /// Pipeline depth that keeps 1.25 × the bandwidth-delay product queued behind the
    /// request being served.
    fn wanted_depth(&self, level: usize) -> usize {
        let (Some(rate), Some(rtt)) = (self.rate, self.rtt) else {
            return 2;
        };
        let base = self.plan_for(level, 2);
        let per_depth = base.lanes as f64 * base.leaves_per_request as f64 * LEAF_BYTES;
        let need = (1.25 * rate * rtt / per_depth).ceil();
        let depth = if need.is_finite() && need > 0.0 {
            1 + need as usize
        } else {
            2
        };
        depth.clamp(2, MAX_DEPTH)
    }

    fn reset_measurements(&mut self) {
        self.rate = None;
        self.rtt = None;
        self.loss = Some(0.0);
        self.lossy = false;
        self.pending_sent = 0;
        self.pending_lost = 0;
        self.up_votes = 0;
        self.down_votes = 0;
        self.depth_votes = 0;
        self.dwell = 0;
        self.fresh = FRESH;
    }

    /// Takes one sample; returns the new plan if it changed.
    pub(crate) fn observe(&mut self, s: &Sample) -> Option<Plan> {
        if s.path_changed {
            self.reset_measurements();
        }
        if !s.busy || s.elapsed.is_zero() {
            return None;
        }
        let secs = s.elapsed.as_secs_f64();
        let bytes = s.raw_bytes.max(s.path_bytes.unwrap_or(0)) as f64;
        let now = bytes / secs;
        let alpha = match self.rate {
            Some(old) if now < old => ALPHA_RATE_DOWN,
            _ => ALPHA_RATE,
        };
        self.rate = Some(ewma(self.rate, now, alpha));
        if let Some(rtt) = s.rtt.filter(|r| !r.is_zero()) {
            self.rtt = Some(ewma(self.rtt, rtt.as_secs_f64(), ALPHA_RTT));
        }
        self.pending_sent += s.sent_packets;
        self.pending_lost += s.lost_packets.min(s.sent_packets);
        if self.pending_sent >= LOSS_MIN_PACKETS {
            let ratio = self.pending_lost as f64 / self.pending_sent as f64;
            let loss = ewma(self.loss, ratio, ALPHA_LOSS);
            self.loss = Some(loss);
            self.pending_sent = 0;
            self.pending_lost = 0;
            if loss >= LOSS_ENTER {
                self.lossy = true;
            } else if loss < LOSS_EXIT {
                self.lossy = false;
            }
        }
        let rate = self.rate.unwrap_or(0.0);
        let stall_after = self
            .rtt
            .map(|r| Duration::from_secs_f64(r) * STALL_RTTS)
            .unwrap_or_default()
            .max(STALL_MIN);
        let stalled = s.quiet >= stall_after;

        let mut level = self.level;
        if stalled {
            self.up_votes = 0;
            self.down_votes = 0;
            self.starting = false;
            level = self.level.saturating_sub(1);
        } else {
            let up = self.level < LEVEL_TOP.len() && rate >= LEVEL_TOP[self.level] * MARGIN;
            let down = self.level > 0 && rate < LEVEL_TOP[self.level - 1] / MARGIN;
            if up {
                self.up_votes += 1;
                self.down_votes = 0;
            } else if down {
                self.down_votes += 1;
                self.up_votes = 0;
                self.starting = false;
            } else {
                self.up_votes = 0;
                self.down_votes = 0;
                self.starting = false;
            }
            let need_up = if self.starting { 1 } else { UP_VOTES };
            let need_down = if self.fresh > 0 { 1 } else { DOWN_VOTES };
            if self.dwell == 0 {
                if self.up_votes >= need_up {
                    level = self.level + 1;
                } else if self.down_votes >= need_down {
                    level = self.level - 1;
                }
            }
        }
        self.fresh = self.fresh.saturating_sub(1);

        // Depth follows the round trip, with its own two-sample hysteresis.
        let wanted = self.wanted_depth(level);
        let mut depth = self.plan.depth;
        if level != self.level {
            depth = wanted;
            self.depth_votes = 0;
        } else if wanted != depth {
            self.depth_votes += 1;
            if self.depth_votes >= 2 && self.dwell == 0 {
                depth = if wanted > depth { depth + 1 } else { depth - 1 };
                self.depth_votes = 0;
            }
        } else {
            self.depth_votes = 0;
        }

        let plan = self.plan_for(level, depth);
        self.dwell = self.dwell.saturating_sub(1);
        if plan == self.plan && level == self.level {
            return None;
        }
        self.level = level;
        if plan == self.plan {
            return None;
        }
        self.plan = plan;
        self.up_votes = 0;
        self.down_votes = 0;
        self.dwell = if self.starting { 0 } else { DWELL };
        Some(plan)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: f64 = 1024.0 * 1024.0;
    const STEP: Duration = Duration::from_millis(500);

    /// A shaped link: the rate a plan gets is what its requests in flight allow over
    /// one round trip, up to the link's capacity, less loss; with deterministic noise.
    #[derive(Debug, Clone, Copy)]
    struct Link {
        /// Bytes per second.
        bw: f64,
        rtt: Duration,
        loss: f64,
        /// Relative noise on the rate (0.2 = ±20 %).
        noise: f64,
    }

    impl Link {
        const LAN: Link = Link {
            bw: 1000.0 * MIB,
            rtt: Duration::from_micros(300),
            loss: 0.0,
            noise: 0.2,
        };
        const GOOD_WIFI: Link = Link {
            bw: 100e6 / 8.0,
            rtt: Duration::from_millis(20),
            loss: 0.001,
            noise: 0.2,
        };
        const FOUR_G: Link = Link {
            bw: 20e6 / 8.0,
            rtt: Duration::from_millis(60),
            loss: 0.01,
            noise: 0.2,
        };
        const THREE_G: Link = Link {
            bw: 1.5e6 / 8.0,
            rtt: Duration::from_millis(200),
            loss: 0.02,
            noise: 0.2,
        };
        const EDGE: Link = Link {
            bw: 200e3 / 8.0,
            rtt: Duration::from_millis(500),
            loss: 0.05,
            noise: 0.3,
        };
        const LOSSY_WIFI: Link = Link {
            bw: 50e6 / 8.0 * 0.6,
            rtt: Duration::from_millis(30),
            loss: 0.08,
            noise: 0.3,
        };
    }

    /// Deterministic pseudo-random numbers in [-1, 1].
    struct Noise(u64);

    impl Noise {
        fn next(&mut self) -> f64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 % 2001) as f64 / 1000.0 - 1.0
        }
    }

    fn sample(link: Link, plan: Plan, noise: &mut Noise, path_changed: bool) -> Sample {
        let in_flight = plan.in_flight() as f64 * LEAF_BYTES;
        let rate = link.bw.min(in_flight / link.rtt.as_secs_f64()) * (1.0 - link.loss);
        let rate = (rate * (1.0 + link.noise * noise.next())).max(0.0);
        let bytes = (rate * STEP.as_secs_f64()) as u64;
        // Requests and flow-control updates: a few per leaf received, at least a few.
        let sent = (bytes / 64_000).max(4);
        let lost = (0..sent)
            .filter(|_| (noise.next() + 1.0) / 2.0 < link.loss)
            .count() as u64;
        Sample {
            elapsed: STEP,
            raw_bytes: bytes,
            path_bytes: Some(bytes + bytes / 50),
            rtt: Some(link.rtt.mul_f64(1.0 + 0.1 * noise.next())),
            sent_packets: sent,
            lost_packets: lost,
            busy: true,
            quiet: Duration::ZERO,
            path_changed,
        }
    }

    /// Runs `steps` samples on `link`; returns the plans after each sample.
    fn run(p: &mut Policy, link: Link, steps: usize, seed: u64) -> Vec<Plan> {
        let mut noise = Noise(seed | 1);
        (0..steps)
            .map(|_| {
                let s = sample(link, p.plan(), &mut noise, false);
                p.observe(&s);
                p.plan()
            })
            .collect()
    }

    fn changes(plans: &[Plan]) -> usize {
        plans.windows(2).filter(|w| w[0] != w[1]).count()
    }

    fn plan(lanes: usize, leaves_per_request: u64, depth: usize) -> Plan {
        Plan {
            lanes,
            leaves_per_request,
            depth,
        }
    }

    /// Converges to `want` within `within` samples and then holds for 200 samples
    /// (100 s) of noisy measurements, for several noise seeds.
    fn converges(link: Link, want: Plan, within: usize) {
        for seed in [1, 7, 42, 1234, 99_999] {
            let mut p = Policy::new(32);
            let plans = run(&mut p, link, within + 200, seed);
            assert_eq!(
                plans[within - 1],
                want,
                "seed {seed}: plans {:?}",
                &plans[..within]
            );
            let tail = &plans[within - 1..];
            assert_eq!(changes(tail), 0, "seed {seed}: oscillates: {tail:?}");
            assert!(plans.iter().all(|p| p.in_flight() <= 32));
        }
    }

    #[test]
    fn lan_gets_many_lanes() {
        converges(Link::LAN, plan(8, 2, 2), 6);
    }

    #[test]
    fn good_wifi_gets_large_requests() {
        converges(Link::GOOD_WIFI, plan(4, 4, 2), 12);
    }

    #[test]
    fn four_g_gets_medium_requests() {
        converges(Link::FOUR_G, plan(4, 2, 2), 12);
    }

    #[test]
    fn three_g_gets_two_lanes_of_single_leaves() {
        converges(Link::THREE_G, plan(2, 1, 2), 12);
    }

    #[test]
    fn edge_gets_few_lanes_and_single_leaves() {
        // 5 % loss: two lanes so a retransmission holds up only one; one leaf per
        // request, 1 MiB in flight at most.
        converges(Link::EDGE, plan(2, 1, 2), 250);
        let mut p = Policy::new(32);
        let plans = run(&mut p, Link::EDGE, 40, 3);
        assert!(plans.iter().all(|p| p.leaves_per_request == 1));
        assert!(plans.iter().all(|p| p.in_flight() <= 4), "{plans:?}");
    }

    #[test]
    fn lossy_wifi_gets_more_lanes() {
        converges(Link::LOSSY_WIFI, plan(8, 2, 2), 40);
    }

    #[test]
    fn a_long_fast_path_deepens_the_pipeline() {
        // 50 Mbit/s over 600 ms: the medium level alone would limit itself to about
        // 4 MiB per round trip.
        let sat = Link {
            bw: 50e6 / 8.0,
            rtt: Duration::from_millis(600),
            loss: 0.0,
            noise: 0.1,
        };
        let mut p = Policy::new(32);
        let plans = run(&mut p, sat, 60, 5);
        let last = *plans.last().expect("plans");
        assert!(last.depth > 2, "{plans:?}");
        assert!(last.in_flight() <= 32);
        assert_eq!(changes(&plans[40..]), 0, "{plans:?}");
    }

    #[test]
    fn the_cap_holds_for_any_cap() {
        for cap in [1, 2, 3, 8, 16, 31, 32, 64, 1024] {
            for level in 0..LEVEL_PLAN.len() {
                for lossy in [false, true] {
                    for depth in 1..=6 {
                        let mut p = Policy::new(cap);
                        p.lossy = lossy;
                        let plan = p.plan_for(level, depth);
                        assert!(plan.in_flight() <= cap.max(1), "{cap} {level} {plan:?}");
                        assert!((1..=MAX_LANES).contains(&plan.lanes));
                        assert!((1..=MAX_LEAVES).contains(&plan.leaves_per_request));
                        assert!((1..=MAX_DEPTH).contains(&plan.depth));
                    }
                }
            }
        }
    }

    #[test]
    fn idle_samples_change_nothing() {
        let mut p = Policy::new(32);
        let before = p.plan();
        let mut noise = Noise(9);
        for _ in 0..50 {
            let mut s = sample(Link::EDGE, p.plan(), &mut noise, false);
            s.busy = false;
            assert_eq!(p.observe(&s), None);
        }
        assert_eq!(p.plan(), before);
    }

    #[test]
    fn steps_are_bounded_to_one_level() {
        let mut p = Policy::new(32);
        run(&mut p, Link::LAN, 20, 11);
        assert_eq!(p.level(), 4);
        // The link collapses to edge speed: down one level per decision, never faster
        // than one level per sample.
        let mut noise = Noise(5);
        let mut levels = vec![p.level()];
        for _ in 0..40 {
            let s = sample(Link::EDGE, p.plan(), &mut noise, false);
            p.observe(&s);
            levels.push(p.level());
        }
        assert!(
            levels.windows(2).all(|w| w[0].abs_diff(w[1]) <= 1),
            "{levels:?}"
        );
        assert_eq!(p.level(), 0, "{levels:?}");
    }

    #[test]
    fn a_stall_steps_down_at_once_and_recovers() {
        let mut p = Policy::new(32);
        run(&mut p, Link::GOOD_WIFI, 30, 2);
        assert_eq!(p.plan(), plan(4, 4, 2));
        let mut noise = Noise(3);
        let mut s = sample(Link::GOOD_WIFI, p.plan(), &mut noise, false);
        s.raw_bytes = 0;
        s.path_bytes = Some(0);
        s.quiet = Duration::from_secs(3);
        assert_eq!(p.observe(&s), Some(plan(4, 2, 2)));
        // The link comes back: up again after the hysteresis.
        let plans = run(&mut p, Link::GOOD_WIFI, 30, 4);
        assert_eq!(*plans.last().expect("plans"), plan(4, 4, 2));
        assert!(changes(&plans) <= 2, "{plans:?}");
    }

    #[test]
    fn short_silence_is_not_a_stall() {
        let mut p = Policy::new(32);
        run(&mut p, Link::GOOD_WIFI, 30, 2);
        let mut noise = Noise(3);
        let mut s = sample(Link::GOOD_WIFI, p.plan(), &mut noise, false);
        s.quiet = Duration::from_millis(900);
        assert_eq!(p.observe(&s), None);
    }

    #[test]
    fn path_change_direct_to_relayed_and_back() {
        // Direct on good Wi-Fi, then the direct path dies and the relay carries the
        // connection at 3g-like speed, then a direct path comes back.
        let relayed = Link {
            bw: 1.2e6 / 8.0,
            rtt: Duration::from_millis(250),
            loss: 0.01,
            noise: 0.2,
        };
        for seed in [1, 2, 3] {
            let mut p = Policy::new(32);
            run(&mut p, Link::GOOD_WIFI, 30, seed);
            assert_eq!(p.plan(), plan(4, 4, 2));
            let mut noise = Noise(seed + 10);
            let mut plans = Vec::new();
            for i in 0..30 {
                let s = sample(relayed, p.plan(), &mut noise, i == 0);
                p.observe(&s);
                plans.push(p.plan());
            }
            // Down fast: two levels within a few samples, and stays there.
            assert_eq!(plans[5], plan(2, 1, 2), "seed {seed}: {plans:?}");
            assert_eq!(changes(&plans[5..]), 0, "seed {seed}: {plans:?}");
            let mut back = Vec::new();
            for i in 0..40 {
                let s = sample(Link::GOOD_WIFI, p.plan(), &mut noise, i == 0);
                p.observe(&s);
                back.push(p.plan());
            }
            assert_eq!(back[25], plan(4, 4, 2), "seed {seed}: {back:?}");
            assert_eq!(changes(&back[25..]), 0, "seed {seed}: {back:?}");
        }
    }

    #[test]
    fn rate_at_a_level_boundary_does_not_oscillate() {
        // Exactly on the 1 MiB/s boundary with ±20 % noise: inside the hysteresis band.
        let link = Link {
            bw: MIB,
            rtt: Duration::from_millis(80),
            loss: 0.0,
            noise: 0.2,
        };
        for seed in [1, 5, 8, 13] {
            let mut p = Policy::new(32);
            let plans = run(&mut p, link, 300, seed);
            assert!(changes(&plans[20..]) <= 1, "seed {seed}: {plans:?}");
        }
    }

    /// What a loss-based congestion controller (CUBIC, noq's default) lets through on
    /// a path with random loss: the Mathis limit, 1.22 × MSS / (RTT × √loss). With
    /// 1200-byte QUIC packets: `4g` ≈ 244 KB/s (2.0 Mbit/s; the task 11 baseline
    /// measured 2.3–2.7 Mbit/s direct), `lossy-wifi` ≈ 172 KB/s for independent loss
    /// (bursty loss costs fewer window reductions: 2.6–5 Mbit/s measured).
    fn mathis(link: Link) -> f64 {
        1.22 * 1200.0 / (link.rtt.as_secs_f64() * link.loss.sqrt())
    }

    /// Like [`run`], with the transport's congestion controller capping the rate at
    /// `cap` bytes per second whatever the plan has in flight.
    fn run_capped(p: &mut Policy, link: Link, cap: f64, steps: usize, seed: u64) -> Vec<Plan> {
        let capped = Link {
            bw: link.bw.min(cap),
            ..link
        };
        run(p, capped, steps, seed)
    }

    /// Settles on `want` within `within` samples and holds it, for several seeds, with
    /// the rate capped at `cap`; and what it keeps in flight always covers 1.25 × what
    /// the transport can carry in one round trip, so the plan is never the limit.
    fn settles_capped(link: Link, cap: f64, want: Plan, within: usize) {
        for seed in [1, 7, 42, 1234, 99_999] {
            let mut p = Policy::new(32);
            let plans = run_capped(&mut p, link, cap, within + 200, seed);
            assert_eq!(
                plans[within - 1],
                want,
                "seed {seed}: plans {:?}",
                &plans[..within]
            );
            assert_eq!(changes(&plans[within - 1..]), 0, "seed {seed}: oscillates");
            let needed = 1.25 * cap * link.rtt.as_secs_f64();
            for plan in &plans {
                assert!(
                    plan.in_flight() as f64 * LEAF_BYTES >= needed,
                    "seed {seed}: {plan:?} keeps less than {needed} bytes in flight"
                );
            }
        }
    }

    #[test]
    fn four_g_under_cubic_is_limited_by_the_transport_not_the_plan() {
        // 244 KB/s: the slow level, 2 lanes of single leaves, 1 MiB in flight against
        // 18 KB per round trip the window allows.
        let cap = mathis(Link::FOUR_G);
        assert!((200e3..300e3).contains(&cap), "{cap}");
        settles_capped(Link::FOUR_G, cap, plan(2, 1, 2), 12);
    }

    #[test]
    fn lossy_wifi_under_cubic_is_limited_by_the_transport_not_the_plan() {
        // 8 % loss marks the path lossy: the slow level's lanes doubled (after a
        // minute: at this rate the receiver sends few packets to count losses on).
        let link = Link {
            bw: 50e6 / 8.0,
            ..Link::LOSSY_WIFI
        };
        settles_capped(link, mathis(link), plan(4, 1, 2), 150);
    }

    #[test]
    fn four_g_at_full_rate_keeps_the_bandwidth_delay_product_in_flight() {
        // A transport that is not limited by random loss (BBR, `--tuning
        // congestion=bbr`): 2.5 MB/s, the medium level, 4 MiB in flight against a
        // bandwidth-delay product of 150 KB (525 KB with the profile's 150 ms queue).
        let link = Link {
            loss: 0.0,
            ..Link::FOUR_G
        };
        settles_capped(link, link.bw, plan(4, 2, 2), 12);
        let queued = Link {
            rtt: Duration::from_millis(210),
            ..link
        };
        settles_capped(queued, queued.bw, plan(4, 2, 2), 12);
    }

    #[test]
    fn bounded_reduces_depth_then_size_then_lanes() {
        assert_eq!(plan(4, 4, 4).bounded(32), plan(4, 4, 2));
        assert_eq!(plan(16, 2, 2).bounded(32), plan(16, 1, 2));
        assert_eq!(plan(16, 1, 2).bounded(8), plan(4, 1, 2));
        assert_eq!(plan(100, 100, 100).bounded(1_000_000), plan(16, 64, 4));
        assert_eq!(plan(0, 0, 0).bounded(32), plan(1, 1, 1));
        assert_eq!(plan(1, 1, 2).bounded(1), plan(1, 1, 1));
    }
}
