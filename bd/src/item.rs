//! Turn one definition into the fields we index and display.
use crate::{markup, text};
use anyhow::{anyhow, Result};
use scraper::node::Element;
use scraper::{ElementRef, Html, Node, Selector};

const SUBTITLE_MAX_CHARS: usize = 300;
/// Only the start of an entry is parsed for the result line (entries reach 450 KB).
const DISPLAY_PARSE_MAX_BYTES: usize = 32 * 1024;
/// The Text View shows the whole entry, up to this much source.
const TEXT_PARSE_MAX_BYTES: usize = 512 * 1024;
const BLOCK_TAGS: [&str; 9] = ["div", "p", "br", "li", "tr", "h1", "h2", "h3", "d:entry"];
const PARAGRAPH_CLASSES: [&str; 8] = [
    "hg",
    "se1",
    "subEntry",
    "subEntryBlock",
    "etym",
    "x_xoLblBlk",
    "feature",
    "feature-caption",
];
const LINE_CLASSES: [&str; 5] = ["posg", "se2", "se3", "feature-title", "list"];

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
    inflections: Selector,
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
            inflections: parse(".infg .inf")?,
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

/// The DOM of `source`, or `None` when it nests too deep to parse in reasonable time.
fn parse(source: &str) -> Option<Html> {
    let source = markup::expand_self_closed(source);
    (!markup::too_deep(&source)).then(|| Html::parse_fragment(&source))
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

/// The text of markup too deep for a DOM: tags, comments, scripts and styles removed, a line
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
/// "runs", "running" and the past "ran" in separate groups, with pronunciations beside them).
/// An entry whose groups carry no `.inf` keeps the first group's text.
fn inflections(sel: &Sel, doc: &Html) -> String {
    let forms: Vec<String> = doc
        .select(&sel.inflections)
        .map(|e| visible_text(e).trim().to_string())
        .filter(|f| !f.is_empty())
        .collect();
    if !forms.is_empty() {
        return forms.join(", ");
    }
    doc.select(&sel.forms)
        .next()
        .map(visible_text)
        .unwrap_or_default()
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

/// Plain text of a definition page for Alfred's Text View, one sense per line.
pub fn plain_text(page: &str) -> String {
    let page = text::prefix_bytes(page, TEXT_PARSE_MAX_BYTES);
    let raw = parse(page).map_or_else(|| tag_stripped(page), |doc| lines_of(&doc));
    let mut out = String::new();
    let mut gap = false;
    for line in raw.split('\n') {
        let line = line.split_whitespace().collect::<Vec<_>>().join(" ");
        if line.is_empty() {
            gap = !out.is_empty();
        } else {
            if gap {
                out.push('\n');
                gap = false;
            }
            out.push_str(&line);
            out.push('\n');
        }
    }
    out
}

/// The page's text with the line breaks its markup implies.
fn lines_of(doc: &Html) -> String {
    let mut raw = String::new();
    for node in doc.root_element().descendants() {
        match node.value() {
            Node::Text(t) if !is_code(node.parent().map(|p| p.value())) => {
                // a whitespace-only node is source formatting; a newline inside text separates words
                let blank = t.trim().is_empty();
                raw.extend(t.chars().filter(|&c| !(blank && c == '\n')).map(|c| {
                    if c == '\n' {
                        ' '
                    } else {
                        c
                    }
                }));
            }
            Node::Element(e) => raw.push_str(break_before(e)),
            _ => {}
        }
    }
    raw
}

fn is_script(e: &Element) -> bool {
    matches!(e.name(), "style" | "script")
}

/// What the entry's markup implies before an element: a blank line before headwords and sections,
/// a line break before senses, a space between adjacent pronunciations.
fn break_before(e: &Element) -> &'static str {
    let has = |names: &[&str]| e.classes().any(|c| names.contains(&c));
    if has(&PARAGRAPH_CLASSES) {
        "\n\n"
    } else if BLOCK_TAGS.contains(&e.name())
        || has(&LINE_CLASSES)
        || (has(&["msDict"]) && !has(&["t_first"]))
    {
        "\n"
    } else if has(&["ph"]) {
        " "
    } else {
        ""
    }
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
    fn plain_text_puts_each_sense_on_its_own_line() {
        let page = "<body><d:entry d:title=\"happy\"><span class=\"hg\"><span class=\"hw\">hap<span class=\"hsb\">\n</span>py </span></span>\n<span class=\"sg\"><span class=\"se1\"><span class=\"pos\">adjective </span>\n<span class=\"se2\"><span class=\"sn\"> 1 </span><span class=\"df\">feeling   pleasure</span></span><span class=\"se2\"><span class=\"sn\"> 2 </span><span class=\"df\">fortunate</span></span></span></span></d:entry></body>";
        assert_eq!(
            plain_text(page),
            "happy\n\nadjective\n1 feeling pleasure\n2 fortunate\n"
        );
    }

    #[test]
    fn plain_text_keeps_a_sense_number_with_its_first_definition() {
        let page = "<span class=\"hg\">happy<span class=\"ph t_respell\">ˈhapē</span><span class=\"ph t_IPA\">ˈhæpi</span></span><span class=\"se2\"><span class=\"sn\">1 </span><span class=\"msDict t_first\">pleased</span><span class=\"msDict t_subsense\">• glad</span></span><span class=\"x_xoLblBlk tg_etym\">ORIGIN</span><span class=\"etym\">Middle English</span>";
        assert_eq!(
            plain_text(page),
            "happy ˈhapē ˈhæpi\n1 pleased\n• glad\n\nORIGIN\n\nMiddle English\n"
        );
    }

    #[test]
    fn plain_text_puts_list_items_and_captions_on_their_own_lines() {
        let page = "<span class=\"feature t_wordLinks\"><span class=\"feature-title\">WORD LINKS </span><span class=\"feature-body\"><span class=\"list\"><span class=\"item\"><span class=\"xr\">tribo-</span>: <br/>related prefix</span></span><span class=\"list\"><span class=\"item\">tribology: <br/>study of friction</span></span></span><span class=\"feature-caption\">Word Links sections</span></span>";
        assert_eq!(
            plain_text(page),
            "WORD LINKS\ntribo-:\nrelated prefix\ntribology:\nstudy of friction\n\nWord Links sections\n"
        );
    }

    #[test]
    fn plain_text_treats_a_newline_between_words_as_a_space() {
        assert_eq!(
            plain_text("<p>line one\nline two</p>"),
            "line one line two\n"
        );
        assert_eq!(plain_text("<span>a</span>\n<span>b</span>"), "ab\n");
    }

    #[test]
    fn plain_text_drops_script_and_style_text() {
        assert_eq!(
            plain_text("<style>.x{}</style><p>hi</p><script>var a;</script>"),
            "hi\n"
        );
    }

    #[test]
    fn plain_text_ignores_markup_only_input_and_cuts_huge_pages_safely() {
        assert_eq!(plain_text("<div><br></div>"), "");
        let big = format!("<p>a</p><p>{}</p>", "é".repeat(TEXT_PARSE_MAX_BYTES));
        assert!(plain_text(&big).starts_with("a\n"));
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
        assert_eq!(plain_text(d), "body real def\n");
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
        assert_eq!(plain_text(&d), "deep & 1 < 2\nsense\n");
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
        assert_eq!(crate::index::MAGIC, b"BDIDX006");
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
