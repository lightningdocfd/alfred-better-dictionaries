//! Text normalisation shared by the indexer and the query engine.
use unicode_normalization::{char::is_combining_mark, UnicodeNormalization};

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
        // The `;` is looked for only this far: scanning to the end of the string for every
        // `&` would be quadratic.
        let semicolon = rest.bytes().take(11).position(|b| b == b';');
        let decoded = semicolon.and_then(|end| {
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

/// Longest term, in characters, that the term tables hold.
pub const MAX_TERM_CHARS: usize = 64;

/// Whether a token is short enough to index.
pub fn indexable(term: &str) -> bool {
    term.chars().count() <= MAX_TERM_CHARS
}

/// Whether the mark `c` on the letter `base` is an accent to drop. Cyrillic letters such as й,
/// ќ and ӧ decompose too but are letters of their own; stress marks and ё's diaeresis are not.
fn is_accent(c: char, base: char) -> bool {
    let letters = match c {
        '\u{0301}' => "гк",
        '\u{0304}' => "иу",
        '\u{0306}' => "ажеиу",
        '\u{0308}' => "аәжзиіоөучыэ",
        '\u{030B}' => "у",
        '\u{030F}' => "ѵ",
        _ => "",
    };
    ('\u{0300}'..='\u{036F}').contains(&c) && !base.to_lowercase().all(|b| letters.contains(b))
}

/// The plain spelling of a lower-case letter that Unicode does not decompose (and of final sigma).
fn plain_letter(c: char) -> Option<&'static str> {
    Some(match c {
        'ø' => "o",
        'ł' => "l",
        'æ' => "ae",
        'œ' => "oe",
        'ß' => "ss",
        'đ' | 'ð' => "d",
        'þ' => "th",
        'ħ' => "h",
        'ı' => "i",
        'ŧ' => "t",
        'ſ' => "s",
        'ς' => "σ",
        _ => return None,
    })
}

/// Characters inside a word that are not part of its spelling: soft hyphen, joiners, variation
/// selectors.
fn is_invisible(c: char) -> bool {
    matches!(c, '\u{00AD}' | '\u{200C}' | '\u{200D}' | '\u{FE00}'..='\u{FE0F}' | '\u{E0100}'..='\u{E01EF}')
}

/// Lower-cased alphanumeric words with accents removed ("Café-au-lait" -> ["cafe", "au",
/// "lait"]), in composed form (NFC). Indexing and querying must use the same function.
pub fn tokens(s: &str) -> Vec<String> {
    // titles are stored as in the dictionary's XML: &amp; must not index as "amp"
    let s = unescape_entities(s);
    let mut out = vec![];
    let mut cur = String::new();
    let mut base = ' ';
    let kept = s.as_ref().nfd().filter(|&c| {
        if is_combining_mark(c) {
            !is_accent(c, base)
        } else {
            base = c;
            true
        }
    });
    for c in kept.nfc() {
        if is_invisible(c) {
            continue;
        }
        if c.is_alphanumeric() {
            for l in c.to_lowercase() {
                match plain_letter(l) {
                    Some(plain) => cur.push_str(plain),
                    None => cur.push(l),
                }
            }
        } else if is_combining_mark(c) {
            // vowel signs, viramas and points belong to the word they sit in
            if !cur.is_empty() {
                cur.push(c);
            }
        } else if !cur.is_empty() {
            out.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// The words of `s` as written, when [`tokens`] would differ from them only in case (every letter
/// and digit is ASCII and nothing joins, decorates or encodes them); compare them ignoring ASCII
/// case. It saves the allocations of `tokens` where thousands of lines are read.
pub fn ascii_words(s: &str) -> Option<impl Iterator<Item = &str>> {
    let plain = s.chars().all(|c| {
        if c.is_ascii() {
            c != '&'
        } else {
            !c.is_alphanumeric() && !is_combining_mark(c) && !is_invisible(c)
        }
    });
    plain.then(|| {
        s.split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|w| !w.is_empty())
    })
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
    fn plain_words_match_tokens_or_are_not_offered() {
        for s in [
            "[⌘: 🗣] Run away, “quickly” • 2x",
            "don't stop-gap",
            "",
            " — ",
        ] {
            let words: Vec<String> = ascii_words(s)
                .unwrap()
                .map(str::to_ascii_lowercase)
                .collect();
            assert_eq!(words, tokens(s), "{s}");
        }
        for s in [
            "café",
            "cafe\u{301}",
            "Q &amp; A",
            "soft\u{ad}ware",
            "straße",
        ] {
            assert!(ascii_words(s).is_none(), "{s}");
        }
    }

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
    fn other_scripts_keep_their_letters_and_words() {
        // kana voiced marks, Cyrillic short i and yi, Hangul syllables
        for word in ["かぎ", "プリン", "パス", "йод", "їжак", "한국어"] {
            assert_eq!(tokens(word), [word]);
        }
        assert_eq!(tokens("か\u{3099}き"), ["がき"]);
        // marks of Indic, Hebrew, Arabic and Thai words do not split them
        for word in ["हिन्दी", "שָׁלוֹם", "مُحَمَّد", "ที่นี่"]
        {
            assert_eq!(tokens(word).len(), 1, "{word}: {:?}", tokens(word));
        }
        assert_eq!(tokens("co\u{ad}operate 1\u{fe0f}"), ["cooperate", "1"]);
    }

    #[test]
    fn cyrillic_marks_fold_only_for_stress_and_yo() {
        // letters of their own, composed and decomposed
        for word in [
            "йод",
            "ўзбек",
            "їжак",
            "ќе",
            "ѓон",
            "чӑваш",
            "ӗ",
            "ӂ",
            "ӓ",
            "ӛ",
            "ӝ",
            "ӟ",
            "өмӥр",
            "ӧ",
            "ӫ",
            "ӭ",
            "ӱ",
            "ӵ",
            "ӹ",
            "ӣ",
            "ӯ",
            "ӳ",
            "ѷ",
        ] {
            assert_eq!(tokens(word), [word]);
            assert_eq!(tokens(&word.nfd().collect::<String>()), [word]);
            assert_eq!(tokens(&word.to_uppercase()), [word]);
        }
        // stress marks and ё are not spelling
        assert_eq!(
            tokens("замо\u{301}к Ѝ ѐ ёлка Ё\u{301} й\u{301} ќу\u{301}"),
            ["замок", "и", "е", "елка", "е", "й", "ќу"]
        );
        // the double grave marks stress too, except where it makes ѷ
        assert_eq!(tokens("ѵ пра\u{30f}вда"), ["ѵ", "правда"]);
    }

    #[test]
    fn undecomposable_latin_letters_fold_to_plain_spellings() {
        assert_eq!(
            tokens("Øresund Łódź Æsir œuvre Straße STRASSE đ Þór"),
            ["oresund", "lodz", "aesir", "oeuvre", "strasse", "strasse", "d", "thor"]
        );
        assert_eq!(tokens("ὁδός"), tokens("ΟΔΟΣ"));
    }

    #[test]
    fn terms_are_limited_by_characters_not_bytes() {
        assert!(indexable(&"д".repeat(MAX_TERM_CHARS)));
        assert!(!indexable(&"a".repeat(MAX_TERM_CHARS + 1)));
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

    #[test]
    fn many_ampersands_without_semicolons_decode_in_linear_time() {
        // A scan to the end of the string for every `&` takes minutes at this length.
        let s = "&".repeat(2_000_000);
        let start = std::time::Instant::now();
        assert_eq!(unescape_entities(&s), s);
        assert!(start.elapsed() < std::time::Duration::from_secs(10));
    }

    #[test]
    fn a_reference_ends_within_eleven_bytes() {
        assert_eq!(unescape_entities("&#00000065;"), "A");
        assert_eq!(unescape_entities("&#000000065;"), "&#000000065;");
    }
}
