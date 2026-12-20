//! `bd factory-reset`: forget every import and restore the workflow's original `info.plist`.
use crate::store::{
    copy_atomic, is_lock_file, try_own_data, write_atomic_with, DataDir, Durability, Job,
};
use crate::{env, graph};
use anyhow::{bail, Context, Result};
use std::io::Write;
use std::path::{Path, PathBuf};

/// Alfred keeps each workflow's data in `<this folder>/<bundle id>`.
const ALFRED_DATA_PARENT: &str = "Workflow Data";

/// The canonical data folder if it is safe to delete: the folder named for this workflow's bundle
/// id (from `wf_dir`'s plist) directly inside Alfred's `Workflow Data`, so never another
/// workflow's data, that shared folder itself, `$HOME` or the filesystem root.
fn checked_target(data: &DataDir, wf_dir: &Path) -> Result<PathBuf> {
    let path = data
        .path()
        .canonicalize()
        .with_context(|| format!("resolving {}", data.path().display()))?;
    let parent_ok = path
        .parent()
        .and_then(Path::file_name)
        .is_some_and(|n| n == ALFRED_DATA_PARENT);
    if !parent_ok {
        bail!(
            "refusing to delete {}: not a folder inside Alfred's '{ALFRED_DATA_PARENT}'",
            path.display()
        );
    }
    let id = env::bundle_id(&wf_dir.join("info.plist"))?;
    if path.file_name() != Some(std::ffi::OsStr::new(&id)) {
        bail!(
            "refusing to delete {}: it is not the data folder of this workflow ({id})",
            path.display()
        );
    }
    Ok(path)
}

/// Delete everything in `dir` except lock files, which other processes may hold or wait on.
fn clear_except_locks(dir: &Path) -> Result<()> {
    let mut failed = vec![];
    for e in std::fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))? {
        let e = e?;
        let is_dir = e.file_type()?.is_dir();
        if !is_dir && is_lock_file(&e.file_name()) {
            continue;
        }
        let path = e.path();
        let res = if is_dir {
            std::fs::remove_dir_all(&path)
        } else {
            std::fs::remove_file(&path)
        };
        match res {
            Err(err) if err.kind() != std::io::ErrorKind::NotFound => {
                failed.push(format!("{}: {err}", path.display()));
            }
            _ => {}
        }
    }
    if !failed.is_empty() {
        bail!("could not delete {}", failed.join("; "));
    }
    Ok(())
}

/// Put the original workflow plist back (keeping the current one as `info.plist.bkp`), then empty
/// the data folder. Refuses while a setup, upgrade or import is running; the plist is replaced
/// first so a failure there deletes nothing, and lock files stay so their holders keep excluding
/// each other.
pub fn run(data: &DataDir, wf_dir: &Path) -> Result<()> {
    let target = checked_target(data, wf_dir)?;
    let original = wf_dir.join("info.plist.orig");
    if !original.is_file() {
        bail!("{} is missing; nothing was deleted", original.display());
    }
    let busy = || {
        anyhow::anyhow!(
            "a setup, import or upgrade is still running; try again when it has finished"
        )
    };
    let _setup = Job::Setup.acquire(data)?.ok_or_else(busy)?;
    let _migrate = Job::Migrate.acquire(data)?.ok_or_else(busy)?;
    let _alone = try_own_data(data)?.ok_or_else(busy)?;
    {
        let _wf = graph::lock_workflow(wf_dir)?;
        let plist = wf_dir.join("info.plist");
        let restored = checked_original(&original, &env::bundle_id(&plist)?)?;
        copy_atomic(&plist, &wf_dir.join("info.plist.bkp"))?;
        write_atomic_with(&plist, Durability::Sync, |w| Ok(w.write_all(&restored)?))?;
    }
    clear_except_locks(&target)
}

