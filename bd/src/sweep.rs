//! Removing the temp files a killed `bd` left behind: it never reached the code that deletes them,
//! and nothing else would if the file they were for is not written again.
use crate::pkg;
use crate::store::{sibling, DataDir};
use std::path::Path;

/// The files in the data folder itself that are written through a temp file.
const DATA_FILES: &[&str] = &["imported.json", "setup.tried", "migrate.tried"];

/// Delete the `<file>.<pid>.tmp` files directly in `dir` whose writer is no longer running, only
/// for the files `ours` says bd writes there: anyone else may use that shape of name.
fn dead_temps(dir: &Path, ours: impl Fn(&str) -> bool) {
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let dead = e
            .file_name()
            .to_str()
            .and_then(temp_of)
            .is_some_and(|(file, pid)| ours(file) && gone(pid));
        if dead && e.file_type().is_ok_and(|t| t.is_file()) {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// Clear what a killed editor or upgrade left in the workflow folder; callers hold the workflow
/// lock, so no upgrade is staging the UI. The previous UI (`.old`) is kept for it to recover.
pub fn workflow_folder(wf_dir: &Path) {
    dead_temps(wf_dir, is_workflow_file);
    let staged = sibling(&wf_dir.join(pkg::UI_DIR), "new");
    if std::fs::symlink_metadata(&staged).is_ok_and(|m| m.is_dir()) {
        let _ = std::fs::remove_dir_all(staged);
    }
}

/// True for a file bd writes in the workflow folder, backups included.
fn is_workflow_file(name: &str) -> bool {
    let backed_up = [pkg::PLIST, "info.plist.orig"]
        .iter()
        .chain(pkg::USER_EDITABLE);
    name == "bd"
        || name == "info.plist.orig"
        || name == "info.plist.bkp"
        || pkg::FILES.contains(&name)
        // an older bd's upgrade wrote some of these
        || pkg::OBSOLETE.contains(&name)
        || backed_up.into_iter().any(|file| {
            name.strip_prefix(file)
                .is_some_and(|rest| rest.starts_with(".pre-"))
        })
}

/// [`dead_temps`] for the data folder itself, then what a crashed build left in any dictionary's
/// folder, whether or not that dictionary is ever written again.
pub fn data_folder(data: &DataDir) {
    dead_temps(data.path(), |file| DATA_FILES.contains(&file));
    for e in std::fs::read_dir(data.path())
        .into_iter()
        .flatten()
        .flatten()
    {
        if e.file_type().is_ok_and(|t| t.is_dir()) {
            if let Some(id) = e.file_name().to_str() {
                crate::pack::sweep_temps(data, id);
            }
        }
    }
}

/// The file and writer's pid in a name made by [`crate::store::temp_path`].
pub fn temp_of(name: &str) -> Option<(&str, i32)> {
    let (file, pid) = name.strip_suffix(".tmp")?.rsplit_once('.')?;
    let pid = pid.parse().ok().filter(|pid| *pid > 0)?;
    Some((file, pid))
}

/// True only if the system says no process has this pid.
pub fn gone(pid: i32) -> bool {
    // SAFETY: Signal 0 sends nothing; it only asks whether the positive pid names a process.
    let status = unsafe { libc::kill(pid, 0) };
    status != 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
}
