//! Chunk arithmetic shared by the engine and the server (`docs/PROTOCOL.md` §5).
//!
//! A file is split into **leaves** of `2^leaf_log2` bytes (the last may be short). Each
//! leaf is an aligned, complete subtree of the file's standard BLAKE3 tree, so:
//!
//! - the file's root hash is plain `BLAKE3(file)`;
//! - each leaf is verified on its own against its chaining value (CV) from the
//!   **manifest** (the list of leaf CVs, 32 bytes each), and the manifest is verified
//!   against the root by merging the CVs up the tree;
//! - a file with at most one leaf has an empty manifest: the leaf is checked against the
//!   root directly.
//!
//! Leaves are the unit of verification, resume, compression, and hold-store encryption.
//! Network requests ask for runs of leaves; the run length adapts, the leaves do not.
//! The hold store groups [`HOLD_LEAVES_PER_SEGMENT`] leaves into one stored object
//! ("segment", the server's "chunk").

use std::ops::Range;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// BLAKE3 chunk size; leaves are whole multiples of it.
pub const BLAKE3_CHUNK_LEN: u64 = 1024;
/// Leaf size used by protocol v1 senders: 2^18 = 256 KiB.
pub const LEAF_LOG2_V1: u8 = 18;
/// Smallest leaf size a receiver may be asked to handle (one BLAKE3 chunk).
pub const MIN_LEAF_LOG2: u8 = 10;
/// Largest leaf size a receiver may be asked to handle (16 MiB).
pub const MAX_LEAF_LOG2: u8 = 24;
/// Bytes per manifest entry (one BLAKE3 chaining value).
pub const CV_LEN: u64 = 32;
/// Leaves per hold-store segment (16 × 256 KiB = 4 MiB of plaintext in v1).
pub const HOLD_LEAVES_PER_SEGMENT: u64 = 16;
/// AEAD tag bytes added to every encrypted leaf in the hold store.
pub const HOLD_AEAD_TAG_LEN: u64 = 16;
/// Largest file the protocol describes (2^50 bytes, 1 PiB): keeps every product of
/// leaf counts and sizes far from `u64` overflow. Product limits (5 GB) are lower.
pub const MAX_FILE_SIZE: u64 = 1 << 50;

/// Invalid layout parameters.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LayoutError {
    /// `leaf_log2` outside `MIN_LEAF_LOG2..=MAX_LEAF_LOG2`.
    #[error("unsupported leaf size 2^{0}")]
    LeafSize(u8),
    /// Size above [`MAX_FILE_SIZE`].
    #[error("file too large")]
    TooLarge,
}

/// How one file is cut into leaves and hold segments.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LeafLayout {
    size: u64,
    leaf_log2: u8,
}

impl LeafLayout {
    /// Validates the parameters.
    pub fn new(size: u64, leaf_log2: u8) -> Result<Self, LayoutError> {
        if !(MIN_LEAF_LOG2..=MAX_LEAF_LOG2).contains(&leaf_log2) {
            return Err(LayoutError::LeafSize(leaf_log2));
        }
        if size > MAX_FILE_SIZE {
            return Err(LayoutError::TooLarge);
        }
        Ok(Self { size, leaf_log2 })
    }

    /// File size in bytes.
    pub fn size(&self) -> u64 {
        self.size
    }

    /// `log2` of the leaf size.
    pub fn leaf_log2(&self) -> u8 {
        self.leaf_log2
    }

    /// Leaf size in bytes (every leaf but the last).
    pub fn leaf_size(&self) -> u64 {
        1u64 << self.leaf_log2
    }

    /// Number of leaves; 0 for an empty file.
    pub fn leaf_count(&self) -> u64 {
        self.size.div_ceil(self.leaf_size())
    }

    /// Byte range of leaf `index` within the file.
    pub fn leaf_range(&self, index: u64) -> Option<Range<u64>> {
        if index >= self.leaf_count() {
            return None;
        }
        let start = index << self.leaf_log2;
        Some(start..(start + self.leaf_size()).min(self.size))
    }

    /// Length of leaf `index` in bytes.
    pub fn leaf_len(&self, index: u64) -> Option<u64> {
        self.leaf_range(index).map(|r| r.end - r.start)
    }

