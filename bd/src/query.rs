//! Query engine over a memory-mapped [`Index`].
//!
//! Ranking, best first (ties: shorter title, then dictionary order; tiers 40-48 differ, below):
//!   100 title is exactly the query; ties: the title spelled as typed, then differing only in case
//!    90 the query is one of the entry's inflected forms (a whole form, not a word inside one)
//!    80 title starts with the query (with its first 12 words, if it is longer)
//!    70 every query word is a word of the title (last one may be a prefix; in a query of one word
//!       only the first 300 words with that beginning are tried)
//!    60 every query word is a word of title or forms
//!    52-57 the title is a contiguous part of a multi-word query (2 words: 52 ... 7 or more: 57)
//!    50 same as 60, allowing typos (fewer edits first)
//!    40-48 every query word occurs in the definition text (+2 per query word that is a title word);
//!          ties: the result line holds the query as written, then all its content words, then
//!          neither; then common words before names and places; then the shorter definition.
//!          Every entry found for all the words is ranked, however many there are (a partly
//!          typed last word is still expanded to a limited number of terms).
//!    20-39 some of the query words occur (only when nothing better exists)
//! Tiers below 50 are comparable only within one dictionary (`lookup` takes turns between them).
//! A query without letters or digits (`€`) finds only the entries titled exactly that.
mod typos;

use crate::index::{fold_key, Index, Terms};
use crate::text::{ascii_words, tokens, unescape_entities};
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet};
use typos::{fuzzy_terms, typo_distance};
use unicode_normalization::UnicodeNormalization;

pub const T_EXACT: u64 = 100;
pub const T_FORM: u64 = 90;
pub const T_PREFIX: u64 = 80;
pub const T_TITLE_WORDS: u64 = 70;
pub const T_HEAD_WORDS: u64 = 60;
pub const T_TYPO: u64 = 50;
/// Base of the sub-phrase band: tier is `T_PHRASE + words` (2..=7), above typos and below word matches.
pub const T_PHRASE: u64 = 50;
/// Longest sub-phrase (in words) that still earns a higher tier.
const PHRASE_WORDS_CAP: usize = 7;
pub const T_FULL: u64 = 40;
pub const T_RELAXED: u64 = 20;

const PREFIX_SCAN_CAP: usize = 4000;
const TERM_EXPANSION_CAP: usize = 300;
const CANDIDATE_CAP: usize = 5000;
/// Function words: they are not in the definition index, so their frequency is unknown.
const STOPWORDS: &[&str] = &[
    "a", "an", "the", "of", "to", "in", "on", "at", "by", "for", "from", "with", "and", "or", "is",
    "are", "was", "be", "do", "does", "did", "it", "this", "that", "what", "why", "how", "where",
    "when", "who", "which", "i", "you", "my", "your", "as", "not", "no",
];
/// Query words beyond this are ignored (a pasted paragraph must not take seconds), except in
/// telling whether a title or form is the whole query.
const MAX_QUERY_WORDS: usize = 12;

#[derive(Clone, Copy, Debug)]
pub struct Hit {
    pub doc: u32,
    /// Higher is better. Comparable across dictionaries only from `T_TYPO` up.
    pub key: u64,
}

pub fn tier_of(key: u64) -> u64 {
    key >> 48
}

/// Definition-text key: `line_match` (bits 46-47), then whether the title is a common word rather
/// than a name (bit 45), then shorter definition (bits 32-44, in steps of 32
/// bytes), then lower doc id. A title says little about such a match: the shortest titles are
/// words like "do" and "cut", whose long entries hold almost any words somewhere.
fn mk_full_key(tier: u64, line: u64, common: bool, size: u64, doc: u32) -> u64 {
    (tier << 48)
        | (line << 46)
        | u64::from(common) << 45
        | (0x1FFF - (size >> 5).min(0x1FFF)) << 32
        | (u32::MAX - doc) as u64
}

/// How well an entry's result line (its first sense or synonyms) matches: 2 holds the whole query
/// as written, 1 holds every word of it that is not a function word, 0 otherwise. As in the
/// definition search, a last word of 3 letters or more may be a prefix.
fn line_match(line: &str, qt: &[String]) -> u64 {
    match ascii_words(line) {
        Some(words) => words_match(&words.collect::<Vec<_>>(), qt, |w, q, prefix| {
            let w = if prefix { w.get(..q.len()) } else { Some(w) };
            w.is_some_and(|w| w.eq_ignore_ascii_case(q))
        }),
        None => words_match(&tokens(line), qt, |w, q, prefix| {
            w == q || (prefix && w.starts_with(q))
        }),
    }
}

