//! BLAKE3 leaf tree (`docs/PROTOCOL.md` §5).
//!
//! FIRST CUT from the task 2 spike; task 3 owns it from here. The maths is final (it
//! defines the wire format); the API around it is not.
//!
//! A file is cut into aligned leaves of `2^leaf_log2` bytes. Each leaf is a complete
//! subtree of the file's standard BLAKE3 tree, so its chaining value (CV) can be
//! computed alone with `blake3::hazmat`, and the CVs merge up to exactly
//! `blake3::hash(file)`. This is the construction Bao uses; we use the `blake3`
//! crate's documented hazmat API rather than a hand-written tree, and test it against
//! `blake3::hash` for every edge size.

use blake3::hazmat::{
    ChainingValue, HasherExt, Mode, left_subtree_len, merge_subtrees_non_root, merge_subtrees_root,
};
use synk_proto::Hash;
use synk_proto::chunking::{CV_LEN, LeafLayout};

/// Errors from tree checks.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TreeError {
    /// The manifest length does not match the layout.
    #[error("manifest has the wrong length")]
    ManifestLength,
    /// The manifest does not hash to the offered root.
    #[error("manifest does not match the root hash")]
    ManifestMismatch,
    /// Leaf index out of range or wrong leaf length.
    #[error("leaf index or length out of range")]
    LeafRange,
}

/// Chaining value of leaf `index` (non-root). Only meaningful when the file has at
/// least two leaves; a single-leaf file is checked against its root instead.
pub fn leaf_cv(layout: &LeafLayout, index: u64, data: &[u8]) -> Result<Hash, TreeError> {
    let expected = layout.leaf_len(index).ok_or(TreeError::LeafRange)?;
    if data.len() as u64 != expected {
        return Err(TreeError::LeafRange);
    }
    let offset = index << layout.leaf_log2();
    let cv = blake3::Hasher::new()
        .set_input_offset(offset)
        .update(data)
        .finalize_non_root();
    Ok(Hash(cv))
}

/// Root hash from the leaf CVs of a file with at least two leaves.
fn merge(cvs: &[ChainingValue], byte_len: u64, leaf_log2: u8, root: bool) -> ChainingValue {
    if cvs.len() == 1 {
        return cvs[0];
    }
    // BLAKE3 splits a subtree so that the left side is the largest power-of-two number
    // of chunks that leaves at least one byte on the right. For aligned leaves this is
    // always a whole number of leaves.
    let left_bytes = left_subtree_len(byte_len);
    let left_leaves = (left_bytes >> leaf_log2) as usize;
    let left = merge(&cvs[..left_leaves], left_bytes, leaf_log2, false);
    let right = merge(&cvs[left_leaves..], byte_len - left_bytes, leaf_log2, false);
    if root {
        *merge_subtrees_root(&left, &right, Mode::Hash).as_bytes()
    } else {
        merge_subtrees_non_root(&left, &right, Mode::Hash)
    }
}

/// Root hash implied by a manifest (concatenated leaf CVs). For files of at most one
/// leaf the manifest is empty and the root cannot be derived from it.
pub fn root_from_manifest(layout: &LeafLayout, manifest: &[u8]) -> Result<Hash, TreeError> {
    let n = layout.leaf_count();
    if n < 2 || manifest.len() as u64 != layout.manifest_len() {
        return Err(TreeError::ManifestLength);
    }
    let (cvs, rest) = manifest.as_chunks::<{ CV_LEN as usize }>();
    if !rest.is_empty() {
        return Err(TreeError::ManifestLength);
    }
    Ok(Hash(merge(cvs, layout.size(), layout.leaf_log2(), true)))
}

/// Checks a manifest against the root from the offer.
pub fn verify_manifest(layout: &LeafLayout, manifest: &[u8], root: &Hash) -> Result<(), TreeError> {
    if layout.leaf_count() < 2 {
        return if manifest.is_empty() {
            Ok(())
        } else {
            Err(TreeError::ManifestLength)
        };
    }
    if root_from_manifest(layout, manifest)? == *root {
        Ok(())
    } else {
        Err(TreeError::ManifestMismatch)
    }
}

/// Checks one leaf. `manifest` must already be verified with [`verify_manifest`].
pub fn verify_leaf(
    layout: &LeafLayout,
    index: u64,
    data: &[u8],
    manifest: &[u8],
    root: &Hash,
) -> Result<bool, TreeError> {
    if layout.leaf_count() == 1 {
        if index != 0 || data.len() as u64 != layout.size() {
            return Err(TreeError::LeafRange);
        }
        return Ok(blake3::hash(data).as_bytes() == root.as_bytes());
    }
    let start = (index * CV_LEN) as usize;
    let expected = manifest
        .get(start..start + CV_LEN as usize)
        .ok_or(TreeError::LeafRange)?;
    Ok(leaf_cv(layout, index, data)?.as_bytes() == expected)
}

/// Incremental builder used while reading a file once from start to end: feed leaves
/// in order, get the root and manifest at the end. Memory: 32 bytes per leaf.
#[derive(Debug)]
pub struct TreeBuilder {
    layout: LeafLayout,
    next: u64,
    manifest: Vec<u8>,
    single_leaf_root: Option<Hash>,
}

