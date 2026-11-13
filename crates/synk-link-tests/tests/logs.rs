//! No secret reaches the logs (CLAUDE.md, device-identity skill): session tokens,
//! invite tokens, transport/hold/device private keys, at debug level for everything and
//! trace for the engine and the server, through a whole flow (register, invite,
//! transfer, session expiry and re-login, rotation, removal). Its own test binary
//! because it installs the global log subscriber.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use data_encoding::{BASE64, BASE64URL_NOPAD, HEXLOWER};
use synk_core::TransferState;
use synk_core::link::{LinkEvent, LinkState};
use synk_link_tests::{Device, EngineOpts, server, wait_until, write_file};

#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<u8>>>);

impl Write for Capture {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Capture {
    type Writer = Capture;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

/// Every printable form of `secret` a log line could carry.
fn forms(secret: &[u8]) -> Vec<String> {
    let mut v = vec![
        BASE64URL_NOPAD.encode(secret),
        BASE64.encode(secret),
        HEXLOWER.encode(secret),
    ];
    // Debug of a byte array: "[1, 2, 3, …".
    let dbg: Vec<String> = secret.iter().take(8).map(|b| b.to_string()).collect();
    v.push(format!("[{}", dbg.join(", ")));
    v
}

fn secrets_of(d: &Device, out: &mut Vec<(String, Vec<u8>)>) {
    let keys = d.link.keys();
    if let Some(s) = keys.session() {
        out.push((format!("{} session", d.name), s.token.0.to_vec()));
    }
    if let Ok(id) = keys.identity() {
        out.push((
            format!("{} transport secret", d.name),
            id.transport_secret().to_bytes().to_vec(),
        ));
    }
    out.push((
        format!("{} hold secret", d.name),
        keys.hold_secret().expect("hold").to_bytes().to_vec(),
    ));
    if let Some(p8) = d.secrets.read("device-key").expect("read") {
        let doc = p8.as_bytes().to_vec();
        // The private scalar is the first 32-byte OCTET STRING (04 20 …) of the
        // PKCS#8 document (RFC 5915 ECPrivateKey inside).
        if let Some(i) = doc.windows(2).position(|w| w == [0x04, 0x20])
            && let Some(scalar) = doc.get(i + 2..i + 34)
        {
            out.push((format!("{} device private key", d.name), scalar.to_vec()));
        }
        out.push((format!("{} device key document", d.name), doc));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_secrets_in_logs() {
    let capture = Capture::default();
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::new(
            "debug,synk_core=trace,synk_server=trace,synk_link_tests=trace",
        ))
        .with_writer(capture.clone())
        .with_ansi(false)
        .init();
    let srv = server!();
    let (base, relay) = (srv.base(), srv.relay_url());
    let mut secrets: Vec<(String, Vec<u8>)> = Vec::new();

    let mut alice = Device::new("alice", &base, &relay);
    let mut bob = Device::new("bob", &base, &relay);
    alice.register().await;
    bob.register().await;
    secrets_of(&alice, &mut secrets);
    secrets_of(&bob, &mut secrets);

    let inv = alice.link.create_invite().await.expect("invite");
    secrets.push(("invite token".into(), inv.token.0.to_vec()));
    bob.link.preview_invite(&inv.token).await.expect("preview");
    bob.link.accept_invite(&inv.token).await.expect("accept");
    for d in [&mut alice, &mut bob] {
        d.link.start();
        d.start_engine(EngineOpts::default()).await;
    }
    wait_until("alice sees bob", || alice.link.contact("bob")).await;

    let src = alice.dir.0.join("log-test.bin");
    write_file(&src, 400_000, 11);
    let id = alice
        .engine()
        .send(
            bob.link.keys().device_key(),
            vec![src],
            Some("hello".into()),
        )
        .await
        .expect("send");
    alice
        .wait_state(id, "delivered", |s| *s == TransferState::Delivered)
        .await;

    // Session expiry: re-login on calls and on the event stream.
    srv.clock.advance(13 * 3600);
    alice.link.refresh_contacts().await.expect("refresh");
    bob.link.refresh_contacts().await.expect("refresh");
    secrets_of(&alice, &mut secrets);
    secrets_of(&bob, &mut secrets);

    // Rotation and restart.
    bob.link.rotate_keys().await.expect("rotate");
    bob.stop_engine().await;
    bob.start_engine(EngineOpts::default()).await;
    secrets_of(&bob, &mut secrets);
    bob.wait_link("online", |e| *e == LinkEvent::State(LinkState::Online))
        .await;
    alice.link.remove_contact("bob").await.expect("remove");
    tokio::time::sleep(Duration::from_secs(1)).await;
    alice.stop_engine().await;
    bob.stop_engine().await;

    let logs = String::from_utf8_lossy(&capture.0.lock().unwrap()).into_owned();
    assert!(
        logs.len() > 1000,
        "logs were captured ({} bytes)",
        logs.len()
    );
    for (what, secret) in &secrets {
        for form in forms(secret) {
            assert!(
                !logs.contains(&form),
                "{what} appears in the logs (as {form:.12}…)"
            );
        }
    }
    // Bearer headers are never logged.
    // (The migration SQL logged by sqlx mentions bearer tokens in a comment.)
    if let Some(line) = logs.lines().find(|l| {
        let l = l.to_ascii_lowercase();
        l.contains("authorization") && l.contains("bearer ") && !l.contains("sqlx::query")
    }) {
        panic!("an Authorization header was logged: {line:.200}");
    }
}
