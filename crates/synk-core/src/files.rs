//! Blocking file operations of a transfer. Callers run them on tokio's blocking pool
//! (`spawn_blocking`); nothing here holds more than one leaf in memory.

use std::collections::HashSet;
use std::fs::File;
use std::io::{self, Read};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};

use synk_proto::Hash;
use synk_proto::chunking::LeafLayout;

use crate::names::{PART_SUFFIX, unique_name};
use crate::tree::{TreeBuilder, verify_leaf};

/// A hashed source file.
#[derive(Debug)]
pub(crate) struct HashedFile {
    /// Leaf layout (size, leaf size).
    pub layout: LeafLayout,
    /// `BLAKE3(file)`.
    pub root: Hash,
    /// Leaf CVs (empty for files of at most one leaf).
    pub manifest: Vec<u8>,
    /// Modification time, Unix seconds.
    pub modified_at: Option<i64>,
}

fn tree_error(e: crate::tree::TreeError) -> io::Error {
    io::Error::other(e.to_string())
}

/// Reads `path` once, leaf by leaf, building root and manifest.
pub(crate) fn hash_file(path: &Path, leaf_log2: u8) -> io::Result<HashedFile> {
    let mut file = File::open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a file"));
    }
    let layout = LeafLayout::new(meta.len(), leaf_log2)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e.to_string()))?;
    let mut builder = TreeBuilder::new(layout);
    let mut buf = vec![0u8; layout.leaf_size() as usize];
    for i in 0..layout.leaf_count() {
        let len = layout.leaf_len(i).unwrap_or(0) as usize;
        file.read_exact(&mut buf[..len])?;
        builder.push_leaf(&buf[..len]).map_err(tree_error)?;
    }
    let (root, manifest) = builder.finish().map_err(tree_error)?;
    let modified_at = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .and_then(|d| i64::try_from(d.as_secs()).ok());
    Ok(HashedFile {
        layout,
        root,
        manifest,
        modified_at,
    })
}

/// Reads leaf `index` into `buf` (resized to the leaf length).
pub(crate) fn read_leaf(
    file: &File,
    layout: &LeafLayout,
    index: u64,
    buf: &mut Vec<u8>,
) -> io::Result<()> {
    let range = layout
        .leaf_range(index)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "leaf out of range"))?;
    buf.resize((range.end - range.start) as usize, 0);
    file.read_exact_at(buf, range.start)
}

/// Writes leaf data at its offset.
pub(crate) fn write_at(file: &File, offset: u64, data: &[u8]) -> io::Result<()> {
    file.write_all_at(data, offset)
}

/// Re-hashes a complete partial file from disk, leaf by leaf (PROTOCOL §5 "whole file
/// is checked against the root before rename"). Returns the leaves that do not match
/// their manifest CV (empty = the file hashes to `root`).
pub(crate) fn check_part(
    path: &Path,
    layout: &LeafLayout,
    manifest: &[u8],
    root: &Hash,
) -> io::Result<Vec<u64>> {
    let file = File::open(path)?;
    if file.metadata()?.len() != layout.size() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "partial file has the wrong size",
        ));
    }
    let mut builder = TreeBuilder::new(*layout);
    let mut buf = Vec::with_capacity(layout.leaf_size() as usize);
    let mut bad = Vec::new();
    for i in 0..layout.leaf_count() {
        read_leaf(&file, layout, i, &mut buf)?;
        if !verify_leaf(layout, i, &buf, manifest, root).map_err(tree_error)? {
            bad.push(i);
        }
        builder.push_leaf(&buf).map_err(tree_error)?;
    }
    let (disk_root, _) = builder.finish().map_err(tree_error)?;
    if disk_root == *root {
        return Ok(Vec::new());
    }
    if bad.is_empty() {
        // Cannot happen with a manifest verified against `root`; refuse to save anyway.
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "whole-file hash mismatch",
        ));
    }
    Ok(bad)
}

/// Path of the partial file for `name` in `dir`.
pub(crate) fn part_path(dir: &Path, name: &str) -> PathBuf {
    dir.join(format!("{name}{PART_SUFFIX}"))
}

/// Creates the partial file for `name`, failing if it already exists, sized to `size`.
pub(crate) fn create_part(dir: &Path, name: &str, size: u64) -> io::Result<()> {
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(part_path(dir, name))?;
    file.set_len(size)
}

