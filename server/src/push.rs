//! Push wake-up for held files (task 18; PROTOCOL §8.2 "Push"; synk-server skill
//! "Push").
//!
//! When a hold becomes ready ([`crate::routes`] `complete`) and the receiver has no open
//! `/v1/events` connection, [`wake`] sends one high-priority data message to the
//! receiver's registered token. The message carries only [`WAKE_DATA`] (`{"t":"hold"}`):
//! no hold id, name, size, or username. The app wakes, its link reconnects, and it lists
//! its holds itself (`GET /v1/holds?role=receiver`).
//!
//! - At most one wake per device per `SYNK_PUSH_MIN_INTERVAL_SECS` (default 30 s, held
//!   in memory: one instance). The holds of a burst are all fetched by the one wake.
//! - A token the push service reports as no longer valid (`UNREGISTERED`, 404) is
//!   deleted.
//! - The sender is a [`PushSender`]: [`NoopPushSender`] when FCM is not configured (the
//!   default; nothing is sent and no token is read), or [`FcmSender`] (FCM HTTP v1 with
//!   a service-account key, OAuth 2.0 JWT bearer grant signed with `ring`).
//!
//! Tokens, access tokens, and the service-account key are secrets: never logged.

use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use data_encoding::{BASE64, BASE64URL_NOPAD};
use ring::rand::SystemRandom;
use ring::signature::{RSA_PKCS1_SHA256, RsaKeyPair};
use serde::Deserialize;
use synk_proto::api::PushPlatform;

use crate::db;
use crate::state::AppState;

/// The only data a wake message carries.
pub const WAKE_DATA: (&str, &str) = ("t", "hold");

/// What the push service answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PushOutcome {
    /// Accepted for delivery.
    Sent,
    /// The token is no longer valid (app uninstalled, token rotated, other project):
    /// delete it.
    Unregistered,
    /// Anything else (network, 5xx, quota, our credentials): try again next time.
    Failed,
}

/// Boxed future returned by [`PushSender::send_wake`].
pub type SendFuture<'a> = Pin<Box<dyn Future<Output = PushOutcome> + Send + 'a>>;

/// Sends a wake message to one token.
pub trait PushSender: Send + Sync + fmt::Debug + 'static {
    /// False for [`NoopPushSender`]: [`wake`] then does nothing at all.
    fn enabled(&self) -> bool {
        true
    }

    /// Sends [`WAKE_DATA`] as a high-priority data message to `token`.
    fn send_wake<'a>(&'a self, platform: PushPlatform, token: &'a str) -> SendFuture<'a>;
}

/// Sends nothing (push not configured).
#[derive(Debug, Clone, Copy, Default)]
pub struct NoopPushSender;

impl PushSender for NoopPushSender {
    fn enabled(&self) -> bool {
        false
    }

    fn send_wake<'a>(&'a self, _platform: PushPlatform, _token: &'a str) -> SendFuture<'a> {
        Box::pin(async { PushOutcome::Failed })
    }
}

/// The state's push part: the sender and the per-device rate limit.
pub struct Push {
    sender: RwLock<Arc<dyn PushSender>>,
    /// `devices.id` → when it was last woken (Unix seconds).
    last: Mutex<HashMap<i64, i64>>,
}

impl fmt::Debug for Push {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Push")
            .field("sender", &self.sender())
            .finish_non_exhaustive()
    }
}

impl Default for Push {
    fn default() -> Self {
        Self::new(Arc::new(NoopPushSender))
    }
}

impl Push {
    /// Push through `sender`.
    pub fn new(sender: Arc<dyn PushSender>) -> Self {
        Self {
            sender: RwLock::new(sender),
            last: Mutex::default(),
        }
    }

