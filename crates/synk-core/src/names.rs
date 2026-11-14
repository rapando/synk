//! Receiver-side file names: turning an offered name into a safe single file name, and
//! choosing a name that collides with nothing on disk or in the same send.
//!
//! An offered name is untrusted text from the peer. After [`sanitize`] it is one plain
//! path component: no separators, no `..`, no control or bidi-override characters, not
//! hidden, not a reserved device name, short enough to add a ` (n)` counter and the
//! `.synkpart` suffix within common 255-byte file-name limits.

use std::collections::HashSet;
use std::path::Path;

/// Suffix of partial files (SPEC §4 invariant 4).
pub const PART_SUFFIX: &str = ".synkpart";

/// Longest sanitised name in bytes, leaving room for ` (9999)` and [`PART_SUFFIX`].
pub const MAX_NAME_BYTES: usize = 200;

/// Longest extension kept when a long name is shortened.
const MAX_EXTENSION_BYTES: usize = 20;

/// Used when nothing usable is left of an offered name.
const FALLBACK_NAME: &str = "file";

/// Windows device names (also refused by FAT/exFAT on Android storage).
const RESERVED: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

fn is_bidi_control(c: char) -> bool {
    matches!(
        c,
        '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{061C}'
    )
}

/// Characters that are separators or illegal on common file systems.
fn is_forbidden(c: char) -> bool {
    c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
}

