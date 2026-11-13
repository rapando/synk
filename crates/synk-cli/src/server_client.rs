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
// Holds (task 9).
use synk_proto::api::{CreateHoldRequest, HoldList, HoldStatus, OCTET_STREAM};
use synk_proto::ids::HoldId;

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

    // --- holds (task 9) ---

    /// `POST /v1/holds`.
    pub async fn create_hold(
        &self,
        session: &SessionToken,
        req: &CreateHoldRequest,
    ) -> Result<HoldStatus, ClientError> {
        self.post_json(paths::HOLDS, Some(req), Some(session)).await
    }

    /// `GET /v1/holds/{hold_id}`.
    pub async fn hold_status(
        &self,
        session: &SessionToken,
        id: &HoldId,
    ) -> Result<HoldStatus, ClientError> {
        self.send::<(), _>(
            reqwest::Method::GET,
            &hold_path(paths::HOLD, id),
            None,
            Some(session),
        )
        .await?
        .ok_or_else(|| ClientError::Http("empty response body".into()))
    }

    /// `GET /v1/holds?role=sender|receiver`.
    pub async fn holds(&self, session: &SessionToken, role: &str) -> Result<HoldList, ClientError> {
        let path = format!("{}?role={role}", paths::HOLDS);
        self.send::<(), _>(reqwest::Method::GET, &path, None, Some(session))
            .await?
            .ok_or_else(|| ClientError::Http("empty response body".into()))
    }

    /// `POST /v1/holds/{hold_id}/complete`.
    pub async fn complete_hold(
        &self,
        session: &SessionToken,
        id: &HoldId,
    ) -> Result<HoldStatus, ClientError> {
        self.post_json::<(), _>(&hold_path(paths::HOLD_COMPLETE, id), None, Some(session))
            .await
    }

    /// `POST /v1/holds/{hold_id}/delivered` (204).
    pub async fn hold_delivered(
        &self,
        session: &SessionToken,
        id: &HoldId,
    ) -> Result<(), ClientError> {
        self.post::<(), serde_json::Value>(
            &hold_path(paths::HOLD_DELIVERED, id),
            None,
            Some(session),
        )
        .await
        .map(|_| ())
    }

    /// `DELETE /v1/holds/{hold_id}` (204).
    pub async fn cancel_hold(
        &self,
        session: &SessionToken,
        id: &HoldId,
    ) -> Result<(), ClientError> {
        self.send::<(), serde_json::Value>(
            reqwest::Method::DELETE,
            &hold_path(paths::HOLD, id),
            None,
            Some(session),
        )
        .await
        .map(|_| ())
    }

    /// `PUT` an opaque hold object (header, or segment `Some(index)`).
    pub async fn put_hold_object(
        &self,
        session: &SessionToken,
        id: &HoldId,
        segment: Option<u64>,
        body: Vec<u8>,
    ) -> Result<(), ClientError> {
        let req = self
            .raw(
                reqwest::Method::PUT,
                &hold_object_path(id, segment),
                session,
            )
            .header(reqwest::header::CONTENT_TYPE, OCTET_STREAM)
            .body(body);
        Self::bytes_of(req).await.map(|_| ())
    }

    /// `GET` an opaque hold object (header, or segment `Some(index)`), optionally one
    /// `Range` (`bytes=a-b`, at sealed-leaf boundaries).
    pub async fn get_hold_object(
        &self,
        session: &SessionToken,
        id: &HoldId,
        segment: Option<u64>,
        range: Option<&str>,
    ) -> Result<Vec<u8>, ClientError> {
        let mut req = self.raw(
            reqwest::Method::GET,
            &hold_object_path(id, segment),
            session,
        );
        if let Some(r) = range {
            req = req.header(reqwest::header::RANGE, r);
        }
        Self::bytes_of(req).await
    }

    fn raw(
        &self,
        method: reqwest::Method,
        path: &str,
        session: &SessionToken,
    ) -> reqwest::RequestBuilder {
        self.http
            .request(method, format!("{}{path}", self.base))
            .header(PROTOCOL_HEADER, PROTOCOL_VERSION.to_string())
            .bearer_auth(session.to_base64())
    }

    async fn bytes_of(req: reqwest::RequestBuilder) -> Result<Vec<u8>, ClientError> {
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
        Ok(bytes.to_vec())
    }
}

/// `template` with `{hold_id}` filled in.
fn hold_path(template: &str, id: &HoldId) -> String {
    template.replace("{hold_id}", &id.to_base64())
}

