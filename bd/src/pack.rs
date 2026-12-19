//! Writing a dictionary's data: the compressed definition pack and its search index.
use crate::store::{lock_exclusive, sibling, DataDir};
use crate::{index, item, ui};
use anyhow::{bail, Context, Result};
use rayon::prelude::*;
use regex::Regex;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::LazyLock;

/// Definitions prepared and indexed per parallel batch.
const CHUNK: usize = 2000;

/// Largest definition accepted when decompressing, a guard against corrupt or hostile packs.
pub const MAX_DEFINITION_BYTES: u64 = 64 << 20;

// literal pattern: compilation cannot fail
#[expect(
    clippy::expect_used,
    reason = "the pattern is a literal and always compiles"
)]
static TITLE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"d:title="(.*?)""#).expect("literal pattern"));

/// The `d:title` of a definition's opening tag.
pub fn title_of(defn: &str) -> Option<String> {
    TITLE_RE.captures(defn).map(|c| c[1].to_string())
}

/// Definitions grouped by title, titles in first-seen order; definitions without a title are dropped.
pub fn group_by_title(defs: Vec<String>) -> Vec<(String, Vec<String>)> {
    let mut at: HashMap<String, usize> = HashMap::new();
    let mut out: Vec<(String, Vec<String>)> = vec![];
    for defn in defs {
        let Some(word) = title_of(&defn) else {
            continue;
        };
        let i = *at.entry(word.clone()).or_insert_with(|| {
            out.push((word, vec![]));
            out.len() - 1
        });
        out[i].1.push(defn);
    }
    out
}

/// One gzip member holding `data`, with a fixed timestamp so output is reproducible.
pub fn gzip(data: &[u8]) -> Result<Vec<u8>> {
    let mut e = flate2::GzBuilder::new()
        .mtime(0)
        .write(Vec::new(), flate2::Compression::best());
    e.write_all(data)?;
    Ok(e.finish()?)
}

/// Decode the gzip member at the start of `buf`: its bytes, and how many input bytes it took.
pub fn gunzip_member(buf: &[u8]) -> Result<(Vec<u8>, usize)> {
    let mut dec = flate2::bufread::GzDecoder::new(buf);
    let mut out = Vec::new();
    // one byte over the cap tells "exactly at the limit" from "past it"
    (&mut dec)
        .take(MAX_DEFINITION_BYTES + 1)
        .read_to_end(&mut out)?;
    if out.len() as u64 > MAX_DEFINITION_BYTES {
        bail!("a definition is larger than {MAX_DEFINITION_BYTES} bytes");
    }
    Ok((out, buf.len() - dec.into_inner().len()))
}

/// Cache file name of the n-th entry titled `word`; the separator keeps ("X1", 0) and ("X", 10) apart.
pub fn entry_name(word: &str, n: usize) -> String {
    format!("{}.html", item::base16(&format!("{word}\u{1}{n}")))
}

/// Hands out `entry_name`s, counting the entries of each word.
#[derive(Debug, Default)]
struct Namer(HashMap<String, usize>);

impl Namer {
    fn next(&mut self, word: &str) -> String {
        let n = self.0.entry(word.to_string()).or_insert(0);
        let name = entry_name(word, *n);
        *n += 1;
        name
    }
}

/// One definition on its way into the pack and index.
#[derive(Debug)]
struct Doc {
    word: String,
    name: String,
    defn: String,
}

/// Deletes its files when dropped (temp files left by a failed build; renamed files are already gone).
#[derive(Debug)]
struct RemoveOnDrop(Vec<PathBuf>);

