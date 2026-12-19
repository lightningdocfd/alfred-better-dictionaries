//! `bd factory-reset`: forget every import and restore the workflow's original `info.plist`.
use crate::store::{DataDir, Job};
use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};

/// Alfred keeps each workflow's data in `<this folder>/<bundle id>`.
const ALFRED_DATA_PARENT: &str = "Workflow Data";

/// The canonical data folder if it is safe to delete: a folder named for one workflow directly
/// inside Alfred's `Workflow Data`, never that folder itself, `$HOME` or the filesystem root.
fn checked_target(data: &DataDir) -> Result<PathBuf> {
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
    Ok(path)
}

/// Delete the data folder and put the original workflow plist back (keeping the current one as
/// `info.plist.bkp`). Refuses while a setup or migration is running.
pub fn run(data: &DataDir, wf_dir: &Path) -> Result<()> {
    let target = checked_target(data)?;
    let original = wf_dir.join("info.plist.orig");
    if !original.exists() {
        bail!("{} is missing; nothing was deleted", original.display());
    }
    let (Some(_setup), Some(_migrate)) = (Job::Setup.acquire(data)?, Job::Migrate.acquire(data)?)
    else {
        bail!("a setup or upgrade is still running; try again when it has finished");
    };
    std::fs::remove_dir_all(&target)?;
    let plist = wf_dir.join("info.plist");
    std::fs::copy(&plist, wf_dir.join("info.plist.bkp"))?;
    std::fs::copy(&original, &plist)?;
    std::fs::create_dir_all(&target)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_root(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("bd-reset-{tag}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&d).unwrap();
        d.canonicalize().unwrap()
    }

    fn workflow_with_data(tag: &str) -> (PathBuf, PathBuf, DataDir) {
        let root = tmp_root(tag);
        let wf = root.join("wf");
        let data_path = root.join(ALFRED_DATA_PARENT).join("com.example.bd");
        std::fs::create_dir_all(&wf).unwrap();
        std::fs::write(wf.join("info.plist"), "changed").unwrap();
        std::fs::write(wf.join("info.plist.orig"), "original").unwrap();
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
            "original"
        );
        assert_eq!(
            std::fs::read_to_string(wf.join("info.plist.bkp")).unwrap(),
            "changed"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn reset_refuses_folders_outside_alfreds_workflow_data() {
        let root = tmp_root("outside");
        for bad in [root.clone(), root.join("something")] {
            std::fs::create_dir_all(&bad).unwrap();
            assert!(checked_target(&DataDir::new(&bad).unwrap()).is_err());
        }
        let alfred = root.join(ALFRED_DATA_PARENT);
        std::fs::create_dir_all(&alfred).unwrap();
        assert!(
            checked_target(&DataDir::new(&alfred).unwrap()).is_err(),
            "the shared parent holds every workflow's data"
        );
        let home = PathBuf::from(std::env::var("HOME").unwrap());
        assert!(checked_target(&DataDir::new(home).unwrap()).is_err());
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
    fn reset_refuses_while_a_job_runs() {
        let (root, wf, data) = workflow_with_data("busy");
        let _held = Job::Setup.acquire(&data).unwrap().unwrap();
        assert!(run(&data, &wf).is_err());
        assert!(data.file("imported.json").exists());
        std::fs::remove_dir_all(root).unwrap();
    }
}
