//! Writing a dictionary's data: the compressed definition pack and its search index.
//!
//! `defs.pack` (version 2) is `BDPACK02`, 8 reserved bytes (zero), then gzip members ("blocks").
//! A block holds definitions in import order, each as `length u32 LE | bytes`, and is closed
//! before it would pass [`BLOCK_BYTES`]; a larger definition gets a block of its own. So the pack
//! alone still holds every definition and its boundaries. A pack written before version 2 is one
//! gzip member per definition with no header; [`reindex_from_pack`] rewrites it as version 2.
use crate::store::{lock_exclusive, sibling, temp_path, DataDir};
use crate::text::content_hash;
use crate::{index, item, ui};
use anyhow::{bail, Context, Result};
use rayon::prelude::*;
use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Write};
use std::os::unix::fs::FileExt;
use std::path::PathBuf;

/// Definitions prepared and indexed per parallel batch.
const CHUNK: usize = 2000;
/// A batch also ends here, so very large definitions are not held 2000 at a time.
const CHUNK_BYTES: usize = 64 << 20;

fn batch_full(definitions: usize, bytes: usize) -> bool {
    definitions >= CHUNK || bytes >= CHUNK_BYTES
}

/// Largest definition accepted when decompressing, a guard against corrupt or hostile packs.
pub const MAX_DEFINITION_BYTES: u64 = 64 << 20;

/// Definitions are compressed together up to this many bytes, so the markup they share is
/// stored once per block rather than once per definition; a lookup inflates one block per row.
const BLOCK_BYTES: usize = 32 << 10;

/// Start of a version 2 pack.
const PACK_MAGIC: &[u8; 8] = b"BDPACK02";
/// The magic and 8 reserved bytes, written as zero and ignored when read.
const PACK_HEADER_LEN: usize = 16;
/// Start of a gzip member, and so of a pack written before version 2.
const GZIP_MAGIC: &[u8] = &[0x1f, 0x8b];
/// The length prefix of a definition inside a block.
const LEN_BYTES: usize = 4;

/// The `d:title` attribute of the `<d:entry>` opening tag: the byte range of the whole attribute
/// and its value, in either quote style and with space around `=`.
fn title_attribute(defn: &str) -> Option<(std::ops::Range<usize>, &str)> {
    const OPEN: &str = "<d:entry";
    let mut at = defn.find(OPEN)? + OPEN.len();
    let bytes = defn.as_bytes();
    let skip_space = |mut i: usize| {
        while bytes.get(i).is_some_and(u8::is_ascii_whitespace) {
            i += 1;
        }
        i
    };
    loop {
        at = skip_space(at);
        let name_end = at + defn[at..].find(|c: char| c == '=' || c == '>' || c.is_whitespace())?;
        let equals = skip_space(name_end);
        if bytes.get(equals) != Some(&b'=') {
            // the tag's end, or an attribute without a value
            if equals == at {
                return None;
            }
            at = equals;
            continue;
        }
        let open = skip_space(equals + 1);
        let quote = *bytes.get(open).filter(|&&q| q == b'"' || q == b'\'')?;
        let close = open + 1 + defn[open + 1..].find(char::from(quote))?;
        if &defn[at..name_end] == "d:title" {
            return Some((at..close + 1, &defn[open + 1..close]));
        }
        at = close + 1;
    }
}

/// The `d:title` of a definition's opening tag, as written between double quotes; an empty title
/// counts as none, so migration and the pack builder accept exactly the same definitions.
pub fn title_of(defn: &str) -> Option<String> {
    let (_, value) = title_attribute(defn)?;
    // a value does not run across lines
    (!value.is_empty() && !value.contains('\n')).then(|| value.replace('"', "&quot;"))
}

/// How far into a definition a page check looks for its title.
const TITLE_WITHIN: usize = 4096;

/// `defn` with its title written the one way a cached page is checked for: `d:title="…"` near the
/// start. A definition already like that is returned unchanged.
fn with_findable_title(mut defn: String, title: &str) -> String {
    let needle = format!("d:title=\"{title}\"");
    let head = &defn.as_bytes()[..defn.len().min(TITLE_WITHIN)];
    if head.windows(needle.len()).any(|w| w == needle.as_bytes()) {
        return defn;
    }
    if let Some((range, _)) = title_attribute(&defn) {
        defn.replace_range(range, "");
        if let Some(at) = defn.find("<d:entry") {
            defn.insert_str(at + "<d:entry".len(), &format!(" {needle}"));
        }
    }
    defn
}

