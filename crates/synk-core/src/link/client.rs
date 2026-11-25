//! Typed HTTPS + JSON client for the Synk server API (`docs/PROTOCOL.md` §8) and the
//! `/v1/events` WebSocket.
//!
//! - Every request carries `synk-protocol: 1`; authenticated ones `Authorization:
//!   Bearer <session>`. Tokens never go in a URL.
//! - Non-2xx answers become [`ApiCallError::Api`] with the server's `ApiError`.
//! - Transient failures are retried with backoff ([`RetryPolicy`]): connection
//!   failures always (nothing reached the server), `429 rate_limited` after its
//!   `retry_after_secs`, and timeouts and 5xx only for requests that are safe to repeat.
//! - TLS: rustls with ring, roots per [`TlsRoots`]. No OpenSSL.
//!
//! The session itself (login, transparent re-login) is [`super::ServerLink`]'s job.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use serde::Serialize;
use serde::de::DeserializeOwned;
use synk_proto::PROTOCOL_VERSION;
use synk_proto::api::{
    AcceptInviteResponse, AddContactRequest, AddContactResponse, ApiError, ApiErrorCode,
    ChallengeResponse, ContactList, CreateHoldRequest, CreateInviteResponse, HoldDeliveredRequest,
    HoldList, HoldStatus, InviteList, InvitePreview, InviteTokenRequest, LoginChallengeRequest,
    LoginRequest, MeResponse, OCTET_STREAM, PROTOCOL_HEADER, PeerAddr, PresenceResponse,
    PublishPresenceRequest, PushTokenRequest, RecoverClaim, RecoverRequest, RecoverResponse,
    RecoverStatusResponse, RegisterChallengeRequest, RegisterRequest, RemoveContactRequest,
    RotateCertRequest, ServerEvent, SessionResponse, TransferReportRequest, paths,
};
use synk_proto::identity::DeviceKey;
use synk_proto::ids::{HoldId, InviteId, InviteToken, SessionToken};

/// Which certificate authorities the client trusts for the server.
#[derive(Clone, Default)]
pub enum TlsRoots {
    /// Mozilla's roots compiled in (`webpki-roots`), like iroh's relay client. Works
    /// everywhere without platform set-up; the default.
    #[default]
    Embedded,
    /// The operating system's verifier (`rustls-platform-verifier`): trusts CAs the
    /// user or administrator installed. On Android it needs the platform layer's JNI
    /// initialisation first.
    System,
    /// Only these roots (DER), e.g. a development CA.
    Custom(Vec<Vec<u8>>),
}

impl fmt::Debug for TlsRoots {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TlsRoots::Embedded => f.write_str("Embedded"),
            TlsRoots::System => f.write_str("System"),
            TlsRoots::Custom(c) => write!(f, "Custom({} roots)", c.len()),
        }
    }
}

/// Retry timing for one API call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryPolicy {
    /// Attempts in total (1 = no retry).
    pub attempts: u32,
    /// First delay; doubles per attempt.
    pub min_delay: Duration,
    /// Longest delay between attempts.
    pub max_delay: Duration,
    /// Longest `retry_after` honoured; a longer one is returned as the error instead.
    pub max_retry_after: Duration,
    /// Time allowed for one request.
    pub request_timeout: Duration,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            attempts: 4,
            min_delay: Duration::from_millis(500),
            max_delay: Duration::from_secs(8),
            max_retry_after: Duration::from_secs(60),
            request_timeout: Duration::from_secs(30),
        }
    }
}

/// A failed API call. Messages never contain tokens, keys, or signatures.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ApiCallError {
    /// The server answered with an `ApiError`.
    #[error("server answered {status} {code:?}{}", fmt_message(.message))]
    Api {
        /// HTTP status.
        status: u16,
        /// Machine-readable code.
        code: ApiErrorCode,
        /// The server's detail text (no secrets).
        message: String,
        /// For `rate_limited`.
        retry_after_secs: Option<u32>,
    },
    /// The server could not be reached, or the connection broke.
    #[error("cannot reach the server: {0}")]
    Network(String),
    /// The server answered something this client does not understand.
    #[error("unexpected server response: {0}")]
    Protocol(String),
}

fn fmt_message(m: &str) -> String {
    if m.is_empty() {
        String::new()
    } else {
        format!(": {m}")
    }
}

impl ApiCallError {
    /// The server's error code, if it answered with one.
    pub fn code(&self) -> Option<ApiErrorCode> {
        match self {
            ApiCallError::Api { code, .. } => Some(*code),
            _ => None,
        }
    }

    /// HTTP status, if the server answered.
    pub fn status(&self) -> Option<u16> {
        match self {
            ApiCallError::Api { status, .. } => Some(*status),
            _ => None,
        }
    }

    /// True when trying again later may succeed (network, rate limit, server trouble).
    pub fn is_transient(&self) -> bool {
        match self {
            ApiCallError::Network(_) => true,
            ApiCallError::Api { code, status, .. } => {
                matches!(code, ApiErrorCode::RateLimited | ApiErrorCode::Internal) || *status >= 500
            }
            ApiCallError::Protocol(_) => false,
        }
    }

    /// True for `403 not_approved` (the account is pending, rejected, or disabled).
    pub fn is_not_approved(&self) -> bool {
        self.code() == Some(ApiErrorCode::NotApproved)
    }

    /// True for `401 unauthorized` (missing or expired session, refused signature).
    pub fn is_unauthorized(&self) -> bool {
        self.code() == Some(ApiErrorCode::Unauthorized)
    }

