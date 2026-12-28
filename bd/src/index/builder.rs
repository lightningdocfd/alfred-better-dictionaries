//! Collects a dictionary's entries and writes them as `index.bin`; the layout is documented in
//! the parent module.
use super::codec::{write_str, write_varint};
use super::{HEADER_LEN, MAGIC, MAX_DOCS, SECTIONS, SUM_MAGIC};
use crate::item::Prepared;
use crate::store::{write_atomic_with, Durability};
use crate::text::{indexable, tokens};
use anyhow::{bail, Context, Result};
use std::collections::{BTreeMap, HashMap};
use std::io::Write;
use std::path::Path;

#[derive(Debug, Default)]
pub struct Builder {
    doc_offsets: Vec<u64>,
    doc_blob: Vec<u8>,
    keys: Vec<String>,
    shown_offsets: Vec<u64>,
    shown_blob: Vec<u8>,
    head: HashMap<String, Vec<u32>>,
    full: HashMap<String, Vec<u32>>,
    pack_len: u64,
    pack_id: u32,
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

    /// Record the generation id of the pack file this index pairs with.
    pub fn set_pack_id(&mut self, id: u32) {
        self.pack_id = id;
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
        write_varint(&mut self.doc_blob, r.start);
        write_varint(&mut self.doc_blob, r.size);
        self.shown_offsets.push(self.shown_blob.len() as u64);
        let sealed = crate::item::seal(p.shown.hash, &p.shown.subtitle, &p.shown.pron);
        self.shown_blob.extend(sealed.to_le_bytes());
        write_str(&mut self.shown_blob, &p.shown.subtitle);
        write_str(&mut self.shown_blob, &p.shown.pron);

        let title_toks = tokens(&r.title);
        self.keys.push(title_toks.join(" "));

        let mut per_doc: BTreeMap<String, bool> = BTreeMap::new();
        for t in tokens(&r.forms) {
            if indexable(&t) {
                per_doc.entry(t).or_insert(false);
            }
        }
        for t in title_toks {
            if indexable(&t) {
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
        let offset_table = |offsets: &[u64], end: usize| {
            let mut t: Vec<u8> = Vec::with_capacity((n + 1) * 8);
            for o in offsets.iter().chain([&(end as u64)]) {
                t.extend(o.to_le_bytes());
            }
            t
        };
        let doc_offsets = offset_table(&self.doc_offsets, self.doc_blob.len());
        let shown_offsets = offset_table(&self.shown_offsets, self.shown_blob.len());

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

        let sections: [&[u8]; SECTIONS] = [
            &doc_offsets,
            &self.doc_blob,
            &sorted,
            &head,
            &full,
            &shown_offsets,
            &self.shown_blob,
        ];
        let mut header = Vec::with_capacity(HEADER_LEN);
        header.extend_from_slice(MAGIC);
        header.extend(n32.to_le_bytes());
        header.extend(self.pack_id.to_le_bytes());
        header.extend(self.pack_len.to_le_bytes());
        let mut off = HEADER_LEN as u64;
        for s in sections {
            header.extend(off.to_le_bytes());
            header.extend((s.len() as u64).to_le_bytes());
            off += s.len() as u64;
        }
        let mut crc = flate2::Crc::new();
        for s in std::iter::once(header.as_slice()).chain(sections) {
            crc.update(s);
        }
        write_atomic_with(path, Durability::Sync, |f| {
            f.write_all(&header)?;
            for s in sections {
                f.write_all(s)?;
            }
            f.write_all(SUM_MAGIC)?;
            f.write_all(&crc.sum().to_le_bytes())?;
            f.write_all(&0u32.to_le_bytes())?;
            Ok(())
        })
    }
}
