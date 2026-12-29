//! Remembering that a dictionary's pack is damaged: only a re-import fixes that, so it is offered
//! one instead of being rebuilt again and again.
use super::format::{gunzip_member, id_matches, split_block, PACK_HEADER_LEN, PACK_MAGIC};
use crate::cache::pack_rev;
use crate::store::{write_atomic, DataDir};
use std::fs::File;
use std::io::Read;
use std::path::PathBuf;

/// Holds the revision of the damaged pack, so it stops counting once another pack takes its place.
fn marker(data: &DataDir, id: &str) -> PathBuf {
    data.dict_dir(id).join("defs.pack.damaged")
}

/// Record that `pack`, an open handle on the dictionary's pack, is damaged (best effort).
pub(super) fn mark(data: &DataDir, id: &str, pack: &File) {
    if let Ok(rev) = pack_rev(pack) {
        let _ = write_atomic(&marker(data, id), rev);
    }
}

/// True if the pack now in place was found damaged.
pub fn is_damaged(data: &DataDir, id: &str) -> bool {
    let Ok(recorded) = std::fs::read_to_string(marker(data, id)) else {
        return false;
    };
    File::open(data.pack(id))
        .and_then(|f| pack_rev(&f).map_err(std::io::Error::other))
        .is_ok_and(|rev| rev == recorded)
}

/// Inflate every block of a version 2 pack and check its generation id, after a definition could
/// not be read from it, and remember the pack if it is damaged. `false` means the pack is sound
/// (so the index is wrong) or cannot be judged: unreadable, or of another format.
pub fn check_damaged(data: &DataDir, id: &str, pack: &File) -> bool {
    let mut buf = vec![];
    let mut reader = pack;
    if std::io::Seek::rewind(&mut reader).is_err() || reader.read_to_end(&mut buf).is_err() {
        return false;
    }
    if buf.len() < PACK_HEADER_LEN || !buf.starts_with(PACK_MAGIC) {
        return false;
    }
    let mut pos = PACK_HEADER_LEN;
    while pos < buf.len() {
        let Ok((block, used)) = gunzip_member(&buf[pos..]) else {
            break;
        };
        if split_block(&block).is_err() {
            break;
        }
        pos += used;
    }
    // blocks that are lost or out of order still inflate, so only the pack's id can tell
    let damaged = pos < buf.len() || pos == PACK_HEADER_LEN || !id_matches(&buf);
    if damaged {
        mark(data, id, pack);
    }
    damaged
}