/// Definitions grouped by title, titles in first-seen order; definitions without a title are dropped.
pub fn group_by_title(defs: Vec<String>) -> Vec<(String, Vec<String>)> {
    let mut at: HashMap<String, usize> = HashMap::new();
    let mut out: Vec<(String, Vec<String>)> = vec![];
    for defn in defs {
        let Some(word) = title_of(&defn) else {
            continue;
        };
        let defn = with_findable_title(defn, &word);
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
    // the largest block holds one definition of the largest size and its length;
    // one byte over the cap tells "exactly at the limit" from "past it"
    let cap = MAX_DEFINITION_BYTES + LEN_BYTES as u64;
    (&mut dec).take(cap + 1).read_to_end(&mut out)?;
    if out.len() as u64 > cap {
        bail!("a definition is larger than {MAX_DEFINITION_BYTES} bytes");
    }
    Ok((out, buf.len() - dec.into_inner().len()))
}

/// The definitions of an inflated block, each with its position in it. A block with none, or
/// with a record that runs past its end, is damage.
fn split_block(block: &[u8]) -> Result<Vec<(usize, &[u8])>> {
    let mut out = vec![];
    let mut at = 0;
    while at < block.len() {
        let len = block
            .get(at..at + LEN_BYTES)
            .context("a block ends inside a definition's length")?;
        let len = usize::try_from(u32::from_le_bytes(len.try_into()?))?;
        let start = at + LEN_BYTES;
        let end = start
            .checked_add(len)
            .filter(|&e| e <= block.len())
            .context("a definition runs past the end of its block")?;
        out.push((start, &block[start..end]));
        at = end;
    }
    if out.is_empty() {
        bail!("a block holds no definitions");
    }
    Ok(out)
}

/// The definition of `size` bytes at `start` of the block stored as the `len` bytes at `off` of
/// the open pack. The block's checksum is verified, and the length recorded before the
/// definition must be `size`, so a position from another pack is refused.
pub fn read_from_pack(pack: &File, off: u64, len: u64, start: u64, size: u64) -> Result<Vec<u8>> {
    if off.saturating_add(len) > pack.metadata().context("defs.pack")?.len() {
        bail!("definition lies outside defs.pack");
    }
    let mut buf = vec![0u8; usize::try_from(len)?];
    pack.read_exact_at(&mut buf, off)
        .context("reading defs.pack")?;
    let (mut block, _) = gunzip_member(&buf)?;
    let start = usize::try_from(start)?;
    let end = start.checked_add(usize::try_from(size)?);
    let prefix = start
        .checked_sub(LEN_BYTES)
        .and_then(|a| block.get(a..start));
    let (Some(end), Some(prefix)) = (end.filter(|&e| e <= block.len()), prefix) else {
        bail!("definition lies outside its block");
    };
    if u64::from(u32::from_le_bytes(prefix.try_into()?)) != size {
        bail!("no definition of that size starts there");
    }
    block.truncate(end);
    block.drain(..start);
    Ok(block)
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

/// A block still to be written: its bytes, and the entries in it waiting to learn where it lands.
#[derive(Debug, Default)]
struct Block {
    bytes: Vec<u8>,
    entries: Vec<item::Prepared>,
}

/// Groups definitions into blocks, compresses them, and adds each entry to the index once its
/// block's place in the pack is known. Entries reach the index in the order they were pushed.
#[derive(Debug)]
struct PackWriter<W: Write> {
    out: W,
    /// bytes written to `out`
    offset: u64,
    open: Block,
    full: Vec<Block>,
}

impl<W: Write> PackWriter<W> {
    fn new(mut out: W) -> Result<Self> {
        let mut header = [0u8; PACK_HEADER_LEN];
        header[..PACK_MAGIC.len()].copy_from_slice(PACK_MAGIC);
        out.write_all(&header)?;
        Ok(PackWriter {
            out,
            offset: PACK_HEADER_LEN as u64,
            open: Block::default(),
            full: vec![],
        })
    }

    /// Add one definition, closing the open block first if it would grow past the target.
    fn push(&mut self, definition: &[u8], mut entry: item::Prepared) -> Result<()> {
        let len = u32::try_from(definition.len()).context("definition too large")?;
        if !self.open.bytes.is_empty()
            && self.open.bytes.len() + LEN_BYTES + definition.len() > BLOCK_BYTES
        {
            self.full.push(std::mem::take(&mut self.open));
        }
        self.open.bytes.extend(len.to_le_bytes());
        entry.rec.start = self.open.bytes.len() as u64;
        entry.rec.size = u64::from(len);
        self.open.bytes.extend_from_slice(definition);
        self.open.entries.push(entry);
        Ok(())
    }

    /// Compress the closed blocks (in parallel), write them and index their entries.
    fn flush(&mut self, builder: &mut index::Builder) -> Result<()> {
        let blocks = std::mem::take(&mut self.full);
        let compressed: Vec<Vec<u8>> = blocks
            .par_iter()
            .map(|b| gzip(&b.bytes))
            .collect::<Result<_>>()?;
        for (block, blob) in blocks.into_iter().zip(compressed) {
            self.out.write_all(&blob)?;
            for mut entry in block.entries {
                entry.rec.off = self.offset;
                entry.rec.len = blob.len() as u64;
                builder.add(&entry);
            }
            self.offset += blob.len() as u64;
        }
        Ok(())
    }

    /// Write the last block, record the pack's length in the index, and hand back the output.
    fn finish(mut self, builder: &mut index::Builder) -> Result<W> {
        if !self.open.bytes.is_empty() {
            self.full.push(std::mem::take(&mut self.open));
        }
        self.flush(builder)?;
        builder.set_pack_len(self.offset);
        Ok(self.out)
    }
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
    fn new(data: &DataDir, id: &str) -> Self {
        Publish {
            pack_tmp: temp_path(&data.pack(id)),
            pack: data.pack(id),
            index_new: sibling(&data.index(id), "new"),
            index: data.index(id),
        }
    }

    /// Removes whatever of the temp files a build leaves unpublished.
    fn cleanup(&self) -> RemoveOnDrop {
        RemoveOnDrop(vec![self.pack_tmp.clone(), self.index_new.clone()])
    }

    fn create_pack(&self) -> Result<PackWriter<std::io::BufWriter<File>>> {
        PackWriter::new(std::io::BufWriter::new(File::create(&self.pack_tmp)?))
    }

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

/// A pack holding just `definition`, and its block's place in it: `(pack, off, len, start, size)`.
#[cfg(test)]
pub fn single_definition_pack(definition: &[u8]) -> (Vec<u8>, u64, u64, u64, u64) {
    let mut builder = index::Builder::new();
    let mut pack = PackWriter::new(vec![]).unwrap_or_else(|e| panic!("{e}"));
    pack.push(definition, item::Prepared::default())
        .unwrap_or_else(|e| panic!("{e}"));
    let blob = pack.finish(&mut builder).unwrap_or_else(|e| panic!("{e}"));
    let off = PACK_HEADER_LEN as u64;
    let len = blob.len() as u64 - off;
    (blob, off, len, LEN_BYTES as u64, definition.len() as u64)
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

/// Where a definition sits in a version 2 pack.
#[derive(Debug, Clone, Copy)]
struct Place {
    off: u64,
    len: u64,
    start: u64,
    size: u64,
}

/// A definition read back from a pack.
#[derive(Debug)]
struct Stored {
    doc: Doc,
    /// of the pack's bytes: lookup hashes what it reads, which may not be valid UTF-8
    hash: u64,
    raw: Vec<u8>,
    /// `None` in a pack from before version 2, which is being rewritten
    place: Option<Place>,
}

/// Rebuild the search index of a dictionary from its existing pack (the pack alone holds every
/// definition, in import order). A pack from before version 2 is rewritten in blocks and
/// published with its index, the old index first removed, so a crash leaves a pack to rebuild
/// from. Does nothing when, once the dictionary's lock is held, the index already pairs with the
/// pack (an import just wrote it).
pub fn reindex_from_pack(data: &DataDir, id: &str) -> Result<usize> {
    let _lock = lock_dict(data, id)?;
    if let Some(p) = open_paired(data, id) {
        return Ok(p.index.n);
    }
    let pack_path = data.pack(id);
    let buf =
        std::fs::read(&pack_path).with_context(|| format!("reading {}", pack_path.display()))?;
    let publish = Publish::new(data, id);
    let _cleanup = publish.cleanup();
    let old = buf.starts_with(GZIP_MAGIC);
    let mut pos = if old || buf.is_empty() {
        0
    } else if buf.len() >= PACK_HEADER_LEN && buf.starts_with(PACK_MAGIC) {
        PACK_HEADER_LEN
    } else {
        bail!(
            "{} is damaged or from a newer version; re-import the dictionary",
            pack_path.display()
        );
    };
    let mut rewrite = if old {
        Some(publish.create_pack()?)
    } else {
        None
    };
    let sel = item::Sel::new()?;
    let mut builder = index::Builder::new();
    let mut namer = Namer::default();
    let mut prog = ui::Progress::new(data, &format!("Building search index ({id})"));
    while pos < buf.len() {
        // decode members up to about CHUNK definitions, remembering where each one sits
        let mut chunk: Vec<Stored> = vec![];
        let mut bytes = 0;
        while pos < buf.len() && !batch_full(chunk.len(), bytes) {
            let damaged = || format!("corrupt member at byte {pos} of {}", pack_path.display());
            let (member, consumed) = gunzip_member(&buf[pos..]).with_context(damaged)?;
            let definitions = if old {
                if member.len() as u64 > MAX_DEFINITION_BYTES {
                    bail!("a definition is larger than {MAX_DEFINITION_BYTES} bytes");
                }
                vec![(0, member.as_slice())]
            } else {
                split_block(&member).with_context(damaged)?
            };
            for (start, raw) in definitions {
                bytes += raw.len();
                let defn = String::from_utf8_lossy(raw).into_owned();
                let word = title_of(&defn).unwrap_or_default();
                let name = namer.next(&word);
                chunk.push(Stored {
                    hash: content_hash(raw),
                    raw: if old { raw.to_vec() } else { vec![] },
                    place: (!old).then_some(Place {
                        off: pos as u64,
                        len: consumed as u64,
                        start: start as u64,
                        size: raw.len() as u64,
                    }),
                    doc: Doc { word, name, defn },
                });
            }
            pos += consumed;
        }
        let built: Vec<item::Prepared> = chunk
            .par_iter()
            .map(|s| {
                let mut p = item::prepare(&sel, &s.doc.word, &s.doc.name, &s.doc.defn);
                p.shown.hash = s.hash;
                p
            })
            .collect();
        for (s, mut p) in chunk.iter().zip(built) {
            match (&mut rewrite, s.place) {
                (Some(pack), _) => pack.push(&s.raw, p)?,
                (None, Some(at)) => {
                    p.rec.off = at.off;
                    p.rec.len = at.len;
                    p.rec.start = at.start;
                    p.rec.size = at.size;
                    builder.add(&p);
                }
                (None, None) => bail!("a definition without a place in the pack"),
            }
        }
        if let Some(pack) = &mut rewrite {
            pack.flush(&mut builder)?;
        }
        let last_word = chunk.last().map_or("", |s| s.doc.word.as_str());
        prog.update(pos, buf.len(), last_word);
    }
    let n = match rewrite {
        Some(pack) => {
            let pack = pack.finish(&mut builder)?;
            sync(pack.into_inner().map_err(|e| e.into_error())?)?;
            let n = builder.len();
            builder.finish(&publish.index_new)?;
            publish.run(&PUBLISH)?;
            n
        }
        None => {
            let n = builder.len();
            // an empty pack is damage: its index would look healthy and find nothing, ever
            if n == 0 {
                bail!(
                    "{} holds no definitions; re-import the dictionary",
                    pack_path.display()
                );
            }
            builder.set_pack_len(u64::try_from(buf.len())?);
            builder.finish(&publish.index)?;
            n
        }
    };
    // validate once now, so the first lookup finds the marker and skips the full checks
    let _ = index::Index::open(&publish.index);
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
        let cases: [(&str, Vec<u8>, &str); 9] = [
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

    #[test]
    fn a_title_is_read_from_the_opening_tag_in_either_quote_style() {
        let title = |d: &str| title_of(d);
        for tag in [
            r#"<d:entry d:title="a b">"#,
            r#"<d:entry d:title='a b'>"#,
            r#"<d:entry id="x>y" d:title = "a b">"#,
            "\n<d:entry xmlns:d=\"u\" d:title\n=\n'a b' class=\"e\">",
        ] {
            assert_eq!(title(tag).as_deref(), Some("a b"), "{tag}");
        }
        assert_eq!(
            title(r#"<d:entry d:title='say "hi"'>"#).as_deref(),
            Some("say &quot;hi&quot;")
        );
        for bad in [
            r#"<d:entry id="1"><span d:title="inner">"#,
            r#"<d:entry d:title="" d:title="y">"#,
            r#"<d:entry d:title="unterminated"#,
            "<d:entry d:title=\"cut\noff\">",
            r#"<d:entry d:titles="x">"#,
            "no title",
        ] {
            assert_eq!(title(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_grouped_title_is_written_where_a_page_check_finds_it() {
        let plain = r#"<d:entry id="1" d:title="ok">x</d:entry>"#.to_string();
        let quoted = r#"<d:entry d:title='alpha'>x</d:entry>"#.to_string();
        let far = format!(
            r#"<d:entry pad="{}" d:title="far">x</d:entry>"#,
            "p".repeat(5000)
        );
        let words = group_by_title(vec![plain.clone(), quoted, far]);
        assert_eq!(words[0].1[0], plain, "left as written");
        for (word, defs) in &words[1..] {
            let head = &defs[0][..defs[0].len().min(4096)];
            assert!(head.contains(&format!("d:title=\"{word}\"")), "{head}");
        }
        assert_eq!(words.len(), 3);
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
    fn a_batch_ends_at_a_count_or_a_size() {
        assert!(!batch_full(CHUNK - 1, CHUNK_BYTES - 1));
        assert!(batch_full(CHUNK, 0));
        assert!(batch_full(1, CHUNK_BYTES));
    }
}