    /// Manifest length in bytes: 0 when the file has at most one leaf.
    pub fn manifest_len(&self) -> u64 {
        match self.leaf_count() {
            0 | 1 => 0,
            n => n * CV_LEN,
        }
    }

    /// Number of hold-store segments (server "chunks"); 0 for an empty file.
    pub fn segment_count(&self) -> u64 {
        self.leaf_count().div_ceil(HOLD_LEAVES_PER_SEGMENT)
    }

    /// Leaves stored in hold segment `segment`.
    pub fn segment_leaves(&self, segment: u64) -> Option<Range<u64>> {
        if segment >= self.segment_count() {
            return None;
        }
        let start = segment * HOLD_LEAVES_PER_SEGMENT;
        Some(start..(start + HOLD_LEAVES_PER_SEGMENT).min(self.leaf_count()))
    }

    /// Exact ciphertext length of hold segment `segment`: its plaintext plus one AEAD
    /// tag per leaf. Held data is never compressed, so the server can check every upload
    /// length and the quota before the first byte arrives.
    pub fn held_segment_len(&self, segment: u64) -> Option<u64> {
        let leaves = self.segment_leaves(segment)?;
        let first = self.leaf_range(leaves.start)?;
        let last = self.leaf_range(leaves.end - 1)?;
        Some((last.end - first.start) + (leaves.end - leaves.start) * HOLD_AEAD_TAG_LEN)
    }

    /// Total ciphertext bytes of all hold segments.
    pub fn held_total_len(&self) -> u64 {
        self.size + self.leaf_count() * HOLD_AEAD_TAG_LEN
    }

    /// The hold segment that stores sealed leaf `leaf`, and the leaf's byte range inside
    /// that segment (`leaf_len + HOLD_AEAD_TAG_LEN` bytes). This is what a ranged
    /// `GET /v1/holds/{id}/chunks/{s}` asks for: `Range: bytes=start-(end - 1)`.
    pub fn held_leaf_range(&self, leaf: u64) -> Option<(u64, Range<u64>)> {
        let len = self.leaf_len(leaf)? + HOLD_AEAD_TAG_LEN;
        let segment = leaf / HOLD_LEAVES_PER_SEGMENT;
        // Every leaf before the file's last is full, so offsets are uniform.
        let start = (leaf % HOLD_LEAVES_PER_SEGMENT) * (self.leaf_size() + HOLD_AEAD_TAG_LEN);
        Some((segment, start..start + len))
    }

    /// True when `range` is non-empty, starts at the start of a sealed leaf of `segment`,
    /// and ends at the end of a sealed leaf of the same segment (the only ranges the hold
    /// store serves).
    pub fn held_range_is_aligned(&self, segment: u64, range: &Range<u64>) -> bool {
        let Some(leaves) = self.segment_leaves(segment) else {
            return false;
        };
        if range.start >= range.end {
            return false;
        }
        let sealed = self.leaf_size() + HOLD_AEAD_TAG_LEN;
        let first = leaves.start + range.start / sealed;
        let last = leaves.start + (range.end - 1) / sealed;
        if last >= leaves.end {
            return false;
        }
        match (self.held_leaf_range(first), self.held_leaf_range(last)) {
            (Some((_, a)), Some((_, b))) => a.start == range.start && b.end == range.end,
            _ => false,
        }
    }
}

/// A set of indices (leaves or segments) stored as sorted, disjoint, non-adjacent
/// half-open ranges. Encoded as an array of `[start, end)` pairs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IndexSet {
    ranges: Vec<Range<u64>>,
}

/// Error decoding an [`IndexSet`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("index ranges must be non-empty, sorted, and disjoint")]
pub struct IndexSetError;

impl IndexSet {
    /// The empty set.
    pub fn new() -> Self {
        Self::default()
    }

    /// `0..n`.
    pub fn full(n: u64) -> Self {
        let mut s = Self::new();
        s.insert_range(0..n);
        s
    }

    /// Builds from ranges that must already be sorted, disjoint, and non-adjacent.
    pub fn from_ranges(ranges: Vec<Range<u64>>) -> Result<Self, IndexSetError> {
        let ok = ranges.iter().all(|r| r.start < r.end)
            && ranges.windows(2).all(|w| w[0].end < w[1].start);
        if ok {
            Ok(Self { ranges })
        } else {
            Err(IndexSetError)
        }
    }

