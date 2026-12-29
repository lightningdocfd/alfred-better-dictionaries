//! `bd migrate`: bring every imported dictionary to the current pack-and-index layout.
mod empty_id;

pub use empty_id::{adopt as adopt_empty_id, differs_from_adopted};

use crate::pack::{
    group_by_title, index_ok, is_damaged, pack_and_index_if_unpacked, reindex_from_pack, title_of,
};
use crate::retry::{clear_migrate_failure, end_migration, record_migrate_failure, start_migration};
use crate::store::{has_registry, imported_ids, share_data, DataDir, Job};
use crate::ui;
use anyhow::{bail, Context, Result};
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};

/// Whether migration keeps the old Meilisearch-era data (HTML folders, database) afterwards.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backup {
    Keep,
    Discard,
}

/// What lies between the first `<body>` and the last `</body>` of a legacy page.
fn body_of(page: &str) -> Option<&str> {
    let (_, rest) = page.split_once("<body>")?;
    rest.rsplit_once("</body>").map(|(body, _)| body)
}

/// Marker recording that the old data must be kept, for a migration that runs later in the
/// background (`bd upgrade --no-migrate --keep-backup`, or a retry after a failed run).
fn keep_marker(data: &DataDir) -> std::path::PathBuf {
    data.file("migrate.keep-backup")
}

/// Remember `backup` for every later migration: a later pack conversion must not delete what was kept.
pub fn remember_backup(data: &DataDir, backup: Backup) -> Result<()> {
    if backup == Backup::Keep {
        std::fs::write(keep_marker(data), "")?;
    }
    Ok(())
}

/// Where the Meilisearch backend kept its database and Python environment.
const OLD_DATA: [&str; 4] = ["db", "db.new", "db.premigrate", ".venv"];

/// The old data folders that exist. A dictionary imported as `db` (any case: the volume may
/// ignore it) before that id was reserved lives where the old database did, so it is not one.
fn old_data<'a>(data: &'a DataDir, ids: &'a [String]) -> impl Iterator<Item = PathBuf> + 'a {
    OLD_DATA
        .iter()
        .filter(move |d| !ids.iter().any(|id| id.eq_ignore_ascii_case(d)))
        .map(|d| data.file(d))
        .filter(|path| path.is_dir())
}

/// Record a `--keep-backup` given to a `bd` before 0.10.0, which wrote no marker. Its migration
/// otherwise deleted the old data, so old data beside an index it wrote was meant to stay (or its
/// migration never finished). An index that cannot be read may be such an index, so it counts as
/// one. Call before an index is replaced.
pub fn remember_earlier_keep(data: &DataDir) -> Result<()> {
    let ids = imported_ids(data)?;
    let older_index = |id: &String| {
        let mut magic = [0; 8];
        match std::fs::File::open(data.index(id)).and_then(|mut f| f.read_exact(&mut magic)) {
            Ok(()) => matches!(&magic, b"BDIDX001" | b"BDIDX002"),
            // no index, or one too short to be one
            Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::UnexpectedEof) => false,
            Err(e) => {
                let path = data.index(id);
                ui::log_line(data, &format!("Could not read {}: {e}", path.display()));
                true
            }
        }
    };
    let old: Vec<String> = old_data(data, &ids)
        .map(|path| path.display().to_string())
        .collect();
    if keep_marker(data).exists() || old.is_empty() {
        return Ok(());
    }
    if ids.iter().any(older_index) {
        remember_backup(data, Backup::Keep)?;
        // not "remove the marker": it is written again while an old index remains
        ui::log_line(
            data,
            &format!(
                "Keeping the old data left by an earlier version. To reclaim the space, delete: {}",
                old.join(", ")
            ),
        );
    }
    Ok(())
}

