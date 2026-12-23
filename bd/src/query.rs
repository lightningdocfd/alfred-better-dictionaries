//! Query engine over a memory-mapped [`Index`].
//!
//! Ranking, best first (ties: shorter title, then dictionary order):
//!   100 title is exactly the query
//!    90 the query is one of the entry's inflected forms (a whole form, not a word inside one)
//!    80 title starts with the query
//!    70 every query word is a word of the title (last one may be a prefix)
//!    60 every query word is a word of title or forms
//!    52-57 the title is a contiguous part of a multi-word query (2 words: 52 ... 7 or more: 57)
//!    50 same as 60, allowing typos (fewer edits first)
//!    40-48 every query word occurs in the definition text (+2 per query word that is a title word)
//!    20-39 some of the query words occur (only when nothing better exists)
//! A query without letters or digits (`€`) finds only the entries titled exactly that.
use crate::index::{fold_key, Index, Terms};
use crate::text::{tokens, unescape_entities};
use std::collections::HashMap;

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
/// Query words beyond this are ignored (a pasted paragraph must not take seconds).
const MAX_QUERY_WORDS: usize = 12;

#[derive(Clone, Copy, Debug)]
pub struct Hit {
    pub doc: u32,
    /// Higher is better; comparable across dictionaries.
    pub key: u64,
}

