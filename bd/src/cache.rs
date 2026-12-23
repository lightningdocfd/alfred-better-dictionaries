//! The rendered-page cache: definitions are read from the pack and written once as the real
//! `.html` files Alfred (quicklook, the extra pane, "open") needs.
use crate::index::DocView;
use crate::pack::{read_from_pack, title_of};
use crate::sanitize;
use crate::store::{modified_within, write_atomic_with, DataDir, Durability};
use anyhow::{bail, Context, Result};
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

const PAGE_HEAD: &[u8] = b"<!DOCTYPE html><html lang=\"en\"><head><meta http-equiv=\"Content-Type\" content=\"text/html; charset=utf-8\"/><meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; img-src data:; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'\"/></head><body>";
const PAGE_TAIL: &[u8] = b"</body></html>";

/// Cached pages unused this long are dropped.
const MAX_AGE: Duration = Duration::from_secs(2 * 86400);

/// Beyond this total, the pages unused longest are dropped first.
const MAX_BYTES: u64 = 50 << 20;

/// The pruning pass runs at most this often.
const PRUNE_EVERY_SECS: u64 = 3600;

/// Where the page of entry `name` of dictionary `id` is cached for the pack revision `rev`.
pub fn page_path(data: &DataDir, id: &str, rev: &str, name: &str) -> PathBuf {
    data.cache_of(id).join(rev).join(name)
}

/// The revision of the open pack (inode, length, mtime): a re-import publishes a new file, so
/// pages of different revisions never share a path, and a late lookup still reading the old pack
/// cannot overwrite a page a newer lookup has shown. The open handle keeps the inode from reuse.
pub fn pack_rev(pack: &File) -> Result<String> {
    use std::os::unix::fs::MetadataExt;
    let m = pack.metadata().context("defs.pack")?;
    Ok(format!(
        "{:x}-{:x}-{}.{}",
        m.ino(),
        m.len(),
        m.mtime(),
        m.mtime_nsec()
    ))
}

/// The definition's HTML, from its block in the open pack.
pub fn read_definition(pack: &File, d: &DocView<'_>) -> Result<Vec<u8>> {
    let html = read_from_pack(pack, d.off, d.len, d.start, d.size)?;
    if !names_title(&html, d.title) {
        bail!("defs.pack does not match the index (rebuilt during this lookup?)");
    }
    Ok(html)
}

/// True if the definition's title, as import reads it, is `title` (its own entry, not another's).
fn names_title(html: &[u8], title: &str) -> bool {
    title_of(&String::from_utf8_lossy(html)).is_some_and(|t| t == title)
}

/// True if `page` is exactly the page with `body`.
fn page_matches(page: &[u8], body: &[u8]) -> bool {
    page.len() == PAGE_HEAD.len() + body.len() + PAGE_TAIL.len()
        && page.starts_with(PAGE_HEAD)
        && page.ends_with(PAGE_TAIL)
        && &page[PAGE_HEAD.len()..page.len() - PAGE_TAIL.len()] == body
}

/// True if the cached page at `path` holds exactly the page with `body`; the size is checked first
/// so a page of another size is never read, and again on the bytes read, since another lookup
/// may have replaced the file in between.
fn is_page_of(path: &Path, body: &[u8]) -> bool {
    let size = (PAGE_HEAD.len() + body.len() + PAGE_TAIL.len()) as u64;
    std::fs::metadata(path).is_ok_and(|m| m.len() == size)
        && std::fs::read(path).is_ok_and(|page| page_matches(&page, body))
}

