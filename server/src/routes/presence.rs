//! Presence (PROTOCOL §8.2 "Presence"): publish the caller's address, look up a
//! connected contact's.
//!
//! `GET /v1/presence/{device_key}` answers only for a connected contact. Anything else
//! (unknown or malformed key, released device, one-sided add, stranger) is the same
//! 404 `not_found`, from the same single query.

use std::net::SocketAddr;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use synk_proto::FromBase64;
use synk_proto::api::{PeerAddr, PresenceResponse, PublishPresenceRequest};
use synk_proto::identity::DeviceKey;

use crate::auth::Authed;
use crate::db;
use crate::error::{ApiErr, ApiJson};
use crate::presence;
use crate::state::AppState;

/// Most direct addresses one device may publish.
pub const MAX_DIRECT_ADDRS: usize = 32;
/// Longest relay URL accepted.
pub const MAX_RELAY_URL_LEN: usize = 512;

/// `PUT /v1/presence` → 204. Stores the address; if the device is online, its contacts
/// get `ContactOnline` with it.
pub(super) async fn publish(
    State(state): State<AppState>,
    authed: Authed,
    ApiJson(req): ApiJson<PublishPresenceRequest>,
) -> Result<StatusCode, ApiErr> {
    state.limiter.check(
        "presence_put_device",
        state.config.rate_limits.presence_put_device,
        &authed.device_id.to_be_bytes(),
    )?;
    check_addr(&req.addr)?;
    let current = db::devices::transport_key_of(&state.db, authed.device_id)
        .await?
        .ok_or_else(|| ApiErr::unauthorized("session expired or unknown"))?;
    if req.addr.transport_key != current {
        return Err(ApiErr::bad_request(
            "addr.transport_key must be this device's current transport key",
        ));
    }
    let now = state.now();
    state
        .presence
        .store()
        .publish(authed.device_id, req.addr, now);
    if state.presence.store().get(authed.device_id, now).online {
        presence::announce(&state, authed.device_id, authed.device_key).await;
    }
    tracing::debug!(device_id = authed.device_id, "presence published");
    Ok(StatusCode::NO_CONTENT)
}

/// `GET /v1/presence/{device_key}` → [`PresenceResponse`] for a connected contact.
pub(super) async fn get(
    State(state): State<AppState>,
    authed: Authed,
    Path(device_key): Path<String>,
) -> Result<ApiJson<PresenceResponse>, ApiErr> {
    state.limiter.check(
        "presence_get_device",
        state.config.rate_limits.presence_get_device,
        &authed.device_id.to_be_bytes(),
    )?;
    let key = DeviceKey::from_base64(&device_key).unwrap_or(DeviceKey([0; 65]));
    let contact = db::contacts::connected_contact_by_key(&state.db, authed.device_id, &key)
        .await?
        .ok_or_else(ApiErr::not_found)?;
    Ok(ApiJson(state.presence.response(contact, key, state.now())))
}

/// Bounds and syntax of a published address (the transport key is checked against the
/// database by the caller).
fn check_addr(addr: &PeerAddr) -> Result<(), ApiErr> {
    if let Some(url) = &addr.relay_url {
        let ok = url.len() <= MAX_RELAY_URL_LEN
            && (url.starts_with("https://") || url.starts_with("http://"))
            && !url.chars().any(|c| c.is_whitespace() || c.is_control());
        if !ok {
            return Err(ApiErr::bad_request(
                "addr.relay_url must be an http(s) URL of at most 512 bytes",
            ));
        }
    }
    if addr.direct_addrs.len() > MAX_DIRECT_ADDRS {
        return Err(ApiErr::bad_request(
            "addr.direct_addrs has too many entries",
        ));
    }
    if addr
        .direct_addrs
        .iter()
        .any(|a| a.parse::<SocketAddr>().is_err())
    {
        return Err(ApiErr::bad_request(
            "addr.direct_addrs entries must be ip:port socket addresses",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use synk_proto::identity::TransportKey;

    use super::*;

    fn addr(relay: Option<&str>, direct: &[&str]) -> PeerAddr {
        PeerAddr {
            transport_key: TransportKey([1; 32]),
            relay_url: relay.map(str::to_owned),
            direct_addrs: direct.iter().map(|s| (*s).to_owned()).collect(),
        }
    }

    #[test]
    fn accepts_well_formed_addresses() {
        assert!(check_addr(&addr(None, &[])).is_ok());
        assert!(
            check_addr(&addr(
                Some("https://relay.example/"),
                &["192.168.1.2:4433", "[fe80::1]:4433"]
            ))
            .is_ok()
        );
    }

    #[test]
    fn rejects_malformed_addresses() {
        for bad in [
            addr(Some("ftp://relay"), &[]),
            addr(Some("https://relay example"), &[]),
            addr(Some(&format!("https://{}", "a".repeat(600))), &[]),
            addr(None, &["relay.example:4433"]),
            addr(None, &["10.0.0.1"]),
            addr(None, &["10.0.0.1:1"; MAX_DIRECT_ADDRS + 1]),
        ] {
            assert!(check_addr(&bad).is_err(), "{bad:?}");
        }
    }
}
