//! Configuration from environment variables (documented in `server/.env.example`).
//! [`Config::from_lookup`] takes any key → value function so tests need no process env.

use std::net::SocketAddr;
use std::str::FromStr;

use anyhow::{Context, Result, anyhow};

use crate::rate_limit::Limit;
use crate::storage::{S3Config, Secret, StorageConfig};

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
    /// `POST /v1/holds` per device (suggested 30/h).
    pub hold_create_device: Limit,
    /// Every other hold call (header, segments, status, list, complete, delivered,
    /// cancel) per device. A 5 GB file is 1,193 segment uploads.
    pub holds_device: Limit,
    /// `GET /v1/presence/{device_key}` per device (suggested 60/min).
    pub presence_get_device: Limit,
    /// `PUT /v1/presence` per device.
    pub presence_put_device: Limit,
    /// `GET /v1/events` (new event connections) per device.
    pub events_connect_device: Limit,
    /// Relay connection attempts per transport key.
    pub relay_connect_key: Limit,
    /// Relay connection attempts per client IP (only behind a trusted proxy).
    pub relay_connect_ip: Limit,
    /// `PUT` and `DELETE /v1/push-token` per device (task 18).
    pub push_token_device: Limit,
    /// `GET /v1/me` per device.
    pub me_device: Limit,
    /// Admin dashboard login attempts per IP (5/min).
    pub admin_login_ip: Limit,
    /// `POST /v1/transfers/report` per device. PLACEHOLDER value (open product
    /// question): enough for a burst of small files, small enough to bound the table.
    pub transfer_report_device: Limit,
    /// `POST /v1/recover/challenge` per IP. PLACEHOLDER value (open product question).
    pub recover_challenge_ip: Limit,
    /// `POST /v1/recover` per IP. PLACEHOLDER value (open product question).
    pub recover_ip: Limit,
    /// `POST /v1/recover/status` and `/cancel` per IP. PLACEHOLDER value (open product
    /// question): a device polls while it waits for the administrator.
    pub recover_status_ip: Limit,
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
            hold_create_device: Limit::per_hour(30),
            holds_device: Limit::per_minute(6000),
            presence_get_device: Limit::per_minute(60),
            presence_put_device: Limit::per_minute(60),
            events_connect_device: Limit::per_minute(30),
            relay_connect_key: Limit::per_minute(30),
            relay_connect_ip: Limit::per_minute(300),
            push_token_device: Limit::per_hour(30),
            me_device: Limit::per_minute(60),
            admin_login_ip: Limit::per_minute(5),
            transfer_report_device: Limit::per_minute(120),
            recover_challenge_ip: Limit::per_minute(5),
            recover_ip: Limit::per_hour(10),
            recover_status_ip: Limit::per_minute(30),
        }
    }
}

/// Where the relay's TLS certificate comes from (`SYNK_RELAY_CERT`). Needed for HTTPS
/// (`SYNK_RELAY_HTTPS_ADDR`) and for QUIC address discovery (`SYNK_RELAY_QUIC_ADDR`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RelayCert {
    /// No certificate (`none`): plain HTTP only, no QUIC address discovery.
    None,
    /// A certificate for `localhost`/`127.0.0.1`/`::1` generated at start (`self-signed`,
    /// development and tests only: clients must skip verification).
    SelfSigned,
    /// PEM certificate chain and private key (`files`: `SYNK_RELAY_CERT_PATH`,
    /// `SYNK_RELAY_KEY_PATH`), re-read every `SYNK_RELAY_CERT_RELOAD_SECS`.
    Files {
        /// Certificate chain (PEM).
        cert: std::path::PathBuf,
        /// Private key (PEM). A secret: readable by the server user only.
        key: std::path::PathBuf,
    },
}

