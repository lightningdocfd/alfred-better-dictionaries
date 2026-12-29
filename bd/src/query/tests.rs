mod definition;
mod tiers;
mod typos;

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
        ("run", "", "to run out of time"),
        ("out of date", "", "no longer run out of use"),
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
fn the_definition_tier_never_holds_more_than_the_limit_of_keys() {
    for limit in [0, 1, 3, 100, 200] {
        let mut top = Top::new();
        // 101 is prime, so this offers 0..101 once each, out of order
        for i in 0..101u64 {
            let key = i * 37 % 101;
            keep_top(&mut top, limit, key, key as u32 + 1);
            assert!(top.len() <= limit);
        }
        let mut kept: Vec<(u64, u32)> = top.into_iter().map(|Reverse(k)| k).collect();
        kept.sort_unstable();
        let want: Vec<(u64, u32)> = (0..101u64)
            .skip(101usize.saturating_sub(limit))
            .map(|k| (k, k as u32 + 1))
            .collect();
        assert_eq!(kept, want, "limit {limit}");
    }
}
