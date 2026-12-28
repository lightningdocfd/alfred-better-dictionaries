//! Typo tolerance: bounded edit distances, and the terms and entries they bring in.
use super::TERM_EXPANSION_CAP;
use crate::index::{Index, Terms};
use crate::text::tokens;

/// Total edits between the query words and their closest title/form words (last word may be a
/// prefix); a word counts only if it starts with the query word's first letter, as in discovery.
pub(super) fn typo_distance(ix: &Index, doc: u32, qt: &[String]) -> usize {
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
            let swapped: Option<Vec<char>> = swapped_start(q).map(|s| s.chars().collect());
            words
                .iter()
                .filter_map(|wc| {
                    if wc.first() == qc.first() {
                        edit_cost(&qc, wc, k, j == last)
                    } else {
                        let s = swapped.as_ref()?;
                        let found = wc == s || (j == last && wc.starts_with(s));
                        found.then_some(1)
                    }
                })
                .min()
                .unwrap_or(k + 1)
        })
        .sum()
}

/// Edits (at most `k`) between query word `q` and term `w`; with `prefix`, also against any
/// beginning of `w` of about the query's length (the user is still typing).
pub(super) fn edit_cost<T: PartialEq + Copy>(
    q: &[T],
    w: &[T],
    k: usize,
    prefix: bool,
) -> Option<usize> {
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

/// Bounded edit distance (None if more than `k`), counting a swap of two adjacent letters as one
/// edit (optimal string alignment), as typo-tolerant search engines do. Words up to 64 units.
pub(super) fn lev_le<T: PartialEq + Copy>(a: &[T], b: &[T], k: usize) -> Option<usize> {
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

/// `tok` with its first two letters swapped back, the one mistake in a first letter that is
/// looked for (anything else would mean scanning every term). Words long enough for typos only.
fn swapped_start(tok: &str) -> Option<String> {
    let mut c = tok.chars();
    let (a, b) = (c.next()?, c.next()?);
    (a != b && typos_allowed(tok) > 0).then(|| [b, a].into_iter().chain(c).collect())
}

/// Terms within the typo budget of `tok`, nearest first (then term order), capped at
/// `TERM_EXPANSION_CAP`. For the last word, also terms whose *beginning* is within budget.
pub(super) fn fuzzy_terms(t: &Terms<'_>, tok: &str, prefix: bool) -> Vec<usize> {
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
    if let Some(s) = swapped_start(tok) {
        let (lo, hi) = if prefix {
            t.prefix_range(s.as_bytes())
        } else {
            t.exact(s.as_bytes()).map_or((0, 0), |i| (i, i + 1))
        };
        found.extend((lo..hi.min(lo + TERM_EXPANSION_CAP)).map(|i| (1, i)));
    }
    found.sort_unstable();
    found.truncate(TERM_EXPANSION_CAP);
    found.into_iter().map(|(_, i)| i).collect()
}
