//! Writing a dictionary's data: the compressed definition pack and its search index.
//!
//! `defs.pack` (version 2) is `BDPACK02`, 8 reserved bytes (zero), then gzip members ("blocks").
//! A block holds definitions in import order, each as `length u32 LE | bytes`, and is closed
//! before it would pass [`format::BLOCK_BYTES`]; a larger definition gets a block of its own. So the pack
//! alone still holds every definition and its boundaries. A pack written before version 2 is one
//! gzip member per definition with no header; [`reindex_from_pack`] rewrites it as version 2.
mod format;
mod publish;
mod reindex;
mod titles;

#[cfg(test)]
pub use format::single_definition_pack;
pub use format::{read_from_pack, MAX_DEFINITION_BYTES};
pub use reindex::reindex_from_pack;
pub use titles::{group_by_title, title_of};

use crate::store::{lock_exclusive, DataDir};
use crate::{index, item, ui};
use anyhow::{bail, Result};
use publish::{sync, Publish, PUBLISH};
use rayon::prelude::*;
use std::fs::File;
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
        || crate::retry::migrate_crashed(data)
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
