//! Removing the temp files a killed `bd` left behind: it never reached the code that deletes them,
//! and nothing else would if the file they were for is not written again.
use crate::store::DataDir;
use std::path::Path;

/// Delete the `<file>.<pid>.tmp` files directly in `dir` whose writer is no longer running.
pub fn dead_temps(dir: &Path) {
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let dead = e
            .file_name()
            .to_str()
            .and_then(writer_pid)
            .is_some_and(gone);
        if dead && e.file_type().is_ok_and(|t| t.is_file()) {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// [`dead_temps`] for the data folder itself, then what a crashed build left in any dictionary's
/// folder, whether or not that dictionary is ever written again.
pub fn data_folder(data: &DataDir) {
    dead_temps(data.path());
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

/// The pid in a name made by [`crate::store::temp_path`].
fn writer_pid(name: &str) -> Option<i32> {
    let (_, pid) = name.strip_suffix(".tmp")?.rsplit_once('.')?;
    pid.parse().ok().filter(|pid| *pid > 0)
}

/// True only if the system says no process has this pid.
fn gone(pid: i32) -> bool {
    // SAFETY: Signal 0 sends nothing; it only asks whether the positive pid names a process.
    let status = unsafe { libc::kill(pid, 0) };
    status != 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
}
