//! The app's accept policy (SPEC §5, §7).
//!
//! Offers reach the policy only from connected contacts (the engine's contact check
//! comes first), and contacts are trusted by the mutual-add rule, so every offer is
//! accepted at once, with one exception: on a metered network a send larger than the
//! prompt threshold (100 MB) is deferred with `waiting_for_wifi`. The UI shows the
//! question (`needs_decision`) and answers with `accept` ("Send now") or `decline`;
//! when the platform reports Wi-Fi again, deferred sends start by themselves.
//!
//! Open point recorded for the orchestrator: SPEC §5 can be read as exempting saved
//! devices ("my devices") from the mobile-data rule; this policy applies it to every
//! contact until that is decided.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use synk_core::{AcceptDecision, AcceptPolicy};
use synk_proto::identity::DeviceKey;
use synk_proto::peer::{DeferReason, Offer};

/// SPEC §7: files over 100 MB ask on mobile data.
pub(crate) const DEFAULT_PROMPT_BYTES: u64 = 100_000_000;

#[derive(Debug)]
pub(crate) struct AppAcceptPolicy {
    metered: AtomicBool,
    prompt_bytes: AtomicU64,
}

impl AppAcceptPolicy {
    pub(crate) fn new(prompt_bytes: u64) -> Self {
        Self {
            metered: AtomicBool::new(false),
            prompt_bytes: AtomicU64::new(prompt_bytes),
        }
    }

    pub(crate) fn set_metered(&self, metered: bool) {
        self.metered.store(metered, Ordering::SeqCst);
    }
}

impl AcceptPolicy for AppAcceptPolicy {
    fn decide(&self, _peer: &DeviceKey, offer: &Offer) -> AcceptDecision {
        let total: u64 = offer
            .files
            .iter()
            .map(|f| f.size)
            .fold(0, u64::saturating_add);
        if self.metered.load(Ordering::SeqCst) && total > self.prompt_bytes.load(Ordering::SeqCst) {
            AcceptDecision::Defer(DeferReason::WaitingForWifi)
        } else {
            AcceptDecision::Accept
        }
    }
}

#[cfg(test)]
mod tests {
    use synk_proto::Hash;
    use synk_proto::ids::TransferId;
    use synk_proto::peer::FileEntry;

    use super::*;

    fn offer(sizes: &[u64]) -> Offer {
        Offer {
            transfer_id: TransferId([1; 16]),
            sent_at: 0,
            files: sizes
                .iter()
                .map(|s| FileEntry {
                    name: "f".into(),
                    size: *s,
                    root: Hash([0; 32]),
                    leaf_log2: 18,
                    modified_at: None,
                })
                .collect(),
            note: None,
            album: None,
        }
    }

    #[test]
    fn large_sends_wait_only_on_metered_networks() {
        let p = AppAcceptPolicy::new(DEFAULT_PROMPT_BYTES);
        let peer = DeviceKey([1; 65]);
        let big = offer(&[60_000_000, 60_000_000]);
        let small = offer(&[100_000_000]);
        assert_eq!(p.decide(&peer, &big), AcceptDecision::Accept);
        p.set_metered(true);
        assert_eq!(
            p.decide(&peer, &big),
            AcceptDecision::Defer(DeferReason::WaitingForWifi)
        );
        assert_eq!(p.decide(&peer, &small), AcceptDecision::Accept, "not over");
        p.set_metered(false);
        assert_eq!(p.decide(&peer, &big), AcceptDecision::Accept);
    }
}
