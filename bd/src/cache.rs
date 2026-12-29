//! The rendered-page cache stores HTML for the preview, Quick Look and opening in a browser.
use crate::index::DocView;
use crate::pack::{read_from_pack, title_of};
use crate::sanitize;
use crate::store::{
    lock_exclusive, lock_shared, modified_within, try_lock_exclusive, write_atomic_with, DataDir,
    Durability,
};
use anyhow::{bail, Context, Result};
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

const PAGE_START: &[u8] = b"<!DOCTYPE html><html lang=\"en\"><head><meta http-equiv=\"Content-Type\" content=\"text/html; charset=utf-8\"/><meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; img-src data:; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'\"/>";
const BODY_START: &[u8] = b"</head><body>";
const PAGE_TAIL: &[u8] = b"</body></html>";

/// Cached pages unused this long are dropped.
const MAX_AGE: Duration = Duration::from_secs(2 * 86400);

/// Beyond this total, the pages unused longest are dropped first.
const MAX_BYTES: u64 = 50 << 20;

const MIN_AGE: Duration = Duration::from_secs(60);

const CACHE_LOCK: &str = "cache.lock";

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

/// Read the stylesheet once and escape raw-text end tags before embedding it.
fn page_head(wf_dir: &Path) -> Vec<u8> {
    let mut head = PAGE_START.to_vec();
    if let Ok(css) = std::fs::read_to_string(wf_dir.join("dict-entry.css")) {
        head.extend_from_slice(b"<style>");
        let mut start = 0;
        for (at, _) in css.match_indices('<') {
            if css
                .as_bytes()
                .get(at..at + 7)
                .is_some_and(|tag| tag.eq_ignore_ascii_case(b"</style"))
            {
                head.extend_from_slice(&css.as_bytes()[start..at]);
                head.extend_from_slice(br"\3c ");
                start = at + 1;
            }
        }
        head.extend_from_slice(&css.as_bytes()[start..]);
        head.extend_from_slice(b"</style>");
    }
    head.extend_from_slice(BODY_START);
    head
}

fn page_matches(page: &[u8], head: &[u8], body: &[u8]) -> bool {
    page.len() == head.len() + body.len() + PAGE_TAIL.len()
        && page.starts_with(head)
        && page.ends_with(PAGE_TAIL)
        && &page[head.len()..page.len() - PAGE_TAIL.len()] == body
}

/// Reuse exact matches and refresh their mtime for pruning.
fn save_page(data: &DataDir, path: &Path, head: &[u8], body: &[u8]) -> Result<()> {
    let _pruning = lock_shared(&data.file(CACHE_LOCK))?;
    let size = (head.len() + body.len() + PAGE_TAIL.len()) as u64;
    if std::fs::metadata(path).is_ok_and(|m| m.len() == size)
        && std::fs::read(path).is_ok_and(|page| page_matches(&page, head, body))
        && File::options()
            .write(true)
            .open(path)
            .and_then(|f| f.set_modified(SystemTime::now()))
            .is_ok()
    {
        return Ok(());
    }
    let dir = path
        .parent()
        .context("the cached page has no parent folder")?;
    std::fs::create_dir_all(dir)?;
    write_atomic_with(path, Durability::Buffered, |o| {
        o.write_all(head)?;
        o.write_all(body)?;
        o.write_all(PAGE_TAIL)?;
        Ok(())
    })
}

/// The cached pages and shared HTML head for one lookup.
#[derive(Debug)]
pub struct PageCache<'a> {
    data: &'a DataDir,
    head: Vec<u8>,
}

impl<'a> PageCache<'a> {
    pub fn new(data: &'a DataDir, wf_dir: &Path) -> Self {
        Self {
            data,
            head: page_head(wf_dir),
        }
    }

    /// Write the sanitized definition under the open pack's revision.
    pub fn materialize(
        &self,
        id: &str,
        rev: &str,
        d: &DocView<'_>,
        html: &[u8],
    ) -> Result<PathBuf> {
        // A damaged index cannot name a page outside the dictionary's cache folder.
        let mut parts = Path::new(d.name).components();
        if !matches!(
            (parts.next(), parts.next()),
            (Some(std::path::Component::Normal(_)), None)
        ) {
            bail!("the index names an invalid page file '{}'", d.name);
        }
        let path = page_path(self.data, id, rev, d.name);
        let body = sanitize::sanitize(html);
        save_page(self.data, &path, &self.head, body.as_bytes())?;
        Ok(path)
    }
}

