mod reindex;
mod titles;

use super::format::{gunzip_member, gzip, BLOCK_BYTES, LEN_BYTES, PACK_HEADER_LEN};
use super::titles::entry_name;
use super::*;
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

fn tmp_data(tag: &str) -> DataDir {
    let d = std::env::temp_dir().join(format!("bd-{tag}-{}", uuid::Uuid::new_v4()));
    DataDir::create(d).unwrap()
}

fn defn(word: &str, filler: usize) -> String {
    format!(
        "<d:entry d:title=\"{word}\">{}</d:entry>",
        "lorem ipsum ".repeat(filler)
    )
}

/// Every index entry must decode, from its offset in the pack, to a definition with its own title.
fn assert_pack_matches_index(data: &DataDir, id: &str) {
    let idx = index::Index::open(data.index(id)).unwrap();
    for i in 0..idx.n as u32 {
        let d = idx.doc(i);
        let html = String::from_utf8(definition(data, id, i)).unwrap();
        assert!(
            html.contains(&format!("d:title=\"{}\"", d.title)),
            "doc {i} has the wrong body"
        );
    }
}

/// The bytes of doc `i`, read the way a lookup reads them.
fn definition(data: &DataDir, id: &str, i: u32) -> Vec<u8> {
    let idx = index::Index::open(data.index(id)).unwrap();
    let d = idx.doc(i);
    let pack = File::open(data.pack(id)).unwrap();
    read_from_pack(&pack, d.off, d.len, d.start, d.size)
        .unwrap_or_else(|e| panic!("doc {i} cannot be read: {e:#}"))
}

/// Definitions that share markup, as a dictionary's do; `big` is larger than a block.
fn markup_words(n: usize) -> Vec<(String, Vec<String>)> {
    let mut words: Vec<_> = (0..n)
            .map(|i| {
                let w = format!("w{i}");
                let d = format!(
                    r#"<d:entry d:title="{w}" class="entry"><span class="hg x_xh0"><span role="text" class="hw">{w} </span><span d:prn="IPA" class="ph t_IPA">w{i}</span></span><span class="sg"><span class="se1 x_xd0"><span d:def="1" class="df">sense number {i} </span></span></span></d:entry>"#
                );
                (w, vec![d])
            })
            .collect();
    let big = format!(
        r#"<d:entry d:title="big">{}</d:entry>"#,
        "<span class=\"df\">long </span>".repeat(BLOCK_BYTES / 20)
    );
    words.insert(n / 2, ("big".into(), vec![big]));
    words
}

fn words_set(prefix: &str, n: usize) -> Vec<(String, Vec<String>)> {
    (0..n)
        .map(|i| {
            let w = format!("{prefix}{i}");
            (w.clone(), vec![defn(&w, 40 + i % 7)])
        })
        .collect()
}

fn colliding_words() -> Vec<(String, Vec<String>)> {
    vec![
        ("X1".to_string(), vec![defn("X1", 1)]),
        ("X".to_string(), (0..11).map(|_| defn("X", 1)).collect()),
    ]
}

fn doc_names(data: &DataDir) -> Vec<String> {
    let idx = index::Index::open(data.index("dict")).unwrap();
    (0..idx.n as u32)
        .map(|i| idx.doc(i).name.to_string())
        .collect()
}

#[test]
fn concurrent_imports_of_one_dictionary_stay_consistent() {
    let data = tmp_data("race");
    for _ in 0..3 {
        let hs: Vec<_> = ["a", "b"]
            .into_iter()
            .map(|p| {
                let data = data.clone();
                std::thread::spawn(move || {
                    pack_and_index(&data, "dict", words_set(p, 2500)).unwrap();
                })
            })
            .collect();
        for h in hs {
            h.join().unwrap();
        }
        assert_pack_matches_index(&data, "dict");
    }
    std::fs::remove_dir_all(data.path()).unwrap();
}

