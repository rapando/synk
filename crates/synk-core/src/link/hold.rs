//! The server link as the engine's [`HoldService`] (held route, `docs/PROTOCOL.md`
//! §7.3): every hold-store call goes through the link's session (login when needed,
//! one re-login on `401`) and the client's retries; contact certificates and presence
//! come from the pinned directory; the hold secret from the key store.

use std::fmt;
use std::ops::Range;
use std::sync::Arc;

use bytes::Bytes;
use synk_proto::ByteBuf;
use synk_proto::api::{ApiErrorCode, CreateHoldRequest, HoldStatus};
use synk_proto::identity::{DeviceCert, DeviceKey};
use synk_proto::ids::HoldId;

use super::client::{ApiCallError, HoldDownload, HoldRole};
use super::directory::lock;
use super::{LinkError, Shared};
use crate::engine::{HoldBody, HoldError, HoldFuture, HoldService, HoldSide, PeerPresence};
use crate::identity::HoldSecret;

/// [`HoldService`] over a [`super::ServerLink`].
pub(crate) struct LinkHold(pub(crate) Arc<Shared>);

impl fmt::Debug for LinkHold {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "LinkHold({})", self.0.cfg.server_url)
    }
}

fn from_api(e: ApiCallError) -> HoldError {
    // A network failure, a rate limit, server trouble, or an answer that is not the
    // server's (a proxy, a captive portal): try again later.
    if e.is_transient() || matches!(e, ApiCallError::Protocol(_)) || e.is_unauthorized() {
        return HoldError::Unavailable(e.to_string());
    }
    match e.code() {
        Some(ApiErrorCode::QuotaExceeded) => HoldError::QuotaExceeded,
        Some(ApiErrorCode::Expired) => HoldError::Expired,
        Some(ApiErrorCode::NotFound) => HoldError::Gone,
        Some(ApiErrorCode::Forbidden) => HoldError::Forbidden,
        Some(ApiErrorCode::Conflict) => HoldError::Conflict(e.to_string()),
        _ => HoldError::Rejected(e.to_string()),
    }
}

fn from_link(e: LinkError) -> HoldError {
    match e {
        LinkError::Api(e) => from_api(e),
        // Not registered, refused by the server, key store trouble, shut down: nothing
        // to do for the transfer but wait.
        other => HoldError::Unavailable(other.to_string()),
    }
}

struct Download(HoldDownload);

impl HoldBody for Download {
    fn chunk(&mut self) -> HoldFuture<'_, Option<Bytes>> {
        Box::pin(async move { self.0.chunk().await.map_err(from_api) })
    }
}

impl HoldService for LinkHold {
    fn peer_presence(&self, peer: &DeviceKey) -> PeerPresence {
        let st = lock(&self.0.dir);
        if st.cert_of(peer).is_none() || !st.presence_live {
            PeerPresence::Unknown
        } else if st.is_online(peer) {
            PeerPresence::Online
        } else {
            PeerPresence::Offline
        }
    }

    fn peer_cert(&self, peer: &DeviceKey) -> Option<DeviceCert> {
        lock(&self.0.dir).cert_of(peer)
    }

    fn hold_secret(&self) -> Option<HoldSecret> {
        self.0.keys.hold_secret().ok()
    }

