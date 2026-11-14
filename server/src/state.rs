//! Shared application state handed to every handler.

use std::sync::Arc;

use sqlx::PgPool;

use crate::clock::Clock;
use crate::config::Config;
use crate::events::Events;
use crate::holds::HoldNotifier;
use crate::rate_limit::RateLimiter;
use crate::storage::{HoldStorage, Unconfigured};

/// Cheap to clone.
#[derive(Debug, Clone)]
pub struct AppState(Arc<Inner>);

/// The contents of [`AppState`].
#[derive(Debug)]
pub struct Inner {
    /// Configuration.
    pub config: Config,
    /// Database pool.
    pub db: PgPool,
    /// Time source.
    pub clock: Arc<dyn Clock>,
    /// Rate limiter (same clock).
    pub limiter: RateLimiter,
    /// Hold store objects (task 9).
    pub hold_storage: Arc<dyn HoldStorage>,
    /// Hold events (task 9). In production this is [`Self::events`] itself, so hold
    /// events reach the device's open `/v1/events` connections.
    pub hold_notifier: Arc<dyn HoldNotifier>,
    /// Presence: relay connections and published addresses (task 8).
    pub presence: crate::presence::Presence,
    /// Server events to open `/v1/events` connections (task 8): `events.publish_to`.
    pub events: Events,
    /// Live relay connections, closed on certificate rotation and release (task 8).
    pub relay: crate::relay::RelayLink,
    /// Push wake-up (task 18). Off ([`crate::push::NoopPushSender`]) until a sender is
    /// set with `push.set_sender`.
    pub push: crate::push::Push,
}

impl AppState {
    /// Builds state from parts (the pool is already connected and migrated). The hold
    /// endpoints answer 503 until storage is given ([`Self::with_holds`]).
    pub fn new(config: Config, db: PgPool, clock: Arc<dyn Clock>) -> Self {
        Self::with_holds(config, db, clock, Arc::new(Unconfigured))
    }

    /// [`Self::new`] with hold storage. Hold events go to the state's own event bus.
    pub fn with_holds(
        config: Config,
        db: PgPool,
        clock: Arc<dyn Clock>,
        hold_storage: Arc<dyn HoldStorage>,
    ) -> Self {
        Self::with_hold_notifier(config, db, clock, hold_storage, |events| {
            Arc::new(events.clone())
        })
    }

    /// [`Self::with_holds`] with the hold notifier built by `notifier` from the state's
    /// event bus (tests wrap the bus to also record each call).
    pub fn with_hold_notifier(
        config: Config,
        db: PgPool,
        clock: Arc<dyn Clock>,
        hold_storage: Arc<dyn HoldStorage>,
        notifier: impl FnOnce(&Events) -> Arc<dyn HoldNotifier>,
    ) -> Self {
        let limiter = RateLimiter::new(clock.clone());
        let presence = crate::presence::Presence::in_memory(
            config.presence.addr_ttl_secs,
            config.relay.public_url.clone(),
        );
        let events = Events::in_memory(
            config.presence.event_queue,
            config.presence.events_per_device,
        );
        let hold_notifier = notifier(&events);
        Self(Arc::new(Inner {
            config,
            db,
            clock,
            limiter,
            hold_storage,
            hold_notifier,
            presence,
            events,
            relay: crate::relay::RelayLink::default(),
            push: crate::push::Push::default(),
        }))
    }

    /// Current time in Unix seconds.
    pub fn now(&self) -> i64 {
        self.0.clock.now()
    }
}

impl std::ops::Deref for AppState {
    type Target = Inner;

    fn deref(&self) -> &Inner {
        &self.0
    }
}

#[cfg(test)]
mod tests {
    use synk_proto::api::ServerEvent;
    use synk_proto::ids::HoldId;

    use super::*;
    use crate::clock::FakeClock;

    /// The default hold notifier is the bus that serves `/v1/events`, not a copy.
    #[tokio::test]
    async fn hold_events_go_to_the_states_own_bus() {
        let config = Config::with_database_url("postgres://unused@127.0.0.1:1/unused");
        let db = PgPool::connect_lazy(&config.database_url).expect("lazy pool");
        let state = AppState::with_holds(
            config,
            db,
            Arc::new(FakeClock::at_system_time()),
            Arc::new(Unconfigured),
        );
        let mut sub = state.events.subscribe(7);
        let hold_id = HoldId([3; 16]);
        state.hold_notifier.hold_delivered(7, hold_id, &[1, 2, 3]);
        state.hold_notifier.hold_expired(7, hold_id);
        assert_eq!(
            *sub.recv().await.expect("event"),
            ServerEvent::HoldDelivered {
                hold_id,
                receipt: Some(synk_proto::ByteBuf(vec![1, 2, 3]))
            }
        );
        assert_eq!(
            *sub.recv().await.expect("event"),
            ServerEvent::HoldExpired { hold_id }
        );
    }
}
