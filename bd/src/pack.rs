//! Writing a dictionary's data: the compressed definition pack and its search index.
use crate::store::{lock_exclusive, sibling, temp_path, DataDir};
use crate::text::content_hash;
use crate::{index, item, ui};
use anyhow::{bail, Context, Result};
use rayon::prelude::*;
use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Write};
use std::path::PathBuf;

/// Definitions prepared and indexed per parallel batch.
const CHUNK: usize = 2000;

/// Largest definition accepted when decompressing, a guard against corrupt or hostile packs.
pub const MAX_DEFINITION_BYTES: u64 = 64 << 20;

/// The `d:title` of a definition's opening tag; an empty title counts as none, so migration
/// and the pack builder accept exactly the same definitions.
pub fn title_of(defn: &str) -> Option<String> {
    const OPEN: &str = "d:title=\"";
    let mut rest = defn;
    loop {
        rest = &rest[rest.find(OPEN)? + OPEN.len()..];
        // a value does not run across lines: then this was not the attribute
        let end = rest.find(['"', '\n'])?;
        if rest[end..].starts_with('"') {
            return (end > 0).then(|| rest[..end].to_string());
        }
    }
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

/// Longest hex stem a cache file name keeps verbatim; longer ones are cut and given a hash, so
/// every name stays well under the 255-byte file name limit.
const NAME_STEM_MAX: usize = 160;

/// 64-bit FNV-1a hash of `s`.
fn fnv1a(s: &str) -> u64 {
    s.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// Cache file name of the n-th entry titled `word`; the separator keeps ("X1", 0) and ("X", 10) apart.
pub fn entry_name(word: &str, n: usize) -> String {
    let key = format!("{word}\u{1}{n}");
    let hex = item::base16(&key);
    if hex.len() <= NAME_STEM_MAX {
        return format!("{hex}.html");
    }
    format!("{}-{:016x}.html", &hex[..NAME_STEM_MAX], fnv1a(&key))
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

/// A dictionary's index together with an open handle on the pack it was built from. Definitions
/// are read through the handle, so a re-import that renames a new pack into place meanwhile
/// cannot mix generations.
#[derive(Debug)]
pub struct Paired {
    /// The memory-mapped index.
    pub index: index::Index,
    /// The pack file the index points into.
    pub pack: File,
}

/// The dictionary's index and pack, if both open and the index matches the pack.
pub fn open_paired(data: &DataDir, id: &str) -> Option<Paired> {
    let index = index::Index::open(data.index(id)).ok()?;
    let pack = File::open(data.pack(id)).ok()?;
    let paired = match index.pack_len() {
        None => true,
        Some(want) => pack.metadata().is_ok_and(|m| m.len() == want),
    };
    paired.then_some(Paired { index, pack })
}

/// True if the dictionary has a readable index of the current format that matches its pack.
pub fn index_ok(data: &DataDir, id: &str) -> bool {
    open_paired(data, id).is_some()
}

/// True if lookup's automatic repair cannot bring the dictionary back, so only a re-import can:
/// its index does not open and there is no readable pack or legacy HTML folder to rebuild from,
/// or a migration failed recently.
pub fn needs_reimport(data: &DataDir, id: &str) -> bool {
    if index_ok(data, id) {
        return false;
    }
    let rebuildable = File::open(data.pack(id)).is_ok() || data.legacy_html(id).is_dir();
    !rebuildable
        || crate::store::modified_within(
            &crate::store::Job::Migrate.failed_path(data),
            crate::retry::MIGRATE_RETRY_SECS,
        )
}

/// Delete temp files a crashed build left in the dictionary's folder. Callers hold the
/// dictionary's lock, so no live writer owns them.
fn remove_stale_temps(data: &DataDir, id: &str) {
    for e in std::fs::read_dir(data.dict_dir(id))
        .into_iter()
        .flatten()
        .flatten()
    {
        let name = e.file_name();
        let name = name.to_string_lossy();
        let is_file = e.file_type().is_ok_and(|t| t.is_file());
        if is_file && (name.ends_with(".tmp") || name.starts_with("index.bin.new")) {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// One step of publishing a new pack and index.
#[derive(Debug, Clone, Copy)]
enum Step {
    RemoveIndex,
    RenamePack,
    RenameIndex,
}

/// The order a rebuild is published in. The old index goes first, so whatever point a crash
/// stops at, `index.bin` is either missing (rebuilt from the pack by the next lookup) or pairs
/// with `defs.pack`; it never describes a pack it was not built from.
const PUBLISH: [Step; 3] = [Step::RemoveIndex, Step::RenamePack, Step::RenameIndex];

/// Paths a rebuild publishes from and to.
#[derive(Debug)]
struct Publish {
    pack_tmp: PathBuf,
    pack: PathBuf,
    index_new: PathBuf,
    index: PathBuf,
}

impl Publish {
    fn run(&self, steps: &[Step]) -> Result<()> {
        for step in steps {
            match step {
                Step::RemoveIndex => match std::fs::remove_file(&self.index) {
                    Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                        return Err(e)
                            .with_context(|| format!("removing {}", self.index.display()));
                    }
                    _ => {}
                },
                Step::RenamePack => std::fs::rename(&self.pack_tmp, &self.pack)
                    .with_context(|| format!("replacing {}", self.pack.display()))?,
                Step::RenameIndex => std::fs::rename(&self.index_new, &self.index)
                    .with_context(|| format!("replacing {}", self.index.display()))?,
            }
        }
        Ok(())
    }
}

/// Build the pack and index under the dictionary lock, then call `register` with the publish
/// step: it checks the registry, runs the step, and records the entry only once that succeeds.
pub fn pack_import<T>(
    data: &DataDir,
    id: &str,
    words: Vec<(String, Vec<String>)>,
    register: impl FnOnce(&dyn Fn() -> Result<()>) -> Result<T>,
) -> Result<(usize, T)> {
    let _lock = lock_dict(data, id)?;
    build_and_publish(data, id, words, register)
}

/// Build and publish fixture data without a registry entry.
#[cfg(test)]
pub fn pack_and_index(
    data: &DataDir,
    id: &str,
    words: Vec<(String, Vec<String>)>,
) -> Result<usize> {
    pack_import(data, id, words, |publish| publish()).map(|(n, ())| n)
}

/// Pack the definitions from `read` only if the dictionary still has
/// no pack once its lock is held (`None` otherwise, without calling `read`): a pack an import
/// published meanwhile is newer than the data `read` would supply.
pub fn pack_and_index_if_unpacked(
    data: &DataDir,
    id: &str,
    read: impl FnOnce() -> Result<Vec<(String, Vec<String>)>>,
) -> Result<Option<usize>> {
    let _lock = lock_dict(data, id)?;
    if data.pack(id).exists() {
        return Ok(None);
    }
    build_and_publish(data, id, read()?, |publish| publish()).map(|(n, ())| Some(n))
}

/// Create the dictionary's folder, take its writer lock and clear what a crashed writer left.
fn lock_dict(data: &DataDir, id: &str) -> Result<File> {
    std::fs::create_dir_all(data.dict_dir(id))?;
    let lock = lock_exclusive(&data.dict_lock(id))?;
    remove_stale_temps(data, id);
    Ok(lock)
}

/// Build the pack and index of `words` under temp names and publish them; callers hold the lock.
fn build_and_publish<T>(
    data: &DataDir,
    id: &str,
    words: Vec<(String, Vec<String>)>,
    register: impl FnOnce(&dyn Fn() -> Result<()>) -> Result<T>,
) -> Result<(usize, T)> {
    let publish = Publish {
        pack_tmp: temp_path(&data.pack(id)),
        pack: data.pack(id),
        index_new: sibling(&data.index(id), "new"),
        index: data.index(id),
    };
    let _cleanup = RemoveOnDrop(vec![publish.pack_tmp.clone(), publish.index_new.clone()]);

    let entries = || words.iter().filter(|(w, _)| !w.is_empty());
    let total: usize = entries().map(|(_, defs)| defs.len()).sum();
    // an empty build would replace the dictionary (or the old data it is built from) with nothing
    if total == 0 {
        bail!("{id} has no definitions; nothing was published");
    }

    if entries()
        .flat_map(|(_, defs)| defs)
        .any(|d| d.len() as u64 > MAX_DEFINITION_BYTES)
    {
        bail!("a definition is larger than {MAX_DEFINITION_BYTES} bytes");
    }

    // each definition is moved out as its batch is taken, so it is freed once that batch is packed
    let mut namer = Namer::default();
    let mut docs = words
        .into_iter()
        .filter(|(w, _)| !w.is_empty())
        .flat_map(|(word, defs)| defs.into_iter().map(move |defn| (word.clone(), defn)))
        .map(|(word, defn)| Doc {
            name: namer.next(&word),
            word,
            defn,
        });

    let mut prog = ui::Progress::new(data, "Packing definitions & building index");
    let sel = item::Sel::new()?;
    let mut builder = index::Builder::new();
    let mut pack = std::io::BufWriter::new(std::fs::File::create(&publish.pack_tmp)?);
    let mut offset: u64 = 0;
    let mut done = 0;
    loop {
        let group: Vec<Doc> = docs.by_ref().take(CHUNK).collect();
        if group.is_empty() {
            break;
        }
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
    builder.finish(&publish.index_new)?;
    let registered = register(&|| publish.run(&PUBLISH))?;
    // validate once now, so the first lookup finds the marker and skips the full checks
    let _ = index::Index::open(&publish.index);
    prog.done();
    Ok((total, registered))
}

/// Rebuild only the search index of a dictionary from its existing pack
/// (the pack alone holds every definition, in import order). Does nothing when, once the
/// dictionary's lock is held, the index already pairs with the pack (an import just wrote it).
pub fn reindex_from_pack(data: &DataDir, id: &str) -> Result<usize> {
    let _lock = lock_dict(data, id)?;
    if let Some(p) = open_paired(data, id) {
        return Ok(p.index.n);
    }
    let pack_path = data.pack(id);
    let buf =
        std::fs::read(&pack_path).with_context(|| format!("reading {}", pack_path.display()))?;
    let sel = item::Sel::new()?;
    let mut builder = index::Builder::new();
    let mut namer = Namer::default();
    let mut prog = ui::Progress::new(data, &format!("Building search index ({id})"));
    let mut pos = 0usize;
    while pos < buf.len() {
        // decode up to CHUNK members, remembering where each one sits
        let mut chunk: Vec<(u64, u64, u64, Doc)> = vec![];
        while pos < buf.len() && chunk.len() < CHUNK {
            let (raw, consumed) = gunzip_member(&buf[pos..]).with_context(|| {
                format!("corrupt member at byte {pos} of {}", pack_path.display())
            })?;
            // lookup hashes the bytes it reads from the pack, which may not be valid UTF-8
            let hash = content_hash(&raw);
            let defn = String::from_utf8_lossy(&raw).into_owned();
            let word = title_of(&defn).unwrap_or_default();
            let name = namer.next(&word);
            chunk.push((pos as u64, consumed as u64, hash, Doc { word, name, defn }));
            pos += consumed;
        }
        let built: Vec<item::Prepared> = chunk
            .par_iter()
            .map(|(off, len, hash, d)| {
                let mut p = item::prepare(&sel, &d.word, &d.name, &d.defn);
                p.rec.off = *off;
                p.rec.len = *len;
                p.shown.hash = *hash;
                p
            })
            .collect();
        for p in &built {
            builder.add(p);
        }
        let last_word = chunk.last().map_or("", |c| c.3.word.as_str());
        prog.update(pos, buf.len(), last_word);
    }
    let n = builder.len();
    // an empty pack is damage: its index would look healthy and find nothing, ever
    if n == 0 {
        bail!(
            "{} holds no definitions; re-import the dictionary",
            pack_path.display()
        );
    }
    builder.set_pack_len(u64::try_from(buf.len())?);
    builder.finish(data.index(id))?;
    // validate once now, so the first lookup finds the marker and skips the full checks
    let _ = index::Index::open(data.index(id));
    prog.done();
    Ok(n)
}

#[cfg(test)]
mod tests {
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
    fn long_titles_get_short_distinct_cache_names() {
        let long = "長".repeat(120);
        let other = format!("{}x", "長".repeat(119));
        let names = [
            entry_name(&long, 0),
            entry_name(&long, 1),
            entry_name(&other, 0),
        ];
        for n in &names {
            assert!(n.len() < 255, "{} bytes", n.len());
        }
        assert_ne!(names[0], names[1]);
        assert_ne!(names[0], names[2]);
        assert_eq!(
            entry_name("X", 3),
            format!("{}.html", item::base16("X\u{1}3"))
        );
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
    fn entry_names_differ_for_colliding_title_counts() {
        assert_ne!(entry_name("X1", 0), entry_name("X", 10));
        assert_eq!(entry_name("X", 3), entry_name("X", 3));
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

    /// Titles of every index entry as read back from the pack, or `None` when there is no index.
    fn pack_titles(data: &DataDir, id: &str) -> Option<Vec<bool>> {
        let idx = index::Index::open(data.index(id)).ok()?;
        let pack = std::fs::read(data.pack(id)).unwrap();
        Some(
            (0..idx.n as u32)
                .map(|i| {
                    let d = idx.doc(i);
                    let end = (d.off + d.len) as usize;
                    end <= pack.len()
                        && gunzip_member(&pack[d.off as usize..end]).is_ok_and(|(h, _)| {
                            String::from_utf8_lossy(&h)
                                .contains(&format!("d:title=\"{}\"", d.title))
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
        for stop in 0..=PUBLISH.len() {
            let data = tmp_data("publish");
            pack_and_index(&data, "dict", a.clone()).unwrap();
            let old_len = std::fs::metadata(data.pack("dict")).unwrap().len();
            // build the new generation's files, then publish only the first `stop` steps
            let mut builder = index::Builder::new();
            let sel = item::Sel::new().unwrap();
            let mut blob = vec![];
            for (w, defs) in &b {
                let gz = gzip(defs[0].as_bytes()).unwrap();
                let mut p = item::prepare(&sel, w, &entry_name(w, 0), &defs[0]);
                p.rec.off = blob.len() as u64;
                p.rec.len = gz.len() as u64;
                blob.extend(gz);
                builder.add(&p);
            }
            assert_eq!(blob.len() as u64, old_len);
            builder.set_pack_len(blob.len() as u64);
            let publish = Publish {
                pack_tmp: temp_path(&data.pack("dict")),
                pack: data.pack("dict"),
                index_new: sibling(&data.index("dict"), "new"),
                index: data.index("dict"),
            };
            std::fs::write(&publish.pack_tmp, &blob).unwrap();
            builder.finish(&publish.index_new).unwrap();
            publish.run(&PUBLISH[..stop]).unwrap();
            if let Some(ok) = pack_titles(&data, "dict") {
                assert!(
                    ok.iter().all(|&o| o),
                    "stopped after {stop} steps: index and pack disagree"
                );
                assert!(index_ok(&data, "dict"));
            }
            std::fs::remove_dir_all(data.path()).unwrap();
        }
    }

    #[test]
    fn a_title_is_the_first_quoted_value_on_one_line() {
        let title = |d: &str| title_of(d);
        assert_eq!(title(r#"<d:entry d:title="a b">"#).as_deref(), Some("a b"));
        assert_eq!(title(r#"d:title="x" d:title="y""#).as_deref(), Some("x"));
        assert_eq!(
            title("d:title=\"cut\noff d:title=\"next\"").as_deref(),
            Some("next")
        );
        assert_eq!(
            title(r#"d:title="" d:title="y""#),
            None,
            "empty counts as none"
        );
        assert_eq!(title(r#"d:title="unterminated"#), None);
        assert_eq!(title("no title"), None);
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
        let pack = std::fs::read(data.pack("d")).unwrap();
        let ix = index::Index::open(data.index("d")).unwrap();
        for (i, s) in imported.iter().enumerate() {
            let d = ix.doc(i as u32);
            let member = &pack[d.off as usize..(d.off + d.len) as usize];
            let (html, _) = gunzip_member(member).unwrap();
            assert_eq!(
                s.hash,
                item::seal(content_hash(&html), &s.subtitle, &s.pron)
            );
        }
        drop(ix);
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
        bytes[..8].copy_from_slice(b"BDIDX003");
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
}
