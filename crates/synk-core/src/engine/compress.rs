//! Per-leaf zstd compression (`docs/PROTOCOL.md` §5 "Compression").
//!
//! - **Sender.** Each file starts undecided. The first leaves served (up to
//!   [`SAMPLE_BYTES`], or the whole file) are compressed and their sizes recorded; once
//!   the sample is complete the file is compressed from then on only if the sample shrank
//!   by at least [`MIN_SAVING`]. A file whose name or first bytes say it is already
//!   compressed (video, audio, JPEG/PNG/WebP/HEIC, archives, APKs) is never compressed.
//!   PDF is not on the list: some compress well, some not, so the sample decides. Any
//!   leaf whose compressed form would not be strictly smaller is sent raw. The sampled
//!   leaves are sent compressed when that is smaller, so sampling costs nothing extra.
//! - **Receiver.** A zstd payload must be exactly one frame, no longer than
//!   `ZSTD_compressBound(leaf length)`, and must decode into exactly `raw_len` bytes: it
//!   is decoded into a buffer of exactly that size and refused if it would need more
//!   (single-pass decoding allocates nothing beyond the context, so a "decompression
//!   bomb" costs at most one leaf of memory and stops at its first extra byte). The
//!   leaf is then verified over the raw bytes exactly as before.
//!
//! Hashes are over raw bytes, so whether a leaf travelled compressed never matters to
//! verification or resume. All compression and decompression runs on the blocking pool.

use std::io;
use std::path::Path;
use std::sync::Mutex;

use zstd::bulk::{Compressor, Decompressor};
use zstd::zstd_safe::{self, CParameter};

use super::lock;

/// Raw bytes of a file compressed to decide whether to compress it (two leaves).
pub(crate) const SAMPLE_BYTES: u64 = 2 << 18;

/// A sample that shrinks by less than this fraction leaves the file uncompressed.
pub(crate) const MIN_SAVING: f64 = 0.05;

/// File extensions (lower case) of formats that are already compressed: video, audio,
/// images, archives and compressed streams, packages (zip containers).
const COMPRESSED_EXTENSIONS: [&[&str]; 5] = [
    &[
        "mp4", "m4v", "mov", "mkv", "webm", "avi", "3gp", "3g2", "wmv", "flv", "mpg", "mpeg",
        "m2ts", "mts", "hevc",
    ],
    &[
        "mp3", "m4a", "aac", "ogg", "oga", "opus", "flac", "wma", "amr",
    ],
    &[
        "jpg", "jpeg", "png", "webp", "heic", "heif", "avif", "gif", "jxl",
    ],
    &[
        "zip", "gz", "tgz", "xz", "txz", "zst", "zstd", "7z", "rar", "bz2", "tbz2", "lz4", "lzma",
        "br", "cab", "dmg",
    ],
    &[
        "apk", "aab", "apks", "xapk", "ipa", "jar", "epub", "docx", "xlsx", "pptx", "odt", "ods",
        "odp",
    ],
];

/// True when `name`'s extension is that of an already compressed format.
pub(crate) fn known_compressed_name(name: &str) -> bool {
    Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| {
            let e = e.to_ascii_lowercase();
            COMPRESSED_EXTENSIONS
                .iter()
                .any(|group| group.contains(&e.as_str()))
        })
}

/// True when a file starting with `head` is in an already compressed format.
pub(crate) fn known_compressed_magic(head: &[u8]) -> bool {
    let starts = |magic: &[u8]| head.starts_with(magic);
    starts(&[0xff, 0xd8, 0xff]) // JPEG
        || starts(b"\x89PNG\r\n\x1a\n")
        || starts(b"GIF87a")
        || starts(b"GIF89a")
        || (starts(b"RIFF") && head.get(8..12) == Some(b"WEBP"))
        || head.get(4..8) == Some(b"ftyp") // MP4, MOV, HEIC, AVIF, 3GP
        || starts(&[0x1a, 0x45, 0xdf, 0xa3]) // Matroska, WebM
        || starts(b"PK\x03\x04") // zip, apk, jar, docx…
        || starts(&[0x1f, 0x8b]) // gzip
        || starts(&[0xfd, b'7', b'z', b'X', b'Z', 0x00]) // xz
        || starts(&[0x28, 0xb5, 0x2f, 0xfd]) // zstd
        || starts(&[b'7', b'z', 0xbc, 0xaf, 0x27, 0x1c]) // 7z
        || starts(b"Rar!\x1a\x07")
        || starts(b"BZh")
        || starts(b"OggS")
        || starts(b"fLaC")
        || starts(b"ID3") // MP3 with tags
}

