//! What a row shows, and the definition pages behind it.
use super::*;
use crate::cache::pack_rev;
use crate::index::ShownView;
use crate::item;
use crate::lookup::rows::message_rerun;
use crate::store::modified_within;
use crate::text::content_hash;

#[test]
fn ui_rows_keep_the_result_actions_and_start_the_preview() {
    let out = ui_action(
        None,
        "word",
        &json!({"items": [{
            "title": "word",
            "subtitle": "[D] a definition",
            "arg": "/a path/w.html",
            "mods": {"cmd": {"arg": "wɜrd"}}
        }]}),
        None,
    );
    let ids = &out["update"]["ids"];
    assert_eq!(
        ids["results"]["data"],
        json!({"type": "basic", "src": [{
            "uid": "row-1",
            "title.text": "word",
            "subtitle.text": "[D] a definition",
            "page": "/a path/w.html",
            "open": "/a path/w.html",
            "pron": "wɜrd"
        }]}),
    );
    assert_eq!(ids["results"]["select"], "row-1");
    assert_eq!(ids["preview"]["src"], "/a path/w.html");
    assert_eq!(out["pulse"], json!({"interval": 0}));
}

#[test]
fn ui_messages_show_a_blank_page_and_pulse_with_the_latest_query() {
    let data = temp();
    let out = ui_action(
        Some(&data),
        "word",
        &message_rerun("Waiting", "Progress", 2),
        None,
    );
    assert_eq!(out["variables"]["bd_query"], "word");
    let ids = &out["update"]["ids"];
    let row = &ids["results"]["data"]["src"][0];
    assert_eq!(row["title.text"], "Waiting");
    assert_eq!(row["subtitle.text"], "Progress");
    assert_eq!(row["open"], "");
    assert_eq!(row["pron"], "");
    assert_eq!(ids["preview"]["src"], row["page"]);
    let page = Path::new(row["page"].as_str().unwrap());
    assert!(page.starts_with(data.cache()));
    assert!(std::fs::read_to_string(page)
        .unwrap()
        .contains("<body></body>"));
    assert_eq!(
        out["pulse"],
        json!({"src": "./ui.sh", "args": ["{var:bd_query}", "{var:bd_rows}"], "intervalmode": "regular", "interval": 2}),
    );

    let out = ui_action(
        None,
        "new word",
        &message("Error", "Data folder unavailable"),
        None,
    );
    assert_eq!(out["variables"]["bd_query"], "new word");
    assert_eq!(
        out["update"]["ids"]["results"]["data"]["src"][0]["page"],
        ""
    );
    assert!(out["update"]["ids"].get("preview").is_none());
    assert_eq!(out["pulse"], json!({"interval": 0}));
    std::fs::remove_dir_all(data.path()).unwrap();
}

#[test]
fn ui_keeps_repair_messages_within_the_row_limit() {
    let mut items = vec![json!({"title": "word", "arg": "/word.html"}); LIMIT];
    items.push(json!({"title": "Index repair", "valid": false}));
    let out = ui_action(None, "word", &json!({"items": items}), None);
    let rows = out["update"]["ids"]["results"]["data"]["src"]
        .as_array()
        .unwrap();
    assert_eq!(rows.len(), LIMIT);
    assert_eq!(rows[LIMIT - 1]["title.text"], "Index repair");
}

#[test]
fn ui_never_shows_more_rows_than_the_limit_even_of_messages() {
    let items = vec![json!({"title": "files are missing", "valid": false}); LIMIT + 3];
    let out = ui_action(None, "word", &json!({"items": items}), None);
    let rows = out["update"]["ids"]["results"]["data"]["src"]
        .as_array()
        .unwrap();
    assert_eq!(rows.len(), LIMIT);
}

#[test]
fn ui_writes_the_blank_page_only_for_a_row_without_one() {
    let data = temp();
    let items = json!({"items": [{"title": "word", "arg": "/word.html"}]});
    ui_action(Some(&data), "word", &items, None);
    assert!(!data.cache().join("blank.html").exists());
    ui_action(Some(&data), "zzz", &json!({"items": []}), None);
    assert!(data.cache().join("blank.html").exists());
    std::fs::remove_dir_all(data.path()).unwrap();
}

#[test]
fn script_filter_rows_keep_quicklook_and_pronunciation_without_option_return() {
    let data = temp();
    let (ix, pack) = one_doc(&data, "d1", Some(HELLO));
    let v = item_json(
        &Sel::new().unwrap(),
        &PageCache::new(&data, data.path()),
        "d1",
        &pack,
        &ix.doc(0),
        &ix.shown(0),
        None,
    );
    assert!(v["mods"].get("alt").is_none());
    assert_eq!(v["quicklookurl"], v["arg"]);
    let ipa = r#"<d:entry d:title="word"><span d:prn="IPA" class="ph t_IPA">wɜrd</span></d:entry>"#
        .as_bytes();
    let (ix, pack) = one_doc(&data, "d2", Some(ipa));
    let v = item_json(
        &Sel::new().unwrap(),
        &PageCache::new(&data, data.path()),
        "d2",
        &pack,
        &ix.doc(0),
        &ix.shown(0),
        None,
    );
    assert!(v["mods"].get("alt").is_none());
    assert_eq!(v["mods"]["cmd"]["arg"], "wɜrd");
    std::fs::remove_dir_all(data.path()).unwrap();
}

