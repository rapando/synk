//! File handling of guest receive: partial files, hashing, the final name, quarantine.
//!
//! Partial data lives in the Synk folder under a random name created with create-new and
//! no-follow flags, never under a name a guest chose (PROTOCOL §13.7). No resume record
//! is written: leftovers of a previous run are deleted at start.

use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use ring::rand::{SecureRandom, SystemRandom};

/// Prefix of a guest partial file.
const TEMP_PREFIX: &str = ".synk-guest-";
/// Suffix of a guest partial file (the partial suffix of SPEC invariant 4).
const TEMP_SUFFIX: &str = ".synkpart";
/// Random hex characters in a partial file's name.
const TEMP_HEX: usize = 32;

/// Whether `name` is one of ours: `.synk-guest-<32 hex>.synkpart`.
fn is_temp_name(name: &str) -> bool {
    name.strip_prefix(TEMP_PREFIX)
        .and_then(|rest| rest.strip_suffix(TEMP_SUFFIX))
        .is_some_and(|hex| hex.len() == TEMP_HEX && hex.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// Deletes guest partial files left by a previous run. Returns how many were removed.
pub fn remove_leftovers(dir: &Path) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut removed = 0;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let is_file = entry.file_type().is_ok_and(|t| t.is_file());
        if is_file
            && name.to_str().is_some_and(is_temp_name)
            && std::fs::remove_file(entry.path()).is_ok()
        {
            removed += 1;
        }
    }
    removed
}

/// Creates a new partial file in `dir`: random name, create-new, no-follow. Returns the
/// open file and its path.
pub fn create_temp(dir: &Path) -> io::Result<(std::fs::File, PathBuf)> {
    let mut last = io::Error::other("no temporary name");
    for _ in 0..4 {
        let mut raw = [0u8; TEMP_HEX / 2];
        SystemRandom::new()
            .fill(&mut raw)
            .map_err(|_| io::Error::other("no randomness"))?;
        let hex: String = raw.iter().map(|b| format!("{b:02x}")).collect();
        let path = dir.join(format!("{TEMP_PREFIX}{hex}{TEMP_SUFFIX}"));
        let mut opts = std::fs::OpenOptions::new();
        opts.read(true).write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
        }
        match opts.open(&path) {
            Ok(f) => return Ok((f, path)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => last = e,
            Err(e) => return Err(e),
        }
    }
    Err(last)
}

/// Flushes `file` to disk, then returns its length and BLAKE3 hash, reading it from the
/// start in 1 MiB steps (memory does not grow with the file).
pub fn sync_and_hash(file: &mut std::fs::File) -> io::Result<(u64, [u8; 32])> {
    file.sync_all()?;
    file.seek(SeekFrom::Start(0))?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; 1 << 20];
    let mut len = 0u64;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        len += n as u64;
    }
    Ok((len, *hasher.finalize().as_bytes()))
}

/// Marks `path` as downloaded so Gatekeeper checks it before it runs (macOS only; other
/// systems have nothing to set). A file an app writes does not get the attribute on its
/// own.
pub fn quarantine(path: &Path) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        // flags;hex time;agent name;. 0083 is what browsers write for a downloaded file.
        let value = format!("0083;{secs:x};Synk;");
        let status = std::process::Command::new("/usr/bin/xattr")
            .args(["-w", "com.apple.quarantine", &value])
            .arg(path)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()?;
        if !status.success() {
            return Err(io::Error::other("xattr failed"));
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = path;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn temp_names_are_random_unique_and_recognised() {
        let dir = std::env::temp_dir().join(format!("synk-guest-files-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let (_f1, p1) = create_temp(&dir).expect("temp");
        let (_f2, p2) = create_temp(&dir).expect("temp");
        assert_ne!(p1, p2);
        let n = p1.file_name().and_then(|n| n.to_str()).expect("name");
        assert!(is_temp_name(n));
        assert!(!is_temp_name("x.synkpart"));
        assert!(!is_temp_name(".synk-guest-zz.synkpart"));
        std::fs::write(dir.join("keep.synkpart"), b"x").expect("write");
        assert_eq!(remove_leftovers(&dir), 2);
        assert!(dir.join("keep.synkpart").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn temp_creation_refuses_a_symlink() {
        // create_new never opens an existing path, and no-follow keeps a planted link
        // from being followed even if the name were guessed.
        let dir = std::env::temp_dir().join(format!("synk-guest-link-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let target = dir.join("target");
        std::fs::write(&target, b"secret").expect("write");
        let link = dir.join("l");
        std::os::unix::fs::symlink(&target, &link).expect("symlink");
        let mut opts = std::fs::OpenOptions::new();
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.write(true)
                .create_new(true)
                .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
        }
        assert!(opts.open(&link).is_err());
        assert_eq!(std::fs::read(&target).expect("read"), b"secret");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn hashing_matches_blake3_over_the_whole_file() {
        let dir = std::env::temp_dir().join(format!("synk-guest-hash-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let (mut f, _p) = create_temp(&dir).expect("temp");
        let data: Vec<u8> = (0..3_000_000u32).map(|i| (i % 251) as u8).collect();
        io::Write::write_all(&mut f, &data).expect("write");
        let (len, hash) = sync_and_hash(&mut f).expect("hash");
        assert_eq!(len, data.len() as u64);
        assert_eq!(&hash, blake3::hash(&data).as_bytes());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
