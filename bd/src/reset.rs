//! `bd factory-reset`: forget every import and restore the workflow's original `info.plist`.
use crate::pkg::keep_copy;
use crate::store::{
    copy_atomic, is_lock_file, try_own_data, write_atomic_with, DataDir, Durability, Job,
};
use crate::{cache, env, graph};
use anyhow::{bail, Context, Result};
use plist::{Dictionary, Value};
use std::io::Write;
use std::path::{Path, PathBuf};

/// The canonical data folder if it is safe to delete: the folder named for this workflow's bundle
/// id (from `wf_dir`'s plist) directly inside `alfred`, Alfred's `Workflow Data` folder (not
/// merely one of that name, such as in a backup), so never another workflow's data, that shared
/// folder itself, `$HOME` or the filesystem root.
fn checked_target(data: &DataDir, wf_dir: &Path, alfred: &Path) -> Result<PathBuf> {
    let path = data
        .path()
        .canonicalize()
        .with_context(|| format!("resolving {}", data.path().display()))?;
    // a relative `alfred` (an empty `HOME`) would be resolved against the working directory
    let parent_ok = alfred.is_absolute()
        && alfred
            .canonicalize()
            .is_ok_and(|a| path.parent() == Some(a.as_path()));
    if !parent_ok {
        bail!(
            "refusing to delete {}: not a folder inside {}",
            path.display(),
            alfred.display()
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

/// Write the live plist to `original` without the objects of imported dictionaries: a reset
/// deletes their data, so it must not restore their shortcuts.
fn save_baseline(live: &Path, original: &Path) -> Result<()> {
    if let Ok(mut graph) = graph::Graph::load(live) {
        if graph.remove_dictionaries() {
            return graph::write_plist(original, &Value::Dictionary(graph.root));
        }
    }
    copy_atomic(live, original)
}

/// Save the workflow plist on first run (if `create`), or replace a reset backup that is obsolete
/// or that a reset would refuse as damaged (the latter is first kept as
/// `info.plist.orig.damaged`).
pub fn save_original(wf_dir: &Path, create: bool) -> Result<()> {
    let _wf = graph::lock_workflow(wf_dir)?;
    let live = wf_dir.join("info.plist");
    let original = wf_dir.join("info.plist.orig");
    if !original.is_file() {
        if create {
            save_baseline(&live, &original)?;
        }
        return Ok(());
    }
    // a failed read may pass, so only a backup that was read is ever replaced
    let Ok(bytes) = std::fs::read(&original) else {
        return Ok(());
    };
    let saved = Value::from_reader(std::io::Cursor::new(bytes))
        .ok()
        .and_then(Value::into_dictionary);
    let owner = saved
        .as_ref()
        .and_then(|saved| saved.get("bundleid")?.as_string());
    let usable = owner.is_some()
        && saved
            .as_ref()
            .is_some_and(|saved| has_required_graph(saved) == Some(true));
    let old = |saved| !has_lookup_ui(saved) || references_retired_runtime(saved);
    if usable && !saved.as_ref().is_some_and(old) {
        return Ok(());
    }
    let current = graph::Graph::load(&live)?;
    if current.has_object(graph::LOOKUP_UI)
        && owner
            .is_none_or(|id| current.root.get("bundleid").and_then(Value::as_string) == Some(id))
        && has_required_graph(&current.root) == Some(true)
        && !references_retired_runtime(&current.root)
    {
        if !usable {
            copy_atomic(&original, &wf_dir.join("info.plist.orig.damaged"))?;
        }
        save_baseline(&live, &original)?;
    }
    Ok(())
}

/// Put the original workflow plist back (keeping the current one as `info.plist.bkp`, or `.bkp-2`,
/// `.bkp-3`, … so that no earlier backup is overwritten), then empty the data folder. Refuses while
/// a setup, upgrade or import is running; the plist is replaced first so a failure there deletes
/// nothing, and lock files stay so their holders keep excluding each other.
pub fn run(data: &DataDir, wf_dir: &Path, alfred: &Path) -> Result<()> {
    let target = checked_target(data, wf_dir, alfred)?;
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
    // lookups do not hold the data lock: wait for their page writes and pruning
    let _cache = cache::lock_for_removal(data)?;
    {
        let _wf = graph::lock_workflow(wf_dir)?;
        let plist = wf_dir.join("info.plist");
        let live = graph::Graph::load(&plist)?;
        let bundle_id = live
            .root
            .get("bundleid")
            .and_then(Value::as_string)
            .context("the live plist has no bundleid")?;
        let restored = checked_original(&original, bundle_id, live.has_object(graph::LOOKUP_UI))?;
        keep_copy(&plist, "bkp")?;
        write_atomic_with(&plist, Durability::Sync, |w| Ok(w.write_all(&restored)?))?;
    }
    clear_except_locks(&target)
}

/// The bytes of the original plist after checking its identity and essential wiring.
fn checked_original(path: &Path, bundle_id: &str, needs_ui: bool) -> Result<Vec<u8>> {
    let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    let damaged = || {
        format!(
            "{} is damaged; nothing was deleted. Delete that file, run .dict-import to save it \
             again, then retry",
            path.display()
        )
    };
    let value = plist::Value::from_reader(std::io::Cursor::new(graph::without_cdata(&bytes)))
        .with_context(damaged)?;
    let root = value.as_dictionary().with_context(damaged)?;
    if root.get("bundleid").and_then(Value::as_string) != Some(bundle_id)
        || !has_required_graph(root).unwrap_or(false)
    {
        bail!("{}", damaged());
    }
    if references_retired_runtime(root) || (needs_ui && !has_lookup_ui(root)) {
        bail!(
            "{} is from an older workflow; nothing was deleted",
            path.display()
        );
    }
    Ok(bytes)
}

fn has_lookup_ui(root: &Dictionary) -> bool {
    graph::objects(root)
        .any(|object| object.get("uid").and_then(Value::as_string) == Some(graph::LOOKUP_UI))
}

fn references_retired_runtime(root: &Dictionary) -> bool {
    graph::objects(root)
        .filter_map(|object| object.get("config")?.as_dictionary())
        .flat_map(|config| {
            ["script", "scriptfile", "path", "sourcefile", "openwith"]
                .into_iter()
                .filter_map(|key| config.get(key)?.as_string())
        })
        .flat_map(|value| {
            value.split(|c: char| !(c.is_alphanumeric() || matches!(c, '.' | '_' | '-')))
        })
        .any(|word| {
            matches!(word, "text-view" | "cocoadialog.app") || crate::pkg::OBSOLETE.contains(&word)
        })
}

fn has_required_graph(root: &Dictionary) -> Option<bool> {
    let objects = root.get("objects")?.as_array()?;
    let connections = root.get("connections")?.as_dictionary()?;
    let object = |uid, kind| {
        let mut matches = objects
            .iter()
            .filter_map(Value::as_dictionary)
            .filter(|o| o.get("uid").and_then(Value::as_string) == Some(uid));
        let o = matches.next()?;
        (matches.next().is_none() && o.get("type")?.as_string()? == kind)
            .then(|| o.get("config")?.as_dictionary())
            .flatten()
    };
    let wired = |source, dest| {
        connections.get(source)?.as_array().map(|edges| {
            edges.iter().filter_map(Value::as_dictionary).any(|edge| {
                edge.get("destinationuid").and_then(Value::as_string) == Some(dest)
                    && edge.get("modifiers").and_then(Value::as_signed_integer) == Some(0)
                    && (source != graph::LOOKUP_DISPATCH || !edge.contains_key("sourceoutputuid"))
            })
        })
    };
    let nonempty = |config: &Dictionary, key| {
        config
            .get(key)
            .and_then(Value::as_string)
            .is_some_and(|s| !s.trim().is_empty())
    };
    let runnable = |config: &Dictionary| match config.get("type").and_then(Value::as_signed_integer)
    {
        Some(8) => nonempty(config, "scriptfile"),
        Some(_) => nonempty(config, "script"),
        None => false,
    };
    let lookup = graph::LOOKUP_INPUT;
    let opener = graph::LOOKUP_OPENER;
    let reset = graph::RESET_KEYWORD;
    let action = graph::RESET_ACTION;
    // a script filter with a confirmation row; a plain keyword in a backup no upgrade has patched
    let reset_config = object(reset, graph::SCRIPT_FILTER)
        .filter(|config| runnable(config))
        .or_else(|| object(reset, graph::KEYWORD))?;
    object(opener, "alfred.workflow.action.openfile")?;
    let lookup_usable = if let Some(config) = object(lookup, graph::KEYWORD) {
        let ui = graph::LOOKUP_UI;
        let dispatch = graph::LOOKUP_DISPATCH;
        let ui_config = object(ui, "alfred.workflow.userinterface.alfredui")?;
        object(dispatch, "alfred.workflow.utility.conditional")?;
        nonempty(config, "keyword")
            && nonempty(ui_config, "path")
            && wired(lookup, ui)?
            && wired(ui, dispatch)?
            && wired(dispatch, opener)?
    } else {
        let config = object(lookup, graph::SCRIPT_FILTER)?;
        nonempty(config, "keyword") && runnable(config) && wired(lookup, opener)?
    };
    Some(
        lookup_usable
            && nonempty(reset_config, "keyword")
            && runnable(object(action, "alfred.workflow.action.script")?)
            && wired(reset, action)?,
    )
}

#[cfg(test)]
mod backup_tests;

#[cfg(test)]
mod tests;
