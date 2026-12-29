//! On-disk search index (`<dict>/index.bin`), memory-mapped at query time.
//!
//! Layout (version 7; all integers little-endian):
//!   header  : magic[8] | n_docs u32 | pack_id u32 | pack_len u64 | 7 x (offset u64, len u64)
//!             (`pack_len` is the byte length of the paired `defs.pack` and `pack_id` its
//!             generation id; 0 = unknown)
//!   section 0: doc offsets   u64 x (n+1)       into section 1
//!   section 1: doc records   title | forms | page name (varint-prefixed strings), then varints
//!              off | len (the gzip block in `defs.pack`) | start | size (the definition in the
//!              inflated block)
//!   section 2: title order   u32 x n           doc ids sorted by folded title
//!   section 3: head terms    words of titles + inflected forms (each `.infg .inf`, capped)
//!   section 4: full terms    words of the whole definition text (common words dropped)
//!   section 5: shown offsets u64 x (n+1)       into section 6
//!   section 6: shown records hash u64 | subtitle | pronunciation (varint-prefixed strings):
//!              the result line `item::display` derives, precomputed, and the hash of the
//!              definition it was derived from sealed with the line (`item::seal`)
//!
//! A term section is: n u32 | term_off u32 x (n+1) | post_off u64 x (n+1) |
//! term bytes | postings. Terms are sorted (byte order), postings are
//! varint delta-coded.  Head postings store `doc << 1 | in_title`.
//!
//! After the last section comes a trailer: `BDSUM001` | CRC-32 of everything before it (u32) |
//! reserved u32. An index written before it was added ends with its last section.
//!
//! `Index::open` checks the checksum and every offset table in full (O(n)) only when the sidecar
//! `index.bin.ok` does not vouch for this exact file; see [`Index::open`].
mod builder;
mod codec;
mod terms;

pub use builder::Builder;
pub use terms::Terms;

use crate::store::{sibling, write_atomic};
use crate::text::tokens;
use anyhow::{bail, Context, Result};
use codec::{le_bytes, read_str, read_varint, u32_at, u64_at};
use memmap2::Mmap;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

/// Bumped whenever what an index holds changes, so older indexes are rebuilt from their pack.
pub(crate) const MAGIC: &[u8; 8] = b"BDIDX008";
/// Bumped whenever `Index::open`'s full checks change, so older validation markers stop counting.
const CHECKS: u32 = 3;
/// Start of the checksum trailer.
const SUM_MAGIC: &[u8; 8] = b"BDSUM001";
const TRAILER_LEN: usize = 16;
/// Number of sections.
const SECTIONS: usize = 7;
/// Largest doc id a head posting (`doc << 1 | in_title`) can hold.
const MAX_DOCS: u32 = u32::MAX >> 1;
/// Byte offset of the section table in the header.
const SECTION_TABLE: usize = 8 + 4 + 4 + 8;
const HEADER_LEN: usize = SECTION_TABLE + SECTIONS * 16;
/// Smallest doc record: three length-prefixed strings and four varints, one byte each at least.
const MIN_RECORD_LEN: u64 = 7;
/// Smallest shown record: the hash and two length-prefixed strings.
const MIN_SHOWN_LEN: u64 = 8 + 2;

/// Folded form of a title, used for ordering and prefix search.
pub fn fold_key(s: &str) -> String {
    tokens(s).join(" ")
}

#[derive(Debug)]
pub struct DocView<'a> {
    pub title: &'a str,
    pub forms: &'a str,
    pub name: &'a str,
    /// the definition's block in `defs.pack`
    pub off: u64,
    pub len: u64,
    /// the definition within the inflated block
    pub start: u64,
    pub size: u64,
}

/// An entry's precomputed result line (`item::Shown`), borrowed from the index.
#[derive(Debug, PartialEq, Eq)]
pub struct ShownView<'a> {
    pub hash: u64,
    pub subtitle: &'a str,
    pub pron: &'a str,
}

#[derive(Debug)]
pub struct Index {
    mmap: Mmap,
    pub n: usize,
    pack_len: u64,
    pack_id: u32,
    sec: [(usize, usize); SECTIONS],
    /// Device and inode of the mapped file.
    file_id: (u64, u64),
}