    fn from_api(status: u16, e: ApiError) -> Self {
        ApiCallError::Api {
            status,
            code: e.code,
            message: e.message,
            retry_after_secs: e.retry_after_secs,
        }
    }

    /// A non-2xx answer without an `ApiError` body (a proxy, usually).
    fn from_bare_status(status: u16) -> Self {
        if status >= 500 {
            ApiCallError::Api {
                status,
                code: ApiErrorCode::Internal,
                message: format!("HTTP {status}"),
                retry_after_secs: None,
            }
        } else {
            ApiCallError::Protocol(format!("HTTP {status} without an error body"))
        }
    }
}

/// Whether a request may be sent again when it may already have reached the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Repeat {
    /// Repeating it has the same effect (reads, idempotent writes).
    Safe,
    /// Repeating it could act twice or fail (single-use challenges, creates).
    Once,
}

/// One HTTP failure, classified for the retry loop.
enum Attempt {
    /// Nothing reached the server (connect failed): always safe to retry.
    NotSent(String),
    /// The request may have reached the server.
    MaybeSent(String),
    /// The server answered.
    Answered(ApiCallError),
}

/// Client for one server base URL (for example `https://api.example.com`).
#[derive(Clone)]
pub struct ServerClient {
    base: String,
    http: reqwest::Client,
    tls: Arc<rustls::ClientConfig>,
    retry: RetryPolicy,
}

impl fmt::Debug for ServerClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ServerClient({})", self.base)
    }
}

/// The rustls configuration shared by HTTP and WebSocket requests.
fn tls_config(roots: &TlsRoots) -> Result<rustls::ClientConfig, ApiCallError> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let builder = rustls::ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .map_err(|e| ApiCallError::Protocol(format!("TLS set-up: {e}")))?;
    let mut config = match roots {
        TlsRoots::Embedded => builder
            .with_root_certificates(rustls::RootCertStore {
                roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
            })
            .with_no_client_auth(),
        TlsRoots::System => {
            let verifier = rustls_platform_verifier::Verifier::new(provider)
                .map_err(|e| ApiCallError::Protocol(format!("system TLS verifier: {e}")))?;
            builder
                .dangerous()
                .with_custom_certificate_verifier(Arc::new(verifier))
                .with_no_client_auth()
        }
        TlsRoots::Custom(ders) => {
            let mut store = rustls::RootCertStore::empty();
            for der in ders {
                store
                    .add(rustls::pki_types::CertificateDer::from(der.clone()))
                    .map_err(|e| ApiCallError::Protocol(format!("bad root certificate: {e}")))?;
            }
            builder.with_root_certificates(store).with_no_client_auth()
        }
    };
    // HTTP/1.1 only: the API and the WebSocket upgrade both use it.
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(config)
}

/// Which URL [`check_url`] is looking at (for the error text).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UrlKind {
    /// The API server (`SYNK_SERVER_URL`).
    Server,
    /// The iroh relay (`SYNK_RELAY_URL`).
    Relay,
}

/// Whether a plain `http://` URL to `host` may be used (security review L4).
///
/// - Every build: loopback only (`localhost`, `127.0.0.0/8`, `::1`). Nothing leaves the
///   device, so nothing travels in cleartext (local servers in tests and benchmarks).
/// - Debug builds also: private-network IP literals (`10.0.0.0/8`, which holds the
///   Android emulator's `10.0.2.2`; `172.16.0.0/12`; `192.168.0.0/16`; `169.254.0.0/16`;
///   `fc00::/7`; `fe80::/10`) and single-label host names (Docker service names such as
///   `synk-server`). A development server on the LAN or in a container.
///
/// Anything else (a public address or a dotted host name) needs `https://`: reqwest does
/// not honour Android's cleartext policy, and session, invite, and push tokens would
/// otherwise cross the network in cleartext.
pub fn plain_http_allowed(url: &reqwest::Url, debug_build: bool) -> bool {
    use std::net::IpAddr;
    let Some(host) = url.host_str() else {
        return false;
    };
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    let Ok(ip) = bare.parse::<IpAddr>() else {
        let d = host.trim_end_matches('.').to_ascii_lowercase();
        if d == "localhost" || d.ends_with(".localhost") {
            return true;
        }
        return debug_build && !d.is_empty() && !d.contains('.');
    };
    if ip.is_loopback() {
        return true;
    }
    if !debug_build {
        return false;
    }
    match ip {
        IpAddr::V4(v4) => v4.is_private() || v4.is_link_local(),
        IpAddr::V6(v6) => {
            let first = v6.segments()[0];
            (first & 0xfe00) == 0xfc00 || (first & 0xffc0) == 0xfe80
        }
    }
}

/// Checks a server or relay URL before it is used: `https://` always; `http://` only
/// where [`plain_http_allowed`] says so for this build (`cfg!(debug_assertions)`).
pub fn check_url(url: &str, kind: UrlKind) -> Result<(), ApiCallError> {
    check_url_for_build(url, kind, cfg!(debug_assertions))
}

/// [`check_url`], or with `allow_plain_http` any `http://` URL with a host. The opt-in
/// is for operator and test tools only (`synk-cli --allow-plain-http`,
/// [`super::LinkConfig::allow_plain_http`]); the app never sets it.
pub fn check_url_with(
    url: &str,
    kind: UrlKind,
    allow_plain_http: bool,
) -> Result<(), ApiCallError> {
    check_url_inner(url, kind, cfg!(debug_assertions), allow_plain_http)
}

/// [`check_url`] with the build kind stated (tests cover both).
pub fn check_url_for_build(
    url: &str,
    kind: UrlKind,
    debug_build: bool,
) -> Result<(), ApiCallError> {
    check_url_inner(url, kind, debug_build, false)
}

