//! Rebuilds third-party dictionary markup from an allowlist, so a cached page is inert.
use crate::markup::{expand_self_closed, parse};
use scraper::node::Element;
use scraper::{Html, Node};
use std::borrow::Cow;

/// Elements written out; any other element is replaced by its (sanitized) children.
const KEEP: &[&str] = &[
    "a",
    "abbr",
    "address",
    "article",
    "aside",
    "b",
    "bdi",
    "bdo",
    "big",
    "blockquote",
    "br",
    "caption",
    "center",
    "cite",
    "code",
    "col",
    "colgroup",
    "data",
    "dd",
    "del",
    "details",
    "dfn",
    "div",
    "dl",
    "dt",
    "em",
    "figcaption",
    "figure",
    "font",
    "footer",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "header",
    "hr",
    "i",
    "img",
    "ins",
    "kbd",
    "li",
    "main",
    "mark",
    "nav",
    "ol",
    "p",
    "pre",
    "q",
    "rp",
    "rt",
    "ruby",
    "s",
    "samp",
    "section",
    "small",
    "span",
    "strike",
    "strong",
    "style",
    "sub",
    "summary",
    "sup",
    "table",
    "tbody",
    "td",
    "tfoot",
    "th",
    "thead",
    "time",
    "tr",
    "tt",
    "u",
    "ul",
    "var",
    "wbr",
];
/// Elements removed together with everything inside them.
const DROP: &[&str] = &[
    "applet", "audio", "base", "button", "embed", "form", "frame", "frameset", "iframe", "input",
    "link", "math", "meta", "noembed", "noframes", "noscript", "object", "portal", "script",
    "select", "source", "svg", "template", "title", "track", "video",
];
const VOID: &[&str] = &["br", "col", "hr", "img", "wbr"];
/// Attributes kept on any element, besides `d:*`, `data-*` and `aria-*`; `as`, `highlight` and
/// `layout` are ones `dict-entry.css` selects on.
const ATTRS: &[&str] = &[
    "align",
    "alt",
    "as",
    "class",
    "color",
    "colspan",
    "dir",
    "face",
    "height",
    "highlight",
    "id",
    "lang",
    "layout",
    "open",
    "role",
    "rowspan",
    "scope",
    "size",
    "start",
    "style",
    "title",
    "type",
    "valign",
    "value",
    "width",
    "xml:lang",
    "xmlns:d",
];

/// The definition as markup that runs no script, loads nothing and links only to the web.
pub fn sanitize(html: &[u8]) -> String {
    let source = String::from_utf8_lossy(html);
    let source = expand_self_closed(&source);
    match parse(&source) {
        Some(doc) => serialize(&doc),
        None => format!("<p style=\"white-space:pre-wrap\">{}</p>", as_text(&source)),
    }
}

/// A name that cannot end a tag or start another attribute.
fn is_plain_name(name: &str) -> bool {
    name.bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b))
}

fn is_kept(name: &str) -> bool {
    KEEP.contains(&name) || (name.starts_with("d:") && is_plain_name(name))
}

// an explicit stack, so no depth of nesting can exhaust the call stack
fn serialize(doc: &Html) -> String {
    let mut out = String::new();
    // (node, whether only its end tag is left to write)
    let mut stack = vec![(doc.tree.root(), false)];
    while let Some((node, end)) = stack.pop() {
        match node.value() {
            Node::Element(e) if end => {
                out.push_str("</");
                out.push_str(e.name());
                out.push('>');
                continue;
            }
            Node::Element(e) if DROP.contains(&e.name()) => continue,
            Node::Element(e) if is_kept(e.name()) => {
                open_tag(&mut out, e);
                if !VOID.contains(&e.name()) {
                    stack.push((node, true));
                }
            }
            Node::Text(t) => {
                let in_style = node
                    .parent()
                    .and_then(|p| p.value().as_element())
                    .is_some_and(|e| e.name() == "style");
                if in_style {
                    // a CSS escape: style text can never close its element
                    out.push_str(&t.replace('<', "\\3C "));
                } else {
                    escape(&mut out, t);
                }
            }
            _ => {}
        }
        stack.extend(node.children().rev().map(|child| (child, false)));
    }
    out
}

