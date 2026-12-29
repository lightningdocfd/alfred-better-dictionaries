//! The parse itself, stopped when its tree grows too deep. The scan in [`too_deep`] reads tags
//! its own way, so markup can hide depth from it; this counts what the parser really builds.
use std::borrow::Cow;
use std::cell::Cell;

use ego_tree::NodeId;
use html5ever::tendril::{StrTendril, TendrilSink};
use html5ever::tokenizer::TokenizerOpts;
use html5ever::tree_builder::{ElementFlags, NodeOrText, QuirksMode, TreeSink};
use html5ever::{local_name, ns, Attribute, ParseOpts, QualName};
use scraper::{Html, HtmlTreeSink};

use super::{too_deep, MAX_DEPTH};

/// Deepest tree built: over [`MAX_DEPTH`], as implied elements such as `tbody` add levels.
const MAX_TREE_DEPTH: usize = 2 * MAX_DEPTH;

/// Most attributes on one element.
const MAX_ATTRS: usize = 256;

/// Most attributes on an element and its ancestors together: on each formatting tag the parser
/// sorts and compares those of every like element still open.
const MAX_PATH_ATTRS: usize = 2 * MAX_ATTRS;

/// What the element budget allows beyond twice the source, so small entries are not refused.
const SPARE: usize = 64 * 1024;

/// Most bytes that can part attributes (white space, `/`, a quote) fed while the tree
/// stays as it is. A tag reaches the sink only when it ends, and by then the tokenizer has
/// compared each of its names with all the earlier ones. Those bytes inside one long value,
/// comment or table text count too: an inline `data:` image passes up to about 1 MB of base64.
const MAX_QUIET: usize = 16 * 1024;

/// How much is fed to the parser between looks at the limits, which bounds the overshoot.
const CHUNK: usize = 1024;

/// scraper's tree sink, noting when the tree passes a limit.
struct Bounded {
    inner: HtmlTreeSink,
    over: Cell<bool>,
    /// what the elements still to be created may hold (one each, plus their attributes and
    /// values): reopening formatting elements copies them over and over
    spare: Cell<usize>,
    /// whether the tree was added to since the last look
    grew: Cell<bool>,
}

impl Bounded {
    fn check(&self, node: NodeId) {
        if self.over.get() {
            return;
        }
        let html = self.inner.0.borrow();
        let Some(node) = html.tree.get(node) else {
            return;
        };
        let mut attrs = 0;
        for (depth, n) in std::iter::once(node).chain(node.ancestors()).enumerate() {
            attrs += n.value().as_element().map_or(0, |e| e.attrs().count());
            if depth > MAX_TREE_DEPTH || attrs > MAX_PATH_ATTRS {
                self.over.set(true);
                return;
            }
        }
    }
}

impl TreeSink for Bounded {
    type Output = Option<Html>;
    type Handle = NodeId;
    type ElemName<'a> = <HtmlTreeSink as TreeSink>::ElemName<'a>;

    fn finish(self) -> Option<Html> {
        (!self.over.get()).then(|| self.inner.finish())
    }

    fn parse_error(&self, msg: Cow<'static, str>) {
        self.inner.parse_error(msg);
    }

    fn set_quirks_mode(&self, mode: QuirksMode) {
        self.inner.set_quirks_mode(mode);
    }

    fn get_document(&self) -> NodeId {
        self.inner.get_document()
    }

    fn same_node(&self, x: &NodeId, y: &NodeId) -> bool {
        self.inner.same_node(x, y)
    }

    fn elem_name<'a>(&'a self, target: &'a NodeId) -> Self::ElemName<'a> {
        self.inner.elem_name(target)
    }

    fn create_element(&self, name: QualName, attrs: Vec<Attribute>, flags: ElementFlags) -> NodeId {
        self.grew.set(true);
        let cost = 1 + attrs.iter().map(|a| 1 + a.value.len()).sum::<usize>();
        match self.spare.get().checked_sub(cost) {
            Some(n) if attrs.len() <= MAX_ATTRS => self.spare.set(n),
            _ => self.over.set(true),
        }
        // the rest of the chunk is still parsed: don't let it copy attributes about
        let attrs = if self.over.get() { Vec::new() } else { attrs };
        self.inner.create_element(name, attrs, flags)
    }

    fn create_comment(&self, text: StrTendril) -> NodeId {
        self.grew.set(true);
        self.inner.create_comment(text)
    }

    fn create_pi(&self, target: StrTendril, data: StrTendril) -> NodeId {
        self.inner.create_pi(target, data)
    }

