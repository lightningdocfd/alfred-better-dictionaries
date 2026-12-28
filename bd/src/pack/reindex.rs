//! Rebuilding a dictionary's index from its existing pack.
use super::format::{
    blocks_id, gunzip_member, pack_id, split_block, GZIP_MAGIC, MAX_DEFINITION_BYTES,
    PACK_HEADER_LEN, PACK_MAGIC,
};
use super::publish::{sync, Publish, PUBLISH};
use super::titles::{title_of, Namer};
use super::{batch_full, damage, is_damaged, lock_dict, open_paired, Doc};
use crate::store::DataDir;
use crate::text::content_hash;
use crate::{index, item, ui};
use anyhow::{bail, Context, Result};
use rayon::prelude::*;
use std::io::Read;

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
/// pack (an import just wrote it). A damaged pack is remembered and refused from then on.
pub fn reindex_from_pack(data: &DataDir, id: &str) -> Result<usize> {
    let _lock = lock_dict(data, id)?;
    if let Some(p) = open_paired(data, id) {
        return Ok(p.index.n);
    }
    let pack_path = data.pack(id);
    if is_damaged(data, id) {
        bail!(
            "{} is damaged; re-import the dictionary with .dict-import",
            pack_path.display()
        );
    }
    let mut file = std::fs::File::open(&pack_path)
        .with_context(|| format!("reading {}", pack_path.display()))?;
    let mut buf = vec![];
    file.read_to_end(&mut buf)
        .with_context(|| format!("reading {}", pack_path.display()))?;
    let publish = Publish::new(data, id);
    let _cleanup = publish.cleanup();
    let old = buf.starts_with(GZIP_MAGIC);
    let mut pos = if old || buf.is_empty() {
        0
    } else if buf.len() >= PACK_HEADER_LEN && buf.starts_with(PACK_MAGIC) {
        PACK_HEADER_LEN
    } else {
        // a later version's pack is not damage: a newer bd reads it
        if buf.len() < PACK_HEADER_LEN || !buf.starts_with(&PACK_MAGIC[..PACK_MAGIC.len() - 1]) {
            damage::mark(data, id, &file);
        }
        bail!(
            "{} is damaged or from a newer version; re-import the dictionary with .dict-import",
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
            let damaged = || {
                damage::mark(data, id, &file);
                format!(
                    "corrupt member at byte {pos} of {}; re-import the dictionary with .dict-import",
                    pack_path.display()
                )
            };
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
                damage::mark(data, id, &file);
                bail!(
                    "{} holds no definitions; re-import the dictionary with .dict-import",
                    pack_path.display()
                );
            }
            // a pack cut short between two blocks reads cleanly, so only its id can tell
            if pack_id(&buf) != 0 && pack_id(&buf) != blocks_id(&buf[PACK_HEADER_LEN..]) {
                damage::mark(data, id, &file);
                bail!(
                    "{} is damaged; re-import the dictionary with .dict-import",
                    pack_path.display()
                );
            }
            builder.set_pack_len(u64::try_from(buf.len())?);
            builder.set_pack_id(pack_id(&buf));
            builder.finish(&publish.index)?;
            n
        }
    };
    // validate once now, so the first lookup finds the marker and skips the full checks
    let _ = index::Index::open(&publish.index);
    prog.done();
    Ok(n)
}
