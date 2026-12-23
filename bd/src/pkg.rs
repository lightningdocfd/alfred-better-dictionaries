//! `bd package` (release-ready workflow folder) and `bd upgrade` (in-place
//! upgrade of an installed workflow), replacing the old Python scripts.
use anyhow::{bail, Context, Result};
use plist::{Dictionary, Value};
use std::path::{Path, PathBuf};

use crate::graph;
use crate::store::{copy_atomic, sibling};

/// Files that make up the workflow (besides `bd` itself).
pub const FILES: &[&str] = &[
    "AlfredExtraPane.app",
    "dict-entry.css",
    "extra-pane-config.json",
    "icon.png",
    "info.plist",
    "lookup.sh",
    "README.md",
    "sayipa.sh",
    "search.sh",
    "setup.sh",
];
/// The workflow file whose settings belong to the installed copy; `upgrade` patches it instead of replacing it.
const PLIST: &str = "info.plist";
/// The bundled live-preview app, replaced as a whole directory on upgrade.
const APP: &str = "AlfredExtraPane.app";
/// Config keys that make up how a script object runs; they are patched together.
const SCRIPT_KEYS: [&str; 5] = ["type", "scriptargtype", "escaping", "script", "scriptfile"];
/// Further script-filter settings refreshed alongside `SCRIPT_KEYS`.
const FILTER_KEYS: [&str; 3] = [
    "alfredfiltersresults",
    "alfredfiltersresultsmatchmode",
    "subtext",
];
/// Workflow files users are invited to edit (`.dict-css`); upgrade keeps their copy as a backup.
const USER_EDITABLE: &[&str] = &["dict-entry.css"];
/// The workflow's bundle id; `upgrade` refuses a folder holding any other workflow.
const BUNDLE_ID: &str = "mr.pennyworth.betterDicts";
/// Written into every folder `bd package` builds; only a folder holding it may be emptied by a
/// later build (an installed workflow also has `info.plist` and `bd`). Not part of the export.
pub const PACKAGE_MARKER: &str = ".bd-package";
/// Left behind by older versions. The old `alfred-dict-server` is not listed: it marks a server
/// that may still run, so migration removes it once it has stopped that server.
const OBSOLETE: &[&str] = &["pyapp", "uv", "sayipa.py", "lib.sh", "jq", "mkapps.sh"];

fn dict(v: &mut Value) -> Result<&mut Dictionary> {
    v.as_dictionary_mut().context("not a dictionary")
}

fn uid_of(o: &Value) -> Option<String> {
    o.as_dictionary()?.get("uid")?.as_string().map(String::from)
}

/// Strip what Alfred must not export: `noexport` objects, their connections,
/// variables flagged "don't export", all but the first router condition; add the readme.
pub fn make_export_ready(wf: &mut Value, readme: &str) -> Result<()> {
    let root = dict(wf)?;
    root.insert("variablesdontexport".into(), Value::Array(vec![]));
    let uidata = root
        .get("uidata")
        .and_then(|v| v.as_dictionary())
        .context("uidata")?
        .clone();
    let noexport: Vec<String> = uidata
        .iter()
        .filter(|(_, d)| {
            d.as_dictionary()
                .is_some_and(|d| d.contains_key("noexport"))
        })
        .map(|(k, _)| k.clone())
        .collect();
    let routers: Vec<String> = uidata
        .iter()
        .filter(|(_, d)| {
            d.as_dictionary()
                .and_then(|d| d.get("note"))
                .and_then(|n| n.as_string())
                == Some("router")
        })
        .map(|(k, _)| k.clone())
        .collect();
    if let Some(Value::Dictionary(u)) = root.get_mut("uidata") {
        for k in &noexport {
            u.remove(k);
        }
    }
    if let Some(Value::Dictionary(c)) = root.get_mut("connections") {
        for k in &noexport {
            c.remove(k);
        }
        for (_, list) in c.iter_mut() {
            if let Value::Array(a) = list {
                a.retain(|ci| {
                    !ci.as_dictionary()
                        .and_then(|d| d.get("destinationuid"))
                        .and_then(|u| u.as_string())
                        .is_some_and(|u| noexport.iter().any(|n| n == u))
                });
            }
        }
    }
    if let Some(Value::Array(objs)) = root.get_mut("objects") {
        objs.retain(|o| !uid_of(o).is_some_and(|u| noexport.contains(&u)));
        for o in objs.iter_mut() {
            if uid_of(o).is_some_and(|u| routers.contains(&u)) {
                if let Some(Value::Array(conds)) = o
                    .as_dictionary_mut()
                    .and_then(|d| d.get_mut("config"))
                    .and_then(|c| c.as_dictionary_mut())
                    .and_then(|c| c.get_mut("conditions"))
                {
                    conds.truncate(1);
                }
            }
        }
    }
    root.insert("readme".into(), Value::String(readme.into()));
    Ok(())
}

/// Copy a file or directory tree, recreating symlinks rather than following them.
fn copy_recursive(from: &Path, to: &Path) -> Result<()> {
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

/// Replace `to` with a copy of `from`: copy to a sibling, then swap, restoring the old one if the swap fails.
fn replace_dir(from: &Path, to: &Path) -> Result<()> {
    let new = sibling(to, "new");
    let old = sibling(to, "old");
    // a run stopped between the two renames left the installed copy only as `.old`
    if std::fs::symlink_metadata(to).is_err() && std::fs::symlink_metadata(&old).is_ok() {
        std::fs::rename(&old, to).with_context(|| format!("restoring {}", to.display()))?;
    }
    let _ = std::fs::remove_dir_all(&new);
    let _ = std::fs::remove_dir_all(&old);
    if let Err(e) = copy_recursive(from, &new) {
        let _ = std::fs::remove_dir_all(&new);
        return Err(e);
    }
    let had_old = std::fs::symlink_metadata(to).is_ok();
    if had_old {
        std::fs::rename(to, &old).with_context(|| format!("moving aside {}", to.display()))?;
    }
    if let Err(e) = std::fs::rename(&new, to) {
        if had_old {
            let _ = std::fs::rename(&old, to);
        }
        let _ = std::fs::remove_dir_all(&new);
        return Err(e).with_context(|| format!("installing {}", to.display()));
    }
    let _ = std::fs::remove_dir_all(&old);
    Ok(())
}

/// Fail unless `out` may be emptied for a package build: it must not hold the checkout, and an
/// existing non-empty folder must be an earlier build (it holds [`PACKAGE_MARKER`]).
fn check_package_out(repo: &Path, out: &Path) -> Result<()> {
    let repo = repo
        .canonicalize()
        .with_context(|| format!("resolving {}", repo.display()))?;
    let Ok(out_c) = out.canonicalize() else {
        return Ok(());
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
    Ok(())
}

/// `bd package <repo> <out_dir>`: `<out_dir>` becomes the exportable workflow folder.
pub fn package(repo: &Path, out: &Path) -> Result<()> {
    check_package_out(repo, out)?;
    match std::fs::remove_dir_all(out) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            return Err(e).with_context(|| format!("emptying {}", out.display()));
        }
        _ => {}
    }
    std::fs::create_dir_all(out)?;
    std::fs::write(out.join(PACKAGE_MARKER), "")?;
    for f in FILES {
        copy_recursive(&repo.join(f), &out.join(f))?;
    }
    std::fs::copy(std::env::current_exe()?, out.join("bd"))?;
    let plist_path = out.join(PLIST);
    let mut wf = Value::from_file(&plist_path)?;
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

/// Alfred preference folders to search, synced location first.
fn pref_roots(home: &Path, synced: Option<&str>) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(s) = synced.map(str::trim).filter(|s| !s.is_empty()) {
        // only a leading `~` means the home folder; one inside a name is part of it
        let s = match s.strip_prefix('~') {
            Some(rest) if rest.is_empty() || rest.starts_with('/') => {
                format!("{}{rest}", home.to_string_lossy())
            }
            _ => s.to_string(),
        };
        roots.push(Path::new(s.trim_end_matches('/')).join("Alfred.alfredpreferences"));
    }
    roots.push(home.join("Library/Application Support/Alfred/Alfred.alfredpreferences"));
    roots
}

