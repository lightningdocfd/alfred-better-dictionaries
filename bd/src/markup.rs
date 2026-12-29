//! Prepares dictionary XML for the HTML parser: self-closed tags, nesting depth and attributes.
use std::borrow::Cow;

mod bounded;
pub use bounded::parse;

/// Deepest nesting handed to the parser, whose time grows with the square of the depth.
pub const MAX_DEPTH: usize = 256;

/// Most formatting elements open at once; the parser reopens each in every later block.
pub const MAX_FORMATTING: usize = 16;

/// Most attributes on one tag; the parser compares each new name with all the earlier ones.
pub const MAX_ATTRIBUTES: usize = 256;

/// Most attributes on the formatting elements open at once; reopening one copies them all.
pub const MAX_FORMATTING_ATTRIBUTES: usize = 64;

/// Elements the parser reopens after a block that interrupts them.
const FORMATTING: [&str; 14] = [
    "a", "b", "big", "code", "em", "font", "i", "nobr", "s", "small", "strike", "strong", "tt", "u",
];

/// Elements HTML never closes.
const VOID: [&str; 13] = [
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "source", "track",
    "wbr",
];

/// Elements whose content the HTML parser reads as text, not markup.
const RAW_TEXT: [&str; 9] = [
    "iframe", "noembed", "noframes", "noscript", "script", "style", "textarea", "title", "xmp",
];

/// One start or end tag: where it ends, its name, and whether it closes itself (`<a/>`).
struct Tag<'a> {
    end: usize,
    name: &'a str,
    closing: bool,
    self_closed: bool,
    attributes: usize,
}

/// Where in a tag the HTML tokenizer is, as it splits the attributes.
#[derive(Clone, Copy)]
enum Attr {
    TagName,
    Between,
    Name,
    AfterName,
    BeforeValue,
    Unquoted,
    DoubleQuoted,
    SingleQuoted,
}

const STATES: [Attr; 8] = [
    Attr::TagName,
    Attr::Between,
    Attr::Name,
    Attr::AfterName,
    Attr::BeforeValue,
    Attr::Unquoted,
    Attr::DoubleQuoted,
    Attr::SingleQuoted,
];

/// The state after byte `c` of a tag, or `None` when it ends the tag.
fn step(state: Attr, c: u8) -> Option<Attr> {
    let space = c.is_ascii_whitespace();
    Some(match state {
        Attr::DoubleQuoted if c == b'"' => Attr::Between,
        Attr::SingleQuoted if c == b'\'' => Attr::Between,
        Attr::DoubleQuoted | Attr::SingleQuoted => state,
        _ if c == b'>' => return None,
        Attr::TagName if space || c == b'/' => Attr::Between,
        Attr::TagName => Attr::TagName,
        Attr::Between if space || c == b'/' => Attr::Between,
        Attr::Between => Attr::Name,
        Attr::Name | Attr::AfterName if c == b'=' => Attr::BeforeValue,
        Attr::Name | Attr::AfterName if c == b'/' => Attr::Between,
        Attr::Name | Attr::AfterName if space => Attr::AfterName,
        Attr::Name | Attr::AfterName => Attr::Name,
        Attr::BeforeValue if space => Attr::BeforeValue,
        Attr::BeforeValue if c == b'"' => Attr::DoubleQuoted,
        Attr::BeforeValue if c == b'\'' => Attr::SingleQuoted,
        Attr::Unquoted if space => Attr::Between,
        Attr::BeforeValue | Attr::Unquoted => Attr::Unquoted,
    })
}

/// Whether byte `c` begins an attribute name.
fn starts_name(state: Attr, next: Attr) -> bool {
    matches!(next, Attr::Name) && matches!(state, Attr::Between | Attr::AfterName)
}

/// The offset of the `>` ending a tag whose name ends at `j`, whether it is `/>`, and how many
/// attributes it has.
fn tag_end(b: &[u8], mut j: usize) -> Option<(usize, bool, usize)> {
    let mut state = Attr::Between;
    let mut attributes = 0;
    while let Some(&c) = b.get(j) {
        let Some(next) = step(state, c) else {
            let slash = !matches!(state, Attr::Unquoted) && b[j - 1] == b'/';
            return Some((j, slash, attributes));
        };
        attributes += usize::from(starts_name(state, next));
        state = next;
        j += 1;
    }
    None
}

