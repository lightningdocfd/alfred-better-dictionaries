//! `bd package` (release-ready workflow folder) and `bd upgrade` (in-place
//! upgrade of an installed workflow), replacing the old Python scripts.
mod export;
mod files;
mod installed;
mod lookup_graph;
mod objects;
mod patch;

pub use export::package;

use crate::graph;
use crate::store::{copy_atomic, sibling};
use anyhow::{bail, Context, Result};
pub(crate) use files::keep_copy;
use files::{remove_entry, replace_dir};
use installed::find_installed;
pub(crate) use objects::{connects_to, remove_objects};
use patch::patched_plist;
use plist::{Dictionary, Value};
use std::path::{Path, PathBuf};

/// Files that make up the workflow (besides `bd` itself).
pub const FILES: &[&str] = &[
    "dict-entry.css",
    "icon.png",
    "info.plist",
    UI_DIR,
    "lookup.sh",
    "README.md",
    "sayipa.sh",
    "search.sh",
    "setup.sh",
];
/// The workflow file whose settings belong to the installed copy; `upgrade` patches it instead of replacing it.
const PLIST: &str = "info.plist";
/// The shared UI is installed as a directory.
const UI_DIR: &str = "lookup.alfredui";
/// Workflow files users are invited to edit (`.dict-css`); upgrade keeps their copy as a backup.
const USER_EDITABLE: &[&str] = &["dict-entry.css"];
/// The workflow's bundle id; `upgrade` refuses a folder holding any other workflow.
const BUNDLE_ID: &str = "mr.pennyworth.betterDicts";
/// Retired workflow files are removed after migration finishes.
pub(crate) const OBSOLETE: &[&str] = &[
    "pyapp",
    "uv",
    "sayipa.py",
    "lib.sh",
    "jq",
    "mkapps.sh",
    "AlfredExtraPane.app",
    "AlfredExtraPane.app.new",
    "AlfredExtraPane.app.old",
    "extra-pane-config.json",
    "extra-pane-config.json.new",
    "extra-pane-config.json.old",
];

fn check_sources(repo: &Path) -> Result<()> {
    let missing: Vec<_> = FILES
        .iter()
        .copied()
        .filter(|f| {
            let path = repo.join(f);
            if *f == UI_DIR {
                let is_regular = |p| std::fs::symlink_metadata(p).is_ok_and(|meta| meta.is_file());
                !std::fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_dir())
                    || !is_regular(path.join("ui.json"))
                    || !is_regular(path.join("ui.sh"))
            } else {
                !path.is_file()
            }
        })
        .collect();
    if !missing.is_empty() {
        bail!(
            "{} is missing {}; nothing was changed",
            repo.display(),
            missing.join(", ")
        );
    }
    Ok(())
}

/// The workflow's About text is the release's README.md, not the source plist's `readme`.
fn set_readme(root: &mut Dictionary, repo: &Path) -> Result<()> {
    let path = repo.join("README.md");
    let readme =
        std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    root.insert("readme".into(), Value::String(readme));
    Ok(())
}