fn check_url_inner(
    url: &str,
    kind: UrlKind,
    debug_build: bool,
    allow_plain_http: bool,
) -> Result<(), ApiCallError> {
    let what = match kind {
        UrlKind::Server => "server",
        UrlKind::Relay => "relay",
    };
    let parsed = reqwest::Url::parse(url.trim())
        .map_err(|_| ApiCallError::Protocol(format!("the {what} URL is not a valid URL")))?;
    match parsed.scheme() {
        "https" if parsed.host().is_some() => Ok(()),
        "http" if allow_plain_http && parsed.host().is_some() => Ok(()),
        "http" if plain_http_allowed(&parsed, debug_build) => Ok(()),
        "http" => Err(ApiCallError::Protocol(format!(
            "the {what} URL must use https:// (plain http:// is allowed only for {})",
            if debug_build {
                "loopback and private-network hosts in debug builds"
            } else {
                "loopback hosts in release builds"
            }
        ))),
        _ => Err(ApiCallError::Protocol(format!(
            "the {what} URL must start with https://"
        ))),
    }
}

/// `{name}` in `template` replaced by `value`.
fn fill(template: &str, name: &str, value: &str) -> String {
    template.replace(&format!("{{{name}}}"), value)
}

impl ServerClient {
    /// A client for `base` (`https://`, or `http://` where [`check_url`] allows it; no
    /// trailing path).
    pub fn new(base: &str, roots: &TlsRoots, retry: RetryPolicy) -> Result<Self, ApiCallError> {
        Self::with_plain_http(base, roots, retry, false)
    }

    /// [`ServerClient::new`]; with `allow_plain_http` an `http://` base to any host is
    /// accepted ([`check_url_with`]: operator and test tools only, never the app).
    pub fn with_plain_http(
        base: &str,
        roots: &TlsRoots,
        retry: RetryPolicy,
        allow_plain_http: bool,
    ) -> Result<Self, ApiCallError> {
        let base = base.trim().trim_end_matches('/').to_owned();
        if !(base.starts_with("https://") || base.starts_with("http://")) {
            return Err(ApiCallError::Protocol(
                "the server URL must start with http:// or https://".into(),
            ));
        }
        check_url_with(&base, UrlKind::Server, allow_plain_http)?;
        let tls = Arc::new(tls_config(roots)?);
        let http = reqwest::Client::builder()
            .tls_backend_preconfigured((*tls).clone())
            .timeout(retry.request_timeout)
            .connect_timeout(Duration::from_secs(10))
            .build()
            .map_err(|e| ApiCallError::Protocol(format!("HTTP client: {e}")))?;
        Ok(Self {
            base,
            http,
            tls,
            retry,
        })
    }

    /// The base URL.
    pub fn base_url(&self) -> &str {
        &self.base
    }

    fn request(
        &self,
        method: reqwest::Method,
        path: &str,
        session: Option<&SessionToken>,
    ) -> reqwest::RequestBuilder {
        let mut req = self
            .http
            .request(method, format!("{}{path}", self.base))
            .header(PROTOCOL_HEADER, PROTOCOL_VERSION.to_string());
        if let Some(s) = session {
            req = req.bearer_auth(s.to_base64());
        }
        req
    }

    /// One attempt: send, read the whole body, map the status.
    async fn attempt(req: reqwest::RequestBuilder) -> Result<(u16, Vec<u8>), Attempt> {
        let res = req.send().await.map_err(|e| {
            let connect = e.is_connect();
            let text = e.without_url().to_string();
            if connect {
                Attempt::NotSent(text)
            } else {
                Attempt::MaybeSent(text)
            }
        })?;
        let status = res.status().as_u16();
        let bytes = res
            .bytes()
            .await
            .map_err(|e| Attempt::MaybeSent(e.without_url().to_string()))?;
        if (200..300).contains(&status) {
            return Ok((status, bytes.to_vec()));
        }
        Err(Attempt::Answered(
            match serde_json::from_slice::<ApiError>(&bytes) {
                Ok(e) => ApiCallError::from_api(status, e),
                Err(_) => ApiCallError::from_bare_status(status),
            },
        ))
    }

    /// Runs `make` (one request) with the retry policy.
    async fn with_retry(
        &self,
        repeat: Repeat,
        make: impl Fn() -> reqwest::RequestBuilder,
    ) -> Result<(u16, Vec<u8>), ApiCallError> {
        let mut delay = self.retry.min_delay;
        let mut attempt = 1;
        loop {
            let err = match Self::attempt(make()).await {
                Ok(ok) => return Ok(ok),
                Err(e) => e,
            };
            let (retry, wait, err) = match err {
                Attempt::NotSent(m) => (true, delay, ApiCallError::Network(m)),
                Attempt::MaybeSent(m) => (repeat == Repeat::Safe, delay, ApiCallError::Network(m)),
                Attempt::Answered(e) => match &e {
                    ApiCallError::Api {
                        code: ApiErrorCode::RateLimited,
                        retry_after_secs,
                        ..
                    } => {
                        let after = retry_after_secs
                            .map(|s| Duration::from_secs(u64::from(s)))
                            .unwrap_or(delay);
                        (after <= self.retry.max_retry_after, after.max(delay), e)
                    }
                    ApiCallError::Api { status, .. } if *status >= 500 => {
                        (repeat == Repeat::Safe, delay, e)
                    }
                    _ => (false, delay, e),
                },
            };
            if !retry || attempt >= self.retry.attempts {
                return Err(err);
            }
            tracing::debug!(attempt, error = %err, "server call failed; retrying");
            tokio::time::sleep(wait).await;
            delay = (delay * 2).min(self.retry.max_delay);
            attempt += 1;
        }
    }

