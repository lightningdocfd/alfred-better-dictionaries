//! Installing files and folders into a workflow, and backing up the ones they replace.
use crate::store::{copy_atomic, sibling};
use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};

/// Copy a file or directory tree, recreating symlinks rather than following them.
pub(super) fn copy_recursive(from: &Path, to: &Path) -> Result<()> {
    let meta =
        std::fs::symlink_metadata(from).with_context(|| format!("reading {}", from.display()))?;
    if meta.file_type().is_symlink() {
        let target = std::fs::read_link(from)?;
        std::os::unix::fs::symlink(target, to)
            .with_context(|| format!("linking {}", to.display()))?;
    } else if meta.is_dir() {
        std::fs::create_dir_all(to)?;
        for e in std::fs::read_dir(from)? {
            let e = e?;
            copy_recursive(&e.path(), &to.join(e.file_name()))?;
        }
    } else {
        std::fs::copy(from, to).with_context(|| format!("copying {}", from.display()))?;
    }
    Ok(())
}

pub(super) fn remove_entry(path: &Path) -> std::io::Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => std::fs::remove_dir_all(path),
        Ok(_) => std::fs::remove_file(path),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

/// Stage the complete directory beside its destination before publishing it.
pub(super) fn replace_dir(from: &Path, to: &Path) -> Result<()> {
    let new = sibling(to, "new");
    let old = sibling(to, "old");
    // Recover the prior copy if an earlier attempt stopped between renames.
    if std::fs::symlink_metadata(to).is_err() && std::fs::symlink_metadata(&old).is_ok() {
        std::fs::rename(&old, to).with_context(|| format!("restoring {}", to.display()))?;
    }
    remove_entry(&new)?;
    remove_entry(&old)?;
    let install = || -> Result<()> {
        copy_recursive(from, &new)?;
        if std::fs::symlink_metadata(to).is_ok() {
            swap_dir(&new, to, &old)?;
        } else {
            std::fs::rename(&new, to)?;
        }
        Ok(())
    };
    let result = install().with_context(|| format!("installing {}", to.display()));
    let cleanup = remove_entry(&new);
    result?;
    cleanup?;
    Ok(())
}

#[cfg(target_os = "macos")]
fn swap_dir(new: &Path, to: &Path, old: &Path) -> std::io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let from = std::ffi::CString::new(new.as_os_str().as_bytes())?;
    let dest = std::ffi::CString::new(to.as_os_str().as_bytes())?;
    // SAFETY: Both paths are valid NUL-terminated strings.
    let status = unsafe { libc::renamex_np(from.as_ptr(), dest.as_ptr(), libc::RENAME_SWAP) };
    let swapped = if status == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    };
    or_two_renames(swapped, new, to, old)
}

#[cfg(not(target_os = "macos"))]
use two_renames as swap_dir;

/// Fall back to two renames when the volume cannot swap (exFAT, SMB and the like).
#[cfg(any(target_os = "macos", test))]
pub(super) fn or_two_renames(
    swapped: std::io::Result<()>,
    new: &Path,
    to: &Path,
    old: &Path,
) -> std::io::Result<()> {
    // ENOTSUP is what renamex_np(2) documents; EOPNOTSUPP is a separate errno on Darwin (the
    // same one on Linux, so not an or-pattern); EINVAL covers a rejected flag.
    const CANNOT_SWAP: [i32; 3] = [libc::ENOTSUP, libc::EOPNOTSUPP, libc::EINVAL];
    match swapped {
        Err(e) if e.raw_os_error().is_some_and(|c| CANNOT_SWAP.contains(&c)) => {
            two_renames(new, to, old)
        }
        other => other,
    }
}

/// Replace `to` with `new` by way of `old`, from which `replace_dir` recovers after a crash.
fn two_renames(new: &Path, to: &Path, old: &Path) -> std::io::Result<()> {
    std::fs::rename(to, old)?;
    if let Err(e) = std::fs::rename(new, to) {
        let _ = std::fs::rename(old, to);
        return Err(e);
    }
    remove_entry(old)
}

/// Copy `file` to `<file>.<tag>`, or to `<file>.<tag>-2`, `-3`, … when that name is occupied;
/// a readable regular file with the same contents is reused. A symlink (even a dangling one),
/// a folder or an unreadable file only occupies its name. Returns the backup's path.
pub(crate) fn keep_copy(file: &Path, tag: &str) -> Result<PathBuf> {
    let current = std::fs::read(file).with_context(|| format!("reading {}", file.display()))?;
    for n in 1..=1000u32 {
        let name = if n == 1 {
            tag.to_string()
        } else {
            format!("{tag}-{n}")
        };
        let bak = sibling(file, &name);
        match std::fs::symlink_metadata(&bak) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                copy_atomic(file, &bak)?;
                return Ok(bak);
            }
            Err(e) => return Err(e).with_context(|| format!("checking {}", bak.display())),
            // not followed: a link to `file` itself would be no copy of it
            Ok(meta) if meta.is_file() && std::fs::read(&bak).is_ok_and(|b| b == current) => {
                return Ok(bak);
            }
            Ok(_) => {}
        }
    }
    bail!("no free backup name for {}", file.display())
}