/// Alfred 5/6 keep the sync folder in the Alfred-Preferences domain (older builds used Alfred's).
fn synced_folder() -> Option<String> {
    [
        "com.runningwithcrayons.Alfred-Preferences",
        "com.runningwithcrayons.Alfred",
    ]
    .iter()
    .find_map(|d| {
        let o = std::process::Command::new("/usr/bin/defaults")
            .args(["read", d, "syncfolder"])
            .output()
            .ok()?;
        let s = String::from_utf8_lossy(&o.stdout).trim().to_string();
        (o.status.success() && !s.is_empty()).then_some(s)
    })
}

/// The installed Better Dictionaries workflow folder, if Alfred has one.
fn find_installed() -> Option<PathBuf> {
    let home = PathBuf::from(std::env::var_os("HOME")?);
    for r in pref_roots(&home, synced_folder().as_deref()) {
        for e in std::fs::read_dir(r.join("workflows"))
            .into_iter()
            .flatten()
            .flatten()
        {
            if let Ok(Value::Dictionary(d)) = Value::from_file(e.path().join(PLIST)) {
                if d.get("bundleid").and_then(|b| b.as_string()) == Some(BUNDLE_ID) {
                    return Some(e.path());
                }
            }
        }
    }
    None
}

/// The script that prints an entry's text, and the Text View that shows it.
const TEXT_VIEW_OBJECTS: [&str; 2] = [
    "5D7A3F10-2B4E-4C8A-9E61-7A1C0B94D2E3",
    "B2E8C4A6-1D93-4F57-A0B8-6C3E9F1A7D52",
];

fn find_object<'a>(root: &'a Dictionary, uid: &str) -> Option<&'a Value> {
    root.get("objects")
        .and_then(Value::as_array)?
        .iter()
        .find(|o| uid_of(o).as_deref() == Some(uid))
}

fn object_type(object: &Value) -> Option<&str> {
    object.as_dictionary()?.get("type")?.as_string()
}

/// Copy each of `uids` the installed workflow lacks, with its canvas entry and connections,
/// from the release's plist.
fn add_objects(root: &mut Dictionary, new_root: &Dictionary, uids: &[&str]) {
    for uid in uids {
        let Some(obj) = find_object(new_root, uid).filter(|_| find_object(root, uid).is_none())
        else {
            continue;
        };
        if let Some(Value::Array(objs)) = root.get_mut("objects") {
            objs.push(obj.clone());
        }
        for key in ["uidata", "connections"] {
            let from = new_root.get(key).and_then(Value::as_dictionary);
            if let (Some(v), Some(Value::Dictionary(to))) =
                (from.and_then(|f| f.get(uid)), root.get_mut(key))
            {
                to.insert((*uid).into(), v.clone());
            }
        }
    }
}

fn connection(destination: &str, modifiers: i64) -> Value {
    let mut c = Dictionary::new();
    c.insert("destinationuid".into(), Value::String(destination.into()));
    c.insert("modifiers".into(), Value::Integer(modifiers.into()));
    c.insert("modifiersubtext".into(), Value::String(String::new()));
    c.insert("vitoclose".into(), Value::Boolean(false));
    Value::Dictionary(c)
}

fn connects_to(c: &Value, destination: &str) -> bool {
    c.as_dictionary()
        .and_then(|c| c.get("destinationuid"))
        .and_then(Value::as_string)
        == Some(destination)
}

fn has_modifier(c: &Value, modifiers: i64) -> bool {
    c.as_dictionary()
        .and_then(|c| c.get("modifiers"))
        .and_then(Value::as_signed_integer)
        == Some(modifiers)
}

/// Whether `object` searches a dictionary: the combined lookup, a script filter running a
/// dictionary's search, or the release's script-filter layout template.
fn is_dictionary_search(object: &Value, new_root: &Dictionary) -> bool {
    if object_type(object) != Some("alfred.workflow.input.scriptfilter") {
        return false;
    }
    let Some(uid) = uid_of(object) else {
        return false;
    };
    let script = object
        .as_dictionary()
        .and_then(|o| o.get("config")?.as_dictionary()?.get("script")?.as_string());
    let template = new_root
        .get("uidata")
        .and_then(Value::as_dictionary)
        .and_then(|u| u.get(&uid)?.as_dictionary()?.get("note")?.as_string())
        .is_some_and(|note| note.starts_with("layout template"));
    uid == graph::LOOKUP_INPUT
        || template
        || script.is_some_and(|s| s.contains("bd search ") || s.contains("search.sh "))
}

/// Give an installed workflow the Text View objects, and wire Option-Return from every
/// dictionary search whose Command-Return plays the pronunciation and whose Option is free.
fn add_text_view(wf: &mut Value, new: &Value) -> Result<()> {
    let [action, _] = TEXT_VIEW_OBJECTS;
    let root = dict(wf)?;
    let Some(new_root) = new
        .as_dictionary()
        .filter(|n| find_object(n, action).is_some())
    else {
        return Ok(());
    };
    add_objects(root, new_root, &TEXT_VIEW_OBJECTS);
    let speakers: Vec<String> = new_root
        .get("objects")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|o| {
            o.as_dictionary().and_then(|o| {
                o.get("config")?
                    .as_dictionary()?
                    .get("scriptfile")?
                    .as_string()
            }) == Some("sayipa.sh")
        })
        .filter_map(uid_of)
        .collect();
    let searches: Vec<String> = root
        .get("objects")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|o| is_dictionary_search(o, new_root))
        .filter_map(uid_of)
        .collect();
    if let Some(Value::Dictionary(conns)) = root.get_mut("connections") {
        for (src, list) in conns.iter_mut() {
            let Value::Array(list) = list else { continue };
            let speaks = list
                .iter()
                .any(|c| has_modifier(c, graph::CMD) && speakers.iter().any(|s| connects_to(c, s)));
            let taken = list
                .iter()
                .any(|c| connects_to(c, action) || has_modifier(c, graph::ALT));
            if speaks && !taken && searches.contains(src) {
                list.push(connection(action, graph::ALT));
            }
        }
    }
    Ok(())
}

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

// The argument object identifies the two-stage lookup route in older plists.
const LEGACY_LOOKUP_DEST: &str = "31F0971B-EEAC-47C1-8132-C34467C22DD3";

fn update_legacy_lookup(root: &mut Dictionary) {
    let Some(edges) = root
        .get_mut("connections")
        .and_then(Value::as_dictionary_mut)
        .and_then(|c| c.get_mut(graph::LOOKUP_INPUT))
        .and_then(Value::as_array_mut)
    else {
        return;
    };
    let default_to = |edge: &Dictionary, dest| {
        edge.get("modifiers").and_then(Value::as_signed_integer) == Some(0)
            && edge.get("destinationuid").and_then(Value::as_string) == Some(dest)
    };
    if edges
        .iter()
        .filter_map(Value::as_dictionary)
        .any(|edge| default_to(edge, graph::LOOKUP_OPENER))
    {
        return;
    }
    if let Some(edge) = edges
        .iter_mut()
        .filter_map(Value::as_dictionary_mut)
        .find(|edge| default_to(edge, LEGACY_LOOKUP_DEST))
    {
        edge.insert("destinationuid".into(), graph::LOOKUP_OPENER.into());
    }
}

