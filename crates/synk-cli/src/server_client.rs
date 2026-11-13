//! Typed HTTP client for the Synk server API (PROTOCOL §8), using the `synk_proto::api`
//! types and paths. Reusable by later CLI commands (contacts, presence, holds).

use std::fmt;
use std::sync::Once;
use std::time::Duration;

use serde::Serialize;
use serde::de::DeserializeOwned;
use synk_proto::PROTOCOL_VERSION;
use synk_proto::api::{
    AcceptInviteResponse, AddContactRequest, AddContactResponse, ApiError, ChallengeResponse,
    ContactList, CreateInviteResponse, InviteList, InvitePreview, InviteTokenRequest,
    LoginChallengeRequest, LoginRequest, PROTOCOL_HEADER, RegisterChallengeRequest,
    RegisterRequest, RemoveContactRequest, RotateCertRequest, SessionResponse, paths,
};
use synk_proto::ids::{InviteId, InviteToken, SessionToken};

/// A failed call.
#[derive(Debug)]
pub enum ClientError {
    /// The server answered with an `ApiError`.
    Api {
        /// HTTP status.
        status: u16,
        /// Body.
        error: ApiError,
    },
    /// Transport failure or an unexpected body.
    Http(String),
}

impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Api { status, error } => {
                write!(f, "server answered {status} {:?}", error.code)?;
                if !error.message.is_empty() {
                    write!(f, ": {}", error.message)?;
                }
                if let Some(s) = error.retry_after_secs {
                    write!(f, " (retry after {s} s)")?;
                }
                Ok(())
            }
            Self::Http(e) => write!(f, "request failed: {e}"),
        }
    }
}

impl std::error::Error for ClientError {}

/// Client for one server base URL (e.g. `http://127.0.0.1:8080`).
#[derive(Debug, Clone)]
pub struct ServerClient {
    base: String,
    http: reqwest::Client,
}