/// Upgrade every imported dictionary, from the old HTML-folder layout or from the
/// Meilisearch-era pack (no re-import from Apple's files). Holds the migrate lock while it
/// runs; a second run while one is active returns at once. A remembered `--keep-backup`
/// applies even when `backup` says discard.
pub fn run(data: &DataDir, wf_dir: &Path, backup: Backup) -> Result<()> {
    let running = Job::Migrate.acquire(data)?;
    // a bd before 0.10.0 runs its migration without the lock
    if running.is_none() || Job::Migrate.held_by_older_bd(data, "bd") {
        println!("A migration is already running; it finishes in the background.");
        return Ok(());
    }
    let _writing = share_data(data)?;
    remember_backup(data, backup)?;
    remember_earlier_keep(data)?;
    let backup = if keep_marker(data).exists() {
        Backup::Keep
    } else {
        Backup::Discard
    };
    run_recorded(data, || migrate_all(data, wf_dir, backup))
}

/// Run `work` between the markers that make a crash or a failure back off. Callers hold the
/// migrate lock.
fn run_recorded(data: &DataDir, work: impl FnOnce() -> Result<()>) -> Result<()> {
    if let Err(e) = start_migration(data) {
        ui::log_line(
            data,
            &format!("Could not record the upgrade attempt: {e:#}"),
        );
    }
    clear_migrate_failure(data);
    let r = work();
    match &r {
        Ok(()) => {
            ui::notify(data, "Dictionaries upgraded", "search is ready");
        }
        Err(e) => {
            ui::log_line(data, &format!("MIGRATE ERROR: {e:?}"));
            let _ = record_migrate_failure(data, &e.to_string());
            ui::notify(data, "Upgrade failed", &format!("{e}"));
        }
    }
    end_migration(data);
    r
}

/// Whether one dictionary needed work.
#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    Upgraded,
    Skipped,
}

/// Bring one dictionary to the current layout.
fn migrate_one(data: &DataDir, id: &str, backup: Backup) -> Result<Outcome> {
    if index_ok(data, id) {
        return Ok(Outcome::Skipped);
    }
    let html = data.legacy_html(id);
    if data.pack(id).exists() {
        println!("[{id}] building search index from the existing pack…");
        let n = reindex_from_pack(data, id)?;
        println!("[{id}] {n} entries indexed");
    } else if html.is_dir() {
        println!("[{id}] reading old HTML files…");
        let mut skipped = vec![];
        let built = pack_and_index_if_unpacked(data, id, || {
            let (words, unread) = read_legacy_html_dir(data, &html)?;
            skipped = unread;
            println!("[{id}] {} words; packing and indexing…", words.len());
            Ok(words)
        })?;
        // A pack published by an import takes precedence over the legacy pages.
        if built.is_none() {
            println!("[{id}] imported meanwhile; old HTML files left as they are");
            return Ok(Outcome::Skipped);
        }
        // Any skipped page keeps the whole source folder.
        if !skipped.is_empty() {
            let msg = format!(
                "[{id}] {} old pages had no readable entry and were kept in {} (first: {})",
                skipped.len(),
                html.display(),
                skipped[..skipped.len().min(10)].join(", ")
            );
            println!("{msg}");
            ui::log_line(data, &msg);
        } else if backup == Backup::Discard {
            let _ = std::fs::remove_dir_all(&html);
        }
    } else {
        println!("[{id}] no data found, skipping");
        return Ok(Outcome::Skipped);
    }
    Ok(Outcome::Upgraded)
}

/// Upgrade every dictionary, carrying on past a failed one so it cannot hold the others back;
/// the failures are reported together at the end.
fn migrate_all(data: &DataDir, wf_dir: &Path, backup: Backup) -> Result<()> {
    let mut done_any = false;
    let mut failed = vec![];
    if let Err(e) = adopt_empty_id(data, wf_dir) {
        ui::log_line(data, &format!("MIGRATE ERROR [empty id]: {e:?}"));
        failed.push(format!("empty id: {e}"));
    }
    for id in &imported_ids(data)? {
        match migrate_one(data, id, backup) {
            Ok(outcome) => done_any |= outcome == Outcome::Upgraded,
            Err(e) => {
                ui::log_line(data, &format!("MIGRATE ERROR [{id}]: {e:?}"));
                failed.push(format!("{id}: {e}"));
            }
        }
    }
    if !failed.is_empty() {
        bail!("{}", failed.join("; "));
    }
    if !done_any {
        println!("Nothing to migrate.");
    }
    // the old data goes only once every listed dictionary is converted, with no pack known damaged
    let usable = |id: &String| index_ok(data, id) && !is_damaged(data, id);
    let converted = has_registry(data) && imported_ids(data)?.iter().all(usable);
    if !converted {
        println!("Some dictionaries could not be verified; the old database is kept.");
    }
    drop_old_server(data, wf_dir, if converted { backup } else { Backup::Keep });
    println!("Migration complete.");
    Ok(())
}

