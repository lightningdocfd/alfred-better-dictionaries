//! Patching an installed `info.plist` to the release's graph and scripts, keeping local settings.
use super::lookup_graph::update_lookup_graph;
use super::objects::{add_objects, connection, connects_to, find_object, object_type, uid_of};
use crate::graph::{self, Graph};
use anyhow::{Context, Result};
use plist::{Dictionary, Value};
use std::path::Path;

/// Config keys that make up how a script object runs; they are patched together.
const SCRIPT_KEYS: [&str; 5] = ["type", "scriptargtype", "escaping", "script", "scriptfile"];
/// Further script-filter settings refreshed alongside `SCRIPT_KEYS`.
const FILTER_KEYS: [&str; 3] = [
    "alfredfiltersresults",
    "alfredfiltersresultsmatchmode",
    "subtext",
];

/// Turn the plain `.dict-factory-reset` keyword into the release's script filter, whose rows
/// replace the old confirmation dialog. A keyword the user renamed stays renamed.
fn update_reset_keyword(root: &mut Dictionary, new_root: &Dictionary) {
    let Some(new) = find_object(new_root, graph::RESET_KEYWORD)
        .filter(|o| object_type(o) == Some("alfred.workflow.input.scriptfilter"))
    else {
        return;
    };
    let Some(old) = root
        .get_mut("objects")
        .and_then(Value::as_array_mut)
        .and_then(|objs| {
            objs.iter_mut().find(|o| {
                uid_of(o).as_deref() == Some(graph::RESET_KEYWORD)
                    && object_type(o) == Some("alfred.workflow.input.keyword")
            })
        })
    else {
        return;
    };
    let keyword = old
        .as_dictionary()
        .and_then(|o| o.get("config")?.as_dictionary()?.get("keyword"))
        .filter(|k| k.as_string().is_some_and(|k| !k.trim().is_empty()))
        .cloned();
    let mut replacement = new.clone();
    if let (Some(keyword), Some(config)) = (
        keyword,
        replacement
            .as_dictionary_mut()
            .and_then(|o| o.get_mut("config"))
            .and_then(Value::as_dictionary_mut),
    ) {
        config.insert("keyword".into(), keyword);
    }
    *old = replacement;
}

/// The reset row's subtext names the keyword in use; the release's text names the stock one.
fn name_reset_keyword(root: &mut Dictionary) {
    let Some(config) = root
        .get_mut("objects")
        .and_then(Value::as_array_mut)
        .and_then(|objs| {
            objs.iter_mut()
                .find(|o| uid_of(o).as_deref() == Some(graph::RESET_KEYWORD))
        })
        .and_then(|o| {
            o.as_dictionary_mut()?
                .get_mut("config")?
                .as_dictionary_mut()
        })
    else {
        return;
    };
    let keyword = config.get("keyword").and_then(Value::as_string);
    if let Some(keyword) = keyword.filter(|k| !k.trim().is_empty()) {
        let subtext = format!("keyword: '{keyword}'");
        config.insert("subtext".into(), Value::String(subtext));
    }
}

/// Make the import notification show the line `bd import` prints, so it depends on the result.
fn update_import_notification(root: &mut Dictionary, new_root: &Dictionary) {
    let Some(new) = find_object(new_root, graph::IMPORT_NOTIFICATION)
        .and_then(|o| o.as_dictionary()?.get("config")?.as_dictionary())
    else {
        return;
    };
    let Some(config) = root
        .get_mut("objects")
        .and_then(Value::as_array_mut)
        .and_then(|objs| {
            objs.iter_mut()
                .find(|o| uid_of(o).as_deref() == Some(graph::IMPORT_NOTIFICATION))
        })
        .and_then(|o| {
            o.as_dictionary_mut()?
                .get_mut("config")?
                .as_dictionary_mut()
        })
    else {
        return;
    };
    for k in ["title", "text", "onlyshowifquerypopulated"] {
        if let Some(v) = new.get(k) {
            config.insert(k.into(), v.clone());
        }
    }
}

/// Add the factory reset's result notification and wire the reset script to it.
fn add_reset_notification(root: &mut Dictionary, new_root: &Dictionary) {
    add_objects(root, new_root, &[graph::RESET_NOTIFICATION]);
    if find_object(root, graph::RESET_NOTIFICATION).is_none()
        || find_object(root, graph::RESET_ACTION).is_none()
    {
        return;
    }
    let Some(Value::Dictionary(conns)) = root.get_mut("connections") else {
        return;
    };
    if !conns.contains_key(graph::RESET_ACTION) {
        conns.insert(graph::RESET_ACTION.into(), Value::Array(vec![]));
    }
    if let Some(Value::Array(list)) = conns.get_mut(graph::RESET_ACTION) {
        if !list
            .iter()
            .any(|c| connects_to(c, graph::RESET_NOTIFICATION))
        {
            list.push(connection(graph::RESET_NOTIFICATION, 0));
        }
    }
}

/// Update the installed graph and scripts while retaining local settings. The patched graph is
/// returned for the caller to save, or `None` if nothing changes.
pub(crate) fn patched_plist(path: &Path, new: &Value) -> Result<Option<Graph>> {
    let mut wf = Graph::load(path)?;
    let original = wf.root.clone();
    let release = new
        .as_dictionary()
        .context("release plist is not a dictionary")?;
    update_lookup_graph(&mut wf, release)?;
    update_reset_keyword(&mut wf.root, release);
    if let Some(Value::Array(objects)) = wf.root.get_mut("objects") {
        for object in objects {
            let Some(uid) = uid_of(object) else { continue };
            let Some(latest) = find_object(release, &uid) else {
                continue;
            };
            if uid == graph::LOOKUP_INPUT && object_type(latest) == Some(graph::KEYWORD) {
                continue;
            }
            let (Some(config), Some(new_config)) = (
                object
                    .as_dictionary_mut()
                    .and_then(|d| d.get_mut("config"))
                    .and_then(Value::as_dictionary_mut),
                latest
                    .as_dictionary()
                    .and_then(|d| d.get("config"))
                    .and_then(Value::as_dictionary),
            ) else {
                continue;
            };
            if !(config.contains_key("script") || config.contains_key("scriptfile")) {
                continue;
            }
            // Refresh the script body, interpreter and input settings together.
            for key in SCRIPT_KEYS {
                match new_config.get(key) {
                    Some(value) => {
                        config.insert(key.into(), value.clone());
                    }
                    None => {
                        config.remove(key);
                    }
                }
            }
            for key in FILTER_KEYS {
                if let Some(value) = new_config.get(key) {
                    config.insert(key.into(), value.clone());
                }
            }
        }
    }
    name_reset_keyword(&mut wf.root);
    update_import_notification(&mut wf.root, release);
    add_reset_notification(&mut wf.root, release);
    for key in [
        "version",
        "createdby",
        "webaddress",
        "readme",
        "description",
    ] {
        if let Some(value) = release.get(key) {
            wf.root.insert(key.into(), value.clone());
        }
    }
    Ok((wf.root != original).then_some(wf))
}
