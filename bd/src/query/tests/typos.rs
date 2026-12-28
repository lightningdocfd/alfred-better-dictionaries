//! Typo tolerance and the edit distances behind it.
use super::*;
use crate::query::typos::{edit_cost, lev_le};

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
    // the last word may still be unfinished, so its typo is counted against the term's beginning
    let (_d, ix) = build(&[("stringent", "", "x")]);
    assert_eq!(titles(&ix, "strng"), ["stringent"]);
}

#[test]
fn exact_and_prefix_beat_any_typo_match() {
    let (_d, ix) = build(&[("zebre", "", "x"), ("zebrat", "", "x"), ("zebra", "", "x")]);
    assert_eq!(titles(&ix, "zebra"), ["zebra", "zebrat", "zebre"]);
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
fn typo_with_an_extra_letter_mid_word_finds_the_longer_term() {
    let (_d, ix) = build(&[("government", "", "x"), ("zebra", "", "x")]);
    assert_eq!(titles(&ix, "ggovern")[0], "government");
    assert_eq!(titles(&ix, "governmnt")[0], "government");
}

#[test]
fn the_typo_budget_grows_with_the_length_of_the_word() {
    let words = ["abcd", "abcde", "abcdefgh", "abcdefghi"];
    let docs: Vec<(&str, &str, &str)> = words.iter().map(|w| (*w, "", "x")).collect();
    let (_d, ix) = build(&docs);
    let head = ix.head();
    let near = |q: &str| -> Vec<&[u8]> {
        let found = fuzzy_terms(&head, q, false);
        found.into_iter().map(|i| head.term(i)).collect()
    };
    assert!(near("abxd").is_empty(), "4 letters: no typos");
    assert_eq!(near("abxde"), [b"abcde"], "5 letters: one");
    assert!(near("abxxe").is_empty(), "5 letters: not two");
    assert_eq!(near("abxdefgh"), [b"abcdefgh"], "8 letters: one");
    assert!(near("abxdexgh").is_empty(), "8 letters: not two");
    assert_eq!(near("abxdexghi"), [b"abcdefghi"], "9 letters: two");
    assert!(near("abxdexgxi").is_empty(), "9 letters: not three");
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
    // words of up to 64 letters are compared, longer ones never
    let long = |n: usize| vec!['a'; n];
    assert_eq!(lev_le(&long(64), &long(64), 2), Some(0));
    assert_eq!(lev_le(&long(65), &long(64), 2), None);
    assert_eq!(lev_le(&long(64), &long(65), 2), None);
    assert_eq!(lev_le(&long(65), &long(65), 2), None);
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

#[test]
fn the_first_two_letters_may_be_swapped() {
    let (_d, ix) = build(&[
        ("believe", "believed", "x"),
        ("belie", "", "x"),
        ("form", "", "x"),
    ]);
    assert_eq!(titles(&ix, "eblieve"), ["believe"]);
    assert_eq!(titles(&ix, "ebliev"), ["believe"]);
    // nothing else about a wrong first letter is guessed
    assert!(titles(&ix, "relieve").is_empty());
    assert!(titles(&ix, "eblieev").is_empty());
    // and words too short for typos are left alone
    assert!(titles(&ix, "ofrm").is_empty());
}