/// Stop only legacy servers running this workflow's executable against its old database.
pub fn stop_old_server(data: &DataDir, wf_dir: &Path) {
    #[cfg(target_os = "macos")]
    crate::legacy_server::stop(data, wf_dir);
    #[cfg(not(target_os = "macos"))]
    let _ = (data, wf_dir);
}

fn drop_old_server(data: &DataDir, wf_dir: &Path, backup: Backup) {
    stop_old_server(data, wf_dir);
    let _ = std::fs::remove_file(data.file("server.pid"));
    if backup == Backup::Keep {
        return;
    }
    let Ok(ids) = imported_ids(data) else {
        return;
    };
    for path in old_data(data, &ids) {
        let _ = std::fs::remove_dir_all(path);
    }
    for f in ["db.log", "db.new.log"] {
        let _ = std::fs::remove_file(data.file(f));
    }
    let _ = std::fs::remove_file(wf_dir.join("alfred-dict-server"));
}

/// Definitions grouped by title, as the pack builder takes them.
type Words = Vec<(String, Vec<String>)>;

/// Definitions from the old layout's folder of one HTML page per entry, grouped by title, and
/// the names of the pages that hold no readable titled entry.
fn read_legacy_html_dir(data: &DataDir, dir: &Path) -> Result<(Words, Vec<String>)> {
    let entries = std::fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))?;
    read_legacy_pages(data, entries.map(|entry| entry.map(|e| e.path())))
        .with_context(|| format!("reading {}", dir.display()))
}

