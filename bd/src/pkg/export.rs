//! `bd package`: the release-ready workflow folder.
use super::files::copy_recursive;
use super::objects::{dict, remove_objects};
use super::{check_sources, FILES, PLIST};
use crate::graph;
use anyhow::{bail, Context, Result};
use plist::Value;
use std::path::{Component, Path, PathBuf};

/// Written into every folder `bd package` builds; only a folder holding it may be emptied by a
/// later build (an installed workflow also has `info.plist` and `bd`). Not part of the export.
pub const PACKAGE_MARKER: &str = ".bd-package";

/// Strip local objects, clear the variable export exclusions, and embed the README.
fn make_export_ready(wf: &mut Value, readme: &str) -> Result<()> {
    let root = dict(wf)?;
    root.insert("variablesdontexport".into(), Value::Array(vec![]));
    let local: Vec<String> = root
        .get("uidata")
        .and_then(Value::as_dictionary)
        .context("uidata")?
        .iter()
        .filter(|(_, d)| {
            d.as_dictionary()
                .is_some_and(|d| d.contains_key("noexport"))
        })
        .map(|(k, _)| k.clone())
        .collect();
    remove_objects(root, &local.iter().map(String::as_str).collect::<Vec<_>>());
    root.insert("readme".into(), Value::String(readme.into()));
    Ok(())
}

/// Whether `out` goes back up (`..`) from a folder that does not exist. It cannot be resolved until
/// the build creates that folder, and may then name any existing one.
fn climbs_out_of_missing(out: &Path) -> bool {
    let mut prefix = PathBuf::new();
    out.components()
        .skip_while(|c| {
            prefix.push(c);
            prefix.exists()
        })
        .any(|c| c == Component::ParentDir)
}

/// Fail unless `out` may be emptied for a package build: it must not hold the checkout, and an
/// existing non-empty folder must be an earlier build (it holds [`PACKAGE_MARKER`]). Returns whether
/// `out` exists, for [`empty_out`].
pub(super) fn check_package_out(repo: &Path, out: &Path) -> Result<bool> {
    let repo = repo
        .canonicalize()
        .with_context(|| format!("resolving {}", repo.display()))?;
    // an empty path fails to resolve, but joining a file name to it names the current folder
    if out.as_os_str().is_empty() {
        bail!("refusing to package into an empty path");
    }
    let out_c = match out.canonicalize() {
        Ok(out_c) => out_c,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if climbs_out_of_missing(out) {
                bail!(
                    "refusing to package into {}: `..` follows a folder that does not exist",
                    out.display()
                );
            }
            return Ok(false);
        }
        // not known to be missing, so it may be a folder that must not be emptied
        Err(e) => return Err(e).with_context(|| format!("emptying {}", out.display())),
    };
    if repo.starts_with(&out_c) {
        bail!(
            "refusing to package into {}: it holds the repository",
            out.display()
        );
    }
    let empty = std::fs::read_dir(&out_c)
        .with_context(|| format!("reading {}", out.display()))?
        .next()
        .is_none();
    if !empty && !out_c.join(PACKAGE_MARKER).is_file() {
        bail!(
            "refusing to empty {}: it is not an earlier workflow build (no {PACKAGE_MARKER})",
            out.display()
        );
    }
    Ok(true)
}

/// Make `out` an empty folder. Only one that `existed` when checked is removed first: a path
/// reported missing was never checked, and may name another folder by now.
pub(super) fn empty_out(out: &Path, existed: bool) -> Result<()> {
    if existed {
        match std::fs::remove_dir_all(out) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                return Err(e).with_context(|| format!("emptying {}", out.display()));
            }
            _ => {}
        }
        // not `create_dir`: in `build/../build`, creating the parents creates `out` itself
        return std::fs::create_dir_all(out).with_context(|| format!("creating {}", out.display()));
    }
    if let Some(parent) = out.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
    }
    // fails if anything is there, so what appeared since the check is never built into
    std::fs::create_dir(out).with_context(|| format!("creating {}", out.display()))
}

/// `bd package <repo> <out_dir>`: `<out_dir>` becomes the exportable workflow folder.
pub fn package(repo: &Path, out: &Path) -> Result<()> {
    let existed = check_package_out(repo, out)?;
    check_sources(repo)?;
    empty_out(out, existed)?;
    std::fs::write(out.join(PACKAGE_MARKER), "")?;
    for f in FILES {
        copy_recursive(&repo.join(f), &out.join(f))?;
    }
    std::fs::copy(std::env::current_exe()?, out.join("bd"))?;
    let plist_path = out.join(PLIST);
    let mut wf = graph::read_plist(&plist_path)?;
    make_export_ready(&mut wf, &std::fs::read_to_string(repo.join("README.md"))?)?;
    let name = wf
        .as_dictionary()
        .and_then(|d| d.get("name"))
        .and_then(|n| n.as_string())
        .unwrap_or("workflow")
        .to_string();
    graph::write_plist(&plist_path, &wf)?;
    println!("{name}");
    Ok(())
}