/// The sender's decision for one file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Decision {
    /// Compressing the first leaves; sizes so far.
    Sampling { raw: u64, wire: u64 },
    /// The sample shrank enough: try every leaf.
    Compress,
    /// Already compressed or did not shrink: send raw.
    Raw,
}

/// Per-file compression decision of an outgoing file (shared by its lanes).
#[derive(Debug)]
pub(crate) struct FileCodec {
    /// Bytes the sample covers: [`SAMPLE_BYTES`] or the whole file if smaller.
    sample: u64,
    decision: Mutex<Decision>,
}

impl FileCodec {
    /// A file of `size` bytes named `name`.
    pub(crate) fn new(name: &str, size: u64) -> Self {
        let decision = if known_compressed_name(name) {
            Decision::Raw
        } else {
            Decision::Sampling { raw: 0, wire: 0 }
        };
        Self {
            sample: size.min(SAMPLE_BYTES),
            decision: Mutex::new(decision),
        }
    }

    /// Whether leaf `index` with content `leaf` should be compressed. Leaf 0 is checked
    /// for the magic bytes of compressed formats first.
    pub(crate) fn wants(&self, index: u64, leaf: &[u8]) -> bool {
        let mut d = lock(&self.decision);
        if let Decision::Sampling { .. } = *d
            && index == 0
            && known_compressed_magic(leaf)
        {
            *d = Decision::Raw;
        }
        !matches!(*d, Decision::Raw)
    }

    /// Records a compressed leaf (`wire` = what was sent, at most `raw`) while sampling.
    pub(crate) fn record(&self, raw: u64, wire: u64) {
        let mut d = lock(&self.decision);
        if let Decision::Sampling {
            raw: sampled,
            wire: sent,
        } = *d
        {
            let (sampled, sent) = (sampled + raw, sent + wire.min(raw));
            *d = if sampled < self.sample {
                Decision::Sampling {
                    raw: sampled,
                    wire: sent,
                }
            } else if (sent as f64) <= (sampled as f64) * (1.0 - MIN_SAVING) {
                Decision::Compress
            } else {
                Decision::Raw
            };
        }
    }

    /// True once the file is known not to compress (tests).
    #[cfg(test)]
    pub(crate) fn is_raw(&self) -> bool {
        *lock(&self.decision) == Decision::Raw
    }
}

/// Largest zstd payload accepted for a leaf of `raw_len` bytes.
pub(crate) fn max_wire_len(raw_len: usize) -> usize {
    zstd_safe::compress_bound(raw_len)
}

/// A reusable compression context (one per sending lane).
pub(crate) struct LeafEncoder {
    cx: Compressor<'static>,
    out: Vec<u8>,
    /// Length of the last frame in `out` (0 when the last leaf was not smaller).
    len: usize,
}

impl std::fmt::Debug for LeafEncoder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LeafEncoder").finish_non_exhaustive()
    }
}

impl LeafEncoder {
    /// A context at zstd `level`; frames record their content size, no checksum (the
    /// leaf is verified with BLAKE3).
    pub(crate) fn new(level: i32) -> io::Result<Self> {
        let mut cx = Compressor::new(level)?;
        cx.set_parameter(CParameter::ContentSizeFlag(true))?;
        cx.set_parameter(CParameter::ChecksumFlag(false))?;
        Ok(Self {
            cx,
            out: Vec::new(),
            len: 0,
        })
    }

    /// Compresses `leaf` into one zstd frame. Returns its length if it is strictly
    /// smaller than `leaf` (the frame is then [`LeafEncoder::frame`]), else `None`.
    pub(crate) fn encode(&mut self, leaf: &[u8]) -> Option<usize> {
        // A destination one byte short of the leaf: zstd fails as soon as the frame
        // would not be smaller, which is exactly "send raw".
        self.out.resize(leaf.len().saturating_sub(1), 0);
        self.len = match self.cx.compress_to_buffer(leaf, &mut self.out[..]) {
            Ok(n) if n < leaf.len() => n,
            _ => 0,
        };
        (self.len > 0).then_some(self.len)
    }

    /// The frame of the last successful [`LeafEncoder::encode`].
    pub(crate) fn frame(&self) -> &[u8] {
        self.out.get(..self.len).unwrap_or_default()
    }
}

/// Why a zstd payload was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub(crate) enum DecodeError {
    /// Longer than `ZSTD_compressBound(raw_len)`.
    #[error("compressed leaf over the bound")]
    TooLong,
    /// Not exactly one complete zstd frame.
    #[error("not exactly one zstd frame")]
    Framing,
    /// The frame states another size, decodes to more or fewer bytes than `raw_len`, or
    /// is corrupt.
    #[error("compressed leaf does not decode to its length")]
    Length,
}

