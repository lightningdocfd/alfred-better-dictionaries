//! The tier each kind of match earns, as the table in the query module gives them.
use super::*;

/// The titles found for `q` with their tiers, best first.
fn ranked(ix: &Index, q: &str) -> Vec<(String, u64)> {
    search(ix, q, 9)
        .iter()
        .map(|h| (ix.doc(h.doc).title.to_string(), tier_of(h.key)))
        .collect()
}

fn hit(title: &str, tier: u64) -> (String, u64) {
    (title.to_string(), tier)
}

#[test]
fn each_kind_of_match_earns_its_tier() {
    let (_d, ix) = build(&[
        ("heart block", "", "a delay"),
        ("mouse", "mice", "a rodent"),
        ("bundle branch block", "", "x"),
        ("sinus", "node", "x"),
        ("lantern", "", "a lamp with a glass casing"),
    ]);
    for (query, title, tier) in [
        ("heart block", "heart block", T_EXACT),
        ("mice", "mouse", T_FORM),
        ("heart bl", "heart block", T_PREFIX),
        ("block heart", "heart block", T_TITLE_WORDS),
        ("block bran", "bundle branch block", T_TITLE_WORDS),
        ("sinus node", "sinus", T_HEAD_WORDS),
        ("node sin", "sinus", T_HEAD_WORDS),
        ("lantren", "lantern", T_TYPO),
        ("heart block therapy", "heart block", T_PHRASE + 2),
        (
            "bundle branch block therapy",
            "bundle branch block",
            T_PHRASE + 3,
        ),
        ("glass lamp", "lantern", T_FULL),
        ("glass casi", "lantern", T_FULL),
        ("glass lantern", "lantern", T_FULL + 2),
    ] {
        let best = ranked(&ix, query);
        assert_eq!(best.first(), Some(&hit(title, tier)), "{query}: {best:?}");
    }
}

#[test]
fn a_short_or_function_word_no_entry_uses_does_not_spoil_a_full_match() {
    let (_d, ix) = build(&[("lantern", "", "a lamp with a glass casing")]);
    for query in ["glass xq lamp", "glass this lamp"] {
        assert_eq!(ranked(&ix, query), [hit("lantern", T_FULL)], "{query}");
    }
    // a longer unknown word leaves only a partial match
    let partial = ranked(&ix, "glass xqzzy lamp");
    assert!(partial[0].1 < T_FULL, "{partial:?}");
}

#[test]
fn partial_matches_are_scored_by_rarity_place_and_exactness() {
    let (_d, ix) = build(&[
        ("alpha", "", "one"),
        ("second", "", "mentions alpha"),
        ("fourth", "", "mentions alpha"),
        ("third", "", "mentions beta"),
        ("fifth", "", "mentions beta"),
        ("sixth", "", "mentions betamax"),
        ("other", "", "nothing"),
    ]);
    // weights: alpha ln(8/4) + 0.1, being in three of the seven entries, and beta ln(8/3) + 0.1,
    // being in two; doubled in a title, 0.4 of it for a mere beginning; the tier is 20 plus 19
    // times the share of twice the sum of the weights
    assert_eq!(
        ranked(&ix, "alpha beta"),
        [
            hit("alpha", 28),
            hit("third", 25),
            hit("fifth", 25),
            hit("second", 24),
            hit("fourth", 24),
            hit("sixth", 22)
        ]
    );
}

#[test]
fn every_entry_of_a_title_is_found_whatever_the_route() {
    let (_d, ix) = build(&[
        ("heart block", "", "one"),
        ("heart block", "", "two"),
        ("heart failure", "", "three"),
    ]);
    assert_eq!(
        ranked(&ix, "heart block")[..2],
        vec![hit("heart block", T_EXACT); 2]
    );
    assert_eq!(
        ranked(&ix, "heart block therapy")[..2],
        vec![hit("heart block", T_PHRASE + 2); 2]
    );
}

#[test]
fn a_beginning_shared_by_many_titles_finds_the_shortest() {
    // more titles than a prefix is expanded to, the shortest of them last in term order
    let mut words: Vec<String> = (0..TERM_EXPANSION_CAP + 50)
        .map(|i| format!("saa{i:04}"))
        .collect();
    words.push("szz".into());
    let docs: Vec<(&str, &str, &str)> = words.iter().map(|w| (w.as_str(), "", "x")).collect();
    let (_d, ix) = build(&docs);
    assert_eq!(ranked(&ix, "s")[0], hit("szz", T_PREFIX));
}