impl ServerClient {
    /// A client for `base`.
    pub fn new(base: &str) -> Result<Self, ClientError> {
        static PROVIDER: Once = Once::new();
        // reqwest is built without a bundled TLS provider; use ring, like the engine.
        PROVIDER.call_once(|| {
            let _ = rustls::crypto::ring::default_provider().install_default();
        });
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|e| ClientError::Http(e.to_string()))?;
        Ok(Self {
            base: base.trim_end_matches('/').to_owned(),
            http,
        })
    }

    async fn post<B: Serialize, R: DeserializeOwned>(
        &self,
        path: &str,
        body: Option<&B>,
        session: Option<&SessionToken>,
    ) -> Result<Option<R>, ClientError> {
        self.send(reqwest::Method::POST, path, body, session).await
    }

    async fn send<B: Serialize, R: DeserializeOwned>(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<&B>,
        session: Option<&SessionToken>,
    ) -> Result<Option<R>, ClientError> {
        let mut req = self
            .http
            .request(method, format!("{}{path}", self.base))
            .header(PROTOCOL_HEADER, PROTOCOL_VERSION.to_string());
        if let Some(b) = body {
            req = req.json(b);
        }
        if let Some(s) = session {
            req = req.bearer_auth(s.to_base64());
        }
        let res = req
            .send()
            .await
            .map_err(|e| ClientError::Http(e.without_url().to_string()))?;
        let status = res.status();
        let bytes = res
            .bytes()
            .await
            .map_err(|e| ClientError::Http(e.without_url().to_string()))?;
        if !status.is_success() {
            let error = serde_json::from_slice(&bytes)
                .map_err(|_| ClientError::Http(format!("{status} without an ApiError body")))?;
            return Err(ClientError::Api {
                status: status.as_u16(),
                error,
            });
        }
        if status == reqwest::StatusCode::NO_CONTENT {
            return Ok(None);
        }
        serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|e| ClientError::Http(format!("unexpected response body: {e}")))
    }

    async fn post_json<B: Serialize, R: DeserializeOwned>(
        &self,
        path: &str,
        body: Option<&B>,
        session: Option<&SessionToken>,
    ) -> Result<R, ClientError> {
        self.post(path, body, session)
            .await?
            .ok_or_else(|| ClientError::Http("empty response body".into()))
    }

    /// `POST /v1/register/challenge`.
    pub async fn register_challenge(
        &self,
        req: &RegisterChallengeRequest,
    ) -> Result<ChallengeResponse, ClientError> {
        self.post_json(paths::REGISTER_CHALLENGE, Some(req), None)
            .await
    }

    /// `POST /v1/register`.
    pub async fn register(&self, req: &RegisterRequest) -> Result<SessionResponse, ClientError> {
        self.post_json(paths::REGISTER, Some(req), None).await
    }

    /// `POST /v1/login/challenge`.
    pub async fn login_challenge(
        &self,
        req: &LoginChallengeRequest,
    ) -> Result<ChallengeResponse, ClientError> {
        self.post_json(paths::LOGIN_CHALLENGE, Some(req), None)
            .await
    }

    /// `POST /v1/login`.
    pub async fn login(&self, req: &LoginRequest) -> Result<SessionResponse, ClientError> {
        self.post_json(paths::LOGIN, Some(req), None).await
    }

    /// `POST /v1/certs/challenge`.
    pub async fn cert_challenge(
        &self,
        session: &SessionToken,
    ) -> Result<ChallengeResponse, ClientError> {
        self.post_json::<(), _>(paths::CERT_CHALLENGE, None, Some(session))
            .await
    }

    /// `POST /v1/certs` (204).
    pub async fn rotate_cert(
        &self,
        session: &SessionToken,
        req: &RotateCertRequest,
    ) -> Result<(), ClientError> {
        self.post::<_, serde_json::Value>(paths::CERT, Some(req), Some(session))
            .await
            .map(|_| ())
    }

    // --- contacts and invites (task 7) ---

    /// `GET /v1/contacts`.
    pub async fn contacts(&self, session: &SessionToken) -> Result<ContactList, ClientError> {
        self.send::<(), _>(reqwest::Method::GET, paths::CONTACTS, None, Some(session))
            .await?
            .ok_or_else(|| ClientError::Http("empty response body".into()))
    }

    /// `POST /v1/contacts`.
    pub async fn add_contact(
        &self,
        session: &SessionToken,
        req: &AddContactRequest,
    ) -> Result<AddContactResponse, ClientError> {
        self.post_json(paths::CONTACTS, Some(req), Some(session))
            .await
    }

    /// `POST /v1/contacts/remove` (204).
    pub async fn remove_contact(
        &self,
        session: &SessionToken,
        req: &RemoveContactRequest,
    ) -> Result<(), ClientError> {
        self.post::<_, serde_json::Value>(paths::CONTACT_REMOVE, Some(req), Some(session))
            .await
            .map(|_| ())
    }

    /// `POST /v1/invites`.
    pub async fn create_invite(
        &self,
        session: &SessionToken,
    ) -> Result<CreateInviteResponse, ClientError> {
        self.post_json::<(), _>(paths::INVITES, None, Some(session))
            .await
    }

    /// `GET /v1/invites`.
    pub async fn invites(&self, session: &SessionToken) -> Result<InviteList, ClientError> {
        self.send::<(), _>(reqwest::Method::GET, paths::INVITES, None, Some(session))
            .await?
            .ok_or_else(|| ClientError::Http("empty response body".into()))
    }

    /// `DELETE /v1/invites/{invite_id}` (204).
    pub async fn cancel_invite(
        &self,
        session: &SessionToken,
        id: &InviteId,
    ) -> Result<(), ClientError> {
        let path = paths::INVITE.replace("{invite_id}", &id.to_base64());
        self.send::<(), serde_json::Value>(reqwest::Method::DELETE, &path, None, Some(session))
            .await
            .map(|_| ())
    }

    /// `POST /v1/invites/preview` (token in the body).
    pub async fn preview_invite(
        &self,
        session: &SessionToken,
        token: &InviteToken,
    ) -> Result<InvitePreview, ClientError> {
        let req = InviteTokenRequest { token: *token };
        self.post_json(paths::INVITE_PREVIEW, Some(&req), Some(session))
            .await
    }

    /// `POST /v1/invites/accept` (token in the body).
    pub async fn accept_invite(
        &self,
        session: &SessionToken,
        token: &InviteToken,
    ) -> Result<AcceptInviteResponse, ClientError> {
        let req = InviteTokenRequest { token: *token };
        self.post_json(paths::INVITE_ACCEPT, Some(&req), Some(session))
            .await
    }
}
