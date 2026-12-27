//! Little-endian integers, varints and length-prefixed strings, as `index.bin` stores them.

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

pub(super) fn write_str(out: &mut Vec<u8>, s: &str) {
    write_varint(out, s.len() as u64);
    out.extend_from_slice(s.as_bytes());
}

pub(super) fn read_str<'a>(b: &'a [u8], pos: &mut usize) -> &'a str {
    let n = read_varint(b, pos) as usize;
    let start = (*pos).min(b.len());
    let end = start.saturating_add(n).min(b.len());
    *pos = end;
    b.get(start..end)
        .and_then(|x| std::str::from_utf8(x).ok())
        .unwrap_or("")
}

/// `N` little-endian bytes at byte offset `pos`; zeros when out of range.
pub(super) fn le_bytes<const N: usize>(b: &[u8], pos: usize) -> [u8; N] {
    let mut out = [0u8; N];
    if let Some(s) = pos.checked_add(N).and_then(|e| b.get(pos..e)) {
        out.copy_from_slice(s);
    }
    out
}

pub(super) fn u32_at(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes(le_bytes(b, i.saturating_mul(4)))
}

pub(super) fn u64_at(b: &[u8], i: usize) -> u64 {
    u64::from_le_bytes(le_bytes(b, i.saturating_mul(8)))
}