    fn append(&self, parent: &NodeId, child: NodeOrText<NodeId>) {
        self.grew.set(true);
        let node = match child {
            NodeOrText::AppendNode(id) => Some(id),
            NodeOrText::AppendText(_) => None,
        };
        self.inner.append(parent, child);
        if let Some(node) = node {
            self.check(node);
        }
    }

    fn append_based_on_parent_node(
        &self,
        element: &NodeId,
        prev_element: &NodeId,
        child: NodeOrText<NodeId>,
    ) {
        self.grew.set(true);
        let node = match child {
            NodeOrText::AppendNode(id) => Some(id),
            NodeOrText::AppendText(_) => None,
        };
        self.inner
            .append_based_on_parent_node(element, prev_element, child);
        if let Some(node) = node {
            self.check(node);
        }
    }

    fn append_before_sibling(&self, sibling: &NodeId, new_node: NodeOrText<NodeId>) {
        self.grew.set(true);
        let node = match new_node {
            NodeOrText::AppendNode(id) => Some(id),
            NodeOrText::AppendText(_) => None,
        };
        self.inner.append_before_sibling(sibling, new_node);
        if let Some(node) = node {
            self.check(node);
        }
    }

    fn append_doctype_to_document(
        &self,
        name: StrTendril,
        public_id: StrTendril,
        system_id: StrTendril,
    ) {
        self.inner
            .append_doctype_to_document(name, public_id, system_id);
    }

    fn remove_from_parent(&self, target: &NodeId) {
        self.inner.remove_from_parent(target);
    }

    fn reparent_children(&self, node: &NodeId, new_parent: &NodeId) {
        self.inner.reparent_children(node, new_parent);
    }

    fn add_attrs_if_missing(&self, target: &NodeId, attrs: Vec<Attribute>) {
        self.grew.set(true);
        // repeated `<html>` and `<body>` tags pile their attributes onto one element
        let new = {
            let html = self.inner.0.borrow();
            let node = html.tree.get(*target);
            node.and_then(|n| n.value().as_element()).map(|e| {
                let has = |a: &Attribute| e.attrs().any(|(name, _)| name == &*a.name.local);
                e.attrs().count() + attrs.iter().filter(|a| !has(a)).count()
            })
        };
        if new.is_some_and(|n| n > MAX_ATTRS) {
            self.over.set(true);
        } else {
            self.inner.add_attrs_if_missing(target, attrs);
        }
    }

    fn get_template_contents(&self, target: &NodeId) -> NodeId {
        self.inner.get_template_contents(target)
    }

    fn mark_script_already_started(&self, node: &NodeId) {
        self.inner.mark_script_already_started(node);
    }
}

