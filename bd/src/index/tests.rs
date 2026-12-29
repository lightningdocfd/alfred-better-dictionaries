use super::codec::write_varint;
use super::*;
use crate::item::{DocRec, Prepared};
use std::io::Write;

fn tmp(name: &str) -> String {
    format!(
        "{}/bd-index-{}-{name}.bin",
        std::env::temp_dir().display(),
        std::process::id()
    )
}

fn build(n: usize, path: &str) {
    let mut b = Builder::new();
    for i in 0..n {
        b.add(&Prepared {
            rec: DocRec {
                title: format!("word{i}"),
                forms: String::new(),
                name: "n".into(),
                off: i as u64,
                len: 1,
                ..Default::default()
            },
            full_terms: vec![format!("def{i}")],
            shown: Default::default(),
        });
    }
    b.finish(path).unwrap();
}

/// Cut the checksum trailer off, so that damage reaches the structural checks behind it.
fn strip_sum(bytes: &mut Vec<u8>) {
    let (off, len) = sec(bytes, SECTIONS - 1);
    bytes.truncate(off + len);
}

fn build_unsummed(n: usize, path: &str) {
    build(n, path);
    let mut bytes = std::fs::read(path).unwrap();
    strip_sum(&mut bytes);
    std::fs::write(path, &bytes).unwrap();
}

/// `open_summed` on an index without its checksum, which only the structural checks guard.
fn open_patched(name: &str, patch: impl Fn(&mut Vec<u8>)) -> Result<Index> {
    open_summed(name, |b| {
        strip_sum(b);
        patch(b);
    })
}

/// Build a small index, let `patch` edit its bytes, and return what `Index::open` says.
fn open_summed(name: &str, patch: impl Fn(&mut Vec<u8>)) -> Result<Index> {
    let path = tmp(name);
    build(50, &path);
    let mut bytes = std::fs::read(&path).unwrap();
    patch(&mut bytes);
    std::fs::write(&path, &bytes).unwrap();
    let r = Index::open(&path);
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(marker_path(Path::new(&path)));
    r
}

/// Write offs[5] = offs[4] into the index at `path` in place, which only the full checks catch.
fn corrupt_in_place(path: &str) {
    let mut b = std::fs::read(path).unwrap();
    let at = sec(&b, 0).0 + 5 * 8;
    let four = b[at - 8..at].to_vec();
    b[at..at + 8].copy_from_slice(&four);
    std::fs::OpenOptions::new()
        .write(true)
        .open(path)
        .unwrap()
        .write_all(&b)
        .unwrap();
}

fn remove_with_marker(path: &str) {
    let _ = std::fs::remove_file(path);
    let _ = std::fs::remove_file(marker_path(Path::new(path)));
}

#[test]
fn a_full_validation_writes_the_marker_for_this_exact_file() {
    let path = tmp("marker-new");
    build(50, &path);
    let marker = marker_path(Path::new(&path));
    assert!(!marker.exists(), "building alone vouches for nothing");
    Index::open(&path).unwrap();
    let meta = std::fs::metadata(&path).unwrap();
    assert_eq!(std::fs::read_to_string(&marker).unwrap(), marker_key(&meta));
    remove_with_marker(&path);
}

#[test]
fn a_matching_marker_skips_only_the_full_checks() {
    let path = tmp("marker-skip");
    build_unsummed(50, &path);
    corrupt_in_place(&path);
    assert!(
        Index::open(&path).is_err(),
        "no marker: the full checks run"
    );
    // a marker naming exactly this file is trusted, so the O(n) pass is skipped
    let key = marker_key(&std::fs::metadata(&path).unwrap());
    std::fs::write(marker_path(Path::new(&path)), &key).unwrap();
    assert!(Index::open(&path).is_ok());
    // the O(1) checks still run: a truncated section table is refused despite the marker
    let mut b = std::fs::read(&path).unwrap();
    let at = SECTION_TABLE + 8;
    b[at..at + 8].copy_from_slice(&16u64.to_le_bytes());
    std::fs::write(&path, &b).unwrap();
    let key = marker_key(&std::fs::metadata(&path).unwrap());
    std::fs::write(marker_path(Path::new(&path)), &key).unwrap();
    assert!(Index::open(&path).is_err());
    remove_with_marker(&path);
}

