//! Text normalisation shared by the indexer and the query engine.
use unicode_normalization::UnicodeNormalization;

/// `s` with XML character references decoded (`Q &amp; A` -> `Q & A`, `&#233;` -> `é`);
/// anything that is not a well-formed reference is kept as written.
pub fn unescape_entities(s: &str) -> std::borrow::Cow<'_, str> {
    if !s.contains('&') {
        return std::borrow::Cow::Borrowed(s);
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let decoded = rest.find(';').filter(|&end| end <= 10).and_then(|end| {
            let name = &rest[1..end];
            let c = match name {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                _ => {
                    let num = name.strip_prefix('#')?;
                    let code = match num.strip_prefix(['x', 'X']) {
                        Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                        None => num.parse().ok()?,
                    };
                    char::from_u32(code)
                }
            }?;
            Some((c, end + 1))
        });
        match decoded {
            Some((c, used)) => {
                out.push(c);
                rest = &rest[used..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    std::borrow::Cow::Owned(out)
}

/// Lower-cased alphanumeric words with diacritics removed ("Café-au-lait" ->
/// ["cafe", "au", "lait"]). Indexing and querying must use the same function.
pub fn tokens(s: &str) -> Vec<String> {
    // titles are stored as in the dictionary's XML: &amp; must not index as "amp"
    let s = unescape_entities(s);
    let mut out = vec![];
    let mut cur = String::new();
    for c in s.as_ref().nfd() {
        if ('\u{0300}'..='\u{036F}').contains(&c) {
            continue; // combining mark
        }
        if c.is_alphanumeric() {
            cur.extend(c.to_lowercase());
        } else if !cur.is_empty() {
            out.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// A 64-bit hash of `bytes` that tells a definition or page from any other one (not
/// cryptographic); it is stored in indexes, so changing it needs an `index::MAGIC` bump.
/// Eight bytes per step: xor, multiply and rotate are each bijective, so inputs of one length
/// that differ in a single word never collide.
pub fn content_hash(bytes: &[u8]) -> u64 {
    const K: u64 = 0x9E37_79B9_7F4A_7C15;
    let step = |h: u64, w: u64| (h ^ w).wrapping_mul(K).rotate_left(29);
    let (words, rest) = bytes.as_chunks::<8>();
    let mut h = (bytes.len() as u64 + 1).wrapping_mul(K);
    for w in words {
        h = step(h, u64::from_le_bytes(*w));
    }
    let mut tail = [0u8; 8];
    tail[..rest.len()].copy_from_slice(rest);
    h = step(h, u64::from_le_bytes(tail));
    // final avalanche (MurmurHash3 fmix64)
    h ^= h >> 33;
    h = h.wrapping_mul(0xff51_afd7_ed55_8ccd);
    h ^= h >> 33;
    h = h.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    h ^ (h >> 33)
}

/// The longest prefix of `s` of at most `max` bytes that ends on a character boundary.
pub fn prefix_bytes(s: &str, max: usize) -> &str {
    let mut end = s.len().min(max);
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_hash_is_stable_and_tells_inputs_apart() {
        // stored in indexes: a change to these values needs an index::MAGIC bump
        assert_eq!(content_hash(b""), 0xbef0_7266_c671_3afb);
        assert_eq!(content_hash(b"run"), 0x0e01_b984_6831_fb8f);
        let bytes: Vec<u8> = (0..20).collect();
        assert_eq!(content_hash(&bytes), 0x4fea_ed7e_752f_efcc);
        let base = b"<d:entry d:title=\"word\">a unit of language</d:entry>".to_vec();
        let mut seen = std::collections::HashSet::new();
        seen.insert(content_hash(&base));
        // every single-byte change, and every shorter prefix, hashes differently
        for i in 0..base.len() {
            let mut b = base.clone();
            b[i] ^= 1;
            assert!(seen.insert(content_hash(&b)), "byte {i}");
            assert!(seen.insert(content_hash(&base[..i])), "prefix {i}");
        }
        assert_ne!(
            content_hash(b"a\0"),
            content_hash(b"a"),
            "padding is not content"
        );
    }

    #[test]
    fn prefixes_never_split_a_character() {
        assert_eq!(prefix_bytes("héllo", 2), "h");
        assert_eq!(prefix_bytes("héllo", 3), "hé");
        assert_eq!(prefix_bytes("abc", 10), "abc");
        assert_eq!(prefix_bytes("", 0), "");
    }
    #[test]
    fn folds() {
        assert_eq!(
            tokens("Café-au-lait, N°5"),
            vec!["cafe", "au", "lait", "n", "5"]
        );
        assert_eq!(tokens("  "), Vec::<String>::new());
        assert_eq!(tokens("Zoë &amp; co"), vec!["zoe", "co"]);
    }

    #[test]
    fn entities_decode_and_stray_ampersands_stay() {
        assert_eq!(unescape_entities("Q &amp; A"), "Q & A");
        assert_eq!(unescape_entities("caf&#233; &#x41;&lt;"), "café A<");
        assert_eq!(
            unescape_entities("R&B; a & b &bogus; &#xZZ;"),
            "R&B; a & b &bogus; &#xZZ;"
        );
        assert_eq!(unescape_entities("tail &amp"), "tail &amp");
    }
}