/// What the validation marker records for the index file `m`: the format, the checks, and the
/// file's identity and change times. Any write to the file changes its ctime (which no user call
/// can set), and a copy or a rebuild is a new inode, so a match means these very bytes passed.
fn marker_key(m: &std::fs::Metadata) -> String {
    format!(
        "{} checks {CHECKS} dev {} ino {} len {} mtime {}.{} ctime {}.{}\n",
        String::from_utf8_lossy(MAGIC),
        m.dev(),
        m.ino(),
        m.len(),
        m.mtime(),
        m.mtime_nsec(),
        m.ctime(),
        m.ctime_nsec()
    )
}

/// The sidecar that records the last full validation of the index at `path`.
pub fn marker_path(path: &Path) -> std::path::PathBuf {
    sibling(path, "ok")
}

/// True if the index ends with its last section (no checksum, an older bd's) or with a trailer
/// whose checksum is that of everything before it.
fn checksum_ok(index: &[u8], end: usize) -> bool {
    let trailer = &index[end..];
    if trailer.is_empty() {
        return true;
    }
    let mut crc = flate2::Crc::new();
    crc.update(&index[..end]);
    trailer.len() == TRAILER_LEN
        && trailer.starts_with(SUM_MAGIC)
        && trailer[8..12] == crc.sum().to_le_bytes()
}

/// True if the strictly rising offset table `offs` (n + 1 entries) starts at 0, steps by at least
/// `min_step` and ends at `end`.
fn offsets_ok(offs: &[u8], n: usize, min_step: u64, end: usize) -> bool {
    offs.len() == (n + 1) * 8
        && u64_at(offs, n) == end as u64
        && u64_at(offs, 0) == 0
        && !(0..n).any(|i| u64_at(offs, i + 1) < u64_at(offs, i).saturating_add(min_step))
}

impl Index {
    /// Map and check the index at `path`. The header, section bounds and table sizes are checked
    /// every time (O(1)); the O(n) pass over every offset table runs only when the marker
    /// (`index.bin.ok`) does not name this exact file, and a pass that succeeds writes the
    /// marker (best effort), so the checks run once per file, not once per lookup.
    pub fn open(path: impl AsRef<Path>) -> Result<Index> {
        let path = path.as_ref();
        let f = std::fs::File::open(path).with_context(|| format!("opening {}", path.display()))?;
        // SAFETY: bd replaces index files only by rename, never by writing in place, so the
        // mapped file is not truncated or modified while mapped.
        let mmap = unsafe { Mmap::map(&f)? };
        let meta = f.metadata()?;
        let file_id = (meta.dev(), meta.ino());
        if mmap.len() < HEADER_LEN || &mmap[..8] != MAGIC {
            bail!(
                "{} is not a BetterDict index (or is from a newer version)",
                path.display()
            );
        }
        let n = u32_at(&mmap, 2) as usize;
        let mut sec = [(0, 0); SECTIONS];
        for (i, s) in sec.iter_mut().enumerate() {
            let base = SECTION_TABLE + i * 16;
            let off = u64::from_le_bytes(le_bytes(&mmap, base)) as usize;
            let len = u64::from_le_bytes(le_bytes(&mmap, base + 8)) as usize;
            if off.checked_add(len).is_none_or(|e| e > mmap.len()) {
                bail!("{} is truncated", path.display());
            }
            *s = (off, len);
        }
        let pack_len = u64_at(&mmap, 2);
        let pack_id = u32_at(&mmap, 3);
        let ix = Index {
            mmap,
            n,
            pack_len,
            pack_id,
            sec,
            file_id,
        };
        let sized = |i: usize, len: usize| ix.section(i).len() == len;
        if !sized(0, (n + 1) * 8) || u64_at(ix.section(0), n) != ix.section(1).len() as u64 {
            bail!("{} has a corrupt document table", path.display());
        }
        if !sized(2, n * 4) {
            bail!("{} has a corrupt title order", path.display());
        }
        if !sized(5, (n + 1) * 8) || u64_at(ix.section(5), n) != ix.section(6).len() as u64 {
            bail!("{} has a corrupt result line table", path.display());
        }
        let terms = |i: usize| {
            Terms::parse(ix.section(i), n, i == 3)
                .with_context(|| format!("{}: bad term section", path.display()))
        };
        let (head, full) = (terms(3)?, terms(4)?);
        let key = marker_key(&meta);
        let marker = marker_path(path);
        if std::fs::read(&marker).is_ok_and(|k| k == key.as_bytes()) {
            return Ok(ix);
        }
        let end = ix.sec.iter().map(|(o, l)| o + l).max();
        if !checksum_ok(&ix.mmap, end.unwrap_or(HEADER_LEN)) {
            bail!("{} is damaged: its checksum does not match", path.display());
        }
        // offsets start at 0 and rise strictly: every record holds at least its fields
        if !offsets_ok(ix.section(0), n, MIN_RECORD_LEN, ix.section(1).len()) {
            bail!("{} has a corrupt document table", path.display());
        }
        let order = ix.section(2);
        if (0..n).any(|i| u32_at(order, i) as usize >= n) {
            bail!("{} has a corrupt title order", path.display());
        }
        if !offsets_ok(ix.section(5), n, MIN_SHOWN_LEN, ix.section(6).len()) {
            bail!("{} has a corrupt result line table", path.display());
        }
        for t in [head, full] {
            t.validate()
                .with_context(|| format!("{}: bad term section", path.display()))?;
        }
        let _ = write_atomic(&marker, key);
        Ok(ix)
    }

