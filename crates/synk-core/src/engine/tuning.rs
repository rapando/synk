//! Speed knobs of the engine (`docs/PROTOCOL.md` §2 "Transport tuning", §5).
//!
//! Every field has a default with its reason; task 19 tunes them with numbers from the
//! network-testing profiles. `synk-cli` sets them with `--tuning key=value`
//! ([`Tuning::set`]).

use std::time::Duration;

use crate::net::{Congestion, TransportTuning};

/// Request sizing, compression, and QUIC transport settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tuning {
    /// Adapt lanes, request size, and pipeline depth during every pull from measured
    /// rate, round trip, loss, and stalls (engine `policy`). On by default.
    pub adaptive: bool,
    /// Lanes when `adaptive` is off (the policy chooses 1..16 otherwise).
    pub lanes: usize,
    /// Leaves per request when `adaptive` is off: a byte budget of this many full
    /// leaves, so small files share a request (at most 64 leaves).
    pub leaves_per_request: u64,
    /// Requests in flight per lane when `adaptive` is off.
    pub pipeline_depth: usize,
    /// Hard cap on lanes × depth × leaves per request, adaptive or not. Bounds what an
    /// interruption can make the sender send twice (PROTOCOL §5). 32 leaves (8 MiB):
    /// more than the bandwidth-delay product of every network-testing profile (the
    /// largest, `good-wifi`, is about 250 KB), so it never limits their speed.
    pub max_in_flight_leaves: u64,
    /// How often the adaptive policy takes a measurement. 500 ms: several samples per
    /// second for fast reactions, long enough that a sample holds many packets.
    pub adapt_interval: Duration,
    /// Receiver: ask for zstd-compressed leaves. Sender: compress leaves when asked and
    /// the file compresses (PROTOCOL §5 "Compression"). On by default.
    pub compression: bool,
    /// zstd level for leaves. 1: zstd's fastest regular level. Several hundred MB/s per
    /// core, so compression is not the bottleneck of a local link, and on text and logs
    /// still within a few percent of level 3's ratio (local measurements in the task 5
    /// report). Slow links could afford more; task 19 decides with numbers.
    pub zstd_level: i32,
    /// QUIC transport settings of the endpoint.
    pub transport: TransportTuning,
}

impl Default for Tuning {
    fn default() -> Self {
        Self {
            adaptive: true,
            lanes: 4,
            leaves_per_request: 4,
            pipeline_depth: 2,
            max_in_flight_leaves: 32,
            adapt_interval: Duration::from_millis(500),
            compression: true,
            zstd_level: 1,
            transport: TransportTuning::default(),
        }
    }
}

/// A `--tuning key=value` that could not be applied.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TuningError {
    /// No such knob.
    #[error("unknown tuning key {0:?} (known: {KEYS})")]
    UnknownKey(String),
    /// The value does not parse or is out of range.
    #[error("bad value {value:?} for tuning key {key}")]
    BadValue {
        /// The knob.
        key: String,
        /// What was given.
        value: String,
    },
}

/// The knobs [`Tuning::set`] knows.
const KEYS: &str = "adaptive, lanes, leaves_per_request, pipeline_depth, \
     max_in_flight_leaves, adapt_interval_ms, compression, zstd_level, keep_alive_ms, \
     path_keep_alive_ms, path_idle_ms, idle_timeout_ms, stream_receive_window, \
     receive_window, send_window, congestion (cubic, newreno, bbr)";