/// Whether the bytes after a tag's name hold an attribute before the tag ends.
fn has_attribute(rest: &[u8]) -> bool {
    rest.iter()
        .find(|&&c| !c.is_ascii_whitespace() && c != b'/')
        .is_some_and(|&c| c != b'>')
}

/// Whether a tag may hold more than [`MAX_ATTRIBUTES`] attributes, or `s` more than one `<html>`
/// tag with attributes, which the parser gathers on one element. Every `<` is taken as a possible
/// tag, so nothing the parser's context changes can hide one; one pass follows them all at once. A
/// comment or script that looks like such a tag is refused too.
fn too_many_attributes(s: &str) -> bool {
    let b = s.as_bytes();
    // the states some possible tag is in, one bit each, and the most attributes of any such tag
    let mut live = 0u32;
    let mut counts = [0; STATES.len()];
    let mut html_tags = 0;
    let mut i = 0;
    while let Some(&c) = b.get(i) {
        let (was, old) = (live, counts);
        live = 0;
        let mut rest = was;
        while rest != 0 {
            let from = rest.trailing_zeros() as usize;
            rest &= rest - 1;
            let Some(to) = step(STATES[from], c) else {
                continue;
            };
            let count = old[from] + usize::from(starts_name(STATES[from], to));
            if count > MAX_ATTRIBUTES {
                return true;
            }
            let to = to as usize;
            counts[to] = if live & (1 << to) == 0 {
                count
            } else {
                counts[to].max(count)
            };
            live |= 1 << to;
        }
        if c.is_ascii_alphabetic() && (b[..i].ends_with(b"<") || b[..i].ends_with(b"</")) {
            live |= 1 << Attr::TagName as usize;
            counts[Attr::TagName as usize] = 0;
        }
        if c == b'<'
            && b.get(i + 1..i + 5)
                .is_some_and(|n| n.eq_ignore_ascii_case(b"html"))
            && b.get(i + 5)
                .is_some_and(|&c| c.is_ascii_whitespace() || c == b'/' || c == b'>')
            && has_attribute(&b[i + 5..])
        {
            html_tags += 1;
            if html_tags > 1 {
                return true;
            }
        }
        i += 1;
        // with no possible tag open, nothing matters before the next `<`
        if live == 0 && c != b'<' && !b[..i].ends_with(b"</") {
            let text = &b[i..];
            i += text.iter().position(|&c| c == b'<').unwrap_or(text.len());
        }
    }
    false
}

/// The length of the comment or declaration opening `rest`, or `None` if it opens neither.
fn skipped(rest: &str) -> Option<usize> {
    if rest.starts_with("<!--") {
        // the first `>` after `--` or `--!`; `<!-->` closes itself, `<!--!>` does not
        let end = rest.match_indices('>').map(|(n, _)| n).find(|&n| {
            let head = &rest[..n];
            head.ends_with("--") || (n >= 7 && head.ends_with("--!"))
        });
        Some(end.map_or(rest.len(), |n| n + 1))
    } else if rest.starts_with("<!")
        || rest.starts_with("<?")
        // `</` before anything but a letter is a comment too
        || (rest.starts_with("</") && !rest.as_bytes().get(2).is_some_and(u8::is_ascii_alphabetic))
    {
        Some(rest.find('>').map_or(rest.len(), |n| n + 1))
    } else {
        None
    }
}

/// The offset of the `</name` ending a raw-text element whose content starts at `from`.
fn raw_end(s: &str, from: usize, name: &str) -> Option<usize> {
    s[from..]
        .match_indices("</")
        .map(|(n, _)| from + n)
        .find(|&at| {
            let b = &s.as_bytes()[at + 2..];
            b.get(..name.len())
                .is_some_and(|n| n.eq_ignore_ascii_case(name.as_bytes()))
                && b.get(name.len())
                    .is_some_and(|&c| c.is_ascii_whitespace() || c == b'/' || c == b'>')
        })
}

