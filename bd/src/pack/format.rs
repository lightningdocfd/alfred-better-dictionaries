//! The bytes of `defs.pack`: blocks of definitions, each one gzip member. The layout is
//! documented in the parent module.
use crate::text::content_hash;
use crate::{index, item};
use anyhow::{bail, Context, Result};
use rayon::prelude::*;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::fs::FileExt;
use std::path::Path;

/// Largest definition accepted when decompressing, a guard against corrupt or hostile packs.
pub const MAX_DEFINITION_BYTES: u64 = 64 << 20;

/// Definitions are compressed together up to this many bytes, so the markup they share is
/// stored once per block rather than once per definition; a lookup inflates one block per row.
pub(super) const BLOCK_BYTES: usize = 32 << 10;

/// Start of a version 2 pack.
pub(super) const PACK_MAGIC: &[u8; 8] = b"BDPACK02";
/// The magic, the generation id (u32) and 4 reserved bytes, written as zero and ignored when read.
pub(super) const PACK_HEADER_LEN: usize = 16;
/// Where the generation id sits in the header.
const PACK_ID_AT: u64 = PACK_MAGIC.len() as u64;
/// Start of a gzip member, and so of a pack written before version 2.
pub(super) const GZIP_MAGIC: &[u8] = &[0x1f, 0x8b];
/// The length prefix of a definition inside a block.
pub(super) const LEN_BYTES: usize = 4;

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

/// The generation id a version 2 pack's header records; 0 for none (an older pack).
pub(super) fn pack_id(header: &[u8]) -> u32 {
    match header.get(..PACK_HEADER_LEN) {
        Some(h) if h.starts_with(PACK_MAGIC) => {
            let mut id = [0; 4];
            id.copy_from_slice(&h[PACK_MAGIC.len()..PACK_MAGIC.len() + 4]);
            u32::from_le_bytes(id)
        }
        _ => 0,
    }
}

/// The generation id of a pack holding these blocks; never 0, which means none is recorded.
pub(super) fn blocks_id(blocks: &[u8]) -> u32 {
    let mut crc = flate2::Crc::new();
    crc.update(blocks);
    crc.sum().max(1)
}

/// Whether the blocks of a whole version 2 pack are those its generation id was computed from,
/// in the same order. True for a pack that records no id.
pub(super) fn id_matches(pack: &[u8]) -> bool {
    let id = pack_id(pack);
    id == 0 || id == blocks_id(&pack[PACK_HEADER_LEN..])
}

/// Whether `pack` starts with the magic of a later version: `BDPACK` and two digits above 02.
pub(super) fn is_later_version(pack: &[u8]) -> bool {
    pack.get(..PACK_MAGIC.len()).is_some_and(|magic| {
        magic.starts_with(b"BDPACK")
            && magic[6..].iter().all(u8::is_ascii_digit)
            && magic > PACK_MAGIC.as_slice()
    })
}

/// The definitions of an inflated block, each with its position in it. A block with none, or
/// with a record that runs past its end, is damage.
pub(super) fn split_block(block: &[u8]) -> Result<Vec<(usize, &[u8])>> {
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

/// The hashes of every definition in the pack at `path`, of either layout, sorted: two packs with
/// equal ones hold the same definitions.
pub fn definition_hashes(path: &Path) -> Result<Vec<u64>> {
    let buf = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    let old = buf.starts_with(GZIP_MAGIC);
    let mut pos = if old { 0 } else { PACK_HEADER_LEN };
    if !old && !(buf.len() >= pos && buf.starts_with(PACK_MAGIC)) {
        bail!("{} is not a pack this version reads", path.display());
    }
    let mut hashes = vec![];
    while pos < buf.len() {
        let (member, consumed) = gunzip_member(&buf[pos..])?;
        if old {
            hashes.push(content_hash(&member));
        } else {
            hashes.extend(split_block(&member)?.iter().map(|(_, d)| content_hash(d)));
        }
        pos += consumed;
    }
    hashes.sort_unstable();
    Ok(hashes)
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

/// A block still to be written: its bytes, and the entries in it waiting to learn where it lands.
#[derive(Debug, Default)]
struct Block {
    bytes: Vec<u8>,
    entries: Vec<item::Prepared>,
}

/// Groups definitions into blocks, compresses them, and adds each entry to the index once its
/// block's place in the pack is known. Entries reach the index in the order they were pushed.
#[derive(Debug)]
pub(super) struct PackWriter<W: Write + Seek> {
    out: W,
    /// bytes written to `out`
    offset: u64,
    /// of the blocks written so far; its value is the pack's generation id
    crc: flate2::Crc,
    open: Block,
    full: Vec<Block>,
}

impl<W: Write + Seek> PackWriter<W> {
    pub(super) fn new(mut out: W) -> Result<Self> {
        let mut header = [0u8; PACK_HEADER_LEN];
        header[..PACK_MAGIC.len()].copy_from_slice(PACK_MAGIC);
        out.write_all(&header)?;
        Ok(PackWriter {
            out,
            offset: PACK_HEADER_LEN as u64,
            crc: flate2::Crc::new(),
            open: Block::default(),
            full: vec![],
        })
    }

    /// Add one definition, closing the open block first if it would grow past the target.
    pub(super) fn push(&mut self, definition: &[u8], mut entry: item::Prepared) -> Result<()> {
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
    pub(super) fn flush(&mut self, builder: &mut index::Builder) -> Result<()> {
        let blocks = std::mem::take(&mut self.full);
        let compressed: Vec<Vec<u8>> = blocks
            .par_iter()
            .map(|b| gzip(&b.bytes))
            .collect::<Result<_>>()?;
        for (block, blob) in blocks.into_iter().zip(compressed) {
            self.out.write_all(&blob)?;
            self.crc.update(&blob);
            for mut entry in block.entries {
                entry.rec.off = self.offset;
                entry.rec.len = blob.len() as u64;
                builder.add(&entry);
            }
            self.offset += blob.len() as u64;
        }
        Ok(())
    }

    /// Write the last block and the generation id, record both and the pack's length in the
    /// index, and hand back the output.
    pub(super) fn finish(mut self, builder: &mut index::Builder) -> Result<W> {
        if !self.open.bytes.is_empty() {
            self.full.push(std::mem::take(&mut self.open));
        }
        self.flush(builder)?;
        builder.set_pack_len(self.offset);
        // from the contents, so a rebuilt pack is reproducible; 0 means "none recorded"
        let id = self.crc.sum().max(1); // as `blocks_id` computes it
        self.out.seek(SeekFrom::Start(PACK_ID_AT))?;
        self.out.write_all(&id.to_le_bytes())?;
        self.out.seek(SeekFrom::Start(self.offset))?;
        builder.set_pack_id(id);
        Ok(self.out)
    }
}

/// A pack holding just `definition`, and its block's place in it: `(pack, off, len, start, size)`.
#[cfg(test)]
pub fn single_definition_pack(definition: &[u8]) -> (Vec<u8>, u64, u64, u64, u64) {
    let mut builder = index::Builder::new();
    let out = std::io::Cursor::new(vec![]);
    let mut pack = PackWriter::new(out).unwrap_or_else(|e| panic!("{e}"));
    pack.push(definition, item::Prepared::default())
        .unwrap_or_else(|e| panic!("{e}"));
    let out = pack.finish(&mut builder).unwrap_or_else(|e| panic!("{e}"));
    let blob = out.into_inner();
    let off = PACK_HEADER_LEN as u64;
    let len = blob.len() as u64 - off;
    (blob, off, len, LEN_BYTES as u64, definition.len() as u64)
}
