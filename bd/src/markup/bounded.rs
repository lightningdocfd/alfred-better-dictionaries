//! The parse itself, stopped when its tree grows too deep. The scan in [`too_deep`] reads tags
//! its own way, so markup can hide depth from it; this counts what the parser really builds.
use std::borrow::Cow;
use std::cell::Cell;

use ego_tree::NodeId;
use html5ever::tendril::{StrTendril, TendrilSink};
use html5ever::tree_builder::{ElementFlags, NodeOrText, QuirksMode, TreeSink};
use html5ever::{local_name, ns, Attribute, QualName};
use scraper::{Html, HtmlTreeSink};

use super::{too_deep, MAX_DEPTH};

/// Deepest tree built: over [`MAX_DEPTH`], as implied elements such as `tbody` add levels.
const MAX_TREE_DEPTH: usize = 2 * MAX_DEPTH;

/// How much is fed to the parser between looks at the limits, which bounds the overshoot.
const CHUNK: usize = 1024;

/// scraper's tree sink, noting when the tree passes a limit.
struct Bounded {
    inner: HtmlTreeSink,
    over: Cell<bool>,
    /// elements the parser may still create; reopening formatting elements makes many
    spare: Cell<usize>,
}

impl Bounded {
    fn check(&self, node: NodeId) {
        let html = self.inner.0.borrow();
        let deep = html
            .tree
            .get(node)
            .is_some_and(|n| n.ancestors().nth(MAX_TREE_DEPTH).is_some());
        if deep {
            self.over.set(true);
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
        match self.spare.get().checked_sub(1) {
            Some(n) => self.spare.set(n),
            None => self.over.set(true),
        }
        self.inner.create_element(name, attrs, flags)
    }

    fn create_comment(&self, text: StrTendril) -> NodeId {
        self.inner.create_comment(text)
    }

    fn create_pi(&self, target: StrTendril, data: StrTendril) -> NodeId {
        self.inner.create_pi(target, data)
    }

    fn append(&self, parent: &NodeId, child: NodeOrText<NodeId>) {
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
        self.inner.add_attrs_if_missing(target, attrs);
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
        spare: Cell::new(s.len() + 16),
    };
    let mut parser = html5ever::driver::parse_fragment(
        sink,
        Default::default(),
        QualName::new(None, ns!(html), local_name!("body")),
        Vec::new(),
        false,
    );
    let mut rest = s;
    while !rest.is_empty() && !parser.tokenizer.sink.sink.over.get() {
        let mut end = rest.len().min(CHUNK);
        while !rest.is_char_boundary(end) {
            end -= 1;
        }
        let (chunk, after) = rest.split_at(end);
        parser.process(StrTendril::from_slice(chunk));
        rest = after;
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
    fn a_hostile_entry_is_refused_quickly() {
        let s = "<div></</div>".repeat(100_000);
        let start = std::time::Instant::now();
        assert!(parse(&s).is_none());
        assert!(start.elapsed().as_secs() < 5, "{:?}", start.elapsed());
    }
}
