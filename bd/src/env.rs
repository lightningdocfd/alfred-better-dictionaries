//! Where the workflow lives and where its data goes, from the environment Alfred sets.
use crate::store::DataDir;
use anyhow::{Context, Result};
use std::path::{Path, PathBuf};

/// Directory holding `info.plist`, the helper scripts and the `bd` binary itself.
pub fn workflow_dir() -> PathBuf {
    if let Ok(d) = std::env::var("BD_WORKFLOW_DIR") {
        return PathBuf::from(d);
    }
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."))
}

/// The data folder: `alfred_workflow_data` if set and not empty, else Alfred's standard place
/// for this workflow's bundle id. Created if missing.
pub fn data_dir(wf_dir: &Path) -> Result<DataDir> {
    if let Some(d) = std::env::var("alfred_workflow_data")
        .ok()
        .filter(|d| !d.is_empty())
    {
        return DataDir::create(d);
    }
    let id = bundle_id(&wf_dir.join("info.plist"))?;
    DataDir::create(alfred_data_parent()?.join(id))
}

/// Alfred keeps each workflow's data in `<this folder>/<bundle id>`.
pub fn alfred_data_parent() -> Result<PathBuf> {
    let home = std::env::var("HOME").context("HOME is not set")?;
    Ok(Path::new(&home).join("Library/Application Support/Alfred/Workflow Data"))
}

/// The `bundleid` of the workflow plist at `plist`.
pub fn bundle_id(plist: &Path) -> Result<String> {
    let info =
        plist::Value::from_file(plist).with_context(|| format!("reading {}", plist.display()))?;
    info.as_dictionary()
        .and_then(|d| d.get("bundleid"))
        .and_then(|v| v.as_string())
        .map(String::from)
        .with_context(|| format!("{} has no bundleid", plist.display()))
}
