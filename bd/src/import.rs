//! `bd import`: bring one Apple dictionary into the data folder and, optionally, the workflow.
use crate::graph::{self, Graph};
use crate::store::{has_namesake, import_id, imported_dicts, register_import, share_data, DataDir};
use crate::{appledict, dict, migrate, pack, ui};
use anyhow::{bail, Context, Result};
use std::cell::LazyCell;
use std::path::Path;

/// Whether an import also gives the dictionary its own keyword and hotkey in the workflow.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Objects {
    Create,
    Skip,
}

/// Import the dictionary at `dict_path`; the same source is rebuilt in place. Returns the
/// line that says what was imported.
/// Holds the data folder shared throughout, so a factory reset never runs halfway through.
pub fn import(data: &DataDir, wf_dir: &Path, dict_path: &Path, objects: Objects) -> Result<String> {
    import_with_paths(data, wf_dir, dict_path, objects, dict::all_paths)
}

pub(crate) fn import_with_paths(
    data: &DataDir,
    wf_dir: &Path,
    dict_path: &Path,
    objects: Objects,
    installed: impl FnOnce() -> Vec<std::path::PathBuf>,
) -> Result<String> {
    let _writing = share_data(data)?;
    let info = dict::read_info(dict_path)?;
    let name = dict::name_of(&info);
    let written = dict::written_name_of(&info);
    if dict::is_impostor(&info, dict_path) {
        bail!("{name} claims to be one of Apple's built-in dictionaries but macOS did not install it; nothing was imported");
    }
    let installed = LazyCell::new(installed);
    let namesake = || has_namesake(&info, dict_path, &installed);
    let source = dict::source_of(&info, dict_path)?;
    let body = dict::body_path(dict_path).context("no Body.data in dictionary")?;

    ui::notify(data, &format!("Importing {name}"), "reading dictionary…");
    let definitions = appledict::definitions(&body)?;
    let total = definitions.len();
    let words = pack::group_by_title(definitions);
    let skipped = total - words.iter().map(|(_, defs)| defs.len()).sum::<usize>();
    if skipped > 0 {
        ui::log_line(
            data,
            &format!("{name}: {skipped} entries without a title were skipped"),
        );
    }
    // an import with nothing in it would replace a working dictionary with an empty one
    if words.is_empty() {
        bail!("{name} has no definitions; nothing was imported");
    }
    let mut id = import_id(data, &info, dict_path, namesake)?;
    // the same title alone could be another dictionary than the one kept from an older bd
    if migrate::differs_from_adopted(data, &id, &words)? {
        let own = dict::id_of(&info, dict_path);
        if own.eq_ignore_ascii_case(&id) {
            bail!("'{name}' maps to storage id '{id}', already used by another dictionary; nothing was imported");
        }
        id = own;
    }
    // found out before publishing, so a workflow that cannot take the keyword changes nothing
    if objects == Objects::Create {
        with_workflow_objects(data, &wf_dir.join("info.plist"), &name, &id)?;
    }
    // An entry recorded in an earlier form (or with no source) is claimed unless another installed
    // bundle has the same id: then only a unique, unchanged name takes it. A renamed folder, such
    // as a new edition's, takes the entry, under any name, once the recorded bundle is gone. With
    // no identifier only the name tells which bundle it was, so the name must be unchanged and no
    // installed one may share it.
    let may_claim = |recorded: Option<&str>, title: Option<&str>| {
        let title_matches = title.is_some_and(|t| t == written);
        let renamed = recorded.filter(|r| dict::is_renamed_source(&info, dict_path, r));
        if renamed.is_none()
            && recorded.is_some_and(|r| !dict::is_earlier_source(&info, dict_path, r))
        {
            return false;
        }
        // moved or renamed without an identifier: only the name tells which bundle it was
        if let Some(recorded) = recorded.filter(|_| dict::is_unidentified(&info)) {
            if !title_matches || namesake() {
                return false;
            }
            // one moved under the same folder name competes by id too, as below
            if !dict::is_earlier_source(&info, dict_path, recorded) {
                return true;
            }
        }
        // A numbered id is no bundle's own, so rivals are those with this one's folder-derived
        // id. The shared `dict` entry belongs to no folder, so only that very id competes for it.
        let own = if id == dict::UNIDENTIFIED_ID {
            id.clone()
        } else {
            dict::id_of(&info, dict_path)
        };
        // a bundle imported from outside the dictionary folders is looked for beside this one
        let beside = renamed.and_then(|r| dict::old_bundle_beside(dict_path, r));
        let others: Vec<(String, plist::Dictionary)> = installed
            .iter()
            .chain(beside.iter())
            .filter_map(|path| {
                let info = dict::read_info(path).ok()?;
                let other = dict::source_of(&info, path).ok()?;
                (dict::id_of(&info, path) == own && other != source).then_some((other, info))
            })
            .collect();
        if let Some(recorded) = renamed.filter(|_| !dict::is_unidentified(&info)) {
            return others.iter().all(|(other, _)| other != recorded);
        }
        // beside other bundles of this id, only the one bundle the title names may claim it
        others.is_empty()
            || title_matches
                && title.is_some_and(|t| others.iter().all(|(_, o)| dict::written_name_of(o) != t))
    };
    // publishing replaces the index that may be the only sign of an older --keep-backup
    crate::migrate::remember_earlier_keep(data)?;
    let (n, added) = pack::pack_import(data, &id, words, |publish| {
        register_import(data, &name, written, &id, &source, may_claim, publish)
    })?;

    // the dictionary is published by now, so a failure here must not be reported as a failed import
    let wired = match objects {
        Objects::Create => save_workflow_objects(data, wf_dir, &name, &id),
        Objects::Skip => Ok(false),
    };
    let title = if added {
        format!("Imported {name}")
    } else {
        format!("Re-imported {name}")
    };
    let mut detail = format!("{n} entries");
    if skipped > 0 {
        detail += &format!(", {skipped} entries without a readable title skipped");
    }
    match wired {
        Ok(true) if !added => detail += " (workflow updated)",
        Ok(false) if !added => detail += " (already in the workflow)",
        Ok(_) => {}
        Err(e) => {
            ui::log_line(data, &format!("ERROR (workflow, {name}): {e:?}"));
            // `.dict-import` does not offer a built-in dictionary again just for its keyword
            let retry = if dict::is_builtin(&id) {
                ""
            } else {
                "; run .dict-import again"
            };
            let why = format!("{e:#}").replace('\n', " ");
            detail += &format!(", but the workflow could not be updated: {why}{retry}");
        }
    }
    ui::notify(data, &title, &detail);
    Ok(format!("{title}: {detail}"))
}

