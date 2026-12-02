use xxhash_rust::xxh64::xxh64;

pub const LINE_HASH_WINDOW_BYTES: usize = 500;
const XXH64_SEED: u64 = 0;

/// Canonicalize a line for checksum calculation:
/// strip `\r` characters and trim trailing horizontal whitespace.
pub fn canonicalize_line(line: &str) -> String {
    let no_cr: String = line.chars().filter(|&c| c != '\r').collect();
    no_cr.trim_end().to_string()
}

/// Truncate canonicalized text to at most `LINE_HASH_WINDOW_BYTES` bytes on a UTF-8 char boundary.
pub fn hash_source(line: &str) -> String {
    let canon = canonicalize_line(line);
    if canon.len() <= LINE_HASH_WINDOW_BYTES {
        return canon;
    }
    let mut end = LINE_HASH_WINDOW_BYTES;
    while end > 0 && !canon.is_char_boundary(end) {
        end -= 1;
    }
    canon[..end].to_string()
}

/// Compute xxHash64 checksum of a single line (canonicalized, first 500 bytes).
pub fn line_checksum(line: &str) -> u64 {
    let src = hash_source(line);
    xxh64(src.as_bytes(), XXH64_SEED)
}

/// Compute xxHash64 checksum of arbitrary byte content.
pub fn content_checksum(bytes: &[u8]) -> u64 {
    xxh64(bytes, XXH64_SEED)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonicalization_ignores_cr_and_trailing_whitespace() {
        assert_eq!(
            line_checksum("let x = 1;\r\n"),
            line_checksum("let x = 1;   \t")
        );
        assert_ne!(line_checksum("  let x = 1;"), line_checksum("let x = 1;"));
    }

    #[test]
    fn long_lines_hash_first_500_bytes() {
        let prefix = "a".repeat(600);
        let a = format!("{prefix}111");
        let b = format!("{prefix}222");
        assert_eq!(line_checksum(&a), line_checksum(&b));
    }

    #[test]
    fn produces_known_64bit_xxh64_digests_and_respects_utf8_boundary() {
        // Known xxHash64(b"", seed=0) = 0xEF46_DB37_51D8_E999 (> u32::MAX and > i64::MAX).
        assert_eq!(content_checksum(b""), 0xEF46_DB37_51D8_E999);
        assert_eq!(line_checksum(""), 0xEF46_DB37_51D8_E999);

        // Multi-byte UTF-8 line crossing byte 500 truncates safely on a char boundary.
        let cjk = "汉".repeat(200); // 600 bytes (3 bytes/char)
        let src = hash_source(&cjk);
        assert!(src.len() <= LINE_HASH_WINDOW_BYTES);
        assert_eq!(src.len(), 498); // floor(500 / 3) * 3
        assert_eq!(line_checksum(&cjk), content_checksum(src.as_bytes()));
    }
}
