//! `bd import`: bring one Apple dictionary into the data folder and, optionally, the workflow.
use crate::graph::{self, Graph};
use crate::store::{imported_dicts, register_import, share_data, storage_id, DataDir};
use crate::{appledict, dict, pack, ui};
use anyhow::{bail, Context, Result};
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

fn import_with_paths(
    data: &DataDir,
    wf_dir: &Path,
    dict_path: &Path,
    objects: Objects,
    installed: impl FnOnce() -> Vec<std::path::PathBuf>,
) -> Result<String> {
    let _writing = share_data(data)?;
    let info = dict::read_info(dict_path)?;
    let name = dict::name_of(&info);
    if dict::is_impostor(&info, dict_path) {
        bail!("{name} claims to be one of Apple's built-in dictionaries but macOS did not install it; nothing was imported");
    }
    let id = storage_id(data, &info, dict_path)?;
    let source = dict::source_of(&info, dict_path)?;
    let body = dict::body_path(dict_path).context("no Body.data in dictionary")?;

    // found out before publishing, so a workflow that cannot take the keyword changes nothing
    if objects == Objects::Create {
        with_workflow_objects(data, &wf_dir.join("info.plist"), &name, &id)?;
    }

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
    // An entry recorded in an earlier form (or with no source) is claimed unless another installed
    // bundle has the same id: then only a unique, unchanged name takes it. A renamed folder keeps
    // its entry while the name is unchanged and the recorded bundle is no longer installed.
    let may_claim = |recorded: Option<&str>, title_matches: bool| {
        let renamed = recorded.filter(|r| title_matches && dict::is_renamed_source(&info, r));
        if renamed.is_none()
            && recorded.is_some_and(|r| !dict::is_earlier_source(&info, dict_path, r))
        {
            return false;
        }
        let others: Vec<(String, String)> = installed()
            .into_iter()
            .filter_map(|path| {
                let info = dict::read_info(&path).ok()?;
                let other = dict::source_of(&info, &path).ok()?;
                (dict::id_of(&info, &path) == id && other != source)
                    .then(|| (other, dict::name_of(&info)))
            })
            .collect();
        if let Some(recorded) = renamed {
            return others.iter().all(|(other, _)| other != recorded);
        }
        match others.split_first() {
            None => true,
            Some(((_, first), rest)) => {
                title_matches && *first != name && rest.iter().all(|(_, n)| *n != name)
            }
        }
    };
    let (n, added) = pack::pack_import(data, &id, words, |publish| {
        register_import(data, &name, &id, &source, may_claim, publish)
    })?;

    let mut repaired = false;
    if objects == Objects::Create {
        // two imports at once must not both load, edit and save the same plist
        let _wf_lock = graph::lock_workflow(wf_dir)?;
        let plist = wf_dir.join("info.plist");
        if let Some(wf) = with_workflow_objects(data, &plist, &name, &id)? {
            wf.save()?;
            repaired = !added;
        }
    }
    let (title, detail) = if added {
        (format!("Imported {name}"), format!("{n} entries"))
    } else {
        let state = if repaired {
            "repaired its search"
        } else {
            "already in the workflow"
        };
        (
            format!("Re-imported {name}"),
            format!("{n} entries ({state})"),
        )
    };
    let detail = match skipped {
        0 => detail,
        n => format!("{detail}, {n} entries without a readable title skipped"),
    };
    ui::notify(data, &title, &detail);
    Ok(format!("{title}: {detail}"))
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
