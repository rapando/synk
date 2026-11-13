//! Configuration from environment variables (documented in `server/.env.example`).
//! [`Config::from_lookup`] takes any key → value function so tests need no process env.

use std::net::SocketAddr;
use std::str::FromStr;

use anyhow::{Context, Result, anyhow};

use crate::rate_limit::Limit;

/// Rate limits (PROTOCOL §8.2). Every unauthenticated endpoint is limited per IP, and
/// per public key where the request names one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RateLimits {
    /// `POST /v1/register/challenge` per IP (suggested 5/min).
    pub register_challenge_ip: Limit,
    /// `POST /v1/register` per IP.
    pub register_ip: Limit,
    /// `POST /v1/login/challenge` and `POST /v1/login` per transport key (suggested 10/min).
    pub login_key: Limit,
    /// `POST /v1/login/challenge` and `POST /v1/login` per IP.
    pub login_ip: Limit,
    /// `POST /v1/certs/challenge` and `POST /v1/certs` per device.
    pub certs_device: Limit,
    /// `POST /v1/contacts` per device, hourly window (suggested 20/h).
    pub contact_add_hour: Limit,
    /// `POST /v1/contacts` per device, daily window (suggested 100/day).
    pub contact_add_day: Limit,
    /// `POST /v1/contacts` per IP (enumeration across many devices).
    pub contact_add_ip: Limit,
    /// `POST /v1/invites/preview` and `/accept` per device (suggested 10/min).
    pub invite_use_device: Limit,
    /// `POST /v1/invites/preview` and `/accept` per IP (suggested 30/h).
    pub invite_use_ip: Limit,
    /// `POST /v1/invites` per device.
    pub invite_create_device: Limit,
    /// The other contact and invite calls (list, remove, list invites, cancel) per device.
    pub contacts_device: Limit,
}

impl Default for RateLimits {
    fn default() -> Self {
        Self {
            register_challenge_ip: Limit::per_minute(5),
            register_ip: Limit::per_minute(10),
            login_key: Limit::per_minute(10),
            login_ip: Limit::per_minute(60),
            certs_device: Limit::per_hour(10),
            contact_add_hour: Limit::per_hour(20),
            contact_add_day: Limit::per_day(100),
            contact_add_ip: Limit::per_hour(100),
            invite_use_device: Limit::per_minute(10),
            invite_use_ip: Limit::per_hour(30),
            invite_create_device: Limit::per_hour(20),
            contacts_device: Limit::per_minute(120),
        }
    }
}

/// Log output format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogFormat {
    /// Human-readable lines.
    Text,
    /// One JSON object per line.
    Json,
}

/// Server configuration.
#[derive(Debug, Clone)]
pub struct Config {
    /// Plain-HTTP listen address; TLS is terminated by the reverse proxy.
    pub listen_addr: SocketAddr,
    /// PostgreSQL URL. Contains a password: never logged.
    pub database_url: String,
    /// Pool size.
    pub db_max_connections: u32,
    /// Apply `server/migrations` at start-up (sqlx takes an advisory lock, so several
    /// instances may start together).
    pub run_migrations: bool,
    /// Challenge lifetime.
    pub challenge_ttl_secs: i64,
    /// Session lifetime (suggested 12 h).
    pub session_ttl_secs: i64,
    /// A username is released after this many days without a login.
    pub release_after_days: i64,
    /// Invite lifetime (SPEC §5: 7 days).
    pub invite_ttl_secs: i64,
    /// Public domain for `https://<domain>/i/<token>` invite links (`SYNK_PUBLIC_DOMAIN`);
    /// without it only the `synk://i/<token>` form is returned.
    pub public_domain: Option<String>,
    /// How often the maintenance job (release, expired sessions/challenges) runs.
    pub job_interval_secs: u64,
    /// Largest JSON request body.
    pub max_body_bytes: usize,
    /// Take the client IP from the last `X-Forwarded-For` entry (set only behind a
    /// reverse proxy that appends it).
    pub trust_forwarded_for: bool,
    /// Rate limits.
    pub rate_limits: RateLimits,
    /// `tracing` filter directive.
    pub log_filter: String,
    /// Log format.
    pub log_format: LogFormat,
}