    /// The current sender.
    pub fn sender(&self) -> Arc<dyn PushSender> {
        self.sender
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Replaces the sender (start-up and tests).
    pub fn set_sender(&self, sender: Arc<dyn PushSender>) {
        *self.sender.write().unwrap_or_else(PoisonError::into_inner) = sender;
    }

    /// Takes `device`'s wake slot at `now` if its last wake is at least `min_interval`
    /// seconds ago.
    fn take_slot(&self, device: i64, now: i64, min_interval: i64) -> bool {
        let mut last = self.last.lock().unwrap_or_else(PoisonError::into_inner);
        if last.len() > 10_000 {
            last.retain(|_, t| now - *t < min_interval);
        }
        match last.get(&device) {
            Some(t) if now - *t < min_interval => false,
            _ => {
                last.insert(device, now);
                true
            }
        }
    }
}

/// Why [`wake_now`] did or did not send.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WakeResult {
    /// Push is not configured.
    Disabled,
    /// The device has an open event connection: it hears `HoldReady` there.
    Connected,
    /// Woken less than the minimum interval ago.
    RateLimited,
    /// The device registered no token.
    NoToken,
    /// Sent (with the push service's answer).
    Sent(PushOutcome),
}

/// Wakes `device` in the background (see [`wake_now`]). Never blocks the caller.
pub fn wake(state: &AppState, device: i64) {
    if !state.push.sender().enabled() || state.events.is_connected(device) {
        return;
    }
    let state = state.clone();
    tokio::spawn(async move {
        wake_now(&state, device).await;
    });
}

/// Sends one wake message to `device` unless push is off, the device is connected, it
/// was woken within the minimum interval, or it has no token. A token the push service
/// rejects for good is deleted. Transient failures are retried twice (2 s, then 4 s).
pub async fn wake_now(state: &AppState, device: i64) -> WakeResult {
    let sender = state.push.sender();
    if !sender.enabled() {
        return WakeResult::Disabled;
    }
    if state.events.is_connected(device) {
        return WakeResult::Connected;
    }
    if !state
        .push
        .take_slot(device, state.now(), state.config.push.min_interval_secs)
    {
        tracing::debug!(device_id = device, "push skipped: woken recently");
        return WakeResult::RateLimited;
    }
    let row = match db::push_tokens::of_device(&state.db, device).await {
        Ok(Some(row)) => row,
        Ok(None) => return WakeResult::NoToken,
        Err(e) => {
            tracing::warn!(
                device_id = device,
                kind = crate::error::db_error_kind(&e),
                "push token lookup failed"
            );
            return WakeResult::Sent(PushOutcome::Failed);
        }
    };
    let mut outcome = PushOutcome::Failed;
    for (attempt, pause) in [0u64, 2, 4].into_iter().enumerate() {
        if pause > 0 {
            tokio::time::sleep(Duration::from_secs(pause)).await;
            // It may have connected meanwhile.
            if state.events.is_connected(device) {
                return WakeResult::Connected;
            }
        }
        outcome = sender.send_wake(row.platform, &row.token).await;
        if outcome != PushOutcome::Failed {
            break;
        }
        tracing::info!(device_id = device, attempt, "push not accepted; retrying");
    }
    match outcome {
        PushOutcome::Sent => tracing::info!(device_id = device, "push wake sent"),
        PushOutcome::Unregistered => {
            tracing::info!(device_id = device, "push token no longer valid; deleted");
            if let Err(e) = db::push_tokens::delete_token(&state.db, device, &row.token).await {
                tracing::warn!(
                    device_id = device,
                    kind = crate::error::db_error_kind(&e),
                    "deleting an invalid push token failed"
                );
            }
        }
        PushOutcome::Failed => tracing::warn!(device_id = device, "push wake failed"),
    }
    WakeResult::Sent(outcome)
}

// ---- FCM HTTP v1 ----

/// The OAuth scope FCM needs.
const FCM_SCOPE: &str = "https://www.googleapis.com/auth/firebase.messaging";
/// Default token endpoint (the service-account file names its own).
const GOOGLE_TOKEN_URI: &str = "https://oauth2.googleapis.com/token";
/// FCM HTTP v1 base.
const FCM_BASE: &str = "https://fcm.googleapis.com";

/// The fields of a Google service-account key file that are used.
#[derive(Deserialize)]
struct ServiceAccountFile {
    client_email: String,
    private_key: String,
    #[serde(default)]
    private_key_id: Option<String>,
    #[serde(default)]
    token_uri: Option<String>,
}

