//! Terminal driver for the Synk engine.
//!
//! Transfer commands use a software identity file and contact "cards" instead of the
//! server: each side creates an identity with `id`, the receiver is started with the
//! sender's card and writes its own card (with its current address), and the sender
//! sends to that card. Events are printed as they arrive. With `--state-dir` a transfer
//! survives the process: start the same command again and it continues.
// --- server commands (task 6): register / login / rotate; see server_cmds.rs ---
mod server_client;
mod server_cmds;
// --- end server commands ---
mod transfer_cmds;

const USAGE: &str = "usage:
  synk-cli [version]
  synk-cli id --identity FILE [--card FILE]
  synk-cli recv --identity FILE --from CARD [--out DIR] [--card-out FILE] [--relay URL] [--keep]
                [--state-dir DIR]
  synk-cli send --identity FILE --to CARD [--note TEXT] [--relay URL] [--card-out FILE]
                [--state-dir DIR] [FILE...]
  synk-cli transfers --state-dir DIR
    --state-dir DIR      keep transfers in DIR; started again with the same DIR, recv and
                         send continue what was interrupted (send: give the same files,
                         or none to continue everything unfinished)
    --card-out FILE      write this process's card with its current address (at every
                         start; the other side reads its --from/--to card before each dial)
  test and benchmark options:
    --checkpoint-ms N    receiver checkpoint interval (default 1000)
    --serve-log FILE     send: append `<transfer> <file> <leaf> <bytes>` per leaf served
    --serve-delay-us N   send: wait N microseconds per leaf served";

fn main() {
    // --- server commands (task 6) ---
    let args: Vec<String> = std::env::args().skip(1).collect();
    if server_cmds::handles(&args) {
        std::process::exit(server_cmds::main(&args));
    }
    // --- end server commands ---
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
