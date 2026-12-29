//! `bd setup`: first-run import of Apple's built-in dictionary and thesaurus.
use crate::import::{import, Objects};
use crate::retry::record_failure;
use crate::store::{imported_ids, share_data, write_atomic, DataDir, Job};
use crate::{dict, ui};
use anyhow::{bail, Result};
use std::path::{Path, PathBuf};

/// Import the built-in dictionaries, holding the setup lock while it runs; no workflow objects.
/// Background workers respect the retry window after acquiring the setup lock.
pub fn run(data: &DataDir, wf_dir: &Path, background: bool) -> Result<()> {
    run_locked(data, background, || {
        import_builtin(data, dict::builtin_paths(), |path| {
            import(data, wf_dir, path, Objects::Skip).map(drop)
        })
    })
}

fn run_locked(data: &DataDir, background: bool, import: impl FnOnce() -> Result<()>) -> Result<()> {
    let lock = || -> Result<_> {
        let Some(running) = Job::Setup.acquire(data)? else {
            return Ok(None);
        };
        let writing = share_data(data)?;
        let ids = if background {
            imported_ids(data)?
        } else {
            vec![]
        };
        Ok(Some((running, writing, ids)))
    };
    let Some((_running, _writing, ids)) =
        lock().inspect_err(|e| record_early(data, background, e))?
    else {
        return Ok(());
    };
    if background {
        if done(data, ids.iter().map(String::as_str)) {
            return Ok(());
        }
        let Some(attempts) = crate::retry::setup_attempt(data, !ids.is_empty()) else {
            return Ok(());
        };
        record_attempt(data, attempts);
    }
    let _ = std::fs::remove_file(Job::Setup.failed_path(data));
    let r = import();
    if let Err(e) = &r {
        record_failure(data, Job::Setup, e);
        ui::log_line(data, &format!("SETUP ERROR: {e:?}"));
        // a user who already has dictionaries keeps the status file as it was
        if imported_ids(data).map_or(true, |ids| ids.is_empty()) {
            ui::notify(data, "Setup failed", &format!("{e}"));
        }
    }
    r
}

/// Count a background attempt, which starts the retry window.
fn record_attempt(data: &DataDir, attempts: u32) {
    let attempts = crate::retry::next_attempts(attempts, Job::Setup.failed_path(data).exists());
    if let Err(e) = write_atomic(&data.file("setup.tried"), attempts.to_string()) {
        ui::log_line(data, &format!("Could not record the setup attempt: {e:#}"));
    }
}

/// Record a failure before the import starts, so lookup backs off and says why.
fn record_early(data: &DataDir, background: bool, error: &anyhow::Error) {
    if background {
        if let Some(attempts) = crate::retry::setup_attempt(data, false) {
            record_attempt(data, attempts);
        }
    }
    record_failure(data, Job::Setup, error);
}

/// Import each of the `found` (path, id) books that is not registered or whose pack is damaged.
fn import_builtin(
    data: &DataDir,
    found: Vec<(PathBuf, String)>,
    mut import: impl FnMut(&Path) -> Result<()>,
) -> Result<()> {
    if found.is_empty() {
        bail!("No built-in dictionary found. Open Dictionary.app > Settings and tick New Oxford American Dictionary and the Thesaurus, then try again (or .dict-import another)");
    }
    let have = imported_ids(data)?;
    let mut failed = vec![];
    for (path, id) in &found {
        if have.contains(id) && !crate::pack::needs_reimport(data, id) {
            continue;
        }
        if let Err(e) = import(path) {
            ui::log_line(data, &format!("ERROR importing {id}: {e:?}"));
            failed.push(format!("{id}: {e}"));
        }
    }
    if !failed.is_empty() {
        bail!("{}", failed.join("; "));
    }
    finish(data)
}

/// Whether `ids` include a built-in dictionary and a built-in thesaurus.
fn builtin_kinds<'a>(ids: impl IntoIterator<Item = &'a str>) -> (bool, bool) {
    ids.into_iter()
        .filter(|id| dict::is_builtin(id))
        .fold((false, false), |(d, t), id| {
            let thesaurus = dict::is_thesaurus(id);
            (d || !thesaurus, t || thesaurus)
        })
}