/// FCM over HTTP v1 (`POST /v1/projects/{project}/messages:send`).
pub struct FcmSender {
    project_id: String,
    client_email: String,
    key_id: Option<String>,
    token_uri: String,
    key: RsaKeyPair,
    base: String,
    http: reqwest::Client,
    /// Cached OAuth access token (secret) and when to stop using it.
    access: tokio::sync::Mutex<Option<(String, i64)>>,
}

impl fmt::Debug for FcmSender {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FcmSender")
            .field("project_id", &self.project_id)
            .finish_non_exhaustive()
    }
}

impl FcmSender {
    /// Reads the service-account JSON at `credentials` (a secret: readable by the
    /// server user only) for Firebase project `project_id`.
    pub fn from_file(project_id: &str, credentials: &Path) -> Result<Self> {
        let raw = std::fs::read(credentials)
            .with_context(|| format!("reading {}", credentials.display()))?;
        Self::from_json(project_id, &raw)
    }

    /// [`Self::from_file`] from the file's bytes.
    pub fn from_json(project_id: &str, json: &[u8]) -> Result<Self> {
        // The parse error could quote the file; say only that it is malformed.
        let file: ServiceAccountFile = serde_json::from_slice(json)
            .map_err(|_| anyhow!("the FCM credentials are not a service-account JSON key"))?;
        let der = pem_pkcs8(&file.private_key)?;
        let key = RsaKeyPair::from_pkcs8(&der)
            .map_err(|_| anyhow!("the service-account private key is not an RSA PKCS#8 key"))?;
        // reqwest is built without a bundled TLS provider; use ring like the rest of
        // the server. A provider installed earlier wins.
        let _ = rustls::crypto::ring::default_provider().install_default();
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .build()
            .context("building the FCM HTTP client")?;
        Ok(Self {
            project_id: project_id.to_owned(),
            client_email: file.client_email,
            key_id: file.private_key_id,
            token_uri: file
                .token_uri
                .filter(|u| u.starts_with("https://"))
                .unwrap_or_else(|| GOOGLE_TOKEN_URI.to_owned()),
            key,
            base: FCM_BASE.to_owned(),
            http,
            access: tokio::sync::Mutex::new(None),
        })
    }

