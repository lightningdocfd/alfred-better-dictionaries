//! `bd migrate`: bring every imported dictionary to the current pack-and-index layout.
use crate::pack::{group_by_title, pack_and_index, reindex_from_pack, title_of};
use crate::store::{imported_ids, DataDir, Job};
use crate::{lookup, ui};
use anyhow::Result;
use regex::Regex;
use std::path::Path;
use std::sync::LazyLock;

/// Whether migration keeps the old Meilisearch-era data (HTML folders, database) afterwards.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backup {
    Keep,
    Discard,
}

// literal pattern: compilation cannot fail
#[expect(
    clippy::expect_used,
    reason = "the pattern is a literal and always compiles"
)]
static BODY_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)<body>(.*)</body>").expect("literal pattern"));

/// Upgrade every imported dictionary, from the old HTML-folder layout or from the
/// Meilisearch-era pack (no re-import from Apple's files). Holds the migrate lock while it
/// runs; a second run while one is active returns at once.
pub fn run(data: &DataDir, wf_dir: &Path, backup: Backup) -> Result<()> {
    let Some(_running) = Job::Migrate.acquire(data)? else {
        return Ok(());
    };
    let _ = std::fs::remove_file(Job::Migrate.failed_path(data));
    let r = migrate_all(data, wf_dir, backup);
    match &r {
        Ok(()) => ui::notify(data, "Dictionaries upgraded", "search is ready"),
        Err(e) => {
            ui::log_line(data, &format!("MIGRATE ERROR: {e:?}"));
            let _ = std::fs::write(Job::Migrate.failed_path(data), format!("{e}"));
            ui::notify(data, "Upgrade failed", &format!("{e}"));
        }
    }
    r
}

fn migrate_all(data: &DataDir, wf_dir: &Path, backup: Backup) -> Result<()> {
    let mut done_any = false;
    for id in &imported_ids(data) {
        if lookup::index_ok(data, id) {
            continue;
        }
        let html = data.legacy_html(id);
        if data.pack(id).exists() {
            println!("[{id}] building search index from the existing pack…");
            let n = reindex_from_pack(data, id)?;
            println!("[{id}] {n} entries indexed");
        } else if html.is_dir() {
            println!("[{id}] reading old HTML files…");
            let words = read_legacy_html_dir(&html)?;
            println!("[{id}] {} words; packing and indexing…", words.len());
            pack_and_index(data, id, words)?;
            if backup == Backup::Discard {
                let _ = std::fs::remove_dir_all(&html);
            }
        } else {
            println!("[{id}] no data found, skipping");
            continue;
        }
        done_any = true;
    }
    if !done_any {
        println!("Nothing to migrate.");
    }
    drop_old_server(data, wf_dir, backup);
    println!("Migration complete.");
    Ok(())
}

/// The old Meilisearch server and its database are no longer used.
fn drop_old_server(data: &DataDir, wf_dir: &Path, backup: Backup) {
    let _ = std::process::Command::new("pkill")
        .args(["-x", "alfred-dict-server"])
        .stderr(std::process::Stdio::null())
        .status();
    let _ = std::fs::remove_file(data.file("server.pid"));
    if backup == Backup::Keep {
        return;
    }
    for d in ["db", "db.new", "db.premigrate", ".venv"] {
        let _ = std::fs::remove_dir_all(data.file(d));
    }
    for f in ["db.log", "db.new.log"] {
        let _ = std::fs::remove_file(data.file(f));
    }
    let _ = std::fs::remove_file(wf_dir.join("alfred-dict-server"));
}

/// Definitions from the old layout's folder of one HTML page per entry, grouped by title.
fn read_legacy_html_dir(dir: &Path) -> Result<Vec<(String, Vec<String>)>> {
    let mut names: Vec<_> = std::fs::read_dir(dir)?
        .filter_map(Result::ok)
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".html"))
        .collect();
    names.sort();
    let mut defs = vec![];
    for n in names {
        let text = String::from_utf8_lossy(&std::fs::read(dir.join(n))?).into_owned();
        if let Some(m) = BODY_RE.captures(&text) {
            let defn = m[1].to_string();
            if title_of(&defn).is_some() {
                defs.push(defn);
            }
        }
    }
    Ok(group_by_title(defs))
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let words = read_legacy_html_dir(&dir).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(words, vec![("word".to_string(), vec![body.to_string()])]);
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
    fn migration_reindexes_a_dictionary_whose_index_is_missing() {
        let dir = std::env::temp_dir().join(format!("bd-mig2-{}", uuid::Uuid::new_v4()));
        let data = DataDir::create(&dir).unwrap();
        let d = |w: &str| format!("<d:entry d:title=\"{w}\">x</d:entry>");
        pack_and_index(&data, "dict", vec![("a".into(), vec![d("a")])]).unwrap();
        crate::store::register_dict(&data, "Dict", "dict").unwrap();
        std::fs::remove_file(data.index("dict")).unwrap();
        assert!(!lookup::index_ok(&data, "dict"));
        run(&data, &dir, Backup::Keep).unwrap();
        assert!(lookup::index_ok(&data, "dict"));
        assert!(!Job::Migrate.failed_path(&data).exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