impl Tuning {
    /// Sets one knob from text, e.g. `("lanes", "8")` or `("compression", "false")`.
    /// Durations are in milliseconds, windows in bytes.
    pub fn set(&mut self, key: &str, value: &str) -> Result<(), TuningError> {
        let bad = || TuningError::BadValue {
            key: key.to_string(),
            value: value.to_string(),
        };
        let int = |min: u64, max: u64| -> Result<u64, TuningError> {
            value
                .trim()
                .parse::<u64>()
                .ok()
                .filter(|v| (min..=max).contains(v))
                .ok_or_else(bad)
        };
        let flag = || -> Result<bool, TuningError> {
            match value.trim() {
                "1" | "true" | "on" | "yes" => Ok(true),
                "0" | "false" | "off" | "no" => Ok(false),
                _ => Err(bad()),
            }
        };
        let millis = |min: u64, max: u64| int(min, max).map(Duration::from_millis);
        match key.trim() {
            "adaptive" => self.adaptive = flag()?,
            "lanes" => self.lanes = int(1, 16)? as usize,
            "leaves_per_request" => self.leaves_per_request = int(1, 64)?,
            "pipeline_depth" => self.pipeline_depth = int(1, 4)? as usize,
            "max_in_flight_leaves" => self.max_in_flight_leaves = int(1, 1024)?,
            "adapt_interval_ms" => self.adapt_interval = millis(10, 60_000)?,
            "compression" => self.compression = flag()?,
            "zstd_level" => {
                self.zstd_level = value
                    .trim()
                    .parse::<i32>()
                    .ok()
                    .filter(|v| (-7..=19).contains(v))
                    .ok_or_else(bad)?;
            }
            "keep_alive_ms" => self.transport.keep_alive = millis(100, 60_000)?,
            "path_keep_alive_ms" => self.transport.path_keep_alive = millis(100, 5_000)?,
            "path_idle_ms" => self.transport.path_idle = millis(500, 15_000)?,
            "idle_timeout_ms" => self.transport.idle_timeout = millis(500, 600_000)?,
            "stream_receive_window" => {
                self.transport.stream_receive_window = int(64 << 10, 1 << 30)?;
            }
            "receive_window" => self.transport.receive_window = int(64 << 10, 1 << 32)?,
            "send_window" => self.transport.send_window = int(64 << 10, 1 << 32)?,
            "congestion" => {
                self.transport.congestion = match value.trim() {
                    "cubic" => Congestion::Cubic,
                    "newreno" => Congestion::NewReno,
                    "bbr" => Congestion::Bbr,
                    _ => return Err(bad()),
                };
            }
            other => return Err(TuningError::UnknownKey(other.to_string())),
        }
        Ok(())
    }

    /// Applies `key=value` pairs separated by commas (`"lanes=8,compression=off"`).
    pub fn apply(&mut self, pairs: &str) -> Result<(), TuningError> {
        for pair in pairs.split(',').filter(|p| !p.trim().is_empty()) {
            let (key, value) = pair
                .split_once('=')
                .ok_or_else(|| TuningError::UnknownKey(pair.trim().to_string()))?;
            self.set(key, value)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knobs_parse_and_reject() {
        let mut t = Tuning::default();
        t.apply("lanes=8, compression=off,adaptive=false,adapt_interval_ms=250")
            .expect("apply");
        assert_eq!(t.lanes, 8);
        assert!(!t.compression && !t.adaptive);
        assert_eq!(t.adapt_interval, Duration::from_millis(250));
        t.set("idle_timeout_ms", "5000").expect("idle");
        assert_eq!(t.transport.idle_timeout, Duration::from_secs(5));
        t.set("zstd_level", "-3").expect("level");
        assert_eq!(t.zstd_level, -3);
        t.apply("congestion=bbr,path_keep_alive_ms=500")
            .expect("transport knobs");
        assert_eq!(t.transport.congestion, Congestion::Bbr);
        assert_eq!(t.transport.path_keep_alive, Duration::from_millis(500));
        assert!(t.set("congestion", "fast").is_err());
        assert!(matches!(
            t.set("lanes", "17"),
            Err(TuningError::BadValue { .. })
        ));
        assert!(matches!(
            t.set("leaves_per_request", "0"),
            Err(TuningError::BadValue { .. })
        ));
        assert!(matches!(
            t.set("speed", "max"),
            Err(TuningError::UnknownKey(_))
        ));
        assert!(t.apply("lanes").is_err());
    }
}
