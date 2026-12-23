//! Prepares dictionary XML for the HTML parser: self-closed tags and nesting depth.
use std::borrow::Cow;

/// Deepest nesting handed to the parser, whose time grows with the square of the depth.
pub const MAX_DEPTH: usize = 256;

/// Elements HTML never closes.
const VOID: [&str; 13] = [
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "source", "track",
    "wbr",
];

/// One start or end tag: byte range, name, and whether it closes itself (`<a/>`).
struct Tag<'a> {
    end: usize,
    name: &'a str,
    closing: bool,
    self_closed: bool,
}

/// Calls `f` with each tag and its starting offset; comments, CDATA and declarations are skipped.
fn for_each_tag<'a>(s: &'a str, mut f: impl FnMut(usize, &Tag<'a>)) {
    let b = s.as_bytes();
    let mut i = 0;
    while let Some(at) = s[i..].find('<') {
        let start = i + at;
        let rest = &s[start..];
        let skip = if rest.starts_with("<!--") {
            Some("-->")
        } else if rest.starts_with("<![CDATA[") {
            Some("]]>")
        } else if rest.starts_with("<!") || rest.starts_with("<?") {
            Some(">")
        } else {
            None
        };
        if let Some(until) = skip {
            match rest.find(until) {
                Some(n) => i = start + n + until.len(),
                None => return,
            }
            continue;
        }
        let closing = b.get(start + 1) == Some(&b'/');
        let name_at = start + 1 + usize::from(closing);
        if !b.get(name_at).is_some_and(u8::is_ascii_alphabetic) {
            i = start + 1;
            continue;
        }
        let mut j = name_at;
        while j < b.len() && !b[j].is_ascii_whitespace() && b[j] != b'/' && b[j] != b'>' {
            j += 1;
        }
        let name = &s[name_at..j];
        let mut quote = None;
        while j < b.len() {
            match (quote, b[j]) {
                (Some(q), c) if c == q => quote = None,
                (Some(_), _) => {}
                (None, c @ (b'"' | b'\'')) => quote = Some(c),
                (None, b'>') => break,
                (None, _) => {}
            }
            j += 1;
        }
        if j >= b.len() {
            return;
        }
        let self_closed = !closing && b[j - 1] == b'/';
        f(
            start,
            &Tag {
                end: j + 1,
                name,
                closing,
                self_closed,
            },
        );
        i = j + 1;
    }
}

fn is_void(name: &str) -> bool {
    VOID.iter().any(|v| v.eq_ignore_ascii_case(name))
}

/// `s` with each self-closed non-void element written as an open and close pair, as HTML needs.
pub fn expand_self_closed(s: &str) -> Cow<'_, str> {
    let mut out = String::new();
    let mut copied = 0;
    for_each_tag(s, |_, t| {
        if t.self_closed && !is_void(t.name) {
            out.push_str(&s[copied..t.end - 2]);
            out.push_str("></");
            out.push_str(t.name);
            out.push('>');
            copied = t.end;
        }
    });
    if copied == 0 {
        return Cow::Borrowed(s);
    }
    out.push_str(&s[copied..]);
    Cow::Owned(out)
}

/// Whether elements in `s` nest deeper than [`MAX_DEPTH`].
pub fn too_deep(s: &str) -> bool {
    let (mut depth, mut deepest) = (0usize, 0usize);
    for_each_tag(s, |_, t| {
        if t.closing {
            depth = depth.saturating_sub(1);
        } else if !t.self_closed && !is_void(t.name) {
            depth += 1;
            deepest = deepest.max(depth);
        }
    });
    deepest > MAX_DEPTH
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn self_closed_non_void_elements_are_paired() {
        assert_eq!(
            expand_self_closed(r#"<d:index d:value="a>b"/><br/><title />x"#),
            r#"<d:index d:value="a>b"></d:index><br/><title ></title>x"#
        );
        assert!(matches!(
            expand_self_closed("<!-- <a/> --><![CDATA[<a/>]]><p>1 < 2</p>"),
            Cow::Borrowed(_)
        ));
    }

    #[test]
    fn depth_counts_open_elements_only() {
        assert!(!too_deep(&"<div></div><br><a/>".repeat(1000)));
        assert!(!too_deep(&"<div>".repeat(MAX_DEPTH)));
        assert!(too_deep(&"<div>".repeat(MAX_DEPTH + 1)));
    }

    #[test]
    fn unfinished_markup_does_not_panic() {
        for s in ["<", "</", "<a", "<a x='", "<!--", "<![CDATA[", "é<é>é"] {
            let _ = (expand_self_closed(s), too_deep(s));
        }
    }
}