fn read_legacy_pages(
    data: &DataDir,
    entries: impl IntoIterator<Item = std::io::Result<PathBuf>>,
) -> Result<(Words, Vec<String>)> {
    let mut paths = entries.into_iter().collect::<std::io::Result<Vec<_>>>()?;
    paths.retain(|p| {
        p.file_name()
            .is_some_and(|name| name.as_encoded_bytes().ends_with(b".html"))
    });
    paths.sort();
    let mut defs = vec![];
    let mut skipped = vec![];
    for path in paths {
        match std::fs::read(&path) {
            Ok(bytes) => {
                let text = String::from_utf8_lossy(&bytes);
                if let Some(body) = body_of(&text).filter(|b| title_of(b).is_some()) {
                    defs.push(body.to_string());
                    continue;
                }
            }
            Err(e) => ui::log_line(data, &format!("Could not read {}: {e}", path.display())),
        }
        skipped.push(path.display().to_string());
    }
    Ok((group_by_title(defs), skipped))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pack::pack_and_index;

    #[test]
    fn a_run_forgets_the_failure_whose_reason_could_not_be_written() {
        let data = DataDir::create(
            std::env::temp_dir().join(format!("bd-migrate-forget-{}", std::process::id())),
        )
        .unwrap();
        std::fs::create_dir(Job::Migrate.failed_path(&data)).unwrap();
        assert!(record_migrate_failure(&data, "disk full").is_err());
        std::fs::remove_dir(Job::Migrate.failed_path(&data)).unwrap();
        run_recorded(&data, || Ok(())).unwrap();
        assert_eq!(crate::retry::recent_migrate_failure(&data), None);
        std::fs::remove_dir_all(data.path()).unwrap();
    }

    #[test]
    fn a_page_body_runs_from_the_first_opening_to_the_last_closing_tag() {
        assert_eq!(body_of("<body>a</body>b</body>c"), Some("a</body>b"));
        assert_eq!(body_of("x<body>\n<body>y\n</body>"), Some("\n<body>y\n"));
        assert_eq!(body_of("<body></body>"), Some(""));
        assert_eq!(body_of("</body><body>late"), None);
        assert_eq!(body_of("<body>unclosed"), None);
        assert_eq!(body_of("no body"), None);
    }

    #[test]
    fn legacy_html_dir_preserves_body_whitespace() {
        let dir = std::env::temp_dir().join(format!("bd-legacy-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let body = "\n<d:entry d:title=\"word\"><span>sub</span>\n</d:entry>\n";
        std::fs::write(
            dir.join("a.html"),
            format!("<html><body>{body}</body></html>"),
        )
        .unwrap();
        let data = DataDir::new(&dir).unwrap();
        let (words, skipped) = read_legacy_html_dir(&data, &dir).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(words, vec![("word".to_string(), vec![body.to_string()])]);
        assert!(skipped.is_empty());
    }

    #[test]
    fn old_pages_that_cannot_be_read_keep_the_html_folder() {
        let dir = std::env::temp_dir().join(format!("bd-mig7-{}", uuid::Uuid::new_v4()));
        let data = DataDir::create(&dir).unwrap();
        let html = data.legacy_html("old");
        std::fs::create_dir_all(&html).unwrap();
        std::fs::write(
            html.join("a.html"),
            "<html><body><d:entry d:title=\"a\">x</d:entry></body></html>",
        )
        .unwrap();
        // a truncated page: no closing body tag
        std::fs::write(html.join("b.html"), "<html><body><d:entry d:title=\"b\">y").unwrap();
        crate::store::register_dict(&data, "Old", "old").unwrap();
        run(&data, &dir, Backup::Discard).unwrap();
        assert!(index_ok(&data, "old"), "the readable page was migrated");
        assert!(html.join("b.html").exists(), "the unread page was kept");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_page_read_error_is_logged_and_readable_pages_are_published() {
        let dir = std::env::temp_dir().join(format!("bd-mig-read-{}", uuid::Uuid::new_v4()));
        let data = DataDir::create(&dir).unwrap();
        let html = data.legacy_html("old");
        std::fs::create_dir_all(&html).unwrap();
        std::fs::write(
            html.join("a.html"),
            r#"<body><d:entry d:title="a">x</d:entry></body>"#,
        )
        .unwrap();
        let unreadable = html.join("b.html");
        std::os::unix::fs::symlink("absent", &unreadable).unwrap();
        crate::store::register_dict(&data, "Old", "old").unwrap();
        run(&data, &dir, Backup::Discard).unwrap();
        assert!(index_ok(&data, "old"));
        assert!(unreadable.symlink_metadata().is_ok());
        assert!(std::fs::read_to_string(data.file("import.log"))
            .unwrap()
            .contains(&format!("Could not read {}", unreadable.display())));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_read_dir_iteration_error_prevents_conversion() {
        let data = DataDir::new("/unused").unwrap();
        let entries = [
            Ok(data.file("a.html")),
            Err(std::io::Error::other("directory entry failed")),
        ];
        let err = read_legacy_pages(&data, entries).unwrap_err();
        assert_eq!(err.to_string(), "directory entry failed");
    }

    #[test]
    fn a_second_migration_while_one_runs_does_nothing() {
        let dir = std::env::temp_dir().join(format!("bd-mig-{}", uuid::Uuid::new_v4()));
        let data = DataDir::create(&dir).unwrap();
        let held = Job::Migrate.acquire(&data).unwrap().unwrap();
        run(&data, &dir, Backup::Keep).unwrap();
        assert!(
            !Job::Migrate.failed_path(&data).exists(),
            "the idle copy must not touch the running job's markers"
        );
        drop(held);
        run(&data, &dir, Backup::Keep).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn one_broken_dictionary_does_not_stop_the_others_being_rebuilt() {
        let dir = std::env::temp_dir().join(format!("bd-mig3-{}", uuid::Uuid::new_v4()));
        let data = DataDir::create(&dir).unwrap();
        let d = |w: &str| format!("<d:entry d:title=\"{w}\">x</d:entry>");
        for id in ["bad", "good"] {
            pack_and_index(&data, id, vec![("a".into(), vec![d("a")])]).unwrap();
            crate::store::register_dict(&data, id, id).unwrap();
            std::fs::remove_file(data.index(id)).unwrap();
        }
        std::fs::write(data.pack("bad"), b"not a gzip member").unwrap();
        let err = run(&data, &dir, Backup::Keep).unwrap_err();
        assert!(format!("{err}").contains("bad"));
        assert!(
            index_ok(&data, "good"),
            "the second dictionary was still rebuilt"
        );
        let why = crate::retry::recent_migrate_failure(&data);
        assert!(why.is_some_and(|w| w.starts_with("bad: ")));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_remembered_keep_backup_survives_into_a_later_migration() {
        let dir = std::env::temp_dir().join(format!("bd-mig4-{}", uuid::Uuid::new_v4()));
        let data = DataDir::create(&dir).unwrap();
        let html = data.legacy_html("old");
        std::fs::create_dir_all(&html).unwrap();
        std::fs::write(
            html.join("a.html"),
            "<html><body><d:entry d:title=\"a\">x</d:entry></body></html>",
        )
        .unwrap();
        crate::store::register_dict(&data, "Old", "old").unwrap();
        remember_backup(&data, Backup::Keep).unwrap();
        // the background job started by a later lookup passes the default policy
        run(&data, &dir, Backup::Discard).unwrap();
        assert!(index_ok(&data, "old"));
        assert!(html.join("a.html").exists(), "the old pages were kept");
        // a later run, such as a pack format conversion, leaves the kept database alone
        let db = data.file("db.premigrate");
        std::fs::create_dir_all(&db).unwrap();
        run(&data, &dir, Backup::Discard).unwrap();
        assert!(db.exists(), "the backup outlives later migrations");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A dictionary whose index is as a bd before 0.10.0 wrote it.
    fn indexed_by_an_older_bd(data: &DataDir, id: &str) {
        let d = "<d:entry d:title=\"a\">x</d:entry>".to_string();
        pack_and_index(data, id, vec![("a".into(), vec![d])]).unwrap();
        crate::store::register_dict(data, id, id).unwrap();
        let mut index = std::fs::read(data.index(id)).unwrap();
        index[..8].copy_from_slice(b"BDIDX002");
        std::fs::write(data.index(id), index).unwrap();
    }

    #[test]
    fn a_database_kept_by_a_bd_that_wrote_no_marker_is_not_deleted() {
        for old in ["db", "db.premigrate", ".venv"] {
            let dir = std::env::temp_dir().join(format!("bd-mig11-{}", uuid::Uuid::new_v4()));
            let data = DataDir::create(&dir).unwrap();
            indexed_by_an_older_bd(&data, "dict");
            std::fs::create_dir_all(data.file(old)).unwrap();
            // the background job started by a lookup passes the default policy
            run(&data, &dir, Backup::Discard).unwrap();
            assert!(index_ok(&data, "dict"));
            assert!(data.file(old).exists(), "{old}");
            // the old index is gone by now, so the choice must have been recorded
            run(&data, &dir, Backup::Discard).unwrap();
            assert!(data.file(old).exists(), "{old} after a second run");
            let log = std::fs::read_to_string(data.file("import.log")).unwrap();
            assert_eq!(log.matches("Keeping the old data").count(), 1, "{log}");
            // removing the marker would not last while an old index remains
            assert!(!log.contains("migrate.keep-backup"), "{log}");
            assert!(log.contains(&data.file(old).display().to_string()), "{log}");
            std::fs::remove_dir_all(&dir).unwrap();
        }
    }

    #[test]
    fn an_index_that_cannot_be_read_keeps_the_old_database() {
        let (dir, data) = old_database("unread");
        indexed_by_an_older_bd(&data, "dict");
        // a link to itself fails to open, even for root
        std::fs::remove_file(data.index("dict")).unwrap();
        std::os::unix::fs::symlink(data.index("dict"), data.index("dict")).unwrap();
        run(&data, &dir, Backup::Discard).unwrap();
        assert!(index_ok(&data, "dict"), "the index was rebuilt");
        assert!(data.file("db").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn an_older_index_with_no_old_database_records_nothing() {
        let dir = std::env::temp_dir().join(format!("bd-mig12-{}", uuid::Uuid::new_v4()));
        let data = DataDir::create(&dir).unwrap();
        indexed_by_an_older_bd(&data, "dict");
        run(&data, &dir, Backup::Discard).unwrap();
        assert!(!keep_marker(&data).exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn old_pages_with_nothing_usable_are_kept_and_nothing_is_published() {
        let dir = std::env::temp_dir().join(format!("bd-mig5-{}", uuid::Uuid::new_v4()));
        let data = DataDir::create(&dir).unwrap();
        let html = data.legacy_html("old");
        std::fs::create_dir_all(&html).unwrap();
        // a truncated page: no closing body tag
        std::fs::write(html.join("a.html"), "<html><body><d:entry d:title=\"a\">x").unwrap();
        crate::store::register_dict(&data, "Old", "old").unwrap();
        let err = run(&data, &dir, Backup::Discard).unwrap_err();
        assert!(format!("{err:#}").contains("no definitions"), "{err:#}");
        assert!(html.join("a.html").exists(), "the old pages were kept");
        assert!(!data.pack("old").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_dictionary_imported_as_db_survives_the_old_database_cleanup() {
        let dir = std::env::temp_dir().join(format!("bd-mig6-{}", uuid::Uuid::new_v4()));
        let data = DataDir::create(&dir).unwrap();
        let d = "<d:entry d:title=\"a\">x</d:entry>".to_string();
        pack_and_index(&data, "db", vec![("a".into(), vec![d])]).unwrap();
        crate::store::register_dict(&data, "Db", "db").unwrap();
        std::fs::create_dir_all(data.file("db.new")).unwrap();
        run(&data, &dir, Backup::Discard).unwrap();
        assert!(index_ok(&data, "db"), "the imported dictionary is intact");
        assert!(
            !data.file("db.new").exists(),
            "old database folders still go"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_dictionary_imported_as_upper_case_db_survives_the_cleanup() {
        // on a case-insensitive volume `DB` and `db` are the same folder
        let dir = std::env::temp_dir().join(format!("bd-mig9-{}", uuid::Uuid::new_v4()));
        let data = DataDir::create(&dir).unwrap();
        let d = "<d:entry d:title=\"a\">x</d:entry>".to_string();
        pack_and_index(&data, "DB", vec![("a".into(), vec![d])]).unwrap();
        crate::store::register_dict(&data, "Db", "DB").unwrap();
        run(&data, &dir, Backup::Discard).unwrap();
        assert!(index_ok(&data, "DB"), "the imported dictionary is intact");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_page_with_an_empty_title_is_kept_like_any_unread_page() {
        let dir = std::env::temp_dir().join(format!("bd-mig10-{}", uuid::Uuid::new_v4()));
        let data = DataDir::create(&dir).unwrap();
        let html = data.legacy_html("old");
        std::fs::create_dir_all(&html).unwrap();
        std::fs::write(
            html.join("a.html"),
            "<html><body><d:entry d:title=\"a\">x</d:entry></body></html>",
        )
        .unwrap();
        std::fs::write(
            html.join("b.html"),
            "<html><body><d:entry d:title=\"\">y</d:entry></body></html>",
        )
        .unwrap();
        crate::store::register_dict(&data, "Old", "old").unwrap();
        run(&data, &dir, Backup::Discard).unwrap();
        assert!(index_ok(&data, "old"));
        assert!(html.join("b.html").exists(), "the page left out was kept");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn old_database(tag: &str) -> (PathBuf, DataDir) {
        let dir = std::env::temp_dir().join(format!("bd-{tag}-{}", uuid::Uuid::new_v4()));
        let data = DataDir::create(&dir).unwrap();
        std::fs::create_dir_all(data.file("db")).unwrap();
        (dir, data)
    }

    #[test]
    fn the_old_database_is_kept_when_the_registry_is_missing() {
        let (dir, data) = old_database("noreg");
        run(&data, &dir, Backup::Discard).unwrap();
        assert!(data.file("db").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_old_database_is_kept_when_a_listed_dictionary_has_no_data() {
        let (dir, data) = old_database("nodata");
        crate::store::register_dict(&data, "Gone", "gone").unwrap();
        run(&data, &dir, Backup::Discard).unwrap();
        assert!(data.file("db").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_old_database_is_kept_while_a_pack_is_known_to_be_damaged() {
        let (dir, data) = old_database("damageddb");
        let d = "<d:entry d:title=\"a\">x</d:entry>".to_string();
        pack_and_index(&data, "dict", vec![("a".into(), vec![d])]).unwrap();
        crate::store::register_dict(&data, "Dict", "dict").unwrap();
        // the last bytes are the block's checksum, so the index still pairs with the pack
        let mut pack = std::fs::read(data.pack("dict")).unwrap();
        let at = pack.len() - 6;
        pack[at] ^= 0xff;
        std::fs::write(data.pack("dict"), pack).unwrap();
        let open = std::fs::File::open(data.pack("dict")).unwrap();
        assert!(crate::pack::check_damaged(&data, "dict", &open));
        assert!(index_ok(&data, "dict"));
        run(&data, &dir, Backup::Discard).unwrap();
        assert!(data.file("db").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_failed_migration_keeps_the_old_database() {
        let (dir, data) = old_database("faildb");
        std::fs::create_dir_all(data.dict_dir("bad")).unwrap();
        std::fs::write(data.pack("bad"), b"not a gzip member").unwrap();
        crate::store::register_dict(&data, "Bad", "bad").unwrap();
        assert!(run(&data, &dir, Backup::Discard).is_err());
        assert!(data.file("db").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_migration_that_crashes_leaves_a_marker_and_one_that_ends_does_not() {
        let (dir, data) = old_database("crash");
        let crashed = std::panic::catch_unwind(|| run_recorded(&data, || panic!("killed")));
        assert!(crashed.is_err());
        assert!(crate::retry::migrate_crashed(&data));
        let running = Job::Migrate.acquire(&data).unwrap().unwrap();
        assert!(
            !crate::retry::migrate_crashed(&data),
            "it is running, not dead"
        );
        drop(running);
        assert!(run_recorded(&data, || bail!("failed")).is_err());
        assert!(!data.file("migrate.tried").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_migration_waits_for_a_factory_reset_to_release_the_data() {
        let (dir, data) = old_database("miglock");
        crate::store::register_dict(&data, "Old", "old").unwrap();
        let held = crate::store::try_own_data(&data).unwrap().unwrap();
        std::thread::scope(|s| {
            let worker = s.spawn(|| run(&data, &dir, Backup::Keep).unwrap());
            std::thread::sleep(std::time::Duration::from_millis(300));
            let early = worker.is_finished();
            drop(held);
            assert!(!early, "migrated while the data folder was held");
        });
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_dictionary_named_like_a_global_lock_migrates_without_deadlock() {
        // bd 0.9.0 took any bundle identifier as the id
        for id in ["data", "migrate"] {
            let dir = std::env::temp_dir().join(format!("bd-mig-id-{}", uuid::Uuid::new_v4()));
            let data = DataDir::create(&dir).unwrap();
            let d = "<d:entry d:title=\"a\">x</d:entry>".to_string();
            pack_and_index(&data, id, vec![("a".into(), vec![d])]).unwrap();
            crate::store::register_dict(&data, id, id).unwrap();
            std::fs::remove_file(data.index(id)).unwrap();
            let (tx, rx) = std::sync::mpsc::channel();
            let (worker, wf) = (data.clone(), dir.clone());
            std::thread::spawn(move || tx.send(run(&worker, &wf, Backup::Keep).is_ok()));
            let done = rx.recv_timeout(std::time::Duration::from_secs(20));
            assert_eq!(done, Ok(true), "{id}: migration did not finish");
            assert!(index_ok(&data, id));
            std::fs::remove_dir_all(&dir).unwrap();
        }
    }

    #[test]
    fn migration_reindexes_a_dictionary_whose_index_is_missing() {
        let dir = std::env::temp_dir().join(format!("bd-mig2-{}", uuid::Uuid::new_v4()));
        let data = DataDir::create(&dir).unwrap();
        let d = |w: &str| format!("<d:entry d:title=\"{w}\">x</d:entry>");
        pack_and_index(&data, "dict", vec![("a".into(), vec![d("a")])]).unwrap();
        crate::store::register_dict(&data, "Dict", "dict").unwrap();
        std::fs::remove_file(data.index("dict")).unwrap();
        assert!(!index_ok(&data, "dict"));
        run(&data, &dir, Backup::Keep).unwrap();
        assert!(index_ok(&data, "dict"));
        assert!(!Job::Migrate.failed_path(&data).exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