    async fn json<B: Serialize, R: DeserializeOwned>(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<&B>,
        session: Option<&SessionToken>,
        repeat: Repeat,
    ) -> Result<R, ApiCallError> {
        let (_, bytes) = self
            .with_retry(repeat, || {
                let req = self.request(method.clone(), path, session);
                match body {
                    Some(b) => req.json(b),
                    None => req,
                }
            })
            .await?;
        serde_json::from_slice(&bytes)
            .map_err(|e| ApiCallError::Protocol(format!("response body: {e}")))
    }

    async fn no_content<B: Serialize>(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<&B>,
        session: Option<&SessionToken>,
        repeat: Repeat,
    ) -> Result<(), ApiCallError> {
        self.with_retry(repeat, || {
            let req = self.request(method.clone(), path, session);
            match body {
                Some(b) => req.json(b),
                None => req,
            }
        })
        .await
        .map(|_| ())
    }

    // --- registry, login, rotation (PROTOCOL §3.3) ---

    /// `POST /v1/register/challenge`.
    pub async fn register_challenge(
        &self,
        req: &RegisterChallengeRequest,
    ) -> Result<ChallengeResponse, ApiCallError> {
        let m = reqwest::Method::POST;
        self.json(m, paths::REGISTER_CHALLENGE, Some(req), None, Repeat::Safe)
            .await
    }

    /// `POST /v1/register` (single-use challenge: not repeated once it may have arrived).
    pub async fn register(&self, req: &RegisterRequest) -> Result<SessionResponse, ApiCallError> {
        let m = reqwest::Method::POST;
        self.json(m, paths::REGISTER, Some(req), None, Repeat::Once)
            .await
    }

    /// `POST /v1/recover/challenge` (username recovery, step 1).
    pub async fn recover_challenge(
        &self,
        req: &RegisterChallengeRequest,
    ) -> Result<ChallengeResponse, ApiCallError> {
        let m = reqwest::Method::POST;
        self.json(m, paths::RECOVER_CHALLENGE, Some(req), None, Repeat::Safe)
            .await
    }

    /// `POST /v1/recover` (single-use challenge: not repeated once it may have arrived).
    pub async fn recover(&self, req: &RecoverRequest) -> Result<RecoverResponse, ApiCallError> {
        let m = reqwest::Method::POST;
        self.json(m, paths::RECOVER, Some(req), None, Repeat::Once)
            .await
    }

    /// `POST /v1/recover/status`.
    pub async fn recover_status(
        &self,
        claim: &RecoverClaim,
    ) -> Result<RecoverStatusResponse, ApiCallError> {
        let m = reqwest::Method::POST;
        self.json(m, paths::RECOVER_STATUS, Some(claim), None, Repeat::Safe)
            .await
    }

    /// `POST /v1/recover/cancel` → 204 (idempotent).
    pub async fn recover_cancel(&self, claim: &RecoverClaim) -> Result<(), ApiCallError> {
        let m = reqwest::Method::POST;
        self.no_content(m, paths::RECOVER_CANCEL, Some(claim), None, Repeat::Safe)
            .await
    }

    /// `POST /v1/login/challenge`.
    pub async fn login_challenge(
        &self,
        req: &LoginChallengeRequest,
    ) -> Result<ChallengeResponse, ApiCallError> {
        let m = reqwest::Method::POST;
        self.json(m, paths::LOGIN_CHALLENGE, Some(req), None, Repeat::Safe)
            .await
    }

    /// `POST /v1/login`.
    pub async fn login(&self, req: &LoginRequest) -> Result<SessionResponse, ApiCallError> {
        let m = reqwest::Method::POST;
        self.json(m, paths::LOGIN, Some(req), None, Repeat::Once)
            .await
    }

    /// `POST /v1/certs/challenge`.
    pub async fn cert_challenge(
        &self,
        session: &SessionToken,
    ) -> Result<ChallengeResponse, ApiCallError> {
        let m = reqwest::Method::POST;
        self.json::<(), _>(m, paths::CERT_CHALLENGE, None, Some(session), Repeat::Safe)
            .await
    }

    /// `POST /v1/certs` → 204.
    pub async fn rotate_cert(
        &self,
        session: &SessionToken,
        req: &RotateCertRequest,
    ) -> Result<(), ApiCallError> {
        let m = reqwest::Method::POST;
        self.no_content(m, paths::CERT, Some(req), Some(session), Repeat::Once)
            .await
    }

    /// `GET /v1/me`: username and account status (answers for every status).
    pub async fn me(&self, session: &SessionToken) -> Result<MeResponse, ApiCallError> {
        let m = reqwest::Method::GET;
        self.json::<(), _>(m, paths::ME, None, Some(session), Repeat::Safe)
            .await
    }

    // --- contacts and invites (PROTOCOL §8.2) ---

    /// `GET /v1/contacts`.
    pub async fn contacts(&self, session: &SessionToken) -> Result<ContactList, ApiCallError> {
        let m = reqwest::Method::GET;
        self.json::<(), _>(m, paths::CONTACTS, None, Some(session), Repeat::Safe)
            .await
    }

    /// `POST /v1/contacts` (idempotent on the server).
    pub async fn add_contact(
        &self,
        session: &SessionToken,
        req: &AddContactRequest,
    ) -> Result<AddContactResponse, ApiCallError> {
        let m = reqwest::Method::POST;
        self.json(m, paths::CONTACTS, Some(req), Some(session), Repeat::Safe)
            .await
    }