/// Largest index `<= max` that is a char boundary of `s`.
fn floor_boundary(s: &str, max: usize) -> usize {
    let mut i = max.min(s.len());
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// Shortens `name` to `max` bytes, keeping a short extension.
fn truncate(name: &str, max: usize) -> String {
    if name.len() <= max {
        return name.to_string();
    }
    let (stem, ext) = match name.rfind('.') {
        Some(dot) if dot > 0 && name.len() - dot <= MAX_EXTENSION_BYTES => name.split_at(dot),
        _ => (name, ""),
    };
    let keep = floor_boundary(stem, max - ext.len());
    format!("{}{}", stem[..keep].trim_end(), ext)
}

/// Turns an offered name into one safe file-name component. Never empty.
pub fn sanitize(offered: &str) -> String {
    let replaced: String = offered
        .chars()
        .filter(|c| !is_bidi_control(*c))
        .map(|c| if is_forbidden(c) { '_' } else { c })
        .collect();
    // No hidden files, no "." or "..", no trailing dots or spaces (refused by FAT and
    // Windows, and used for spoofing).
    // Dots and whitespace are trimmed together, so whitespace between leading dots
    // (`". .bashrc"`) cannot leave a dot in front once the whitespace is gone.
    let trimmed = replaced
        .trim_start_matches(|c: char| c == '.' || c.is_whitespace())
        .trim_end_matches(|c: char| c == '.' || c.is_whitespace());
    let mut name = truncate(trimmed, MAX_NAME_BYTES);
    if name.is_empty() {
        name = FALLBACK_NAME.to_string();
    }
    let stem = name.split('.').next().unwrap_or("").trim_end();
    if RESERVED.iter().any(|r| r.eq_ignore_ascii_case(stem)) {
        name = format!("_{name}");
    }
    // A finished file must never look like a partial one.
    if name.to_ascii_lowercase().ends_with(PART_SUFFIX) {
        name.push('_');
    }
    name
}

/// `name` with a counter before its extension: `photo (2).jpg`.
fn numbered(name: &str, n: u32) -> String {
    match name.rfind('.') {
        Some(dot) if dot > 0 => format!("{} ({n}){}", &name[..dot], &name[dot..]),
        _ => format!("{name} ({n})"),
    }
}

/// Picks the first of `name`, `name (1)`, `name (2)`, … that exists neither in `dir`
/// (as a file or a partial) nor in `taken` (names already chosen; compared without case,
/// because the default macOS and Android file systems ignore case).
pub fn unique_name(dir: &Path, name: &str, taken: &HashSet<String>) -> String {
    let free = |candidate: &str| {
        !taken.contains(&candidate.to_lowercase())
            && !dir.join(candidate).exists()
            && !dir.join(format!("{candidate}{PART_SUFFIX}")).exists()
    };
    if free(name) {
        return name.to_string();
    }
    let mut n = 1u32;
    loop {
        let candidate = numbered(name, n);
        if free(&candidate) {
            return candidate;
        }
        n = n.saturating_add(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn separators_and_traversal_are_neutralised() {
        assert_eq!(sanitize("../../etc/passwd"), "_.._etc_passwd");
        assert_eq!(sanitize("..\\..\\boot.ini"), "_.._boot.ini");
        assert_eq!(sanitize("/abs/path.txt"), "_abs_path.txt");
        assert_eq!(sanitize(".."), "file");
        assert_eq!(sanitize("."), "file");
        assert_eq!(sanitize(""), "file");
        assert_eq!(sanitize("   "), "file");
        assert_eq!(sanitize("a/b"), "a_b");
    }

    #[test]
    fn hidden_control_and_bidi_characters_are_removed() {
        assert_eq!(sanitize(".bashrc"), "bashrc");
        assert_eq!(sanitize("...x"), "x");
        assert_eq!(sanitize("a\u{0}b\nc\u{7f}"), "a_b_c_");
        // Right-to-left override used to disguise "exe" as "txt".
        assert_eq!(sanitize("invoice\u{202E}txt.exe"), "invoicetxt.exe");
        assert_eq!(sanitize("x:y*z?.txt"), "x_y_z_.txt");
        assert_eq!(sanitize("name. . "), "name");
        assert_eq!(sanitize("  spaced.txt  "), "spaced.txt");
    }

    #[test]
    fn whitespace_between_leading_dots_leaves_no_hidden_name() {
        // Security review L1: dots separated by whitespace survived the old trim.
        assert_eq!(sanitize(". .bashrc"), "bashrc");
        assert_eq!(sanitize(". . .ssh"), "ssh");
        assert_eq!(sanitize(" . .profile"), "profile");
        assert_eq!(sanitize(".\u{2003}.\u{3000}.x"), "x");
        assert_eq!(sanitize("\u{00A0}.hidden"), "hidden");
        assert_eq!(sanitize(". . ."), "file");
        assert_eq!(sanitize(" .\u{2003}. "), "file");
        assert_eq!(sanitize("name.\u{3000}."), "name");
        for offered in [
            ". .bashrc",
            ". . .ssh",
            "\t.x",
            "\u{3000}.x",
            ". \u{202E}.x",
            " ",
        ] {
            let s = sanitize(offered);
            assert!(!s.is_empty(), "{offered:?}");
            assert!(!s.starts_with('.'), "{offered:?} -> {s:?}");
            assert!(!s.starts_with(char::is_whitespace), "{offered:?} -> {s:?}");
        }
    }

    #[test]
    fn reserved_and_partial_names_are_changed() {
        assert_eq!(sanitize("CON"), "_CON");
        assert_eq!(sanitize("con.txt"), "_con.txt");
        assert_eq!(sanitize("lpt9.tar.gz"), "_lpt9.tar.gz");
        assert_eq!(sanitize("console.txt"), "console.txt");
        assert_eq!(sanitize("movie.synkpart"), "movie.synkpart_");
        assert_eq!(sanitize("movie.SYNKPART"), "movie.SYNKPART_");
    }

    #[test]
    fn long_names_keep_their_extension_and_char_boundaries() {
        let long = format!("{}.jpeg", "a".repeat(400));
        let s = sanitize(&long);
        assert_eq!(s.len(), MAX_NAME_BYTES);
        assert!(s.ends_with(".jpeg"));
        let emoji = "😀".repeat(100); // 400 bytes
        let s = sanitize(&emoji);
        assert!(s.len() <= MAX_NAME_BYTES);
        assert!(s.chars().all(|c| c == '😀'));
        // An over-long "extension" is not treated as one.
        let s = sanitize(&format!("x.{}", "b".repeat(300)));
        assert_eq!(s.len(), MAX_NAME_BYTES);
        // Unicode names survive.
        assert_eq!(sanitize("Fotoğraf 1.jpg"), "Fotoğraf 1.jpg");
    }

    #[test]
    fn unique_names_avoid_disk_partials_and_same_send() {
        let dir = std::env::temp_dir().join(format!(
            "synk-names-{}",
            u64::from_be_bytes(crate::identity::random_bytes().expect("rng"))
        ));
        std::fs::create_dir_all(&dir).expect("dir");
        std::fs::write(dir.join("a.txt"), b"x").expect("write");
        std::fs::write(dir.join("b.txt.synkpart"), b"x").expect("write");
        let mut taken = HashSet::new();
        assert_eq!(unique_name(&dir, "a.txt", &taken), "a (1).txt");
        assert_eq!(unique_name(&dir, "b.txt", &taken), "b (1).txt");
        taken.insert("c.txt".to_string());
        assert_eq!(unique_name(&dir, "C.TXT", &taken), "C (1).TXT");
        assert_eq!(unique_name(&dir, "noext", &taken), "noext");
        taken.insert("noext".to_string());
        assert_eq!(unique_name(&dir, "noext", &taken), "noext (1)");
        std::fs::remove_dir_all(&dir).expect("cleanup");
    }
}