fn open_tag(out: &mut String, e: &Element) {
    let tag = e.name();
    out.push('<');
    out.push_str(tag);
    for (name, value) in e.attrs() {
        let Some(value) = allowed(tag, name, value) else {
            continue;
        };
        out.push(' ');
        out.push_str(name);
        out.push_str("=\"");
        escape(out, &value);
        out.push('"');
    }
    out.push('>');
}

/// The value to write for attribute `name` of `tag`, or `None` to drop the attribute.
fn allowed<'a>(tag: &str, name: &str, value: &'a str) -> Option<Cow<'a, str>> {
    let starts = |v: &str, p: &str| {
        v.get(..p.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(p))
    };
    match name {
        "href" if tag == "a" => {
            let v = value.trim_matches(|c: char| c <= ' ');
            // `x-dictionary:` only opens Dictionary.app, on a deliberate click
            (v.starts_with('#')
                || ["http://", "https://", "x-dictionary:"]
                    .iter()
                    .any(|p| starts(v, p)))
            .then_some(Cow::Borrowed(v))
        }
        "src" if tag == "img" => starts(value, "data:").then_some(Cow::Borrowed(value)),
        _ => (is_plain_name(name)
            && (ATTRS.contains(&name)
                || ["d:", "data-", "aria-"].iter().any(|p| name.starts_with(p))))
        .then_some(Cow::Borrowed(value)),
    }
}

/// Append `text` safe for element content and double-quoted attribute values.
fn escape(out: &mut String, text: &str) {
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            c => out.push(c),
        }
    }
}

