use std::io::Read;
use std::sync::OnceLock;

use flate2::read::GzDecoder;

use crate::error::{ErrorCode, HashlineError, HashlineResult};

pub const HASH_LEN: usize = 5;
pub const ANCHOR_COUNT: usize = 1_353_139;
pub const HASH_PROBE_STRIDE: usize = 836_286;
pub const MAX_HASH_LINES: usize = ANCHOR_COUNT;

static COMPRESSED_TABLE: &[u8] = include_bytes!("../assets/anchor-table.bin.gz");
static DECODED_TABLE: OnceLock<Vec<u8>> = OnceLock::new();

fn decode_table() -> HashlineResult<&'static [u8]> {
    if let Some(bytes) = DECODED_TABLE.get() {
        return Ok(bytes.as_slice());
    }
    let mut decoder = GzDecoder::new(COMPRESSED_TABLE);
    let mut out = Vec::with_capacity(ANCHOR_COUNT * HASH_LEN);
    decoder.read_to_end(&mut out).map_err(|err| {
        HashlineError::new(
            ErrorCode::Registry,
            format!("Failed to decode embedded anchor table: {err}"),
        )
    })?;
    if out.len() != ANCHOR_COUNT * HASH_LEN {
        return Err(HashlineError::new(
            ErrorCode::Registry,
            format!(
                "Embedded anchor table length mismatch: expected {}, got {}",
                ANCHOR_COUNT * HASH_LEN,
                out.len()
            ),
        ));
    }
    let _ = DECODED_TABLE.set(out);
    Ok(DECODED_TABLE
        .get()
        .expect("DECODED_TABLE was just initialized")
        .as_slice())
}

/// Returns the 5-character lowercase anchor at `idx` (`0 <= idx < ANCHOR_COUNT`).
pub fn anchor_at(idx: usize) -> HashlineResult<&'static str> {
    if idx >= ANCHOR_COUNT {
        return Err(HashlineError::new(
            ErrorCode::Registry,
            format!("Anchor index {idx} out of range (max {})", ANCHOR_COUNT - 1),
        ));
    }
    let table = decode_table()?;
    let start = idx * HASH_LEN;
    let slice = &table[start..start + HASH_LEN];
    std::str::from_utf8(slice).map_err(|err| {
        HashlineError::new(
            ErrorCode::Registry,
            format!("Corrupt UTF-8 in anchor table at index {idx}: {err}"),
        )
    })
}

/// Returns true if `s` is an exact 5-character lowercase ASCII anchor (`[a-z]{5}`).
pub fn is_valid_anchor(s: &str) -> bool {
    s.len() == HASH_LEN && s.bytes().all(|b| b.is_ascii_lowercase())
}

/// Returns true if `s` is a 5-character ASCII letter string (any case).
pub fn is_ascii_letter_anchor(s: &str) -> bool {
    s.len() == HASH_LEN && s.bytes().all(|b| b.is_ascii_alphabetic())
}

/// Binary-search / linear check whether an anchor belongs to the curated table.
/// Note: `anchor-table.json` is lexicographically sorted; if unsorted, falls back safely.
pub fn table_index_of(anchor: &str) -> HashlineResult<Option<usize>> {
    if !is_valid_anchor(anchor) {
        return Ok(None);
    }
    let table = decode_table()?;
    let needle = anchor.as_bytes();
    let mut lo = 0usize;
    let mut hi = ANCHOR_COUNT;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let start = mid * HASH_LEN;
        let entry = &table[start..start + HASH_LEN];
        match entry.cmp(needle) {
            std::cmp::Ordering::Equal => return Ok(Some(mid)),
            std::cmp::Ordering::Less => lo = mid + 1,
            std::cmp::Ordering::Greater => hi = mid,
        }
    }
    // Fallback linear scan in case table order ever differs
    for idx in 0..ANCHOR_COUNT {
        let start = idx * HASH_LEN;
        if &table[start..start + HASH_LEN] == needle {
            return Ok(Some(idx));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_curated_table_with_exact_count_and_format() {
        let table = decode_table().expect("decode anchor table");
        assert_eq!(table.len(), ANCHOR_COUNT * HASH_LEN);
        let first = anchor_at(0).unwrap();
        let last = anchor_at(ANCHOR_COUNT - 1).unwrap();
        assert!(is_valid_anchor(first));
        assert!(is_valid_anchor(last));
        assert_ne!(first, last);
        assert_eq!(table_index_of(first).unwrap(), Some(0));
        assert_eq!(table_index_of(last).unwrap(), Some(ANCHOR_COUNT - 1));
    }

    #[test]
    fn stride_is_coprime_with_anchor_count() {
        fn gcd(mut a: usize, mut b: usize) -> usize {
            while b != 0 {
                let t = a % b;
                a = b;
                b = t;
            }
            a
        }
        assert_eq!(gcd(HASH_PROBE_STRIDE, ANCHOR_COUNT), 1);
    }
}
