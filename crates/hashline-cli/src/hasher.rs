use xxhash_rust::xxh32::xxh32;

pub const LINE_HASH_WINDOW_BYTES: usize = 500;
const XXH32_SEED: u32 = 0;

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

/// Compute xxHash32 checksum of a single line (canonicalized, first 500 bytes).
pub fn line_checksum(line: &str) -> u32 {
    let src = hash_source(line);
    xxh32(src.as_bytes(), XXH32_SEED)
}

/// Compute xxHash32 checksum of arbitrary byte content.
pub fn content_checksum(bytes: &[u8]) -> u32 {
    xxh32(bytes, XXH32_SEED)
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
}