#[test]
fn a_legacy_build_never_replaces_a_pack_an_import_published_meanwhile() {
    let data = tmp_data("legacyrace");
    let (tx, rx) = std::sync::mpsc::channel();
    let built = pack_and_index_if_unpacked(&data, "dict", || {
        // an import starts while the old pages are being read
        let d = data.clone();
        let h = std::thread::spawn(move || {
            pack_and_index(&d, "dict", vec![("new".into(), vec![defn("new", 1)])]).unwrap();
        });
        std::thread::sleep(std::time::Duration::from_millis(200));
        tx.send(h).unwrap();
        Ok(vec![("old".into(), vec![defn("old", 1)])])
    })
    .unwrap();
    rx.recv().unwrap().join().unwrap();
    assert_eq!(built, Some(1));
    let p = open_paired(&data, "dict").unwrap();
    assert_eq!(p.index.doc(0).title, "new", "the import published last");
    // with a pack already there the old pages are not even read
    let again = pack_and_index_if_unpacked(&data, "dict", || panic!("read")).unwrap();
    assert_eq!(again, None);
    std::fs::remove_dir_all(data.path()).unwrap();
}

#[test]
fn an_oversized_definition_does_not_replace_a_working_pack() {
    let data = tmp_data("oversized");
    let id = "book";
    pack_and_index(&data, id, words_set("kept", 1)).unwrap();
    let before = std::fs::read(data.pack(id)).unwrap();
    let oversized = format!(
        "<d:entry d:title=\"too big\"><!--{}--></d:entry>",
        "x".repeat(MAX_DEFINITION_BYTES as usize)
    );
    let err = pack_and_index(&data, id, vec![("too big".into(), vec![oversized])]).unwrap_err();
    assert!(err.to_string().contains("definition is larger"));
    assert_eq!(std::fs::read(data.pack(id)).unwrap(), before);
    assert_pack_matches_index(&data, id);
    std::fs::remove_dir_all(data.path()).unwrap();
}

/// Allocations of exactly `MARKED` bytes now alive: only the definitions of the test below
/// are that size, so other tests running beside it do not count.
static MARKED_LIVE: AtomicUsize = AtomicUsize::new(0);
const MARKED: usize = 70_001;

struct CountMarked;

fn count(size: usize, add: bool) {
    if size == MARKED {
        if add {
            MARKED_LIVE.fetch_add(1, SeqCst);
        } else {
            MARKED_LIVE.fetch_sub(1, SeqCst);
        }
    }
}

// SAFETY: every call is passed on unchanged to the system allocator.
unsafe impl GlobalAlloc for CountMarked {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        count(l.size(), true);
        // SAFETY: the caller upholds `alloc`'s contract.
        unsafe { System.alloc(l) }
    }

    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        count(l.size(), false);
        // SAFETY: `p` came from `System` with this layout.
        unsafe { System.dealloc(p, l) }
    }

    unsafe fn realloc(&self, p: *mut u8, l: Layout, new: usize) -> *mut u8 {
        count(l.size(), false);
        count(new, true);
        // SAFETY: `p` came from `System` with this layout.
        unsafe { System.realloc(p, l, new) }
    }
}

#[global_allocator]
static ALLOCATOR: CountMarked = CountMarked;

#[test]
fn packed_definitions_are_freed_before_the_build_is_published() {
    let data = tmp_data("freed");
    let words: Vec<_> = ["a", "b", "c"]
        .into_iter()
        .map(|w| {
            let mut d = String::with_capacity(MARKED);
            d.push_str(&defn(w, 1));
            (w.to_string(), vec![d])
        })
        .collect();
    assert_eq!(MARKED_LIVE.load(SeqCst), 3, "the definitions are counted");
    pack_import(&data, "dict", words, |publish| {
        assert_eq!(
            MARKED_LIVE.load(SeqCst),
            0,
            "packed definitions are still held"
        );
        publish()
    })
    .unwrap();
    std::fs::remove_dir_all(data.path()).unwrap();
}