    fn now() -> i64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
    }

    /// The signed JWT for the OAuth 2.0 JWT bearer grant (RFC 7523).
    fn assertion(&self, now: i64) -> Result<String> {
        let mut header = serde_json::json!({ "alg": "RS256", "typ": "JWT" });
        if let Some(kid) = &self.key_id {
            header["kid"] = serde_json::Value::String(kid.clone());
        }
        let claims = serde_json::json!({
            "iss": self.client_email,
            "scope": FCM_SCOPE,
            "aud": self.token_uri,
            "iat": now,
            "exp": now + 3600,
        });
        let signing_input = format!(
            "{}.{}",
            BASE64URL_NOPAD.encode(header.to_string().as_bytes()),
            BASE64URL_NOPAD.encode(claims.to_string().as_bytes())
        );
        let mut sig = vec![0; self.key.public().modulus_len()];
        self.key
            .sign(
                &RSA_PKCS1_SHA256,
                &SystemRandom::new(),
                signing_input.as_bytes(),
                &mut sig,
            )
            .map_err(|_| anyhow!("signing the OAuth assertion failed"))?;
        Ok(format!("{signing_input}.{}", BASE64URL_NOPAD.encode(&sig)))
    }

    /// A valid access token, fetched again a minute before it expires.
    async fn access_token(&self) -> Result<String> {
        let mut cached = self.access.lock().await;
        let now = Self::now();
        if let Some((token, until)) = cached.as_ref()
            && *until > now
        {
            return Ok(token.clone());
        }
        let body = format!(
            "grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Ajwt-bearer&assertion={}",
            self.assertion(now)?
        );
        let res = self
            .http
            .post(&self.token_uri)
            .header("content-type", "application/x-www-form-urlencoded")
            .body(body)
            .send()
            .await
            .map_err(|_| anyhow!("OAuth token request failed"))?;
        let status = res.status();
        if !status.is_success() {
            return Err(anyhow!("OAuth token request answered {status}"));
        }
        #[derive(Deserialize)]
        struct TokenResponse {
            access_token: String,
            #[serde(default)]
            expires_in: Option<i64>,
        }
        let t: TokenResponse = res
            .json()
            .await
            .map_err(|_| anyhow!("OAuth token response unreadable"))?;
        let until = now + t.expires_in.unwrap_or(3600).clamp(120, 3600) - 60;
        *cached = Some((t.access_token.clone(), until));
        Ok(t.access_token)
    }

    async fn send(&self, token: &str) -> PushOutcome {
        let access = match self.access_token().await {
            Ok(a) => a,
            Err(e) => {
                tracing::warn!(error = %e, "FCM authorisation failed");
                return PushOutcome::Failed;
            }
        };
        let url = format!(
            "{}/v1/projects/{}/messages:send",
            self.base, self.project_id
        );
        let res = self
            .http
            .post(url)
            .bearer_auth(access)
            .json(&fcm_message(token))
            .send()
            .await;
        let res = match res {
            Ok(r) => r,
            Err(_) => {
                tracing::warn!("FCM request failed (network)");
                return PushOutcome::Failed;
            }
        };
        let status = res.status().as_u16();
        let body = if status == 200 {
            String::new()
        } else {
            res.text().await.unwrap_or_default()
        };
        let outcome = classify_fcm(status, &body);
        if matches!(status, 401 | 403) && outcome == PushOutcome::Failed {
            // Our access token may have been revoked: fetch a new one next time.
            *self.access.lock().await = None;
        }
        if status != 200 {
            // The status and FCM's error code only; never the body or the token.
            tracing::info!(status, code = fcm_error_code(&body), "FCM answered");
        }
        outcome
    }
}

impl PushSender for FcmSender {
    fn send_wake<'a>(&'a self, platform: PushPlatform, token: &'a str) -> SendFuture<'a> {
        Box::pin(async move {
            match platform {
                PushPlatform::AndroidFcm => self.send(token).await,
            }
        })
    }
}

/// The FCM v1 request body: a high-priority data message carrying only [`WAKE_DATA`].
/// No `notification` block, so nothing is shown by the push itself.
pub fn fcm_message(token: &str) -> serde_json::Value {
    serde_json::json!({
        "message": {
            "token": token,
            "data": { WAKE_DATA.0: WAKE_DATA.1 },
            "android": {
                "priority": "HIGH",
                "ttl": "86400s",
                "collapse_key": "hold",
            },
        }
    })
}

/// FCM's `errorCode` from an error body (`error.details[].errorCode`), else its
/// `error.status`; a fixed vocabulary, safe to log.
fn fcm_error_code(body: &str) -> &'static str {
    const CODES: [&str; 9] = [
        "UNREGISTERED",
        "SENDER_ID_MISMATCH",
        "INVALID_ARGUMENT",
        "QUOTA_EXCEEDED",
        "UNAVAILABLE",
        "INTERNAL",
        "THIRD_PARTY_AUTH_ERROR",
        "PERMISSION_DENIED",
        "UNAUTHENTICATED",
    ];
    CODES
        .into_iter()
        .find(|c| body.contains(&format!("\"{c}\"")))
        .unwrap_or("")
}

/// Maps an FCM v1 answer to an outcome.
pub fn classify_fcm(status: u16, body: &str) -> PushOutcome {
    match (status, fcm_error_code(body)) {
        (200, _) => PushOutcome::Sent,
        (404, _) | (_, "UNREGISTERED" | "SENDER_ID_MISMATCH") => PushOutcome::Unregistered,
        _ => PushOutcome::Failed,
    }
}