#[test]
fn unreadable_definition_is_not_cached() {
    let data = temp();
    let (ix, pack) = one_doc(&data, "d1", None);
    let v = item_json(
        &Sel::new().unwrap(),
        &PageCache::new(&data, data.path()),
        "d1",
        &pack,
        &ix.doc(0),
        &ix.shown(0),
        None,
    );
    assert_eq!(v["title"], "word");
    assert_eq!(v["valid"], false);
    assert!(!page_path(&data, "d1", &pack_rev(&pack).unwrap(), "n0.html").exists());
    std::fs::remove_dir_all(data.path()).unwrap();
}

#[test]
fn readable_definition_is_cached() {
    let data = temp();
    let (ix, pack) = one_doc(&data, "d1", Some(HELLO));
    let v = item_json(
        &Sel::new().unwrap(),
        &PageCache::new(&data, data.path()),
        "d1",
        &pack,
        &ix.doc(0),
        &ix.shown(0),
        None,
    );
    let path = page_path(&data, "d1", &pack_rev(&pack).unwrap(), "n0.html");
    assert_eq!(v["arg"], path.to_string_lossy().as_ref());
    assert!(std::fs::read_to_string(&path).unwrap().contains("hello"));
    std::fs::remove_dir_all(data.path()).unwrap();
}

#[test]
fn a_stale_cached_page_is_rewritten() {
    let data = temp();
    let (ix, pack) = one_doc(&data, "d1", Some(HELLO));
    let path = page_path(&data, "d1", &pack_rev(&pack).unwrap(), "n0.html");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, "<html><body></body></html>").unwrap();
    item_json(
        &Sel::new().unwrap(),
        &PageCache::new(&data, data.path()),
        "d1",
        &pack,
        &ix.doc(0),
        &ix.shown(0),
        None,
    );
    assert!(std::fs::read_to_string(&path).unwrap().contains("hello"));
    std::fs::remove_dir_all(data.path()).unwrap();
}

