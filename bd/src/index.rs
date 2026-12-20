//! On-disk search index (`<dict>/index.bin`), memory-mapped at query time.
//!
//! Layout (version 3; all integers little-endian):
//!   header  : magic[8] | n_docs u32 | reserved u32 | pack_len u64 | 5 x (offset u64, len u64)
//!             (`pack_len` is the byte length of the paired `defs.pack`; 0 = unknown)
//!   section 0: doc offsets   u64 x (n+1)       into section 1
//!   section 1: doc records   varint-prefixed strings + varints
//!   section 2: title order   u32 x n           doc ids sorted by folded title
//!   section 3: head terms    words of titles + inflected forms (every `.infg .inf`)
//!   section 4: full terms    words of the definition text (common words dropped)
//!
//! A term section is: n u32 | term_off u32 x (n+1) | post_off u64 x (n+1) |
//! term bytes | postings. Terms are sorted (byte order), postings are
//! varint delta-coded.  Head postings store `doc << 1 | in_title`.
use crate::item::Prepared;
use crate::store::{write_atomic_with, Durability};
use crate::text::tokens;
use anyhow::{bail, Context, Result};
use memmap2::Mmap;
use std::collections::{BTreeMap, HashMap};
use std::io::Write;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

/// Bumped whenever what an index holds changes, so older indexes are rebuilt from their pack.
const MAGIC: &[u8; 8] = b"BDIDX003";
/// Largest doc id a head posting (`doc << 1 | in_title`) can hold.
const MAX_DOCS: u32 = u32::MAX >> 1;
/// Byte offset of the section table in the header.
const SECTION_TABLE: usize = 8 + 4 + 4 + 8;
const HEADER_LEN: usize = SECTION_TABLE + 5 * 16;
/// Smallest doc record: three length-prefixed strings and two varints, one byte each at least.
const MIN_RECORD_LEN: u64 = 5;

/// Append `v` as a little-endian base-128 varint.
pub fn write_varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

/// Decode one varint written by [`write_varint`] (at most 10 bytes for a `u64`).
pub fn read_varint(b: &[u8], pos: &mut usize) -> u64 {
    let mut v = 0u64;
    let mut shift = 0;
    while *pos < b.len() {
        let c = b[*pos];
        *pos += 1;
        v |= ((c & 0x7f) as u64) << shift;
        if c & 0x80 == 0 || shift >= 63 {
            break;
        }
        shift += 7;
    }
    v
}

fn write_str(out: &mut Vec<u8>, s: &str) {
    write_varint(out, s.len() as u64);
    out.extend_from_slice(s.as_bytes());
}

fn read_str<'a>(b: &'a [u8], pos: &mut usize) -> &'a str {
    let n = read_varint(b, pos) as usize;
    let start = (*pos).min(b.len());
    let end = start.saturating_add(n).min(b.len());
    *pos = end;
    b.get(start..end)
        .and_then(|x| std::str::from_utf8(x).ok())
        .unwrap_or("")
}

/// `N` little-endian bytes at byte offset `pos`; zeros when out of range.
fn le_bytes<const N: usize>(b: &[u8], pos: usize) -> [u8; N] {
    let mut out = [0u8; N];
    if let Some(s) = pos.checked_add(N).and_then(|e| b.get(pos..e)) {
        out.copy_from_slice(s);
    }
    out
}

fn u32_at(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes(le_bytes(b, i.saturating_mul(4)))
}

fn u64_at(b: &[u8], i: usize) -> u64 {
    u64::from_le_bytes(le_bytes(b, i.saturating_mul(8)))
}

/// Folded form of a title, used for ordering and prefix search.
pub fn fold_key(s: &str) -> String {
    tokens(s).join(" ")
}

// ------------------------------------------------------------------ builder

#[derive(Debug, Default)]
pub struct Builder {
    doc_offsets: Vec<u64>,
    doc_blob: Vec<u8>,
    keys: Vec<String>,
    head: HashMap<String, Vec<u32>>,
    full: HashMap<String, Vec<u32>>,
    pack_len: u64,
    overflow: bool,
}

impl Builder {
    pub fn new() -> Self {
        Builder::default()
    }

    /// Record the byte length of the pack file this index pairs with.
    pub fn set_pack_len(&mut self, len: u64) {
        self.pack_len = len;
    }

    /// Number of documents added so far.
    pub fn len(&self) -> usize {
        self.keys.len()
    }