#[test]
fn definitions_share_blocks_and_each_reads_back_exactly() {
    let data = tmp_data("blocks");
    let words = markup_words(3000);
    let alone: usize = words
        .iter()
        .map(|w| gzip(w.1[0].as_bytes()).unwrap().len())
        .sum();
    pack_and_index(&data, "dict", words.clone()).unwrap();
    let size = std::fs::metadata(data.pack("dict")).unwrap().len();
    assert!(size * 4 < alone as u64, "{size} against {alone} one by one");

    let ix = index::Index::open(data.index("dict")).unwrap();
    let mut blocks = std::collections::BTreeMap::new();
    for (i, w) in words.iter().enumerate() {
        assert_eq!(definition(&data, "dict", i as u32), w.1[0].as_bytes());
        let d = ix.doc(i as u32);
        blocks
            .entry(d.off)
            .or_insert_with(Vec::new)
            .push((w.0.as_str(), d.size));
    }
    assert!(blocks.len() > 3, "several blocks");
    for entries in blocks.values() {
        let bytes: u64 = entries.iter().map(|e| e.1 + LEN_BYTES as u64).sum();
        if entries[0].0 == "big" {
            assert_eq!(entries.len(), 1, "an oversized definition is alone");
        } else {
            assert!(bytes <= BLOCK_BYTES as u64, "{bytes}");
        }
    }
    std::fs::remove_dir_all(data.path()).unwrap();
}

#[test]
fn a_position_that_is_not_a_definitions_is_refused() {
    let data = tmp_data("position");
    pack_and_index(&data, "dict", words_set("w", 3)).unwrap();
    let ix = index::Index::open(data.index("dict")).unwrap();
    let d = ix.doc(1);
    let pack = File::open(data.pack("dict")).unwrap();
    let read = |off, len, start, size| read_from_pack(&pack, off, len, start, size);
    assert!(read(d.off, d.len, d.start, d.size).is_ok());
    for (start, size) in [
        (d.start + 1, d.size),
        (d.start, d.size - 1),
        (d.start, u64::MAX),
        (u64::MAX, d.size),
        (0, d.size),
        (1 << 20, d.size),
    ] {
        assert!(read(d.off, d.len, start, size).is_err(), "{start} {size}");
    }
    assert!(read(d.off, u64::MAX, d.start, d.size).is_err());
    assert!(read(d.off, d.len - 1, d.start, d.size).is_err());
    std::fs::remove_dir_all(data.path()).unwrap();
}

#[test]
fn failed_build_leaves_no_temp_files() {
    let data = tmp_data("failbuild");
    // a non-empty directory where the final index goes makes publishing fail
    std::fs::create_dir_all(data.index("dict").join("x")).unwrap();
    assert!(pack_and_index(&data, "dict", words_set("w", 5)).is_err());
    let left: Vec<_> = std::fs::read_dir(data.dict_dir("dict"))
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(left, ["index.bin"], "temp files were left behind");
    std::fs::remove_dir_all(data.path()).unwrap();
}

#[test]
fn gunzip_reports_how_many_bytes_the_member_took() {
    let mut buf = gzip(b"first").unwrap();
    let first_len = buf.len();
    buf.extend(gzip(b"second").unwrap());
    let (out, used) = gunzip_member(&buf).unwrap();
    assert_eq!(out, b"first");
    assert_eq!(used, first_len);
}

#[test]
fn a_block_is_filled_to_its_size_and_not_past_it() {
    for (spare, shared) in [(0, true), (1, false)] {
        let data = tmp_data("fill");
        let first = defn("a", 0);
        let mut second = defn("b", 0);
        let room = BLOCK_BYTES + spare - 2 * LEN_BYTES - first.len() - second.len();
        second.push_str(&" ".repeat(room));
        let words = vec![("a".into(), vec![first]), ("b".into(), vec![second])];
        pack_and_index(&data, "d", words).unwrap();
        let ix = index::Index::open(data.index("d")).unwrap();
        assert_eq!(ix.doc(0).off == ix.doc(1).off, shared, "{spare} bytes over");
        std::fs::remove_dir_all(data.path()).unwrap();
    }
}

#[test]
fn a_block_may_hold_one_definition_of_the_largest_size_and_no_more() {
    let largest = usize::try_from(MAX_DEFINITION_BYTES).unwrap() + LEN_BYTES;
    let at_the_limit = gzip(&vec![0; largest]).unwrap();
    assert_eq!(gunzip_member(&at_the_limit).unwrap().0.len(), largest);
    let error = gunzip_member(&gzip(&vec![0; largest + 1]).unwrap()).unwrap_err();
    assert!(error.to_string().contains("larger than"), "{error}");
}

