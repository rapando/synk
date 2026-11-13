//! Terminal driver for the Synk engine.
//!
//! Commands:
//!
//! - (none) / `version`: print the engine version.
//! - `spike-recv` / `spike-send`: SPIKE (task 2) two-process transfer over iroh; see
//!   `docs/PROTOCOL.md` §10. Throwaway: task 3 replaces them with `send` / `receive`.

use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use synk_core::net::spike::{self, RecvOptions, SpikeReport};

const USAGE: &str = "usage:
  synk-cli [version]
  synk-cli spike-recv [--out DIR] [--ticket-file FILE] [--lanes N] [--leaves-per-request N]
                      [--relay ALLOW_FILE [--relay-only]]   (relay needs --features spike-relay)
  synk-cli spike-send (--ticket TICKET | --ticket-file FILE) [--register ALLOW_FILE] FILE";

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        None | Some("version") => {
            println!("{}", synk_core::engine_version());
            Ok(())
        }
        Some("spike-recv") => runtime()?.block_on(spike_recv(&args[1..])),
        Some("spike-send") => runtime()?.block_on(spike_send(&args[1..])),
        Some("-h" | "--help" | "help") => {
            println!("{USAGE}");
            Ok(())
        }
        Some(other) => bail!("unknown command {other:?}\n{USAGE}"),
    }
}

fn runtime() -> Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("starting tokio")
}

/// Pulls `--flag value` out of `args`.
fn take(args: &mut Vec<String>, flag: &str) -> Result<Option<String>> {
    match args.iter().position(|a| a == flag) {
        None => Ok(None),
        Some(i) => {
            if i + 1 >= args.len() {
                bail!("{flag} needs a value");
            }
            let v = args.remove(i + 1);
            args.remove(i);
            Ok(Some(v))
        }
    }
}

fn take_switch(args: &mut Vec<String>, flag: &str) -> bool {
    match args.iter().position(|a| a == flag) {
        Some(i) => {
            args.remove(i);
            true
        }
        None => false,
    }
}

fn print_report(role: &str, r: &SpikeReport) {
    println!(
        "{role}: {} bytes ({} leaves) in {:.2?} = {:.1} MiB/s",
        r.size,
        r.leaves,
        r.elapsed,
        r.mib_per_sec()
    );
    println!("{role}: blake3 {}", r.root_hex);
    println!("{role}: file {}", r.file.display());
    if r.lanes > 0 {
        println!("{role}: lanes {}", r.lanes);
    }
    println!("{role}: selected path at end: {}", r.path);
    for p in &r.paths_seen {
        println!("{role}: path seen: {p}");
    }
}

async fn spike_recv(args: &[String]) -> Result<()> {
    let mut args = args.to_vec();
    let out = take(&mut args, "--out")?.unwrap_or_else(|| "spike-out".into());
    let ticket_file = take(&mut args, "--ticket-file")?;
    let lanes = take(&mut args, "--lanes")?
        .map(|v| v.parse())
        .transpose()
        .context("--lanes")?
        .unwrap_or(4);
    let leaves_per_request = take(&mut args, "--leaves-per-request")?
        .map(|v| v.parse())
        .transpose()
        .context("--leaves-per-request")?
        .unwrap_or(4);
    let relay = take(&mut args, "--relay")?.map(PathBuf::from);
    let relay_only = take_switch(&mut args, "--relay-only");
    if !args.is_empty() {
        bail!("unexpected arguments {args:?}\n{USAGE}");
    }
    let opts = RecvOptions {
        out_dir: PathBuf::from(out),
        lanes,
        leaves_per_request,
        relay_allow_file: relay,
        relay_only,
    };
    let report = spike::receive(opts, |ticket| {
        println!("ticket: {ticket}");
        if let Some(path) = &ticket_file {
            // Written atomically so a waiting sender never reads half a ticket.
            let tmp = format!("{path}.tmp");
            let ok = std::fs::write(&tmp, ticket).and_then(|()| std::fs::rename(&tmp, path));
            if let Err(e) = ok {
                eprintln!("could not write ticket file: {e}");
            }
        }
    })
    .await?;
    print_report("recv", &report);
    Ok(())
}

async fn spike_send(args: &[String]) -> Result<()> {
    let mut args = args.to_vec();
    let ticket = match (
        take(&mut args, "--ticket")?,
        take(&mut args, "--ticket-file")?,
    ) {
        (Some(t), None) => t,
        (None, Some(f)) => std::fs::read_to_string(&f).with_context(|| format!("reading {f}"))?,
        _ => bail!("give exactly one of --ticket or --ticket-file\n{USAGE}"),
    };
    let register = take(&mut args, "--register")?.map(PathBuf::from);
    let [file] = args.as_slice() else {
        bail!("give one file to send\n{USAGE}");
    };
    let report = spike::send(&ticket, PathBuf::from(file).as_path(), register.as_deref()).await?;
    print_report("send", &report);
    Ok(())
}
