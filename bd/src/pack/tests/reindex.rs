//! Rebuilding an index from its pack, and what a crash or a damaged pack leaves behind.
use super::*;
use crate::text::content_hash;

/// A pack and index as written before version 2: one gzip member per definition.
fn write_old_pack(data: &DataDir, id: &str, words: &[(String, Vec<String>)]) {
    std::fs::create_dir_all(data.dict_dir(id)).unwrap();
    let blob: Vec<u8> = words
        .iter()
        .flat_map(|(_, defs)| defs)
        .flat_map(|d| gzip(d.as_bytes()).unwrap())
        .collect();
    std::fs::write(data.pack(id), blob).unwrap();
    std::fs::write(data.index(id), b"BDIDX004 an index from an older bd").unwrap();
}

#[test]
fn a_crashed_builds_temp_files_are_removed_by_the_next_writer() {
    let data = tmp_data("stale");
    pack_and_index(&data, "dict", words_set("w", 3)).unwrap();
    let stale = [
        "defs.pack.99999.tmp",
        "index.bin.new",
        "index.bin.new.99999.tmp",
        "index.bin.99999.tmp",
    ];
    for f in stale {
        std::fs::write(data.dict_dir("dict").join(f), "x").unwrap();
    }
    std::fs::create_dir_all(data.legacy_html("dict")).unwrap();
    std::fs::remove_file(data.index("dict")).unwrap();
    reindex_from_pack(&data, "dict").unwrap();
    for f in stale {
        assert!(!data.dict_dir("dict").join(f).exists(), "{f} left behind");
    }
    assert!(data.legacy_html("dict").is_dir(), "only temp files go");
    assert!(index_ok(&data, "dict"));
    std::fs::remove_dir_all(data.path()).unwrap();
}

#[test]
fn reindex_from_pack_reproduces_the_import_names() {
    let data = tmp_data("reindex");
    pack_and_index(&data, "dict", colliding_words()).unwrap();
    let before = doc_names(&data);
    // without its index the rebuild really decodes the pack
    std::fs::remove_file(data.index("dict")).unwrap();
    assert_eq!(reindex_from_pack(&data, "dict").unwrap(), 12);
    assert_eq!(doc_names(&data), before);
    assert_pack_matches_index(&data, "dict");
    std::fs::remove_dir_all(data.path()).unwrap();
}

#[test]
fn an_empty_pack_is_not_given_an_index_that_looks_healthy() {
    let data = tmp_data("emptypack");
    pack_and_index(&data, "dict", words_set("w", 3)).unwrap();
    std::fs::remove_file(data.index("dict")).unwrap();
    std::fs::write(data.pack("dict"), b"").unwrap();
    let err = reindex_from_pack(&data, "dict").unwrap_err();
    assert!(format!("{err:#}").contains("no definitions"), "{err:#}");
    assert!(!data.index("dict").exists());
    assert!(!index_ok(&data, "dict"));
    std::fs::remove_dir_all(data.path()).unwrap();
}

#[test]
fn a_reindex_queued_behind_an_import_keeps_the_index_it_wrote() {
    use std::os::unix::fs::MetadataExt;
    let data = tmp_data("requeue");
    pack_and_index(&data, "dict", words_set("w", 5)).unwrap();
    let before = std::fs::metadata(data.index("dict")).unwrap().ino();
    assert_eq!(reindex_from_pack(&data, "dict").unwrap(), 5);
    assert_eq!(std::fs::metadata(data.index("dict")).unwrap().ino(), before);
    std::fs::remove_dir_all(data.path()).unwrap();
}

#[test]
fn import_and_reindex_record_the_pack_length() {
    let data = tmp_data("packlen");
    pack_and_index(&data, "dict", colliding_words()).unwrap();
    let want = std::fs::metadata(data.pack("dict")).unwrap().len();
    let recorded = |data: &DataDir| index::Index::open(data.index("dict")).unwrap().pack_len();
    assert_eq!(recorded(&data), Some(want));
    assert!(index_ok(&data, "dict"));
    // an index from an older pack no longer matches
    pack_and_index(&data, "dict", words_set("z", 5)).unwrap();
    let newer = std::fs::metadata(data.pack("dict")).unwrap().len();
    assert_ne!(newer, want);
    assert_eq!(recorded(&data), Some(newer));
    std::fs::remove_file(data.index("dict")).unwrap();
    reindex_from_pack(&data, "dict").unwrap();
    assert_eq!(recorded(&data), Some(newer));
    std::fs::remove_dir_all(data.path()).unwrap();
}