/// The header (`None`) or segment path of a hold.
fn hold_object_path(id: &HoldId, segment: Option<u64>) -> String {
    match segment {
        None => hold_path(paths::HOLD_HEADER, id),
        Some(i) => hold_path(paths::HOLD_CHUNK, id).replace("{index}", &i.to_string()),
    }
}

// --- presence and events (task 8) ---

impl ServerClient {
    /// `PUT /v1/presence` (204).
    pub async fn publish_presence(
        &self,
        session: &SessionToken,
        addr: &synk_proto::api::PeerAddr,
    ) -> Result<(), ClientError> {
        let req = synk_proto::api::PublishPresenceRequest { addr: addr.clone() };
        self.send::<_, serde_json::Value>(
            reqwest::Method::PUT,
            paths::PRESENCE,
            Some(&req),
            Some(session),
        )
        .await
        .map(|_| ())
    }

    /// `GET /v1/presence/{device_key}` (connected contacts only; 404 otherwise).
    pub async fn presence(
        &self,
        session: &SessionToken,
        device_key: &synk_proto::identity::DeviceKey,
    ) -> Result<synk_proto::api::PresenceResponse, ClientError> {
        let path = paths::CONTACT_PRESENCE.replace("{device_key}", &device_key.to_base64());
        self.send::<(), _>(reqwest::Method::GET, &path, None, Some(session))
            .await?
            .ok_or_else(|| ClientError::Http("empty response body".into()))
    }

    /// Opens `GET /v1/events` (WebSocket; `ws://` or `wss://` from the base URL). The
    /// session goes in the upgrade's `Authorization` header, never in the URL.
    pub async fn events(&self, session: &SessionToken) -> Result<EventStream, ClientError> {
        use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;
        use tokio_tungstenite::tungstenite::http::HeaderValue;
        let url = match self.base.split_once("://") {
            Some(("https", rest)) => format!("wss://{rest}{}", paths::EVENTS),
            Some(("http", rest)) => format!("ws://{rest}{}", paths::EVENTS),
            _ => return Err(ClientError::Http("server URL must be http(s)".into())),
        };
        let mut req = url
            .into_client_request()
            .map_err(|e| ClientError::Http(e.to_string()))?;
        let auth = HeaderValue::from_str(&format!("Bearer {}", session.to_base64()))
            .map_err(|_| ClientError::Http("bad session".into()))?;
        req.headers_mut().insert("authorization", auth);
        req.headers_mut().insert(
            PROTOCOL_HEADER,
            HeaderValue::from_str(&PROTOCOL_VERSION.to_string())
                .map_err(|_| ClientError::Http("bad protocol header".into()))?,
        );
        match tokio_tungstenite::connect_async(req).await {
            Ok((ws, _)) => Ok(EventStream { ws }),
            Err(tokio_tungstenite::tungstenite::Error::Http(res)) => {
                let status = res.status().as_u16();
                let error = res
                    .body()
                    .as_deref()
                    .and_then(|b| serde_json::from_slice(b).ok())
                    .ok_or_else(|| {
                        ClientError::Http(format!("{status} without an ApiError body"))
                    })?;
                Err(ClientError::Api { status, error })
            }
            Err(e) => Err(ClientError::Http(e.to_string())),
        }
    }
}

/// One frame of the event stream.
#[derive(Debug)]
pub enum EventFrame {
    /// A server event.
    Event(Box<synk_proto::api::ServerEvent>),
    /// The server closed the stream with this code and reason (see
    /// `synk_proto::api::event_close`).
    Closed(Option<(u16, String)>),
}

/// An open `/v1/events` WebSocket.
#[derive(Debug)]
pub struct EventStream {
    ws: tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
}

impl EventStream {
    /// The next event or the close; `None` once the connection is gone.
    pub async fn next(&mut self) -> Option<Result<EventFrame, ClientError>> {
        use futures_util::StreamExt as _;
        use tokio_tungstenite::tungstenite::Message;
        loop {
            return match self.ws.next().await? {
                Ok(Message::Text(text)) => Some(
                    serde_json::from_str(text.as_str())
                        .map(|e| EventFrame::Event(Box::new(e)))
                        .map_err(|e| ClientError::Http(format!("bad event: {e}"))),
                ),
                Ok(Message::Close(frame)) => Some(Ok(EventFrame::Closed(
                    frame.map(|f| (u16::from(f.code), f.reason.as_str().to_owned())),
                ))),
                // Pings are answered by the WebSocket layer.
                Ok(_) => continue,
                Err(e) => Some(Err(ClientError::Http(e.to_string()))),
            };
        }
    }
}