#[test]
fn a_typo_in_one_word_is_found_beside_a_short_or_unfinished_one() {
    // the words too short for typos must still match: whole, or as the start of the last word
    let (_d, ix) = build(&[
        ("heart block", "", "x"),
        ("ice cream", "", "x"),
        ("aa", "", "x"),
    ]);
    assert_eq!(ranked(&ix, "haert bl"), [hit("heart block", T_TYPO)]);
    assert_eq!(ranked(&ix, "ice craem"), [hit("ice cream", T_TYPO)]);
    // the first two terms of the index are expanded like any other
    let (_d, ix) = build(&[("aardvark zeta", "", "one")]);
    assert_eq!(
        ranked(&ix, "zeta aard"),
        [hit("aardvark zeta", T_TITLE_WORDS)]
    );
    let (_d, ix) = build(&[("block heart", "", "x")]);
    assert_eq!(ranked(&ix, "haert bl"), [hit("block heart", T_TYPO)]);
}

#[test]
fn a_title_word_that_also_starts_a_form_still_counts_as_a_title_word() {
    let (_d, ix) = build(&[
        ("treatment", "treatments", "one"),
        ("other", "", "atrial"),
        ("p", "", "q"),
        ("r", "", "s"),
    ]);
    assert_eq!(ranked(&ix, "atrial treatm")[1], hit("treatment", 23));
}

#[test]
fn a_part_of_the_query_beats_a_full_list_of_typo_matches() {
    let longer: Vec<String> = (0..9)
        .map(|i| format!("atrial flutter fibrillation w{i}"))
        .collect();
    let mut docs: Vec<(&str, &str, &str)> = longer.iter().map(|w| (w.as_str(), "", "x")).collect();
    docs.push(("atrial flutter", "", "x"));
    let (_d, ix) = build(&docs);
    assert_eq!(
        ranked(&ix, "atrial flutter fibrilation")[0],
        hit("atrial flutter", T_PHRASE + 2)
    );
}

#[test]
fn equal_scores_at_the_candidate_cap_keep_the_lower_doc_ids() {
    let mut docs = vec![("zeta alpha", "", ""); CANDIDATE_CAP];
    // shorter titles would be listed first if any of them got past the cap
    docs.extend([("b alpha", "", ""); 10]);
    let (_d, ix) = build(&docs);
    assert_eq!(titles(&ix, "zzzz alpha"), ["zeta alpha"; 9]);
}

#[test]
fn the_shortest_titles_past_the_prefix_scan_cap_are_ranked() {
    // the scan's cap is filled by titles that sort before the short ones
    let mut words: Vec<String> = (0..PREFIX_SCAN_CAP).map(|i| format!("sa{i:04}x")).collect();
    // lengths are those of the folded title: 2, 3, 3 and 4 characters, then past the prefix
    words.extend(["sz &amp; b", "s-é", "szz", "sz", "t"].map(String::from));
    // a full list of 5 characters, which "sz &amp; b" beats only by its folded length
    words.extend((0..9).map(|i| format!("sb00{i}")));
    let docs: Vec<(&str, &str, &str)> = words.iter().map(|w| (w.as_str(), "", "x")).collect();
    let (_d, ix) = build(&docs);
    let r = ranked(&ix, "s");
    assert_eq!(
        r[..4],
        [
            hit("sz", T_PREFIX),
            hit("s-é", T_PREFIX),
            hit("szz", T_PREFIX),
            hit("sz &amp; b", T_PREFIX)
        ]
    );
    assert_eq!(r[4], hit("sb000", T_PREFIX));
}

#[test]
fn a_whole_form_past_the_prefix_scan_cap_is_ranked_before_shorter_titles() {
    // `CANDIDATE_CAP` title-word matches come before it, so only the title scan can find it
    let mut words: Vec<String> = (0..CANDIDATE_CAP).map(|i| format!("sa {i:04}")).collect();
    words.extend((0..9).map(|i| format!("sb{i}")));
    let mut docs: Vec<(&str, &str, &str)> = words.iter().map(|w| (w.as_str(), "", "x")).collect();
    docs.push(("szzzzzzzzzz", "s", "x"));
    let (_d, ix) = build(&docs);
    let r = ranked(&ix, "s");
    assert_eq!(r[..2], [hit("szzzzzzzzzz", T_FORM), hit("sb0", T_PREFIX)]);
}

#[test]
fn among_exact_titles_the_one_spelled_as_typed_leads() {
    let (_d, ix) = build(&[
        ("C", "", "the third letter"),
        ("c.", "", "century"),
        ("C++", "", "a programming language"),
        ("re", "", "about"),
        ("re-", "", "again"),
        ("Polish", "", "of Poland"),
        ("polish", "", "make shiny"),
        ("cafe", "", "a small restaurant"),
        ("café", "", "the same"),
        ("S", "", "the letter"),
        ("-s", "", "a plural ending"),
        ("R &amp; D", "", "research"),
        ("r &amp; d", "", "the same"),
    ]);
    for (query, first) in [
        ("C++", "C++"),
        ("c++", "C++"),
        (" C++ ", "C++"),
        ("c.", "c."),
        ("C", "C"),
        ("re-", "re-"),
        ("-s", "-s"),
        ("S", "S"),
        ("Polish", "Polish"),
        ("polish", "polish"),
        ("café", "café"),
        // as macOS may pass it, the accent apart from its letter
        ("cafe\u{301}", "café"),
        ("r & d", "r &amp; d"),
    ] {
        let best = ranked(&ix, query);
        assert_eq!(best[0], hit(first, T_EXACT), "{query}: {best:?}");
    }
    // the rank also decides what survives a short list
    let one = search(&ix, "C++", 1);
    assert_eq!(ix.doc(one[0].doc).title, "C++");
}