/// Add or repair the dictionary's workflow objects; false if there was nothing to change, in
/// which case a folder that cannot be written to is no error.
fn save_workflow_objects(data: &DataDir, wf_dir: &Path, name: &str, id: &str) -> Result<bool> {
    let plist = wf_dir.join("info.plist");
    // unlocked: the plist is replaced whole, and locking writes to the folder. A factory reset
    // can remove the objects after this returns, with or without a lock around the read.
    if with_workflow_objects(data, &plist, name, id)?.is_none() {
        // taking the lock clears what a killed editor left; best effort, as nothing needs saving
        let _ = graph::lock_workflow(wf_dir);
        return Ok(false);
    }
    // two imports at once must not both load, edit and save the same plist
    let _wf_lock = graph::lock_workflow(wf_dir)?;
    let Some(wf) = with_workflow_objects(data, &plist, name, id)? else {
        return Ok(false);
    };
    wf.save()?;
    Ok(true)
}

/// Prepare the dictionary's graph changes if the workflow has no working search for it.
fn with_workflow_objects(
    data: &DataDir,
    plist: &Path,
    name: &str,
    id: &str,
) -> Result<Option<Graph>> {
    let mut wf = Graph::load(plist)?;
    if wf.has_search_for(id) {
        return Ok(None);
    }
    let namesakes: Vec<String> = imported_dicts(data)?
        .into_iter()
        .filter(|other| other.title == name && other.id != id)
        .map(|other| other.id)
        .collect();
    add_workflow_objects(&mut wf, name, id, &namesakes)?;
    Ok(Some(wf))
}

/// Repair the existing argument, or add one and wire the dictionary's triggers to it.
/// `namesakes` are the ids of other imported dictionaries called `name`.
fn add_workflow_objects(wf: &mut Graph, name: &str, id: &str, namesakes: &[String]) -> Result<()> {
    for (uid, what) in [
        (graph::LOOKUP_UI, "lookup interface"),
        (graph::LOOKUP_OPENER, "object that opens definitions"),
    ] {
        if !wf.has_object(uid) {
            bail!(
                "the workflow's {what} is missing; reinstall the workflow (imported data is kept)"
            );
        }
    }
    if wf.repair_dictionary_argument(id)? {
        return Ok(());
    }
    // an argument deleted by hand leaves its triggers, with the user's keyword and hotkey on them
    let kinds = [graph::KEYWORD, graph::HOTKEY, graph::FALLBACK];
    let mut orphans = kinds.map(|kind| wf.orphaned_triggers(kind, name));
    // triggers carry the name, not the id: where some may be a namesake's, take none
    if !namesakes.is_empty()
        && (orphans.iter().any(|found| found.len() > 1)
            || namesakes.iter().any(|other| !wf.has_search_for(other)))
    {
        orphans = Default::default();
    }
    let title = format!("search {name}");
    let (argument, mut y) = wf.add_dictionary_argument(id)?;
    if let Some(row) = orphans.iter().flatten().find_map(|uid| wf.ypos(uid)) {
        y = row;
        wf.set_pos(&argument, "ypos", y)?;
    }
    for (kind, old) in kinds.into_iter().zip(orphans) {
        if !old.is_empty() {
            for uid in old {
                wf.reconnect(&uid, &argument)?;
            }
            continue;
        }
        let (uid, x) = match kind {
            graph::KEYWORD => (wf.new_keyword(&title, name)?, 370),
            graph::HOTKEY => (wf.new_hotkey(name)?, 30),
            _ => (wf.new_fallback(name, &title)?, 200),
        };
        wf.set_pos(&uid, "xpos", x)?;
        wf.set_pos(&uid, "ypos", y)?;
        wf.connect(&uid, &argument, 0, None)?;
    }
    Ok(())
}

/// Add one dictionary's objects to the workflow at `plist` and save it.
#[cfg(test)]
pub fn create_workflow_objects(plist: &Path, name: &str, id: &str) -> Result<()> {
    let mut wf = Graph::load(plist)?;
    add_workflow_objects(&mut wf, name, id, &[])?;
    wf.save()
}

#[cfg(test)]
mod tests;