/// `same` compares a word of the line with a query word, or with the start of it if asked to.
fn words_match<W: AsRef<str>>(
    words: &[W],
    qt: &[String],
    same: fn(&str, &str, bool) -> bool,
) -> u64 {
    let last = qt.len().saturating_sub(1);
    let same =
        |w: &W, (j, q): (usize, &String)| same(w.as_ref(), q, j == last && q.chars().count() >= 3);
    if words
        .windows(qt.len())
        .any(|w| w.iter().zip(qt.iter().enumerate()).all(|(w, q)| same(w, q)))
    {
        return 2;
    }
    let mut content = qt
        .iter()
        .enumerate()
        .filter(|(_, q)| !STOPWORDS.contains(&q.as_str()))
        .peekable();
    u64::from(content.peek().is_some() && content.all(|q| words.iter().any(|w| same(w, q))))
}

/// How an exact title is spelled next to the query as typed (trimmed and composed): 2 the same,
/// 1 the same but for case, 0 alike only once folded (`C` for `C++`).
fn spelling(title: &str, typed: &str) -> u64 {
    let title: String = unescape_entities(title).trim().nfc().collect();
    if title == typed {
        2
    } else {
        u64::from(fold_case(&title) == fold_case(typed))
    }
}

/// `s` with the differences of case removed, a letter at a time (Unicode's simple folding):
/// `Σ`, `σ` and `ς` are alike, `ß` and `ss` are not.
fn fold_case(s: &str) -> String {
    s.chars()
        .flat_map(|c| {
            let mut upper = c.to_uppercase();
            match (upper.next(), upper.next()) {
                // dotless i is not a case of i, though its capital is I
                (Some(u), None) if c != 'ı' => u,
                _ => c,
            }
            .to_lowercase()
        })
        .collect()
}

/// Exact-title key: `spelling` (bits 32-33), then lower doc id. Exact titles all fold to the query,
/// so their folded length could not tell them apart.
fn mk_exact_key(spelling: u64, doc: u32) -> u64 {
    (T_EXACT << 48) | (spelling << 32) | (u32::MAX - doc) as u64
}

fn mk_key(tier: u64, title_chars: usize, doc: u32) -> u64 {
    (tier << 48) | ((0xFFFF - title_chars.min(0xFFFF)) as u64) << 32 | (u32::MAX - doc) as u64
}

/// Typo-tier key: fewer edits first (bits 44-47), then shorter title (bits 32-43), then lower doc id.
fn mk_typo_key(dist: usize, title_chars: usize, doc: u32) -> u64 {
    (T_TYPO << 48)
        | ((15 - dist.min(15)) as u64) << 44
        | ((0xFFF - title_chars.min(0xFFF)) as u64) << 32
        | (u32::MAX - doc) as u64
}

/// The `limit` highest keys seen so far, with their docs; the lowest of them is on top. Keys are
/// unique (they hold the doc id), so which are kept does not depend on the order of offering.
type Top = BinaryHeap<Reverse<(u64, u32)>>;

/// Keep `(key, doc)` if it is among the best `limit`, never holding more than that.
fn keep_top(top: &mut Top, limit: usize, key: u64, doc: u32) {
    if top.len() < limit {
        top.push(Reverse((key, doc)));
    } else if let Some(mut lowest) = top.peek_mut() {
        if key > lowest.0 .0 {
            *lowest = Reverse((key, doc));
        }
    }
}

/// Record a candidate; untitled entries (front matter) are never results.
fn put(ix: &Index, best: &mut HashMap<u32, u64>, doc: u32, key: u64) {
    if ix.doc(doc).title.trim().is_empty() {
        return;
    }
    let e = best.entry(doc).or_insert(0);
    if key > *e {
        *e = key;
    }
}

fn all_match(qt: &[String], toks: &[String]) -> bool {
    let last = qt.len() - 1;
    qt.iter().enumerate().all(|(j, q)| {
        if j == last {
            toks.iter().any(|t| t.starts_with(q.as_str()))
        } else {
            toks.iter().any(|t| t == q)
        }
    })
}

/// True if the query is one whole inflected form (`sons-in-law`), not just a word inside one.
fn is_form(forms: &str, qt: &[String]) -> bool {
    forms.split(", ").any(|f| match ascii_words(f) {
        Some(mut words) => {
            qt.iter()
                .all(|q| words.next().is_some_and(|w| w.eq_ignore_ascii_case(q)))
                && words.next().is_none()
        }
        None => tokens(f) == qt,
    })
}