/// Calls `f` with each tag, skipping what the HTML parser would not read as a tag.
fn for_each_tag<'a>(s: &'a str, mut f: impl FnMut(&Tag<'a>)) {
    let b = s.as_bytes();
    let mut i = 0;
    // Inside SVG or MathML the raw-text elements hold ordinary markup.
    let mut foreign = false;
    while let Some(at) = s[i..].find('<') {
        let start = i + at;
        if let Some(n) = skipped(&s[start..]) {
            i = start + n;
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
        let Some((gt, slash, attributes)) = tag_end(b, j) else {
            return;
        };
        let self_closed = !closing && slash;
        f(&Tag {
            end: gt + 1,
            name,
            closing,
            self_closed,
            attributes,
        });
        i = gt + 1;
        foreign |= name.eq_ignore_ascii_case("svg") || name.eq_ignore_ascii_case("math");
        if !closing && !self_closed && !foreign {
            if name.eq_ignore_ascii_case("plaintext") {
                return;
            }
            if RAW_TEXT.iter().any(|r| r.eq_ignore_ascii_case(name)) {
                match raw_end(s, i, name) {
                    Some(end) => i = end,
                    None => return,
                }
            }
        }
    }
}

fn is_void(name: &str) -> bool {
    VOID.iter().any(|v| v.eq_ignore_ascii_case(name))
}

fn is_formatting(name: &str) -> bool {
    FORMATTING.iter().any(|f| f.eq_ignore_ascii_case(name))
}

/// `s` with each self-closed non-void element written as an open and close pair, as HTML needs.
pub fn expand_self_closed(s: &str) -> Cow<'_, str> {
    let mut out = String::new();
    let mut copied = 0;
    for_each_tag(s, |t| {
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

/// Whether `s` is unsafe to parse: nested deeper than [`MAX_DEPTH`], with more than
/// [`MAX_FORMATTING`] formatting elements or [`MAX_FORMATTING_ATTRIBUTES`] of their attributes
/// open, with end tags that match no innermost element, or with [`too_many_attributes`].
/// A cheap first look, which some markup deceives; [`parse`] also limits the parse itself.
fn too_deep(s: &str) -> bool {
    let expanded = expand_self_closed(s);
    if too_many_attributes(&expanded) {
        return true;
    }
    // each open element's name, and its attributes if it is a formatting element
    let mut open: Vec<(&str, usize)> = Vec::new();
    let mut unsafe_to_parse = false;
    for_each_tag(&expanded, |t| {
        if unsafe_to_parse || is_void(t.name) {
        } else if t.closing {
            unsafe_to_parse = !open
                .pop()
                .is_some_and(|(o, _)| o.eq_ignore_ascii_case(t.name));
        } else if !t.self_closed {
            let formatting = is_formatting(t.name);
            open.push((t.name, if formatting { t.attributes } else { 0 }));
            unsafe_to_parse = open.len() > MAX_DEPTH
                || (formatting
                    && (open.iter().filter(|(o, _)| is_formatting(o)).count() > MAX_FORMATTING
                        || open.iter().map(|(_, n)| n).sum::<usize>() > MAX_FORMATTING_ATTRIBUTES));
        }
    });
    unsafe_to_parse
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
    fn many_comments_are_scanned_in_linear_time() {
        let s = "<!---->".repeat(40_000);
        let start = std::time::Instant::now();
        assert!(!too_deep(&s));
        assert!(start.elapsed().as_secs() < 2, "{:?}", start.elapsed());
    }

    #[test]
    fn comments_end_where_the_parser_ends_them() {
        let divs = "<div>".repeat(MAX_DEPTH + 1);
        for open in ["<!-->", "<!--->", "<!---->", "<!-- a --!>", "<!-- > -->"] {
            assert!(too_deep(&format!("{open}{divs}")), "{open}");
        }
        for open in ["<!--!>", "<!--->x<!--"] {
            let _ = too_deep(&format!("{open}{divs}"));
        }
        assert!(!too_deep(&format!("<!--!>{divs}-->")));
    }

    #[test]
    fn stacked_formatting_elements_are_unsafe() {
        let nest = |n: usize| {
            let open: String = (0..n).map(|i| format!("<B id={i}>")).collect();
            format!("<p>{open}{}</p>", "</b>".repeat(n))
        };
        assert!(!too_deep(&nest(MAX_FORMATTING)));
        assert!(too_deep(&nest(MAX_FORMATTING + 1)));
        assert!(!too_deep(&"<a><i></i></a>".repeat(100)));
    }

    #[test]
    fn attributes_on_open_formatting_elements_are_bounded_together() {
        let nest = |per_tag: usize| {
            let open = format!("<b{}>", " a".repeat(per_tag)).repeat(MAX_FORMATTING);
            format!("<p>{open}<p>x</p>{}</p>", "</b>".repeat(MAX_FORMATTING))
        };
        assert!(!too_deep(&nest(MAX_FORMATTING_ATTRIBUTES / MAX_FORMATTING)));
        assert!(too_deep(&nest(
            MAX_FORMATTING_ATTRIBUTES / MAX_FORMATTING + 1
        )));
        // closed ones are not reopened, and other elements are not copied
        assert!(!too_deep(&"<a href title>x</a>".repeat(1000)));
        assert!(!too_deep(&format!(
            "{}x{}",
            "<span a b c d>".repeat(100),
            "</span>".repeat(100)
        )));
    }

    #[test]
    fn a_tag_with_very_many_attributes_is_unsafe() {
        let attrs: String = (0..1000).map(|i| format!(" a{i}")).collect();
        for s in [
            format!("<p{attrs}>x</p>"),
            format!("<p></p{attrs}>"),
            format!("<style><a b='</style><p{attrs}>"),
        ] {
            assert!(too_deep(&s), "{}", &s[..24]);
        }
    }

    #[test]
    fn attributes_are_counted_per_tag() {
        let tag = |n: usize, attr: &str| format!("<p{}>x</p>", attr.repeat(n));
        for attr in [" a", " a=1", r#" a="b c > d""#, " a = 'b'", "/a", r#"a="""#] {
            let attr = format!(" {attr}");
            assert!(!too_deep(&tag(MAX_ATTRIBUTES, &attr)), "{attr}");
            assert!(too_deep(&tag(MAX_ATTRIBUTES + 1, &attr)), "{attr}");
        }
        assert!(!too_deep(&"<p a b c>x</p>".repeat(MAX_ATTRIBUTES)));
        assert!(!too_deep(&format!("<p>{}</p>", "1 < 2 word ".repeat(1000))));
        assert!(!too_deep(&format!(r#"<p t="{}">x</p>"#, "w ".repeat(1000))));
    }

    #[test]
    fn repeated_html_tags_are_unsafe() {
        assert!(!too_deep("<html a=1><p>x</p></html>"));
        assert!(too_deep("<html a=1><HTML b=2>"));
        assert!(too_deep("<html/a><html\n\n b>"));
    }

    #[test]
    fn html_tags_without_attributes_add_nothing_to_merge() {
        assert!(!too_deep(
            "<!-- <html> and <html/> --><html a=1><p>x</p></html>"
        ));
        assert!(!too_deep(&"<html ><html />".repeat(100)));
    }

    #[test]
    fn xmp_content_is_text_not_tags() {
        let bs = " a".repeat(MAX_FORMATTING_ATTRIBUTES + 1);
        assert!(too_deep(&format!("<xmp><style></xmp><b{bs}>x</b>")));
        assert!(!too_deep(&format!(
            "<xmp>{}</xmp>",
            "<div>".repeat(MAX_DEPTH + 1)
        )));
    }

    #[test]
    fn unfinished_markup_does_not_panic() {
        for s in [
            "<", "</", "<a", "<a x='", "<a x=", "<!--", "<!-->", "<style>", "é<é>é",
        ] {
            let _ = (expand_self_closed(s), too_deep(s));
        }
    }

    #[test]
    fn depth_cannot_be_hidden_from_the_guard() {
        let divs = "<div>".repeat(MAX_DEPTH + 1);
        for s in [
            "<div></x>".repeat(MAX_DEPTH + 1),
            format!("<p a'>{divs}"),
            format!("<![CDATA[>{divs}]]>"),
            format!("<!-- --!>{divs}"),
            format!("<style><!--</style>{divs}"),
            format!("<textarea><a b='</textarea>{divs}"),
            "<p><b></p>".repeat(MAX_DEPTH + 1),
            format!("<svg><style>{}", "<g>".repeat(MAX_DEPTH + 1)),
            format!("</<xmp>{divs}"),
            format!("</ <style>{divs}"),
            format!("</\0<textarea>{divs}"),
        ] {
            assert!(too_deep(&s), "{}", &s[..24]);
        }
        assert!(!too_deep(&format!("<style>{divs}</style>")));
    }
}
