//! One term section of an index: its sorted terms and their postings.
use super::codec::{read_varint, u32_at, u64_at};
use anyhow::{bail, Result};

#[derive(Debug)]
pub struct Terms<'a> {
    pub n: usize,
    /// Number of documents; a posting naming a doc at or past this is damage.
    docs: usize,
    /// Postings are `doc << 1 | in_title`.
    head: bool,
    term_off: &'a [u8],
    post_off: &'a [u8],
    tb: &'a [u8],
    pb: &'a [u8],
}

impl<'a> Terms<'a> {
    pub(super) fn parse(sec: &'a [u8], docs: usize, head: bool) -> Result<Terms<'a>> {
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
    pub(super) fn empty() -> Terms<'static> {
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
    pub(super) fn validate(&self) -> Result<()> {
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
    ///
    /// Panics on a value naming no document: the index is damaged, and lookup, which catches
    /// the panic, deletes and rebuilds it rather than showing a list cut short.
    pub fn postings(&self, i: usize) -> Vec<u32> {
        let b = self.post(i);
        let (mut pos, mut v) = (0, 0u64);
        let mut out = Vec::with_capacity(b.len() / 2 + 1);
        while pos < b.len() {
            v = v.saturating_add(read_varint(b, &mut pos));
            let doc = if self.head { v >> 1 } else { v };
            assert!(
                v <= u64::from(u32::MAX) && doc < self.docs as u64,
                "index: a posting names no document"
            );
            out.push(v as u32);
        }
        out
    }
}