/// Tier a document earns for the query (whatever route found it). `whole` is every word of the
/// query, `qt` and `qn` those searched for.
fn classify(ix: &Index, doc: u32, whole: &[String], qt: &[String], qn: &str, typed: &str) -> u64 {
    let d = ix.doc(doc);
    let tt = tokens(d.title);
    let tn = tt.join(" ");
    if tt == whole {
        return mk_exact_key(spelling(d.title, typed), doc);
    }
    let tier = if is_form(d.forms, whole) {
        T_FORM
    } else if tn.starts_with(qn) {
        T_PREFIX
    } else if all_match(qt, &tt) {
        T_TITLE_WORDS
    } else {
        T_HEAD_WORDS
    };
    mk_key(tier, tn.chars().count(), doc)
}

/// Characters in `fold_key(title)`, counted without building it for a plain title.
fn key_chars(title: &str) -> usize {
    match ascii_words(title) {
        Some(words) => words.map(|w| w.len() + 1).sum::<usize>().saturating_sub(1),
        None => fold_key(title).chars().count(),
    }
}

/// The best `limit` of `docs`, all of whose titles start with `qn`, as `(doc, key)`: the key
/// `classify` would give, tokenizing only titles as long as the query.
fn top_past_cap(
    ix: &Index,
    docs: impl Iterator<Item = u32>,
    whole: &[String],
    qt: &[String],
    qn: &str,
    typed: &str,
    limit: usize,
) -> impl Iterator<Item = (u32, u64)> {
    let exact_chars = qn.chars().count();
    let mut top: BinaryHeap<Reverse<(u64, u32)>> = BinaryHeap::new();
    for doc in docs {
        let d = ix.doc(doc);
        let chars = key_chars(d.title);
        let key = if chars == exact_chars {
            classify(ix, doc, whole, qt, qn, typed)
        } else if is_form(d.forms, whole) {
            mk_key(T_FORM, chars, doc)
        } else {
            mk_key(T_PREFIX, chars, doc)
        };
        top.push(Reverse((key, doc)));
        if top.len() > limit {
            top.pop();
        }
    }
    top.into_iter().map(|Reverse((key, doc))| (doc, key))
}

/// Sorted, de-duplicated docs for one query word as `(doc, in_title)`.
fn head_docs(t: &Terms<'_>, tok: &str, prefix: bool) -> Vec<(u32, bool)> {
    let (lo, hi) = if prefix {
        let (lo, hi) = t.prefix_range(tok.as_bytes());
        (lo, hi.min(lo + TERM_EXPANSION_CAP))
    } else {
        match t.exact(tok.as_bytes()) {
            Some(i) => (i, i + 1),
            None => (0, 0),
        }
    };
    collect_head(t, lo..hi)
}

fn collect_head(t: &Terms<'_>, terms: impl Iterator<Item = usize>) -> Vec<(u32, bool)> {
    let mut v: Vec<(u32, bool)> = vec![];
    for i in terms {
        v.extend(t.postings(i).into_iter().map(|x| (x >> 1, x & 1 == 1)));
    }
    v.sort_unstable();
    let mut out: Vec<(u32, bool)> = Vec::with_capacity(v.len());
    for (d, f) in v {
        match out.last_mut() {
            Some(l) if l.0 == d => l.1 |= f,
            _ => out.push((d, f)),
        }
    }
    out
}

fn full_docs(t: &Terms<'_>, tok: &str, prefix: bool) -> Vec<u32> {
    let (lo, hi) = if prefix && tok.chars().count() >= 3 {
        let (lo, hi) = t.prefix_range(tok.as_bytes());
        (lo, hi.min(lo + TERM_EXPANSION_CAP / 3))
    } else {
        match t.exact(tok.as_bytes()) {
            Some(i) => (i, i + 1),
            None => (0, 0),
        }
    };
    let mut v: Vec<u32> = vec![];
    for i in lo..hi {
        v.extend(t.postings(i));
    }
    v.sort_unstable();
    v.dedup();
    v
}