    /// `POST /v1/contacts/remove` → 204 (idempotent).
    pub async fn remove_contact(
        &self,
        session: &SessionToken,
        req: &RemoveContactRequest,
    ) -> Result<(), ApiCallError> {
        let m = reqwest::Method::POST;
        self.no_content(
            m,
            paths::CONTACT_REMOVE,
            Some(req),
            Some(session),
            Repeat::Safe,
        )
        .await
    }

    /// `POST /v1/invites` (a repeat would create a second invite).
    pub async fn create_invite(
        &self,
        session: &SessionToken,
    ) -> Result<CreateInviteResponse, ApiCallError> {
        let m = reqwest::Method::POST;
        self.json::<(), _>(m, paths::INVITES, None, Some(session), Repeat::Once)
            .await
    }

    /// `GET /v1/invites`.
    pub async fn invites(&self, session: &SessionToken) -> Result<InviteList, ApiCallError> {
        let m = reqwest::Method::GET;
        self.json::<(), _>(m, paths::INVITES, None, Some(session), Repeat::Safe)
            .await
    }

    /// `DELETE /v1/invites/{invite_id}` → 204 (idempotent).
    pub async fn cancel_invite(
        &self,
        session: &SessionToken,
        id: &InviteId,
    ) -> Result<(), ApiCallError> {
        let path = fill(paths::INVITE, "invite_id", &id.to_base64());
        let m = reqwest::Method::DELETE;
        self.no_content::<()>(m, &path, None, Some(session), Repeat::Safe)
            .await
    }

    /// `POST /v1/invites/preview` (token in the body; consumes nothing).
    pub async fn preview_invite(
        &self,
        session: &SessionToken,
        token: &InviteToken,
    ) -> Result<InvitePreview, ApiCallError> {
        let req = InviteTokenRequest { token: *token };
        let m = reqwest::Method::POST;
        self.json(
            m,
            paths::INVITE_PREVIEW,
            Some(&req),
            Some(session),
            Repeat::Safe,
        )
        .await
    }

    /// `POST /v1/invites/accept` (a repeat by the same device answers 200 again).
    pub async fn accept_invite(
        &self,
        session: &SessionToken,
        token: &InviteToken,
    ) -> Result<AcceptInviteResponse, ApiCallError> {
        let req = InviteTokenRequest { token: *token };
        let m = reqwest::Method::POST;
        self.json(
            m,
            paths::INVITE_ACCEPT,
            Some(&req),
            Some(session),
            Repeat::Safe,
        )
        .await
    }

    // --- presence (PROTOCOL §8.2 "Presence") ---

    /// `PUT /v1/presence` → 204.
    pub async fn publish_presence(
        &self,
        session: &SessionToken,
        addr: &PeerAddr,
    ) -> Result<(), ApiCallError> {
        let req = PublishPresenceRequest { addr: addr.clone() };
        let m = reqwest::Method::PUT;
        self.no_content(m, paths::PRESENCE, Some(&req), Some(session), Repeat::Safe)
            .await
    }

    /// `GET /v1/presence/{device_key}` (connected contacts only; 404 otherwise).
    pub async fn presence(
        &self,
        session: &SessionToken,
        device_key: &DeviceKey,
    ) -> Result<PresenceResponse, ApiCallError> {
        let path = fill(
            paths::CONTACT_PRESENCE,
            "device_key",
            &device_key.to_base64(),
        );
        let m = reqwest::Method::GET;
        self.json::<(), _>(m, &path, None, Some(session), Repeat::Safe)
            .await
    }

    // --- push (PROTOCOL §8.2 "Push", task 18) ---

    /// `PUT /v1/push-token` → 204 (replaces the device's token; idempotent).
    pub async fn put_push_token(
        &self,
        session: &SessionToken,
        req: &PushTokenRequest,
    ) -> Result<(), ApiCallError> {
        let m = reqwest::Method::PUT;
        self.no_content(m, paths::PUSH_TOKEN, Some(req), Some(session), Repeat::Safe)
            .await
    }

    // --- transfer reports (PROTOCOL §8.2 "Transfer reports") ---

    /// `POST /v1/transfers/report` → 204 (a repeat of the same `transfer_id` is
    /// accepted and ignored, so repeating the request is safe).
    pub async fn post_transfer_report(
        &self,
        session: &SessionToken,
        req: &TransferReportRequest,
    ) -> Result<(), ApiCallError> {
        let m = reqwest::Method::POST;
        self.no_content(
            m,
            paths::TRANSFER_REPORT,
            Some(req),
            Some(session),
            Repeat::Safe,
        )
        .await
    }

    /// `DELETE /v1/push-token` → 204 (idempotent).
    pub async fn delete_push_token(&self, session: &SessionToken) -> Result<(), ApiCallError> {
        let m = reqwest::Method::DELETE;
        self.no_content::<()>(m, paths::PUSH_TOKEN, None, Some(session), Repeat::Safe)
            .await
    }

    // --- hold store (PROTOCOL §7.3). Extension point for the held route (task 10);
    // used today by `synk-cli hold …`. ---

    /// `POST /v1/holds`.
    pub async fn create_hold(
        &self,
        session: &SessionToken,
        req: &CreateHoldRequest,
    ) -> Result<HoldStatus, ApiCallError> {
        let m = reqwest::Method::POST;
        self.json(m, paths::HOLDS, Some(req), Some(session), Repeat::Once)
            .await
    }

    /// `GET /v1/holds/{hold_id}`.
    pub async fn hold_status(
        &self,
        session: &SessionToken,
        id: &HoldId,
    ) -> Result<HoldStatus, ApiCallError> {
        let path = fill(paths::HOLD, "hold_id", &id.to_base64());
        let m = reqwest::Method::GET;
        self.json::<(), _>(m, &path, None, Some(session), Repeat::Safe)
            .await
    }