/// The text of markup too deep to parse: tags, comments, script and style removed, one pass.
/// Entities stay as written; no `<` or `>` survives.
fn as_text(s: &str) -> String {
    let lower = s.to_ascii_lowercase();
    let mut out = String::new();
    let mut i = 0;
    while let Some(c) = s[i..].chars().next() {
        let rest = &lower[i..];
        if rest.starts_with("<!--") {
            i += rest.find("-->").map_or(rest.len(), |n| n + 3);
        } else if c == '<'
            && rest[1..].starts_with(|n: char| n.is_ascii_alphabetic() || "/!?".contains(n))
        {
            let mut quote = None;
            let end = rest.bytes().position(|b| {
                match quote {
                    Some(q) if b == q => quote = None,
                    Some(_) => {}
                    None if b == b'"' || b == b'\'' => quote = Some(b),
                    None => return b == b'>',
                }
                false
            });
            i += end.map_or(rest.len(), |n| n + 1);
            let name: String = rest[1..]
                .trim_start_matches('/')
                .chars()
                .take_while(char::is_ascii_alphanumeric)
                .collect();
            if ["br", "div", "p", "li", "tr"].contains(&name.as_str()) && !out.ends_with('\n') {
                out.push('\n');
            }
            if !rest.starts_with("</") && (name == "script" || name == "style") {
                i += lower[i..]
                    .find(&format!("</{name}"))
                    .unwrap_or(lower.len() - i);
            }
        } else {
            match c {
                '<' => out.push_str("&lt;"),
                '>' => out.push_str("&gt;"),
                c => out.push(c),
            }
            i += c.len_utf8();
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clean(s: &str) -> String {
        sanitize(s.as_bytes())
    }

    /// Every element and attribute a browser would see in `page` is harmless.
    fn assert_inert(page: &str) {
        let doc = Html::parse_fragment(page);
        for node in doc.tree.root().descendants() {
            let Some(e) = node.value().as_element() else {
                continue;
            };
            assert!(
                e.name() == "html" || is_kept(e.name()),
                "element {} in {page}",
                e.name()
            );
            for (k, v) in e.attrs() {
                assert!(!k.starts_with("on"), "{k} in {page}");
                if k == "href" {
                    assert!(
                        v.starts_with('#')
                            || v.starts_with("http")
                            || v.starts_with("x-dictionary:"),
                        "{v} in {page}"
                    );
                }
                if k == "src" {
                    assert!(v.starts_with("data:"), "{v} in {page}");
                }
            }
        }
    }

    #[test]
    fn hostile_markup_comes_out_inert() {
        for hostile in [
            "<script>fetch(1)</script>",
            "<SCRIPT SRC=//evil/x.js></SCRIPT>",
            "<script/>after",
            "<img src=\"https://evil/?w\" onerror=alert(1)>",
            "<IMG SRC=x ONERROR='a()'>",
            "<meta http-equiv=\"refresh\" content=\"0;url=https://evil\">",
            "<link rel=stylesheet href=https://evil/c.css><base href=https://evil/>",
            "<iframe src=https://evil></iframe><frame src=x><object data=x><embed src=x></object>",
            "<form action=https://evil><input name=p><button formaction=x>go</button></form>",
            "<svg onload=a()><a xlink:href=alfred://x>s</a><style><img src=x onerror=a()></style></svg>",
            "<math><mtext><table><mglyph><style><img src=x onerror=a()>",
            "<noscript><p title=\"</noscript><img src=x onerror=a()>\"></noscript>",
            "<template><script>a()</script></template>",
            "<audio src=x autoplay></audio><video><source onerror=a()></video>",
            "<style></style><script>a()</script>",
            "<style>a{}</style\t><script>a()</script>",
            "<style><!--</style><script>a()</script>-->",
            "<!-- --!><script>a()</script> -->",
            "<!--><script>a()</script>-->",
            "<![CDATA[><script>a()</script>]]>",
            "<title></title><script>a()</script>",
            "<title><img src=x onerror=a()></title>",
            "<textarea></textarea><img src=x onerror=a()>",
            "<xmp><img src=x onerror=a()></xmp>",
            "<plaintext><script>a()</script>",
            "<p title='\"><script>a()</script>'>q</p>",
            "<p title=\"&quot;&gt;&lt;script&gt;\">q</p>",
            "<p a\"<b=1 on<x=2 onclick = a()>q</p>",
            "<div<script>x</div>",
            "<d:entry onload=a()><d:x\"y onclick=1>k</d:entry>",
            "<image src=https://evil/a.png>",
            "<img srcset=\"https://evil/a 1x\">",
            "<table background=https://evil/a><tr><td>c</table>",
            "<div><script>never closed",
            "<a href=\"x",
        ] {
            let page = clean(hostile);
            assert_inert(&page);
            assert!(!page.to_ascii_lowercase().contains("<script"), "{page}");
        }
    }

    #[test]
    fn only_web_and_fragment_links_and_data_images_stay() {
        for bad in [
            "alfred://runtrigger/x",
            "smb://evil/share",
            "file:///Applications/Calculator.app",
            "javascript:a()",
            "&#106;avascript:a()",
            "java\tscript:a()",
            "//evil/x",
            "HTTPx://evil",
            "page.html",
        ] {
            assert_eq!(
                clean(&format!("<a href=\"{bad}\">l</a>")),
                "<a>l</a>",
                "{bad}"
            );
            assert_eq!(clean(&format!("<img src=\"{bad}\">")), "<img>", "{bad}");
        }
        for good in [
            "#s1",
            "http://a.example/",
            "HTTPS://a.example/?q=1",
            "x-dictionary:r:abc",
        ] {
            assert!(clean(&format!("<a href=\"{good}\">l</a>")).contains(good));
        }
        assert_eq!(
            clean("<img src=\"data:image/png;base64,AA==\">"),
            "<img src=\"data:image/png;base64,AA==\">"
        );
    }

    #[test]
    fn dictionary_markup_survives() {
        let entry = "<d:entry xmlns:d=\"http://www.apple.com/DTDs/DictionaryService-1.0.rng\" id=\"e1\" d:title=\"Q &amp; A\" class=\"entry\"><span d:def=\"1\" class=\"df\">a &lt;b&gt; c</span><br><style>.a > b::after{content:\"x\"}</style></d:entry>";
        let page = clean(entry);
        for kept in [
            "<d:entry ",
            "d:title=\"Q &amp; A\"",
            "id=\"e1\"",
            "class=\"entry\"",
            "d:def=\"1\"",
            "a &lt;b&gt; c</span><br><style>.a > b::after{content:\"x\"}</style></d:entry>",
        ] {
            assert!(page.contains(kept), "{kept} missing from {page}");
        }
        assert_eq!(clean(&page), page);
        // self-closed XML elements do not swallow what follows
        assert_eq!(
            clean("<script src=x /><p>body</p><d:index d:value=\"a\"/>"),
            "<p>body</p><d:index d:value=\"a\"></d:index>"
        );
        assert_eq!(
            clean("<custom>kept <b>text</b></custom>"),
            "kept <b>text</b>"
        );
    }

    #[test]
    fn a_respelling_is_hidden_where_the_ipa_follows_it() {
        let css = include_str!("../../dict-entry.css");
        assert!(css.contains("span.ph.t_respell:has(+ span.ph.t_IPA)\n{\n\t  display: none;"));
        let page = clean(
            r#"<span class="pr"><span class="ph t_respell">ran</span><span class="ph t_IPA">ræn</span></span>"#,
        );
        assert!(page.contains(r#"class="ph t_respell""#) && page.contains(r#"class="ph t_IPA""#));
    }

    #[test]
    fn attributes_the_stylesheet_selects_on_survive() {
        let css = include_str!("../../dict-entry.css");
        for part in css.split('[').skip(1) {
            let Some((name, _)) = part.split_once('=') else {
                continue;
            };
            let name = name.replace('\\', "");
            let page = clean(&format!("<span {name}=\"v\">t</span>"));
            assert_eq!(page, format!("<span {name}=\"v\">t</span>"), "{name}");
        }
    }

    #[test]
    fn dropped_elements_take_their_contents_with_them() {
        assert_eq!(
            clean("<div>a<script>s</script><form><b>f</b></form><svg><text>g</text></svg></div>"),
            "<div>a</div>"
        );
    }

    #[test]
    fn style_text_cannot_hold_a_closing_tag() {
        let page = clean("<style>a::after{content:'<'}</style>");
        assert_eq!(page, "<style>a::after{content:'\\3C '}</style>");
    }

    #[test]
    fn markup_nested_too_deep_becomes_escaped_text() {
        let deep = format!(
            "{}a &amp; b 1 < 2 > 0<script>bad()</SCRIPT><!-- c --><p t='>'>é",
            "<div>".repeat(crate::markup::MAX_DEPTH + 1)
        );
        let page = clean(&deep);
        assert_inert(&page);
        assert!(!page.contains("<div") && !page.contains("bad"), "{page}");
        assert!(page.contains("a &amp; b 1 &lt; 2 &gt; 0\né"), "{page}");
        for s in ["<", "</", "<a x='", "<!--", "<style>", "é<é"] {
            let _ = as_text(s);
        }
    }

    #[test]
    fn depth_the_scan_cannot_see_is_refused_by_the_parse() {
        let n = crate::markup::MAX_DEPTH;
        let (open, close) = ("<div>".repeat(200), "</div>".repeat(200));
        for s in [
            // `</<` opens a comment to the next `>`
            "<div></</div>".repeat(4 * n),
            // void names are ordinary elements inside SVG and MathML
            format!("<svg>{}", "<link>".repeat(4 * n)),
            // "</script>" does not end a double-escaped script
            format!("{open}<script><!--<script></script>{close}--><script></script>").repeat(6),
            // HTML after SVG still reads a style as text
            format!("<svg></svg>{open}<style><!--</style>").repeat(6),
            // `xmp` text read as a `<plaintext>` tag ends the scan there
            format!("<xmp><plaintext></xmp>{}", "<div>".repeat(4 * n)),
        ] {
            let out = sanitize(s.as_bytes());
            assert!(
                out.starts_with("<p style=\"white-space:pre-wrap\">"),
                "{}",
                &s[..24]
            );
        }
    }
}