/// AND of per-word `(doc, in_title)` lists; in_title is the AND of the flags.
fn intersect_head(mut lists: Vec<Vec<(u32, bool)>>) -> Vec<(u32, bool)> {
    lists.sort_by_key(|l| l.len());
    let mut it = lists.into_iter();
    let mut acc = it.next().unwrap_or_default();
    for l in it {
        acc = acc
            .into_iter()
            .filter_map(|(d, f)| {
                l.binary_search_by_key(&d, |x| x.0)
                    .ok()
                    .map(|k| (d, f && l[k].1))
            })
            .collect();
        if acc.is_empty() {
            break;
        }
    }
    acc
}

/// Docs holding every query word, title matches first, for the caller to score. `lists` has one
/// list per word, the last word's built from at most `TERM_EXPANSION_CAP` of the terms starting
/// with it. If there are more, the postings of the rest are intersected with the earlier words'
/// docs, and what only they find gets a cap of its own, so it pushes out nothing from `lists`.
fn head_candidates(
    ix: &Index,
    head: &Terms<'_>,
    mut lists: Vec<Vec<(u32, bool)>>,
    last_word: &str,
) -> Vec<u32> {
    let (lo, hi) = head.prefix_range(last_word.as_bytes());
    let mut recovered = vec![];
    if lists.len() > 1 && hi - lo > TERM_EXPANSION_CAP {
        let listed = lists.pop().unwrap_or_default();
        let earlier = intersect_head(std::mem::take(&mut lists));
        // per earlier doc: whether a later term has it, and whether one has it in the title
        let mut later: Vec<Option<bool>> = vec![None; earlier.len()];
        let past_cap = if earlier.is_empty() {
            hi
        } else {
            lo + TERM_EXPANSION_CAP
        };
        for term in past_cap..hi {
            for x in head.postings(term) {
                if let Ok(k) = earlier.binary_search_by_key(&(x >> 1), |e| e.0) {
                    *later[k].get_or_insert(false) |= x & 1 == 1;
                }
            }
        }
        recovered = earlier
            .iter()
            .zip(later)
            .filter_map(|(&(doc, earlier_title), in_title)| {
                in_title.map(|t| (doc, t && earlier_title))
            })
            .collect();
        lists = vec![earlier, listed];
    }
    let mut cand = intersect_head(lists);
    cand.sort_by_key(|&(_, in_title)| !in_title); // stable: title matches first
    cand.truncate(CANDIDATE_CAP);
    if recovered.len() > CANDIDATE_CAP {
        // those already listed take none of its places
        let kept: HashSet<u32> = cand.iter().map(|x| x.0).collect();
        recovered.retain(|x| !kept.contains(&x.0));
        // without scoring every one: title matches first, then shorter titles
        recovered.sort_by_cached_key(|&(doc, in_title)| {
            (!in_title, fold_key(ix.doc(doc).title).chars().count(), doc)
        });
        recovered.truncate(CANDIDATE_CAP);
    }
    cand.into_iter()
        .chain(recovered)
        .map(|(doc, _)| doc)
        .collect()
}

/// Entries titled exactly `symbol`. A title without letters or digits has an empty sort key, so
/// all of them come first in title order.
fn symbol_hits(ix: &Index, symbol: &str, limit: usize) -> Vec<Hit> {
    if symbol.is_empty() {
        return vec![];
    }
    (0..ix.n.min(PREFIX_SCAN_CAP))
        .map(|i| (ix.sorted_doc(i), ix.doc(ix.sorted_doc(i)).title))
        .take_while(|(_, title)| fold_key(title).is_empty())
        .filter(|(_, title)| unescape_entities(title).trim() == symbol)
        .map(|(doc, _)| Hit {
            doc,
            key: mk_key(T_EXACT, symbol.chars().count(), doc),
        })
        .take(limit)
        .collect()
}

