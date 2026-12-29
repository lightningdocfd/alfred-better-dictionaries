//! Turn one definition into the fields we index and display.
use crate::{markup, text};
use anyhow::{anyhow, Result};
use scraper::node::Element;
use scraper::{ElementRef, Html, Node, Selector};
use std::ops::Range;

const SUBTITLE_MAX_CHARS: usize = 300;
/// Only the start of an entry is parsed for the result line (entries reach 450 KB).
const DISPLAY_PARSE_MAX_BYTES: usize = 32 * 1024;
/// Far more than any real entry's inflected forms; bounds what one entry adds to the index.
const FORMS_MAX_BYTES: usize = 16 * 1024;
const BLOCK_TAGS: [&str; 9] = ["div", "p", "br", "li", "tr", "h1", "h2", "h3", "d:entry"];

fn text_of<'a>(it: impl Iterator<Item = &'a str>) -> String {
    it.collect()
}

fn trunc(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// Uppercase hexadecimal encoding of the string’s UTF-8 bytes.
pub fn base16(s: &str) -> String {
    s.bytes().map(|b| format!("{b:02X}")).collect()
}

/// Selectors shared by indexing and result rendering.
#[derive(Debug)]
pub struct Sel {
    def: Selector,
    forms: Selector,
    ipa_solitary: Selector,
    ipa: Selector,
}

impl Sel {
    /// The selectors, parsed once per run.
    pub fn new() -> Result<Self> {
        let parse =
            |s: &str| Selector::parse(s).map_err(|e| anyhow!("invalid selector {s}: {e:?}"));
        Ok(Sel {
            def: parse(r#"[d\:def="1"]"#)?,
            forms: parse(".infg")?,
            ipa_solitary: parse(r#"[d\:prn="IPA solitary"]"#)?,
            ipa: parse(r#"[d\:prn="IPA"]"#)?,
        })
    }
}

/// What the index stores per entry to find it and its definition.
#[derive(Clone, Debug, Default)]
pub struct DocRec {
    pub title: String,
    pub forms: String,
    /// file name of the cached html (`<hex>.html`)
    pub name: String,
    /// position in `defs.pack` of the gzip block holding the definition
    pub off: u64,
    pub len: u64,
    /// the definition within the inflated block
    pub start: u64,
    pub size: u64,
}

/// An entry's result line and pronunciation as [`display`] derives them, computed at index time
/// so a lookup need not parse the definition; `hash` (`text::content_hash` of the definition's
/// bytes in the pack) tells whether they belong to the definition a lookup reads.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Shown {
    pub subtitle: String,
    pub pron: String,
    pub hash: u64,
}

/// The hash an index stores for a result line: `def_hash` (of the definition it was derived
/// from) sealed with the line itself, so damage to either the pack or the stored line shows.
pub fn seal(def_hash: u64, subtitle: &str, pron: &str) -> u64 {
    // 0xFF never occurs in UTF-8, so it separates the two strings unambiguously
    let mut line = Vec::with_capacity(subtitle.len() + 1 + pron.len());
    line.extend_from_slice(subtitle.as_bytes());
    line.push(0xFF);
    line.extend_from_slice(pron.as_bytes());
    def_hash ^ text::content_hash(&line).rotate_left(1)
}

/// A document ready to be added to the index builder.
#[derive(Debug, Default)]
pub struct Prepared {
    pub rec: DocRec,
    /// unique, sorted search terms of the full text
    pub full_terms: Vec<String>,
    pub shown: Shown,
}

/// The DOM of `source`, or `None` when it is unsafe to parse or cannot be parsed in reasonable time.
fn parse(source: &str) -> Option<Html> {
    let source = markup::expand_self_closed(source);
    markup::parse(&source)
}

/// Length of the tag at the start of `rest`, up to its first unquoted `>`.
fn tag_len(rest: &str) -> usize {
    let mut quote = None;
    for (i, b) in rest.bytes().enumerate() {
        match (quote, b) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), _) => {}
            (None, b'"' | b'\'') => quote = Some(b),
            (None, b'>') => return i + 1,
            (None, _) => {}
        }
    }
    rest.len()
}

