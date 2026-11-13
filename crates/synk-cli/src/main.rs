//! Terminal driver for the Synk engine.
//!
//! Server mode (task 22, `server_cmds.rs`): everything runs from `--server URL` and
//! `--state-dir DIR` through the engine's server link: register, log in, contacts,
//! invites, `send @username`, `recv`, plus hold/presence/events debug commands.
//!
//! Card mode (`transfer_cmds.rs`, kept for the resume tests and the network harness):
//! a key-store directory (`--identity DIR`) and contact "cards" instead of the server: each side
//! creates an identity with `id`, the receiver is started with the sender's card and
//! writes its own card (with its current address), and the sender sends to that card.
//! Events are printed as they arrive. With `--state-dir` a transfer survives the
//! process: start the same command again and it continues.
mod server_cmds;
mod transfer_cmds;

const USAGE: &str = "usage:
  synk-cli [version]
card mode (no server):
  synk-cli id --identity DIR [--card FILE]       (DIR: a key store, created if missing)
  synk-cli recv --identity DIR --from CARD [--out DIR] [--card-out FILE] [--relay URL] [--keep]
                [--state-dir DIR]
  synk-cli send --identity DIR --to CARD [--note TEXT] [--relay URL] [--card-out FILE]
                [--state-dir DIR] [FILE...]
  synk-cli transfers --state-dir DIR
    --state-dir DIR      keep transfers in DIR; started again with the same DIR, recv and
                         send continue what was interrupted (send: give the same files,
                         or none to continue everything unfinished)
    --card-out FILE      write this process's card with its current address (at every
                         start; the other side reads its --from/--to card before each dial)
  test and benchmark options:
    --checkpoint-ms N    receiver checkpoint interval (default 1000)
    --tuning K=V[,K=V]   engine tuning, e.g. lanes=8,adaptive=off,compression=off
                         (keys: synk_core::Tuning::set)
    --serve-log FILE     send: append `<transfer> <file> <leaf> <bytes>` per leaf served
    --serve-delay-us N   send: wait N microseconds per leaf served";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if server_cmds::handles(&args) {
        std::process::exit(server_cmds::main(&args));
    }
    match args.first().map(String::as_str) {
        None | Some("version") => println!("{}", synk_core::engine_version()),
        Some("-h" | "--help" | "help") => println!("{USAGE}\n{}", server_cmds::USAGE),
        Some("id" | "recv" | "send" | "transfers") => {
            std::process::exit(transfer_cmds::main(&args))
        }
        Some(other) => {
            eprintln!("unknown command {other:?}\n{USAGE}\n{}", server_cmds::USAGE);
            std::process::exit(2);
        }
    }
}