/// Moves a verified partial file to its final name without ever replacing an existing
/// file: the final name gets a counter if something appeared under it meanwhile.
/// Returns the final path.
pub(crate) fn finalize(dir: &Path, name: &str) -> io::Result<PathBuf> {
    let part = part_path(dir, name);
    File::open(&part)?.sync_all()?;
    let mut candidate = name.to_string();
    for _ in 0..1000 {
        let target = dir.join(&candidate);
        // A hard link fails if the target exists, so this never overwrites.
        match std::fs::hard_link(&part, &target) {
            Ok(()) => {
                std::fs::remove_file(&part)?;
                sync_dir(dir);
                return Ok(target);
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                let mut taken = HashSet::new();
                taken.insert(candidate.to_lowercase());
                candidate = unique_name(dir, name, &taken);
            }
            Err(_) => {
                // File systems without hard links (FAT/exFAT): check, then rename.
                if target.exists() {
                    let mut taken = HashSet::new();
                    taken.insert(candidate.to_lowercase());
                    candidate = unique_name(dir, name, &taken);
                    continue;
                }
                std::fs::rename(&part, &target)?;
                sync_dir(dir);
                return Ok(target);
            }
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "no free file name",
    ))
}

/// Best-effort directory fsync so a rename is durable.
fn sync_dir(dir: &Path) {
    if let Ok(d) = File::open(dir) {
        let _ = d.sync_all();
    }
}

/// Removes a partial file; a missing file is fine.
pub(crate) fn remove_part(dir: &Path, name: &str) -> io::Result<()> {
    match std::fs::remove_file(part_path(dir, name)) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Bytes available to this user on the file system holding `dir`.
pub(crate) fn available_space(dir: &Path) -> io::Result<u64> {
    let s = rustix::fs::statvfs(dir).map_err(io::Error::from)?;
    Ok(s.f_bavail.saturating_mul(s.f_frsize))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let n = u64::from_be_bytes(crate::identity::random_bytes().expect("rng"));
        let dir = std::env::temp_dir().join(format!("synk-files-{tag}-{n:x}"));
        std::fs::create_dir_all(&dir).expect("dir");
        dir
    }

    #[test]
    fn check_part_finds_the_bad_leaf() {
        let dir = temp_dir("check");
        let data: Vec<u8> = (0..5 * 1024 + 3).map(|i| (i * 7 % 251) as u8).collect();
        let src = dir.join("src");
        std::fs::write(&src, &data).expect("write");
        let h = hash_file(&src, 10).expect("hash");
        assert_eq!(h.root.as_bytes(), blake3::hash(&data).as_bytes());
        let cv = crate::tree::leaf_cv(&h.layout, 1, &data[1024..2048]).expect("cv");
        assert_eq!(cv.as_bytes(), &h.manifest[32..64]);

        create_part(&dir, "x", data.len() as u64).expect("part");
        let part = part_path(&dir, "x");
        let f = std::fs::OpenOptions::new()
            .write(true)
            .open(&part)
            .expect("open");
        write_at(&f, 0, &data).expect("write");
        assert_eq!(
            check_part(&part, &h.layout, &h.manifest, &h.root).expect("check"),
            Vec::<u64>::new()
        );
        write_at(&f, 2048 + 5, &[0xff]).expect("corrupt");
        assert_eq!(
            check_part(&part, &h.layout, &h.manifest, &h.root).expect("check"),
            vec![2]
        );
        std::fs::remove_dir_all(&dir).expect("cleanup");
    }

    #[test]
    fn finalize_never_overwrites() {
        let dir = temp_dir("final");
        std::fs::write(dir.join("a.txt"), b"existing").expect("write");
        create_part(&dir, "a.txt", 3).expect("part");
        let done = finalize(&dir, "a.txt").expect("finalize");
        assert_eq!(done, dir.join("a (1).txt"));
        assert_eq!(std::fs::read(dir.join("a.txt")).expect("read"), b"existing");
        assert!(!part_path(&dir, "a.txt").exists());
        assert!(create_part(&dir, "b", 1).is_ok());
        assert!(
            create_part(&dir, "b", 1).is_err(),
            "create_new refuses an existing part"
        );
        remove_part(&dir, "b").expect("remove");
        remove_part(&dir, "b").expect("missing is fine");
        assert!(available_space(&dir).expect("statvfs") > 0);
        std::fs::remove_dir_all(&dir).expect("cleanup");
    }
}
