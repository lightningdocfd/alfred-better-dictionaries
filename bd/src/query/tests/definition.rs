//! Order within the definition-text tier, on entries read as an import reads them.
use super::*;
use crate::item::{prepare, Sel};

/// An entry per `(title, first sense, later text)`, in the order given.
fn entries(docs: &[(&str, &str, &str)]) -> (tempdir::Dir, Index) {
    let dir = tempdir::Dir::new();
    let sel = Sel::new().unwrap();
    let mut b = Builder::new();
    for (i, (title, first, later)) in docs.iter().enumerate() {
        let xml = format!(
            r#"<d:entry d:title="{title}"><span class="se1"><span d:def="1" class="df">{first}</span></span> <span class="note">{later}</span></d:entry>"#
        );
        let mut p = prepare(&sel, title, &format!("n{i}"), &xml);
        p.rec.size = xml.len() as u64;
        b.add(&p);
    }
    let path = format!("{}/index.bin", dir.path);
    b.finish(&path).unwrap();
    (dir, Index::open(&path).unwrap())
}

#[test]
fn an_entry_whose_result_line_holds_the_query_comes_before_shorter_titles() {
    let filler = "and much else besides ".repeat(40);
    let apart = format!("{filler} run {filler} away");
    let (_d, ix) = entries(&[
        ("do", "perform an action", &apart),
        ("cut", "divide; run along, then go away", ""),
        ("decamp", "leave in a hurry; run away", ""),
    ]);
    // the words together, then both words, then neither in the line
    assert_eq!(titles(&ix, "run away"), ["decamp", "cut", "do"]);
}

#[test]
fn without_them_in_the_line_the_shorter_entry_comes_first() {
    let filler = "and much else besides ".repeat(40);
    let long = format!("{filler} run away");
    let (_d, ix) = entries(&[
        ("do", "perform an action", &long),
        ("abscond", "leave secretly", "run away"),
    ]);
    assert_eq!(titles(&ix, "run away"), ["abscond", "do"]);
}

#[test]
fn a_buried_name_comes_after_a_common_word() {
    let filler = "and much else besides ".repeat(40);
    let long = format!("{filler} under the weather");
    let (_d, ix) = entries(&[
        ("Monet, Claude", "a painter", "under all weather"),
        ("shelter", "a place giving cover", &long),
    ]);
    assert_eq!(titles(&ix, "under weather"), ["shelter", "Monet, Claude"]);
}

#[test]
fn a_name_comes_after_a_common_word_that_matches_as_well() {
    let (_d, ix) = entries(&[
        ("Parks, Rosa", "refused to give up a seat", ""),
        (
            "surrender",
            "give up, stop resisting an enemy or opponent",
            "",
        ),
    ]);
    assert_eq!(titles(&ix, "give up"), ["surrender", "Parks, Rosa"]);
}

#[test]
fn a_half_typed_last_word_ranks_like_the_whole_one() {
    let (_d, ix) = entries(&[
        ("abscond", "leave secretly", "run away"),
        ("decamp", "leave in a great hurry; run away", ""),
    ]);
    assert_eq!(titles(&ix, "run awa"), titles(&ix, "run away"));
    assert_eq!(titles(&ix, "run awa"), ["decamp", "abscond"]);
}

#[test]
fn a_function_word_in_the_line_is_not_needed() {
    let (_d, ix) = entries(&[
        ("go", "move", "kick the bucket"),
        ("croak", "die, or kick a bucket", "the"),
    ]);
    assert_eq!(titles(&ix, "kick the bucket"), ["croak", "go"]);
}

#[test]
fn the_best_definition_match_is_found_past_the_candidate_cap() {
    // a term in more than an eighth of the entries is not indexed, hence so many entries
    let (hits, n) = (CANDIDATE_CAP + 500, (CANDIDATE_CAP + 500) * 8);
    let dir = tempdir::Dir::new();
    let mut b = Builder::new();
    for i in 0..n {
        let mut p = Prepared {
            rec: DocRec {
                title: format!("t{i}"),
                name: format!("n{i}"),
                off: i as u64,
                len: 1,
                size: 4000,
                ..Default::default()
            },
            full_terms: vec![],
            shown: Default::default(),
        };
        if i < hits {
            p.full_terms.push("zeta".into());
        }
        // the last two matches rank first: one by its result line, one by its size
        if i == hits - 2 {
            p.shown.subtitle = "the letter zeta".into();
        }
        if i == hits - 1 {
            p.rec.size = 40;
        }
        b.add(&p);
    }
    let path = format!("{}/index.bin", dir.path);
    b.finish(&path).unwrap();
    let ix = Index::open(&path).unwrap();
    let expected = [format!("t{}", hits - 2), format!("t{}", hits - 1)];
    assert_eq!(titles(&ix, "zeta")[..2], expected);
}