/// Relay settings (task 8; PROTOCOL §8.2 "Relay deployment").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelaySettings {
    /// Run the relay in this process (`SYNK_RELAY_ENABLED`, default true).
    pub enabled: bool,
    /// Plain-HTTP listener (`SYNK_RELAY_HTTP_ADDR`, default `127.0.0.1:3340`): the whole
    /// relay when it does not terminate TLS (behind a proxy, or development), otherwise
    /// only the captive-portal probe.
    pub http_addr: SocketAddr,
    /// HTTPS listener when the relay terminates TLS itself (`SYNK_RELAY_HTTPS_ADDR`).
    pub https_addr: Option<SocketAddr>,
    /// QUIC address discovery, UDP (`SYNK_RELAY_QUIC_ADDR`; clients use port 7842).
    pub quic_addr: Option<SocketAddr>,
    /// Certificate source for HTTPS and QUIC.
    pub cert: RelayCert,
    /// How often certificate files are re-read.
    pub cert_reload_secs: u64,
    /// The relay URL clients use (`SYNK_RELAY_PUBLIC_URL`), reported as the address of an
    /// online device that has not published one.
    pub public_url: Option<String>,
    /// Per-client receive limit in bytes/s (`SYNK_RELAY_CLIENT_RX_BYTES_PER_SEC`, `off`
    /// for none).
    pub client_rx_bytes_per_sec: Option<u32>,
    /// Burst allowance for that limit (`SYNK_RELAY_CLIENT_RX_BURST_BYTES`).
    pub client_rx_burst_bytes: Option<u32>,
    /// How often live relay connections are re-checked against current keys.
    pub audit_secs: u64,
}

impl Default for RelaySettings {
    fn default() -> Self {
        Self {
            enabled: true,
            http_addr: SocketAddr::from(([127, 0, 0, 1], 3340)),
            https_addr: None,
            quic_addr: None,
            cert: RelayCert::None,
            cert_reload_secs: 86_400,
            public_url: None,
            client_rx_bytes_per_sec: Some(8 * 1024 * 1024),
            client_rx_burst_bytes: Some(16 * 1024 * 1024),
            audit_secs: 60,
        }
    }
}

/// Presence and event-connection settings (task 8).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PresenceSettings {
    /// How long an address outlives the device's last relay connection or publish
    /// (`SYNK_PRESENCE_ADDR_TTL_SECS`).
    pub addr_ttl_secs: i64,
    /// Events buffered per event connection before it is closed as too slow
    /// (`SYNK_EVENTS_QUEUE`).
    pub event_queue: usize,
    /// Event connections per device; a newer one replaces the oldest
    /// (`SYNK_EVENTS_MAX_PER_DEVICE`).
    pub events_per_device: usize,
    /// Ping and session re-check interval (`SYNK_EVENTS_PING_SECS`).
    pub ping_interval: std::time::Duration,
    /// Longest a single write to an event connection may take
    /// (`SYNK_EVENTS_WRITE_TIMEOUT_SECS`).
    pub write_timeout: std::time::Duration,
}

impl Default for PresenceSettings {
    fn default() -> Self {
        Self {
            addr_ttl_secs: 300,
            event_queue: 256,
            events_per_device: 4,
            ping_interval: std::time::Duration::from_secs(30),
            write_timeout: std::time::Duration::from_secs(10),
        }
    }
}

/// Hold store settings (PROTOCOL §7.3; synk-server skill "Hold store rules").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HoldConfig {
    /// Largest file (plaintext bytes) one hold may carry (SPEC: 5 GB).
    pub max_file_bytes: u64,
    /// Plaintext bytes one sender may have in open (uploading or ready) holds at once
    /// (SPEC: 20 GB).
    pub max_sender_bytes: u64,
    /// How long a completed hold waits for the receiver (24 h from completion).
    pub ttl_secs: i64,
    /// An upload with no write for this long is dropped (24 h).
    pub idle_secs: i64,
    /// Tombstones (delivered, expired, cancelled rows, no objects) are kept this long so
    /// the sender can still learn the outcome.
    pub tombstone_secs: i64,
    /// How often the hold sweeper runs.
    pub sweep_interval_secs: u64,
    /// Where ciphertext is stored.
    pub storage: StorageConfig,
}

impl Default for HoldConfig {
    fn default() -> Self {
        Self {
            max_file_bytes: 5_000_000_000,
            max_sender_bytes: 20_000_000_000,
            ttl_secs: 86_400,
            idle_secs: 86_400,
            tombstone_secs: 7 * 86_400,
            sweep_interval_secs: 300,
            storage: StorageConfig::Filesystem {
                root: "data".into(),
            },
        }
    }
}

/// FCM HTTP v1 settings (task 18). Both variables or neither.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FcmConfig {
    /// Firebase project id (`SYNK_FCM_PROJECT_ID`).
    pub project_id: String,
    /// Service-account JSON key file (`SYNK_FCM_CREDENTIALS_PATH`). A secret: readable
    /// by the server user only; never in the repository.
    pub credentials_path: std::path::PathBuf,
}

