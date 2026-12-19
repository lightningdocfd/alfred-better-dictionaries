//! `bd setup`: first-run import of Apple's built-in dictionary and thesaurus.
use crate::import::{import, Objects};
use crate::store::{imported_ids, DataDir, Job};
use crate::{dict, ui};
use anyhow::{bail, Result};
use std::path::Path;

/// Import the built-in dictionaries, holding the setup lock while it runs; no workflow objects.
/// A second run while one is active returns at once.
pub fn run(data: &DataDir, wf_dir: &Path) -> Result<()> {
    let Some(_running) = Job::Setup.acquire(data)? else {
        return Ok(());
    };
    let _ = std::fs::remove_file(Job::Setup.failed_path(data));
    let r = import_builtin(data, wf_dir);
    if let Err(e) = &r {
        let _ = std::fs::write(Job::Setup.failed_path(data), format!("{e}"));
        ui::log_line(data, &format!("SETUP ERROR: {e:?}"));
        // a user who already has dictionaries gets no repeated pop-up on each retry
        if imported_ids(data).map_or(true, |ids| ids.is_empty()) {
            ui::notify(data, "Setup failed", &format!("{e}"));
        }
    }
    r
}

fn import_builtin(data: &DataDir, wf_dir: &Path) -> Result<()> {
    let found = dict::builtin_paths();
    if found.is_empty() {
        bail!("No built-in dictionary found. Open Dictionary.app > Settings and tick New Oxford American Dictionary and the Thesaurus, then try again (or .dict-import another)");
    }
    let have = imported_ids(data)?;
    let mut failed = vec![];
    for (path, id) in &found {
        if have.contains(id) {
            continue;
        }
        if let Err(e) = import(data, wf_dir, path, Objects::Skip) {
            ui::log_line(data, &format!("ERROR importing {id}: {e:?}"));
            failed.push(format!("{id}: {e}"));
        }
    }
    if !failed.is_empty() {
        bail!("{}", failed.join("; "));
    }
    std::fs::write(data.file("setup.done"), "")?;
    ui::notify(
        data,
        "Dictionary and thesaurus ready",
        "just type: lookup <word>",
    );
    Ok(())
}