#[test]
fn another_entrys_definition_is_not_shown() {
    // an old index read against a newer pack: the offset now holds a different entry
    let data = temp();
    let (ix, pack) = one_doc(
        &data,
        "d1",
        Some(br#"<d:entry d:title="other">hi</d:entry>"#),
    );
    let v = item_json(
        &Sel::new().unwrap(),
        &PageCache::new(&data, data.path()),
        "d1",
        &pack,
        &ix.doc(0),
        &ix.shown(0),
        None,
    );
    assert_eq!(v["valid"], false);
    assert!(!page_path(&data, "d1", &pack_rev(&pack).unwrap(), "n0.html").exists());
    std::fs::remove_dir_all(data.path()).unwrap();
}

#[test]
fn a_lookup_reads_the_pack_its_index_was_paired_with_even_after_a_reimport() {
    let data = temp();
    let sense = |s: &str| {
        vec![(
            "word".to_string(),
            vec![format!(r#"<d:entry d:title="word">{s}</d:entry>"#)],
        )]
    };
    pack_and_index(&data, "d", sense("first sense")).unwrap();
    let p = open_paired(&data, "d").unwrap();
    // a re-import publishes a new pack whose entry at the same offset has the same title
    pack_and_index(&data, "d", sense("other sense")).unwrap();
    let v = item_json(
        &Sel::new().unwrap(),
        &PageCache::new(&data, data.path()),
        "d",
        &p.pack,
        &p.index.doc(0),
        &p.index.shown(0),
        None,
    );
    let page = std::fs::read_to_string(v["arg"].as_str().unwrap()).unwrap();
    assert!(page.contains("first sense"), "{page}");
    std::fs::remove_dir_all(data.path()).unwrap();
}

#[test]
fn a_page_that_cannot_be_saved_gives_no_stale_path() {
    let data = temp();
    let (ix, pack) = one_doc(&data, "d1", Some(HELLO));
    std::fs::write(data.cache(), "a file where the cache folder goes").unwrap();
    let v = item_json(
        &Sel::new().unwrap(),
        &PageCache::new(&data, data.path()),
        "d1",
        &pack,
        &ix.doc(0),
        &ix.shown(0),
        None,
    );
    assert_eq!(v["valid"], false);
    assert!(v.get("arg").is_none() && v.get("quicklookurl").is_none());
    assert!(v["subtitle"].as_str().unwrap().contains("Couldn't save"));
    std::fs::remove_dir_all(data.path()).unwrap();
}

#[test]
fn a_row_that_panics_while_rendering_is_shown_as_unavailable() {
    let data = temp();
    let (ix, _pack) = one_doc(&data, "d1", None);
    let v = render_row(&ix.doc(0), || panic!("bad definition"));
    assert_eq!(v["title"], "word");
    assert_eq!(v["valid"], false);
    std::fs::remove_dir_all(data.path()).unwrap();
}

#[test]
fn reuse_refreshes_the_cache_mtime() {
    let data = temp();
    let (ix, _pack) = one_doc(&data, "d1", None);
    let path = PageCache::new(&data, data.path())
        .materialize("d1", "r1", &ix.doc(0), b"x")
        .unwrap();
    let old = SystemTime::now() - Duration::from_secs(10 * 86400);
    std::fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(old)
        .unwrap();
    assert!(!modified_within(&path, 3600));
    PageCache::new(&data, data.path())
        .materialize("d1", "r1", &ix.doc(0), b"x")
        .unwrap();
    assert!(modified_within(&path, 3600));
    std::fs::remove_dir_all(data.path()).unwrap();
}

#[test]
fn the_precomputed_line_is_the_one_display_derives() {
    let data = temp();
    let ipa = r#"<d:entry d:title="word"><span class="infg">(words)</span><span d:prn="IPA" class="ph t_IPA">wɜrd, wərd</span><span d:def="1">a unit of language</span></d:entry>"#;
    pack_and_index(&data, "d", vec![("word".into(), vec![ipa.into()])]).unwrap();
    let p = open_paired(&data, "d").unwrap();
    let sel = Sel::new().unwrap();
    let pages = PageCache::new(&data, data.path());
    let (d, shown) = (p.index.doc(0), p.index.shown(0));
    assert_eq!(
        (shown.subtitle, shown.pron),
        (item::display(&sel, ipa).0.as_str(), "wɜrd"),
        "the index holds the line display() derives"
    );
    let row = item_json(&sel, &pages, "d", &p.pack, &d, &shown, Some("D"));
    // the same row as one rendered from the definition alone (no precomputed line)
    let none = ShownView {
        hash: 0,
        subtitle: "",
        pron: "",
    };
    assert_eq!(
        item_json(&sel, &pages, "d", &p.pack, &d, &none, Some("D")),
        row
    );
    assert_eq!(row["mods"]["cmd"]["arg"], "wɜrd");
    std::fs::remove_dir_all(data.path()).unwrap();
}

#[test]
fn a_precomputed_line_for_other_pack_bytes_is_not_shown() {
    let data = temp();
    let (ix, pack) = one_doc(&data, "d1", Some(HELLO));
    let sel = Sel::new().unwrap();
    let pages = PageCache::new(&data, data.path());
    // a line recorded for a definition the pack does not hold
    let wrong = ShownView {
        hash: content_hash(b"other"),
        subtitle: "stale line",
        pron: "stale",
    };
    let v = item_json(&sel, &pages, "d1", &pack, &ix.doc(0), &wrong, None);
    assert_eq!(v["subtitle"], "hello");
    assert!(v["mods"].get("cmd").is_none());
    // the line is used once it is the one for these bytes
    let right = ShownView {
        hash: item::seal(content_hash(HELLO), "stale line", "stale"),
        ..wrong
    };
    let damaged = ShownView {
        subtitle: "stale linf",
        ..right
    };
    let v = item_json(&sel, &pages, "d1", &pack, &ix.doc(0), &damaged, None);
    assert_eq!(v["subtitle"], "hello", "a damaged stored line is not shown");
    let v = item_json(&sel, &pages, "d1", &pack, &ix.doc(0), &right, None);
    assert_eq!(v["subtitle"], "stale line");
    std::fs::remove_dir_all(data.path()).unwrap();
}

#[test]
fn a_pulse_leaves_unchanged_rows_and_their_selection_alone() {
    let result = |title: &str| json!({"items": [{"title": title, "arg": "/p"}], "rerun": 1});
    let typed = ui_action(None, "word", &result("one"), None);
    let shown = typed["variables"]["bd_rows"].as_str().unwrap();
    let tick = ui_action(None, "word", &result("one"), Some(shown));
    assert!(tick.get("update").is_none(), "{tick}");
    assert_eq!(tick["variables"], typed["variables"]);
    assert_eq!(tick["pulse"], typed["pulse"]);
    let changed = ui_action(None, "word", &result("two"), Some(shown));
    assert_eq!(changed["update"]["ids"]["results"]["select"], "row-1");
    assert_ne!(changed["variables"]["bd_rows"], shown);
    // a keystroke passes no hash, so it selects the first row even when the rows are the same
    assert!(ui_action(None, "word", &result("one"), Some(""))
        .get("update")
        .is_some());
}
