//! Durable resume with real processes (`docs/PROTOCOL.md` §6; network-testing skill,
//! fault cases 2–4): two `synk-cli` processes, each with its own state directory, are
//! stopped with `SIGKILL` (or abort themselves inside a state write) and started again
//! with the same command line.
//!
//! Every case ends with a byte-identical file (SHA-256 of source and copy), exactly one
//! file in the output directory (no `.synkpart`, nothing delivered twice), both state
//! directories empty, at most `interruptions × lanes × pipeline depth × leaves per
//! request` leaves served beyond the file size, and no progress line before a kill
//! that claims more than the next start finds.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const LEAF: u64 = 256 * 1024;
/// 4 lanes × pipeline depth 2 × 4 leaves per request (the engine's fixed tuning).
const IN_FLIGHT_LEAVES: u64 = 32;
const WAIT: Duration = Duration::from_secs(90);

/// A directory removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir =
            std::env::temp_dir().join(format!("synk-cli-{tag}-{}-{nanos:x}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A running `synk-cli` whose output is collected line by line. Killed on drop.
struct Proc {
    name: &'static str,
    child: Child,
    lines: Arc<Mutex<Vec<String>>>,
}

impl Proc {
    fn spawn(name: &'static str, cwd: &Path, args: &[&str], env: &[(&str, &str)]) -> Self {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_synk-cli"));
        cmd.current_dir(cwd)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (k, v) in env {
            cmd.env(k, v);
        }
        let mut child = cmd.spawn().expect("synk-cli starts");
        let lines = Arc::new(Mutex::new(Vec::new()));
        for stream in [
            child
                .stdout
                .take()
                .map(|s| Box::new(s) as Box<dyn std::io::Read + Send>),
            child
                .stderr
                .take()
                .map(|s| Box::new(s) as Box<dyn std::io::Read + Send>),
        ]
        .into_iter()
        .flatten()
        {
            let lines = lines.clone();
            std::thread::spawn(move || {
                for line in BufReader::new(stream).lines().map_while(Result::ok) {
                    lines.lock().expect("lines").push(line);
                }
            });
        }
        Self { name, child, lines }
    }

    fn lines(&self) -> Vec<String> {
        self.lines.lock().expect("lines").clone()
    }

    fn dump(&self) -> String {
        format!("--- {} ---\n{}", self.name, self.lines().join("\n"))
    }

    /// Waits until a line contains `needle`.
    fn wait_for(&self, needle: &str) {
        let deadline = Instant::now() + WAIT;
        while !self.lines().iter().any(|l| l.contains(needle)) {
            assert!(
                Instant::now() < deadline,
                "{}: no line with {needle:?}\n{}",
                self.name,
                self.dump()
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// `SIGKILL`, then reap.
    fn kill(mut self) -> Vec<String> {
        self.child.kill().expect("kill");
        self.child.wait().expect("wait");
        // Let the reader threads see the end of the pipes.
        std::thread::sleep(Duration::from_millis(50));
        self.lines()
    }

    /// Waits for the process to end by itself.
    fn wait(mut self) -> (ExitStatus, Vec<String>) {
        let deadline = Instant::now() + WAIT;
        loop {
            if let Some(status) = self.child.try_wait().expect("wait") {
                std::thread::sleep(Duration::from_millis(50));
                return (status, self.lines());
            }
            assert!(
                Instant::now() < deadline,
                "{} did not finish\n{}",
                self.name,
                self.dump()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for Proc {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// One sender and one receiver with their files, in a temp directory.
struct World {
    dir: TempDir,
    size: u64,
    /// Microseconds the sender waits per leaf, so a transfer lasts long enough to be
    /// interrupted at chosen points.
    delay_us: u64,
}

impl World {
    fn new(tag: &str, size: u64, delay_us: u64) -> Self {
        let dir = TempDir::new(tag);
        let world = Self {
            dir,
            size,
            delay_us,
        };
        // Pseudo-random, incompressible content.
        let mut out = std::fs::File::create(world.path("src.bin")).expect("create");
        let mut x: u64 = 0x9e37_79b9_7f4a_7c15 ^ size;
        let mut buf = vec![0u8; 1 << 16];
        let mut left = size;
        while left > 0 {
            for chunk in buf.chunks_mut(8) {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                chunk.copy_from_slice(&x.to_le_bytes()[..chunk.len()]);
            }
            let n = left.min(buf.len() as u64) as usize;
            out.write_all(&buf[..n]).expect("write");
            left -= n as u64;
        }
        for who in ["s", "r"] {
            let key = format!("{who}.key");
            let card = format!("{who}.card");
            let (status, lines) = Proc::spawn(
                "id",
                &world.dir.0,
                &["id", "--identity", &key, "--card", &card],
                &[],
            )
            .wait();
            assert!(status.success(), "{lines:?}");
        }
        world
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.0.join(name)
    }

    fn recv_with(&self, env: &[(&str, &str)]) -> Proc {
        let p = Proc::spawn(
            "recv",
            &self.dir.0,
            &[
                "recv",
                "--identity",
                "r.key",
                "--from",
                "s.card",
                "--out",
                "out",
                "--card-out",
                "r.card",
                "--state-dir",
                "recv-state",
                "--checkpoint-ms",
                "100",
            ],
            env,
        );
        // Its card (with the new address) is written before this line is printed.
        p.wait_for("saving to");
        p
    }

    fn recv(&self) -> Proc {
        self.recv_with(&[])
    }

    fn send_with(&self, env: &[(&str, &str)]) -> Proc {
        let delay = self.delay_us.to_string();
        Proc::spawn(
            "send",
            &self.dir.0,
            &[
                "send",
                "--identity",
                "s.key",
                "--to",
                "r.card",
                "--card-out",
                "s.card",
                "--state-dir",
                "send-state",
                "--serve-log",
                "serve.log",
                "--serve-delay-us",
                &delay,
                "src.bin",
            ],
            env,
        )
    }

    fn send(&self) -> Proc {
        self.send_with(&[])
    }

    /// Leaf bytes the sender handed to the network so far, over all its runs.
    fn served(&self) -> u64 {
        std::fs::read_to_string(self.path("serve.log"))
            .unwrap_or_default()
            .lines()
            .filter_map(|l| l.split(' ').nth(3)?.parse::<u64>().ok())
            .sum()
    }

    /// Waits until the sender served at least `bytes`.
    fn until_served(&self, bytes: u64, procs: &[&Proc]) {
        let deadline = Instant::now() + WAIT;
        while self.served() < bytes {
            assert!(
                Instant::now() < deadline,
                "only {} of {bytes} bytes served\n{}",
                self.served(),
                procs
                    .iter()
                    .map(|p| p.dump())
                    .collect::<Vec<_>>()
                    .join("\n")
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn state_is_empty(&self, dir: &str) -> bool {
        std::fs::read_dir(self.path(dir).join("transfers"))
            .map(|mut entries| entries.next().is_none())
            .unwrap_or(true)
    }

    /// The checks every delivering case ends with.
    fn assert_delivered(&self, interruptions: u64, logs: &[&[String]]) {
        let context = || {
            logs.iter()
                .map(|l| l.join("\n"))
                .collect::<Vec<_>>()
                .join("\n---\n")
        };
        for log in logs {
            assert_never_failed(log);
        }
        let mut saved: Vec<String> = std::fs::read_dir(self.path("out"))
            .expect("out dir")
            .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
            .collect();
        saved.sort();
        assert_eq!(saved, vec!["src.bin".to_string()], "{}", context());
        assert_eq!(
            sha256(&self.path("src.bin")),
            sha256(&self.path("out/src.bin")),
            "byte-identical\n{}",
            context()
        );
        for dir in ["recv-state", "send-state"] {
            assert!(self.state_is_empty(dir), "{dir} not empty\n{}", context());
        }
        let served = self.served();
        let allowed = self.size + interruptions * IN_FLIGHT_LEAVES * LEAF;
        assert!(
            served >= self.size && served <= allowed,
            "served {served} bytes for a file of {} after {interruptions} interruption(s); \
             at most {allowed} allowed\n{}",
            self.size,
            context()
        );
        println!(
            "file {} bytes, served {served} bytes ({} re-sent after {interruptions} interruption(s))",
            self.size,
            served - self.size
        );
    }
}

fn sha256(path: &Path) -> String {
    let mut ctx = ring::digest::Context::new(&ring::digest::SHA256);
    let mut file = std::fs::File::open(path).expect("open");
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let n = std::io::Read::read(&mut file, &mut buf).expect("read");
        if n == 0 {
            break;
        }
        ctx.update(&buf[..n]);
    }
    ctx.finish()
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The byte counts of the `progress <done>/<total> bytes` lines, in order.
fn progress(lines: &[String]) -> Vec<u64> {
    lines
        .iter()
        .filter_map(|l| {
            let rest = l.split("progress ").nth(1)?;
            rest.split('/').next()?.parse().ok()
        })
        .collect()
}

/// What was shown before a kill is still there afterwards (SPEC invariant 3): the last
/// progress of the killed process is at most the first progress of the next one, which
/// is what its recovery found verified.
fn assert_progress_was_durable(before_kill: &[String], after_restart: &[String]) {
    let shown = progress(before_kill).last().copied().unwrap_or(0);
    let found = progress(after_restart)
        .first()
        .copied()
        .unwrap_or_else(|| panic!("no progress after the restart: {after_restart:?}"));
    assert!(
        shown <= found,
        "{shown} bytes were reported before the kill, the restart found only {found}"
    );
}

/// An interruption pauses a transfer; it never fails or cancels it.
fn assert_never_failed(lines: &[String]) {
    for line in lines {
        assert!(
            !line.contains("Failed") && !line.contains("Cancelled"),
            "an interruption must pause, never fail:\n{}",
            lines.join("\n")
        );
    }
}

fn finish(world: &World, send: Proc, recv: Proc) -> (Vec<String>, Vec<String>) {
    let (recv_status, recv_lines) = recv.wait();
    let (send_status, send_lines) = send.wait();
    assert!(
        recv_status.success() && recv_lines.iter().any(|l| l.contains("state Saved")),
        "receiver: {recv_status:?}\n{}",
        recv_lines.join("\n")
    );
    assert!(
        send_status.success() && send_lines.iter().any(|l| l.contains("state Delivered")),
        "sender: {send_status:?}\n{}",
        send_lines.join("\n")
    );
    let _ = world;
    (send_lines, recv_lines)
}

#[test]
fn receiver_killed_and_restarted() {
    let world = World::new("recv-kill", 24 << 20, 40_000);
    let recv = world.recv();
    let send = world.send();
    world.until_served(world.size / 3, &[&send, &recv]);
    let before = recv.kill();
    let listing = Proc::spawn(
        "transfers",
        &world.dir.0,
        &["transfers", "--state-dir", "recv-state"],
        &[],
    )
    .wait();
    assert!(
        listing
            .1
            .iter()
            .any(|l| l.contains("receive") && l.contains("receiving")),
        "{:?}",
        listing.1
    );
    let recv = world.recv();
    recv.wait_for("progress ");
    let (send_lines, recv_lines) = finish(&world, send, recv);
    assert_progress_was_durable(&before, &recv_lines);
    // The sender lived through it: the same process that started the send finished it.
    // (A killed peer sends no goodbye. The sender either notices the silence and
    // pauses, or the restarted receiver is back first and replaces the connection.)
    assert_never_failed(&send_lines);
    world.assert_delivered(1, &[&send_lines, &before, &recv_lines]);
}

#[test]
fn sender_killed_and_restarted() {
    let world = World::new("send-kill", 24 << 20, 40_000);
    let recv = world.recv();
    let send = world.send();
    world.until_served(world.size / 3, &[&send, &recv]);
    let before = send.kill();
    let send = world.send();
    send.wait_for("continuing the unfinished send");
    let (send_lines, recv_lines) = finish(&world, send, recv);
    assert_never_failed(&recv_lines);
    world.assert_delivered(1, &[&before, &send_lines, &recv_lines]);
}

#[test]
fn both_killed_and_restarted_in_either_order() {
    for sender_first in [true, false] {
        let world = World::new("both-kill", 24 << 20, 40_000);
        let recv = world.recv();
        let send = world.send();
        world.until_served(world.size / 3, &[&send, &recv]);
        let recv_before = recv.kill();
        let send_before = send.kill();
        let (send, recv) = if sender_first {
            let send = world.send();
            std::thread::sleep(Duration::from_millis(500));
            (send, world.recv())
        } else {
            let recv = world.recv();
            std::thread::sleep(Duration::from_millis(500));
            (world.send(), recv)
        };
        let (send_lines, recv_lines) = finish(&world, send, recv);
        assert_progress_was_durable(&recv_before, &recv_lines);
        world.assert_delivered(2, &[&send_before, &send_lines, &recv_before, &recv_lines]);
    }
}

/// The acceptance scenario in small: the receiver is killed twice and the sender once
/// within one transfer.
#[test]
fn receiver_killed_twice_and_sender_once() {
    let world = World::new("three-kills", 48 << 20, 40_000);
    let mut recv = world.recv();
    let mut send = world.send();
    let mut logs: Vec<Vec<String>> = Vec::new();

    world.until_served(world.size / 4, &[&send, &recv]);
    let before = recv.kill();
    recv = world.recv();
    recv.wait_for("progress ");
    assert_progress_was_durable(&before, &recv.lines());
    logs.push(before);

    world.until_served(world.size / 2, &[&send, &recv]);
    logs.push(send.kill());
    send = world.send();

    world.until_served(world.size / 4 * 3, &[&send, &recv]);
    let before = recv.kill();
    recv = world.recv();
    recv.wait_for("progress ");
    assert_progress_was_durable(&before, &recv.lines());
    logs.push(before);

    let (send_lines, recv_lines) = finish(&world, send, recv);
    logs.push(send_lines);
    logs.push(recv_lines);
    let logs: Vec<&[String]> = logs.iter().map(Vec::as_slice).collect();
    world.assert_delivered(3, &logs);
}

/// A process that dies inside a write of its `state.cbor`, at each step of the atomic
/// write, with the real file system: the next start continues from the old state or
/// the new one.
#[test]
fn receiver_aborts_inside_a_state_write_at_every_step() {
    for step in ["temp-written", "temp-synced", "renamed", "dir-synced"] {
        let world = World::new("recv-abort", 8 << 20, 30_000);
        // The 4th state write is a checkpoint in the middle of the transfer.
        let spec = format!("{step}:4");
        let recv = world.recv_with(&[("SYNK_TEST_CRASH_STATE_WRITE", &spec)]);
        let send = world.send();
        let (status, before) = recv.wait();
        assert!(!status.success(), "{step}: the receiver aborted itself");
        assert!(
            before.iter().any(|l| l.contains("aborting at")),
            "{step}: {before:?}"
        );
        let recv = world.recv();
        recv.wait_for("progress ");
        let (send_lines, recv_lines) = finish(&world, send, recv);
        assert_progress_was_durable(&before, &recv_lines);
        world.assert_delivered(1, &[&send_lines, &before, &recv_lines]);
    }
}

#[test]
fn sender_aborts_inside_a_state_write_at_every_step() {
    for step in ["temp-written", "temp-synced", "renamed", "dir-synced"] {
        let world = World::new("send-abort", 8 << 20, 30_000);
        let recv = world.recv();
        // Write 1 creates the state, 2 records `Accept`, 3 the first `Progress`.
        let spec = format!("{step}:3");
        let send = world.send_with(&[("SYNK_TEST_CRASH_STATE_WRITE", &spec)]);
        let (status, before) = send.wait();
        assert!(!status.success(), "{step}: the sender aborted itself");
        assert!(
            before.iter().any(|l| l.contains("aborting at")),
            "{step}: {before:?}"
        );
        let send = world.send();
        let (send_lines, recv_lines) = finish(&world, send, recv);
        world.assert_delivered(1, &[&before, &send_lines, &recv_lines]);
    }
}