/// True for a built-in book with nothing to search or rebuild from, or a damaged pack.
fn gone(data: &DataDir, id: &str) -> bool {
    let empty = !data.pack(id).exists() && !data.legacy_html(id).is_dir();
    dict::is_builtin(id) && (empty || crate::pack::is_damaged(data, id))
}

/// A setup marker is complete unless nothing is imported, it predates importing the second
/// built-in book, or a built-in book's files are gone.
pub fn done<'a>(data: &DataDir, ids: impl IntoIterator<Item = &'a str>) -> bool {
    let ids: Vec<&str> = ids.into_iter().collect();
    let any_gone = ids.iter().any(|id| gone(data, id));
    data.file("setup.done").exists() && !ids.is_empty() && !any_gone && {
        let (dictionary, thesaurus) = builtin_kinds(ids.iter().copied());
        dictionary == thesaurus
    }
}

/// Mark setup done once a built-in dictionary and a built-in thesaurus are both imported;
/// until then it fails, so the backoff retries it after the missing one is downloaded.
fn finish(data: &DataDir) -> Result<()> {
    let ids = imported_ids(data)?;
    let (dictionary, thesaurus) = builtin_kinds(ids.iter().map(String::as_str));
    for (has, what) in [(dictionary, "dictionary"), (thesaurus, "thesaurus")] {
        if !has {
            bail!("The built-in {what} is not downloaded yet. Open Dictionary.app > Settings and tick it; setup retries on its own");
        }
    }
    // failing makes the retry back off when macOS no longer offers the book to re-import
    if let Some(id) = ids.iter().find(|id| gone(data, id)) {
        bail!("{id} is missing its files and could not be imported again");
    }
    std::fs::write(data.file("setup.done"), "")?;
    ui::notify(
        data,
        "Dictionary and thesaurus ready",
        "just type: lookup <word>",
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::register_dict;

    #[test]
    fn only_a_worker_holding_the_lock_records_a_setup_attempt() {
        let dir = std::env::temp_dir().join(format!("bd-setup-retry-{}", uuid::Uuid::new_v4()));
        let data = DataDir::create(&dir).unwrap();
        let tried = data.file("setup.tried");
        let lock = Job::Setup.acquire(&data).unwrap().unwrap();
        run_locked(&data, true, || panic!("setup is locked")).unwrap();
        assert!(!tried.exists());
        drop(lock);
        run_locked(&data, true, || {
            assert!(Job::Setup.is_running(&data));
            assert_eq!(std::fs::read_to_string(&tried).unwrap(), "0");
            Ok(())
        })
        .unwrap();
        run_locked(&data, true, || panic!("inside the retry window")).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_failure_before_the_import_starts_is_recorded_and_backs_off() {
        for blocked in ["data.lock", "setup.lock", "imported.json"] {
            let dir = std::env::temp_dir().join(format!("bd-early-{}", uuid::Uuid::new_v4()));
            let data = DataDir::create(&dir).unwrap();
            std::fs::create_dir(data.file(blocked)).unwrap();
            run_locked(&data, true, || panic!("failed before the import")).unwrap_err();
            assert!(Job::Setup.failed_path(&data).exists(), "{blocked}");
            assert!(
                crate::retry::setup_attempt(&data, false).is_none(),
                "{blocked}"
            );
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn an_early_failure_replaces_a_marker_that_cannot_be_written() {
        let dir = std::env::temp_dir().join(format!("bd-marker-{}", uuid::Uuid::new_v4()));
        let data = DataDir::create(&dir).unwrap();
        std::fs::create_dir(data.file("data.lock")).unwrap();
        let marker = Job::Setup.failed_path(&data);
        // stands in for another user's file, which root could still write
        std::os::unix::fs::symlink(dir.join("missing/marker"), &marker).unwrap();
        let why = run_locked(&data, true, || panic!("failed before the import")).unwrap_err();
        assert_eq!(std::fs::read_to_string(&marker).unwrap(), why.to_string());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn setup_is_not_done_until_a_thesaurus_is_imported_too() {
        let dir = std::env::temp_dir().join(format!("bd-setup-{}", uuid::Uuid::new_v4()));
        let data = DataDir::create(&dir).unwrap();
        register_dict(&data, "Dictionary", "com-apple-dictionary-NOAD").unwrap();
        let err = finish(&data).unwrap_err();
        assert!(format!("{err}").contains("thesaurus"), "{err}");
        assert!(!data.file("setup.done").exists());
        register_dict(&data, "Thesaurus", "com-apple-dictionary-OAWT").unwrap();
        let err = finish(&data).unwrap_err().to_string();
        assert!(err.contains("missing its files"), "{err}");
        for id in ["com-apple-dictionary-NOAD", "com-apple-dictionary-OAWT"] {
            std::fs::create_dir_all(data.dict_dir(id)).unwrap();
            std::fs::write(data.pack(id), "").unwrap();
        }
        finish(&data).unwrap();
        assert!(data.file("setup.done").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn setup_is_not_done_with_nothing_imported_or_a_builtin_book_gone() {
        let dir = std::env::temp_dir().join(format!("bd-setup-done-{}", uuid::Uuid::new_v4()));
        let data = DataDir::create(&dir).unwrap();
        std::fs::write(data.file("setup.done"), "").unwrap();
        assert!(!done(&data, []));
        assert!(done(&data, ["x-third-party"]));
        let ids = ["com-apple-dictionary-NOAD", "com-apple-dictionary-OAWT"];
        assert!(!done(&data, ids), "registered but without files");
        for id in ids {
            std::fs::create_dir_all(data.dict_dir(id)).unwrap();
            std::fs::write(data.pack(id), "").unwrap();
        }
        assert!(done(&data, ids));
        // a damaged pack is set up again like a missing one
        std::fs::write(data.pack(ids[0]), "BDPACK02 junk after the header").unwrap();
        crate::pack::reindex_from_pack(&data, ids[0]).unwrap_err();
        assert!(!done(&data, ids));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn setup_imports_a_registered_builtin_book_again_only_if_its_pack_is_damaged() {
        let dir = std::env::temp_dir().join(format!("bd-setup-damaged-{}", uuid::Uuid::new_v4()));
        let data = DataDir::create(&dir).unwrap();
        let ids = ["com-apple-dictionary-NOAD", "com-apple-dictionary-OAWT"];
        for id in ids {
            register_dict(&data, "Book", id).unwrap();
            std::fs::create_dir_all(data.dict_dir(id)).unwrap();
            std::fs::write(data.pack(id), "").unwrap();
        }
        let paths = ids.map(|id| dir.join(format!("{id}.dictionary")));
        let mut received = vec![];
        // the importer fails, so each attempt also shows as that book's error
        let mut run = || {
            received.clear();
            let found = paths.iter().cloned().zip(ids.map(String::from)).collect();
            let result = import_builtin(&data, found, |path| {
                received.push(path.to_path_buf());
                bail!("not imported")
            });
            (result.map_err(|e| e.to_string()), received.clone())
        };
        assert_eq!(run(), (Ok(()), vec![]));
        let damage = |id| {
            std::fs::write(data.pack(id), "BDPACK02 junk after the header").unwrap();
            crate::pack::reindex_from_pack(&data, id).unwrap_err();
        };
        for (id, path) in ids.iter().zip(&paths) {
            damage(id);
            let err = format!("{id}: not imported");
            assert_eq!(run(), (Err(err), vec![path.clone()]));
            std::fs::write(data.pack(id), "").unwrap(); // sound again
        }
        ids.into_iter().for_each(damage);
        let err = ids.map(|id| format!("{id}: not imported")).join("; ");
        assert_eq!(run(), (Err(err), paths.to_vec()));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn setup_waits_for_a_factory_reset_to_release_the_data() {
        let dir = std::env::temp_dir().join(format!("bd-setup-lock-{}", uuid::Uuid::new_v4()));
        let data = DataDir::create(&dir).unwrap();
        let held = crate::store::try_own_data(&data).unwrap().unwrap();
        let ran = std::sync::atomic::AtomicBool::new(false);
        let seen = || ran.load(std::sync::atomic::Ordering::SeqCst);
        std::thread::scope(|s| {
            s.spawn(|| {
                run_locked(&data, false, || {
                    ran.store(true, std::sync::atomic::Ordering::SeqCst);
                    Ok(())
                })
                .unwrap();
            });
            std::thread::sleep(std::time::Duration::from_millis(300));
            let early = seen();
            drop(held);
            assert!(!early, "imported while the data folder was held");
        });
        assert!(seen());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