/// Push wake-up settings (task 18; `crate::push`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PushConfig {
    /// FCM; `None` (the default) disables push: nothing is sent.
    pub fcm: Option<FcmConfig>,
    /// At most one wake per device in this many seconds
    /// (`SYNK_PUSH_MIN_INTERVAL_SECS`, default 30).
    pub min_interval_secs: i64,
}

impl Default for PushConfig {
    fn default() -> Self {
        Self {
            fcm: None,
            min_interval_secs: 30,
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
    /// Transfer reports older than this many days are deleted by the maintenance job
    /// (`SYNK_TRANSFER_REPORT_RETENTION_DAYS`, default 30; PLACEHOLDER, open product
    /// question).
    pub transfer_report_retention_days: i64,
    /// An unanswered username-recovery request is dropped after this many days
    /// (`SYNK_RECOVERY_TTL_DAYS`, default 14; PLACEHOLDER, open product question).
    pub recovery_ttl_days: i64,
    /// Open recovery requests allowed per username (`SYNK_RECOVERY_MAX_OPEN_PER_USERNAME`,
    /// default 5; PLACEHOLDER, open product question).
    pub recovery_max_open_per_username: i64,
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
    /// Hold store.
    pub holds: HoldConfig,
    /// Relay (task 8).
    pub relay: RelaySettings,
    /// Presence and events (task 8).
    pub presence: PresenceSettings,
    /// Push wake-up (task 18).
    pub push: PushConfig,
    /// New accounts start `pending` and need the administrator's approval
    /// (`SYNK_REQUIRE_APPROVAL`, default true); when false they start `approved`.
    pub require_approval: bool,
    /// The admin dashboard at `/admin`, enabled by `SYNK_ADMIN_PASSWORD` (only its
    /// Argon2id hash is kept). `None`: the `/admin` routes answer 404.
    pub admin: Option<crate::admin::AdminPassword>,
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
            transfer_report_retention_days: 30,
            recovery_ttl_days: 14,
            recovery_max_open_per_username: 5,
            invite_ttl_secs: 7 * 86_400,
            public_domain: None,
            job_interval_secs: 3600,
            max_body_bytes: 16 * 1024,
            trust_forwarded_for: false,
            rate_limits: RateLimits::default(),
            holds: HoldConfig::default(),
            relay: RelaySettings::default(),
            presence: PresenceSettings::default(),
            push: PushConfig::default(),
            require_approval: true,
            admin: None,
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
        set!(
            c.transfer_report_retention_days,
            "SYNK_TRANSFER_REPORT_RETENTION_DAYS",
            positive
        );
        set!(c.recovery_ttl_days, "SYNK_RECOVERY_TTL_DAYS", positive);
        set!(
            c.recovery_max_open_per_username,
            "SYNK_RECOVERY_MAX_OPEN_PER_USERNAME",
            positive
        );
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
        set!(
            rl.hold_create_device,
            "SYNK_RATE_HOLD_CREATE_PER_DEVICE",
            limit
        );
        set!(rl.holds_device, "SYNK_RATE_HOLDS_PER_DEVICE", limit);
        let h = &mut c.holds;
        set!(h.max_file_bytes, "SYNK_HOLD_MAX_FILE_BYTES", positive_into);
        set!(
            h.max_sender_bytes,
            "SYNK_HOLD_MAX_SENDER_BYTES",
            positive_into
        );
        set!(h.ttl_secs, "SYNK_HOLD_TTL_SECS", positive);
        set!(h.idle_secs, "SYNK_HOLD_IDLE_SECS", positive);
        set!(h.tombstone_secs, "SYNK_HOLD_TOMBSTONE_SECS", positive);
        set!(
            h.sweep_interval_secs,
            "SYNK_HOLD_SWEEP_INTERVAL_SECS",
            positive_into
        );
        h.storage = storage_config(&get)?;
        let rl = &mut c.rate_limits;
        set!(
            rl.presence_get_device,
            "SYNK_RATE_PRESENCE_GET_PER_DEVICE",
            limit
        );
        set!(
            rl.presence_put_device,
            "SYNK_RATE_PRESENCE_PUT_PER_DEVICE",
            limit
        );
        set!(
            rl.events_connect_device,
            "SYNK_RATE_EVENTS_CONNECT_PER_DEVICE",
            limit
        );
        set!(
            rl.relay_connect_key,
            "SYNK_RATE_RELAY_CONNECT_PER_KEY",
            limit
        );
        set!(rl.relay_connect_ip, "SYNK_RATE_RELAY_CONNECT_PER_IP", limit);
        set!(
            rl.push_token_device,
            "SYNK_RATE_PUSH_TOKEN_PER_DEVICE",
            limit
        );
        set!(rl.me_device, "SYNK_RATE_ME_PER_DEVICE", limit);
        set!(rl.admin_login_ip, "SYNK_RATE_ADMIN_LOGIN_PER_IP", limit);
        set!(
            rl.transfer_report_device,
            "SYNK_RATE_TRANSFER_REPORT_PER_DEVICE",
            limit
        );
        set!(
            rl.recover_challenge_ip,
            "SYNK_RATE_RECOVER_CHALLENGE_PER_IP",
            limit
        );
        set!(rl.recover_ip, "SYNK_RATE_RECOVER_PER_IP", limit);
        set!(
            rl.recover_status_ip,
            "SYNK_RATE_RECOVER_STATUS_PER_IP",
            limit
        );
        set!(c.require_approval, "SYNK_REQUIRE_APPROVAL", parse_bool);
        // The password itself is not kept: only its Argon2id hash (and never logged).
        if let Some(pw) = get("SYNK_ADMIN_PASSWORD").filter(|v| !v.is_empty()) {
            c.admin = Some(crate::admin::AdminPassword::new(&pw).context("SYNK_ADMIN_PASSWORD")?);
        }
        let r = &mut c.relay;
        set!(r.enabled, "SYNK_RELAY_ENABLED", parse_bool);
        set!(r.http_addr, "SYNK_RELAY_HTTP_ADDR", parse_from);
        set!(r.https_addr, "SYNK_RELAY_HTTPS_ADDR", some_addr);
        set!(r.quic_addr, "SYNK_RELAY_QUIC_ADDR", some_addr);
        r.cert = relay_cert(&get)?;
        set!(
            r.cert_reload_secs,
            "SYNK_RELAY_CERT_RELOAD_SECS",
            positive_into
        );
        set!(r.public_url, "SYNK_RELAY_PUBLIC_URL", relay_url);
        set!(
            r.client_rx_bytes_per_sec,
            "SYNK_RELAY_CLIENT_RX_BYTES_PER_SEC",
            optional_u32
        );
        set!(
            r.client_rx_burst_bytes,
            "SYNK_RELAY_CLIENT_RX_BURST_BYTES",
            optional_u32
        );
        set!(r.audit_secs, "SYNK_RELAY_AUDIT_SECS", positive_into);
        if (r.https_addr.is_some() || r.quic_addr.is_some()) && r.cert == RelayCert::None {
            return Err(anyhow!(
                "SYNK_RELAY_HTTPS_ADDR and SYNK_RELAY_QUIC_ADDR need SYNK_RELAY_CERT \
                 (self-signed or files)"
            ));
        }
        let p = &mut c.presence;
        set!(p.addr_ttl_secs, "SYNK_PRESENCE_ADDR_TTL_SECS", positive);
        set!(p.event_queue, "SYNK_EVENTS_QUEUE", positive_into);
        set!(
            p.events_per_device,
            "SYNK_EVENTS_MAX_PER_DEVICE",
            positive_into
        );
        set!(p.ping_interval, "SYNK_EVENTS_PING_SECS", seconds);
        set!(p.write_timeout, "SYNK_EVENTS_WRITE_TIMEOUT_SECS", seconds);
        c.push.fcm = fcm_config(&get)?;
        set!(
            c.push.min_interval_secs,
            "SYNK_PUSH_MIN_INTERVAL_SECS",
            positive
        );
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

/// `SYNK_HOLD_STORAGE` = `fs` (default; `SYNK_HOLD_FS_ROOT`, default `data`) or `s3`
/// (`SYNK_S3_*`; endpoint, bucket, and both credentials required).
fn storage_config(get: &impl Fn(&str) -> Option<String>) -> Result<StorageConfig> {
    let val = |k: &str| {
        get(k)
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
    };
    let need = |k: &str| val(k).ok_or_else(|| anyhow!("{k} is required with SYNK_HOLD_STORAGE=s3"));
    match val("SYNK_HOLD_STORAGE").as_deref().unwrap_or("fs") {
        "fs" => Ok(StorageConfig::Filesystem {
            root: val("SYNK_HOLD_FS_ROOT")
                .unwrap_or_else(|| "data".into())
                .into(),
        }),
        "s3" => {
            let flag = |k: &str, default: bool| -> Result<bool> {
                val(k).map_or(Ok(default), |v| {
                    parse_bool(&v).with_context(|| format!("{k}={v:?}"))
                })
            };
            Ok(StorageConfig::S3(S3Config {
                endpoint: need("SYNK_S3_ENDPOINT")?,
                region: val("SYNK_S3_REGION").unwrap_or_else(|| "us-east-1".into()),
                bucket: need("SYNK_S3_BUCKET")?,
                access_key_id: Secret(need("SYNK_S3_ACCESS_KEY_ID")?),
                secret_access_key: Secret(need("SYNK_S3_SECRET_ACCESS_KEY")?),
                path_style: flag("SYNK_S3_PATH_STYLE", true)?,
                allow_http: flag("SYNK_S3_ALLOW_HTTP", false)?,
                prefix: val("SYNK_S3_PREFIX").unwrap_or_else(|| "holds".into()),
            }))
        }
        other => Err(anyhow!("SYNK_HOLD_STORAGE={other:?}: expected fs or s3")),
    }
}

/// `SYNK_FCM_PROJECT_ID` and `SYNK_FCM_CREDENTIALS_PATH`: both (FCM on) or neither.
fn fcm_config(get: &impl Fn(&str) -> Option<String>) -> Result<Option<FcmConfig>> {
    let val = |k: &str| {
        get(k)
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
    };
    match (val("SYNK_FCM_PROJECT_ID"), val("SYNK_FCM_CREDENTIALS_PATH")) {
        (None, None) => Ok(None),
        (Some(project_id), Some(path)) => {
            let ok = project_id.len() <= 64
                && project_id
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
            if !ok {
                return Err(anyhow!(
                    "SYNK_FCM_PROJECT_ID: expected a Firebase project id such as synk-12345"
                ));
            }
            Ok(Some(FcmConfig {
                project_id,
                credentials_path: path.into(),
            }))
        }
        _ => Err(anyhow!(
            "SYNK_FCM_PROJECT_ID and SYNK_FCM_CREDENTIALS_PATH must be set together"
        )),
    }
}

fn limit(v: &str) -> Result<Limit> {
    v.parse::<Limit>().map_err(|e| anyhow!(e))
}

/// `SYNK_RELAY_CERT` = `none` (default), `self-signed`, or `files` (with
/// `SYNK_RELAY_CERT_PATH` and `SYNK_RELAY_KEY_PATH`).
fn relay_cert(get: &impl Fn(&str) -> Option<String>) -> Result<RelayCert> {
    let val = |k: &str| {
        get(k)
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
    };
    match val("SYNK_RELAY_CERT").as_deref().unwrap_or("none") {
        "none" => Ok(RelayCert::None),
        "self-signed" => Ok(RelayCert::SelfSigned),
        "files" => {
            let need = |k: &str| {
                val(k)
                    .map(std::path::PathBuf::from)
                    .ok_or_else(|| anyhow!("{k} is required with SYNK_RELAY_CERT=files"))
            };
            Ok(RelayCert::Files {
                cert: need("SYNK_RELAY_CERT_PATH")?,
                key: need("SYNK_RELAY_KEY_PATH")?,
            })
        }
        other => Err(anyhow!(
            "SYNK_RELAY_CERT={other:?}: expected none, self-signed, or files"
        )),
    }
}

/// An `http(s)://` URL without spaces, at most 512 bytes.
fn relay_url(v: &str) -> Result<Option<String>> {
    let ok = v.len() <= 512
        && (v.starts_with("https://") || v.starts_with("http://"))
        && !v.chars().any(|c| c.is_whitespace() || c.is_control());
    if !ok {
        return Err(anyhow!(
            "expected an http(s) URL such as https://relay.example.com"
        ));
    }
    Ok(Some(v.to_owned()))
}

/// A socket address (`ip:port`).
fn some_addr(v: &str) -> Result<Option<SocketAddr>> {
    parse_from(v).map(Some)
}

/// A positive number, or `off` for none.
fn optional_u32(v: &str) -> Result<Option<u32>> {
    if v.eq_ignore_ascii_case("off") {
        return Ok(None);
    }
    positive_into(v).map(Some)
}

/// Whole seconds (positive).
fn seconds(v: &str) -> Result<std::time::Duration> {
    positive_into(v).map(std::time::Duration::from_secs)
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
    fn push_is_off_by_default_and_needs_both_fcm_settings() {
        let db = ("SYNK_DATABASE_URL", "postgres://x");
        let c = Config::from_lookup(lookup(&[db])).expect("config");
        assert_eq!(c.push, PushConfig::default());
        assert!(
            Config::from_lookup(lookup(&[db, ("SYNK_FCM_PROJECT_ID", "synk-1")])).is_err(),
            "project without credentials"
        );
        assert!(
            Config::from_lookup(lookup(&[db, ("SYNK_FCM_CREDENTIALS_PATH", "/x.json")])).is_err(),
            "credentials without project"
        );
        assert!(
            Config::from_lookup(lookup(&[
                db,
                ("SYNK_FCM_PROJECT_ID", "Bad Id"),
                ("SYNK_FCM_CREDENTIALS_PATH", "/x.json"),
            ]))
            .is_err()
        );
        let c = Config::from_lookup(lookup(&[
            db,
            ("SYNK_FCM_PROJECT_ID", "synk-1"),
            ("SYNK_FCM_CREDENTIALS_PATH", "/etc/synk/fcm.json"),
            ("SYNK_PUSH_MIN_INTERVAL_SECS", "60"),
        ]))
        .expect("config");
        assert_eq!(
            c.push,
            PushConfig {
                fcm: Some(FcmConfig {
                    project_id: "synk-1".into(),
                    credentials_path: "/etc/synk/fcm.json".into(),
                }),
                min_interval_secs: 60,
            }
        );
    }

    #[test]
    fn approval_and_admin_settings() {
        let db = ("SYNK_DATABASE_URL", "postgres://x");
        let c = Config::from_lookup(lookup(&[db])).expect("config");
        assert!(c.require_approval, "approval is required by default");
        assert!(c.admin.is_none(), "no dashboard without a password");
        assert_eq!(c.rate_limits.admin_login_ip, Limit::per_minute(5));
        let c = Config::from_lookup(lookup(&[
            db,
            ("SYNK_REQUIRE_APPROVAL", "false"),
            ("SYNK_ADMIN_PASSWORD", "correct horse"),
        ]))
        .expect("config");
        assert!(!c.require_approval);
        let admin = c.admin.expect("dashboard enabled");
        assert!(admin.verify("correct horse"));
        assert!(!admin.verify("wrong"));
        // Only the hash is kept, and Debug shows neither.
        let debug = format!("{admin:?}");
        assert!(!debug.contains("correct horse") && !debug.contains("$argon2"));
        assert!(Config::from_lookup(lookup(&[db, ("SYNK_REQUIRE_APPROVAL", "maybe")])).is_err());
    }

    #[test]
    fn recovery_settings() {
        let db = ("SYNK_DATABASE_URL", "postgres://x");
        let c = Config::from_lookup(lookup(&[db])).expect("config");
        assert_eq!(
            (c.recovery_ttl_days, c.recovery_max_open_per_username),
            (14, 5)
        );
        let c = Config::from_lookup(lookup(&[
            db,
            ("SYNK_RECOVERY_TTL_DAYS", "3"),
            ("SYNK_RECOVERY_MAX_OPEN_PER_USERNAME", "2"),
            ("SYNK_RATE_RECOVER_PER_IP", "1/min"),
        ]))
        .expect("config");
        assert_eq!(
            (c.recovery_ttl_days, c.recovery_max_open_per_username),
            (3, 2)
        );
        assert_eq!(c.rate_limits.recover_ip, Limit::per_minute(1));
        assert!(Config::from_lookup(lookup(&[db, ("SYNK_RECOVERY_TTL_DAYS", "0")])).is_err());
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
    fn hold_settings() {
        let c =
            Config::from_lookup(lookup(&[("SYNK_DATABASE_URL", "postgres://x")])).expect("config");
        assert_eq!(c.holds, HoldConfig::default());
        assert_eq!(c.holds.max_file_bytes, 5_000_000_000);
        assert_eq!(c.holds.max_sender_bytes, 20_000_000_000);
        assert_eq!(c.rate_limits.hold_create_device, Limit::per_hour(30));

        let c = Config::from_lookup(lookup(&[
            ("SYNK_DATABASE_URL", "postgres://x"),
            ("SYNK_HOLD_MAX_FILE_BYTES", "1000"),
            ("SYNK_HOLD_STORAGE", "s3"),
            ("SYNK_S3_ENDPOINT", "https://ewr1.vultrobjects.com"),
            ("SYNK_S3_BUCKET", "synk-holds"),
            ("SYNK_S3_ACCESS_KEY_ID", "AKID"),
            ("SYNK_S3_SECRET_ACCESS_KEY", "very-secret"),
        ]))
        .expect("config");
        assert_eq!(c.holds.max_file_bytes, 1000);
        let StorageConfig::S3(s3) = &c.holds.storage else {
            panic!("expected s3");
        };
        assert!(s3.path_style && !s3.allow_http);
        assert_eq!(s3.prefix, "holds");
        assert!(!format!("{c:?}").contains("very-secret"));

        for pairs in [
            &[("SYNK_HOLD_STORAGE", "s3")][..],
            &[("SYNK_HOLD_STORAGE", "gcs")][..],
            &[("SYNK_HOLD_MAX_SENDER_BYTES", "0")][..],
        ] {
            let mut all = vec![("SYNK_DATABASE_URL", "postgres://x")];
            all.extend_from_slice(pairs);
            assert!(Config::from_lookup(lookup(&all)).is_err(), "{pairs:?}");
        }
    }

    #[test]
    fn relay_and_presence_settings() {
        let c =
            Config::from_lookup(lookup(&[("SYNK_DATABASE_URL", "postgres://x")])).expect("config");
        assert_eq!(c.relay, RelaySettings::default());
        assert_eq!(c.presence, PresenceSettings::default());
        assert_eq!(c.rate_limits.presence_get_device, Limit::per_minute(60));

        let c = Config::from_lookup(lookup(&[
            ("SYNK_DATABASE_URL", "postgres://x"),
            ("SYNK_RELAY_HTTP_ADDR", "127.0.0.1:3340"),
            ("SYNK_RELAY_QUIC_ADDR", "0.0.0.0:7842"),
            ("SYNK_RELAY_CERT", "files"),
            ("SYNK_RELAY_CERT_PATH", "/etc/synk/relay.crt"),
            ("SYNK_RELAY_KEY_PATH", "/etc/synk/relay.key"),
            ("SYNK_RELAY_PUBLIC_URL", "https://relay.synk.example"),
            ("SYNK_RELAY_CLIENT_RX_BYTES_PER_SEC", "off"),
            ("SYNK_EVENTS_PING_SECS", "15"),
            ("SYNK_RATE_RELAY_CONNECT_PER_KEY", "5/min"),
        ]))
        .expect("config");
        assert_eq!(c.relay.quic_addr.map(|a| a.port()), Some(7842));
        assert_eq!(c.relay.https_addr, None);
        assert_eq!(
            c.relay.cert,
            RelayCert::Files {
                cert: "/etc/synk/relay.crt".into(),
                key: "/etc/synk/relay.key".into(),
            }
        );
        assert_eq!(
            c.relay.public_url.as_deref(),
            Some("https://relay.synk.example")
        );
        assert_eq!(c.relay.client_rx_bytes_per_sec, None);
        assert_eq!(c.presence.ping_interval.as_secs(), 15);
        assert_eq!(c.rate_limits.relay_connect_key, Limit::per_minute(5));

        for pairs in [
            // QUIC address discovery and HTTPS need a certificate.
            &[("SYNK_RELAY_QUIC_ADDR", "0.0.0.0:7842")][..],
            &[("SYNK_RELAY_HTTPS_ADDR", "0.0.0.0:443")][..],
            &[("SYNK_RELAY_CERT", "files")][..],
            &[("SYNK_RELAY_CERT", "acme")][..],
            &[("SYNK_RELAY_PUBLIC_URL", "relay.example")][..],
            &[("SYNK_EVENTS_QUEUE", "0")][..],
        ] {
            let mut all = vec![("SYNK_DATABASE_URL", "postgres://x")];
            all.extend_from_slice(pairs);
            assert!(Config::from_lookup(lookup(&all)).is_err(), "{pairs:?}");
        }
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