#[test]
fn the_forms_of_sigma_differ_only_in_case() {
    let (_d, ix) = build(&[
        ("όδοσ", "", "folded alike only"),
        ("ΟΔΟΣ", "", "a road"),
        ("ı", "", "dotless"),
        ("I", "", "the letter"),
        ("Straße", "", "folded alike only"),
        ("STRASSE", "", "a street"),
    ]);
    for (query, first) in [
        ("οδοσ", "ΟΔΟΣ"),
        ("οδος", "ΟΔΟΣ"),
        ("i", "I"),
        ("strasse", "STRASSE"),
    ] {
        let best = ranked(&ix, query);
        assert_eq!(best[0], hit(first, T_EXACT), "{query}: {best:?}");
    }
}

#[test]
fn a_long_title_is_exact_only_when_all_of_it_is_typed() {
    let cut = "one two three four five six seven eight nine ten eleven twelve";
    let whole = format!("{cut} thirteen fourteen");
    let other = format!("{cut} thirteen other");
    let form = format!("{cut} thirteen forms");
    let (_d, ix) = build(&[
        (cut, "", "x"),
        (&other, "", "x"),
        (&whole, "", "x"),
        ("proverb", &form, "x"),
    ]);
    let best = ranked(&ix, &whole);
    assert_eq!(best[0], hit(&whole, T_EXACT), "{best:?}");
    assert!(best[1..].iter().all(|h| h.1 < T_FORM), "{best:?}");
    let best = ranked(&ix, &form);
    assert_eq!(best[0], hit("proverb", T_FORM), "{best:?}");
    assert!(best[1..].iter().all(|h| h.1 < T_FORM), "{best:?}");
    assert_eq!(ranked(&ix, cut)[0], hit(cut, T_EXACT));
}

#[test]
fn an_unfinished_last_word_past_the_term_cap_still_finds_its_title() {
    // more terms start with "ne" than a prefix is expanded to, the wanted ones last
    let mut words: Vec<String> = (0..TERM_EXPANSION_CAP)
        .map(|i| format!("nea{i:04}"))
        .collect();
    words.extend(["new york".into(), "newquay harbour".into()]);
    let mut docs: Vec<(&str, &str, &str)> = words.iter().map(|w| (w.as_str(), "", "x")).collect();
    docs.push(("big apple", "york, neville", "x"));
    docs.push(("yorkshire nether", "", "x"));
    let (_d, ix) = build(&docs);
    for query in ["york ne", "york n"] {
        let found = ranked(&ix, query);
        assert_eq!(found[0], hit("new york", T_TITLE_WORDS), "{query}");
        assert!(
            found.contains(&hit("big apple", T_HEAD_WORDS)),
            "{query}: {found:?}"
        );
    }
    // the same when an earlier word is mistyped
    assert_eq!(
        ranked(&ix, "yorkshrie ne")[0],
        hit("yorkshire nether", T_TYPO)
    );
}

#[test]
fn titles_recovered_past_the_term_cap_push_out_nothing_already_found() {
    // a full list of long titles whose "ne" word is past the cap, all before the wanted one
    let nea: Vec<String> = (0..TERM_EXPANSION_CAP)
        .map(|i| format!("nea{i:04}"))
        .collect();
    let long: Vec<String> = (0..CANDIDATE_CAP)
        .map(|i| format!("big old york nez{i:04}"))
        .collect();
    let mut docs: Vec<(&str, &str, &str)> = long.iter().map(|w| (w.as_str(), "", "x")).collect();
    docs.extend(nea.iter().map(|w| (w.as_str(), "", "x")));
    docs.push(("nea0000 york", "", "x"));
    let (_d, ix) = build(&docs);
    assert_eq!(
        ranked(&ix, "york ne")[0],
        hit("nea0000 york", T_TITLE_WORDS)
    );
}

#[test]
fn the_shortest_recovered_titles_survive_a_full_list_of_them() {
    let nea: Vec<String> = (0..TERM_EXPANSION_CAP)
        .map(|i| format!("nea{i:04}"))
        .collect();
    let long: Vec<String> = (0..CANDIDATE_CAP)
        .map(|i| format!("big old york nez{i:04}"))
        .collect();
    let mut docs: Vec<(&str, &str, &str)> = long.iter().map(|w| (w.as_str(), "", "x")).collect();
    docs.extend(nea.iter().map(|w| (w.as_str(), "", "x")));
    docs.push(("new york", "", "x"));
    let (_d, ix) = build(&docs);
    assert_eq!(ranked(&ix, "york ne")[0], hit("new york", T_TITLE_WORDS));
}