pub fn tier_of(key: u64) -> u64 {
    key >> 48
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

/// Total edits between the query words and their closest title/form words (last word may be a
/// prefix); a word counts only if it starts with the query word's first letter, as in discovery.
fn typo_distance(ix: &Index, doc: u32, qt: &[String]) -> usize {
    let d = ix.doc(doc);
    let mut words = tokens(d.title);
    words.extend(tokens(d.forms));
    let words: Vec<Vec<char>> = words.iter().map(|w| w.chars().collect()).collect();
    let last = qt.len() - 1;
    qt.iter()
        .enumerate()
        .map(|(j, q)| {
            let k = typos_allowed(q);
            let qc: Vec<char> = q.chars().collect();
            words
                .iter()
                .filter(|wc| wc.first() == qc.first())
                .filter_map(|wc| edit_cost(&qc, wc, k, j == last))
                .min()
                .unwrap_or(k + 1)
        })
        .sum()
}

/// Edits (at most `k`) between query word `q` and term `w`; with `prefix`, also against any
/// beginning of `w` of about the query's length (the user is still typing).
fn edit_cost<T: PartialEq + Copy>(q: &[T], w: &[T], k: usize, prefix: bool) -> Option<usize> {
    if !prefix {
        return lev_le(q, w, k);
    }
    // too long a query, or a term shorter than the query by more than `k`, is never within budget
    if q.len() > 64 || w.len() + k < q.len() {
        return None;
    }
    // one table over the longest beginning needed: its last row holds the distance from `q` to
    // every beginning of up to `width` units, the whole of `w` included when it is that short
    let width = w.len().min(q.len() + k).min(64);
    let row = lev_row(q, &w[..width], k)?;
    (q.len().saturating_sub(k)..=width)
        .map(|n| usize::from(row[n]))
        .filter(|&d| d <= k)
        .min()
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
    forms.split(", ").any(|f| tokens(f) == qt)
}

/// Tier a document earns for the query (whatever route found it).
fn classify(ix: &Index, doc: u32, qt: &[String], qn: &str) -> u64 {
    let d = ix.doc(doc);
    let tt = tokens(d.title);
    let tn = tt.join(" ");
    let tier = if tn == qn {
        T_EXACT
    } else {
        if is_form(d.forms, qt) {
            T_FORM
        } else if tn.starts_with(qn) {
            T_PREFIX
        } else if all_match(qt, &tt) {
            T_TITLE_WORDS
        } else {
            T_HEAD_WORDS
        }
    };
    mk_key(tier, tn.chars().count(), doc)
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

/// Bounded edit distance (None if more than `k`), counting a swap of two adjacent letters as one
/// edit (optimal string alignment), as typo-tolerant search engines do. Words up to 64 units.
fn lev_le<T: PartialEq + Copy>(a: &[T], b: &[T], k: usize) -> Option<usize> {
    if a.len().abs_diff(b.len()) > k || a.len() > 64 || b.len() > 64 {
        return None;
    }
    let d = usize::from(lev_row(a, b, k)?[b.len()]);
    (d <= k).then_some(d)
}

/// The last row of the edit table of `a` against `b` (both at most 64 units): cell `n` is the
/// distance from `a` to `b[..n]`. `None` once a whole row exceeds `k`, as every later cell does.
fn lev_row<T: PartialEq + Copy>(a: &[T], b: &[T], k: usize) -> Option<[u8; 65]> {
    // three rows (two back, previous, current) rotated by index, never copied; cells hold at most 65
    let mut rows = [[0u8; 65]; 3];
    let (mut back2, mut prev, mut cur) = (0, 1, 2);
    for (j, p) in rows[prev].iter_mut().enumerate().take(b.len() + 1) {
        *p = j as u8;
    }
    for i in 1..=a.len() {
        rows[cur][0] = i as u8;
        let mut rowmin = i as u8;
        for j in 1..=b.len() {
            let cost = (a[i - 1] != b[j - 1]) as u8;
            let mut v = (rows[prev][j] + 1)
                .min(rows[cur][j - 1] + 1)
                .min(rows[prev][j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                v = v.min(rows[back2][j - 2] + 1);
            }
            rows[cur][j] = v;
            rowmin = rowmin.min(v);
        }
        // a swap only ever matches the cost of the cell before it, so this cut-off stays exact
        if usize::from(rowmin) > k {
            return None;
        }
        (back2, prev, cur) = (prev, cur, back2);
    }
    Some(rows[prev])
}

fn typos_allowed(tok: &str) -> usize {
    match tok.chars().count() {
        0..=4 => 0,
        5..=8 => 1,
        _ => 2,
    }
}

/// Terms within the typo budget of `tok`, nearest first (then term order), capped at
/// `TERM_EXPANSION_CAP`. For the last word, also terms whose *beginning* is within budget.
fn fuzzy_terms(t: &Terms<'_>, tok: &str, prefix: bool) -> Vec<usize> {
    let k = typos_allowed(tok);
    let Some(first) = tok.chars().next() else {
        return vec![];
    };
    if k == 0 {
        return vec![];
    }
    let q: Vec<char> = tok.chars().collect();
    let ascii = tok.is_ascii();
    // the first letter (all its UTF-8 bytes) must be right, so only that slice of the term table is scanned
    let (lo, hi) = t.prefix_range(first.encode_utf8(&mut [0; 4]).as_bytes());
    let mut found: Vec<(usize, usize)> = vec![];
    for i in lo..hi {
        let term = t.term(i);
        let cost = if ascii && term.is_ascii() {
            edit_cost(tok.as_bytes(), term, k, prefix)
        } else {
            let Ok(s) = std::str::from_utf8(term) else {
                continue;
            };
            let tc: Vec<char> = s.chars().collect();
            edit_cost(&q, &tc, k, prefix)
        };
        if let Some(c) = cost {
            found.push((c, i));
        }
    }
    found.sort_unstable();
    found.truncate(TERM_EXPANSION_CAP);
    found.into_iter().map(|(_, i)| i).collect()
}

fn query_tokens(q: &str) -> Vec<String> {
    let mut qt = tokens(q);
    qt.truncate(MAX_QUERY_WORDS);
    qt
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
    let qt = query_tokens(q);
    if qt.is_empty() {
        return symbol_hits(ix, q.trim(), limit);
    }
    let qn = qt.join(" ");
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
        put(ix, &mut best, doc, classify(ix, doc, &qt, &qn));
        i += 1;
        scanned += 1;
    }

    // B. every query word is a word of the title/forms.
    let lists: Vec<Vec<(u32, bool)>> = qt
        .iter()
        .enumerate()
        .map(|(j, t)| head_docs(&head, t, j == last))
        .collect();
    if lists.iter().all(|l| !l.is_empty()) {
        let mut cand = intersect_head(lists);
        cand.sort_by_key(|&(_, in_title)| !in_title); // stable: title matches first
        for (doc, _) in cand.into_iter().take(CANDIDATE_CAP) {
            if !best.contains_key(&doc) {
                put(ix, &mut best, doc, classify(ix, doc, &qt, &qn));
            }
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
        if lists.iter().all(|l| !l.is_empty()) {
            let mut cand = intersect_head(lists);
            cand.sort_by_key(|&(_, in_title)| !in_title);
            for (doc, _) in cand.into_iter().take(CANDIDATE_CAP) {
                if !best.contains_key(&doc) {
                    let tn = fold_key(ix.doc(doc).title);
                    let dist = typo_distance(ix, doc, &qt);
                    put(
                        ix,
                        &mut best,
                        doc,
                        mk_typo_key(dist, tn.chars().count(), doc),
                    );
                }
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
            for doc in acc.into_iter().take(CANDIDATE_CAP) {
                if !best.contains_key(&doc) {
                    let tt = tokens(ix.doc(doc).title);
                    let mut uniq: Vec<&String> = qt
                        .iter()
                        .filter(|q| tt.contains(q) && !STOPWORDS.contains(&q.as_str()))
                        .collect();
                    uniq.sort();
                    uniq.dedup();
                    let named = uniq.len().min(4) as u64;
                    let chars = tt.join(" ").chars().count();
                    put(ix, &mut best, doc, mk_key(T_FULL + named * 2, chars, doc));
                }
            }
        }
    }

    // E. few results: documents containing some of the words; rare words and title
    // hits count more, so "atrial fibrillation treatment" favours "atrial" and "fibrillation".
    // A document must match some word that is not a function word, unless the query has none.
    if best.len() < limit && qt.len() >= 2 {
        let full = ix.full();
        let mut scores: HashMap<u32, f64> = HashMap::new();
        let mut content: std::collections::HashSet<u32> = std::collections::HashSet::new();
        let all_function_words = qt.iter().all(|t| STOPWORDS.contains(&t.as_str()));
        let mut total = 0.0;
        let mut scored_terms = std::collections::HashSet::new();
        for t in &qt {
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
    hits.sort_unstable_by_key(|a| std::cmp::Reverse(a.key));
    hits.truncate(limit);
    hits
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::Builder;
    use crate::item::{DocRec, Prepared};

    fn build(docs: &[(&str, &str, &str)]) -> (tempdir::Dir, Index) {
        let dir = tempdir::Dir::new();
        let mut b = Builder::new();
        for (i, (title, forms, body)) in docs.iter().enumerate() {
            // like production, the full text of an entry contains its own headword
            let mut ft = tokens(&format!("{title} {body}"));
            ft.sort();
            ft.dedup();
            b.add(&Prepared {
                rec: DocRec {
                    title: title.to_string(),
                    forms: forms.to_string(),
                    name: format!("n{i}"),
                    off: i as u64 * 10,
                    len: 10,
                    ..Default::default()
                },
                full_terms: ft,
                shown: Default::default(),
            });
        }
        let path = format!("{}/index.bin", dir.path);
        b.finish(&path).unwrap();
        let ix = Index::open(&path).unwrap();
        (dir, ix)
    }

    mod tempdir {
        pub struct Dir {
            pub path: String,
        }
        impl Dir {
            pub fn new() -> Dir {
                use std::sync::atomic::{AtomicUsize, Ordering};
                static N: AtomicUsize = AtomicUsize::new(0);
                let path = format!(
                    "{}/bd-test-{}-{}",
                    std::env::temp_dir().display(),
                    std::process::id(),
                    N.fetch_add(1, Ordering::SeqCst)
                );
                std::fs::create_dir_all(&path).unwrap();
                Dir { path }
            }
        }
        impl Drop for Dir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.path);
            }
        }
    }

    fn titles(ix: &Index, q: &str) -> Vec<String> {
        search(ix, q, 9)
            .iter()
            .map(|h| ix.doc(h.doc).title.to_string())
            .collect()
    }

    fn sample() -> (tempdir::Dir, Index) {
        build(&[
            ("run", "ran, running, runs", "move fast on foot"),
            ("runner", "runners", "a person who runs"),
            ("ranch", "ranches", "a large farm for cattle"),
            ("run-up", "", "the period before an event"),
            ("ice cream", "", "frozen dessert made from cream"),
            ("ice", "", "frozen water"),
            ("cream", "", "thick yellow white liquid from milk"),
            ("Café", "cafes", "a small restaurant serving coffee"),
            ("extraordinary", "", "very unusual or remarkable"),
            (
                "zebra",
                "",
                "an african animal with black and white stripes",
            ),
        ])
    }

    #[test]
    fn a_function_word_alone_never_brings_in_a_result() {
        let (_d, ix) = build(&[
            ("the", "", "definite article"),
            ("zebra", "", "striped animal"),
        ]);
        assert!(titles(&ix, "zzzzzzzz the").is_empty());
        assert_eq!(titles(&ix, "zzzzzzzz the zebra")[0], "zebra");
    }

    #[test]
    fn exact_beats_prefix() {
        let (_d, ix) = sample();
        let t = titles(&ix, "run");
        assert_eq!(t[0], "run");
        assert!(t.contains(&"runner".to_string()) && t.contains(&"run-up".to_string()));
        assert!(
            t.iter().position(|x| x == "runner").unwrap()
                < t.iter().position(|x| x == "run-up").unwrap()
        );
    }

    #[test]
    fn inflected_form_finds_headword() {
        let (_d, ix) = sample();
        assert_eq!(titles(&ix, "ran")[0], "run");
        assert_eq!(titles(&ix, "ranches")[0], "ranch");
    }

    #[test]
    fn a_word_inside_a_multi_word_form_is_not_an_inflection_match() {
        let (_d, ix) = build(&[
            ("son-in-law", "sons-in-law", "a daughter's husband"),
            ("lawn", "lawns", "grass"),
            ("law", "laws", "rules"),
        ]);
        assert_eq!(titles(&ix, "law"), ["law", "lawn", "son-in-law"]);
        assert_eq!(titles(&ix, "sons-in-law")[0], "son-in-law");
    }

    #[test]
    fn prefix_and_multiword() {
        let (_d, ix) = sample();
        assert_eq!(titles(&ix, "ice cr")[0], "ice cream");
        assert_eq!(titles(&ix, "cream ice")[0], "ice cream");
        assert_eq!(titles(&ix, "ic")[0], "ice");
    }

    #[test]
    fn diacritics_and_case() {
        let (_d, ix) = sample();
        assert_eq!(titles(&ix, "cafe")[0], "Café");
        assert_eq!(titles(&ix, "CAFÉ")[0], "Café");
    }

    #[test]
    fn typos() {
        let (_d, ix) = sample();
        assert_eq!(titles(&ix, "extrordinary")[0], "extraordinary");
        assert_eq!(titles(&ix, "zebrra")[0], "zebra");
    }

    #[test]
    fn closer_typo_match_beats_shorter_title() {
        let (_d, ix) = build(&[("serenity", "", "calm"), ("serendipity", "", "luck")]);
        assert_eq!(titles(&ix, "serendipty"), ["serendipity", "serenity"]);
    }

    #[test]
    fn missing_letter_typo_counts_one_edit_against_longer_words() {
        let (_d, ix) = build(&[("big government", "", "x"), ("governmental", "", "x")]);
        assert_eq!(titles(&ix, "goverment"), ["governmental", "big government"]);
    }

    #[test]
    fn exact_and_prefix_beat_any_typo_match() {
        let (_d, ix) = build(&[("zebre", "", "x"), ("zebrat", "", "x"), ("zebra", "", "x")]);
        assert_eq!(titles(&ix, "zebra"), ["zebra", "zebrat", "zebre"]);
    }

    #[test]
    fn definition_text() {
        let (_d, ix) = sample();
        assert_eq!(titles(&ix, "african stripes")[0], "zebra");
        assert_eq!(titles(&ix, "frozen dessert")[0], "ice cream");
    }

    #[test]
    fn nothing() {
        let (_d, ix) = sample();
        assert!(titles(&ix, "qqqqq").is_empty());
        assert!(titles(&ix, "   ").is_empty());
    }

    #[test]
    fn a_symbol_finds_the_entry_titled_exactly_that() {
        let (_d, ix) = build(&[
            ("", "", "preface"),
            ("€", "", "x"),
            ("%", "", "x"),
            ("&amp;", "", "x"),
            ("euro", "", "€"),
        ]);
        assert_eq!(titles(&ix, "€"), ["€"]);
        assert_eq!(titles(&ix, " % "), ["%"]);
        assert_eq!(titles(&ix, "&"), ["&amp;"]);
        assert!(titles(&ix, "#").is_empty());
        assert!(titles(&ix, "€€").is_empty());
    }

    #[test]
    fn folded_and_long_words_are_found() {
        let (_d, ix) = build(&[
            ("Øresund", "", "a strait"),
            ("Straße", "", "x"),
            ("главная достопримечательность", "", "x"),
            ("かき", "", "x"),
            ("かぎ", "", "x"),
        ]);
        assert_eq!(titles(&ix, "oresund"), ["Øresund"]);
        assert_eq!(titles(&ix, "STRASSE"), ["Straße"]);
        assert_eq!(
            titles(&ix, "достопримечательность"),
            ["главная достопримечательность"]
        );
        assert_eq!(titles(&ix, "かぎ"), ["かぎ"]);
    }

    #[test]
    fn untitled_entries_are_not_results() {
        let (_d, ix) = build(&[("", "", "to be or not to be preface"), ("be", "", "verb")]);
        assert_eq!(titles(&ix, "to be or not to be"), vec!["be"]);
        assert_eq!(titles(&ix, "be"), vec!["be"]);
    }

    #[test]
    fn untitled_only_matches_fall_through_to_real_entries() {
        let (_d, ix) = build(&[
            ("", "", "lexicographers evidence preface"),
            ("clay", "", "lexicographers dig clay"),
        ]);
        assert_eq!(titles(&ix, "lexicographers evidence"), vec!["clay"]);
    }

    #[test]
    fn long_queries_use_only_the_first_words() {
        let (_d, ix) = build(&[("be", "", "verb")]);
        let twelve = ["be"; MAX_QUERY_WORDS].join(" ");
        assert_eq!(titles(&ix, &twelve), vec!["be"]);
        let long = format!("{twelve} zzzzz yyyyy");
        assert_eq!(query_tokens(&long).len(), MAX_QUERY_WORDS);
        assert_eq!(titles(&ix, &long), vec!["be"]);
    }

    #[test]
    fn phrase_in_definition_prefers_entries_named_by_the_query() {
        let (_d, ix) = build(&[
            ("go", "", "to run away quickly"),
            ("cop", "", "a police officer who may run away"),
            ("run", "", "to move fast; run away means flee"),
            ("away", "", "at a distance"),
        ]);
        let t = titles(&ix, "run away");
        assert_eq!(t[0], "run");
        assert!(t.contains(&"go".to_string()));
    }

    #[test]
    fn longest_title_part_of_the_query_comes_first() {
        let (_d, ix) = build(&[
            ("atrial fibrillation", "", "an irregular heartbeat"),
            ("treatment", "", "medical care"),
            ("fibrillation", "", "quivering"),
            ("zz", "", "atrial fibrillation treatment is discussed here"),
        ]);
        let t = titles(&ix, "atrial fibrillation treatment");
        assert_eq!(t[0], "atrial fibrillation");
        assert!(t.contains(&"treatment".to_string()));
    }

    #[test]
    fn function_words_in_a_title_earn_no_bonus_in_the_definition_stage() {
        let (_d, ix) = build(&[
            ("out of date", "", "no longer run out of use"),
            ("run", "", "to run out of time"),
        ]);
        assert_eq!(titles(&ix, "run out of")[0], "run");
    }

    #[test]
    fn repeated_query_words_count_once() {
        let (_d, ix) = build(&[("frog", "", ""), ("bear", "", ""), ("bears", "", "")]);
        let once = search(&ix, "frog bear", 9);
        let repeated = search(&ix, "frog bear bear", 9);
        let ranked = |hits: Vec<Hit>| hits.into_iter().map(|h| (h.doc, h.key)).collect::<Vec<_>>();
        assert_eq!(ranked(repeated), ranked(once));
        assert_eq!(titles(&ix, "frog bear bear"), ["frog", "bear", "bears"]);
    }

    #[test]
    fn an_exact_definition_match_does_not_inherit_a_title_prefix_bonus() {
        let (_d, ix) = build(&[("bears", "", "bear"), ("a", "", "bear")]);
        let hits = search(&ix, "frog bear", 9);
        assert_eq!(hits.len(), 2);
        assert_eq!(ix.doc(hits[0].doc).title, "a");
        assert_eq!(tier_of(hits[0].key), tier_of(hits[1].key));
    }

    #[test]
    fn fallback_favours_rare_words_and_exact_over_prefix() {
        let mut docs: Vec<(String, String, String)> = (0..300)
            .map(|i| match i % 15 {
                0 => (
                    format!("medical c{i}"),
                    String::new(),
                    "medical treatment".into(),
                ),
                _ => (
                    format!("filler{i}"),
                    String::new(),
                    format!("unrelated text {i}"),
                ),
            })
            .collect();
        docs.push(("tachycardia".into(), String::new(), "fast heartbeat".into()));
        docs.push(("tipsy".into(), String::new(), "a bit drunk".into()));
        docs.push(("tip".into(), "tips".into(), "a small gift".into()));
        let refs: Vec<(&str, &str, &str)> = docs
            .iter()
            .map(|d| (d.0.as_str(), d.1.as_str(), d.2.as_str()))
            .collect();
        let (_d, ix) = build(&refs);
        assert_eq!(
            titles(&ix, "tachycardia medical treatment")[0],
            "tachycardia"
        );
        let t = titles(&ix, "dog gift tips");
        let (a, b) = (
            t.iter().position(|x| x == "tip"),
            t.iter().position(|x| x == "tipsy"),
        );
        assert!(a.is_some() && (b.is_none() || a < b));
    }

    #[test]
    fn function_words_do_not_outweigh_content_words() {
        let mut docs: Vec<(String, String, String)> = (0..300)
            .map(|i| match i % 60 {
                0 => (format!("son of a gun {i}"), String::new(), "a rogue".into()),
                _ => (
                    format!("filler{i}"),
                    String::new(),
                    format!("unrelated text {i}"),
                ),
            })
            .collect();
        docs.push(("tachycardia".into(), String::new(), "fast heartbeat".into()));
        let refs: Vec<(&str, &str, &str)> = docs
            .iter()
            .map(|d| (d.0.as_str(), d.1.as_str(), d.2.as_str()))
            .collect();
        let (_d, ix) = build(&refs);
        assert_eq!(titles(&ix, "a tachycardia of")[0], "tachycardia");
    }

    /// 2000+ entries where `common` is in every definition (so the builder drops it from the full-text index).
    fn big_index_with_common(common: &str) -> (tempdir::Dir, Index) {
        let mut docs: Vec<(String, String, String)> = (0..2100)
            .map(|i| {
                (
                    format!("filler{i}"),
                    String::new(),
                    format!("{common} stuff{i}"),
                )
            })
            .collect();
        docs.push((
            common.into(),
            String::new(),
            format!("{common} a small word"),
        ));
        docs.push((
            "latte".into(),
            String::new(),
            format!("{common} drink of coffee {common} hot milk"),
        ));
        let refs: Vec<(&str, &str, &str)> = docs
            .iter()
            .map(|d| (d.0.as_str(), d.1.as_str(), d.2.as_str()))
            .collect();
        build(&refs)
    }

    #[test]
    fn common_dropped_words_do_not_block_the_definition_stage() {
        for common in ["with", "regarding"] {
            let (_d, ix) = big_index_with_common(common);
            assert!(
                ix.full().exact(common.as_bytes()).is_none(),
                "{common} should be dropped"
            );
            let q = format!("coffee {common} milk");
            let hits = search(&ix, &q, 9);
            let latte = hits.iter().find(|h| ix.doc(h.doc).title == "latte");
            let latte = latte.unwrap_or_else(|| panic!("no latte for {q}"));
            assert!(
                tier_of(latte.key) >= T_FULL,
                "{q}: tier {}",
                tier_of(latte.key)
            );
        }
    }

    #[test]
    fn query_of_only_dropped_words_matches_nothing_in_the_definition_stage() {
        let (_d, ix) = big_index_with_common("regarding");
        let hits = search(&ix, "regarding with", 9);
        assert!(hits.iter().all(|h| tier_of(h.key) < T_FULL), "{hits:?}");
        assert!(hits.len() < 9);
    }

    #[test]
    fn sub_phrase_title_beats_typo_match() {
        let (_d, ix) = build(&[
            ("atrial fibrillaton treatment", "", "x"),
            ("atrial fibrillation", "", "x"),
        ]);
        assert_eq!(
            titles(&ix, "atrial fibrillation treatment"),
            ["atrial fibrillation", "atrial fibrillaton treatment"]
        );
    }

    #[test]
    fn longer_sub_phrase_beats_shorter_one_beyond_four_words() {
        let (_d, ix) = build(&[
            ("alpha beta gamma delta", "", "x"),
            ("alpha beta gamma delta epsilon", "", "x"),
        ]);
        assert_eq!(
            titles(&ix, "alpha beta gamma delta epsilon zeta"),
            ["alpha beta gamma delta epsilon", "alpha beta gamma delta"]
        );
    }

    #[test]
    fn typo_with_an_extra_letter_mid_word_finds_the_longer_term() {
        let (_d, ix) = build(&[("government", "", "x"), ("zebra", "", "x")]);
        assert_eq!(titles(&ix, "ggovern")[0], "government");
        assert_eq!(titles(&ix, "governmnt")[0], "government");
    }

    #[test]
    fn expansion_cap_keeps_the_nearest_terms() {
        // 400 terms one edit away that sort before the zero-edit term "stoneware"
        let mut titles_: Vec<String> = (0..400)
            .map(|i| {
                let c = |n: usize| char::from(b'a' + (n % 26) as u8);
                format!("stona{}{}{}", c(i / 676), c(i / 26), c(i))
            })
            .collect();
        titles_.push("stoneware".into());
        let docs: Vec<(&str, &str, &str)> = titles_.iter().map(|t| (t.as_str(), "", "x")).collect();
        let (_d, ix) = build(&docs);
        let head = ix.head();
        let found = fuzzy_terms(&head, "stone", true);
        assert_eq!(found.len(), TERM_EXPANSION_CAP);
        assert_eq!(head.term(found[0]), b"stoneware");
    }

    #[test]
    fn a_wrong_first_letter_sharing_its_lead_byte_is_not_a_typo_match() {
        // д and к both start with the UTF-8 byte 0xD0
        let (_d, ix) = build(&[("книга", "", "x")]);
        let head = ix.head();
        assert!(fuzzy_terms(&head, "днига", false).is_empty());
        assert_eq!(fuzzy_terms(&head, "кнгиа", false).len(), 1);
    }

    #[test]
    fn lev() {
        assert_eq!(lev_le(b"kitten", b"sitting", 3), Some(3));
        assert_eq!(lev_le(b"kitten", b"sitting", 2), None);
        assert_eq!(lev_le(b"abc", b"abc", 0), Some(0));
        // an adjacent swap is one edit, also at either end and in multi-byte text
        assert_eq!(lev_le(b"recieve", b"receive", 1), Some(1));
        assert_eq!(lev_le(b"ab", b"ba", 1), Some(1));
        assert_eq!(lev_le(b"abcdef", b"abcdfe", 1), Some(1));
        let (x, y): (Vec<char>, Vec<char>) = ("cafés".chars().collect(), "caéfs".chars().collect());
        assert_eq!(lev_le(&x, &y, 1), Some(1));
        // two separate swaps are two edits; a swap of letters two apart is not one
        assert_eq!(lev_le(b"abcd", b"badc", 1), None);
        assert_eq!(lev_le(b"abcd", b"badc", 2), Some(2));
        assert_eq!(lev_le(b"abc", b"cba", 1), None);
    }

    #[test]
    fn a_typo_is_scored_only_against_words_with_the_right_first_letter() {
        // `casketball` is one edit from the query but starts with the wrong letter
        let (_d, ix) = build(&[
            ("baskatbald casketball", "", "x"),
            ("historic basketbals technique", "", "x"),
        ]);
        assert_eq!(
            titles(&ix, "basketball")[0],
            "historic basketbals technique"
        );
    }

    #[test]
    fn swapped_adjacent_letters_count_as_one_typo() {
        let (_d, ix) = build(&[
            ("believe", "", "x"),
            ("receive", "", "x"),
            ("relieve", "", "x"),
        ]);
        assert_eq!(titles(&ix, "beleive")[0], "believe");
        assert_eq!(titles(&ix, "recieve")[0], "receive");
    }

    /// The edit distance as first written: a fresh table per prefix length.
    fn edit_cost_reference(q: &[char], w: &[char], k: usize, prefix: bool) -> Option<usize> {
        fn lev(a: &[char], b: &[char], k: usize) -> Option<usize> {
            if a.len().abs_diff(b.len()) > k || a.len() > 64 || b.len() > 64 {
                return None;
            }
            let mut d = vec![vec![0usize; b.len() + 1]; a.len() + 1];
            for (i, row) in d.iter_mut().enumerate() {
                row[0] = i;
            }
            for (j, cell) in d[0].iter_mut().enumerate() {
                *cell = j;
            }
            for i in 1..=a.len() {
                for j in 1..=b.len() {
                    let cost = usize::from(a[i - 1] != b[j - 1]);
                    let mut v = (d[i - 1][j] + 1)
                        .min(d[i][j - 1] + 1)
                        .min(d[i - 1][j - 1] + cost);
                    if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                        v = v.min(d[i - 2][j - 2] + 1);
                    }
                    d[i][j] = v;
                }
            }
            (d[a.len()][b.len()] <= k).then_some(d[a.len()][b.len()])
        }
        let full = lev(q, w, k);
        let pre = prefix
            .then(|| {
                (q.len().saturating_sub(k)..=(q.len() + k).min(w.len()))
                    .filter_map(|n| lev(q, &w[..n], k))
                    .min()
            })
            .flatten();
        full.into_iter().chain(pre).min()
    }

    #[test]
    fn edit_cost_matches_a_table_per_prefix_on_random_words() {
        // xorshift, so the cases are the same every run
        let mut state = 0x2545_f491_4f6c_dd1du64;
        let mut next = move |n: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % n as u64) as usize
        };
        let alphabet: Vec<char> = "abcdeé".chars().collect();
        for case in 0..200_000 {
            let long = case % 50 == 0;
            let word = |next: &mut dyn FnMut(usize) -> usize, max: usize| -> Vec<char> {
                let len = next(max + 1);
                (0..len).map(|_| alphabet[next(alphabet.len())]).collect()
            };
            let q = word(&mut next, if long { 70 } else { 9 });
            let w = if next(3) == 0 {
                // the query with an edit or two, or a continuation of it
                let mut w = q.clone();
                for _ in 0..next(3) {
                    match next(3) {
                        0 if !w.is_empty() => {
                            let at = next(w.len());
                            w.remove(at);
                        }
                        1 => w.insert(next(w.len() + 1), alphabet[next(alphabet.len())]),
                        _ => w.push(alphabet[next(alphabet.len())]),
                    }
                }
                w
            } else {
                word(&mut next, if long { 70 } else { 12 })
            };
            for k in 0..=2 {
                for prefix in [false, true] {
                    assert_eq!(
                        edit_cost(&q, &w, k, prefix),
                        edit_cost_reference(&q, &w, k, prefix),
                        "{q:?} {w:?} k={k} prefix={prefix}"
                    );
                }
            }
        }
    }
}