    pub fn add(&mut self, p: &Prepared) {
        let doc = u32::try_from(self.keys.len()).unwrap_or(u32::MAX);
        let r = &p.rec;
        if doc > MAX_DOCS {
            self.overflow = true;
            return;
        }
        self.doc_offsets.push(self.doc_blob.len() as u64);
        for s in [&r.title, &r.forms, &r.name] {
            write_str(&mut self.doc_blob, s);
        }
        write_varint(&mut self.doc_blob, r.off);
        write_varint(&mut self.doc_blob, r.len);

        let title_toks = tokens(&r.title);
        self.keys.push(title_toks.join(" "));

        let mut per_doc: BTreeMap<String, bool> = BTreeMap::new();
        for t in tokens(&r.forms) {
            if t.len() <= 40 {
                per_doc.entry(t).or_insert(false);
            }
        }
        for t in title_toks {
            if t.len() <= 40 {
                per_doc.insert(t, true);
            }
        }
        for (t, in_title) in per_doc {
            self.head
                .entry(t)
                .or_default()
                .push(doc << 1 | in_title as u32);
        }
        for t in &p.full_terms {
            self.full.entry(t.clone()).or_default().push(doc);
        }
    }

    fn term_section(map: HashMap<String, Vec<u32>>, max_df: usize) -> Result<Vec<u8>> {
        let mut terms: Vec<(String, Vec<u32>)> =
            map.into_iter().filter(|(_, v)| v.len() <= max_df).collect();
        terms.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        let n = u32::try_from(terms.len()).context("index: too many terms")?;
        let (mut term_off, mut post_off) = (
            Vec::with_capacity((terms.len() + 1) * 4),
            Vec::with_capacity((terms.len() + 1) * 8),
        );
        let (mut tb, mut pb) = (Vec::new(), Vec::new());
        for (t, p) in &terms {
            term_off.extend(
                u32::try_from(tb.len())
                    .context("index: term bytes too large")?
                    .to_le_bytes(),
            );
            post_off.extend((pb.len() as u64).to_le_bytes());
            tb.extend_from_slice(t.as_bytes());
            let mut prev = 0u64;
            for &v in p {
                write_varint(&mut pb, v as u64 - prev);
                prev = v as u64;
            }
        }
        term_off.extend(
            u32::try_from(tb.len())
                .context("index: term bytes too large")?
                .to_le_bytes(),
        );
        post_off.extend((pb.len() as u64).to_le_bytes());
        let mut out = Vec::with_capacity(4 + term_off.len() + post_off.len() + tb.len() + pb.len());
        out.extend(n.to_le_bytes());
        out.extend(term_off);
        out.extend(post_off);
        out.extend(tb);
        out.extend(pb);
        Ok(out)
    }

    /// Write the index atomically to `path`.
    pub fn finish(self, path: impl AsRef<Path>) -> Result<()> {
        let path = path.as_ref();
        if self.overflow {
            bail!("index: too many documents");
        }
        let n = self.keys.len();
        let n32 = u32::try_from(n).context("index: too many documents")?;
        let mut doc_offsets: Vec<u8> = Vec::with_capacity((n + 1) * 8);
        for o in &self.doc_offsets {
            doc_offsets.extend(o.to_le_bytes());
        }
        doc_offsets.extend((self.doc_blob.len() as u64).to_le_bytes());

        let mut order: Vec<u32> = (0..n32).collect();
        order.sort_unstable_by(|&a, &b| {
            self.keys[a as usize]
                .cmp(&self.keys[b as usize])
                .then(a.cmp(&b))
        });
        let mut sorted = Vec::with_capacity(n * 4);
        for d in order {
            sorted.extend(d.to_le_bytes());
        }

        // Words in a large share of all definitions ("the", "of", ...) carry no
        // ranking signal and have the biggest posting lists: leave them out.
        let max_df = if n >= 2000 { n / 8 } else { usize::MAX };
        let head = Self::term_section(self.head, usize::MAX)?;
        let full = Self::term_section(self.full, max_df)?;

        let sections: [&[u8]; 5] = [&doc_offsets, &self.doc_blob, &sorted, &head, &full];
        let mut header = Vec::with_capacity(HEADER_LEN);
        header.extend_from_slice(MAGIC);
        header.extend(n32.to_le_bytes());
        header.extend(0u32.to_le_bytes());
        header.extend(self.pack_len.to_le_bytes());
        let mut off = HEADER_LEN as u64;
        for s in sections {
            header.extend(off.to_le_bytes());
            header.extend((s.len() as u64).to_le_bytes());
            off += s.len() as u64;
        }
        write_atomic_with(path, Durability::Sync, |f| {
            f.write_all(&header)?;
            for s in sections {
                f.write_all(s)?;
            }
            Ok(())
        })
    }
}