    /// The ranges.
    pub fn ranges(&self) -> &[Range<u64>] {
        &self.ranges
    }

    /// Number of indices in the set.
    pub fn count(&self) -> u64 {
        self.ranges.iter().map(|r| r.end - r.start).sum()
    }

    /// True when the set is empty.
    pub fn is_empty(&self) -> bool {
        self.ranges.is_empty()
    }

    /// Membership.
    pub fn contains(&self, index: u64) -> bool {
        let pos = self.ranges.partition_point(|r| r.end <= index);
        self.ranges.get(pos).is_some_and(|r| r.start <= index)
    }

    /// Adds one index.
    pub fn insert(&mut self, index: u64) {
        self.insert_range(index..index.saturating_add(1));
    }

    /// Adds a range, merging with neighbours.
    pub fn insert_range(&mut self, range: Range<u64>) {
        if range.start >= range.end {
            return;
        }
        // First range that ends at or after the new start (touching counts as merge).
        let lo = self.ranges.partition_point(|r| r.end < range.start);
        // First range that starts after the new end (not touching).
        let hi = self.ranges.partition_point(|r| r.start <= range.end);
        let mut merged = range;
        if lo < hi {
            merged.start = merged.start.min(self.ranges[lo].start);
            merged.end = merged.end.max(self.ranges[hi - 1].end);
        }
        self.ranges.splice(lo..hi, std::iter::once(merged));
    }

    /// Indices in `0..n` that are not in the set, as ranges.
    pub fn missing(&self, n: u64) -> Vec<Range<u64>> {
        let mut out = Vec::new();
        let mut next = 0;
        for r in &self.ranges {
            if r.start >= n {
                break;
            }
            if r.start > next {
                out.push(next..r.start);
            }
            next = next.max(r.end);
        }
        if next < n {
            out.push(next..n);
        }
        out
    }
}

impl Serialize for IndexSet {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let pairs: Vec<(u64, u64)> = self.ranges.iter().map(|r| (r.start, r.end)).collect();
        pairs.serialize(s)
    }
}

impl<'de> Deserialize<'de> for IndexSet {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let pairs = Vec::<(u64, u64)>::deserialize(d)?;
        Self::from_ranges(pairs.into_iter().map(|(a, b)| a..b).collect())
            .map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KIB: u64 = 1024;

    fn v1(size: u64) -> LeafLayout {
        LeafLayout::new(size, LEAF_LOG2_V1).expect("valid layout")
    }

    #[test]
    fn leaf_counts_at_edges() {
        let leaf = 256 * KIB;
        assert_eq!(v1(0).leaf_count(), 0);
        assert_eq!(v1(1).leaf_count(), 1);
        assert_eq!(v1(leaf - 1).leaf_count(), 1);
        assert_eq!(v1(leaf).leaf_count(), 1);
        assert_eq!(v1(leaf + 1).leaf_count(), 2);
        assert_eq!(v1(5_000_000_000).leaf_count(), 19_074);
    }

    #[test]
    fn leaf_ranges_cover_the_file_exactly() {
        let size = 3 * 256 * KIB + 17;
        let l = v1(size);
        let mut next = 0;
        for i in 0..l.leaf_count() {
            let r = l.leaf_range(i).expect("in range");
            assert_eq!(r.start, next);
            next = r.end;
        }
        assert_eq!(next, size);
        assert_eq!(l.leaf_len(3), Some(17));
        assert_eq!(l.leaf_range(4), None);
    }

    #[test]
    fn manifest_is_empty_for_single_leaf_files() {
        assert_eq!(v1(0).manifest_len(), 0);
        assert_eq!(v1(256 * KIB).manifest_len(), 0);
        assert_eq!(v1(256 * KIB + 1).manifest_len(), 64);
    }

    #[test]
    fn held_lengths_add_up() {
        for size in [
            0,
            1,
            256 * KIB,
            4 * 1024 * KIB,
            4 * 1024 * KIB + 1,
            77_777_777,
        ] {
            let l = v1(size);
            let sum: u64 = (0..l.segment_count())
                .map(|s| l.held_segment_len(s).expect("in range"))
                .sum();
            assert_eq!(sum, l.held_total_len(), "size {size}");
        }
        let l = v1(4 * 1024 * KIB + 1);
        assert_eq!(l.segment_count(), 2);
        assert_eq!(l.held_segment_len(0), Some(4 * 1024 * KIB + 16 * 16));
        assert_eq!(l.held_segment_len(1), Some(1 + 16));
    }

