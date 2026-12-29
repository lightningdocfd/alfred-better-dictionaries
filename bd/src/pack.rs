//! Writing a dictionary's data: the compressed definition pack and its search index.
//!
//! `defs.pack` (version 2) is `BDPACK02`, a generation id (u32, the CRC-32 of the blocks; 0 in
//! packs written before it was recorded), 4 reserved bytes (zero), then gzip members ("blocks"). A
//! block holds definitions in import order, each as `length u32 LE | bytes`, and is closed before
//! it would pass [`format::BLOCK_BYTES`]; a larger definition gets a block of its own. So the pack
//! alone still holds every definition and its boundaries. A pack written before version 2 is one
//! gzip member per definition with no header; [`reindex_from_pack`] rewrites it as version 2.
mod damage;
mod format;
mod publish;
mod reindex;
mod titles;

pub use damage::{check_damaged, is_damaged};
#[cfg(test)]
pub use format::single_definition_pack;
pub use format::{definition_hashes, read_from_pack, MAX_DEFINITION_BYTES};
pub use reindex::reindex_from_pack;
pub use titles::{group_by_title, title_of};

use crate::store::{lock_exclusive, try_lock_exclusive, DataDir};
use crate::{index, item, sweep, ui};
use anyhow::{bail, Result};
use publish::{sync, Publish, PUBLISH};
use rayon::prelude::*;
use std::fs::File;
use std::os::unix::fs::FileExt;
use titles::Namer;

/// Definitions prepared and indexed per parallel batch.
const CHUNK: usize = 2000;
/// A batch also ends here, so very large definitions are not held 2000 at a time.
const CHUNK_BYTES: usize = 64 << 20;

fn batch_full(definitions: usize, bytes: usize) -> bool {
    definitions >= CHUNK || bytes >= CHUNK_BYTES
}

/// One definition on its way into the pack and index.
#[derive(Debug)]
struct Doc {
    word: String,
    name: String,
    defn: String,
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
    open_paired_between(data, id, &|| {})
}

/// A re-import may publish between the two opens, leaving an index and a pack of different
/// generations in hand, so a mismatch is tried once more. `between` stands in for that in tests.
fn open_paired_between(data: &DataDir, id: &str, between: &dyn Fn()) -> Option<Paired> {
    for _ in 0..2 {
        let index = index::Index::open(data.index(id)).ok()?;
        between();
        let pack = File::open(data.pack(id)).ok()?;
        if pairs(&index, &pack) {
            return Some(Paired { index, pack });
        }
    }
    None
}

/// Whether `index` was built from `pack`: the recorded length, and the generation id if the index
/// records one.
fn pairs(index: &index::Index, pack: &File) -> bool {
    let length = index
        .pack_len()
        .is_none_or(|want| pack.metadata().is_ok_and(|m| m.len() == want));
    length
        && index.pack_id().is_none_or(|want| {
            let mut header = [0; format::PACK_HEADER_LEN];
            pack.read_exact_at(&mut header, 0).is_ok() && format::pack_id(&header) == want
        })
}

/// True if the dictionary has a readable index of the current format that matches its pack.
pub fn index_ok(data: &DataDir, id: &str) -> bool {
    open_paired(data, id).is_some()
}

/// True if lookup's automatic repair cannot bring the dictionary back, so only a re-import can:
/// its pack is known to be damaged, or its index does not open and there is no readable pack or
/// legacy HTML page to rebuild from, or a migration crashed, or failed on it, recently.
pub fn needs_reimport(data: &DataDir, id: &str) -> bool {
    if is_damaged(data, id) {
        return true;
    }
    if index_ok(data, id) {
        return false;
    }
    let rebuildable = File::open(data.pack(id)).is_ok() || has_legacy_page(data, id);
    !rebuildable || crate::retry::migrate_crashed(data) || failed_recently(data, id)
}

/// Whether the legacy HTML folder holds a page; migration has nothing to build from otherwise.
fn has_legacy_page(data: &DataDir, id: &str) -> bool {
    std::fs::read_dir(data.legacy_html(id))
        .into_iter()
        .flatten()
        .flatten()
        .any(|e| e.file_name().as_encoded_bytes().ends_with(b".html"))
}

/// Whether a migration failed recently and what it recorded applies to `id`.
fn failed_recently(data: &DataDir, id: &str) -> bool {
    let ids = crate::store::imported_ids(data).unwrap_or_default();
    crate::retry::recent_migrate_failure(data).is_some_and(|why| {
        crate::migrate::failure_covers(&why, ids.iter().map(String::as_str), [id])
    })
}

/// True if `name` is a half-written file that the holder of the dictionary lock may delete.
fn is_stale_temp(name: &str) -> bool {
    name == "index.bin.new"
        || match sweep::temp_of(name) {
            // builds write these, under the lock
            Some(("defs.pack" | "index.bin" | "index.bin.new", _)) => true,
            // lookups write these without it
            Some(("index.bin.ok" | "defs.pack.damaged", pid)) => sweep::gone(pid),
            _ => false,
        }
}

/// The half-written files in the dictionary's folder.
fn stale_temps(data: &DataDir, id: &str) -> impl Iterator<Item = std::fs::DirEntry> {
    std::fs::read_dir(data.dict_dir(id))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_str().is_some_and(is_stale_temp))
}

/// Delete temp files a crashed build or lookup left in the dictionary's folder. Callers hold the
/// dictionary's lock.
fn remove_stale_temps(data: &DataDir, id: &str) {
    for e in stale_temps(data, id) {
        if e.file_type().is_ok_and(|t| t.is_file()) {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// Clear a crashed writer's leftovers from the folder `id`, unless a build holds it. Only a
/// folder with such a file is locked, and only those files go, so `cache/` and old data never do.
pub fn sweep_temps(data: &DataDir, id: &str) {
    if stale_temps(data, id).next().is_some() {
        if let Ok(Some(_lock)) = try_lock_exclusive(&data.dict_lock(id)) {
            remove_stale_temps(data, id);
        }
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
    let publish = Publish::new(data, id);
    let _cleanup = publish.cleanup();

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
    let mut pack = publish.create_pack()?;
    let mut done = 0;
    loop {
        let mut group: Vec<Doc> = vec![];
        let mut bytes = 0;
        while !batch_full(group.len(), bytes) {
            let Some(doc) = docs.next() else { break };
            bytes += doc.defn.len();
            group.push(doc);
        }
        if group.is_empty() {
            break;
        }
        let built: Vec<item::Prepared> = group
            .par_iter()
            .map(|d| item::prepare(&sel, &d.word, &d.name, &d.defn))
            .collect();
        for (d, p) in group.iter().zip(built) {
            pack.push(d.defn.as_bytes(), p)?;
        }
        pack.flush(&mut builder)?;
        done += group.len();
        prog.update(done, total, group.last().map_or("", |d| d.word.as_str()));
    }
    let pack = pack.finish(&mut builder)?;
    sync(pack.into_inner().map_err(|e| e.into_error())?)?;

    ui::notify(data, "Writing the search index", "almost done…");
    builder.finish(&publish.index_new)?;
    let registered = register(&|| publish.run(&PUBLISH))?;
    // validate once now, so the first lookup finds the marker and skips the full checks
    let _ = index::Index::open(&publish.index);
    prog.done();
    Ok((total, registered))
}

#[cfg(test)]
mod tests;