/// DER bytes of a `-----BEGIN PRIVATE KEY-----` PEM block.
fn pem_pkcs8(pem: &str) -> Result<Vec<u8>> {
    const BEGIN: &str = "-----BEGIN PRIVATE KEY-----";
    const END: &str = "-----END PRIVATE KEY-----";
    let start = pem
        .find(BEGIN)
        .ok_or_else(|| anyhow!("the service-account private key is not a PKCS#8 PEM"))?
        + BEGIN.len();
    let end = pem[start..]
        .find(END)
        .ok_or_else(|| anyhow!("the service-account private key PEM is cut off"))?
        + start;
    let b64: String = pem[start..end]
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    BASE64
        .decode(b64.as_bytes())
        .map_err(|_| anyhow!("the service-account private key PEM is not base64"))
}

/// The sender for `config`: FCM when configured, otherwise [`NoopPushSender`].
pub fn sender_from_config(config: &crate::config::PushConfig) -> Result<Arc<dyn PushSender>> {
    match &config.fcm {
        Some(fcm) => {
            let s = FcmSender::from_file(&fcm.project_id, &fcm.credentials_path)
                .context("SYNK_FCM_CREDENTIALS_PATH")?;
            tracing::info!(project = %fcm.project_id, "push: FCM enabled");
            Ok(Arc::new(s))
        }
        None => {
            tracing::info!("push: not configured (SYNK_FCM_PROJECT_ID unset); no wake-ups");
            Ok(Arc::new(NoopPushSender))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wake_message_carries_only_the_signal() {
        let m = fcm_message("tok");
        assert_eq!(m["message"]["data"], serde_json::json!({ "t": "hold" }));
        assert_eq!(m["message"]["android"]["priority"], "HIGH");
        assert!(m["message"].get("notification").is_none());
        assert_eq!(
            m["message"].as_object().map(|o| o.len()),
            Some(3),
            "token, data, android only"
        );
    }

    #[test]
    fn fcm_answers_are_classified() {
        assert_eq!(classify_fcm(200, ""), PushOutcome::Sent);
        assert_eq!(classify_fcm(404, ""), PushOutcome::Unregistered);
        let unregistered = r#"{"error":{"code":404,"status":"NOT_FOUND","details":[{"@type":"type.googleapis.com/google.firebase.fcm.v1.FcmError","errorCode":"UNREGISTERED"}]}}"#;
        assert_eq!(classify_fcm(404, unregistered), PushOutcome::Unregistered);
        let mismatch = r#"{"error":{"details":[{"errorCode":"SENDER_ID_MISMATCH"}]}}"#;
        assert_eq!(classify_fcm(403, mismatch), PushOutcome::Unregistered);
        assert_eq!(classify_fcm(429, ""), PushOutcome::Failed);
        assert_eq!(classify_fcm(503, ""), PushOutcome::Failed);
        assert_eq!(
            classify_fcm(400, r#"{"error":{"status":"INVALID_ARGUMENT"}}"#),
            PushOutcome::Failed
        );
        assert_eq!(fcm_error_code(unregistered), "UNREGISTERED");
    }

    #[test]
    fn rate_limit_is_per_device() {
        let p = Push::default();
        assert!(p.take_slot(1, 100, 30));
        assert!(!p.take_slot(1, 129, 30));
        assert!(p.take_slot(2, 129, 30));
        assert!(p.take_slot(1, 130, 30));
    }

    #[test]
    fn bad_credentials_are_refused_without_quoting_them() {
        let e = FcmSender::from_json("p", b"{not json").expect_err("not json");
        assert!(!e.to_string().contains("not json"));
        let file = serde_json::json!({
            "client_email": "x@y.iam.gserviceaccount.com",
            "private_key": "-----BEGIN PRIVATE KEY-----\nAAAA\n-----END PRIVATE KEY-----\n",
        });
        let e = FcmSender::from_json("p", file.to_string().as_bytes()).expect_err("bad key");
        assert!(e.to_string().contains("RSA"), "{e}");
        assert!(pem_pkcs8("no pem").is_err());
    }

    #[tokio::test]
    async fn noop_sender_is_disabled() {
        assert!(!NoopPushSender.enabled());
        assert_eq!(
            NoopPushSender
                .send_wake(PushPlatform::AndroidFcm, "t")
                .await,
            PushOutcome::Failed
        );
    }
}