    /// True if `path` still names the file this index was opened from (not a newer one renamed over it).
    pub fn is_file_at(&self, path: &Path) -> bool {
        std::fs::metadata(path).is_ok_and(|m| (m.dev(), m.ino()) == self.file_id)
    }

    /// Byte length of the paired `defs.pack` recorded at build time (`None` if unknown).
    pub fn pack_len(&self) -> Option<u64> {
        (self.pack_len != 0).then_some(self.pack_len)
    }

    /// Generation id of the paired `defs.pack` (`None` if not recorded).
    pub fn pack_id(&self) -> Option<u32> {
        (self.pack_id != 0).then_some(self.pack_id)
    }

    fn section(&self, i: usize) -> &[u8] {
        let (o, l) = self.sec[i];
        &self.mmap[o..o + l]
    }

    pub fn doc(&self, i: u32) -> DocView<'_> {
        let offs = self.section(0);
        let (start, end) = (u64_at(offs, i as usize), u64_at(offs, i as usize + 1));
        // each record is decoded within its own bounds, never running into the next one
        let blob = usize::try_from(start)
            .ok()
            .zip(usize::try_from(end).ok())
            .and_then(|(s, e)| self.section(1).get(s..e))
            .unwrap_or_default();
        let mut pos = 0;
        let title = read_str(blob, &mut pos);
        let forms = read_str(blob, &mut pos);
        let name = read_str(blob, &mut pos);
        let off = read_varint(blob, &mut pos);
        let len = read_varint(blob, &mut pos);
        let start = read_varint(blob, &mut pos);
        let size = read_varint(blob, &mut pos);
        DocView {
            title,
            forms,
            name,
            off,
            len,
            start,
            size,
        }
    }

    /// The precomputed result line of doc `i`, decoded within its own record.
    pub fn shown(&self, i: u32) -> ShownView<'_> {
        let offs = self.section(5);
        let (start, end) = (u64_at(offs, i as usize), u64_at(offs, i as usize + 1));
        let rec = usize::try_from(start)
            .ok()
            .zip(usize::try_from(end).ok())
            .and_then(|(s, e)| self.section(6).get(s..e))
            .unwrap_or_default();
        let mut pos = 8.min(rec.len());
        let subtitle = read_str(rec, &mut pos);
        let pron = read_str(rec, &mut pos);
        ShownView {
            hash: u64::from_le_bytes(le_bytes(rec, 0)),
            subtitle,
            pron,
        }
    }

    /// Doc id at position `i` of the title-sorted order.
    pub fn sorted_doc(&self, i: usize) -> u32 {
        u32_at(self.section(2), i)
    }

    pub fn head(&self) -> Terms<'_> {
        Terms::parse(self.section(3), self.n, true).unwrap_or_else(|_| Terms::empty())
    }

    pub fn full(&self) -> Terms<'_> {
        Terms::parse(self.section(4), self.n, false).unwrap_or_else(|_| Terms::empty())
    }

    /// First position in title order whose folded title is >= `key`.
    pub fn title_lower_bound(&self, key: &str) -> usize {
        self.title_partition(|title| title < key)
    }

    /// Position in title order just past the folded titles that start with `prefix`.
    pub fn title_prefix_end(&self, prefix: &str) -> usize {
        self.title_partition(|title| title < prefix || title.starts_with(prefix))
    }

    /// First position in title order whose folded title is not `before`.
    fn title_partition(&self, before: impl Fn(&str) -> bool) -> usize {
        let (mut lo, mut hi) = (0, self.n);
        while lo < hi {
            let mid = (lo + hi) / 2;
            if before(&fold_key(self.doc(self.sorted_doc(mid)).title)) {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        lo
    }
}

#[cfg(test)]
mod tests;