impl TreeBuilder {
    /// Starts a tree for `layout`.
    pub fn new(layout: LeafLayout) -> Self {
        Self {
            layout,
            next: 0,
            manifest: Vec::with_capacity(layout.manifest_len() as usize),
            single_leaf_root: None,
        }
    }

    /// Adds the next leaf.
    pub fn push_leaf(&mut self, data: &[u8]) -> Result<(), TreeError> {
        if self.layout.leaf_count() == 1 {
            if self.next != 0 || data.len() as u64 != self.layout.size() {
                return Err(TreeError::LeafRange);
            }
            self.single_leaf_root = Some(Hash(*blake3::hash(data).as_bytes()));
        } else {
            let cv = leaf_cv(&self.layout, self.next, data)?;
            self.manifest.extend_from_slice(cv.as_bytes());
        }
        self.next += 1;
        Ok(())
    }

    /// Root hash and manifest once every leaf was pushed.
    pub fn finish(self) -> Result<(Hash, Vec<u8>), TreeError> {
        if self.next != self.layout.leaf_count() {
            return Err(TreeError::LeafRange);
        }
        match self.layout.leaf_count() {
            0 => Ok((Hash(*blake3::hash(&[]).as_bytes()), Vec::new())),
            1 => self
                .single_leaf_root
                .map(|r| (r, Vec::new()))
                .ok_or(TreeError::LeafRange),
            _ => {
                let root = root_from_manifest(&self.layout, &self.manifest)?;
                Ok((root, self.manifest))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Deterministic, non-repeating test data.
    fn data(len: usize) -> Vec<u8> {
        let mut x: u32 = 0x1234_5678;
        (0..len)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                (x & 0xff) as u8
            })
            .collect()
    }

    fn build(bytes: &[u8], leaf_log2: u8) -> (LeafLayout, Hash, Vec<u8>) {
        let layout = LeafLayout::new(bytes.len() as u64, leaf_log2).expect("layout");
        let mut b = TreeBuilder::new(layout);
        for i in 0..layout.leaf_count() {
            let r = layout.leaf_range(i).expect("range");
            b.push_leaf(&bytes[r.start as usize..r.end as usize])
                .expect("push");
        }
        let (root, manifest) = b.finish().expect("finish");
        (layout, root, manifest)
    }

    #[test]
    fn root_equals_plain_blake3_for_edge_sizes() {
        // Small leaves (1, 2, 4 KiB) keep the data small while exercising every tree
        // shape: empty, sub-chunk, exact chunk, chunk ± 1, leaf ± 1, powers of two ± 1.
        for leaf_log2 in [10u8, 11, 12] {
            let leaf = 1usize << leaf_log2;
            let mut sizes = vec![0, 1, 1023, 1024, 1025, leaf - 1, leaf, leaf + 1];
            for k in [2usize, 3, 4, 5, 7, 8, 9, 16, 17, 31, 33] {
                sizes.extend([k * leaf - 1, k * leaf, k * leaf + 1]);
            }
            for size in sizes {
                let bytes = data(size);
                let (layout, root, manifest) = build(&bytes, leaf_log2);
                assert_eq!(
                    root.as_bytes(),
                    blake3::hash(&bytes).as_bytes(),
                    "size {size}, leaf 2^{leaf_log2}"
                );
                assert_eq!(manifest.len() as u64, layout.manifest_len());
                assert_eq!(verify_manifest(&layout, &manifest, &root), Ok(()));
                for i in 0..layout.leaf_count() {
                    let r = layout.leaf_range(i).expect("range");
                    let leaf_bytes = &bytes[r.start as usize..r.end as usize];
                    assert_eq!(
                        verify_leaf(&layout, i, leaf_bytes, &manifest, &root),
                        Ok(true)
                    );
                }
            }
        }
    }

    #[test]
    fn v1_leaf_size_matches_blake3() {
        let leaf = 1usize << 18;
        for size in [leaf * 3 + 17, leaf * 8] {
            let bytes = data(size);
            let (_, root, _) = build(&bytes, 18);
            assert_eq!(root.as_bytes(), blake3::hash(&bytes).as_bytes());
        }
    }

    #[test]
    fn corruption_is_detected() {
        let bytes = data(5 * 4096 + 3);
        let (layout, root, mut manifest) = build(&bytes, 12);
        let mut bad = bytes[4096..8192].to_vec();
        bad[17] ^= 1;
        assert_eq!(verify_leaf(&layout, 1, &bad, &manifest, &root), Ok(false));
        // A leaf presented at the wrong index fails (offset is part of the CV).
        assert_eq!(
            verify_leaf(&layout, 2, &bytes[4096..8192], &manifest, &root),
            Ok(false)
        );
        manifest[40] ^= 1;
        assert_eq!(
            verify_manifest(&layout, &manifest, &root),
            Err(TreeError::ManifestMismatch)
        );
    }

    #[test]
    fn single_leaf_files_check_against_root() {
        let bytes = data(100);
        let (layout, root, manifest) = build(&bytes, 12);
        assert!(manifest.is_empty());
        assert_eq!(verify_leaf(&layout, 0, &bytes, &manifest, &root), Ok(true));
        assert_eq!(
            verify_leaf(&layout, 0, &bytes[..99], &manifest, &root),
            Err(TreeError::LeafRange)
        );
    }
}