    /// `GET /v1/holds?role=sender|receiver`.
    pub async fn holds(
        &self,
        session: &SessionToken,
        role: HoldRole,
    ) -> Result<HoldList, ApiCallError> {
        let path = format!("{}?role={}", paths::HOLDS, role.as_str());
        let m = reqwest::Method::GET;
        self.json::<(), _>(m, &path, None, Some(session), Repeat::Safe)
            .await
    }

    /// `POST /v1/holds/{hold_id}/complete` (repeating it on a ready hold is harmless).
    pub async fn complete_hold(
        &self,
        session: &SessionToken,
        id: &HoldId,
    ) -> Result<HoldStatus, ApiCallError> {
        let path = fill(paths::HOLD_COMPLETE, "hold_id", &id.to_base64());
        let m = reqwest::Method::POST;
        self.json::<(), _>(m, &path, None, Some(session), Repeat::Safe)
            .await
    }

    /// `POST /v1/holds/{hold_id}/delivered` with the receiver's signed receipt → 204 (a
    /// repeat is a no-op).
    pub async fn hold_delivered(
        &self,
        session: &SessionToken,
        id: &HoldId,
        req: &HoldDeliveredRequest,
    ) -> Result<(), ApiCallError> {
        let path = fill(paths::HOLD_DELIVERED, "hold_id", &id.to_base64());
        let m = reqwest::Method::POST;
        self.no_content(m, &path, Some(req), Some(session), Repeat::Safe)
            .await
    }

    /// `DELETE /v1/holds/{hold_id}` → 204 (a repeat is a no-op).
    pub async fn cancel_hold(
        &self,
        session: &SessionToken,
        id: &HoldId,
    ) -> Result<(), ApiCallError> {
        let path = fill(paths::HOLD, "hold_id", &id.to_base64());
        let m = reqwest::Method::DELETE;
        self.no_content::<()>(m, &path, None, Some(session), Repeat::Safe)
            .await
    }

    /// `PUT` an opaque hold object: the header (`segment: None`) or one segment
    /// (idempotent on the server). The time allowed grows with the body, so a segment
    /// also gets through a slow link.
    pub async fn put_hold_object(
        &self,
        session: &SessionToken,
        id: &HoldId,
        segment: Option<u64>,
        body: impl Into<bytes::Bytes>,
    ) -> Result<(), ApiCallError> {
        let path = hold_object_path(id, segment);
        let body: bytes::Bytes = body.into();
        let timeout = self.object_timeout(body.len() as u64);
        self.with_retry(Repeat::Safe, || {
            self.request(reqwest::Method::PUT, &path, Some(session))
                .header(reqwest::header::CONTENT_TYPE, OCTET_STREAM)
                .timeout(timeout)
                .body(body.clone())
        })
        .await
        .map(|_| ())
    }

    /// Time allowed for moving an object of `len` bytes: the usual request time plus
    /// what `len` takes at 8 KiB/s (slower than the worst network profile).
    fn object_timeout(&self, len: u64) -> Duration {
        self.retry.request_timeout + Duration::from_secs(len / (8 * 1024))
    }

    /// Starts `GET` of a hold object (the header with `segment: None`), optionally one
    /// byte range, and returns the answer for reading piece by piece. One attempt; the
    /// caller retries. The body is expected to be `expect` bytes (a larger or smaller
    /// stated length is refused before anything is read).
    pub async fn open_hold_object(
        &self,
        session: &SessionToken,
        id: &HoldId,
        segment: Option<u64>,
        range: Option<std::ops::Range<u64>>,
        expect: Option<u64>,
    ) -> Result<HoldDownload, ApiCallError> {
        let path = hold_object_path(id, segment);
        let mut req = self
            .request(reqwest::Method::GET, &path, Some(session))
            .timeout(self.object_timeout(expect.unwrap_or(8 << 20)));
        if let Some(r) = &range {
            req = req.header(
                reqwest::header::RANGE,
                format!("bytes={}-{}", r.start, r.end.saturating_sub(1)),
            );
        }
        let res = req
            .send()
            .await
            .map_err(|e| ApiCallError::Network(e.without_url().to_string()))?;
        let status = res.status().as_u16();
        if !(200..300).contains(&status) {
            let bytes = res
                .bytes()
                .await
                .map_err(|e| ApiCallError::Network(e.without_url().to_string()))?;
            return Err(match serde_json::from_slice::<ApiError>(&bytes) {
                Ok(e) => ApiCallError::from_api(status, e),
                Err(_) => ApiCallError::from_bare_status(status),
            });
        }
        if range.is_some() && status != 206 {
            return Err(ApiCallError::Protocol(
                "the server ignored the byte range".into(),
            ));
        }
        if let (Some(expect), Some(stated)) = (expect, res.content_length())
            && stated != expect
        {
            return Err(ApiCallError::Protocol(
                "the object has an unexpected length".into(),
            ));
        }
        Ok(HoldDownload {
            res,
            idle: self.retry.request_timeout,
        })
    }

    /// `GET` an opaque hold object, optionally one `Range` (`bytes=a-b` at sealed-leaf
    /// boundaries).
    pub async fn get_hold_object(
        &self,
        session: &SessionToken,
        id: &HoldId,
        segment: Option<u64>,
        range: Option<&str>,
    ) -> Result<Vec<u8>, ApiCallError> {
        let path = hold_object_path(id, segment);
        let (_, bytes) = self
            .with_retry(Repeat::Safe, || {
                let req = self.request(reqwest::Method::GET, &path, Some(session));
                match range {
                    Some(r) => req.header(reqwest::header::RANGE, r),
                    None => req,
                }
            })
            .await?;
        Ok(bytes)
    }