impl Drop for RemoveOnDrop {
    fn drop(&mut self) {
        for p in &self.0 {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// Flush `file` and its contents to disk, so a rename that follows cannot publish a short file after a crash.
fn sync(file: std::fs::File) -> Result<()> {
    file.sync_all().context("syncing to disk")
}

/// Compress every definition into one pack file (one gzip member each) and
/// build the search index. Returns the number of documents.
/// Holds the dictionary's lock throughout; the new pack and index are renamed into place back to
/// back, pack first. A lookup that pairs the old index with the new pack fails the title check in
/// `lookup::read_definition` and shows "Definition unavailable" for that hit.
pub fn pack_and_index(
    data: &DataDir,
    id: &str,
    words: Vec<(String, Vec<String>)>,
) -> Result<usize> {
    std::fs::create_dir_all(data.dict_dir(id))?;
    let _lock = lock_exclusive(&data.dict_lock(id))?;
    let pack_path = data.pack(id);
    let pack_tmp = sibling(&pack_path, "tmp");
    let index_path = data.index(id);
    let index_new = sibling(&index_path, "new");
    let _cleanup = RemoveOnDrop(vec![
        pack_tmp.clone(),
        index_new.clone(),
        sibling(&index_new, "tmp"),
    ]);

    let mut namer = Namer::default();
    let docs: Vec<Doc> = words
        .into_iter()
        .filter(|(w, _)| !w.is_empty())
        .flat_map(|(word, defs)| defs.into_iter().map(move |defn| (word.clone(), defn)))
        .map(|(word, defn)| Doc {
            name: namer.next(&word),
            word,
            defn,
        })
        .collect();
    let total = docs.len();

    let mut prog = ui::Progress::new(data, "Packing definitions & building index");
    let sel = item::Sel::new();
    let mut builder = index::Builder::new();
    let mut pack = std::io::BufWriter::new(std::fs::File::create(&pack_tmp)?);
    let mut offset: u64 = 0;
    let mut done = 0;
    for group in docs.chunks(CHUNK) {
        let built: Vec<(Vec<u8>, item::Prepared)> = group
            .par_iter()
            .map(|d| {
                Ok((
                    gzip(d.defn.as_bytes())?,
                    item::prepare(&sel, &d.word, &d.name, &d.defn),
                ))
            })
            .collect::<Result<_>>()?;
        for (blob, mut p) in built {
            p.rec.off = offset;
            p.rec.len = blob.len() as u64;
            pack.write_all(&blob)?;
            offset += blob.len() as u64;
            builder.add(&p);
        }
        done += group.len();
        prog.update(done, total, group.last().map_or("", |d| d.word.as_str()));
    }
    sync(pack.into_inner().map_err(|e| e.into_error())?)?;

    ui::notify(data, "Writing the search index", "almost done…");
    builder.set_pack_len(offset);
    builder.finish(&index_new)?;
    std::fs::rename(&pack_tmp, &pack_path)?;
    std::fs::rename(&index_new, &index_path)?;
    prog.done();
    Ok(total)
}

/// Rebuild only the search index of a dictionary from its existing pack
/// (the pack alone holds every definition, in import order).
pub fn reindex_from_pack(data: &DataDir, id: &str) -> Result<usize> {
    let _lock = lock_exclusive(&data.dict_lock(id))?;
    let pack_path = data.pack(id);
    let buf =
        std::fs::read(&pack_path).with_context(|| format!("reading {}", pack_path.display()))?;
    let sel = item::Sel::new();
    let mut builder = index::Builder::new();
    let mut namer = Namer::default();
    let mut prog = ui::Progress::new(data, &format!("Building search index ({id})"));
    let mut pos = 0usize;
    while pos < buf.len() {
        // decode up to CHUNK members, remembering where each one sits
        let mut chunk: Vec<(u64, u64, Doc)> = vec![];
        while pos < buf.len() && chunk.len() < CHUNK {
            let (raw, consumed) = gunzip_member(&buf[pos..]).with_context(|| {
                format!("corrupt member at byte {pos} of {}", pack_path.display())
            })?;
            let defn = String::from_utf8_lossy(&raw).into_owned();
            let word = title_of(&defn).unwrap_or_default();
            let name = namer.next(&word);
            chunk.push((pos as u64, consumed as u64, Doc { word, name, defn }));
            pos += consumed;
        }
        let built: Vec<item::Prepared> = chunk
            .par_iter()
            .map(|(off, len, d)| {
                let mut p = item::prepare(&sel, &d.word, &d.name, &d.defn);
                p.rec.off = *off;
                p.rec.len = *len;
                p
            })
            .collect();
        for p in &built {
            builder.add(p);
        }
        let last_word = chunk.last().map_or("", |c| c.2.word.as_str());
        prog.update(pos, buf.len(), last_word);
    }
    builder.set_pack_len(u64::try_from(buf.len())?);
    let n = builder.len();
    builder.finish(data.index(id))?;
    prog.done();
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let pack = std::fs::read(data.pack(id)).unwrap();
        for i in 0..idx.n as u32 {
            let d = idx.doc(i);
            let end = (d.off + d.len) as usize;
            assert!(end <= pack.len(), "doc {i} lies outside the pack");
            let (html, _) = gunzip_member(&pack[d.off as usize..end])
                .unwrap_or_else(|e| panic!("doc {i} is not a gzip member: {e}"));
            let html = String::from_utf8(html).unwrap();
            assert!(
                html.contains(&format!("d:title=\"{}\"", d.title)),
                "doc {i} has the wrong body"
            );
        }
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
    fn cache_names_are_unique_across_titles() {
        let data = tmp_data("names");
        pack_and_index(&data, "dict", colliding_words()).unwrap();
        let names = doc_names(&data);
        let unique: std::collections::HashSet<_> = names.iter().collect();
        assert_eq!(unique.len(), names.len());
        std::fs::remove_dir_all(data.path()).unwrap();
    }

    #[test]
    fn entry_names_differ_for_colliding_title_counts() {
        assert_ne!(entry_name("X1", 0), entry_name("X", 10));
        assert_eq!(entry_name("X", 3), entry_name("X", 3));
    }

    #[test]
    fn reindex_from_pack_reproduces_the_import_names() {
        let data = tmp_data("reindex");
        pack_and_index(&data, "dict", colliding_words()).unwrap();
        let before = doc_names(&data);
        assert_eq!(reindex_from_pack(&data, "dict").unwrap(), 12);
        assert_eq!(doc_names(&data), before);
        assert_pack_matches_index(&data, "dict");
        std::fs::remove_dir_all(data.path()).unwrap();
    }

    #[test]
    fn import_and_reindex_record_the_pack_length() {
        let data = tmp_data("packlen");
        pack_and_index(&data, "dict", colliding_words()).unwrap();
        let want = std::fs::metadata(data.pack("dict")).unwrap().len();
        let recorded = |data: &DataDir| index::Index::open(data.index("dict")).unwrap().pack_len();
        assert_eq!(recorded(&data), Some(want));
        assert!(crate::lookup::index_ok(&data, "dict"));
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
    fn failed_build_leaves_no_temp_files() {
        let data = tmp_data("failbuild");
        // a non-empty directory where the final index goes makes the last rename fail
        std::fs::create_dir_all(data.index("dict").join("x")).unwrap();
        assert!(pack_and_index(&data, "dict", words_set("w", 5)).is_err());
        for f in ["defs.pack.tmp", "index.bin.new", "index.bin.new.tmp"] {
            assert!(
                !data.dict_dir("dict").join(f).exists(),
                "{f} was left behind"
            );
        }
        std::fs::remove_dir_all(data.path()).unwrap();
    }

    #[test]
    fn grouping_keeps_first_seen_order_and_drops_untitled_definitions() {
        let groups = group_by_title(vec![
            defn("b", 0),
            "<d:entry>no title</d:entry>".into(),
            defn("a", 0),
            defn("b", 1),
        ]);
        let titles: Vec<_> = groups.iter().map(|g| g.0.as_str()).collect();
        assert_eq!(titles, ["b", "a"]);
        assert_eq!(groups[0].1.len(), 2);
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
    fn gunzip_rejects_garbage() {
        assert!(gunzip_member(b"not gzip at all").is_err());
    }
}