    #[test]
    fn held_leaf_ranges_tile_each_segment() {
        for size in [1, 256 * KIB, 4 * 1024 * KIB, 4 * 1024 * KIB + 1, 77_777_777] {
            let l = v1(size);
            let mut expect = (0u64, 0u64); // (segment, next offset)
            for leaf in 0..l.leaf_count() {
                let (seg, r) = l.held_leaf_range(leaf).expect("in range");
                if seg != expect.0 {
                    assert_eq!(expect.1, l.held_segment_len(expect.0).expect("segment"));
                    expect = (seg, 0);
                }
                assert_eq!(r.start, expect.1, "size {size} leaf {leaf}");
                assert_eq!(r.end - r.start, l.leaf_len(leaf).expect("leaf") + 16);
                assert!(l.held_range_is_aligned(seg, &r));
                expect.1 = r.end;
            }
            assert_eq!(expect.1, l.held_segment_len(expect.0).expect("segment"));
            assert_eq!(l.held_leaf_range(l.leaf_count()), None);
        }
    }

    #[test]
    fn only_sealed_leaf_boundaries_are_aligned() {
        let l = v1(4 * 1024 * KIB + 1);
        let sealed = 256 * KIB + 16;
        let seg0 = l.held_segment_len(0).expect("segment");
        assert!(l.held_range_is_aligned(0, &(0..seg0)));
        assert!(l.held_range_is_aligned(0, &(sealed..3 * sealed)));
        assert!(l.held_range_is_aligned(0, &(15 * sealed..seg0)));
        assert!(!l.held_range_is_aligned(0, &(0..0)));
        assert!(!l.held_range_is_aligned(0, &(1..sealed)));
        assert!(!l.held_range_is_aligned(0, &(0..sealed - 1)));
        assert!(!l.held_range_is_aligned(0, &(0..seg0 + 1)));
        assert!(!l.held_range_is_aligned(0, &(0..seg0 + sealed)));
        assert!(l.held_range_is_aligned(1, &(0..17)));
        assert!(!l.held_range_is_aligned(1, &(0..16)));
        assert!(!l.held_range_is_aligned(2, &(0..17)));
        assert_eq!(l.held_leaf_range(16), Some((1, 0..17)));
    }

    #[test]
    fn rejects_bad_parameters() {
        assert_eq!(LeafLayout::new(1, 9), Err(LayoutError::LeafSize(9)));
        assert_eq!(LeafLayout::new(1, 25), Err(LayoutError::LeafSize(25)));
        assert_eq!(
            LeafLayout::new(MAX_FILE_SIZE + 1, 18),
            Err(LayoutError::TooLarge)
        );
    }

    #[test]
    fn index_set_merges_and_reports_missing() {
        let mut s = IndexSet::new();
        s.insert(5);
        s.insert(3);
        s.insert(4);
        s.insert_range(10..12);
        s.insert(12);
        assert_eq!(s.ranges(), &[3..6, 10..13]);
        assert_eq!(s.count(), 6);
        assert!(s.contains(3) && s.contains(12) && !s.contains(6) && !s.contains(2));
        assert_eq!(s.missing(15), vec![0..3, 6..10, 13..15]);
        s.insert_range(0..20);
        assert_eq!(s.ranges().to_vec(), vec![0..20]);
        assert!(s.missing(20).is_empty());
        assert_eq!(IndexSet::full(4).count(), 4);
        assert_eq!(IndexSet::full(4).missing(4), Vec::new());
    }

    #[test]
    fn index_set_decoding_is_strict() {
        let ok: IndexSet = serde_json::from_str("[[0,3],[5,6]]").expect("valid");
        assert_eq!(ok.count(), 4);
        for bad in ["[[3,3]]", "[[5,6],[0,3]]", "[[0,3],[3,4]]", "[[4,2]]"] {
            assert!(serde_json::from_str::<IndexSet>(bad).is_err(), "{bad}");
        }
    }
}
