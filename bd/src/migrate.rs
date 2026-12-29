//! `bd migrate`: bring every imported dictionary to the current pack-and-index layout.
mod empty_id;

pub use empty_id::{adopt as adopt_empty_id, differs_from_adopted};

use crate::pack::{
    group_by_title, index_ok, is_damaged, pack_and_index_if_unpacked, reindex_from_pack, title_of,
};
use crate::retry::{
    clear_migrate_failure, clear_rebuild, end_migration, record_failure, start_migration,
};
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
    // a failure before the upgrade starts is recorded too, so lookup backs off and says why;
    // one during it is recorded once, by `run_recorded`, while the locks are still held
    let record = |e: &anyhow::Error| record_failure(data, Job::Migrate, e);
    let running = Job::Migrate.acquire(data).inspect_err(record)?;
    // a bd before 0.10.0 runs its migration without the lock
    if running.is_none() || Job::Migrate.held_by_older_bd(data, "bd") {
        println!("A migration is already running; it finishes in the background.");
        return Ok(());
    }
    let _writing = share_data(data).inspect_err(record)?;
    remember_backup(data, backup).inspect_err(record)?;
    remember_earlier_keep(data).inspect_err(record)?;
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
    // this run is the one any discarded index was waiting for
    for id in imported_ids(data).unwrap_or_default() {
        clear_rebuild(data, &id);
    }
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
            record_failure(data, Job::Migrate, e);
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
    // reached, so from here a crash backs off as usual
    clear_rebuild(data, id);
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

/// Whether the recorded failure `why` is about all of `broken`. One it does not name among others
/// of `all` it does, such as an index discarded after the migration had passed it, is a new fault.
/// A failure that names no dictionary of `all` is about all of them.
pub fn failure_covers<'a>(
    why: &str,
    all: impl IntoIterator<Item = &'a str>,
    broken: impl IntoIterator<Item = &'a str>,
) -> bool {
    !all.into_iter().any(|id| failed_on(why, id)) || broken.into_iter().all(|id| failed_on(why, id))
}

/// Whether the recorded failure `why` names dictionary `id`, as [`migrate_all`] writes it.
fn failed_on(why: &str, id: &str) -> bool {
    let prefix = format!("{id}: ");
    why.starts_with(&prefix) || why.contains(&format!("; {prefix}"))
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
mod tests;