#[test]
fn an_old_pack_is_rewritten_as_a_fresh_import_would_write_it() {
    let data = tmp_data("upgrade");
    // more than one batch, so blocks straddle batches in both paths
    let words = markup_words(CHUNK + 500);
    let n = pack_and_index(&data, "fresh", words.clone()).unwrap();
    write_old_pack(&data, "old", &words);
    assert!(!index_ok(&data, "old") && !needs_reimport(&data, "old"));
    assert_eq!(reindex_from_pack(&data, "old").unwrap(), n);
    for file in [DataDir::pack, DataDir::index] {
        assert_eq!(
            std::fs::read(file(&data, "old")).unwrap(),
            std::fs::read(file(&data, "fresh")).unwrap()
        );
    }
    // and the new pack is indexed in place, not rewritten
    std::fs::remove_file(data.index("old")).unwrap();
    let before = std::fs::metadata(data.pack("old"))
        .unwrap()
        .modified()
        .unwrap();
    assert_eq!(reindex_from_pack(&data, "old").unwrap(), n);
    assert_eq!(
        std::fs::metadata(data.pack("old"))
            .unwrap()
            .modified()
            .unwrap(),
        before
    );
    assert_eq!(
        std::fs::read(data.index("old")).unwrap(),
        std::fs::read(data.index("fresh")).unwrap()
    );
    std::fs::remove_dir_all(data.path()).unwrap();
}

#[test]
fn a_damaged_pack_is_refused_and_left_as_it_is() {
    let data = tmp_data("damaged");
    pack_and_index(&data, "dict", words_set("w", 2000)).unwrap();
    let good = std::fs::read(data.pack("dict")).unwrap();
    let block = |plain: &[u8]| [&good[..PACK_HEADER_LEN], &gzip(plain).unwrap()].concat();
    let mut flipped = good.clone();
    flipped[PACK_HEADER_LEN + 40] ^= 1;
    let mut newer = good.clone();
    newer[7] = b'3';
    let old_pack: Vec<u8> = gzip(defn("a", 1).as_bytes()).unwrap();
    let cases: [(&str, Vec<u8>, &str); 10] = [
        (
            "cut inside a block",
            good[..good.len() - 5].to_vec(),
            "corrupt member",
        ),
        ("cut inside the header", good[..10].to_vec(), "damaged"),
        (
            "header only",
            good[..PACK_HEADER_LEN].to_vec(),
            "no definitions",
        ),
        ("a changed byte", flipped, "corrupt member"),
        ("a newer version", newer, "newer version"),
        (
            "record past its block",
            block(&[9, 0, 0, 0, b'x']),
            "past the end",
        ),
        (
            "clipped record length",
            block(&[1, 0, 0, 0, b'x', 1]),
            "inside a definition",
        ),
        ("an empty block", block(b""), "holds no definitions"),
        (
            "an empty block after good ones",
            [good.as_slice(), &gzip(b"").unwrap()].concat(),
            "holds no definitions",
        ),
        (
            "an old pack cut short",
            old_pack[..old_pack.len() - 3].to_vec(),
            "corrupt member",
        ),
    ];
    for (what, bytes, want) in cases {
        std::fs::write(data.pack("dict"), &bytes).unwrap();
        let _ = std::fs::remove_file(data.index("dict"));
        let err = format!("{:#}", reindex_from_pack(&data, "dict").unwrap_err());
        assert!(err.contains(want), "{what}: {err}");
        assert!(!data.index("dict").exists(), "{what}");
        assert_eq!(std::fs::read(data.pack("dict")).unwrap(), bytes, "{what}");
        let temps = std::fs::read_dir(data.dict_dir("dict"))
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with(".tmp") || n.ends_with(".new"))
            .count();
        assert_eq!(temps, 0, "{what}: temp files left behind");
    }
    std::fs::remove_dir_all(data.path()).unwrap();
}

/// Whether each index entry reads back from the pack with its own title, or `None` when
/// there is no index.
fn pack_titles(data: &DataDir, id: &str) -> Option<Vec<bool>> {
    let idx = index::Index::open(data.index(id)).ok()?;
    let pack = File::open(data.pack(id)).unwrap();
    Some(
        (0..idx.n as u32)
            .map(|i| {
                let d = idx.doc(i);
                read_from_pack(&pack, d.off, d.len, d.start, d.size).is_ok_and(|h| {
                    String::from_utf8_lossy(&h).contains(&format!("d:title=\"{}\"", d.title))
                })
            })
            .collect(),
    )
}

#[test]
fn a_rebuild_stopped_at_any_step_never_pairs_an_index_with_another_pack() {
    // same entries reordered: the new pack has exactly the old pack's length
    let a = vec![
        ("a".to_string(), vec![defn("a", 3)]),
        ("b".to_string(), vec![defn("b", 5)]),
    ];
    let b: Vec<_> = a.iter().rev().cloned().collect();
    for (stop, old_format) in (0..=PUBLISH.len()).flat_map(|s| [(s, false), (s, true)]) {
        let data = tmp_data("publish");
        if old_format {
            write_old_pack(&data, "dict", &a);
        } else {
            pack_and_index(&data, "dict", a.clone()).unwrap();
        }
        // build the new generation's files, then publish only the first `stop` steps
        let publish = Publish::new(&data, "dict");
        let mut builder = index::Builder::new();
        let sel = item::Sel::new().unwrap();
        let mut pack = publish.create_pack().unwrap();
        for (w, defs) in &b {
            let p = item::prepare(&sel, w, &entry_name(w, 0), &defs[0]);
            pack.push(defs[0].as_bytes(), p).unwrap();
        }
        drop(pack.finish(&mut builder).unwrap());
        builder.finish(&publish.index_new).unwrap();
        publish.run(&PUBLISH[..stop]).unwrap();
        if let Some(ok) = pack_titles(&data, "dict") {
            assert!(
                ok.iter().all(|&o| o),
                "stopped after {stop} steps: index and pack disagree"
            );
            assert!(index_ok(&data, "dict"));
        }
        // whatever is left, a repair from the pack brings the dictionary back
        if !index_ok(&data, "dict") && !(old_format && stop == 0) {
            reindex_from_pack(&data, "dict").unwrap();
            assert_pack_matches_index(&data, "dict");
        }
        std::fs::remove_dir_all(data.path()).unwrap();
    }
}

