//! The link's background tasks: the `/v1/events` stream and presence publishing
//! (`docs/PROTOCOL.md` §8.2 "Events", "Presence").

use std::sync::Arc;
use std::time::Duration;

use synk_proto::api::{AccountStatus, PeerAddr, ServerEvent, event_close};

use super::client::EventFrame;
use super::directory::{Presence, lock};
use super::{LinkError, LinkEvent, LinkState, Shared};
use crate::net::RelayState;

/// `delay` with ±20% jitter.
fn jittered(delay: Duration) -> Duration {
    let r = crate::identity::random_bytes::<1>()
        .map(|b| u32::from(b[0]))
        .unwrap_or(128);
    delay.mul_f64(0.8 + f64::from(r) / 255.0 * 0.4)
}

/// How an event connection ended.
#[derive(Debug, PartialEq, Eq)]
enum End {
    /// The link stops.
    Stopped,
    /// Asked to reconnect now.
    Kicked,
    /// 4001: log in again, then reconnect.
    SessionEnded,
    /// 4008: reconnect at once.
    TooSlow,
    /// 4009: another connection of this device took over; do not reconnect.
    Replaced,
    /// Network loss, server shutdown, idle timeout: reconnect with backoff.
    Lost,
}

/// Resolves once the link stops.
async fn stopped(stop: &mut tokio::sync::watch::Receiver<bool>) {
    // The guard of `wait_for` must not live across another await.
    let _ = stop.wait_for(|v| *v).await.map(|_| ());
}

/// Waits `d`, or less if the link stops or a reconnect is asked for. True if stopping.
async fn pause(s: &Shared, d: Duration) -> bool {
    let mut stop = s.stop.subscribe();
    tokio::select! {
        () = stopped(&mut stop) => true,
        () = tokio::time::sleep(d) => s.stopping(),
        () = s.kick_events.notified() => s.stopping(),
    }
}

/// Keeps the event stream connected until the link stops.
pub(super) async fn events_loop(s: Arc<Shared>) {
    let mut delay = s.cfg.reconnect_min;
    loop {
        if s.stopping() {
            break;
        }
        let token = match s.session().await {
            Ok(t) => t,
            Err(LinkError::Unauthorised) => {
                s.set_state(LinkState::Unauthorised);
                // A released device stays refused; check rarely.
                if pause(&s, s.cfg.reconnect_max.max(Duration::from_secs(60))).await {
                    break;
                }
                continue;
            }
            Err(LinkError::NotRegistered) => {
                if pause(&s, Duration::from_secs(1)).await {
                    break;
                }
                continue;
            }
            Err(e) => {
                tracing::debug!(error = %e, "event stream: login failed");
                s.set_state(LinkState::Offline);
                if pause(&s, jittered(delay)).await {
                    break;
                }
                delay = (delay * 2).min(s.cfg.reconnect_max);
                continue;
            }
        };
        let stream = match s.client.events(&token).await {
            Ok(stream) => stream,
            Err(e) if e.is_unauthorized() => {
                // Session expired between the check and the upgrade.
                let _ = s.keys.clear_session(&token);
                if pause(&s, jittered(s.cfg.reconnect_min)).await {
                    break;
                }
                continue;
            }
            Err(e) => {
                tracing::debug!(error = %e, "event stream: connect failed");
                s.set_state(LinkState::Offline);
                if pause(&s, jittered(delay)).await {
                    break;
                }
                delay = (delay * 2).min(s.cfg.reconnect_max);
                continue;
            }
        };
        let (end, healthy) = run_stream(&s, stream).await;
        lock(&s.dir).presence_live = false;
        if healthy {
            delay = s.cfg.reconnect_min;
        }
        tracing::debug!(?end, "event stream ended");
        match end {
            End::Stopped => break,
            End::Kicked | End::TooSlow => s.set_state(LinkState::Connecting),
            End::SessionEnded => {
                s.set_state(LinkState::Connecting);
                let _ = s.keys.clear_session(&token);
            }
            End::Replaced => {
                s.set_state(LinkState::Replaced);
                // Only an explicit reconnect (or stop) brings it back.
                let mut stop = s.stop.subscribe();
                tokio::select! {
                    () = stopped(&mut stop) => break,
                    () = s.kick_events.notified() => {}
                }
            }
            End::Lost => {
                s.set_state(LinkState::Offline);
                if pause(&s, jittered(delay)).await {
                    break;
                }
                delay = (delay * 2).min(s.cfg.reconnect_max);
            }
        }
    }
    lock(&s.dir).presence_live = false;
}