#[test]
fn a_marked_index_whose_table_sizes_disagree_is_still_refused() {
    let path = tmp("marker-sizes");
    build(50, &path);
    let good = std::fs::read(&path).unwrap();
    // the offset tables of the entries (0) and the result lines (5) grow by one, and the
    // records they point into (1 and 6) lose a byte
    for (section, change) in [(0, 8), (1, -1), (5, 8), (6, -1)] {
        let mut b = good.clone();
        let at = SECTION_TABLE + section * 16 + 8;
        let len = i64::from_le_bytes(le_bytes(&b, at)) + change;
        b[at..at + 8].copy_from_slice(&len.to_le_bytes());
        std::fs::write(&path, &b).unwrap();
        let key = marker_key(&std::fs::metadata(&path).unwrap());
        std::fs::write(marker_path(Path::new(&path)), &key).unwrap();
        assert!(Index::open(&path).is_err(), "section {section}");
    }
    remove_with_marker(&path);
}

#[test]
fn a_word_in_over_an_eighth_of_a_large_dictionary_is_left_out() {
    let path = tmp("common");
    for (docs, uses, kept) in [(2000, 250, true), (2000, 251, false), (1999, 1999, true)] {
        let mut b = Builder::new();
        for i in 0..docs {
            let mut entry = Prepared::default();
            if i < uses {
                entry.full_terms.push("word".into());
            }
            b.add(&entry);
        }
        b.finish(&path).unwrap();
        let ix = Index::open(&path).unwrap();
        let found = ix.full().exact(b"word").is_some();
        assert_eq!(found, kept, "in {uses} of {docs}");
    }
    remove_with_marker(&path);
}

#[test]
fn an_index_changed_after_its_validation_is_checked_again() {
    let path = tmp("marker-stale");
    build_unsummed(50, &path);
    Index::open(&path).unwrap();
    corrupt_in_place(&path);
    assert!(Index::open(&path).is_err(), "a stale marker is ignored");
    remove_with_marker(&path);
}

#[test]
fn a_rewrite_that_restores_the_mtime_is_still_checked_again() {
    let path = tmp("marker-ctime");
    build_unsummed(50, &path);
    Index::open(&path).unwrap();
    let mtime = std::fs::metadata(&path).unwrap().modified().unwrap();
    corrupt_in_place(&path);
    // same inode, length and mtime: only the change time (which no call can set) differs
    std::fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(mtime)
        .unwrap();
    assert!(Index::open(&path).is_err());
    remove_with_marker(&path);
}

#[test]
fn a_marker_that_names_another_file_or_is_garbage_is_ignored() {
    let (good, bad) = (tmp("marker-good"), tmp("marker-bad"));
    build(50, &good);
    Index::open(&good).unwrap();
    build_unsummed(50, &bad);
    corrupt_in_place(&bad);
    let (good_marker, bad_marker) = (marker_path(Path::new(&good)), marker_path(Path::new(&bad)));
    std::fs::copy(&good_marker, &bad_marker).unwrap();
    assert!(Index::open(&bad).is_err(), "another file's marker");
    std::fs::write(&bad_marker, "garbage").unwrap();
    assert!(Index::open(&bad).is_err(), "a garbage marker");
    // an index copied with its marker is a new inode, so it is checked again
    let copy = tmp("marker-copy");
    std::fs::copy(&bad, &copy).unwrap();
    let key = marker_key(&std::fs::metadata(&bad).unwrap());
    std::fs::write(marker_path(Path::new(&copy)), &key).unwrap();
    assert!(Index::open(&copy).is_err(), "a copied marker");
    for p in [&good, &bad, &copy] {
        remove_with_marker(p);
    }
}

