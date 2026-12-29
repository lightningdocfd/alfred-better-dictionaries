mod markers;
mod repair;
mod rows;

use super::*;
use crate::cache::page_path;
use crate::index::Builder;
use crate::item::{DocRec, Prepared};
use crate::pack::{index_ok, pack_and_index, single_definition_pack};
use crate::store::register_dict;
use std::cell::RefCell;
use std::time::{Duration, SystemTime};

fn temp() -> DataDir {
    DataDir::create(std::env::temp_dir().join(format!("bd-lookup-{}", uuid::Uuid::new_v4())))
        .unwrap()
}

/// One-document index for dictionary `id` and its open pack; the definition is `pack` if
/// given, else the pack holds bytes that are not a definition.
fn one_doc(data: &DataDir, id: &str, pack: Option<&[u8]>) -> (Index, File) {
    std::fs::create_dir_all(data.dict_dir(id)).unwrap();
    let (bytes, off, len, start, size) = match pack {
        Some(html) => single_definition_pack(html),
        None => (vec![0u8; 10], 0, 10, 0, 0),
    };
    std::fs::write(data.pack(id), bytes).unwrap();
    let mut b = Builder::new();
    b.add(&Prepared {
        rec: DocRec {
            title: "word".into(),
            forms: String::new(),
            name: "n0.html".into(),
            off,
            len,
            start,
            size,
        },
        full_terms: vec![],
        shown: Default::default(),
    });
    b.finish(data.index(id)).unwrap();
    (
        Index::open(data.index(id)).unwrap(),
        File::open(data.pack(id)).unwrap(),
    )
}

const HELLO: &[u8] = br#"<d:entry d:title="word">hello</d:entry>"#;

#[test]
fn index_ok_checks_the_recorded_pack_length() {
    let data = temp();
    std::fs::create_dir_all(data.dict_dir("d")).unwrap();
    std::fs::write(data.pack("d"), [0u8; 30]).unwrap();
    let build = |pack_len: Option<u64>| {
        let mut b = Builder::new();
        if let Some(l) = pack_len {
            b.set_pack_len(l);
        }
        b.finish(data.index("d")).unwrap();
    };
    build(Some(30));
    assert!(index_ok(&data, "d"));
    build(Some(31));
    assert!(!index_ok(&data, "d"));
    // an index that records no pack length is still accepted
    build(None);
    assert!(index_ok(&data, "d"));
}

fn key(tier: u64, title_chars: u64, doc: u32) -> u64 {
    (tier << 48) | (0xFFFF - title_chars) << 32 | u64::from(u32::MAX - doc)
}

fn hit(doc: u32, tier: u64, chars: u64) -> Hit {
    Hit {
        doc,
        key: key(tier, chars, doc),
    }
}

fn order(mut v: Vec<(usize, Hit)>) -> Vec<(usize, u32)> {
    order_hits(&mut v, |i| i == 1);
    v.into_iter().map(|(i, h)| (i, h.doc)).collect()
}

#[test]
fn equal_tier_and_length_follow_dictionary_order() {
    // dictionary 1's doc id is smaller, so its raw key is larger
    let got = order(vec![(1, hit(1, 70, 4)), (0, hit(900, 70, 4))]);
    assert_eq!(got, vec![(0, 900), (1, 1)]);
}

#[test]
fn tier_and_title_length_beat_dictionary_order() {
    let got = order(vec![(0, hit(1, 60, 4)), (1, hit(9, 70, 4))]);
    assert_eq!(got, vec![(1, 9), (0, 1)]);
    let got = order(vec![(0, hit(1, 70, 9)), (1, hit(9, 70, 4))]);
    assert_eq!(got, vec![(1, 9), (0, 1)]);
}

#[test]
fn same_dictionary_keeps_key_order() {
    let got = order(vec![(0, hit(7, 70, 4)), (0, hit(3, 70, 4))]);
    assert_eq!(got, vec![(0, 3), (0, 7)]);
}

#[test]
fn definition_text_hits_take_turns_between_dictionaries() {
    // tiers below the typo tier are scored per dictionary, so only their order in it counts
    let got = order(vec![
        (0, hit(1, 42, 4)),
        (0, hit(2, 25, 4)),
        (1, hit(3, 44, 4)),
        (1, hit(4, 42, 4)),
        (1, hit(5, 40, 4)),
    ]);
    assert_eq!(got, vec![(0, 1), (1, 3), (1, 4), (0, 2), (1, 5)]);
}