/// Reads one event connection until it ends. Returns how, and whether it got as far
/// as the snapshot (then the backoff starts over).
async fn run_stream(s: &Arc<Shared>, mut stream: super::client::EventStream) -> (End, bool) {
    let mut stop = s.stop.subscribe();
    let mut healthy = false;
    loop {
        let frame = tokio::select! {
            () = stopped(&mut stop) => {
                stream.close().await;
                return (End::Stopped, healthy);
            }
            () = s.kick_events.notified() => {
                stream.close().await;
                return (End::Kicked, healthy);
            }
            f = tokio::time::timeout(s.cfg.events_idle_timeout, stream.next()) => f,
        };
        let frame = match frame {
            Err(_) => return (End::Lost, healthy),
            Ok(None) | Ok(Some(Err(_))) => return (End::Lost, healthy),
            Ok(Some(Ok(frame))) => frame,
        };
        match frame {
            EventFrame::KeepAlive => {}
            EventFrame::Closed(code) => {
                let end = match code.map(|(c, _)| c) {
                    Some(event_close::SESSION_ENDED) => End::SessionEnded,
                    Some(event_close::TOO_SLOW) => End::TooSlow,
                    Some(event_close::REPLACED) => End::Replaced,
                    _ => End::Lost,
                };
                return (end, healthy);
            }
            EventFrame::Event(ev) => {
                let first = !healthy;
                if first && !matches!(*ev, ServerEvent::PresenceSnapshot { .. }) {
                    // The protocol promises the snapshot first; without it the cache
                    // cannot be trusted.
                    return (End::Lost, healthy);
                }
                on_event(s, *ev).await;
                if first {
                    healthy = true;
                    // Account status events are not replayed either: read it now. A
                    // failed read keeps the last known status.
                    if let Err(e) = s.fetch_account().await {
                        tracing::debug!(error = %e, "account status look-up failed");
                    }
                    if !approved_or_unknown(s.account()) {
                        // Only the event stream is kept until the approval arrives
                        // (`AccountStatus`, which reconnects the stream).
                        s.set_state(LinkState::Online);
                        continue;
                    }
                    // Nothing is replayed after a reconnect: re-read the contact list.
                    if let Err(e) = s.refresh_contacts().await {
                        tracing::debug!(error = %e, "contact list refresh failed");
                    }
                    s.set_state(LinkState::Online);
                    if let Some(h) = s.hooks() {
                        h.connected();
                    }
                    // Hold events are not replayed either: the engine re-reads its
                    // holds and continues what waited for the server.
                    if let Some(engine) = s.engine() {
                        engine.link_connected();
                    }
                    // The server may have restarted (presence is in memory there).
                    s.republish.notify_one();
                }
            }
        }
    }
}