/// The bytes of the original plist at `path`, once they parse as this workflow's plist (bundle id
/// `bundle_id`, with an `objects` list), so a truncated or foreign backup never replaces it.
fn checked_original(path: &Path, bundle_id: &str) -> Result<Vec<u8>> {
    let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    let damaged = || format!("{} is damaged; nothing was deleted", path.display());
    let value = plist::Value::from_reader(std::io::Cursor::new(&bytes)).with_context(damaged)?;
    let root = value.as_dictionary().with_context(damaged)?;
    if root.get("bundleid").and_then(plist::Value::as_string) != Some(bundle_id)
        || root
            .get("objects")
            .and_then(plist::Value::as_array)
            .is_none()
    {
        bail!("{}", damaged());
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_root(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("bd-reset-{tag}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&d).unwrap();
        d.canonicalize().unwrap()
    }

    /// The edited workflow plist the tests start from.
    const CHANGED: &str = "<?xml version=\"1.0\"?><plist version=\"1.0\"><dict><key>bundleid</key><string>com.example.bd</string></dict></plist>";

    /// The original plist kept by `setup.sh`.
    const ORIGINAL: &str = "<?xml version=\"1.0\"?><plist version=\"1.0\"><dict><key>bundleid</key><string>com.example.bd</string><key>objects</key><array/></dict></plist>";

    fn workflow_with_data(tag: &str) -> (PathBuf, PathBuf, DataDir) {
        let root = tmp_root(tag);
        let wf = root.join("wf");
        let data_path = root.join(ALFRED_DATA_PARENT).join("com.example.bd");
        std::fs::create_dir_all(&wf).unwrap();
        std::fs::write(wf.join("info.plist"), CHANGED).unwrap();
        std::fs::write(wf.join("info.plist.orig"), ORIGINAL).unwrap();
        let data = DataDir::create(&data_path).unwrap();
        std::fs::write(data.file("imported.json"), "{}").unwrap();
        (root, wf, data)
    }

    #[test]
    fn reset_clears_the_data_and_restores_the_plist() {
        let (root, wf, data) = workflow_with_data("ok");
        run(&data, &wf).unwrap();
        assert!(data.path().is_dir());
        assert!(!data.file("imported.json").exists());
        assert_eq!(
            std::fs::read_to_string(wf.join("info.plist")).unwrap(),
            ORIGINAL
        );
        assert_eq!(
            std::fs::read_to_string(wf.join("info.plist.bkp")).unwrap(),
            CHANGED
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn reset_refuses_folders_outside_alfreds_workflow_data() {
        let (root, wf, _data) = workflow_with_data("outside");
        let check = |p: &Path| checked_target(&DataDir::new(p).unwrap(), &wf);
        for bad in [root.clone(), root.join("something")] {
            std::fs::create_dir_all(&bad).unwrap();
            assert!(check(&bad).is_err());
        }
        let alfred = root.join(ALFRED_DATA_PARENT);
        assert!(
            check(&alfred).is_err(),
            "the shared parent holds every workflow's data"
        );
        let home = PathBuf::from(std::env::var("HOME").unwrap());
        assert!(check(&home).is_err());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn reset_refuses_another_workflows_data_folder() {
        let (root, wf, _data) = workflow_with_data("other");
        let other =
            DataDir::create(root.join(ALFRED_DATA_PARENT).join("com.example.other")).unwrap();
        std::fs::write(other.file("settings.json"), "theirs").unwrap();
        let err = run(&other, &wf).unwrap_err();
        assert!(format!("{err}").contains("not the data folder"), "{err}");
        assert!(other.file("settings.json").exists());
        assert_eq!(
            std::fs::read_to_string(wf.join("info.plist")).unwrap(),
            CHANGED
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn reset_deletes_nothing_without_the_original_plist() {
        let (root, wf, data) = workflow_with_data("noorig");
        std::fs::remove_file(wf.join("info.plist.orig")).unwrap();
        assert!(run(&data, &wf).is_err());
        assert!(data.file("imported.json").exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_damaged_or_foreign_original_plist_deletes_nothing() {
        let (root, wf, data) = workflow_with_data("badorig");
        let truncated = &ORIGINAL[..ORIGINAL.len() / 2];
        let foreign = ORIGINAL.replace("com.example.bd", "com.example.other");
        let no_objects = CHANGED.to_string();
        for bad in [truncated, "original", &foreign, &no_objects] {
            std::fs::write(wf.join("info.plist.orig"), bad).unwrap();
            let err = run(&data, &wf).unwrap_err();
            assert!(format!("{err}").contains("damaged"), "{err}");
            assert!(data.file("imported.json").exists());
            assert_eq!(
                std::fs::read_to_string(wf.join("info.plist")).unwrap(),
                CHANGED
            );
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn reset_refuses_while_a_job_runs() {
        let (root, wf, data) = workflow_with_data("busy");
        let _held = Job::Setup.acquire(&data).unwrap().unwrap();
        assert!(run(&data, &wf).is_err());
        assert!(data.file("imported.json").exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn reset_refuses_while_an_import_writes() {
        let (root, wf, data) = workflow_with_data("importing");
        let _writing = crate::store::share_data(&data).unwrap();
        assert!(run(&data, &wf).is_err());
        assert!(data.file("imported.json").exists());
        assert_eq!(
            std::fs::read_to_string(wf.join("info.plist")).unwrap(),
            CHANGED
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_plist_that_cannot_be_backed_up_deletes_nothing() {
        let (root, wf, data) = workflow_with_data("badbkp");
        std::fs::create_dir_all(wf.join("info.plist.bkp").join("x")).unwrap();
        assert!(run(&data, &wf).is_err());
        assert!(data.file("imported.json").exists());
        assert_eq!(
            std::fs::read_to_string(wf.join("info.plist")).unwrap(),
            CHANGED
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn reset_keeps_lock_files_so_their_holders_still_exclude_each_other() {
        let (root, wf, data) = workflow_with_data("locks");
        std::fs::create_dir_all(data.dict_dir("oxford")).unwrap();
        std::fs::write(data.file("oxford.lock"), "").unwrap();
        std::fs::create_dir_all(data.dict_dir("odd.lock")).unwrap();
        run(&data, &wf).unwrap();
        assert!(!data.dict_dir("oxford").exists());
        assert!(
            !data.dict_dir("odd.lock").exists(),
            "only lock files are kept"
        );
        assert!(data.file("oxford.lock").exists());
        assert!(Job::Setup.lock_path(&data).exists());
        let names: Vec<_> = std::fs::read_dir(data.path())
            .unwrap()
            .flatten()
            .map(|e| e.file_name())
            .filter(|n| !is_lock_file(n))
            .collect();
        assert!(names.is_empty(), "left behind: {names:?}");
        std::fs::remove_dir_all(root).unwrap();
    }
}