impl Config {
    /// Defaults for everything except the database URL.
    pub fn with_database_url(database_url: impl Into<String>) -> Self {
        Self {
            listen_addr: SocketAddr::from(([127, 0, 0, 1], 8080)),
            database_url: database_url.into(),
            db_max_connections: 10,
            run_migrations: true,
            challenge_ttl_secs: 60,
            session_ttl_secs: 12 * 3600,
            release_after_days: 90,
            invite_ttl_secs: 7 * 86_400,
            public_domain: None,
            job_interval_secs: 3600,
            max_body_bytes: 16 * 1024,
            trust_forwarded_for: false,
            rate_limits: RateLimits::default(),
            log_filter: "info".into(),
            log_format: LogFormat::Text,
        }
    }

    /// Reads the process environment.
    pub fn from_env() -> Result<Self> {
        Self::from_lookup(|k| std::env::var(k).ok())
    }

    /// Reads configuration through `get`. `SYNK_DATABASE_URL` is required.
    pub fn from_lookup(get: impl Fn(&str) -> Option<String>) -> Result<Self> {
        let url = get("SYNK_DATABASE_URL")
            .filter(|v| !v.is_empty())
            .ok_or_else(|| anyhow!("SYNK_DATABASE_URL is not set"))?;
        let mut c = Self::with_database_url(url);
        // Sets `$field` from `$key` when present, parsed by `$parse`.
        macro_rules! set {
            ($field:expr, $key:literal, $parse:expr) => {
                if let Some(v) = get($key).filter(|v| !v.trim().is_empty()) {
                    $field = $parse(v.trim()).with_context(|| format!("{}={:?}", $key, v))?;
                }
            };
        }
        set!(c.listen_addr, "SYNK_LISTEN_ADDR", parse_from);
        set!(c.db_max_connections, "SYNK_DB_MAX_CONNECTIONS", parse_from);
        set!(c.run_migrations, "SYNK_RUN_MIGRATIONS", parse_bool);
        set!(c.challenge_ttl_secs, "SYNK_CHALLENGE_TTL_SECS", positive);
        set!(c.session_ttl_secs, "SYNK_SESSION_TTL_SECS", positive);
        set!(c.release_after_days, "SYNK_RELEASE_AFTER_DAYS", positive);
        set!(c.invite_ttl_secs, "SYNK_INVITE_TTL_SECS", positive);
        set!(c.public_domain, "SYNK_PUBLIC_DOMAIN", domain);
        set!(c.job_interval_secs, "SYNK_JOB_INTERVAL_SECS", positive_into);
        set!(c.max_body_bytes, "SYNK_MAX_BODY_BYTES", positive_into);
        set!(
            c.trust_forwarded_for,
            "SYNK_TRUST_FORWARDED_FOR",
            parse_bool
        );
        let rl = &mut c.rate_limits;
        set!(
            rl.register_challenge_ip,
            "SYNK_RATE_REGISTER_CHALLENGE_PER_IP",
            limit
        );
        set!(rl.register_ip, "SYNK_RATE_REGISTER_PER_IP", limit);
        set!(rl.login_key, "SYNK_RATE_LOGIN_PER_KEY", limit);
        set!(rl.login_ip, "SYNK_RATE_LOGIN_PER_IP", limit);
        set!(rl.certs_device, "SYNK_RATE_CERTS_PER_DEVICE", limit);
        set!(
            rl.contact_add_hour,
            "SYNK_RATE_CONTACT_ADD_PER_DEVICE_HOUR",
            limit
        );
        set!(
            rl.contact_add_day,
            "SYNK_RATE_CONTACT_ADD_PER_DEVICE_DAY",
            limit
        );
        set!(rl.contact_add_ip, "SYNK_RATE_CONTACT_ADD_PER_IP", limit);
        set!(
            rl.invite_use_device,
            "SYNK_RATE_INVITE_USE_PER_DEVICE",
            limit
        );
        set!(rl.invite_use_ip, "SYNK_RATE_INVITE_USE_PER_IP", limit);
        set!(
            rl.invite_create_device,
            "SYNK_RATE_INVITE_CREATE_PER_DEVICE",
            limit
        );
        set!(rl.contacts_device, "SYNK_RATE_CONTACTS_PER_DEVICE", limit);
        set!(c.log_filter, "SYNK_LOG", |v: &str| Ok::<_, anyhow::Error>(
            v.to_owned()
        ));
        set!(c.log_format, "SYNK_LOG_FORMAT", |v: &str| match v {
            "text" => Ok(LogFormat::Text),
            "json" => Ok(LogFormat::Json),
            _ => Err(anyhow!("expected text or json")),
        });
        Ok(c)
    }
}