pub fn search(ix: &Index, q: &str, limit: usize) -> Vec<Hit> {
    if ix.n == 0 {
        return vec![];
    }
    let whole = tokens(q);
    let qt = &whole[..whole.len().min(MAX_QUERY_WORDS)];
    if qt.is_empty() {
        return symbol_hits(ix, q.trim(), limit);
    }
    let qn = qt.join(" ");
    let typed: String = q.trim().nfc().collect();
    let last = qt.len() - 1;
    let mut best: HashMap<u32, u64> = HashMap::new();
    let head = ix.head();

    // A. whole-title prefix: a binary search in the title-sorted order.
    let start = ix.title_lower_bound(&qn);
    let mut scanned = 0;
    let mut i = start;
    while i < ix.n && scanned < PREFIX_SCAN_CAP {
        let doc = ix.sorted_doc(i);
        if !fold_key(ix.doc(doc).title).starts_with(&qn) {
            break;
        }
        put(
            ix,
            &mut best,
            doc,
            classify(ix, doc, &whole, qt, &qn, &typed),
        );
        i += 1;
        scanned += 1;
    }
    // Past the cap, only exact titles and recorded forms can outrank shorter titles; enough
    // ones spelled as typed from the scan (equal ones by doc id) leave nothing to find.
    let top_spelled = mk_exact_key(2, 0) >> 32;
    let exact = best.values().filter(|&&k| k >> 32 == top_spelled).count();
    if scanned == PREFIX_SCAN_CAP && exact < limit {
        let rest = (i..ix.title_prefix_end(&qn)).map(|i| ix.sorted_doc(i));
        for (doc, key) in top_past_cap(ix, rest, &whole, qt, &qn, &typed, limit) {
            put(ix, &mut best, doc, key);
        }
    }

    // B. every query word is a word of the title/forms.
    let lists: Vec<Vec<(u32, bool)>> = qt
        .iter()
        .enumerate()
        .map(|(j, t)| head_docs(&head, t, j == last))
        .collect();
    for doc in head_candidates(ix, &head, lists, &qt[last]) {
        if !best.contains_key(&doc) {
            put(
                ix,
                &mut best,
                doc,
                classify(ix, doc, &whole, qt, &qn, &typed),
            );
        }
    }

    let good = |best: &HashMap<u32, u64>| {
        best.values()
            .filter(|&&k| tier_of(k) >= T_HEAD_WORDS)
            .count()
    };

    // C. typo tolerance.
    if good(&best) < limit {
        let mut lists: Vec<Vec<(u32, bool)>> = vec![];
        for (j, t) in qt.iter().enumerate() {
            let mut terms: Vec<usize> = vec![];
            let (lo, hi) = if j == last {
                head.prefix_range(t.as_bytes())
            } else {
                head.exact(t.as_bytes()).map_or((0, 0), |i| (i, i + 1))
            };
            terms.extend(lo..hi.min(lo + TERM_EXPANSION_CAP));
            terms.extend(fuzzy_terms(&head, t, j == last));
            terms.sort_unstable();
            terms.dedup();
            lists.push(collect_head(&head, terms.into_iter()));
        }
        for doc in head_candidates(ix, &head, lists, &qt[last]) {
            if !best.contains_key(&doc) {
                let tn = fold_key(ix.doc(doc).title);
                let dist = typo_distance(ix, doc, qt);
                put(
                    ix,
                    &mut best,
                    doc,
                    mk_typo_key(dist, tn.chars().count(), doc),
                );
            }
        }
    }

    // C2. titles of two or more words that are a contiguous part of the query ("atrial fibrillation" for
    // "atrial fibrillation treatment"), longer parts first.
    if qt.len() > 1 && good(&best) < limit {
        for len in (2..qt.len()).rev() {
            let tier = T_PHRASE + len.min(PHRASE_WORDS_CAP) as u64;
            for w in qt.windows(len) {
                let phrase = w.join(" ");
                let mut i = ix.title_lower_bound(&phrase);
                let mut scanned = 0;
                while i < ix.n && scanned < PREFIX_SCAN_CAP {
                    let doc = ix.sorted_doc(i);
                    if fold_key(ix.doc(doc).title) != phrase {
                        break;
                    }
                    put(
                        ix,
                        &mut best,
                        doc,
                        mk_key(tier, phrase.chars().count(), doc),
                    );
                    i += 1;
                    scanned += 1;
                }
            }
        }
    }

    // D. words in the definition text.
    if best.len() < limit {
        let full = ix.full();
        let mut lists: Vec<Vec<u32>> = vec![];
        for (j, t) in qt.iter().enumerate() {
            let l = full_docs(&full, t, j == last);
            // Words missing from the definition index are skipped when short, a function word, or a
            // title word (every entry's text holds its own title words, so it was dropped as too common).
            let skippable = (t.len() <= 3 && qt.len() > 1)
                || STOPWORDS.contains(&t.as_str())
                || head.exact(t.as_bytes()).is_some();
            if l.is_empty() && skippable {
                continue;
            }
            lists.push(l);
        }
        if !lists.is_empty() && lists.iter().all(|l| !l.is_empty()) {
            lists.sort_by_key(|l| l.len());
            let mut it = lists.into_iter();
            let mut acc = it.next().unwrap_or_default();
            for l in it {
                acc.retain(|d| l.binary_search(d).is_ok());
            }
            // Every match is ranked: a cut by doc id would hide better entries further on. Only
            // titles the index says hold a query word are tokenized, and only the top keys are held.
            let words: Vec<&String> = qt
                .iter()
                .filter(|q| !STOPWORDS.contains(&q.as_str()))
                .collect();
            let mut titled: Vec<u32> = vec![];
            for q in &words {
                let docs = head_docs(&head, q, false);
                titled.extend(docs.into_iter().filter(|d| d.1).map(|d| d.0));
            }
            titled.sort_unstable();
            let mut top = Top::new();
            for doc in acc {
                if best.contains_key(&doc) {
                    continue;
                }
                let d = ix.doc(doc);
                let mut named = 0;
                if titled.binary_search(&doc).is_ok() {
                    let tt = tokens(d.title);
                    let mut uniq: Vec<&&String> = words.iter().filter(|q| tt.contains(q)).collect();
                    uniq.sort();
                    uniq.dedup();
                    named = uniq.len().min(4) as u64;
                }
                let line = line_match(ix.shown(doc).subtitle, qt);
                let common = !d.title.starts_with(char::is_uppercase);
                let key = mk_full_key(T_FULL + named * 2, line, common, d.size, doc);
                // `put` drops untitled entries, so they must not take a place among the kept
                if !d.title.trim().is_empty() {
                    keep_top(&mut top, limit, key, doc);
                }
            }
            for Reverse((key, doc)) in top {
                put(ix, &mut best, doc, key);
            }
        }
    }

    // E. few results: documents containing some of the words; rare words and title
    // hits count more, so "atrial fibrillation treatment" favours "atrial" and "fibrillation".
    // A document must match some word that is not a function word, unless the query has none.
    if best.len() < limit && qt.len() >= 2 {
        let full = ix.full();
        let mut scores: HashMap<u32, f64> = HashMap::new();
        let mut content: HashSet<u32> = HashSet::new();
        let all_function_words = qt.iter().all(|t| STOPWORDS.contains(&t.as_str()));
        let mut total = 0.0;
        let mut scored_terms = HashSet::new();
        for t in qt {
            if !scored_terms.insert(t) {
                continue;
            }
            // The final term may also match as a prefix, which counts less.
            let mut seen: HashMap<u32, (bool, bool)> = HashMap::new();
            if t == &qt[last] {
                for (d, in_title) in head_docs(&head, t, true) {
                    seen.insert(d, (in_title, false));
                }
                for d in full_docs(&full, t, true) {
                    seen.entry(d).or_insert((false, false));
                }
            }
            for (d, in_title) in head_docs(&head, t, false) {
                seen.insert(d, (in_title, true));
            }
            for d in full_docs(&full, t, false) {
                let entry = seen.entry(d).or_insert((false, true));
                if !entry.1 {
                    *entry = (false, true);
                }
            }
            let df = seen.values().filter(|v| v.1).count().max(1);
            let function_word = STOPWORDS.contains(&t.as_str());
            let weight = if function_word {
                0.15
            } else {
                ((ix.n as f64 + 1.0) / (df as f64 + 1.0)).ln() + 0.1
            };
            total += 2.0 * weight;
            if !function_word || all_function_words {
                content.extend(seen.keys());
            }
            for (d, (in_title, exact)) in seen {
                let part = if exact { 1.0 } else { 0.4 };
                *scores.entry(d).or_insert(0.0) += weight * part * if in_title { 2.0 } else { 1.0 };
            }
        }
        // keep the best-scoring candidates; ties go to the lower doc id so output is stable
        let mut ranked: Vec<(u32, f64)> = scores
            .into_iter()
            .filter(|(d, _)| content.contains(d))
            .collect();
        ranked.sort_unstable_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
        ranked.truncate(CANDIDATE_CAP);
        for (doc, sc) in ranked {
            let tn = fold_key(ix.doc(doc).title);
            let tier = T_RELAXED + (19.0 * sc / total).floor().clamp(0.0, 19.0) as u64;
            put(ix, &mut best, doc, mk_key(tier, tn.chars().count(), doc));
        }
    }

    let mut hits: Vec<Hit> = best
        .into_iter()
        .map(|(doc, key)| Hit { doc, key })
        .collect();
    hits.sort_unstable_by_key(|a| Reverse(a.key));
    hits.truncate(limit);
    hits
}

#[cfg(test)]
mod tests;