/// The text of markup unsafe for a DOM: tags, comments, scripts and styles removed, a line
/// break at each block tag, entities decoded.
fn tag_stripped(source: &str) -> String {
    let mut out = String::new();
    let mut rest = source;
    while let Some(at) = rest.find('<') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        if rest.starts_with("<!--") {
            rest = rest.find("-->").map_or("", |n| &rest[n + 3..]);
            continue;
        }
        if !rest[1..].starts_with(|c: char| c.is_ascii_alphabetic() || "/!?".contains(c)) {
            out.push('<');
            rest = &rest[1..];
            continue;
        }
        let (tag, after) = rest.split_at(tag_len(rest));
        rest = after;
        let name = tag[1..].trim_start_matches('/');
        let name = name
            .split(|c: char| c.is_ascii_whitespace() || c == '/' || c == '>')
            .next()
            .unwrap_or("");
        if BLOCK_TAGS.contains(&name) {
            out.push('\n');
        }
        if matches!(name, "script" | "style") && !tag.starts_with("</") && !tag.ends_with("/>") {
            let close = format!("</{name}");
            rest = rest.find(&close).map_or("", |n| &rest[n..]);
        }
    }
    out.push_str(rest);
    text::unescape_entities(&out).into_owned()
}

/// Whether text under `parent` is a script or style sheet.
fn is_code(parent: Option<&Node>) -> bool {
    parent.and_then(Node::as_element).is_some_and(is_script)
}

/// The text inside `e`, without scripts and styles.
fn visible_text(e: ElementRef<'_>) -> String {
    let texts = e.descendants().filter_map(|n| match n.value() {
        Node::Text(t) if !is_code(n.parent().map(|p| p.value())) => Some(&**t),
        _ => None,
    });
    text_of(texts)
}

/// Every inflected form of the entry: each `.inf` inside its `.infg` groups (the dictionary puts
/// "runs", "running" and the past "ran" in separate groups, with pronunciations beside them),
/// including one inside another. An entry whose groups carry no `.inf` keeps the first group's
/// text.
fn inflections(sel: &Sel, doc: &Html) -> String {
    let (text, spans) = inf_spans(doc.root_element());
    let forms = cap_forms(spans.into_iter().map(|span| &text[span]));
    if let Some(forms) = forms {
        return forms;
    }
    let group = doc
        .select(&sel.forms)
        .next()
        .map(visible_text)
        .unwrap_or_default();
    cap_forms(group.split(", ")).unwrap_or_default()
}

/// Where each `.inf` inside an `.infg` has its text, trimmed, in the returned copy of the
/// entry's text; in document order, without the blank ones. Nested ones share that copy, and one
/// walk reads each element's classes once: matching `.infg .inf`, or copying each element's text,
/// is quadratic in hostile markup.
fn inf_spans(root: ElementRef<'_>) -> (String, Vec<Range<usize>>) {
    let mut text = String::new();
    // the trimmed range of `text` each listed element holds
    let mut spans: Vec<(Option<usize>, usize)> = Vec::new();
    // listed elements that have no text yet
    let mut waiting: Vec<usize> = Vec::new();
    // where the latest non-blank text ends
    let mut end = 0;
    // the nodes around this one: its id, `groups` outside it, the span it is listed as
    let mut open: Vec<(_, usize, Option<usize>)> = Vec::new();
    // open `.infg` elements, counted afresh inside a `<template>`, as the selector does
    let mut groups = 0usize;
    for n in root.descendants() {
        let parent = n.parent().map(|p| p.id());
        while let Some(&(id, outer, listed)) = open.last() {
            if Some(id) == parent {
                break;
            }
            open.pop();
            groups = outer;
            if let Some(i) = listed {
                spans[i].1 = end;
                // without text of its own, it must not take the next one's
                waiting.pop_if(|w| *w == i);
            }
        }
        match n.value() {
            Node::Element(e) => {
                let (mut inf, mut group) = (false, false);
                for class in e.classes() {
                    inf |= class == "inf";
                    group |= class == "infg";
                }
                let listed = (inf && groups > 0).then(|| {
                    waiting.push(spans.len());
                    spans.push((None, 0));
                    spans.len() - 1
                });
                open.push((n.id(), groups, listed));
                groups += usize::from(group);
            }
            // a template's content
            Node::Fragment => {
                open.push((n.id(), groups, None));
                groups = 0;
            }
            Node::Text(t) if !is_code(n.parent().map(|p| p.value())) => {
                if !t.trim().is_empty() {
                    let start = text.len() + (t.len() - t.trim_start().len());
                    for i in waiting.drain(..) {
                        spans[i].0 = Some(start);
                    }
                    end = text.len() + t.trim_end().len();
                }
                text.push_str(t);
            }
            _ => {}
        }
    }
    for i in open.into_iter().filter_map(|(.., listed)| listed) {
        spans[i].1 = end;
    }
    let spans = spans
        .into_iter()
        .filter_map(|(start, end)| start.map(|start| start..end))
        .collect();
    (text, spans)
}