fn parse_bool(v: &str) -> Result<bool> {
    match v.to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Ok(true),
        "0" | "false" | "no" | "off" => Ok(false),
        _ => Err(anyhow!("expected true or false")),
    }
}

fn parse_from<T: FromStr>(v: &str) -> Result<T>
where
    T::Err: std::error::Error + Send + Sync + 'static,
{
    Ok(v.parse()?)
}

fn positive_into<T: TryFrom<i64>>(v: &str) -> Result<T>
where
    T::Error: std::error::Error + Send + Sync + 'static,
{
    Ok(T::try_from(positive(v)?)?)
}

fn positive(v: &str) -> Result<i64> {
    let n = i64::from_str(v)?;
    if n <= 0 {
        return Err(anyhow!("must be positive"));
    }
    Ok(n)
}

/// A bare host name (letters, digits, `-`, `.`, optional `:port`): it is put into
/// `https://<domain>/i/<token>` as is.
fn domain(v: &str) -> Result<Option<String>> {
    let ok = !v.is_empty()
        && v.len() <= 253
        && v.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | ':'));
    if !ok {
        return Err(anyhow!("expected a host name such as synk.example.com"));
    }
    Ok(Some(v.to_ascii_lowercase()))
}

fn limit(v: &str) -> Result<Limit> {
    v.parse::<Limit>().map_err(|e| anyhow!(e))
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    fn lookup(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        move |k| map.get(k).cloned()
    }

    #[test]
    fn requires_database_url() {
        assert!(Config::from_lookup(lookup(&[])).is_err());
    }

    #[test]
    fn defaults_and_overrides() {
        let c =
            Config::from_lookup(lookup(&[("SYNK_DATABASE_URL", "postgres://x")])).expect("config");
        assert_eq!(c.session_ttl_secs, 43_200);
        assert_eq!(c.release_after_days, 90);
        assert_eq!(c.rate_limits, RateLimits::default());

        let c = Config::from_lookup(lookup(&[
            ("SYNK_DATABASE_URL", "postgres://x"),
            ("SYNK_LISTEN_ADDR", "0.0.0.0:9000"),
            ("SYNK_SESSION_TTL_SECS", "60"),
            ("SYNK_RATE_LOGIN_PER_KEY", "3/min"),
            ("SYNK_TRUST_FORWARDED_FOR", "true"),
            ("SYNK_LOG_FORMAT", "json"),
            ("SYNK_RATE_CONTACT_ADD_PER_DEVICE_DAY", "50/day"),
            ("SYNK_INVITE_TTL_SECS", "3600"),
            ("SYNK_PUBLIC_DOMAIN", "Synk.Example.com"),
        ]))
        .expect("config");
        assert_eq!(c.listen_addr.port(), 9000);
        assert_eq!(c.session_ttl_secs, 60);
        assert_eq!(c.rate_limits.login_key, Limit::per_minute(3));
        assert!(c.trust_forwarded_for);
        assert_eq!(c.log_format, LogFormat::Json);
        assert_eq!(c.rate_limits.contact_add_day, Limit::per_day(50));
        assert_eq!(c.invite_ttl_secs, 3600);
        assert_eq!(c.public_domain.as_deref(), Some("synk.example.com"));
    }

    #[test]
    fn rejects_bad_values() {
        for (k, v) in [
            ("SYNK_SESSION_TTL_SECS", "0"),
            ("SYNK_LISTEN_ADDR", "nope"),
            ("SYNK_RATE_LOGIN_PER_IP", "5/fortnight"),
            ("SYNK_RUN_MIGRATIONS", "maybe"),
            ("SYNK_PUBLIC_DOMAIN", "https://x/i"),
        ] {
            let r = Config::from_lookup(lookup(&[("SYNK_DATABASE_URL", "postgres://x"), (k, v)]));
            assert!(r.is_err(), "{k}={v} should be rejected");
        }
    }
}