#[test]
fn result_lines_round_trip_and_their_table_is_checked() {
    let path = tmp("shown");
    let mut b = Builder::new();
    for i in 0..3u64 {
        b.add(&Prepared {
            rec: DocRec {
                title: format!("w{i}"),
                name: "n".into(),
                ..Default::default()
            },
            full_terms: vec![],
            shown: crate::item::Shown {
                subtitle: format!("sub é {i}"),
                pron: if i == 1 {
                    String::new()
                } else {
                    format!("p{i}")
                },
                hash: u64::MAX - i,
            },
        });
    }
    b.finish(&path).unwrap();
    let ix = Index::open(&path).unwrap();
    for i in 0..3u32 {
        let s = ix.shown(i);
        let i64 = u64::from(i);
        assert_eq!(s.subtitle, format!("sub é {i}"));
        assert_eq!(
            s.pron,
            if i == 1 {
                String::new()
            } else {
                format!("p{i}")
            }
        );
        assert_eq!(
            s.hash,
            crate::item::seal(u64::MAX - i64, s.subtitle, s.pron)
        );
    }
    drop(ix);
    remove_with_marker(&path);
    // offsets that do not rise by a whole record are refused
    assert!(open_patched("shownoff", |b| {
        let at = sec(b, 5).0 + 2 * 8;
        let one = b[at - 8..at].to_vec();
        b[at..at + 8].copy_from_slice(&one);
    })
    .is_err());
    // a record too short to hold its fields is refused
    assert!(open_patched("shownmin", |b| {
        let at = sec(b, 5).0 + 8;
        b[at..at + 8].copy_from_slice(&9u64.to_le_bytes());
    })
    .is_err());
    // a table that does not end at the end of the records is refused
    assert!(open_patched("shownend", |b| {
        let at = SECTION_TABLE + 6 * 16 + 8;
        let len = u64::from_le_bytes(le_bytes(b, at));
        b[at..at + 8].copy_from_slice(&(len - 1).to_le_bytes());
        // the last section's last byte goes too: left over, it reads as a bad checksum trailer
        b.pop();
    })
    .is_err());
}

fn sec(bytes: &[u8], i: usize) -> (usize, usize) {
    let b = SECTION_TABLE + i * 16;
    (
        u64::from_le_bytes(le_bytes(bytes, b)) as usize,
        u64::from_le_bytes(le_bytes(bytes, b + 8)) as usize,
    )
}

#[test]
fn open_accepts_a_good_index() {
    let ix = open_summed("good", |_| {}).unwrap();
    assert_eq!(ix.n, 50);
    assert_eq!(ix.head().n, 50);
    assert!(ix.full().exact(b"def7").is_some());
}

#[test]
fn open_refuses_a_file_cut_short_anywhere_in_its_header() {
    let path = tmp("cut");
    build(3, &path);
    let whole = std::fs::read(&path).unwrap();
    for len in [0, 1, 7, 8, 12, SECTION_TABLE, HEADER_LEN - 1, HEADER_LEN] {
        std::fs::write(&path, &whole[..len]).unwrap();
        assert!(Index::open(&path).is_err(), "{len} bytes");
    }
    remove_with_marker(&path);
}

#[test]
fn the_largest_doc_id_fits_a_head_posting() {
    let posting = u64::from(MAX_DOCS) << 1 | 1;
    assert_eq!(posting, u64::from(u32::MAX));
}