/// `bd upgrade <repo> [workflow_dir]`: refresh every workflow file, then patch the plist (so it
/// never names scripts that are not installed yet). `prepare` runs once the folder is known to
/// be Better Dictionaries and before anything in it changes (a failure there changes nothing);
/// what it returns is handed to `migrate`, which runs after `bd` is installed.
pub fn upgrade<T>(
    repo: &Path,
    dest: Option<&Path>,
    prepare: impl FnOnce(&Path) -> Result<T>,
    migrate: impl FnOnce(&Path, T) -> Result<()>,
) -> Result<()> {
    let dest = match dest {
        Some(d) => d.to_path_buf(),
        None => find_installed().context("Couldn't find the installed workflow; pass its folder (Alfred > Workflows > right-click > Open in Finder).")?,
    };
    if !dest.join(PLIST).exists() {
        bail!("{} has no {PLIST}", dest.display());
    }
    // copying a file onto itself truncates it, so a workflow folder that is the checkout is refused
    if dest.canonicalize()? == repo.canonicalize()? {
        bail!(
            "{} is the repository itself; point upgrade at the installed workflow folder",
            dest.display()
        );
    }
    let found = crate::env::bundle_id(&dest.join(PLIST)).ok();
    if found.as_deref() != Some(BUNDLE_ID) {
        bail!(
            "{} holds another workflow ({}), not Better Dictionaries",
            dest.display(),
            found.as_deref().unwrap_or("no bundle id")
        );
    }
    check_sources(repo)?;
    let mut new = graph::read_plist(&repo.join(PLIST))?;
    // The About text is the README, as in the package a fresh install gets.
    if let Some(root) = new.as_dictionary_mut() {
        set_readme(root, repo)?;
    }
    // `prepare` moves data, so a plist that cannot be patched is found before it
    patched_plists(&dest, &new)?;
    let prepared = prepare(&dest)?;
    let ver = new
        .as_dictionary()
        .and_then(|d| d.get("version"))
        .and_then(|v| v.as_string())
        .unwrap_or("new")
        .to_string();
    println!("Upgrading {} -> {ver}", dest.display());
    // Serialize file installation and graph edits for this workflow.
    let wf_lock = graph::lock_workflow(&dest)?;
    // Patch both plists in memory first, so one that cannot be patched changes nothing.
    let plists = patched_plists(&dest, &new)?;
    for f in FILES.iter().filter(|f| **f != PLIST) {
        let from = repo.join(f);
        let to = dest.join(f);
        if *f == UI_DIR {
            replace_dir(&from, &to)?;
            continue;
        }
        if USER_EDITABLE.contains(f) && to.is_file() && std::fs::read(&to)? != std::fs::read(&from)?
        {
            let bak = keep_copy(&to, &format!("pre-{ver}"))?;
            let kept = bak.file_name().unwrap_or_default().to_string_lossy();
            println!("  {f} replaced; your copy is kept as {kept}");
        }
        copy_atomic(&from, &to)?;
    }
    copy_atomic(&std::env::current_exe()?, &dest.join("bd"))?;
    println!("  installed bd and workflow files");
    for (name, p, patched) in plists {
        let save = || -> Result<()> {
            let bak = sibling(&p, &format!("pre-{ver}"));
            if !bak.exists() {
                copy_atomic(&p, &bak)?;
            }
            patched.as_ref().map_or(Ok(()), graph::Graph::save)
        };
        save().with_context(|| format!("saving {name}; run the upgrade again to finish it"))?;
        println!("  patched {name} (backup: {name}.pre-{ver})");
    }
    drop(wf_lock);
    migrate(&dest, prepared)?;
    let _wf_lock = graph::lock_workflow(&dest)?;
    #[cfg(target_os = "macos")]
    stop_old_pane(&dest)?;
    for name in OBSOLETE {
        let path = dest.join(name);
        remove_entry(&path).with_context(|| format!("removing {}", path.display()))?;
    }
    println!("Done. Existing dictionaries, keywords and hotkeys are untouched.");
    Ok(())
}

/// The workflow's plists as the upgrade will save them: name, path and graph (none if unchanged).
fn patched_plists(
    dest: &Path,
    new: &Value,
) -> Result<Vec<(&'static str, PathBuf, Option<graph::Graph>)>> {
    let mut plists = vec![];
    for name in ["info.plist.orig", PLIST] {
        let p = dest.join(name);
        if p.exists() {
            let patched = patched_plist(&p, new).with_context(|| {
                let mut why = format!("patching {name}; nothing was changed");
                if name != PLIST {
                    let file = p.display();
                    why += &format!(" (if {file} is damaged, delete it and run the upgrade again)");
                }
                why
            })?;
            plists.push((name, p, patched));
        }
    }
    Ok(plists)
}

/// Stop a retired pane only when macOS confirms its executable is inside this workflow.
#[cfg(target_os = "macos")]
fn stop_old_pane(dest: &Path) -> Result<()> {
    let dest = dest.canonicalize()?;
    // SAFETY: A null buffer with zero size asks macOS for the process count.
    let count = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
    if count <= 0 {
        return Ok(());
    }
    let mut pids = vec![0; count as usize + 64];
    let size = libc::c_int::try_from(std::mem::size_of_val(pids.as_slice()))?;
    // SAFETY: The PID buffer is writable for exactly size bytes.
    let filled = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), size) };
    pids.truncate(filled.max(0) as usize);
    for pid in pids.into_iter().filter(|pid| *pid > 0) {
        let Some(exe) = crate::legacy_server::executable_path(pid) else {
            continue;
        };
        if !exe
            .file_name()
            .is_some_and(|name| name == "AlfredExtraPane")
            || !exe.canonicalize().is_ok_and(|path| path.starts_with(&dest))
            || crate::legacy_server::executable_path(pid).as_deref() != Some(&exe)
        {
            continue;
        }
        // SAFETY: The positive PID and its executable path identify the destination's pane.
        let status = unsafe { libc::kill(pid, libc::SIGTERM) };
        if status != 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() != Some(libc::ESRCH) {
                return Err(err).context("stopping the old preview pane");
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