    // --- events (PROTOCOL §8.2 "Events") ---

    /// Opens `GET /v1/events` (`ws://` or `wss://` from the base URL). The session goes
    /// in the upgrade's `Authorization` header, never in the URL.
    pub async fn events(&self, session: &SessionToken) -> Result<EventStream, ApiCallError> {
        use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;
        use tokio_tungstenite::tungstenite::http::HeaderValue;
        let url = match self.base.split_once("://") {
            Some(("https", rest)) => format!("wss://{rest}{}", paths::EVENTS),
            Some(("http", rest)) => format!("ws://{rest}{}", paths::EVENTS),
            _ => return Err(ApiCallError::Protocol("server URL must be http(s)".into())),
        };
        let mut req = url
            .into_client_request()
            .map_err(|e| ApiCallError::Protocol(e.to_string()))?;
        let auth = HeaderValue::from_str(&format!("Bearer {}", session.to_base64()))
            .map_err(|_| ApiCallError::Protocol("bad session".into()))?;
        req.headers_mut().insert("authorization", auth);
        req.headers_mut().insert(
            PROTOCOL_HEADER,
            HeaderValue::from_str(&PROTOCOL_VERSION.to_string())
                .map_err(|_| ApiCallError::Protocol("bad protocol header".into()))?,
        );
        let connector = tokio_tungstenite::Connector::Rustls(self.tls.clone());
        let connect =
            tokio_tungstenite::connect_async_tls_with_config(req, None, false, Some(connector));
        match tokio::time::timeout(self.retry.request_timeout, connect).await {
            Err(_) => Err(ApiCallError::Network("event connection timed out".into())),
            Ok(Ok((ws, _))) => Ok(EventStream { ws }),
            Ok(Err(tokio_tungstenite::tungstenite::Error::Http(res))) => {
                let status = res.status().as_u16();
                Err(
                    match res
                        .body()
                        .as_deref()
                        .and_then(|b| serde_json::from_slice::<ApiError>(b).ok())
                    {
                        Some(e) => ApiCallError::from_api(status, e),
                        None => ApiCallError::from_bare_status(status),
                    },
                )
            }
            Ok(Err(e)) => Err(ApiCallError::Network(e.to_string())),
        }
    }
}

/// A hold object being downloaded ([`ServerClient::open_hold_object`]).
pub struct HoldDownload {
    res: reqwest::Response,
    idle: Duration,
}

impl fmt::Debug for HoldDownload {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("HoldDownload")
    }
}

impl HoldDownload {
    /// The next piece of the body; `None` at its end. A download that delivers nothing
    /// for the time of one request counts as broken.
    pub async fn chunk(&mut self) -> Result<Option<bytes::Bytes>, ApiCallError> {
        match tokio::time::timeout(self.idle, self.res.chunk()).await {
            Ok(Ok(piece)) => Ok(piece),
            Ok(Err(e)) => Err(ApiCallError::Network(e.without_url().to_string())),
            Err(_) => Err(ApiCallError::Network("the download stalled".into())),
        }
    }
}

/// Which side's holds to list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HoldRole {
    /// Holds sent by this device.
    Sender,
    /// Ready holds for this device.
    Receiver,
}

impl HoldRole {
    fn as_str(self) -> &'static str {
        match self {
            HoldRole::Sender => "sender",
            HoldRole::Receiver => "receiver",
        }
    }
}

/// The header (`None`) or segment path of a hold.
fn hold_object_path(id: &HoldId, segment: Option<u64>) -> String {
    let id = id.to_base64();
    match segment {
        None => fill(paths::HOLD_HEADER, "hold_id", &id),
        Some(i) => fill(
            &fill(paths::HOLD_CHUNK, "hold_id", &id),
            "index",
            &i.to_string(),
        ),
    }
}

/// One frame of the event stream.
#[derive(Debug, Clone, PartialEq)]
pub enum EventFrame {
    /// A server event.
    Event(Box<ServerEvent>),
    /// The server closed the stream with this code and reason
    /// (`synk_proto::api::event_close`).
    Closed(Option<(u16, String)>),
    /// A ping or pong: the connection is alive (no event).
    KeepAlive,
}

/// An open `/v1/events` WebSocket.
pub struct EventStream {
    ws: tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
}

impl fmt::Debug for EventStream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("EventStream")
    }
}

impl EventStream {
    /// The next event or the close; `None` once the connection is gone. Pings are
    /// answered while this is polled.
    pub async fn next(&mut self) -> Option<Result<EventFrame, ApiCallError>> {
        use futures_util::StreamExt as _;
        use tokio_tungstenite::tungstenite::Message;
        loop {
            return match self.ws.next().await? {
                Ok(Message::Text(text)) => Some(
                    serde_json::from_str(text.as_str())
                        .map(|e| EventFrame::Event(Box::new(e)))
                        .map_err(|e| ApiCallError::Protocol(format!("bad event: {e}"))),
                ),
                Ok(Message::Close(frame)) => Some(Ok(EventFrame::Closed(
                    frame.map(|f| (u16::from(f.code), f.reason.as_str().to_owned())),
                ))),
                // Pings are answered by the WebSocket layer.
                Ok(Message::Ping(_) | Message::Pong(_)) => Some(Ok(EventFrame::KeepAlive)),
                // Binary and raw frames are not used by the server.
                Ok(_) => continue,
                Err(e) => Some(Err(ApiCallError::Network(e.to_string()))),
            };
        }
    }