#[test]
fn gunzip_rejects_garbage() {
    assert!(gunzip_member(b"not gzip at all").is_err());
}

#[test]
fn a_batch_ends_at_a_count_or_a_size() {
    assert!(!batch_full(CHUNK - 1, CHUNK_BYTES - 1));
    assert!(batch_full(CHUNK, 0));
    assert!(batch_full(1, CHUNK_BYTES));
}

/// The same entries in another order: a different pack of exactly the same length.
fn reordered() -> [Vec<(String, Vec<String>)>; 2] {
    let a = vec![
        ("a".to_string(), vec![defn("a", 3)]),
        ("b".to_string(), vec![defn("b", 5)]),
    ];
    let b = a.iter().rev().cloned().collect();
    [a, b]
}

#[test]
fn an_index_is_not_paired_with_another_pack_of_the_same_length() {
    let data = tmp_data("samelength");
    let [a, b] = reordered();
    pack_and_index(&data, "dict", a).unwrap();
    let old_index = std::fs::read(data.index("dict")).unwrap();
    let len = std::fs::metadata(data.pack("dict")).unwrap().len();
    pack_and_index(&data, "dict", b).unwrap();
    assert_eq!(std::fs::metadata(data.pack("dict")).unwrap().len(), len);
    std::fs::write(data.index("dict"), old_index).unwrap();
    assert!(!index_ok(&data, "dict"));
    // the rebuild reads the generation from the pack
    reindex_from_pack(&data, "dict").unwrap();
    assert!(index_ok(&data, "dict"));
    assert_pack_matches_index(&data, "dict");
    std::fs::remove_dir_all(data.path()).unwrap();
}

#[test]
fn a_reimport_between_the_two_opens_is_opened_again() {
    let data = tmp_data("between");
    let [a, b] = reordered();
    pack_and_index(&data, "dict", a).unwrap();
    let published = std::cell::Cell::new(false);
    let p = open_paired_between(&data, "dict", &|| {
        if !published.replace(true) {
            pack_and_index(&data, "dict", b.clone()).unwrap();
        }
    })
    .unwrap();
    let d = p.index.doc(0);
    let html = read_from_pack(&p.pack, d.off, d.len, d.start, d.size).unwrap();
    assert_eq!(d.title, "b", "the new index");
    assert_eq!(html, b[0].1[0].as_bytes());
    std::fs::remove_dir_all(data.path()).unwrap();
}

/// Whether rebuilding the index of this pack marks it damaged.
fn marked_after_reindex(data: &DataDir, pack: &[u8]) -> bool {
    std::fs::write(data.pack("dict"), pack).unwrap();
    let _ = std::fs::remove_file(data.index("dict"));
    assert!(reindex_from_pack(data, "dict").is_err());
    is_damaged(data, "dict")
}

#[test]
fn a_pack_cut_short_is_damaged_and_a_newer_one_is_not() {
    let data = tmp_data("cutshort");
    let big = |w: &str| (w.to_string(), vec![defn(w, format::BLOCK_BYTES)]);
    pack_and_index(&data, "dict", vec![big("a"), big("b")]).unwrap();
    let pack = std::fs::read(data.pack("dict")).unwrap();
    let header = format::PACK_HEADER_LEN;
    let (_, first) = format::gunzip_member(&pack[header..]).unwrap();
    assert!(header + first < pack.len(), "two blocks");
    assert!(marked_after_reindex(&data, &pack[..header + first]));
    assert!(marked_after_reindex(&data, &pack[..header - 6]));
    for (version, damaged) in [(b"03", false), (b"10", false), (b"0\xff", true)] {
        let mut other = pack.clone();
        other[6..8].copy_from_slice(version);
        assert_eq!(
            marked_after_reindex(&data, &other),
            damaged,
            "version {}",
            version.escape_ascii()
        );
    }
    std::fs::remove_dir_all(data.path()).unwrap();
}
