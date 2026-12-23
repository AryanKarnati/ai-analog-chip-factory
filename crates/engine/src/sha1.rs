//! SHA-1, for the journal's keys: the Python factory names each journal entry by the first ten hex digits of a sha1.
//! Only the digest is needed, so this is the plain algorithm (RFC 3174), with no dependency.

/// The sha1 digest of the bytes, as 40 lowercase hex digits (Python's `hashlib.sha1(data).hexdigest()`).
pub(crate) fn sha1_hex(data: &[u8]) -> String {
    let mut h: [u32; 5] = [0x6745_2301, 0xEFCD_AB89, 0x98BA_DCFE, 0x1032_5476, 0xC3D2_E1F0];
    let mut msg = data.to_vec();
    let bit_len = (data.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for block in msg.as_chunks::<64>().0 {
        let mut w = [0u32; 80];
        for (i, word) in block.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | (!b & d), 0x5A82_7999),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
                _ => (b ^ c ^ d, 0xCA62_C1D6),
            };
            let next = a.rotate_left(5).wrapping_add(f).wrapping_add(e).wrapping_add(k).wrapping_add(*wi);
            (a, b, c, d, e) = (next, a, b.rotate_left(30), c, d);
        }
        for (slot, add) in h.iter_mut().zip([a, b, c, d, e]) {
            *slot = slot.wrapping_add(add);
        }
    }
    h.iter().map(|word| format!("{word:08x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::sha1_hex;

    #[test]
    fn test_sha1_known_values() {
        assert_eq!(sha1_hex(b""), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
        assert_eq!(sha1_hex(b"abc"), "a9993e364706816aba3e25717850c26c9cd0d89d");
        let long = "abcdefghij".repeat(20);
        assert_eq!(sha1_hex(long.as_bytes()), "a479b92697a6453a1b63833b1301c3dbecc97bce");
    }

    #[test]
    fn test_sha1_padding_edges() {
        assert_eq!(sha1_hex("x".repeat(55).as_bytes()), "cef734ba81a024479e09eb5a75b6ddae62e6abf1");
        assert_eq!(sha1_hex("x".repeat(56).as_bytes()), "901305367c259952f4e7af8323f480d59f81335b");
    }

    #[test]
    fn test_sha1_text_is_utf8() {
        assert_eq!(&sha1_hex("finding\nÄ".as_bytes())[..10], "badb876821");
    }
}