/// A reusable decompression context (one per receiving lane).
pub(crate) struct LeafDecoder {
    dx: Decompressor<'static>,
}

impl std::fmt::Debug for LeafDecoder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LeafDecoder").finish_non_exhaustive()
    }
}

impl LeafDecoder {
    pub(crate) fn new() -> io::Result<Self> {
        Ok(Self {
            dx: Decompressor::new()?,
        })
    }

    /// Decodes one zstd frame into `out`, which ends up exactly `raw_len` bytes long.
    /// Never writes (or allocates) more than `raw_len` bytes of output.
    pub(crate) fn decode(
        &mut self,
        wire: &[u8],
        raw_len: usize,
        out: &mut Vec<u8>,
    ) -> Result<(), DecodeError> {
        if wire.len() > max_wire_len(raw_len) {
            return Err(DecodeError::TooLong);
        }
        match zstd_safe::find_frame_compressed_size(wire) {
            Ok(n) if n == wire.len() => {}
            _ => return Err(DecodeError::Framing),
        }
        match zstd_safe::get_frame_content_size(wire) {
            Ok(Some(n)) if n != raw_len as u64 => return Err(DecodeError::Length),
            Ok(_) => {}
            Err(_) => return Err(DecodeError::Framing),
        }
        out.resize(raw_len, 0);
        match self.dx.decompress_to_buffer(wire, &mut out[..]) {
            Ok(n) if n == raw_len => Ok(()),
            _ => Err(DecodeError::Length),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEAF: usize = 1 << 18;

    fn text(len: usize) -> Vec<u8> {
        let line = b"2026-11-13T20:00:00Z INFO synk transfer leaf verified ok\n";
        line.iter().copied().cycle().take(len).collect()
    }

    fn random(len: usize) -> Vec<u8> {
        let mut out = vec![0u8; len];
        blake3::Hasher::new()
            .update(b"random")
            .finalize_xof()
            .fill(&mut out);
        out
    }

    #[test]
    fn compressible_leaf_round_trips() {
        let mut enc = LeafEncoder::new(1).expect("encoder");
        let mut dec = LeafDecoder::new().expect("decoder");
        let leaf = text(LEAF);
        enc.encode(&leaf).expect("smaller");
        let wire = enc.frame().to_vec();
        assert!(wire.len() < leaf.len() / 10, "{}", wire.len());
        let mut out = Vec::new();
        dec.decode(&wire, leaf.len(), &mut out).expect("decodes");
        assert_eq!(out, leaf);
        // A short last leaf too, reusing the buffers.
        let short = text(1000);
        enc.encode(&short).expect("smaller");
        let wire = enc.frame().to_vec();
        dec.decode(&wire, short.len(), &mut out).expect("decodes");
        assert_eq!(out, short);
    }

    #[test]
    fn incompressible_and_tiny_leaves_stay_raw() {
        let mut enc = LeafEncoder::new(1).expect("encoder");
        assert!(enc.encode(&random(LEAF)).is_none());
        assert!(enc.frame().is_empty());
        assert!(enc.encode(&[7]).is_none());
        assert!(enc.encode(&random(10)).is_none());
        // The context is usable after a refused frame.
        assert!(enc.encode(&text(LEAF)).is_some());
    }

    #[test]
    fn bad_frames_are_refused_without_growing() {
        let mut enc = LeafEncoder::new(1).expect("encoder");
        let mut dec = LeafDecoder::new().expect("decoder");
        let leaf = text(LEAF);
        enc.encode(&leaf).expect("smaller");
        let wire = enc.frame().to_vec();
        let mut out = Vec::new();
        // Another stated length.
        assert_eq!(
            dec.decode(&wire, LEAF - 1, &mut out),
            Err(DecodeError::Length)
        );
        // Truncated.
        assert_eq!(
            dec.decode(&wire[..wire.len() / 2], LEAF, &mut out),
            Err(DecodeError::Framing)
        );
        // Trailing bytes or a second frame.
        let mut two = wire.clone();
        two.extend_from_slice(&wire);
        assert_eq!(dec.decode(&two, LEAF, &mut out), Err(DecodeError::Framing));
        // Raw bytes claimed to be zstd.
        assert_eq!(dec.decode(&leaf, LEAF, &mut out), Err(DecodeError::Framing));
        assert_eq!(
            dec.decode(&leaf[..1000], LEAF, &mut out),
            Err(DecodeError::Framing)
        );
        // Over the bound.
        let long = vec![0u8; max_wire_len(LEAF) + 1];
        assert_eq!(dec.decode(&long, LEAF, &mut out), Err(DecodeError::TooLong));
    }

    #[test]
    fn decompression_bomb_is_bounded() {
        // 64 MiB of zeros in a frame without a stated size (streaming encoder): the
        // decoder must stop at the leaf length.
        let mut wire = Vec::new();
        {
            let mut w = zstd::stream::Encoder::new(&mut wire, 1).expect("encoder");
            let zeros = vec![0u8; 1 << 20];
            for _ in 0..64 {
                std::io::Write::write_all(&mut w, &zeros).expect("write");
            }
            w.finish().expect("finish");
        }
        assert!(wire.len() < 64 * 1024, "{}", wire.len());
        let mut dec = LeafDecoder::new().expect("decoder");
        let mut out = Vec::new();
        assert_eq!(dec.decode(&wire, LEAF, &mut out), Err(DecodeError::Length));
        assert!(out.capacity() < 2 * LEAF, "{}", out.capacity());
        // A frame that states its size, one byte more than the leaf.
        let mut enc = LeafEncoder::new(1).expect("encoder");
        let bigger = text(LEAF + 1);
        enc.encode(&bigger).expect("smaller");
        let wire = enc.frame().to_vec();
        assert_eq!(dec.decode(&wire, LEAF, &mut out), Err(DecodeError::Length));
    }

    #[test]
    fn sampling_decides_per_file() {
        // Compressible: decided after two leaves.
        let c = FileCodec::new("app.log", 10 * LEAF as u64);
        assert!(c.wants(0, &text(16)));
        c.record(LEAF as u64, 1000);
        c.record(LEAF as u64, 1000);
        assert!(c.wants(5, &text(16)) && !c.is_raw());
        // Did not shrink by 5 %: raw from then on.
        let r = FileCodec::new("data.bin", 10 * LEAF as u64);
        r.record(LEAF as u64, LEAF as u64);
        assert!(r.wants(1, &[]));
        r.record(LEAF as u64, (LEAF as u64) * 96 / 100);
        assert!(r.is_raw() && !r.wants(2, &[]));
        // A small file is sampled whole.
        let s = FileCodec::new("notes.txt", 300);
        s.record(300, 120);
        assert!(!s.is_raw() && s.wants(0, &[]));
        // Known types by name and by magic bytes.
        assert!(!FileCodec::new("IMG_0001.HEIC", 5).wants(0, b"anything"));
        assert!(!FileCodec::new("movie.mp4", 5).wants(3, b""));
        assert!(!FileCodec::new("photo", 5).wants(0, &[0xff, 0xd8, 0xff, 0xe0]));
        assert!(!FileCodec::new("pkg", 5).wants(0, b"PK\x03\x04rest"));
        assert!(!FileCodec::new("clip", 50).wants(0, b"\0\0\0\x18ftypisom"));
        // PDF is decided by the sample.
        assert!(FileCodec::new("paper.pdf", 5).wants(0, b"%PDF-1.7"));
        assert!(known_compressed_name("a.tar.GZ") && !known_compressed_name("a.txt"));
    }

    /// An MP4 never reaches the encoder: `send::prepare_leaf` calls
    /// `LeafEncoder::encode` (and `record`) only when `wants` is true.
    #[test]
    fn video_bypasses_the_compressor_by_name_and_by_content() {
        // The start of an MP4: a `ftyp` box (size, "ftyp", brand), then a tail that
        // would compress well, so only the classification can keep it raw.
        let head = b"\0\0\0\x20ftypisom\0\0\x02\0isomiso2avc1mp41";
        let mut leaf0 = head.to_vec();
        leaf0.extend(text(LEAF - head.len()));
        assert!(known_compressed_magic(&leaf0));
        let size = 10 * LEAF as u64;
        // By name: raw before any leaf is looked at, whatever the leaves hold.
        for name in ["clip.mp4", "CLIP.MP4", "holiday.m4v", "a.b.mov"] {
            let named = FileCodec::new(name, size);
            assert!(named.is_raw(), "{name}");
            assert!(!named.wants(0, &leaf0), "{name}");
            for i in 1..10 {
                assert!(!named.wants(i, &text(LEAF)), "{name}");
            }
        }
        // The same bytes renamed: leaf 0's `ftyp` box makes it raw at once, and it
        // stays raw for every later leaf (no sampling, so no leaf is compressed).
        for name in ["clip.bin", "clip", "clip.dat"] {
            assert!(!known_compressed_name(name));
            let renamed = FileCodec::new(name, size);
            assert!(!renamed.is_raw());
            assert!(!renamed.wants(0, &leaf0), "{name}");
            assert!(renamed.is_raw(), "{name}");
            for i in 1..10 {
                assert!(!renamed.wants(i, &text(LEAF)), "{name}");
            }
        }
        // Without the box the same tail is sampled (and compressed) as usual.
        assert!(FileCodec::new("clip.bin", size).wants(0, &text(LEAF)));
    }
}