    fn create(&self, req: CreateHoldRequest) -> HoldFuture<'_, HoldStatus> {
        Box::pin(async move {
            let (client, req) = (&self.0.client, &req);
            self.0
                .authed(|t| async move { client.create_hold(&t, req).await })
                .await
                .map_err(from_link)
        })
    }

    fn status(&self, id: HoldId) -> HoldFuture<'_, HoldStatus> {
        Box::pin(async move {
            let (client, id) = (&self.0.client, &id);
            self.0
                .authed(|t| async move { client.hold_status(&t, id).await })
                .await
                .map_err(from_link)
        })
    }

    fn put_header(&self, id: HoldId, body: Bytes) -> HoldFuture<'_, ()> {
        Box::pin(async move {
            let (client, id, body) = (&self.0.client, &id, &body);
            self.0
                .authed(|t| async move { client.put_hold_object(&t, id, None, body.clone()).await })
                .await
                .map_err(from_link)
        })
    }

    fn put_segment(&self, id: HoldId, segment: u64, body: Bytes) -> HoldFuture<'_, ()> {
        Box::pin(async move {
            let (client, id, body) = (&self.0.client, &id, &body);
            self.0
                .authed(|t| async move {
                    client
                        .put_hold_object(&t, id, Some(segment), body.clone())
                        .await
                })
                .await
                .map_err(from_link)
        })
    }

    fn complete(&self, id: HoldId) -> HoldFuture<'_, HoldStatus> {
        Box::pin(async move {
            let (client, id) = (&self.0.client, &id);
            self.0
                .authed(|t| async move { client.complete_hold(&t, id).await })
                .await
                .map_err(from_link)
        })
    }

    fn cancel(&self, id: HoldId) -> HoldFuture<'_, ()> {
        Box::pin(async move {
            let (client, id) = (&self.0.client, &id);
            self.0
                .authed(|t| async move { client.cancel_hold(&t, id).await })
                .await
                .map_err(from_link)
        })
    }

    fn list(&self, side: HoldSide) -> HoldFuture<'_, Vec<HoldStatus>> {
        Box::pin(async move {
            let client = &self.0.client;
            let role = match side {
                HoldSide::Sender => HoldRole::Sender,
                HoldSide::Receiver => HoldRole::Receiver,
            };
            self.0
                .authed(|t| async move { client.holds(&t, role).await })
                .await
                .map(|l| l.holds)
                .map_err(from_link)
        })
    }

    fn get_header(&self, id: HoldId, max: usize) -> HoldFuture<'_, Vec<u8>> {
        Box::pin(async move {
            let (client, id) = (&self.0.client, &id);
            let mut body = self
                .0
                .authed(|t| async move { client.open_hold_object(&t, id, None, None, None).await })
                .await
                .map_err(from_link)?;
            // Read with a bound: the server is not trusted to keep to the size limit.
            let mut out = Vec::new();
            while let Some(piece) = body.chunk().await.map_err(from_api)? {
                if out.len() + piece.len() > max {
                    return Err(HoldError::Rejected("the header object is too large".into()));
                }
                out.extend_from_slice(&piece);
            }
            Ok(out)
        })
    }

    fn get_segment(
        &self,
        id: HoldId,
        segment: u64,
        range: Range<u64>,
    ) -> HoldFuture<'_, Box<dyn HoldBody>> {
        Box::pin(async move {
            let (client, id, range) = (&self.0.client, &id, &range);
            let expect = range.end.saturating_sub(range.start);
            let body = self
                .0
                .authed(|t| async move {
                    client
                        .open_hold_object(&t, id, Some(segment), Some(range.clone()), Some(expect))
                        .await
                })
                .await
                .map_err(from_link)?;
            Ok(Box::new(Download(body)) as Box<dyn HoldBody>)
        })
    }

    fn delivered(&self, id: HoldId, receipt: ByteBuf) -> HoldFuture<'_, ()> {
        Box::pin(async move {
            let (client, id) = (&self.0.client, &id);
            let req = &synk_proto::api::HoldDeliveredRequest { receipt };
            self.0
                .authed(|t| async move { client.hold_delivered(&t, id, req).await })
                .await
                .map_err(from_link)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn api(status: u16, code: ApiErrorCode) -> ApiCallError {
        ApiCallError::Api {
            status,
            code,
            message: "m".into(),
            retry_after_secs: None,
        }
    }

    #[test]
    fn server_answers_map_to_hold_errors() {
        assert_eq!(
            from_api(api(413, ApiErrorCode::QuotaExceeded)),
            HoldError::QuotaExceeded
        );
        assert_eq!(
            from_api(api(409, ApiErrorCode::QuotaExceeded)),
            HoldError::QuotaExceeded
        );
        assert_eq!(
            from_api(api(410, ApiErrorCode::Expired)),
            HoldError::Expired
        );
        assert_eq!(from_api(api(404, ApiErrorCode::NotFound)), HoldError::Gone);
        assert_eq!(
            from_api(api(403, ApiErrorCode::Forbidden)),
            HoldError::Forbidden
        );
        assert!(matches!(
            from_api(api(409, ApiErrorCode::Conflict)),
            HoldError::Conflict(_)
        ));
        assert!(matches!(
            from_api(api(400, ApiErrorCode::BadRequest)),
            HoldError::Rejected(_)
        ));
        // Anything that may pass: wait and try again.
        for e in [
            api(503, ApiErrorCode::Internal),
            api(429, ApiErrorCode::RateLimited),
            api(401, ApiErrorCode::Unauthorized),
            ApiCallError::Network("refused".into()),
            ApiCallError::Protocol("not JSON".into()),
        ] {
            assert!(from_api(e).is_transient());
        }
        assert!(from_link(LinkError::NotRegistered).is_transient());
        assert!(from_link(LinkError::Unauthorised).is_transient());
    }
}
