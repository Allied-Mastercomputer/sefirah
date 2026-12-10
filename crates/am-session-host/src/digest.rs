//! A stable 64-bit digest (FNV-1a) for names that must not change between builds: session ids' tails and prompt-cache
//! keys.

/// The FNV-1a 64 digest of `data` as 16 hex digits.
#[must_use]
pub fn hex64(data: &[u8]) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in data {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{h:016x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_digest_is_the_published_fnv_1a() {
        assert_eq!(hex64(b""), "cbf29ce484222325");
        assert_eq!(hex64(b"a"), "af63dc4c8601ec8c");
    }
}