/// Write the page for `html` once, under the pack revision `rev`, and return its path; a page
/// with the same content is reused and its mtime refreshed, anything else is rewritten.
pub fn materialize(
    data: &DataDir,
    id: &str,
    rev: &str,
    d: &DocView<'_>,
    html: &[u8],
) -> Result<PathBuf> {
    // a damaged index must not name a page outside the dictionary's cache folder
    let mut parts = Path::new(d.name).components();
    if !matches!(
        (parts.next(), parts.next()),
        (Some(std::path::Component::Normal(_)), None)
    ) {
        bail!("the index names an invalid page file '{}'", d.name);
    }
    let path = page_path(data, id, rev, d.name);
    let body = sanitize::sanitize(html);
    if is_page_of(&path, body.as_bytes()) {
        // a use counts as a touch, so pruning drops only entries unused for a week
        if let Ok(f) = std::fs::File::options().write(true).open(&path) {
            let _ = f.set_modified(SystemTime::now());
        }
        return Ok(path);
    }
    let dir = data.cache_of(id).join(rev);
    let write = || {
        std::fs::create_dir_all(&dir)?;
        write_atomic_with(&path, Durability::Buffered, |o| {
            o.write_all(PAGE_HEAD)?;
            o.write_all(body.as_bytes())?;
            o.write_all(PAGE_TAIL)?;
            Ok(())
        })
    };
    // a prune may remove the empty revision folder between its creation and the write
    write().or_else(|_| write())?;
    Ok(path)
}

/// `bd text-view <page.html>`: the plain text of a cached definition page.
pub fn text_view(data: &DataDir, page: &Path) -> Result<String> {
    let (Ok(cache), Ok(page)) = (data.cache().canonicalize(), page.canonicalize()) else {
        return Ok("This definition is no longer cached: run the lookup again.".into());
    };
    if !page.starts_with(&cache) || page.extension().is_none_or(|e| e != "html") {
        bail!("{} is not a cached definition", page.display());
    }
    Ok(crate::item::plain_text(&String::from_utf8_lossy(
        &std::fs::read(&page)?,
    )))
}

/// Drop cached HTML unused for [`MAX_AGE`] (regenerated on demand), then the longest unused
/// beyond [`MAX_BYTES`], and folders (such as those of replaced pack revisions) left empty that
/// long. A marker file keeps the directory walk to at most once per [`PRUNE_EVERY_SECS`].
pub fn prune(data: &DataDir) {
    let marker = data.cache().join(".pruned");
    if modified_within(&marker, PRUNE_EVERY_SECS) || !data.cache().is_dir() {
        return;
    }
    let walk = walkdir::WalkDir::new(data.cache())
        .min_depth(1)
        .contents_first(true);
    let mut kept = vec![];
    for e in walk.into_iter().flatten() {
        if e.file_name() == ".pruned" {
            continue;
        }
        let Ok(meta) = e.metadata() else { continue };
        let Ok(used) = meta.modified() else { continue };
        let expired = used.elapsed().unwrap_or_default() > MAX_AGE;
        if e.file_type().is_dir() {
            // fails, and so keeps the folder, unless it is empty
            if expired {
                let _ = std::fs::remove_dir(e.path());
            }
        } else if e.file_type().is_file() {
            if expired {
                let _ = std::fs::remove_file(e.path());
            } else {
                // whole 4 KB blocks, as the disk holds them
                kept.push((used, meta.len().next_multiple_of(4096), e.into_path()));
            }
        }
    }
    trim(kept, MAX_BYTES);
    let _ = std::fs::write(&marker, "");
}

