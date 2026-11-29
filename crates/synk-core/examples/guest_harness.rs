//! Test harness for the guest page's node end-to-end tests (`guest-page/test/`).
//!
//! Starts the real guest listener on 127.0.0.1, prints one JSON line per event on stdout
//! and reads one command per line on stdin:
//!
//! - `{"event":"ready","link":...,"dir":...}` once, then
//!   `{"event":"waiting","batch":...,"files":N,"total":N}` for each batch that waits,
//!   `{"event":"transfer","what":...}` for engine events (state words only).
//! - commands: `allow <batch>`, `decline <batch>`, `stop`, `quit`.
//!
//! Usage: `guest_harness <dir> [chunk_log2]`; the chunk exponent (default 18, 16..=24)
//! is what the listener offers in `GET info`.
//!
//! The link printed is a bearer secret for a loopback-only test listener; this binary only
//! builds with the `guest-test-loopback` feature and is never shipped.

use std::io::BufRead;
use std::net::Ipv4Addr;

use synk_core::events::TransferEvent;
use synk_core::guest::{GuestConfig, GuestInterface, GuestNotice, GuestReceiver};
use synk_proto::bytes::FromBase64;
use synk_proto::guest::GuestBatchId;
use tokio::sync::mpsc;

fn say(value: serde_json::Value) {
    println!("{value}");
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = std::env::args()
        .nth(1)
        .ok_or("usage: guest_harness <dir> [chunk_log2]")?;
    let chunk_log2: u8 = match std::env::args().nth(2) {
        Some(v) => v.parse()?,
        None => 18, // the tests' default; the product default is GUEST_CHUNK_LOG2 (22)
    };
    std::fs::create_dir_all(&dir)?;
    let iface = GuestInterface::new(Ipv4Addr::LOCALHOST, 8)?;
    let mut cfg = GuestConfig::new("alice", iface, dir.clone().into());
    cfg.quarantine = false;
    cfg.chunk_log2 = chunk_log2;
    let (etx, mut erx) = mpsc::unbounded_channel();
    let (rx, mut notices) = GuestReceiver::start(cfg, etx).await?;
    say(serde_json::json!({ "event": "ready", "link": rx.link(), "dir": dir }));

    let (ctx, mut crx) = mpsc::unbounded_channel::<String>();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines().map_while(Result::ok) {
            if ctx.send(line).is_err() {
                break;
            }
        }
        let _ = ctx.send("quit".into());
    });

    loop {
        tokio::select! {
            Some(n) = notices.recv() => match n {
                GuestNotice::Waiting(o) => say(serde_json::json!({
                    "event": "waiting", "batch": o.batch.to_base64(),
                    "files": o.files.len(), "total": o.total,
                })),
                GuestNotice::Gone { batch, why } => say(serde_json::json!({
                    "event": "gone", "batch": batch.to_base64(), "why": format!("{why:?}"),
                })),
            },
            Some(ev) = erx.recv() => {
                let what = match ev {
                    TransferEvent::State { state, .. } => format!("state {state:?}"),
                    TransferEvent::FileDone { file_index, .. } => format!("file_done {file_index}"),
                    TransferEvent::FileFailed { file_index, code, .. } => format!("file_failed {file_index} {code:?}"),
                    _ => continue,
                };
                say(serde_json::json!({ "event": "transfer", "what": what }));
            }
            Some(line) = crx.recv() => {
                let mut parts = line.split_whitespace();
                match (parts.next(), parts.next()) {
                    (Some("allow"), Some(b)) => {
                        let r = match GuestBatchId::from_base64(b) {
                            Ok(id) => rx.allow(id).await.map_err(|e| e.to_string()),
                            Err(e) => Err(e.to_string()),
                        };
                        say(serde_json::json!({ "event": "allowed", "ok": r.is_ok() }));
                    }
                    (Some("decline"), Some(b)) => {
                        let r = match GuestBatchId::from_base64(b) {
                            Ok(id) => rx.decline(id).await.map_err(|e| e.to_string()),
                            Err(e) => Err(e.to_string()),
                        };
                        say(serde_json::json!({ "event": "declined", "ok": r.is_ok() }));
                    }
                    (Some("stop"), _) => rx.stop().await,
                    (Some("quit"), _) => break,
                    _ => {}
                }
            }
        }
    }
    rx.stop().await;
    Ok(())
}