/// Point a dictionary's own search object at `bd`, if its script is still the generated one.
fn update_dictionary_search(config: &mut Dictionary) {
    if let Some(id) = config
        .get("script")
        .and_then(Value::as_string)
        .and_then(graph::legacy_search_id)
    {
        let script = graph::search_script(id);
        config.insert("script".into(), Value::String(script));
    }
}

/// Give the layout templates (the router output and the objects whose positions `bd import`
/// copies, found by note) the release's names.
fn update_templates(root: &mut Dictionary, new: &Dictionary) {
    const PREFIX: &str = "layout template";
    let text = |d: &Dictionary, k: &str| d.get(k).and_then(Value::as_string).map(str::to_owned);
    let Some(new_ui) = new.get("uidata").and_then(Value::as_dictionary) else {
        return;
    };
    let notes: Vec<(&String, String)> = new_ui
        .iter()
        .filter_map(|(uid, d)| Some((uid, text(d.as_dictionary()?, "note")?)))
        .filter(|(_, note)| note.starts_with(PREFIX))
        .collect();
    if let Some(Value::Dictionary(ui)) = root.get_mut("uidata") {
        for (uid, note) in &notes {
            if let Some(Value::Dictionary(d)) = ui.get_mut(uid) {
                d.insert("note".into(), Value::String(note.clone()));
            }
        }
    }
    let new_objs = new.get("objects").and_then(Value::as_array);
    let Some(Value::Array(objs)) = root.get_mut("objects") else {
        return;
    };
    for o in objs.iter_mut() {
        let Some(uid) = uid_of(o) else { continue };
        let Some(nc) = new_objs
            .and_then(|l| l.iter().find(|n| uid_of(n).as_deref() == Some(&uid)))
            .and_then(|n| n.as_dictionary()?.get("config")?.as_dictionary())
        else {
            continue;
        };
        let Some(Value::Dictionary(oc)) = o.as_dictionary_mut().and_then(|d| d.get_mut("config"))
        else {
            continue;
        };
        if notes.iter().any(|(u, _)| **u == uid) {
            for k in ["text", "title"] {
                if let Some(v) = text(nc, k).filter(|_| oc.contains_key(k)) {
                    oc.insert(k.into(), Value::String(v));
                }
            }
        }
        // the router's template output, matched by the output's own uid
        let (Some(Value::Array(old)), Some(latest)) = (
            oc.get_mut("conditions"),
            nc.get("conditions").and_then(Value::as_array),
        ) else {
            continue;
        };
        for c in old.iter_mut().filter_map(Value::as_dictionary_mut) {
            let Some(n) = latest
                .iter()
                .filter_map(Value::as_dictionary)
                .find(|n| text(n, "uid") == text(c, "uid"))
                .filter(|n| text(n, "outputlabel").is_some_and(|l| l.starts_with(PREFIX)))
            else {
                continue;
            };
            for k in ["matchstring", "outputlabel"] {
                if let Some(v) = n.get(k) {
                    c.insert(k.into(), v.clone());
                }
            }
        }
    }
}