#[test]
fn title_matches_still_come_before_every_definition_text_hit() {
    let got = order(vec![
        (0, hit(1, 42, 4)),
        (1, hit(2, 80, 9)),
        (1, hit(3, 50, 4)),
    ]);
    assert_eq!(got, vec![(1, 2), (1, 3), (0, 1)]);
}

#[test]
fn a_partial_thesaurus_match_waits_but_one_with_every_word_takes_its_turn() {
    // dictionary 1 is the thesaurus; 25 is a partial match, 40 has every word
    let got = order(vec![
        (0, hit(1, 40, 4)),
        (0, hit(2, 25, 4)),
        (1, hit(3, 25, 4)),
        (1, hit(4, 25, 4)),
    ]);
    assert_eq!(got, vec![(0, 1), (0, 2), (1, 3), (1, 4)]);
    let buried = Hit {
        doc: 3,
        key: hit(3, 40, 4).key & !(3 << 46),
    };
    let got = order(vec![(0, hit(1, 40, 4)), (0, hit(2, 40, 4)), (1, buried)]);
    assert_eq!(got, vec![(0, 1), (1, 3), (0, 2)]);
}

/// Import `(title, definition)` entries as dictionary `id`, titled `name`.
fn import(data: &DataDir, id: &str, name: &str, entries: &[(&str, &str)]) {
    let words = entries
        .iter()
        .map(|(t, text)| {
            let xml = format!(
                r#"<d:entry d:title="{t}"><span class="se1"><span d:def="1" class="df">{text}</span></span></d:entry>"#
            );
            (t.to_string(), vec![xml])
        })
        .collect();
    pack_and_index(data, id, words).unwrap();
    register_dict(data, name, id).unwrap();
}