// ------------------------------------------------------------------- reader

#[derive(Debug)]
pub struct Terms<'a> {
    pub n: usize,
    /// Number of documents; postings naming a doc at or past this end decoding.
    docs: usize,
    /// Postings are `doc << 1 | in_title`.
    head: bool,
    term_off: &'a [u8],
    post_off: &'a [u8],
    tb: &'a [u8],
    pb: &'a [u8],
}

impl<'a> Terms<'a> {
    fn parse(sec: &'a [u8], docs: usize, head: bool) -> Result<Terms<'a>> {
        if sec.len() < 4 {
            bail!("index: truncated term section");
        }
        let n = u32_at(sec, 0) as usize;
        let to = 4;
        let po = to + (n + 1) * 4;
        let tbs = po + (n + 1) * 8;
        if sec.len() < tbs {
            bail!("index: truncated term section");
        }
        let term_off = &sec[to..po];
        let tb_len = u32_at(term_off, n) as usize;
        let pbs = tbs + tb_len;
        if sec.len() < pbs {
            bail!("index: truncated term section");
        }
        Ok(Terms {
            n,
            docs,
            head,
            term_off,
            post_off: &sec[po..tbs],
            tb: &sec[tbs..pbs],
            pb: &sec[pbs..],
        })
    }

    /// A section with no terms (stands in only for a section `Index::open` already validated).
    fn empty() -> Terms<'static> {
        Terms {
            n: 0,
            docs: 0,
            head: false,
            term_off: &[],
            post_off: &[],
            tb: &[],
            pb: &[],
        }
    }

    /// Check that every offset table is monotonic and inside the term and posting bytes.
    fn validate(&self) -> Result<()> {
        let (mut prev_t, mut prev_p) = (0u32, 0u64);
        for i in 0..=self.n {
            let (t, p) = (u32_at(self.term_off, i), u64_at(self.post_off, i));
            if t < prev_t || t as usize > self.tb.len() || p < prev_p || p as usize > self.pb.len()
            {
                bail!("index: corrupt term offsets");
            }
            prev_t = t;
            prev_p = p;
        }
        Ok(())
    }

    pub fn term(&self, i: usize) -> &'a [u8] {
        &self.tb[u32_at(self.term_off, i) as usize..u32_at(self.term_off, i + 1) as usize]
    }

    fn post(&self, i: usize) -> &'a [u8] {
        &self.pb[u64_at(self.post_off, i) as usize..u64_at(self.post_off, i + 1) as usize]
    }

    pub fn lower_bound(&self, key: &[u8]) -> usize {
        let (mut lo, mut hi) = (0, self.n);
        while lo < hi {
            let mid = (lo + hi) / 2;
            if self.term(mid) < key {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        lo
    }

    /// Index range of every term starting with `p` (the exact term, if any, first).
    pub fn prefix_range(&self, p: &[u8]) -> (usize, usize) {
        let lo = self.lower_bound(p);
        let (mut a, mut b) = (lo, self.n);
        while a < b {
            let mid = (a + b) / 2;
            if self.term(mid).starts_with(p) {
                a = mid + 1;
            } else {
                b = mid;
            }
        }
        (lo, a)
    }

    pub fn exact(&self, t: &[u8]) -> Option<usize> {
        let i = self.lower_bound(t);
        (i < self.n && self.term(i) == t).then_some(i)
    }

    /// Posting values (raw, delta-decoded). Head postings are `doc << 1 | in_title`.
    pub fn postings(&self, i: usize) -> Vec<u32> {
        let b = self.post(i);
        let (mut pos, mut v) = (0, 0u64);
        let mut out = Vec::with_capacity(b.len() / 2 + 1);
        while pos < b.len() {
            let Some(next) = v.checked_add(read_varint(b, &mut pos)) else {
                break;
            };
            v = next;
            let Ok(raw) = u32::try_from(v) else { break };
            if (self.head && (raw >> 1) as usize >= self.docs)
                || (!self.head && raw as usize >= self.docs)
            {
                break;
            }
            out.push(raw);
        }
        out
    }
}

#[derive(Debug)]
pub struct DocView<'a> {
    pub title: &'a str,
    pub forms: &'a str,
    pub name: &'a str,
    pub off: u64,
    pub len: u64,
}