/// `forms` joined, leaving out each that no longer fits in [`FORMS_MAX_BYTES`]: a form cut short
/// would be indexed as a whole one. `None` when there are none.
fn cap_forms<S: AsRef<str>>(forms: impl Iterator<Item = S>) -> Option<String> {
    let mut out: Option<String> = None;
    for form in forms {
        let form = form.as_ref();
        let joined = out.get_or_insert_default();
        let comma = if joined.is_empty() { "" } else { ", " };
        if joined.len() + comma.len() + form.len() <= FORMS_MAX_BYTES {
            joined.push_str(comma);
            joined.push_str(form);
        }
    }
    out
}

/// The index record, search terms and result line of one definition.
pub fn prepare(sel: &Sel, word: &str, name: &str, definition: &str) -> Prepared {
    let doc = parse(definition);
    // the result line parses at most a prefix; when that is the whole definition, reuse the tree
    let (subtitle, pron) = match &doc {
        Some(doc) if definition.len() <= DISPLAY_PARSE_MAX_BYTES => display_of(sel, doc),
        _ => display(sel, definition),
    };
    let (fulltext, forms) = match &doc {
        Some(doc) => (visible_text(doc.root_element()), inflections(sel, doc)),
        None => (tag_stripped(definition), String::new()),
    };
    let mut full_terms: Vec<String> = text::tokens(&fulltext)
        .into_iter()
        .filter(|t| text::indexable(t))
        .collect();
    full_terms.sort_unstable();
    full_terms.dedup();
    Prepared {
        rec: DocRec {
            title: word.to_string(),
            forms,
            name: name.to_string(),
            off: 0,
            len: 0,
            start: 0,
            size: 0,
        },
        full_terms,
        shown: Shown {
            subtitle,
            pron,
            hash: text::content_hash(definition.as_bytes()),
        },
    }
}

/// The result line shown under the title, plus the IPA pronunciation (if any).
pub fn display(sel: &Sel, definition: &str) -> (String, String) {
    let definition = text::prefix_bytes(definition, DISPLAY_PARSE_MAX_BYTES);
    match parse(definition) {
        Some(doc) => display_of(sel, &doc),
        None => {
            let line = tag_stripped(definition);
            let line = line.split_whitespace().collect::<Vec<_>>().join(" ");
            (trunc(&line, SUBTITLE_MAX_CHARS), String::new())
        }
    }
}

