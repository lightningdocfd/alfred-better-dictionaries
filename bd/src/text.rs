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