/// Applies one server event.
async fn on_event(s: &Arc<Shared>, ev: ServerEvent) {
    match ev {
        ServerEvent::PresenceSnapshot { contacts } => {
            let online = lock(&s.dir).apply_snapshot(&contacts);
            for d in online {
                s.contact_online(&d);
            }
        }
        ServerEvent::ContactOnline { device_key, addr } => {
            let came = lock(&s.dir).set_presence(
                device_key,
                Presence {
                    online: true,
                    addr: Some(addr),
                },
            );
            if came {
                s.contact_online(&device_key);
            } else if let Some(engine) = s.engine() {
                // Same contact, new address: a waiting dial may succeed now.
                engine.retry_peer(&device_key);
            }
        }
        ServerEvent::ContactOffline { device_key } => {
            let name = {
                let mut st = lock(&s.dir);
                let was = st.is_online(&device_key);
                st.set_presence(
                    device_key,
                    Presence {
                        online: false,
                        addr: None,
                    },
                );
                was.then(|| st.username_of(&device_key)).flatten()
            };
            if let Some(username) = name {
                s.emit(LinkEvent::ContactOffline {
                    username,
                    device_key,
                });
            }
            // Sends waiting for this contact go to the hold store now.
            if let Some(engine) = s.engine() {
                engine.peer_presence(&device_key, false);
            }
        }
        ServerEvent::ContactConnected { contact } => {
            // Errors (key change, invalid certificate) are reported by `take_contact`.
            let _ = s.take_contact(&contact).await;
        }
        ServerEvent::ContactRemoved { device_key } => {
            let hit = match s.update_pins(|st| st.remove_device(&device_key)).await {
                Ok(hit) => hit,
                // Not saved: cut off in memory anyway (a restriction never waits for the
                // disk); the next contact list read records it.
                Err(_) => lock(&s.dir).remove_device(&device_key),
            };
            if hit {
                s.cut_off(&device_key);
                s.emit(LinkEvent::ContactsChanged);
            }
        }
        ServerEvent::ContactCertRotated { cert } => {
            // The new certificate (and its transport key) is usable once it is on disk.
            if let Ok(true) = s.update_pins(|st| st.update_cert(&cert)).await {
                s.emit(LinkEvent::ContactsChanged);
                if let Some(engine) = s.engine() {
                    // A session still on the old transport key ends (security review
                    // L5); the peer is dialled again and must show the new certificate.
                    engine.peer_cert_rotated(&cert);
                    engine.retry_peer(&cert.device_key);
                }
            }
        }
        ev @ (ServerEvent::HoldReady { .. }
        | ServerEvent::HoldDelivered { .. }
        | ServerEvent::HoldExpired { .. }) => {
            if let Some(h) = s.hooks() {
                h.hold_event(&ev);
            }
            if let Some(engine) = s.engine() {
                engine.hold_event(&ev);
            }
        }
        ServerEvent::AccountStatus { status } => {
            let was = s.account();
            s.set_account(Some(status));
            if status == AccountStatus::Approved && was != Some(AccountStatus::Approved) {
                // Approved now: reconnect the stream, whose first frame reads the
                // contacts and starts what waited for the server.
                s.kick_events.notify_one();
            }
        }
        ServerEvent::Unknown => {}
    }
}

/// The link works normally for an approved account, and for one whose status is not
/// known (an installation from before account approval, offline since).
pub(crate) fn approved_or_unknown(status: Option<AccountStatus>) -> bool {
    matches!(status, None | Some(AccountStatus::Approved))
}