    /// Closes the connection (best effort).
    pub async fn close(mut self) {
        let _ = self.ws.close(None).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_are_filled_and_secrets_stay_out_of_them() {
        let id = HoldId([1; 16]);
        assert_eq!(
            hold_object_path(&id, Some(7)),
            format!("/v1/holds/{}/chunks/7", id.to_base64())
        );
        assert_eq!(
            hold_object_path(&id, None),
            format!("/v1/holds/{}/header", id.to_base64())
        );
    }

    #[test]
    fn errors_classify_and_display_without_secrets() {
        let rate = ApiCallError::Api {
            status: 429,
            code: ApiErrorCode::RateLimited,
            message: String::new(),
            retry_after_secs: Some(3),
        };
        assert!(rate.is_transient());
        let bad = ApiCallError::Api {
            status: 400,
            code: ApiErrorCode::BadRequest,
            message: "invalid".into(),
            retry_after_secs: None,
        };
        assert!(!bad.is_transient());
        assert_eq!(bad.to_string(), "server answered 400 BadRequest: invalid");
        assert!(ApiCallError::from_bare_status(502).is_transient());
        assert!(!ApiCallError::from_bare_status(404).is_transient());
    }

    #[test]
    fn rejects_non_http_urls_and_builds_every_tls_mode() {
        let p = RetryPolicy::default();
        assert!(ServerClient::new("ftp://x", &TlsRoots::Embedded, p).is_err());
        assert!(ServerClient::new("https://api.example/", &TlsRoots::Embedded, p).is_ok());
        assert!(ServerClient::new("http://127.0.0.1:1", &TlsRoots::Custom(vec![]), p).is_ok());
    }

    #[test]
    fn plain_http_is_refused_outside_loopback_in_release_builds() {
        use UrlKind::{Relay, Server};
        let release = |u: &str| check_url_for_build(u, Server, false).is_ok();
        let debug = |u: &str| check_url_for_build(u, Relay, true).is_ok();
        // https: always.
        for u in [
            "https://api.example.com",
            "https://10.0.0.1:8443",
            "https://relay.x/",
        ] {
            assert!(release(u) && debug(u), "{u}");
        }
        // Loopback: every build.
        for u in [
            "http://127.0.0.1:8080",
            "http://127.9.9.9",
            "http://[::1]:3340",
            "http://localhost:8080",
            "http://LOCALHOST.",
        ] {
            assert!(release(u) && debug(u), "{u}");
        }
        // Private networks, the emulator's host alias, and single-label names: debug only.
        for u in [
            "http://10.0.2.2:8080",
            "http://192.168.1.20:8080",
            "http://172.16.0.5",
            "http://169.254.1.1",
            "http://[fd00::1]:80",
            "http://[fe80::1]",
            "http://synk-server:8080",
            "http://caddy:8081",
        ] {
            assert!(!release(u), "release accepted {u}");
            assert!(debug(u), "debug refused {u}");
        }
        // Public addresses and dotted names: never over plain http.
        for u in [
            "http://api.example.com",
            "http://8.8.8.8",
            "http://172.32.0.1",
            "http://[2001:db8::1]",
            "http://localhost.evil.example.com",
            "http://127.0.0.1.nip.io",
        ] {
            assert!(!release(u) && !debug(u), "{u}");
        }
        // Not URLs, or other schemes.
        for u in [
            "",
            "api.example.com",
            "ftp://x",
            "ws://127.0.0.1",
            "https://",
        ] {
            assert!(!release(u) && !debug(u), "{u:?}");
        }
        // The error names the URL kind and never echoes the URL.
        let e = check_url_for_build("http://api.example.com/x?t=secret", Server, false)
            .expect_err("refused")
            .to_string();
        assert!(e.contains("server URL") && !e.contains("secret"), "{e}");
    }

    #[test]
    fn plain_http_anywhere_only_with_the_opt_in() {
        use UrlKind::{Relay, Server};
        let p = RetryPolicy::default();
        for u in [
            "http://api.example.com",
            "http://10.77.3.10:8080",
            "http://8.8.8.8",
        ] {
            // Refused by default in release builds ...
            assert!(check_url_for_build(u, Server, false).is_err(), "{u}");
            assert!(check_url_for_build(u, Relay, false).is_err(), "{u}");
            // ... accepted with the explicit opt-in.
            assert!(check_url_with(u, Server, true).is_ok(), "{u}");
            assert!(check_url_with(u, Relay, true).is_ok(), "{u}");
            assert!(ServerClient::with_plain_http(u, &TlsRoots::Embedded, p, true).is_ok());
        }
        // A public host is refused by `new` in debug builds too.
        assert!(ServerClient::new("http://api.example.com", &TlsRoots::Embedded, p).is_err());
        // The opt-in is about plain http only: other schemes and host-less URLs stay out.
        for u in ["ftp://x", "ws://127.0.0.1", "http://", "api.example.com"] {
            assert!(check_url_with(u, Server, true).is_err(), "{u:?}");
        }
    }

    #[tokio::test]
    async fn connection_refused_is_retried_then_reported_as_network() {
        let retry = RetryPolicy {
            attempts: 2,
            min_delay: Duration::from_millis(10),
            ..RetryPolicy::default()
        };
        // Port 9 on localhost: nothing listens.
        let client =
            ServerClient::new("http://127.0.0.1:9", &TlsRoots::Embedded, retry).expect("client");
        let err = client.contacts(&SessionToken([1; 32])).await.err();
        assert!(matches!(err, Some(ApiCallError::Network(_))), "{err:?}");
    }
}