/// Every entry's precomputed result line and hashes, in doc order.
fn shown_lines(data: &DataDir, id: &str) -> Vec<item::Shown> {
    let ix = index::Index::open(data.index(id)).unwrap();
    (0..ix.n as u32)
        .map(|i| {
            let s = ix.shown(i);
            item::Shown {
                subtitle: s.subtitle.into(),
                pron: s.pron.into(),
                hash: s.hash,
            }
        })
        .collect()
}

#[test]
fn import_and_reindex_record_the_same_result_lines_and_hashes() {
    let data = tmp_data("shown");
    let big = format!(
        r#"<d:entry d:title="big"><span d:def="1">early</span>{}<span d:prn="IPA">late</span></d:entry>"#,
        "é".repeat(20_000)
    );
    let words = vec![
            (
                "word".to_string(),
                vec![r#"<d:entry d:title="word"><span d:prn="IPA">wɜrd</span><span d:def="1">a unit</span></d:entry>"#.to_string()],
            ),
            ("big".to_string(), vec![big.clone()]),
        ];
    pack_and_index(&data, "d", words).unwrap();
    let imported = shown_lines(&data, "d");
    let sel = item::Sel::new().unwrap();
    assert_eq!(
        (imported[1].subtitle.clone(), imported[1].pron.clone()),
        item::display(&sel, &big),
        "a definition past the display cut is read the way lookup reads it"
    );
    assert_eq!(imported[0].pron, "wɜrd");
    for (i, s) in imported.iter().enumerate() {
        let html = definition(&data, "d", i as u32);
        assert_eq!(
            s.hash,
            item::seal(content_hash(&html), &s.subtitle, &s.pron)
        );
    }
    std::fs::remove_file(data.index("d")).unwrap();
    reindex_from_pack(&data, "d").unwrap();
    assert_eq!(shown_lines(&data, "d"), imported);
    std::fs::remove_dir_all(data.path()).unwrap();
}

#[test]
fn an_index_of_the_previous_format_is_rebuilt_not_refused() {
    let data = tmp_data("oldformat");
    pack_and_index(&data, "d", colliding_words()).unwrap();
    let mut bytes = std::fs::read(data.index("d")).unwrap();
    bytes[..8].copy_from_slice(b"BDIDX004");
    std::fs::write(data.index("d"), &bytes).unwrap();
    assert!(
        !index_ok(&data, "d"),
        "an index without result lines is not used"
    );
    assert!(
        !needs_reimport(&data, "d"),
        "lookup's repair can rebuild it"
    );
    assert_eq!(reindex_from_pack(&data, "d").unwrap(), 12);
    assert!(index_ok(&data, "d"));
    assert!(
        index::marker_path(&data.index("d")).exists(),
        "and vouched for at once"
    );
    std::fs::remove_dir_all(data.path()).unwrap();
}

#[test]
fn an_oversized_definition_in_an_old_pack_is_refused() {
    let data = tmp_data("oldbig");
    std::fs::create_dir_all(data.dict_dir("d")).unwrap();
    let size = usize::try_from(MAX_DEFINITION_BYTES).unwrap() + 1;
    let pack = gzip(&vec![b'x'; size]).unwrap();
    std::fs::write(data.pack("d"), &pack).unwrap();
    let error = reindex_from_pack(&data, "d").unwrap_err();
    assert!(error.to_string().contains("larger than"), "{error}");
    assert_eq!(std::fs::read(data.pack("d")).unwrap(), pack);
    assert!(!data.index("d").exists());
    std::fs::remove_dir_all(data.path()).unwrap();
}

#[test]
fn a_legacy_folder_without_pages_is_nothing_to_rebuild_from() {
    let data = tmp_data("nopages");
    let html = data.legacy_html("dict");
    std::fs::create_dir_all(&html).unwrap();
    assert!(needs_reimport(&data, "dict"), "an empty folder");
    std::fs::write(html.join("a.html"), "").unwrap();
    assert!(!needs_reimport(&data, "dict"), "a page to migrate");
    std::fs::remove_dir_all(data.path()).unwrap();
}