/// `Html::parse_fragment`, or `None` as soon as the tree passes a limit.
fn within_limits(s: &str) -> Option<Html> {
    let sink = Bounded {
        inner: HtmlTreeSink::new(Html::new_fragment()),
        over: Cell::new(false),
        // source that is not reopened costs less than its own length
        spare: Cell::new(2 * s.len() + SPARE),
        grew: Cell::new(false),
    };
    // the parser would drop a U+FEFF at the start of any chunk, not only of the whole source
    let opts = ParseOpts {
        tokenizer: TokenizerOpts {
            discard_bom: false,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut parser = html5ever::driver::parse_fragment(
        sink,
        opts,
        QualName::new(None, ns!(html), local_name!("body")),
        Vec::new(),
        false,
    );
    let mut rest = s.strip_prefix('\u{feff}').unwrap_or(s);
    let mut quiet = 0;
    while !rest.is_empty() && !parser.tokenizer.sink.sink.over.get() {
        let mut end = rest.len().min(CHUNK);
        while !rest.is_char_boundary(end) {
            end -= 1;
        }
        let (chunk, after) = rest.split_at(end);
        parser.process(StrTendril::from_slice(chunk));
        rest = after;
        let sink = &parser.tokenizer.sink.sink;
        if sink.grew.replace(false) {
            quiet = 0;
        } else {
            let parts = |c: &u8| c.is_ascii_whitespace() || matches!(c, b'/' | b'"' | b'\'');
            quiet += chunk.bytes().filter(parts).count();
            sink.over.set(sink.over.get() || quiet > MAX_QUIET);
        }
    }
    parser.finish()
}

/// The DOM of `s`, or `None` when it is unsafe to parse.
pub fn parse(s: &str) -> Option<Html> {
    if too_deep(s) {
        return None;
    }
    within_limits(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tree_is_the_one_scraper_builds() {
        let s = format!(
            "{}<table><tr><td><b>é &amp; x</b></td></tr></table><template><p>t</p></template>",
            "<p class=a>text ü</p>".repeat(200)
        );
        assert_eq!(within_limits(&s), Some(Html::parse_fragment(&s)));
        // a U+FEFF that opens the second chunk, or the source
        for s in [
            format!("{}\u{feff}z", "p".repeat(CHUNK)),
            "\u{feff}z".into(),
        ] {
            assert_eq!(within_limits(&s), Some(Html::parse_fragment(&s)));
        }
        assert!(parse(&"<div>".repeat(MAX_DEPTH)).is_some());
        assert!(parse(&"<table><tbody><tr><td>".repeat(MAX_DEPTH / 4)).is_some());
    }

    #[test]
    fn the_parse_stops_at_either_limit() {
        assert!(within_limits(&"<div>".repeat(MAX_TREE_DEPTH + 1)).is_none());
        assert!(within_limits(&"<template><div>".repeat(MAX_TREE_DEPTH)).is_none());
        // formatting elements left open are reopened in every later paragraph
        let open: String = (0..200).map(|i| format!("<b id={i}>")).collect();
        assert!(within_limits(&format!("<p>{open}{}", "<p>x".repeat(1000))).is_none());
    }

    #[test]
    fn attributes_are_limited_too() {
        let reopened = |attrs: &str| format!("<p><b {attrs}>{}</b></p>", "<p>x</p>".repeat(500));
        let many: String = (0..200).map(|i| format!("a{i} ")).collect();
        assert!(within_limits(&reopened(&many)).is_none());
        assert!(within_limits(&reopened(&format!("title={}", "v".repeat(5000)))).is_none());
        assert!(within_limits(&reopened("title=v")).is_some());

        let names = |n: usize| (0..n).map(|i| format!("a{i} ")).collect::<String>();
        assert!(within_limits(&format!("<p {}>", names(MAX_ATTRS))).is_some());
        assert!(within_limits(&format!("<p {}>", names(MAX_ATTRS + 1))).is_none());
        let merged: String = (0..=MAX_ATTRS).map(|i| format!("<html a{i}>")).collect();
        assert!(within_limits(&merged).is_none());
    }

    #[test]
    fn attributes_open_together_are_limited() {
        let names: String = (0..200).map(|i| format!("a{i} ")).collect();
        // `</<` hides each open `b` from the scan
        let open =
            |n: usize| -> String { (0..n).map(|i| format!("<b {names}i={i}></</b>")).collect() };
        assert!(within_limits(&open(2)).is_some());
        assert!(within_limits(&open(3)).is_none());
        // a small entry that reopens a formatting element in each of many short blocks
        let link = r#"<p><a href="x-dictionary:r:m_en_us1234567:com.apple.dictionary.NOAD">"#;
        assert!(parse(&format!(
            "{link}{}</a></p>",
            "<div class=x>w</div>".repeat(200)
        ))
        .is_some());
    }

    #[test]
    fn a_tag_that_does_not_end_is_cut_off() {
        // the parser compares each name of one tag with all the earlier ones, before it emits it
        let names: String = (0..100_000).map(|i| format!("a{i} ")).collect();
        for s in [format!("<p {names}>"), format!("<p></p {names}>")] {
            let start = std::time::Instant::now();
            assert!(parse(&s).is_none(), "{}", &s[..12]);
            assert!(start.elapsed().as_secs() < 10, "{:?}", start.elapsed());
        }
        // long values and long text are not many attributes; base64 is about one `/` in 64
        let base64 = format!("{}/", "A".repeat(63)).repeat(8_000);
        let image = format!("<img src=\"data:image/png;base64,{base64}\">");
        assert!(parse(&image).is_some());
        assert!(parse(&"<p>a b / c</p>".repeat(20_000)).is_some());
        assert!(parse(&"a b / c ".repeat(20_000)).is_some());
    }

    #[test]
    fn repeated_html_tags_count_each_attribute_name_once() {
        let names: String = (0..200).map(|i| format!("a{i} ")).collect();
        assert!(within_limits(&format!("<html {names}><html {names}>")).is_some());
        let more: String = (200..=MAX_ATTRS).map(|i| format!("a{i} ")).collect();
        assert!(within_limits(&format!("<html {names}><html {more}>")).is_none());
    }

    #[test]
    fn a_hostile_entry_is_refused_quickly() {
        let s = "<div></</div>".repeat(20_000);
        let start = std::time::Instant::now();
        assert!(parse(&s).is_none());
        assert!(start.elapsed().as_secs() < 5, "{:?}", start.elapsed());
    }
}