/// A thesaurus marks only its first synonym as the definition: that synonym's whole group.
fn synonym_group(e: ElementRef<'_>) -> Option<ElementRef<'_>> {
    let has = |e: &Element, class: &str| e.classes().any(|c| c == class);
    if !has(e.value(), "syn") {
        return None;
    }
    e.ancestors()
        .filter_map(ElementRef::wrap)
        .find(|a| has(a.value(), "synGroup"))
}

/// [`display`] of an already parsed definition (prefix).
fn display_of(sel: &Sel, doc: &Html) -> (String, String) {
    let mut snippet = visible_text(doc.root_element());
    if let Some(e) = doc.select(&sel.def).next() {
        snippet = match synonym_group(e) {
            Some(group) => visible_text(group)
                .trim_end_matches(|c: char| c == ',' || c == ';' || c.is_whitespace())
                .to_string(),
            None => visible_text(e),
        };
    }
    let snippet = trunc(&snippet, SUBTITLE_MAX_CHARS);
    let forms = doc
        .select(&sel.forms)
        .next()
        .map(visible_text)
        .unwrap_or_default();
    let mut subtitle = trunc(&format!("{forms}{snippet}"), SUBTITLE_MAX_CHARS);
    let mut pron = String::new();
    let ipa = doc
        .select(&sel.ipa_solitary)
        .next()
        .or_else(|| doc.select(&sel.ipa).next());
    if let Some(e) = ipa {
        pron = visible_text(e)
            .split(',')
            .next()
            .unwrap_or("")
            .trim()
            .to_string();
    }
    if !pron.is_empty() {
        subtitle = format!("[⌘: 🗣] {subtitle}");
    }
    (subtitle, pron)
}

fn is_script(e: &Element) -> bool {
    matches!(e.name(), "style" | "script")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Hash of the fixtures' result lines.
    const GOLDEN: u64 = 0xefc1_93bf_59ba_4710;

    /// The run entry's inflection groups as the New Oxford American Dictionary writes them.
    const RUN: &str = r#"<d:entry d:title="run"><span class="hg"><span class="hw">run</span><span class="infg"><span class="gp tg_infg">(</span><span class="inf">runs</span><span class="gp tg_infg">) </span></span><span class="infg"><span class="gp tg_infg">(</span>, <span class="inf">running </span><span class="pr"> | <span d:prn="IPA" class="ph t_IPA">ˈrənɪŋ</span> |</span><span class="gp tg_infg">) </span></span><span class="infg"><span class="gp tg_infg">(</span><span class="sy">past</span>; <span class="inf">ran </span><span class="pr"> | <span d:prn="IPA" class="ph t_IPA">ræn</span> |</span><span class="gp tg_infg">) </span></span><span class="infg"><span class="gp tg_infg">(</span><span class="sy">past participle</span>; <span class="inf">run </span></span></span><span class="se2">move fast</span></d:entry>"#;

    #[test]
    fn every_inflection_group_is_indexed_without_its_pronunciation() {
        let p = prepare(&Sel::new().unwrap(), "run", "n0.html", RUN);
        let forms = crate::text::tokens(&p.rec.forms);
        assert_eq!(forms, ["runs", "running", "ran", "run"]);
    }

    #[test]
    fn groups_without_inf_spans_keep_their_text() {
        let defn = r#"<d:entry d:title="x"><span class="infg">(exes)</span></d:entry>"#;
        assert_eq!(
            prepare(&Sel::new().unwrap(), "x", "n", defn).rec.forms,
            "(exes)"
        );
    }

    #[test]
    fn nested_inf_spans_do_not_multiply_the_forms() {
        let d = format!(
            r#"<d:entry d:title="x"><span class="infg">{}{}"#,
            r#"<span class="inf">"#.repeat(250),
            "a ".repeat(500)
        );
        let forms = prepare(&Sel::new().unwrap(), "x", "n", &d).rec.forms;
        let whole = "a ".repeat(500);
        assert!(forms.len() <= FORMS_MAX_BYTES);
        assert!(forms.split(", ").all(|f| f == whole.trim_end()));
    }

    #[test]
    fn an_inf_outside_every_group_hides_no_forms() {
        let sel = Sel::new().unwrap();
        let d = r#"<span class="inf">x<span class="infg"><span class="inf">runs</span></span><span class="infg"><span class="inf">ran</span></span></span>"#;
        assert_eq!(prepare(&sel, "run", "n", d).rec.forms, "runs, ran");
    }

    #[test]
    fn forms_deep_outside_every_group_are_read_in_linear_time() {
        let d = format!(
            r#"{}<span class="infg">{}</span>{}"#,
            r#"<span class="inf">"#.repeat(250),
            r#"<b class="inf">a</b>"#.repeat(5_000),
            "</span>".repeat(250)
        );
        let sel = Sel::new().unwrap();
        let start = std::time::Instant::now();
        let p = prepare(&sel, "x", "n", &d);
        assert!(start.elapsed().as_secs() < 5, "{:?}", start.elapsed());
        assert!(p.rec.forms.starts_with("a, a"));
    }

    #[test]
    fn huge_forms_are_cut_between_forms() {
        let sel = Sel::new().unwrap();
        let many = r#"<span class="inf">runs on</span>"#.repeat(4_000);
        let one = format!(r#"<span class="inf">{}</span>"#, "é".repeat(20_000));
        for (inner, whole) in [(many, Some("runs on")), (one, None)] {
            let d = format!(r#"<span class="infg">{inner}</span>"#);
            let forms = prepare(&sel, "x", "n", &d).rec.forms;
            assert!(forms.len() <= FORMS_MAX_BYTES);
            match whole {
                Some(whole) => assert!(!forms.is_empty() && forms.split(", ").all(|f| f == whole)),
                None => assert_eq!(forms, ""),
            }
        }
        // the group's own text, when it has no `.inf`, is bounded too
        let d = format!(r#"<span class="infg">{}</span>"#, "exes ".repeat(10_000));
        let forms = prepare(&sel, "x", "n", &d).rec.forms;
        assert_eq!(forms, "");
    }

    #[test]
    fn many_ancestor_classes_are_read_in_linear_time() {
        // under the parse's limit on white space in one tag ([`markup::parse`])
        let classes: String = (0..15_000).map(|i| format!("c{i} ")).collect();
        let d = format!(
            r#"<span class="{classes}"><span class="infg">{}</span></span>"#,
            r#"<span class="inf">a</span>"#.repeat(30_000)
        );
        let sel = Sel::new().unwrap();
        let start = std::time::Instant::now();
        let p = prepare(&sel, "x", "n", &d);
        assert!(start.elapsed().as_secs() < 5, "{:?}", start.elapsed());
        assert!(p.rec.forms.starts_with("a, a"));
    }

    #[test]
    fn a_nested_inf_is_a_form_of_its_own() {
        let d = r#"<span class="infg"><span class="inf">have <span class="inf">gone</span> </span></span>"#;
        let p = prepare(&Sel::new().unwrap(), "go", "n", d);
        assert_eq!(p.rec.forms, "have gone, gone");
    }

    #[test]
    fn an_inf_without_text_is_no_form() {
        let sel = Sel::new().unwrap();
        for (d, forms) in [
            (r#"<b class="infg">a <b class="inf"></b> b</b>"#, "a  b"),
            (
                r#"<b class="infg"><b class="inf"> </b> (<b class="inf">ran</b>)</b>"#,
                "ran",
            ),
            (r#"<b class="infg"><b class="inf"></b>runs</b>"#, "runs"),
        ] {
            assert_eq!(prepare(&sel, "run", "n", d).rec.forms, forms, "{d}");
        }
    }

    #[test]
    fn a_template_does_not_end_its_group() {
        let sel = Sel::new().unwrap();
        for (d, forms) in [
            (
                r#"<b class="infg"><b class="inf">a<template>x</template>b</b></b>"#,
                "axb",
            ),
            // as with the selector `.infg .inf`, a group does not reach into a template
            (
                r#"<b class="infg"><template><i class="inf">x</i></template><b class="inf">ran</b></b>"#,
                "ran",
            ),
        ] {
            assert_eq!(prepare(&sel, "run", "n", d).rec.forms, forms, "{d}");
        }
    }

    #[test]
    fn a_form_over_the_budget_is_left_out_not_cut() {
        let sel = Sel::new().unwrap();
        let forms = |d: &str| prepare(&sel, "run", "n", d).rec.forms;
        // the cut would fall inside the last word
        let long = format!("{}running", "a;".repeat(FORMS_MAX_BYTES / 2 - 2));
        assert_eq!(forms(&format!(r#"<span class="infg">{long}</span>"#)), "");
        let d = format!(
            r#"<span class="infg"><span class="inf">runs</span><span class="inf">have {long}</span><span class="inf">ran</span></span>"#
        );
        assert_eq!(forms(&d), "runs, ran");
    }

    #[test]
    fn display_reads_only_the_start_of_huge_entries() {
        let sel = Sel::new().unwrap();
        // multi-byte text straddling the cut must not panic
        let filler = "é".repeat(DISPLAY_PARSE_MAX_BYTES);
        let (sub, _) = display(&sel, &format!(r#"<span d:def="1">early</span>{filler}"#));
        assert!(sub.starts_with("early"));
        // a definition beyond the cut is not parsed
        let (sub, _) = display(&sel, &format!(r#"{filler}<span d:def="1">late</span>"#));
        assert!(!sub.contains("late"));
    }

    /// A thesaurus sense as Apple's writes it.
    const SYNONYMS: &str = r#"<d:entry d:title="happy"><span class="synList"><span class="synGroup"><span d:def="1" class="syn">contented<d:def></d:def><span class="gp">, </span></span><span class="syn">cheerful</span><span class="gp">; </span></span><span class="synGroup"><span class="syn">glad</span></span></span></d:entry>"#;

    #[test]
    fn a_thesaurus_line_shows_the_whole_first_synonym_group() {
        assert_eq!(
            display(&Sel::new().unwrap(), SYNONYMS).0,
            "contented, cheerful"
        );
    }

    #[test]
    fn an_empty_pronunciation_offers_no_speech() {
        let sel = Sel::new().unwrap();
        for ipa in ["", "  ", ", later"] {
            let d = format!(r#"<span d:prn="IPA">{ipa}</span><span d:def="1">x</span>"#);
            assert_eq!(
                display(&sel, &d),
                ("x".to_string(), String::new()),
                "{ipa:?}"
            );
        }
    }

    #[test]
    fn words_past_the_start_of_a_long_entry_are_indexed() {
        let d = format!("<p>{} runnable</p>", "word ".repeat(20_000));
        let p = prepare(&Sel::new().unwrap(), "run", "n", &d);
        assert!(p.full_terms.iter().any(|t| t == "runnable"));
    }

    #[test]
    fn long_non_latin_words_are_indexed() {
        let p = prepare(
            &Sel::new().unwrap(),
            "x",
            "n",
            "<p>достопримечательность</p>",
        );
        assert_eq!(p.full_terms, ["достопримечательность"]);
    }

    #[test]
    fn self_closed_tags_scripts_and_styles_leave_only_the_text() {
        let d = r#"<d:entry d:title="x"><script src="x.js"/><title/><style>.a{color:red}</style><p>body </p><script>var v;</script><span d:def="1">real<style>.b{}</style> def</span></d:entry>"#;
        let sel = Sel::new().unwrap();
        let p = prepare(&sel, "x", "n", d);
        assert_eq!(p.full_terms, ["body", "def", "real"]);
        assert_eq!(p.shown.subtitle, "real def");
        assert_eq!(display(&sel, d).0, "real def");
        assert_eq!(
            visible_text(parse(d).unwrap().root_element()),
            "body real def"
        );
    }

    #[test]
    fn an_entry_nested_too_deep_is_read_without_a_dom() {
        let n = markup::MAX_DEPTH + 1;
        // the DOM path would take the line from d:def alone
        let d = format!(
            r#"<d:entry d:title="x"><style>.a{{}}</style><script>var v;</script><!-- no -->{}<p title="a>b">deep &amp; 1 < 2</p><span d:def="1">sense</span>{}</d:entry>"#,
            "<div>".repeat(n),
            "</div>".repeat(n)
        );
        let sel = Sel::new().unwrap();
        let p = prepare(&sel, "x", "n", &d);
        assert_eq!(p.full_terms, ["1", "2", "deep", "sense"]);
        assert_eq!(p.shown.subtitle, "deep & 1 < 2 sense");
        assert_eq!((p.shown.subtitle, p.shown.pron), display(&sel, &d));
        assert!(parse(&d).is_none());
    }

    /// Result-line fixtures: entities, a long definition, an empty one, a pronunciation.
    fn display_fixtures() -> Vec<String> {
        vec![
            r#"<d:entry d:title="a"><span d:def="1">fish &amp; chips &lt;3 &#233;t&#233;</span></d:entry>"#.to_string(),
            format!(r#"<d:entry d:title="b"><span d:def="1">{}</span></d:entry>"#, "long ".repeat(200)),
            String::new(),
            r#"<d:entry d:title="c"><span class="infg">(pl. cs) </span><span d:prn="IPA solitary">siː, sɪ</span><span d:def="1">a letter</span></d:entry>"#.to_string(),
            RUN.to_string(),
            SYNONYMS.to_string(),
            r#"<d:entry d:title="d"><span d:prn="IPA"> </span><span d:def="1">mute</span></d:entry>"#.to_string(),
            r#"<d:entry d:title="e"><script src="x.js"/><style>.a{}</style>shown</d:entry>"#.to_string(),
        ]
    }

    #[test]
    fn display_output_is_pinned() {
        let sel = Sel::new().unwrap();
        let shown = display_fixtures()
            .iter()
            .map(|d| display(&sel, d))
            .collect::<Vec<_>>();
        let hash = text::content_hash(format!("{shown:?}").as_bytes());
        // Stored result lines are trusted while their seal matches, and the seal does not cover
        // this logic: changing the selectors, limits or output means `index::MAGIC` must be
        // bumped in the same change, then this golden value updated.
        // the two change together
        assert_eq!(crate::index::MAGIC, b"BDIDX008");
        assert_eq!(
            hash, GOLDEN,
            "item::display output changed: bump index::MAGIC together with this golden value ({hash:#x}); {shown:?}"
        );
    }

    #[test]
    fn prepare_records_the_line_display_derives() {
        let sel = Sel::new().unwrap();
        let filler = "é".repeat(DISPLAY_PARSE_MAX_BYTES);
        for defn in [
            RUN.to_string(),
            r#"<d:entry d:title="x">plain</d:entry>"#.to_string(),
            // past the cut: the line comes from the prefix only, as at lookup
            format!(
                r#"<d:entry d:title="x"><span d:def="1">early</span>{filler}<span d:prn="IPA">late</span></d:entry>"#
            ),
        ] {
            let p = prepare(&sel, "x", "n", &defn);
            assert_eq!((p.shown.subtitle, p.shown.pron), display(&sel, &defn));
            assert_eq!(p.shown.hash, text::content_hash(defn.as_bytes()));
        }
    }
}