/// Remove the oldest of `pages` (time, size, path) until the rest total at most `limit`.
fn trim(mut pages: Vec<(SystemTime, u64, PathBuf)>, limit: u64) {
    pages.sort_unstable_by(|a, b| b.cmp(a));
    let mut total = 0;
    for (_, size, path) in pages {
        total += size;
        if total > limit {
            let _ = std::fs::remove_file(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp() -> DataDir {
        DataDir::create(std::env::temp_dir().join(format!("bd-cache-{}", uuid::Uuid::new_v4())))
            .unwrap()
    }

    fn set_age(path: &Path, days: u64) {
        let old = SystemTime::now() - Duration::from_secs(days * 86400);
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(old)
            .unwrap();
    }

    #[test]
    fn a_page_of_another_length_never_matches_and_never_panics() {
        let page = [PAGE_HEAD, b"body", PAGE_TAIL].concat();
        assert!(page_matches(&page, b"body"));
        assert!(!page_matches(&page, b"bodx"));
        // a shorter or longer file than expected (replaced between the size check and the read)
        assert!(!page_matches(&page[..PAGE_HEAD.len() + 2], b"body"));
        assert!(!page_matches(b"", b"body"));
        assert!(!page_matches(&page, b"bo"));
    }

    #[test]
    fn a_hostile_definition_is_written_as_an_inert_page_and_old_pages_are_rewritten() {
        let data = tmp();
        let ix = one_entry_index(&data);
        let html = br#"<d:entry d:title="w"><script>x()</script><meta http-equiv="refresh" content="0;url=https://evil"><span class="df">fruit</span></d:entry>"#;
        let path = page_path(&data, "d", "r1", "n0.html");
        // the page an older bd left: the source verbatim
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let old: &[u8] = b"<!DOCTYPE html><html lang=\"en\"><head><meta http-equiv=\"Content-Type\" content=\"text/html; charset=utf-8\"/></head><body>";
        std::fs::write(&path, [old, html, PAGE_TAIL].concat()).unwrap();
        materialize(&data, "d", "r1", &ix.doc(0), html).unwrap();
        let page = std::fs::read_to_string(&path).unwrap();
        assert!(!page.contains("<script") && !page.contains("refresh"));
        assert!(page.contains("http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; img-src data:; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'"));
        assert!(page.contains("d:title=\"w\"") && page.contains("fruit"));
        assert_eq!(crate::item::plain_text(&page), "fruit\n");
        assert!(is_page_of(&path, sanitize::sanitize(html).as_bytes()));
        std::fs::remove_dir_all(data.path()).unwrap();
    }

    #[test]
    fn names_title_matches_only_the_entrys_own_title() {
        assert!(names_title(br#"<d:entry d:title="word">x"#, "word"));
        assert!(!names_title(br#"<d:entry d:title="other">x"#, "word"));
        assert!(!names_title(b"", "word"));
        // wherever import accepts the title, so does a lookup
        let far = format!(r#"<d:entry a="{}" d:title="word">x"#, "y".repeat(5000));
        assert!(names_title(far.as_bytes(), "word"));
    }

    #[test]
    fn prune_drops_old_pages_once_a_day_and_keeps_fresh_ones() {
        let data = tmp();
        std::fs::create_dir_all(data.cache_of("d").join("r1")).unwrap();
        let (old, fresh) = (
            page_path(&data, "d", "r1", "old.html"),
            page_path(&data, "d", "r1", "new.html"),
        );
        std::fs::write(&old, "x").unwrap();
        std::fs::write(&fresh, "x").unwrap();
        set_age(&old, 3);
        prune(&data);
        assert!(!old.exists() && fresh.exists());
        // a second pass within the hour does not walk again
        std::fs::write(&old, "x").unwrap();
        set_age(&old, 10);
        prune(&data);
        assert!(old.exists());
        std::fs::remove_dir_all(data.path()).unwrap();
    }

    #[test]
    fn prune_keeps_the_cache_within_its_size_dropping_the_longest_unused() {
        let data = tmp();
        std::fs::create_dir_all(data.cache_of("d")).unwrap();
        let page = |n: u64| data.cache_of("d").join(format!("{n}.html"));
        for n in 0..3 {
            let f = File::create(page(n)).unwrap();
            f.set_len(20 << 20).unwrap();
            f.set_modified(SystemTime::now() - Duration::from_secs(n * 60))
                .unwrap();
        }
        prune(&data);
        assert!(page(0).exists() && page(1).exists() && !page(2).exists());
        std::fs::remove_dir_all(data.path()).unwrap();
    }

    #[test]
    fn prune_drops_folders_left_empty_for_two_days_only() {
        let data = tmp();
        let (gone, fresh, full) = (
            data.cache_of("d").join("old-rev"),
            data.cache_of("d").join("new-rev"),
            data.cache_of("d").join("used-rev"),
        );
        for dir in [&gone, &fresh, &full] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(full.join("p.html"), "x").unwrap();
        for dir in [&gone, &full] {
            let old = SystemTime::now() - Duration::from_secs(3 * 86400);
            std::fs::File::open(dir).unwrap().set_modified(old).unwrap();
        }
        prune(&data);
        assert!(!gone.exists());
        assert!(fresh.is_dir() && full.join("p.html").exists());
        std::fs::remove_dir_all(data.path()).unwrap();
    }

    #[test]
    fn a_late_lookup_of_the_old_pack_never_overwrites_the_new_page() {
        let data = tmp();
        let ix = one_entry_index(&data);
        let (old_pack, new_pack) = (data.file("old.pack"), data.file("new.pack"));
        std::fs::write(&old_pack, "old").unwrap();
        std::fs::write(&new_pack, "new").unwrap();
        let rev = |p: &Path| pack_rev(&File::open(p).unwrap()).unwrap();
        let (old_rev, new_rev) = (rev(&old_pack), rev(&new_pack));
        assert_ne!(old_rev, new_rev);
        let shown = materialize(&data, "d", &new_rev, &ix.doc(0), b"new").unwrap();
        let late = materialize(&data, "d", &old_rev, &ix.doc(0), b"old").unwrap();
        assert_ne!(shown, late);
        assert!(std::fs::read_to_string(&shown).unwrap().contains("new"));
        std::fs::remove_dir_all(data.path()).unwrap();
    }

    /// An index in `data` holding one entry, `w`, whose page is `n0.html`.
    fn one_entry_index(data: &DataDir) -> crate::index::Index {
        let ix_path = data.file("index.bin");
        let mut b = crate::index::Builder::new();
        b.add(&crate::item::Prepared {
            rec: crate::item::DocRec {
                title: "w".into(),
                name: "n0.html".into(),
                ..Default::default()
            },
            full_terms: vec![],
            shown: Default::default(),
        });
        b.finish(&ix_path).unwrap();
        crate::index::Index::open(&ix_path).unwrap()
    }

    #[test]
    fn a_same_size_page_with_other_content_is_rewritten() {
        let data = tmp();
        let ix = one_entry_index(&data);
        let path = materialize(&data, "d", "r1", &ix.doc(0), b"red").unwrap();
        materialize(&data, "d", "r1", &ix.doc(0), b"new").unwrap();
        assert!(std::fs::read_to_string(&path).unwrap().contains("new"));
        std::fs::remove_dir_all(data.path()).unwrap();
    }

    #[test]
    fn a_page_name_from_a_damaged_index_cannot_leave_the_cache_folder() {
        let data = tmp();
        std::fs::write(data.file("imported.json"), "keep").unwrap();
        for name in ["../../imported.json", "/tmp/x.html", "", "..", "a/b.html"] {
            let d = DocView {
                title: "w",
                forms: "",
                name,
                off: 0,
                len: 0,
                start: 0,
                size: 0,
            };
            assert!(materialize(&data, "d", "r1", &d, b"x").is_err(), "{name}");
        }
        assert_eq!(
            std::fs::read_to_string(data.file("imported.json")).unwrap(),
            "keep"
        );
        std::fs::remove_dir_all(data.path()).unwrap();
    }

    #[test]
    fn text_view_with_no_cache_folder_says_so_instead_of_failing() {
        let data = tmp();
        let msg = text_view(&data, &data.file("whatever.html")).unwrap();
        assert!(msg.contains("run the lookup again"));
        std::fs::remove_dir_all(data.path()).unwrap();
    }
}