/// Make an installed workflow's own plist use the new scripts and objects, keeping every
/// dictionary, keyword and hotkey it holds. Callers hold [`graph::lock_workflow`].
fn patch_plist(path: &Path, new: &Value) -> Result<()> {
    let mut wf = Value::from_file(path)?;
    let new_objs: Vec<Value> = new
        .as_dictionary()
        .and_then(|d| d.get("objects"))
        .and_then(|o| o.as_array())
        .cloned()
        .unwrap_or_default();
    if let Some(Value::Array(objs)) = dict(&mut wf)?.get_mut("objects") {
        for o in objs.iter_mut() {
            let Some(uid) = uid_of(o) else { continue };
            let Some(n) = new_objs.iter().find(|n| uid_of(n).as_deref() == Some(&uid)) else {
                // an object `bd import` added, under an id of its own
                if let Some(config) = o
                    .as_dictionary_mut()
                    .and_then(|d| d.get_mut("config"))
                    .and_then(Value::as_dictionary_mut)
                {
                    update_dictionary_search(config);
                }
                continue;
            };
            let (Some(oc), Some(nc)) = (
                o.as_dictionary_mut()
                    .and_then(|d| d.get_mut("config"))
                    .and_then(|c| c.as_dictionary_mut()),
                n.as_dictionary()
                    .and_then(|d| d.get("config"))
                    .and_then(|c| c.as_dictionary()),
            ) else {
                continue;
            };
            if !(oc.contains_key("script") || oc.contains_key("scriptfile")) {
                continue;
            }
            // How the script runs is replaced as a unit so type, arguments and body never disagree.
            for k in SCRIPT_KEYS {
                match nc.get(k) {
                    Some(v) => {
                        oc.insert(k.into(), v.clone());
                    }
                    None => {
                        oc.remove(k);
                    }
                }
            }
            for k in FILTER_KEYS {
                if let Some(v) = nc.get(k) {
                    oc.insert(k.into(), v.clone());
                }
            }
        }
    }
    update_legacy_lookup(dict(&mut wf)?);
    if let Some(new_root) = new.as_dictionary() {
        let root = dict(&mut wf)?;
        update_reset_keyword(root, new_root);
        name_reset_keyword(root);
        update_import_notification(root, new_root);
        add_reset_notification(root, new_root);
        update_templates(root, new_root);
    }
    add_text_view(&mut wf, new)?;
    for k in ["version", "createdby", "webaddress"] {
        if let Some(v) = new.as_dictionary().and_then(|d| d.get(k)) {
            dict(&mut wf)?.insert(k.into(), v.clone());
        }
    }
    graph::write_plist(path, &wf)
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
    // every source file is checked first, so an incomplete checkout cannot leave a mixed install
    let missing: Vec<&str> = FILES
        .iter()
        .copied()
        .filter(|f| *f != APP && !repo.join(f).is_file())
        .collect();
    if !missing.is_empty() {
        bail!(
            "{} is missing {}; nothing was changed",
            repo.display(),
            missing.join(", ")
        );
    }
    let new = Value::from_file(repo.join(PLIST))?;
    let prepared = prepare(&dest)?;
    let ver = new
        .as_dictionary()
        .and_then(|d| d.get("version"))
        .and_then(|v| v.as_string())
        .unwrap_or("new")
        .to_string();
    println!("Upgrading {} -> {ver}", dest.display());
    // held from the first file installed to the last plist patched, so two upgrades of one
    // folder never share the app's `.new`/`.old` staging copies
    let wf_lock = graph::lock_workflow(&dest)?;
    for f in FILES.iter().filter(|f| **f != PLIST) {
        let from = repo.join(f);
        let to = dest.join(f);
        if *f == APP {
            if from.exists() {
                replace_dir(&from, &to)?;
            } else {
                println!(
                    "  {APP} not in {}; left the installed copy as is",
                    repo.display()
                );
            }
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
    for name in [PLIST, "info.plist.orig"] {
        let p = dest.join(name);
        if p.exists() {
            let bak = sibling(&p, &format!("pre-{ver}"));
            if !bak.exists() {
                copy_atomic(&p, &bak)?;
            }
            patch_plist(&p, &new)?;
            println!("  patched {name} (backup: {name}.pre-{ver})");
        }
    }
    drop(wf_lock);
    migrate(&dest, prepared)?;
    for o in OBSOLETE {
        let p = dest.join(o);
        if p.is_dir() {
            let _ = std::fs::remove_dir_all(&p);
        } else if p.exists() {
            let _ = std::fs::remove_file(&p);
        }
    }
    println!("Done. Existing dictionaries, keywords and hotkeys are untouched.");
    Ok(())
}

/// Copy `file` to `<file>.<tag>`, or to `<file>.<tag>-2`, `-3`, … when an earlier backup with
/// other contents holds that name; a backup with the same contents is reused. Returns its path.
fn keep_copy(file: &Path, tag: &str) -> Result<PathBuf> {
    let current = std::fs::read(file)?;
    for n in 1..=1000u32 {
        let name = if n == 1 {
            tag.to_string()
        } else {
            format!("{tag}-{n}")
        };
        let bak = sibling(file, &name);
        if !bak.exists() {
            copy_atomic(file, &bak)?;
            return Ok(bak);
        }
        if std::fs::read(&bak)? == current {
            return Ok(bak);
        }
    }
    bail!("no free backup name for {}", file.display())
}

#[cfg(test)]
mod tests {
    use super::{
        add_text_view, package, patch_plist, pref_roots, replace_dir, uid_of, upgrade, BUNDLE_ID,
        FILES, PLIST, TEXT_VIEW_OBJECTS,
    };
    use plist::Value;
    use std::path::{Path, PathBuf};

    fn plist(xml: &str) -> Value {
        let doc = format!("<?xml version=\"1.0\"?><plist version=\"1.0\">{xml}</plist>");
        Value::from_reader_xml(doc.as_bytes()).unwrap()
    }

    fn conn(dst: &str, modifiers: i64) -> String {
        format!("<dict><key>destinationuid</key><string>{dst}</string><key>modifiers</key><integer>{modifiers}</integer></dict>")
    }

    #[test]
    fn upgrade_adds_the_text_view_once_and_wires_only_dictionary_searches() {
        let [action, view] = TEXT_VIEW_OBJECTS;
        let obj = |uid: &str| format!("<dict><key>uid</key><string>{uid}</string></dict>");
        let typed = |uid: &str, kind: &str, script: &str| {
            format!("<dict><key>uid</key><string>{uid}</string><key>type</key><string>alfred.workflow.input.{kind}</string><key>config</key><dict><key>script</key><string>{script}</string></dict></dict>")
        };
        let search = crate::graph::search_script("a");
        let to = |edges: &[(&str, i64)]| edges.iter().map(|(d, m)| conn(d, *m)).collect::<String>();
        let cmd = crate::graph::CMD;
        let speaks = to(&[("IPA", cmd), ("OPEN", 0)]);
        let old = plist(&format!(
            "<dict><key>objects</key><array>{}{}{}{}{}{}</array><key>uidata</key><dict/><key>connections</key><dict><key>S1</key><array>{speaks}</array><key>S2</key><array>{speaks}</array><key>S3</key><array>{}</array><key>DATA</key><array>{speaks}</array><key>OTHER</key><array>{speaks}</array><key>TAKEN</key><array>{}</array><key>ELSE</key><array>{}</array></dict></dict>",
            typed("S1", "scriptfilter", &search),
            typed("S2", "scriptfilter", "./search.sh q a"),
            typed("S3", "scriptfilter", &search),
            typed("DATA", "keyword", &search),
            typed("OTHER", "scriptfilter", "echo mine"),
            typed("TAKEN", "scriptfilter", &search),
            to(&[("OPEN", 0)]),
            to(&[("IPA", cmd), ("MINE", crate::graph::ALT)]),
            to(&[("MINE", cmd)]),
        ));
        let speaker = "<dict><key>uid</key><string>IPA</string><key>config</key><dict><key>scriptfile</key><string>sayipa.sh</string></dict></dict>";
        let new = plist(&format!(
            "<dict><key>objects</key><array>{speaker}{}{}</array><key>uidata</key><dict><key>{action}</key><dict><key>note</key><string>Show definition as text</string></dict><key>{view}</key><dict/></dict><key>connections</key><dict><key>{action}</key><array>{}</array><key>{view}</key><array/></dict></dict>",
            obj(action), obj(view), conn(view, 0)
        ));
        let mut wf = old.clone();
        add_text_view(&mut wf, &new).unwrap();
        add_text_view(&mut wf, &new).unwrap();
        let root = wf.as_dictionary().unwrap();
        assert_eq!(root["objects"].as_array().unwrap().len(), 8);
        let uidata = root["uidata"].as_dictionary().unwrap();
        assert!(uidata.contains_key(action) && uidata.contains_key(view));
        let conns = root["connections"].as_dictionary().unwrap();
        let alt_to_action = |src: &str| {
            conns[src]
                .as_array()
                .unwrap()
                .iter()
                .filter(|c| {
                    let c = c.as_dictionary().unwrap();
                    c["destinationuid"].as_string() == Some(action)
                        && c["modifiers"].as_signed_integer() == Some(524288)
                })
                .count()
        };
        for (src, wired) in [
            ("S1", 1),
            ("S2", 1),
            ("S3", 0),
            ("DATA", 0),
            ("OTHER", 0),
            ("TAKEN", 0),
            ("ELSE", 0),
        ] {
            assert_eq!(alt_to_action(src), wired, "{src}");
        }
        assert_eq!(conns[action].as_array().unwrap().len(), 1);
        // the Text View alone was deleted: it comes back, the action is not duplicated
        let mut cut = wf.clone();
        if let Value::Array(o) = cut.as_dictionary_mut().unwrap().get_mut("objects").unwrap() {
            o.retain(|o| uid_of(o).as_deref() != Some(view));
        }
        add_text_view(&mut cut, &new).unwrap();
        assert_eq!(
            cut.as_dictionary().unwrap()["objects"]
                .as_array()
                .unwrap()
                .len(),
            8
        );
        // a plist whose release lacks the objects is left alone
        let mut bare = old.clone();
        add_text_view(&mut bare, &old).unwrap();
        assert_eq!(bare, old);
    }

    #[test]
    fn upgrading_the_old_lookup_route_keeps_the_factory_backup_usable() {
        let t = Tmp::new();
        let workflow = &t.0;
        let latest = Value::from_reader_xml(include_bytes!("../../info.plist").as_slice()).unwrap();
        let mut old = latest.clone().into_dictionary().unwrap();
        let edges = old
            .get_mut("connections")
            .unwrap()
            .as_dictionary_mut()
            .unwrap();
        let legacy = plist(&conn(super::LEGACY_LOOKUP_DEST, 0));
        edges.insert(
            crate::graph::LOOKUP_INPUT.into(),
            Value::Array(vec![legacy]),
        );
        let backup = workflow.join("info.plist.orig");
        Value::Dictionary(old).to_file_xml(&backup).unwrap();
        latest.to_file_xml(workflow.join("info.plist")).unwrap();
        patch_plist(&backup, &latest).unwrap();
        let data =
            crate::store::DataDir::create(workflow.join("Workflow Data").join(BUNDLE_ID)).unwrap();
        crate::reset::run(&data, workflow).unwrap();
    }

    #[test]
    fn patching_an_installed_plist_adds_the_text_view() {
        let [action, view] = TEXT_VIEW_OBJECTS;
        let obj = |uid: &str| format!("<dict><key>uid</key><string>{uid}</string></dict>");
        let old = plist("<dict><key>objects</key><array/><key>uidata</key><dict/><key>connections</key><dict/></dict>");
        let new = plist(&format!(
            "<dict><key>objects</key><array>{}{}</array><key>uidata</key><dict/><key>connections</key><dict/><key>version</key><string>9</string></dict>",
            obj(action), obj(view)
        ));
        let path = std::env::temp_dir().join(format!("bd-patch-{}.plist", uuid::Uuid::new_v4()));
        old.to_file_xml(&path).unwrap();
        patch_plist(&path, &new).unwrap();
        let got = Value::from_file(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert_eq!(
            got.as_dictionary().unwrap()["objects"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
    }

    #[test]
    fn patching_an_installed_plist_takes_the_release_version_and_author() {
        let fields = |v: &str| {
            plist(&format!(
                "<dict><key>objects</key><array/><key>uidata</key><dict/><key>connections</key><dict/><key>version</key><string>{v}</string><key>createdby</key><string>{v}-author</string><key>webaddress</key><string>{v}-site</string></dict>"
            ))
        };
        let path = std::env::temp_dir().join(format!("bd-patch-{}.plist", uuid::Uuid::new_v4()));
        fields("old").to_file_xml(&path).unwrap();
        patch_plist(&path, &fields("new")).unwrap();
        let got = Value::from_file(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        let got = got.as_dictionary().unwrap();
        assert_eq!(got["version"].as_string(), Some("new"));
        assert_eq!(got["createdby"].as_string(), Some("new-author"));
        assert_eq!(got["webaddress"].as_string(), Some("new-site"));
    }

    /// The released workflow before Alfred called `bd` directly and before AppleScript went.
    const BEFORE: &[u8] = include_bytes!("../testdata/info-before-direct-bd.plist");
    const LATEST: &[u8] = include_bytes!("../../info.plist");

    #[test]
    fn an_upgraded_install_takes_the_new_template_names_and_can_still_import() {
        let t = Tmp::new();
        let (wf, ..) = upgraded_install(&t, 2);
        let text = format!("{wf:?}");
        assert!(!text.to_lowercase().contains("dummy"), "{text}");
        let [action, _] = TEXT_VIEW_OBJECTS;
        let template = "CE509E43-D9A7-4B99-AFA6-6FEEB4D26442";
        for src in [crate::graph::LOOKUP_INPUT, template] {
            assert_eq!(edges(&wf, src, action), 1, "{src}");
        }
        crate::import::create_workflow_objects(&t.0.join(PLIST), "New Book", "new-book").unwrap();
    }

    /// The search script earlier versions generated for an imported dictionary.
    fn generated_search(id: &str) -> String {
        format!("open -g ./AlfredExtraPane.app\n\nquery=\"$1\"\n\n./search.sh \"$query\" \"{id}\"")
    }

    fn read(bytes: &[u8]) -> Value {
        Value::from_reader_xml(bytes).unwrap()
    }

    fn config<'a>(wf: &'a Value, uid: &str) -> &'a plist::Dictionary {
        super::find_object(wf.as_dictionary().unwrap(), uid)
            .unwrap()
            .as_dictionary()
            .unwrap()["config"]
            .as_dictionary()
            .unwrap()
    }

    fn scripts(wf: &Value) -> Vec<String> {
        wf.as_dictionary().unwrap()["objects"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|o| o.as_dictionary()?.get("config")?.as_dictionary())
            .filter_map(|c| c.get("script")?.as_string().map(String::from))
            .collect()
    }

    fn edges(wf: &Value, from: &str, to: &str) -> usize {
        wf.as_dictionary().unwrap()["connections"]
            .as_dictionary()
            .unwrap()
            .get(from)
            .and_then(Value::as_array)
            .map_or(0, |l| {
                l.iter().filter(|c| super::connects_to(c, to)).count()
            })
    }

    /// An install of the previous release with two imported dictionaries (one search edited by
    /// hand) and a renamed reset keyword, upgraded `times` times.
    fn upgraded_install(t: &Tmp, times: usize) -> (Value, String, String) {
        let path = t.0.join(PLIST);
        std::fs::write(&path, BEFORE).unwrap();
        let mut g = crate::graph::Graph::load(&path).unwrap();
        let plain = g
            .new_script_filter("search A", &generated_search("book-a"), "A")
            .unwrap();
        let edited = format!("echo mine\n{}", generated_search("book-b"));
        let custom = g.new_script_filter("search B", &edited, "B").unwrap();
        g.save().unwrap();
        let mut wf = Value::from_file(&path).unwrap();
        for o in wf.as_dictionary_mut().unwrap()["objects"]
            .as_array_mut()
            .unwrap()
        {
            if uid_of(o).as_deref() == Some(crate::graph::RESET_KEYWORD) {
                o.as_dictionary_mut().unwrap()["config"]
                    .as_dictionary_mut()
                    .unwrap()
                    .insert("keyword".into(), ".wipe".into());
            }
        }
        wf.to_file_xml(&path).unwrap();
        for _ in 0..times {
            patch_plist(&path, &read(LATEST)).unwrap();
        }
        (Value::from_file(&path).unwrap(), plain, custom)
    }

    #[test]
    fn upgrading_makes_every_stock_object_call_bd_without_applescript() {
        let t = Tmp::new();
        let (wf, plain, custom) = upgraded_install(&t, 1);
        let all = scripts(&wf);
        for gone in ["osascript", "./lookup.sh"] {
            assert!(all.iter().all(|s| !s.contains(gone)), "{gone}: {all:?}");
        }
        let lookup = crate::graph::LOOKUP_INPUT;
        assert_eq!(
            config(&wf, lookup)["script"],
            config(&read(LATEST), lookup)["script"]
        );
        assert_eq!(
            config(&wf, &plain)["script"].as_string(),
            Some(crate::graph::search_script("book-a").as_str())
        );
        // a search the user edited is theirs; `search.sh` still ships for it
        assert!(config(&wf, &custom)["script"]
            .as_string()
            .unwrap()
            .starts_with("echo mine"));
        let g = crate::graph::Graph::load(t.0.join(PLIST)).unwrap();
        assert!(g.has_search_for("book-a") && g.has_search_for("book-b"));
    }

    #[test]
    fn upgrading_replaces_the_reset_dialog_and_adds_the_result_notifications_once() {
        use crate::graph::{IMPORT_NOTIFICATION, RESET_ACTION, RESET_KEYWORD, RESET_NOTIFICATION};
        let t = Tmp::new();
        let (wf, ..) = upgraded_install(&t, 2);
        let root = wf.as_dictionary().unwrap();
        let reset = super::find_object(root, RESET_KEYWORD).unwrap();
        assert_eq!(
            super::object_type(reset),
            Some("alfred.workflow.input.scriptfilter")
        );
        assert_eq!(
            config(&wf, RESET_KEYWORD)["keyword"].as_string(),
            Some(".wipe")
        );
        assert_eq!(
            config(&wf, RESET_KEYWORD)["subtext"].as_string(),
            Some("keyword: '.wipe'")
        );
        assert!(config(&wf, RESET_KEYWORD)["script"]
            .as_string()
            .unwrap()
            .contains("\"arg\": \"delete\""));
        assert_eq!(edges(&wf, RESET_KEYWORD, RESET_ACTION), 1);
        assert_eq!(edges(&wf, RESET_ACTION, RESET_NOTIFICATION), 1);
        let added = root["objects"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|o| uid_of(o).as_deref() == Some(RESET_NOTIFICATION))
            .count();
        assert_eq!(added, 1);
        assert!(root["uidata"]
            .as_dictionary()
            .unwrap()
            .contains_key(RESET_NOTIFICATION));
        for uid in [IMPORT_NOTIFICATION, RESET_NOTIFICATION] {
            assert_eq!(config(&wf, uid)["text"].as_string(), Some("{query}"));
            assert_eq!(
                config(&wf, uid)["onlyshowifquerypopulated"].as_boolean(),
                Some(true)
            );
        }
    }

    #[test]
    fn a_factory_reset_accepts_the_upgraded_and_the_previous_backup() {
        for patched in [true, false] {
            let t = Tmp::new();
            let backup = t.0.join("info.plist.orig");
            std::fs::write(&backup, BEFORE).unwrap();
            if patched {
                patch_plist(&backup, &read(LATEST)).unwrap();
            }
            std::fs::write(t.0.join(PLIST), LATEST).unwrap();
            let data =
                crate::store::DataDir::create(t.0.join("Workflow Data").join(BUNDLE_ID)).unwrap();
            crate::reset::run(&data, &t.0).unwrap();
        }
    }

    fn write_program(path: &Path, body: &str) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(path, format!("#!/bin/bash\n{body}\n")).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// Run `bash` with `args` in `dir`; retried while another test's fork still holds a freshly
    /// written program open.
    fn run_bash(dir: &Path, args: &[&str]) -> std::process::Output {
        (0..100)
            .find_map(|_| {
                let path = std::env::var("PATH").unwrap_or_default();
                let out = std::process::Command::new("/bin/bash")
                    .args(args)
                    .current_dir(dir)
                    .env("alfred_workflow_data", dir.join("data"))
                    .env("PATH", format!("{}:{path}", dir.join("path").display()))
                    .output()
                    .unwrap();
                if String::from_utf8_lossy(&out.stderr).contains("Text file busy") {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                    let _ = std::fs::remove_file(dir.join("calls"));
                    return None;
                }
                Some(out)
            })
            .unwrap()
    }

    /// Run the script of object `uid` of the shipped plist `times` times, as Alfred would, in a
    /// folder whose `bd` is `bd`. Returns what the last run printed and the calls made: `setup`,
    /// or `bd` with its argument count and each argument.
    fn run_script_times(uid: &str, arg: &str, bd: &str, times: usize) -> (String, String) {
        let t = Tmp::new();
        write_program(
            &t.0.join("setup.sh"),
            "echo setup >> calls\necho setup output",
        );
        let log = "printf 'bd %s' $# >> calls\nprintf ' [%s]' \"$@\" >> calls\necho >> calls";
        write_program(&t.0.join("bd"), &format!("{log}\n{bd}"));
        let wf = read(LATEST);
        let script = config(&wf, uid)["script"].as_string().unwrap().to_string();
        let mut out = Vec::new();
        for _ in 0..times {
            out = run_bash(&t.0, &["-c", &script, "bash", arg]).stdout;
        }
        (
            String::from_utf8(out).unwrap(),
            std::fs::read_to_string(t.0.join("calls")).unwrap_or_default(),
        )
    }

    fn run_script(uid: &str, arg: &str, bd: &str) -> (String, String) {
        run_script_times(uid, arg, bd, 1)
    }

    #[test]
    fn the_import_and_reset_scripts_print_only_the_result_line() {
        let ok = "echo 'it worked'";
        let failed = "echo 'Import failed: why'; exit 1";
        let crashed = "exit 134";
        let import = "29F7F338-2B96-43C0-A429-19810757504C";
        assert_eq!(run_script(import, "/d", ok).0, "it worked");
        assert_eq!(run_script(import, "/d", failed).0, "Import failed: why");
        assert!(run_script(import, "/d", crashed)
            .0
            .starts_with("Import failed"));
        let reset = crate::graph::RESET_ACTION;
        let (shown, calls) = run_script(reset, "delete", ok);
        assert_eq!(shown, "it worked");
        assert!(calls.contains("[factory-reset]"), "{calls}");
        assert!(run_script(reset, "delete", crashed)
            .0
            .starts_with("Factory reset failed"));
        for other in ["cancel", ""] {
            assert_eq!(run_script(reset, other, ok), (String::new(), String::new()));
        }
    }

    #[test]
    fn the_lookup_script_runs_setup_once_and_hands_the_query_to_bd() {
        let (out, calls) = run_script_times(crate::graph::LOOKUP_INPUT, "run away", "echo '{}'", 2);
        assert_eq!(out, "{}\n");
        let call = "bd 2 [lookup] [run away]\n";
        assert_eq!(calls, format!("setup\n{call}{call}"));
    }

    #[test]
    fn the_import_list_is_not_polluted_by_setup_output() {
        assert_eq!(
            run_script("C6850BD6-BCFE-456F-AF77-59A4F8F5D50A", "", "echo '{}'").0,
            "{}\n"
        );
    }

    #[test]
    fn setup_succeeds_when_the_pane_and_the_preference_cannot_be_set() {
        let t = Tmp::new();
        std::fs::create_dir(t.0.join("path")).unwrap();
        write_program(&t.0.join("path/open"), "exit 1");
        write_program(&t.0.join("path/defaults"), "exit 1");
        write_program(&t.0.join("path/xattr"), "exit 0");
        write_program(&t.0.join("bd"), "exit 0");
        std::fs::write(t.0.join("setup.sh"), include_str!("../../setup.sh")).unwrap();
        let out = run_bash(&t.0, &["setup.sh"]);
        assert!(out.status.success(), "{out:?}");
    }

    #[test]
    fn upgrade_changes_nothing_when_a_source_file_is_missing() {
        let t = Tmp::new();
        let repo = make_repo(&t.0, "new");
        let dest = make_installed(&t.0);
        std::fs::remove_file(repo.join("setup.sh")).unwrap();
        let before = std::fs::read(dest.join(PLIST)).unwrap();
        let err = upgrade(
            &repo,
            Some(&dest),
            |_| -> anyhow::Result<()> { panic!("prepared an incomplete upgrade") },
            |_, ()| Ok(()),
        )
        .unwrap_err();
        assert!(err.to_string().contains("setup.sh"), "{err}");
        for f in ["dict-entry.css", "lookup.sh"] {
            let kept = std::fs::read_to_string(dest.join(f)).unwrap();
            assert_eq!(kept, format!("{f} old"));
        }
        assert_eq!(std::fs::read(dest.join(PLIST)).unwrap(), before);
        assert!(!dest.join("bd").exists());
    }

    #[test]
    fn the_shipped_workflow_holds_no_applescript() {
        assert!(!std::str::from_utf8(LATEST).unwrap().contains("osascript"));
    }

    #[test]
    fn synced_folder_is_searched_before_the_default() {
        let r = pref_roots(Path::new("/Users/me"), Some("~/Documents/Personal\n"));
        assert_eq!(
            r[0],
            Path::new("/Users/me/Documents/Personal/Alfred.alfredpreferences")
        );
        assert_eq!(r.len(), 2);
    }

    #[test]
    fn only_a_leading_tilde_means_the_home_folder() {
        let home = Path::new("/Users/me");
        let root = |s: &str| pref_roots(home, Some(s))[0].clone();
        assert_eq!(
            root("/Volumes/Sync~1/Alfred"),
            Path::new("/Volumes/Sync~1/Alfred/Alfred.alfredpreferences")
        );
        assert_eq!(root("~"), Path::new("/Users/me/Alfred.alfredpreferences"));
        assert_eq!(
            root("~other/Sync"),
            Path::new("~other/Sync/Alfred.alfredpreferences")
        );
    }

    #[test]
    fn no_sync_folder_falls_back_to_application_support() {
        let home = Path::new("/Users/me");
        let r = pref_roots(home, None);
        assert_eq!(
            r,
            [Path::new(
                "/Users/me/Library/Application Support/Alfred/Alfred.alfredpreferences"
            )]
        );
        assert_eq!(pref_roots(home, Some("  ")), r);
    }

    /// Scratch directory removed on drop.
    struct Tmp(PathBuf);
    impl Tmp {
        fn new() -> Self {
            let p = std::env::temp_dir().join(format!("bd-pkg-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&p).unwrap();
            Tmp(p)
        }
    }
    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    const SAY_UID: &str = "SAY-UID";

    /// A plist with one sayipa script object, inline (type 0) or external (type 8).
    fn say_plist(inline: bool, version: &str) -> Value {
        let cfg = if inline {
            "<key>type</key><integer>0</integer><key>scriptargtype</key><integer>0</integer><key>script</key><string>python3 sayipa.py</string>"
        } else {
            "<key>type</key><integer>8</integer><key>scriptargtype</key><integer>1</integer><key>escaping</key><integer>102</integer><key>script</key><string></string><key>scriptfile</key><string>sayipa.sh</string>"
        };
        plist(&format!(
            "<dict><key>bundleid</key><string>{BUNDLE_ID}</string><key>version</key><string>{version}</string><key>objects</key><array><dict><key>uid</key><string>{SAY_UID}</string><key>config</key><dict>{cfg}</dict></dict></array><key>uidata</key><dict/><key>connections</key><dict/></dict>"
        ))
    }

    /// A release folder holding every workflow file with `tag` as content.
    fn make_repo(root: &Path, tag: &str) -> PathBuf {
        let repo = root.join("repo");
        std::fs::create_dir_all(repo.join("AlfredExtraPane.app/Contents")).unwrap();
        for f in FILES
            .iter()
            .filter(|f| **f != PLIST && **f != "AlfredExtraPane.app")
        {
            std::fs::write(repo.join(f), format!("{f} {tag}")).unwrap();
        }
        std::fs::write(repo.join("AlfredExtraPane.app/Contents/exe"), tag).unwrap();
        say_plist(false, "2.0")
            .to_file_xml(repo.join(PLIST))
            .unwrap();
        repo
    }

    /// An installed workflow folder holding the `old` copy of everything.
    fn make_installed(root: &Path) -> PathBuf {
        let dest = root.join("installed");
        std::fs::create_dir_all(dest.join("AlfredExtraPane.app/Contents")).unwrap();
        for f in FILES
            .iter()
            .filter(|f| **f != PLIST && **f != "AlfredExtraPane.app")
        {
            std::fs::write(dest.join(f), format!("{f} old")).unwrap();
        }
        std::fs::write(dest.join("AlfredExtraPane.app/Contents/exe"), "old").unwrap();
        std::fs::write(dest.join("AlfredExtraPane.app/Contents/stale"), "old").unwrap();
        say_plist(true, "1.0")
            .to_file_xml(dest.join(PLIST))
            .unwrap();
        dest
    }

    fn say_config(plist_path: &Path) -> plist::Dictionary {
        let v = Value::from_file(plist_path).unwrap();
        v.as_dictionary().unwrap()["objects"].as_array().unwrap()[0]
            .as_dictionary()
            .unwrap()["config"]
            .as_dictionary()
            .unwrap()
            .clone()
    }

    #[test]
    fn upgrade_refreshes_every_workflow_file_and_the_app() {
        let t = Tmp::new();
        let repo = make_repo(&t.0, "new");
        let dest = make_installed(&t.0);
        upgrade(&repo, Some(&dest), |_| Ok(()), |_, ()| Ok(())).unwrap();
        for f in [
            "dict-entry.css",
            "extra-pane-config.json",
            "lookup.sh",
            "sayipa.sh",
        ] {
            assert_eq!(
                std::fs::read_to_string(dest.join(f)).unwrap(),
                format!("{f} new")
            );
        }
        let app = dest.join("AlfredExtraPane.app/Contents");
        assert_eq!(std::fs::read_to_string(app.join("exe")).unwrap(), "new");
        assert!(!app.join("stale").exists());
        assert!(!dest.join("AlfredExtraPane.app.new").exists());
        assert!(!dest.join("AlfredExtraPane.app.old").exists());
        assert!(dest.join("bd").exists());
    }

    #[test]
    fn upgrading_the_checkout_onto_itself_is_refused_and_truncates_nothing() {
        let t = Tmp::new();
        let repo = make_repo(&t.0, "new");
        let link = t.0.join("installed-link");
        std::os::unix::fs::symlink(&repo, &link).unwrap();
        let before = std::fs::read_to_string(repo.join("lookup.sh")).unwrap();
        assert!(upgrade(&repo, Some(&link), |_| Ok(()), |_, ()| Ok(())).is_err());
        assert_eq!(
            std::fs::read_to_string(repo.join("lookup.sh")).unwrap(),
            before
        );
        assert!(!before.is_empty());
    }

    #[test]
    fn upgrade_without_an_app_in_the_repo_keeps_the_installed_one() {
        let t = Tmp::new();
        let repo = make_repo(&t.0, "new");
        std::fs::remove_dir_all(repo.join("AlfredExtraPane.app")).unwrap();
        let dest = make_installed(&t.0);
        upgrade(&repo, Some(&dest), |_| Ok(()), |_, ()| Ok(())).unwrap();
        let exe = dest.join("AlfredExtraPane.app/Contents/exe");
        assert_eq!(std::fs::read_to_string(exe).unwrap(), "old");
    }

    #[test]
    fn upgrade_moves_an_inline_script_object_to_the_external_script_form() {
        let t = Tmp::new();
        let repo = make_repo(&t.0, "new");
        let dest = make_installed(&t.0);
        upgrade(&repo, Some(&dest), |_| Ok(()), |_, ()| Ok(())).unwrap();
        let c = say_config(&dest.join(PLIST));
        assert_eq!(c["type"].as_signed_integer(), Some(8));
        assert_eq!(c["scriptargtype"].as_signed_integer(), Some(1));
        assert_eq!(c["escaping"].as_signed_integer(), Some(102));
        assert_eq!(c["script"].as_string(), Some(""));
        assert_eq!(c["scriptfile"].as_string(), Some("sayipa.sh"));
        let v = Value::from_file(dest.join(PLIST)).unwrap();
        assert_eq!(
            v.as_dictionary().unwrap()["version"].as_string(),
            Some("2.0")
        );
        assert!(dest.join("info.plist.pre-2.0").exists());
        let temps: Vec<_> = std::fs::read_dir(&dest)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(temps.is_empty(), "{temps:?}");
    }

    /// Make `dir` read-only (no new files) for the guard's lifetime.
    struct ReadOnly(PathBuf);
    impl ReadOnly {
        fn new(dir: &Path) -> Self {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o555)).unwrap();
            ReadOnly(dir.to_path_buf())
        }
    }
    impl Drop for ReadOnly {
        fn drop(&mut self) {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755));
        }
    }

    #[test]
    fn a_failed_plist_write_leaves_the_original_intact() {
        let t = Tmp::new();
        let dest = make_installed(&t.0);
        let path = dest.join(PLIST);
        let before = std::fs::read(&path).unwrap();
        let _ro = ReadOnly::new(&dest);
        assert!(patch_plist(&path, &say_plist(false, "2.0")).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }

    #[test]
    fn a_failed_file_copy_leaves_the_plist_unpatched() {
        let t = Tmp::new();
        let repo = make_repo(&t.0, "new");
        let dest = make_installed(&t.0);
        let before = std::fs::read(dest.join(PLIST)).unwrap();
        std::fs::remove_file(repo.join("sayipa.sh")).unwrap();
        assert!(upgrade(&repo, Some(&dest), |_| Ok(()), |_, ()| Ok(())).is_err());
        assert_eq!(
            std::fs::read(dest.join(PLIST)).unwrap(),
            before,
            "the plist must not name scripts that were not installed"
        );
    }

    #[test]
    fn upgrade_waits_for_another_plist_editor() {
        let t = Tmp::new();
        let repo = make_repo(&t.0, "new");
        let dest = make_installed(&t.0);
        let (tx, rx) = std::sync::mpsc::channel();
        let held_dest = dest.clone();
        let editor = std::thread::spawn(move || {
            let _lock = crate::graph::lock_workflow(&held_dest).unwrap();
            tx.send(()).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(300));
        });
        rx.recv().unwrap();
        let start = std::time::Instant::now();
        upgrade(&repo, Some(&dest), |_| Ok(()), |_, ()| Ok(())).unwrap();
        assert!(start.elapsed() >= std::time::Duration::from_millis(250));
        editor.join().unwrap();
    }

    #[test]
    fn upgrade_installs_nothing_while_another_upgrade_holds_the_folder() {
        let t = Tmp::new();
        let repo = make_repo(&t.0, "new");
        let dest = make_installed(&t.0);
        let (tx, rx) = std::sync::mpsc::channel();
        let held_dest = dest.clone();
        let other = std::thread::spawn(move || {
            let _lock = crate::graph::lock_workflow(&held_dest).unwrap();
            tx.send(()).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(300));
            let app = held_dest.join("AlfredExtraPane.app");
            (
                std::fs::read_to_string(app.join("Contents/exe")).unwrap(),
                std::fs::read_to_string(held_dest.join("lookup.sh")).unwrap(),
                held_dest.join("AlfredExtraPane.app.new").exists(),
            )
        });
        rx.recv().unwrap();
        upgrade(&repo, Some(&dest), |_| Ok(()), |_, ()| Ok(())).unwrap();
        let (exe, script, staging) = other.join().unwrap();
        assert_eq!(
            (exe.as_str(), script.as_str(), staging),
            ("old", "lookup.sh old", false)
        );
    }

    #[test]
    fn a_deferred_migration_still_finds_the_old_server_binary() {
        let t = Tmp::new();
        let repo = make_repo(&t.0, "new");
        let dest = make_installed(&t.0);
        std::fs::write(dest.join("alfred-dict-server"), "old").unwrap();
        std::fs::write(dest.join("sayipa.py"), "old").unwrap();
        upgrade(&repo, Some(&dest), |_| Ok(()), |_, ()| Ok(())).unwrap();
        assert!(dest.join("alfred-dict-server").exists());
        assert!(!dest.join("sayipa.py").exists());
    }

    #[test]
    fn upgrade_refuses_another_workflow_and_writes_nothing() {
        let t = Tmp::new();
        let repo = make_repo(&t.0, "new");
        let dest = make_installed(&t.0);
        let other = std::fs::read_to_string(dest.join(PLIST))
            .unwrap()
            .replace(BUNDLE_ID, "com.example.other");
        std::fs::write(dest.join(PLIST), &other).unwrap();
        let err = upgrade(&repo, Some(&dest), |_| Ok(()), |_, ()| Ok(())).unwrap_err();
        assert!(format!("{err}").contains("another workflow"), "{err}");
        assert_eq!(std::fs::read_to_string(dest.join(PLIST)).unwrap(), other);
        assert_eq!(
            std::fs::read_to_string(dest.join("lookup.sh")).unwrap(),
            "lookup.sh old"
        );
        assert!(!dest.join("bd").exists());
    }

    #[test]
    fn a_failed_preparation_changes_nothing_in_the_workflow() {
        let t = Tmp::new();
        let repo = make_repo(&t.0, "new");
        let dest = make_installed(&t.0);
        let before = std::fs::read(dest.join(PLIST)).unwrap();
        let migrated = std::cell::Cell::new(false);
        let err = upgrade(
            &repo,
            Some(&dest),
            |_| -> anyhow::Result<()> { anyhow::bail!("a migration is running") },
            |_, ()| {
                migrated.set(true);
                Ok(())
            },
        )
        .unwrap_err();
        assert!(format!("{err}").contains("running"));
        assert!(!migrated.get());
        assert!(!dest.join("bd").exists(), "bd was installed");
        assert_eq!(
            std::fs::read_to_string(dest.join("lookup.sh")).unwrap(),
            "lookup.sh old"
        );
        assert_eq!(std::fs::read(dest.join(PLIST)).unwrap(), before);
    }

    #[test]
    fn an_edited_stylesheet_is_kept_as_a_backup() {
        let t = Tmp::new();
        let repo = make_repo(&t.0, "new");
        let dest = make_installed(&t.0);
        std::fs::write(dest.join("dict-entry.css"), "my colours").unwrap();
        upgrade(&repo, Some(&dest), |_| Ok(()), |_, ()| Ok(())).unwrap();
        assert_eq!(
            std::fs::read_to_string(dest.join("dict-entry.css.pre-2.0")).unwrap(),
            "my colours"
        );
        // an unchanged stylesheet leaves no backup
        let t2 = Tmp::new();
        let repo2 = make_repo(&t2.0, "new");
        let dest2 = make_installed(&t2.0);
        std::fs::copy(repo2.join("dict-entry.css"), dest2.join("dict-entry.css")).unwrap();
        upgrade(&repo2, Some(&dest2), |_| Ok(()), |_, ()| Ok(())).unwrap();
        assert!(!dest2.join("dict-entry.css.pre-2.0").exists());
        // a second edit before upgrading to the same version again gets its own backup
        std::fs::write(dest.join("dict-entry.css"), "my new colours").unwrap();
        upgrade(&repo, Some(&dest), |_| Ok(()), |_, ()| Ok(())).unwrap();
        let read = |n: &str| std::fs::read_to_string(dest.join(n)).unwrap();
        assert_eq!(read("dict-entry.css.pre-2.0"), "my colours");
        assert_eq!(read("dict-entry.css.pre-2.0-2"), "my new colours");
    }

    #[test]
    fn package_never_empties_the_checkout_or_an_unrelated_folder() {
        let t = Tmp::new();
        let repo = make_repo(&t.0, "new");
        for out in [repo.clone(), t.0.clone()] {
            assert!(package(&repo, &out).is_err());
            assert!(
                repo.join("lookup.sh").exists(),
                "{} was emptied",
                out.display()
            );
        }
        let unrelated = t.0.join("documents");
        std::fs::create_dir_all(&unrelated).unwrap();
        std::fs::write(unrelated.join("thesis.docx"), "years of work").unwrap();
        assert!(package(&repo, &unrelated).is_err());
        assert!(unrelated.join("thesis.docx").exists());
        // an installed workflow has info.plist and bd too, plus the user's own settings
        let installed = make_installed(&t.0);
        std::fs::write(installed.join("bd"), "bd").unwrap();
        assert!(package(&repo, &installed).is_err());
        assert!(
            installed.join("lookup.sh").exists(),
            "the installed workflow was emptied"
        );
        // a new folder, then the same folder holding that earlier build, are fine
        let build = repo.join("wfbuild");
        package(&repo, &build).unwrap();
        package(&repo, &build).unwrap();
        assert!(build.join("bd").is_file() && build.join(PLIST).is_file());
    }

    #[test]
    fn a_retry_after_a_stop_between_the_renames_keeps_the_installed_app() {
        let root = std::env::temp_dir().join(format!("bd-repl-{}", uuid::Uuid::new_v4()));
        let to = root.join("Pane.app");
        let old = root.join("Pane.app.old");
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join("bin"), "installed").unwrap();
        // the new copy cannot be made, so the retry fails, but the installed app is back
        assert!(replace_dir(&root.join("missing.app"), &to).is_err());
        assert_eq!(
            std::fs::read_to_string(to.join("bin")).unwrap(),
            "installed"
        );
        std::fs::remove_dir_all(&root).unwrap();
    }
}
