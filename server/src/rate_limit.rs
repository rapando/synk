//! In-memory fixed-window rate limiter (PROTOCOL §8.2 suggested limits, values from
//! config). Per process: several instances each enforce the limit on their own, which is
//! acceptable for v1 (one VM). Time comes from the injected [`Clock`].

use std::collections::HashMap;
use std::fmt;
use std::str::FromStr;
use std::sync::{Arc, Mutex};

use crate::clock::Clock;
use crate::error::ApiErr;

/// `max` requests per `per_secs` window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limit {
    /// Requests allowed per window.
    pub max: u32,
    /// Window length in seconds.
    pub per_secs: u32,
}

impl Limit {
    /// `max` per minute.
    pub const fn per_minute(max: u32) -> Self {
        Self { max, per_secs: 60 }
    }

    /// `max` per hour.
    pub const fn per_hour(max: u32) -> Self {
        Self {
            max,
            per_secs: 3600,
        }
    }

    /// `max` per day.
    pub const fn per_day(max: u32) -> Self {
        Self {
            max,
            per_secs: 86_400,
        }
    }
}

impl fmt::Display for Limit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}s", self.max, self.per_secs)
    }
}

/// Parses `N/s`, `N/min`, `N/h`, `N/day`, or `N/<seconds>s`, e.g. `5/min`, `100/day`.
impl FromStr for Limit {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let (n, unit) = s
            .trim()
            .split_once('/')
            .ok_or_else(|| format!("rate limit {s:?}: expected N/unit"))?;
        let max: u32 = n
            .trim()
            .parse()
            .map_err(|_| format!("rate limit {s:?}: bad count"))?;
        let per_secs = match unit.trim() {
            "s" | "sec" => 1,
            "min" => 60,
            "h" | "hour" => 3600,
            "day" => 86_400,
            other => other
                .strip_suffix('s')
                .and_then(|v| v.parse().ok())
                .filter(|v| *v > 0)
                .ok_or_else(|| format!("rate limit {s:?}: unit is s, min, h, day, or Ns"))?,
        };
        if max == 0 {
            return Err(format!("rate limit {s:?}: count must be at least 1"));
        }
        Ok(Self { max, per_secs })
    }
}

#[derive(Debug, Clone, Copy)]
struct Window {
    start: i64,
    count: u32,
    per_secs: u32,
}

/// `(bucket name, key bytes)`.
type BucketKey = (&'static str, Vec<u8>);

/// Prune finished windows when the map grows past this many keys.
const PRUNE_AT: usize = 50_000;

/// Fixed-window counters keyed by `(bucket, key)`.
#[derive(Debug, Clone)]
pub struct RateLimiter {
    clock: Arc<dyn Clock>,
    windows: Arc<Mutex<HashMap<BucketKey, Window>>>,
}

impl RateLimiter {
    /// A limiter reading time from `clock`.
    pub fn new(clock: Arc<dyn Clock>) -> Self {
        Self {
            clock,
            windows: Arc::default(),
        }
    }

    /// Counts one request for `key` in `bucket`; `Err(rate_limited)` when the window is
    /// full. `bucket` names the limit in logs; `key` (an IP, a public key) is not logged.
    pub fn check(&self, bucket: &'static str, limit: Limit, key: &[u8]) -> Result<(), ApiErr> {
        let now = self.clock.now();
        let per = i64::from(limit.per_secs);
        let mut map = self
            .windows
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if map.len() >= PRUNE_AT {
            map.retain(|_, w| now < w.start + i64::from(w.per_secs));
        }
        let fresh = Window {
            start: now,
            count: 0,
            per_secs: limit.per_secs,
        };
        let w = map.entry((bucket, key.to_vec())).or_insert(fresh);
        if now >= w.start + per || now < w.start {
            *w = fresh;
        }
        if w.count >= limit.max {
            let retry = u32::try_from(w.start + per - now).unwrap_or(limit.per_secs);
            tracing::info!(bucket, retry_after_secs = retry, "rate limited");
            return Err(ApiErr::rate_limited(retry));
        }
        w.count += 1;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::FakeClock;
    use synk_proto::api::ApiErrorCode;

    #[test]
    fn window_fills_and_resets() {
        let clock = Arc::new(FakeClock::new(1_000));
        let rl = RateLimiter::new(clock.clone());
        let lim = Limit::per_minute(2);
        assert!(rl.check("b", lim, b"ip").is_ok());
        assert!(rl.check("b", lim, b"ip").is_ok());
        clock.advance(20);
        let err = rl.check("b", lim, b"ip").expect_err("full");
        assert_eq!(err.body.code, ApiErrorCode::RateLimited);
        assert_eq!(err.body.retry_after_secs, Some(40));
        // Other keys and buckets are independent.
        assert!(rl.check("b", lim, b"other").is_ok());
        assert!(rl.check("c", lim, b"ip").is_ok());
        clock.advance(40);
        assert!(rl.check("b", lim, b"ip").is_ok());
    }

    #[test]
    fn parses_limits() {
        assert_eq!("5/min".parse(), Ok(Limit::per_minute(5)));
        assert_eq!("30/h".parse(), Ok(Limit::per_hour(30)));
        assert_eq!(
            "100/day".parse(),
            Ok(Limit {
                max: 100,
                per_secs: 86_400
            })
        );
        assert_eq!(
            "3/10s".parse(),
            Ok(Limit {
                max: 3,
                per_secs: 10
            })
        );
        assert!("0/min".parse::<Limit>().is_err());
        assert!("5".parse::<Limit>().is_err());
        assert!("5/week".parse::<Limit>().is_err());
    }
}