/// A blank preview for rows without a definition.
pub fn blank_page(data: &DataDir) -> Result<PathBuf> {
    let path = data.cache().join("blank.html");
    let head = [
        PAGE_START,
        br#"<meta name="color-scheme" content="light dark">"#,
        BODY_START,
    ]
    .concat();
    save_page(data, &path, &head, b"")?;
    Ok(path)
}

/// Hold off page writes and pruning while the cache is removed.
pub fn lock_for_removal(data: &DataDir) -> Result<File> {
    lock_exclusive(&data.file(CACHE_LOCK))
}

/// True if there is a cache and no pass has pruned it lately.
pub fn prune_due(data: &DataDir) -> bool {
    let marker = data.cache().join(".pruned");
    !modified_within(&marker, PRUNE_EVERY_SECS) && data.cache().is_dir()
}

/// Drop expired pages and empty folders, then trim older pages toward the size limit.
pub fn prune(data: &DataDir) {
    if !prune_due(data) {
        return;
    }
    let marker = data.cache().join(".pruned");
    let Ok(Some(_pruning)) = try_lock_exclusive(&data.file(CACHE_LOCK)) else {
        return;
    };
    if modified_within(&marker, PRUNE_EVERY_SECS) {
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

/// Trim the oldest pages toward the size limit while keeping recently used pages.
fn trim(mut pages: Vec<(SystemTime, u64, PathBuf)>, limit: u64) {
    pages.sort_unstable_by(|a, b| b.cmp(a));
    let mut total = 0;
    for (used, size, path) in pages {
        total += size;
        if total > limit && used.elapsed().unwrap_or_default() >= MIN_AGE {
            let _ = std::fs::remove_file(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::lock_tests::watch;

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
        let head = [PAGE_START, BODY_START].concat();
        let page = [head.as_slice(), b"body", PAGE_TAIL].concat();
        assert!(page_matches(&page, &head, b"body"));
        assert!(!page_matches(&page, &head, b"bodx"));
        // a shorter or longer file than expected (replaced between the size check and the read)
        assert!(!page_matches(&page[..head.len() + 2], &head, b"body"));
        assert!(!page_matches(b"", &head, b"body"));
        assert!(!page_matches(&page, &head, b"bo"));
    }

    #[test]
    fn an_old_blank_page_is_rewritten_with_the_color_scheme() {
        let data = tmp();
        let path = data.cache().join("blank.html");
        std::fs::create_dir_all(data.cache()).unwrap();
        std::fs::write(&path, [PAGE_START, BODY_START, PAGE_TAIL].concat()).unwrap();

        assert_eq!(blank_page(&data).unwrap(), path);
        let page = std::fs::read_to_string(path).unwrap();
        assert!(page.contains(r#"<meta name="color-scheme" content="light dark"></head>"#));
        assert!(page.ends_with("<body></body></html>"));
        std::fs::remove_dir_all(data.path()).unwrap();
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
        PageCache::new(&data, data.path())
            .materialize("d", "r1", &ix.doc(0), html)
            .unwrap();
        let page = std::fs::read_to_string(&path).unwrap();
        assert!(!page.contains("<script") && !page.contains("refresh"));
        assert!(page.contains("http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; img-src data:; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'"));
        assert!(page.contains("d:title=\"w\""));
        let doc = scraper::Html::parse_document(&page);
        assert_eq!(doc.root_element().text().collect::<String>(), "fruit");
        assert!(page_matches(
            page.as_bytes(),
            &page_head(data.path()),
            sanitize::sanitize(html).as_bytes()
        ));
        std::fs::remove_dir_all(data.path()).unwrap();
    }

    #[test]
    fn css_edits_replace_the_cached_head_and_cannot_close_style() {
        let data = tmp();
        let ix = one_entry_index(&data);
        let css = data.file("dict-entry.css");
        let render = || {
            PageCache::new(&data, data.path())
                .materialize("d", "r1", &ix.doc(0), b"fruit")
                .unwrap()
        };

        let path = render();
        assert!(!std::fs::read_to_string(&path).unwrap().contains("<style>"));
        std::fs::write(&css, "body { color: red; }").unwrap();
        assert_eq!(render(), path);
        let red = std::fs::read_to_string(&path).unwrap();
        assert!(red.contains("<style>body { color: red; }</style></head>"));

        std::fs::write(&css, "body { color: tan; }").unwrap();
        assert_eq!(render(), path);
        let tan = std::fs::read_to_string(&path).unwrap();
        assert_eq!(tan.len(), red.len());
        assert!(tan.contains("<style>body { color: tan; }</style></head>"));

        std::fs::write(&css, "body { color: tan; } /* </sTyLe><p>escaped */").unwrap();
        assert_eq!(render(), path);
        let tan = std::fs::read_to_string(&path).unwrap();
        assert!(tan.contains("<style>body { color: tan; }"));
        assert_eq!(tan.to_ascii_lowercase().matches("</style>").count(), 1);
        assert!(tan.ends_with("</style></head><body>fruit</body></html>"));

        std::fs::remove_file(css).unwrap();
        assert_eq!(render(), path);
        assert!(!std::fs::read_to_string(&path).unwrap().contains("<style>"));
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
    fn page_writes_and_reuse_wait_while_the_cache_is_being_removed() {
        let data = tmp();
        let ix = one_entry_index(&data);
        let pages = PageCache::new(&data, data.path());
        let materialize = || pages.materialize("d", "r1", &ix.doc(0), b"x").unwrap();
        let blank = || blank_page(&data).unwrap();
        let writers: [&(dyn Fn() -> PathBuf + Sync); 2] = [&materialize, &blank];
        for write in writers {
            let _ = std::fs::remove_dir_all(data.cache());
            // first with no page yet, then with one to reuse
            for cached in [false, true] {
                let held = lock_for_removal(&data).unwrap();
                std::thread::scope(|s| {
                    let (waiting, waits) = std::sync::mpsc::channel();
                    let writer = s.spawn(move || {
                        // the sender drops with the watch, so a writer that never waits ends `recv`
                        let _watch = watch(move || waiting.send(()).unwrap());
                        write()
                    });
                    let waited = waits.recv().is_ok();
                    let written = !cached && data.cache().exists();
                    drop(held);
                    assert!(waited && !written, "cached: {cached}");
                    assert!(writer.join().unwrap().is_file());
                });
            }
        }
        std::fs::remove_dir_all(data.path()).unwrap();
    }

    #[test]
    fn prune_leaves_the_cache_alone_while_a_page_is_being_written() {
        let data = tmp();
        std::fs::create_dir_all(data.cache()).unwrap();
        let old = data.cache().join("old.html");
        std::fs::write(&old, "x").unwrap();
        set_age(&old, 3);
        let writing = lock_shared(&data.file(CACHE_LOCK)).unwrap();
        prune(&data);
        assert!(old.exists() && !data.cache().join(".pruned").exists());
        drop(writing);
        std::fs::remove_dir_all(data.path()).unwrap();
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
    fn prune_keeps_recent_pages_even_when_they_exceed_the_cache_limit() {
        let data = tmp();
        let page = |name| data.cache().join(name);
        std::fs::create_dir_all(data.cache()).unwrap();
        for name in ["recent.html", "older.html"] {
            File::create(page(name))
                .unwrap()
                .set_len(MAX_BYTES)
                .unwrap();
        }
        let recent = page("recent.html");
        let older = page("older.html");
        set_age(&older, 1);
        File::options()
            .write(true)
            .open(&recent)
            .unwrap()
            .set_modified(SystemTime::now() - Duration::from_secs(30))
            .unwrap();
        let blank = blank_page(&data).unwrap();
        prune(&data);
        assert!(recent.is_file() && blank.is_file());
        assert!(!older.exists());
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
        let shown = PageCache::new(&data, data.path())
            .materialize("d", &new_rev, &ix.doc(0), b"new")
            .unwrap();
        let late = PageCache::new(&data, data.path())
            .materialize("d", &old_rev, &ix.doc(0), b"old")
            .unwrap();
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
        let path = PageCache::new(&data, data.path())
            .materialize("d", "r1", &ix.doc(0), b"red")
            .unwrap();
        PageCache::new(&data, data.path())
            .materialize("d", "r1", &ix.doc(0), b"new")
            .unwrap();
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
            assert!(
                PageCache::new(&data, data.path())
                    .materialize("d", "r1", &d, b"x")
                    .is_err(),
                "{name}"
            );
        }
        assert_eq!(
            std::fs::read_to_string(data.file("imported.json")).unwrap(),
            "keep"
        );
        std::fs::remove_dir_all(data.path()).unwrap();
    }
}