#[test]
fn a_full_thesaurus_does_not_push_out_the_dictionarys_own_entry() {
    let data = temp();
    import(
        &data,
        "com-apple-dictionary-NOAD",
        "Dictionary",
        &[
            ("croak", "die; kick the bucket"),
            ("expire", "die; kick the bucket"),
            ("bucket", "a pail for carrying water"),
        ],
    );
    let synonyms: Vec<(String, &str)> = (0..12)
        .map(|i| (format!("syn{i}"), "perish, kick the bucket"))
        .collect();
    let synonyms: Vec<(&str, &str)> = synonyms.iter().map(|(t, x)| (t.as_str(), *x)).collect();
    import(&data, "com-apple-dictionary-OAWT", "Thesaurus", &synonyms);
    std::fs::write(data.file("setup.done"), "").unwrap();
    let out = lookup_with(
        &data,
        &data.file("wf"),
        "kick the bucket",
        &|_, _| panic!("no job is needed"),
        &query::search,
    )
    .unwrap();
    let titles: Vec<&str> = out["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x["title"].as_str().unwrap())
        .collect();
    assert_eq!(titles.len(), LIMIT, "{titles:?}");
    assert!(titles.iter().any(|t| t.starts_with("bucket")), "{titles:?}");
}

/// A data folder with a healthy dictionary `good` ("word"), setup finished.
fn data_with_good_dict() -> DataDir {
    let data = temp();
    let words = vec![(
        "word".to_string(),
        vec![String::from_utf8(HELLO.into()).unwrap()],
    )];
    pack_and_index(&data, "good", words).unwrap();
    register_dict(&data, "Good", "good").unwrap();
    std::fs::write(data.file("setup.done"), "").unwrap();
    data
}

/// Add a registered dictionary whose index is missing but whose pack exists.
fn add_broken_dict(data: &DataDir) {
    let words = vec![(
        "word".to_string(),
        vec![String::from_utf8(HELLO.into()).unwrap()],
    )];
    pack_and_index(data, "bad", words).unwrap();
    register_dict(data, "Bad", "bad").unwrap();
    std::fs::remove_file(data.index("bad")).unwrap();
}

fn titles(v: &Value) -> Vec<String> {
    v["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["title"].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn a_healthy_lookup_starts_no_job() {
    let data = data_with_good_dict();
    let started = RefCell::new(vec![]);
    let spawn = |_: &DataDir, job: Job| started.borrow_mut().push(job);
    let v = lookup_with(&data, &data.file("wf"), "word", &spawn, &query::search).unwrap();
    assert_eq!(titles(&v), ["word"]);
    assert!(started.borrow().is_empty());
    std::fs::remove_dir_all(data.path()).unwrap();
}

#[test]
fn an_unwritable_data_folder_is_reported_not_papered_over() {
    let data = data_with_good_dict();
    std::fs::remove_dir_all(data.path()).unwrap();
    std::fs::write(data.path(), "a file where the folder should be").unwrap();
    let spawn = |_: &DataDir, _: Job| {};
    let v = lookup_with(&data, &data.file("wf"), "word", &spawn, &query::search).unwrap();
    assert!(titles(&v)[0].contains("not writable"));
    std::fs::remove_file(data.path()).unwrap();
}

#[test]
fn entity_escaped_titles_are_shown_decoded() {
    let data = temp();
    let words = vec![(
        "Q &amp; A".to_string(),
        vec![r#"<d:entry d:title="Q &amp; A">questions</d:entry>"#.to_string()],
    )];
    pack_and_index(&data, "d", words).unwrap();
    register_dict(&data, "D", "d").unwrap();
    std::fs::write(data.file("setup.done"), "").unwrap();
    let spawn = |_: &DataDir, _: Job| {};
    let v = lookup_with(&data, &data.file("wf"), "Q&A", &spawn, &query::search).unwrap();
    assert_eq!(titles(&v), ["Q & A"]);
    assert_ne!(
        v["items"][0]["valid"], false,
        "the definition still pairs with its entry"
    );
    std::fs::remove_dir_all(data.path()).unwrap();
}

#[test]
fn imported_dicts_need_an_items_array() {
    let data = temp();
    assert!(imported_dicts(&data).unwrap().is_empty());
    std::fs::write(data.file("imported.json"), r#"{"items": "x"}"#).unwrap();
    assert!(imported_dicts(&data).is_err());
    std::fs::write(
        data.file("imported.json"),
        r#"{"items": [{"title": "A", "arg": "a"}, {"title": "no arg"}]}"#,
    )
    .unwrap();
    assert_eq!(
        imported_dicts(&data).unwrap(),
        vec![DictRef {
            title: "A".into(),
            id: "a".into()
        }]
    );
    std::fs::remove_dir_all(data.path()).unwrap();
}

#[test]
fn rows_run_on_the_pool_or_in_sequence_and_keep_their_order() {
    let items: Vec<u32> = (0..9).collect();
    let here = std::thread::current().id();
    // later items finish first, so only the collect keeps the order
    let work = |n: &u32| {
        std::thread::sleep(Duration::from_millis(u64::from(9 - n) * 3));
        (*n, std::thread::current().id())
    };
    let pool = row_pool(items.len());
    let pooled = map_rows(&items, work, pool.as_ref());
    assert!(pooled.iter().all(|(_, t)| *t != here), "ran on the pool");
    let sequential = map_rows(&items, work, None);
    assert!(
        sequential.iter().all(|(_, t)| *t == here),
        "ran in sequence"
    );
    for rows in [pooled, sequential] {
        let order: Vec<u32> = rows.iter().map(|(n, _)| *n).collect();
        assert_eq!(order, items);
    }
    assert!(row_pool(0).is_none() && row_pool(1).is_none());
    assert!(row_pool(2).is_some());
}

#[test]
fn rows_built_side_by_side_keep_the_ranked_order() {
    let data = temp();
    let words: Vec<(String, Vec<String>)> = [
        "wordiest",
        "word",
        "wordy",
        "words",
        "wordier",
        "wordplay",
        "wordless",
        "wording",
        "wordbook",
        "wordsmith",
    ]
    .iter()
    .map(|w| {
        (
            w.to_string(),
            vec![format!(r#"<d:entry d:title="{w}">{w} sense</d:entry>"#)],
        )
    })
    .collect();
    pack_and_index(&data, "d", words).unwrap();
    register_dict(&data, "D", "d").unwrap();
    std::fs::write(data.file("setup.done"), "").unwrap();
    let spawn = |_: &DataDir, _: Job| {};
    let v = lookup_with(&data, &data.file("wf"), "word", &spawn, &query::search).unwrap();
    assert_eq!(
        titles(&v),
        // shorter titles first, then the order the dictionary lists them in
        [
            "word", "wordy", "words", "wordier", "wording", "wordiest", "wordplay", "wordless",
            "wordbook"
        ]
    );
    for (i, item) in v["items"].as_array().unwrap().iter().enumerate() {
        let t = item["title"].as_str().unwrap();
        assert_eq!(item["subtitle"], format!("[D] {t} sense"), "row {i}");
    }
    std::fs::remove_dir_all(data.path()).unwrap();
}

#[test]
fn a_title_spelled_as_typed_beats_dictionary_order() {
    let data = temp();
    import(&data, "one", "One", &[("C", "the third letter")]);
    import(&data, "two", "Two", &[("C++", "a programming language")]);
    let spawn = |_: &DataDir, _: Job| {};
    let v = lookup_with(&data, &data.file("wf"), "C++", &spawn, &query::search).unwrap();
    assert_eq!(v["items"][0]["title"], "C++", "{v}");
}