#[test]
fn open_rejects_corrupt_term_sections() {
    // term_off[1] of the head section points far past the term bytes
    assert!(open_patched("termoff", |b| {
        let at = sec(b, 3).0 + 4 + 4;
        b[at..at + 4].copy_from_slice(&u32::MAX.to_le_bytes());
    })
    .is_err());
    // post_off[2] of the full section decreases below post_off[1]
    assert!(open_patched("postoff", |b| {
        let (o, _) = sec(b, 4);
        let n = u32::from_le_bytes(le_bytes(b, o)) as usize;
        let at = o + 4 + (n + 1) * 4 + 2 * 8;
        b[at..at + 8].copy_from_slice(&0u64.to_le_bytes());
        let at1 = at - 8;
        b[at1..at1 + 8].copy_from_slice(&5u64.to_le_bytes());
    })
    .is_err());
    // the last post_off of the head section points past the posting bytes
    assert!(open_patched("postend", |b| {
        let (o, _) = sec(b, 3);
        let n = u32::from_le_bytes(le_bytes(b, o)) as usize;
        let at = o + 4 + (n + 1) * 4 + n * 8;
        b[at..at + 8].copy_from_slice(&u64::MAX.to_le_bytes());
    })
    .is_err());
    // term_off[1] of the head section passes term_off[2], though both lie inside the term bytes
    assert!(open_patched("termorder", |b| {
        let at = sec(b, 3).0 + 4;
        let third = b[at + 3 * 4..at + 4 * 4].to_vec();
        b[at + 4..at + 2 * 4].copy_from_slice(&third);
    })
    .is_err());
    // the head section is cut short
    assert!(open_patched("short", |b| {
        let at = SECTION_TABLE + 3 * 16 + 8;
        b[at..at + 8].copy_from_slice(&10u64.to_le_bytes());
    })
    .is_err());
    // the term count claims more terms than the section holds
    assert!(open_patched("count", |b| {
        let at = sec(b, 4).0;
        b[at..at + 4].copy_from_slice(&u32::MAX.to_le_bytes());
    })
    .is_err());
}

#[test]
fn open_rejects_corrupt_doc_tables() {
    assert!(open_patched("docs", |b| {
        let at = SECTION_TABLE + 8;
        b[at..at + 8].copy_from_slice(&16u64.to_le_bytes());
    })
    .is_err());
    assert!(open_patched("order", |b| {
        let at = SECTION_TABLE + 2 * 16 + 8;
        b[at..at + 8].copy_from_slice(&8u64.to_le_bytes());
    })
    .is_err());
}

#[test]
fn open_rejects_bad_interior_doc_offsets() {
    // offs[5] beyond the blob
    assert!(open_patched("offbig", |b| {
        let at = sec(b, 0).0 + 5 * 8;
        b[at..at + 8].copy_from_slice(&u64::MAX.to_le_bytes());
    })
    .is_err());
    // offs[5] below offs[4]
    assert!(open_patched("offdec", |b| {
        let at = sec(b, 0).0 + 5 * 8;
        b[at..at + 8].copy_from_slice(&0u64.to_le_bytes());
    })
    .is_err());
}

#[test]
fn open_rejects_offsets_that_make_two_ids_share_a_record() {
    // offs[1] == offs[2]: ids 1 and 2 would both decode record 2
    assert!(open_patched("offeq", |b| {
        let s = sec(b, 0).0;
        let two = b[s + 16..s + 24].to_vec();
        b[s + 8..s + 16].copy_from_slice(&two);
    })
    .is_err());
    // a table that does not start at the first record
    assert!(open_patched("offstart", |b| {
        let at = sec(b, 0).0;
        b[at..at + 8].copy_from_slice(&1u64.to_le_bytes());
    })
    .is_err());
}

#[test]
fn open_rejects_out_of_range_title_order() {
    assert!(open_patched("ordrange", |b| {
        let at = sec(b, 2).0 + 4 * 3;
        b[at..at + 4].copy_from_slice(&50u32.to_le_bytes());
    })
    .is_err());
}

/// A one-term section whose only posting list is `post`.
fn one_term_section(post: &[u8]) -> Vec<u8> {
    let mut s = 1u32.to_le_bytes().to_vec();
    s.extend(0u32.to_le_bytes());
    s.extend(1u32.to_le_bytes());
    s.extend(0u64.to_le_bytes());
    s.extend((post.len() as u64).to_le_bytes());
    s.push(b'a');
    s.extend_from_slice(post);
    s
}

/// Whether decoding the first posting list panics, as lookup's damage handling expects.
fn damaged(t: &Terms<'_>) -> bool {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| t.postings(0))).is_err()
}