/// Publishes presence after every relay (re)connect and address change of the attached
/// engine, and reports the relay state.
pub(super) async fn presence_loop(s: Arc<Shared>) {
    let mut stop = s.stop.subscribe();
    let mut last_relay: Option<RelayState> = None;
    let mut published: Option<PeerAddr> = None;
    let mut retry_delay = s.cfg.reconnect_min;
    let mut attached = s.engine();
    let mut changes = attached.as_ref().and_then(|e| e.net_changes());
    loop {
        if s.stopping() {
            break;
        }
        // A restarted engine (key rotation) replaces the old one.
        let current = s.engine();
        let same = match (&current, &attached) {
            (Some(a), Some(b)) => a.is_same(b),
            (None, None) => true,
            _ => false,
        };
        if !same {
            attached = current;
            changes = attached.as_ref().and_then(|e| e.net_changes());
            published = None;
            last_relay = None;
        }
        let status = attached.as_ref().and_then(|e| e.net_status());
        let mut wait = None;
        if let Some(status) = status {
            if last_relay.as_ref() != Some(&status.relay) {
                if status.relay != RelayState::Connected {
                    // The server forgets the address when the relay connection ends.
                    published = None;
                }
                if let RelayState::Refused(reason) = &status.relay {
                    tracing::warn!(reason = %reason, "the relay refuses this device");
                }
                s.emit(LinkEvent::Relay(status.relay.clone()));
                last_relay = Some(status.relay.clone());
            }
            if status.relay == RelayState::Connected
                && published.as_ref() != Some(&status.addr)
                && s.keys.is_registered()
            {
                match s.publish(&status.addr).await {
                    Ok(()) => {
                        tracing::debug!(
                            direct = status.addr.direct_addrs.len(),
                            "presence published"
                        );
                        published = Some(status.addr);
                        retry_delay = s.cfg.reconnect_min;
                    }
                    Err(e) => {
                        tracing::debug!(error = %e, "presence publish failed");
                        wait = Some(jittered(retry_delay));
                        retry_delay = (retry_delay * 2).min(s.cfg.reconnect_max);
                    }
                }
            }
        }
        let net_change = async {
            match changes.as_mut() {
                Some(c) => {
                    if !c.changed().await {
                        std::future::pending::<()>().await;
                    }
                }
                None => std::future::pending::<()>().await,
            }
        };
        let retry = async {
            match wait {
                Some(d) => tokio::time::sleep(d).await,
                None => std::future::pending::<()>().await,
            }
        };
        tokio::select! {
            () = stopped(&mut stop) => break,
            () = net_change => {
                // Addresses arrive in bursts while the endpoint starts; publish the
                // settled one.
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
            () = s.republish.notified() => published = None,
            () = retry => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{offline_link, temp_dir};
    use super::*;

    #[test]
    fn only_approved_or_unknown_accounts_work_normally() {
        assert!(approved_or_unknown(None));
        assert!(approved_or_unknown(Some(AccountStatus::Approved)));
        for s in [
            AccountStatus::Pending,
            AccountStatus::Rejected,
            AccountStatus::Disabled,
            AccountStatus::Unknown,
        ] {
            assert!(!approved_or_unknown(Some(s)), "{s:?}");
        }
    }

    #[tokio::test]
    async fn account_status_events_update_the_link_and_approval_reconnects() {
        let dir = temp_dir("account-event");
        let (link, mut rx) = offline_link(&dir);
        let s = link.shared.clone();
        on_event(
            &s,
            ServerEvent::AccountStatus {
                status: AccountStatus::Pending,
            },
        )
        .await;
        assert_eq!(link.account_status(), Some(AccountStatus::Pending));
        assert_eq!(
            rx.try_recv().ok(),
            Some(LinkEvent::AccountStatus(AccountStatus::Pending))
        );
        // Not approved: no reconnect asked for.
        let kicked = tokio::time::timeout(Duration::from_millis(50), s.kick_events.notified());
        assert!(kicked.await.is_err());
        on_event(
            &s,
            ServerEvent::AccountStatus {
                status: AccountStatus::Approved,
            },
        )
        .await;
        assert_eq!(link.account_status(), Some(AccountStatus::Approved));
        assert_eq!(
            rx.try_recv().ok(),
            Some(LinkEvent::AccountStatus(AccountStatus::Approved))
        );
        // Approved: the event stream reconnects (and then reads the contacts).
        let kicked = tokio::time::timeout(Duration::from_secs(1), s.kick_events.notified());
        assert!(kicked.await.is_ok());
        on_event(
            &s,
            ServerEvent::AccountStatus {
                status: AccountStatus::Disabled,
            },
        )
        .await;
        assert_eq!(
            rx.try_recv().ok(),
            Some(LinkEvent::AccountStatus(AccountStatus::Disabled))
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