#[derive(Debug)]
pub struct Index {
    mmap: Mmap,
    pub n: usize,
    pack_len: u64,
    sec: [(usize, usize); 5],
    /// Device and inode of the mapped file.
    file_id: (u64, u64),
}

impl Index {
    pub fn open(path: impl AsRef<Path>) -> Result<Index> {
        let path = path.as_ref();
        let f = std::fs::File::open(path).with_context(|| format!("opening {}", path.display()))?;
        // SAFETY: bd replaces index files only by rename, never by writing in place, so the
        // mapped file is not truncated or modified while mapped.
        let mmap = unsafe { Mmap::map(&f)? };
        let file_id = f.metadata().map(|m| (m.dev(), m.ino()))?;
        if mmap.len() < HEADER_LEN || &mmap[..8] != MAGIC {
            bail!(
                "{} is not a BetterDict index (or is from a newer version)",
                path.display()
            );
        }
        let n = u32_at(&mmap, 2) as usize;
        let mut sec = [(0, 0); 5];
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
        let ix = Index {
            mmap,
            n,
            pack_len,
            sec,
            file_id,
        };
        let (offs, blob) = (ix.section(0), ix.section(1));
        if offs.len() != (n + 1) * 8 || u64_at(offs, n) != blob.len() as u64 {
            bail!("{} has a corrupt document table", path.display());
        }
        // offsets start at 0 and rise strictly: every record holds at least its five fields
        if u64_at(offs, 0) != 0
            || (0..n).any(|i| u64_at(offs, i + 1) < u64_at(offs, i).saturating_add(MIN_RECORD_LEN))
        {
            bail!("{} has a corrupt document table", path.display());
        }
        let order = ix.section(2);
        if order.len() != n * 4 || (0..n).any(|i| u32_at(order, i) as usize >= n) {
            bail!("{} has a corrupt title order", path.display());
        }
        for i in [3, 4] {
            Terms::parse(ix.section(i), n, i == 3)
                .and_then(|t| t.validate())
                .with_context(|| format!("{}: bad term section", path.display()))?;
        }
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
        DocView {
            title,
            forms,
            name,
            off,
            len,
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
        let (mut lo, mut hi) = (0, self.n);
        while lo < hi {
            let mid = (lo + hi) / 2;
            if fold_key(self.doc(self.sorted_doc(mid)).title).as_str() < key {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        lo
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::item::{DocRec, Prepared};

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
                },
                full_terms: vec![format!("def{i}")],
            });
        }
        b.finish(path).unwrap();
    }

    /// Build a small index, let `patch` edit its bytes, and return what `Index::open` says.
    fn open_patched(name: &str, patch: impl Fn(&mut Vec<u8>)) -> Result<Index> {
        let path = tmp(name);
        build(50, &path);
        let mut bytes = std::fs::read(&path).unwrap();
        patch(&mut bytes);
        std::fs::write(&path, &bytes).unwrap();
        let r = Index::open(&path);
        let _ = std::fs::remove_file(&path);
        r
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
        let ix = open_patched("good", |_| {}).unwrap();
        assert_eq!(ix.n, 50);
        assert_eq!(ix.head().n, 50);
        assert!(ix.full().exact(b"def7").is_some());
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

    #[test]
    fn postings_never_wrap_or_name_missing_docs() {
        let mut big = Vec::new();
        write_varint(&mut big, (1u64 << 32) + 100);
        let sec = one_term_section(&big);
        let t = Terms::parse(&sec, 50, false).unwrap();
        assert!(t.postings(0).is_empty());
        // two huge deltas overflow u64 when summed
        let mut two = Vec::new();
        write_varint(&mut two, 3);
        write_varint(&mut two, u64::MAX);
        write_varint(&mut two, u64::MAX);
        let sec = one_term_section(&two);
        let t = Terms::parse(&sec, 50, false).unwrap();
        assert_eq!(t.postings(0), vec![3]);
        // head postings are doc << 1 | in_title
        let mut head = Vec::new();
        write_varint(&mut head, 2 * 49 + 1);
        write_varint(&mut head, 2);
        let sec = one_term_section(&head);
        let t = Terms::parse(&sec, 50, true).unwrap();
        assert_eq!(t.postings(0), vec![99]);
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
        let _ = std::fs::remove_file(&path);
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
        let _ = std::fs::remove_file(&path);
    }
}