#[test]
fn postings_never_wrap_or_name_missing_docs() {
    let mut big = Vec::new();
    write_varint(&mut big, (1u64 << 32) + 100);
    let sec = one_term_section(&big);
    let t = Terms::parse(&sec, 50, false).unwrap();
    assert!(damaged(&t));
    // two huge deltas overflow u64 when summed
    let mut two = Vec::new();
    write_varint(&mut two, 3);
    write_varint(&mut two, u64::MAX);
    write_varint(&mut two, u64::MAX);
    let sec = one_term_section(&two);
    let t = Terms::parse(&sec, 50, false).unwrap();
    assert!(damaged(&t));
    // head postings are doc << 1 | in_title
    let mut head = Vec::new();
    write_varint(&mut head, 2 * 49 + 1);
    let sec = one_term_section(&head);
    let t = Terms::parse(&sec, 50, true).unwrap();
    assert_eq!(t.postings(0), vec![99]);
    // the next one names a document past the last: not a shorter list
    write_varint(&mut head, 2);
    let sec = one_term_section(&head);
    let t = Terms::parse(&sec, 50, true).unwrap();
    assert!(damaged(&t));
}

#[test]
fn pack_len_round_trips_and_zero_means_unknown() {
    let path = tmp("packlen");
    let mut b = Builder::new();
    b.set_pack_len(1234);
    b.finish(&path).unwrap();
    assert_eq!(Index::open(&path).unwrap().pack_len(), Some(1234));
    let mut bytes = std::fs::read(&path).unwrap();
    bytes[16..24].copy_from_slice(&0u64.to_le_bytes());
    // without the checksum trailer, which the change would no longer match
    bytes.truncate(bytes.len() - TRAILER_LEN);
    std::fs::write(&path, &bytes).unwrap();
    assert_eq!(Index::open(&path).unwrap().pack_len(), None);
    let big = u64::from(u32::MAX) + 1;
    let mut b = Builder::new();
    b.set_pack_len(big);
    b.finish(&path).unwrap();
    assert_eq!(
        Index::open(&path).unwrap().pack_len(),
        Some(big),
        "packs past 4 GiB"
    );
    remove_with_marker(&path);
}

#[test]
fn varints_round_trip_the_whole_u64_range() {
    for v in [0, 127, 128, 1 << 56, (1 << 63) - 1, 1 << 63, u64::MAX] {
        let mut buf = Vec::new();
        write_varint(&mut buf, v);
        buf.push(0x2a);
        let mut pos = 0;
        assert_eq!(read_varint(&buf, &mut pos), v);
        assert_eq!(buf[pos], 0x2a, "{v} left the reader mid-varint");
    }
    // one cut short by the end of the bytes ends there
    for (cut, value) in [(&[][..], 0), (&[0x85], 5)] {
        let mut pos = 0;
        assert_eq!(read_varint(cut, &mut pos), value);
        assert_eq!(pos, cut.len());
    }
}

#[test]
#[ignore]
fn time_open_100k_terms() {
    let path = tmp("time");
    build(100_000, &path);
    let t = std::time::Instant::now();
    for _ in 0..100 {
        let ix = Index::open(&path).unwrap();
        std::hint::black_box(&ix);
    }
    eprintln!("open: {:?} per call", t.elapsed() / 100);
    remove_with_marker(&path);
}

#[test]
fn a_changed_byte_in_a_record_or_posting_is_refused() {
    let good = {
        let path = tmp("flip-src");
        build(50, &path);
        let b = std::fs::read(&path).unwrap();
        remove_with_marker(&path);
        b
    };
    // a title's letter, a full-text posting, a precomputed line
    let title = good.windows(5).position(|w| w == b"word7").unwrap();
    let (full, full_len) = sec(&good, 4);
    let (shown, _) = sec(&good, 6);
    for at in [title, full + full_len - 1, shown + 3] {
        let r = open_summed("flip", |b| b[at] ^= 1);
        assert!(r.is_err(), "byte {at}");
    }
}

#[test]
fn an_index_without_a_checksum_still_opens() {
    let r = open_patched("nosum", |_| {});
    assert!(r.is_ok(), "written by an earlier bd");
}
