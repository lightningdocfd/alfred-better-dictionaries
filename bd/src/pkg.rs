//! `bd package` (release-ready workflow folder) and `bd upgrade` (in-place
//! upgrade of an installed workflow), replacing the old Python scripts.
use anyhow::{bail, Context, Result};
use plist::{Dictionary, Value};
use std::path::{Path, PathBuf};

use crate::graph::{self, Graph};
use crate::store::{copy_atomic, sibling};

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

fn dict(v: &mut Value) -> Result<&mut Dictionary> {
    v.as_dictionary_mut().context("not a dictionary")
}

fn uid_of(o: &Value) -> Option<String> {
    o.as_dictionary()?.get("uid")?.as_string().map(String::from)
}

/// Remove objects with their canvas metadata and all incoming and outgoing connections.
fn remove_objects(root: &mut Dictionary, removed: &[&str]) {
    if let Some(Value::Array(objects)) = root.get_mut("objects") {
        objects.retain(|o| !uid_of(o).is_some_and(|uid| removed.contains(&uid.as_str())));
    }
    if let Some(Value::Dictionary(ui)) = root.get_mut("uidata") {
        for uid in removed {
            ui.remove(uid);
        }
    }
    if let Some(Value::Dictionary(conns)) = root.get_mut("connections") {
        for uid in removed {
            conns.remove(uid);
        }
        for (_, list) in conns.iter_mut() {
            if let Value::Array(edges) = list {
                edges.retain(|edge| !removed.iter().any(|uid| connects_to(edge, uid)));
            }
        }
    }
}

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

fn remove_entry(path: &Path) -> std::io::Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => std::fs::remove_dir_all(path),
        Ok(_) => std::fs::remove_file(path),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

/// Stage the complete directory beside its destination before publishing it.
fn replace_dir(from: &Path, to: &Path) -> Result<()> {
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
fn swap_dir(new: &Path, to: &Path, _old: &Path) -> std::io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let new = std::ffi::CString::new(new.as_os_str().as_bytes())?;
    let to = std::ffi::CString::new(to.as_os_str().as_bytes())?;
    // SAFETY: Both paths are valid NUL-terminated strings.
    let status = unsafe { libc::renamex_np(new.as_ptr(), to.as_ptr(), libc::RENAME_SWAP) };
    if status == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

#[cfg(not(target_os = "macos"))]
fn swap_dir(new: &Path, to: &Path, old: &Path) -> std::io::Result<()> {
    std::fs::rename(to, old)?;
    if let Err(e) = std::fs::rename(new, to) {
        let _ = std::fs::rename(old, to);
        return Err(e);
    }
    remove_entry(old)
}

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
    check_sources(repo)?;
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

const ROUTER_ARGUMENT: &str = "31F0971B-EEAC-47C1-8132-C34467C22DD3";

/// Objects retired by the shared lookup interface.
const RETIRED_OBJECTS: &[&str] = &[
    ROUTER_ARGUMENT,
    graph::ROUTER,
    "144E72F0-97B5-44B6-BFB2-163409B9019B",
    "761778DB-3FD1-4498-9E85-CDE066A12538",
    "CE509E43-D9A7-4B99-AFA6-6FEEB4D26442",
    "EAFA3DE4-7416-4CD3-94A2-91E6A70F554B",
    "5D7A3F10-2B4E-4C8A-9E61-7A1C0B94D2E3",
    "B2E8C4A6-1D93-4F57-A0B8-6C3E9F1A7D52",
    "96B75A90-A8B0-4B61-85E7-91F01F0835E3",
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

/// Identify the exact script bodies generated by the two previous search implementations.
fn generated_search_id(script: &str) -> Option<&str> {
    script
        .trim_end()
        .strip_prefix("exec ./bd search \"")
        .and_then(|s| s.strip_suffix("\" \"$1\""))
        .or_else(|| graph::legacy_search_id(script))
        .filter(|id| crate::store::is_safe_id(id) && !id.contains(['"', '\n']))
}

fn inline_script(config: &Dictionary) -> Option<&str> {
    if config
        .get("scriptfile")
        .is_some_and(|file| file.as_string() != Some(""))
        || config.get("type")?.as_signed_integer()? != 0
        || config.get("scriptargtype")?.as_signed_integer()? != 1
    {
        return None;
    }
    config.get("script")?.as_string().map(str::trim_end)
}

/// Convert the stock lookup or a generated search while preserving its identity and display settings.
fn convert_search(object: &mut Value) -> Option<(String, Option<String>)> {
    if object_type(object)? != graph::SCRIPT_FILTER {
        return None;
    }
    let uid = uid_of(object)?;
    if RETIRED_OBJECTS.contains(&uid.as_str()) {
        return None;
    }
    let object = object.as_dictionary_mut()?;
    let config = object.get("config")?.as_dictionary()?;
    let script = inline_script(config)?;
    let dictionary = if uid == graph::LOOKUP_INPUT {
        if config.get("escaping")?.as_signed_integer()? != 102
            || !matches!(script,
                "[ -e .setup-done ] || { ./setup.sh >/dev/null 2>&1 && touch .setup-done; }\nexec ./bd lookup \"$1\""
                | r#"./lookup.sh "$1""#
                | r#"cat "$alfred_workflow_data/imported.json""#)
        {
            return None;
        }
        None
    } else {
        Some(generated_search_id(script)?.to_owned())
    };
    let title = config
        .get("title")
        .and_then(Value::as_string)
        .unwrap_or_default();
    let mut keyword = graph::keyword_config(title);
    for key in ["keyword", "subtext", "withspace"] {
        if let Some(value) = config.get(key) {
            keyword.insert(key.into(), value.clone());
        }
    }
    object.insert("type".into(), graph::KEYWORD.into());
    object.insert("version".into(), Value::Integer(1.into()));
    object.insert("config".into(), Value::Dictionary(keyword));
    Some((uid, dictionary))
}

fn default_destination<'a>(conns: &'a Dictionary, uid: &str) -> Option<&'a str> {
    let mut edges = conns
        .get(uid)?
        .as_array()?
        .iter()
        .filter_map(Value::as_dictionary)
        .filter(|edge| {
            !edge.contains_key("sourceoutputuid")
                && edge.get("modifiers").and_then(Value::as_signed_integer) == Some(0)
        });
    let destination = edges.next()?.get("destinationuid")?.as_string()?;
    edges.next().is_none().then_some(destination)
}

/// Attach existing search triggers to the shared interface and remove the retired graph.
fn update_lookup_graph(wf: &mut Graph, release: &Dictionary) -> Result<()> {
    if find_object(release, graph::LOOKUP_UI).is_none() {
        return Ok(());
    }
    add_objects(
        &mut wf.root,
        release,
        &[graph::LOOKUP_UI, graph::LOOKUP_DISPATCH],
    );
    let objects = wf
        .root
        .get_mut("objects")
        .and_then(Value::as_array_mut)
        .context("objects")?;
    let feeders: Vec<_> = objects
        .iter()
        .filter(|o| {
            matches!(
                object_type(o),
                Some(
                    "alfred.workflow.trigger.hotkey"
                        | "alfred.workflow.trigger.fallback"
                        | "alfred.workflow.utility.junction"
                )
            )
        })
        .filter_map(uid_of)
        .collect();
    let converted: Vec<_> = objects.iter_mut().filter_map(convert_search).collect();
    let mut targets = std::collections::HashMap::new();
    for (uid, dictionary) in converted {
        let target = match dictionary {
            Some(id) => wf.add_dictionary_argument(&id)?.0,
            None => graph::LOOKUP_UI.to_owned(),
        };
        let conns = wf
            .root
            .get_mut("connections")
            .and_then(Value::as_dictionary_mut)
            .context("connections")?;
        if let Some(Value::Array(edges)) = conns.get_mut(&uid) {
            edges.retain(|edge| {
                ![
                    graph::LOOKUP_OPENER,
                    graph::PRONOUNCE,
                    ROUTER_ARGUMENT,
                    graph::ROUTER,
                ]
                .iter()
                .any(|old| connects_to(edge, old))
            });
        }
        wf.connect(&uid, &target, 0, None)?;
        targets.insert(uid, target);
    }
    let conns = wf
        .root
        .get_mut("connections")
        .and_then(Value::as_dictionary_mut)
        .context("connections")?;
    // An explicit default route can still select a dictionary through its old junction.
    let router_target = default_destination(conns, graph::ROUTER)
        .and_then(|uid| {
            targets
                .get(uid)
                .or_else(|| default_destination(conns, uid).and_then(|dest| targets.get(dest)))
        })
        .map_or(graph::LOOKUP_UI, String::as_str)
        .to_owned();
    targets.insert(ROUTER_ARGUMENT.into(), router_target.clone());
    targets.insert(graph::ROUTER.into(), router_target);
    for feeder in feeders {
        let Some(edges) = conns.get_mut(&feeder).and_then(Value::as_array_mut) else {
            continue;
        };
        for edge in edges.iter_mut().filter_map(Value::as_dictionary_mut) {
            if let Some(target) = edge
                .get("destinationuid")
                .and_then(Value::as_string)
                .and_then(|uid| targets.get(uid))
            {
                edge.insert("destinationuid".into(), target.as_str().into());
            }
        }
    }
    remove_objects(&mut wf.root, RETIRED_OBJECTS);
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

/// Update the installed graph and scripts while retaining local settings.
fn patch_plist(path: &Path, new: &Value) -> Result<()> {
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
    for key in ["version", "createdby", "webaddress"] {
        if let Some(value) = release.get(key) {
            wf.root.insert(key.into(), value.clone());
        }
    }
    if wf.root != original {
        wf.save()?;
    }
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
    let new = Value::from_file(repo.join(PLIST))?;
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
    for name in ["info.plist.orig", PLIST] {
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
        package, patch_plist, pref_roots, replace_dir, uid_of, upgrade, BUNDLE_ID, FILES, PLIST,
    };
    use plist::Value;
    use std::path::{Path, PathBuf};

    fn plist(xml: &str) -> Value {
        let doc = format!("<?xml version=\"1.0\"?><plist version=\"1.0\">{xml}</plist>");
        Value::from_reader_xml(doc.as_bytes()).unwrap()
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

    const V011: &[u8] = include_bytes!("../testdata/info-0.11.0.plist");
    const UI: &str = "5A9E0001-0000-4000-8000-000000000001";
    const DISPATCH: &str = "5A9E0002-0000-4000-8000-000000000002";
    const REMOVED: &[&str] = &[
        "31F0971B-EEAC-47C1-8132-C34467C22DD3",
        "F7170828-96FA-4241-A50B-974496E7A1FC",
        "144E72F0-97B5-44B6-BFB2-163409B9019B",
        "761778DB-3FD1-4498-9E85-CDE066A12538",
        "CE509E43-D9A7-4B99-AFA6-6FEEB4D26442",
        "EAFA3DE4-7416-4CD3-94A2-91E6A70F554B",
        "5D7A3F10-2B4E-4C8A-9E61-7A1C0B94D2E3",
        "B2E8C4A6-1D93-4F57-A0B8-6C3E9F1A7D52",
    ];

    fn assert_graph_integrity(wf: &Value) {
        let root = wf.as_dictionary().unwrap();
        let uids: std::collections::HashSet<_> = root["objects"]
            .as_array()
            .unwrap()
            .iter()
            .map(|o| uid_of(o).unwrap())
            .collect();
        assert_eq!(uids.len(), root["objects"].as_array().unwrap().len());
        for removed in REMOVED {
            assert!(!uids.contains(*removed), "{removed}");
        }
        for uid in root["uidata"].as_dictionary().unwrap().keys() {
            assert!(uids.contains(uid), "dangling uidata: {uid}");
        }
        for (src, edges) in root["connections"].as_dictionary().unwrap() {
            assert!(uids.contains(src), "dangling source: {src}");
            for edge in edges.as_array().unwrap() {
                let dest = edge.as_dictionary().unwrap()["destinationuid"]
                    .as_string()
                    .unwrap();
                assert!(uids.contains(dest), "dangling destination: {src} -> {dest}");
            }
        }
    }

    #[test]
    fn the_stock_graph_launches_the_ui_and_dispatches_its_result() {
        use crate::graph::{LOOKUP_INPUT, LOOKUP_OPENER, PRONOUNCE};
        let wf = read(LATEST);
        let root = wf.as_dictionary().unwrap();
        for (uid, kind) in [
            (LOOKUP_INPUT, "alfred.workflow.input.keyword"),
            (UI, "alfred.workflow.userinterface.alfredui"),
            (DISPATCH, "alfred.workflow.utility.conditional"),
        ] {
            assert_eq!(
                super::find_object(root, uid).and_then(super::object_type),
                Some(kind)
            );
        }
        assert_eq!(
            config(&wf, LOOKUP_INPUT)["keyword"].as_string(),
            Some("lookup")
        );
        assert_eq!(
            config(&wf, LOOKUP_INPUT)["argumenttype"].as_signed_integer(),
            Some(1)
        );
        let ui = config(&wf, UI);
        assert_eq!(ui["path"].as_string(), Some("lookup.alfredui"));
        assert_eq!(ui["launchmode"].as_signed_integer(), Some(0));
        assert_eq!(ui["stackview"].as_boolean(), Some(false));
        let rules = config(&wf, DISPATCH)["conditions"].as_array().unwrap();
        let [empty, say] = rules.as_slice() else {
            panic!("{rules:?}")
        };
        let empty = empty.as_dictionary().unwrap();
        let say = say.as_dictionary().unwrap();
        assert_eq!(empty["inputstring"].as_string(), Some("{query}"));
        assert_eq!(empty["matchstring"].as_string(), Some(""));
        assert_eq!(say["inputstring"].as_string(), Some("{var:bd_action}"));
        assert_eq!(say["matchstring"].as_string(), Some("say"));
        assert_eq!(say["matchmode"].as_signed_integer(), Some(0));
        assert_eq!(
            config(&wf, PRONOUNCE)["scriptfile"].as_string(),
            Some("sayipa.sh")
        );
        let dispatch = root["connections"].as_dictionary().unwrap()[DISPATCH]
            .as_array()
            .unwrap();
        assert_eq!(dispatch.len(), 2);
        assert_eq!(edges(&wf, DISPATCH, LOOKUP_OPENER), 1);
        assert_eq!(edges(&wf, DISPATCH, PRONOUNCE), 1);
        for edge in dispatch {
            let edge = edge.as_dictionary().unwrap();
            let output = edge.get("sourceoutputuid").and_then(Value::as_string);
            assert_ne!(output, empty["uid"].as_string());
            assert_eq!(
                output == say["uid"].as_string(),
                edge["destinationuid"].as_string() == Some(PRONOUNCE)
            );
            assert_eq!(edge["modifiers"].as_signed_integer(), Some(0));
        }
        assert_eq!(edges(&wf, LOOKUP_INPUT, UI), 1);
        assert_eq!(edges(&wf, UI, DISPATCH), 1);
        assert_graph_integrity(&wf);
    }

    #[test]
    fn upgrade_converts_both_generations_of_graph_and_preserves_customizations() {
        use crate::graph::{Graph, LOOKUP_INPUT, LOOKUP_OPENER, PRONOUNCE};
        for (bytes, direct_bd) in [(V011, true), (BEFORE, false)] {
            let t = Tmp::new();
            let repo = make_repo(&t.0, "new");
            std::fs::write(repo.join(PLIST), LATEST).unwrap();
            let dest = make_installed(&t.0);
            let path = dest.join(PLIST);
            std::fs::write(&path, bytes).unwrap();
            let mut old = Graph::load(&path).unwrap();
            let mut searches = Vec::new();
            for (index, id) in ["book-a", "book-b", "book-c"].into_iter().enumerate() {
                let script = if direct_bd {
                    crate::graph::search_script(id)
                } else {
                    generated_search(id)
                };
                let script = if index == 2 && !direct_bd {
                    format!("echo edited\n{script}")
                } else {
                    script
                };
                let uid = old
                    .new_script_filter(&format!("title {id}"), &script, id)
                    .unwrap();
                if index == 2 && direct_bd {
                    let objects = old.root.get_mut("objects").unwrap().as_array_mut().unwrap();
                    let edited = objects.last_mut().unwrap().as_dictionary_mut().unwrap();
                    let config = edited
                        .get_mut("config")
                        .unwrap()
                        .as_dictionary_mut()
                        .unwrap();
                    config.insert("type".into(), Value::Integer(8.into()));
                    config.insert("scriptfile".into(), "my-search.sh".into());
                }
                let hotkey = old.new_hotkey(id).unwrap();
                let fallback = old.new_fallback(id, id).unwrap();
                let junction = old.new_junction().unwrap();
                old.connect(
                    crate::graph::ROUTER,
                    &junction,
                    0,
                    Some("92307DED-E117-458E-BCD0-06C64248AB1F"),
                )
                .unwrap();
                for feeder in [&hotkey, &fallback, &junction] {
                    old.connect(feeder, &uid, 0, None).unwrap();
                }
                old.connect(&uid, LOOKUP_OPENER, 0, None).unwrap();
                old.connect(&uid, PRONOUNCE, 1048576, None).unwrap();
                old.connect(&uid, REMOVED[6], 524288, None).unwrap();
                searches.push((uid, id, [hotkey, fallback, junction]));
            }
            let lookup_hotkey = old.new_hotkey("lookup").unwrap();
            old.connect(&lookup_hotkey, LOOKUP_INPUT, 0, None).unwrap();
            if !direct_bd {
                old.root
                    .get_mut("connections")
                    .unwrap()
                    .as_dictionary_mut()
                    .unwrap()
                    .remove(LOOKUP_INPUT);
                old.connect(LOOKUP_INPUT, REMOVED[0], 0, None).unwrap();
            }
            for (uid, keyword) in [(LOOKUP_INPUT, "words"), (&searches[0].0, "my-book")] {
                let objects = old.root.get_mut("objects").unwrap().as_array_mut().unwrap();
                let obj = objects
                    .iter_mut()
                    .find(|o| uid_of(o).as_deref() == Some(uid))
                    .unwrap();
                let c = obj
                    .as_dictionary_mut()
                    .unwrap()
                    .get_mut("config")
                    .unwrap()
                    .as_dictionary_mut()
                    .unwrap();
                c.insert("keyword".into(), keyword.into());
                c.insert("withspace".into(), Value::Boolean(false));
                c.insert("subtext".into(), "my subtitle".into());
            }
            old.save().unwrap();
            let original = Value::Dictionary(old.root);
            let backup = dest.join("info.plist.orig");
            std::fs::copy(&path, &backup).unwrap();
            let run = || upgrade(&repo, Some(&dest), |_| Ok(()), |_, ()| Ok(())).unwrap();
            run();
            let results = [&path, &backup].map(|p| std::fs::read(p).unwrap());
            for bytes in &results {
                let wf = read(bytes);
                let after = wf.as_dictionary().unwrap();
                let before = original.as_dictionary().unwrap();
                let check_keyword = |uid: &str, keyword| {
                    assert_eq!(
                        super::find_object(after, uid).and_then(super::object_type),
                        Some("alfred.workflow.input.keyword")
                    );
                    let cfg = config(&wf, uid);
                    assert_eq!(cfg["keyword"].as_string(), Some(keyword));
                    assert_eq!(cfg["text"], config(&original, uid)["title"]);
                    assert!(!cfg.contains_key("script"));
                    assert_eq!(
                        after["uidata"].as_dictionary().unwrap()[uid],
                        before["uidata"].as_dictionary().unwrap()[uid]
                    );
                };
                check_keyword(LOOKUP_INPUT, "words");
                assert_eq!(
                    config(&wf, LOOKUP_INPUT)["withspace"].as_boolean(),
                    Some(false)
                );
                assert_eq!(edges(&wf, LOOKUP_INPUT, UI), 1);
                assert_eq!(edges(&wf, &lookup_hotkey, UI), 1);
                assert_eq!(edges(&wf, UI, DISPATCH), 1);
                for (index, (uid, id, feeders)) in searches.iter().enumerate() {
                    if index == 2 {
                        assert_eq!(
                            super::find_object(after, uid),
                            super::find_object(before, uid)
                        );
                        for feeder in feeders {
                            assert_eq!(edges(&wf, feeder, uid), 1);
                        }
                        assert_eq!(edges(&wf, uid, LOOKUP_OPENER), 1);
                        assert_eq!(edges(&wf, uid, PRONOUNCE), 1);
                        assert_eq!(
                            after["connections"].as_dictionary().unwrap()[uid]
                                .as_array()
                                .unwrap()
                                .len(),
                            2
                        );
                        continue;
                    }
                    check_keyword(uid, if index == 0 { "my-book" } else { "" });
                    if index == 0 {
                        assert_eq!(config(&wf, uid)["withspace"].as_boolean(), Some(false));
                        assert_eq!(config(&wf, uid)["subtext"].as_string(), Some("my subtitle"));
                    }
                    let out = after["connections"].as_dictionary().unwrap()[uid]
                        .as_array()
                        .unwrap();
                    assert_eq!(out.len(), 1);
                    let argument = out[0].as_dictionary().unwrap()["destinationuid"]
                        .as_string()
                        .unwrap();
                    assert_eq!(
                        super::find_object(after, argument).and_then(super::object_type),
                        Some("alfred.workflow.utility.argument")
                    );
                    let cfg = config(&wf, argument);
                    assert_eq!(
                        cfg["variables"].as_dictionary().unwrap()["dict_id"].as_string(),
                        Some(*id)
                    );
                    assert_eq!(cfg["passthroughargument"].as_boolean(), Some(true));
                    assert_eq!(edges(&wf, argument, UI), 1);
                    for feeder in feeders {
                        assert_eq!(edges(&wf, feeder, argument), 1);
                        assert_eq!(edges(&wf, feeder, uid), 0);
                    }
                }
                assert_graph_integrity(&wf);
                let all_scripts = scripts(&wf);
                for gone in ["osascript", "./lookup.sh"] {
                    assert!(all_scripts.iter().all(|script| !script.contains(gone)));
                }
            }
            let graph = Graph::load(&path).unwrap();
            for id in ["book-a", "book-b", "book-c"] {
                assert!(graph.has_search_for(id));
            }
            run();
            assert_eq!([&path, &backup].map(|p| std::fs::read(p).unwrap()), results);
            assert_eq!(
                std::fs::read(dest.join("info.plist.pre-0.12.0")).unwrap(),
                {
                    let mut xml = Vec::new();
                    original.to_writer_xml(&mut xml).unwrap();
                    xml
                }
            );
        }
    }

    #[test]
    fn upgrade_keeps_custom_lookup_scripts_and_their_surviving_edges() {
        let t = Tmp::new();
        let path = t.0.join(PLIST);
        for (key, edit) in [
            ("script", "exec ./bd lookup custom"),
            ("scriptfile", "my-lookup.sh"),
        ] {
            std::fs::write(&path, V011).unwrap();
            let mut old = super::Graph::load(&path).unwrap();
            let lookup = old
                .root
                .get_mut("objects")
                .unwrap()
                .as_array_mut()
                .unwrap()
                .iter_mut()
                .find(|o| uid_of(o).as_deref() == Some(super::graph::LOOKUP_INPUT))
                .unwrap()
                .as_dictionary_mut()
                .unwrap();
            lookup
                .get_mut("config")
                .unwrap()
                .as_dictionary_mut()
                .unwrap()
                .insert(key.into(), edit.into());
            let custom = lookup.clone();
            let hotkey = old.new_hotkey("custom lookup").unwrap();
            old.connect(&hotkey, super::graph::LOOKUP_INPUT, 0, None)
                .unwrap();
            old.save().unwrap();
            patch_plist(&path, &read(LATEST)).unwrap();
            let after = Value::from_file(&path).unwrap();
            let lookup = super::graph::LOOKUP_INPUT;
            assert_eq!(
                super::find_object(after.as_dictionary().unwrap(), lookup),
                Some(&Value::Dictionary(custom))
            );
            assert_eq!(edges(&after, &hotkey, lookup), 1);
            assert_eq!(edges(&after, lookup, super::graph::LOOKUP_OPENER), 1);
            assert_eq!(edges(&after, lookup, super::graph::PRONOUNCE), 1);
            assert_eq!(edges(&after, lookup, REMOVED[6]), 0);
            assert_eq!(edges(&after, lookup, UI), 0);
            assert_graph_integrity(&after);
        }
    }

    #[test]
    fn upgrade_rewires_triggers_into_the_two_stage_router_before_removing_it() {
        let t = Tmp::new();
        let path = t.0.join(PLIST);
        for scoped in [false, true] {
            std::fs::write(&path, BEFORE).unwrap();
            let mut old = super::Graph::load(&path).unwrap();
            let lookup = super::graph::LOOKUP_INPUT;
            let router = super::graph::ROUTER;
            let input = old
                .root
                .get_mut("objects")
                .unwrap()
                .as_array_mut()
                .unwrap()
                .iter_mut()
                .find(|o| uid_of(o).as_deref() == Some(lookup))
                .unwrap()
                .as_dictionary_mut()
                .unwrap();
            input
                .get_mut("config")
                .unwrap()
                .as_dictionary_mut()
                .unwrap()
                .insert(
                    "script".into(),
                    r#"cat "$alfred_workflow_data/imported.json""#.into(),
                );
            old.connect(lookup, REMOVED[0], 0, None).unwrap();
            let hotkey = old.new_hotkey("router").unwrap();
            let fallback = old.new_fallback("router", "Router lookup").unwrap();
            old.connect(&hotkey, REMOVED[0], 0, None).unwrap();
            old.connect(&fallback, router, 0, None).unwrap();
            let mut search = None;
            if scoped {
                let junction = old.new_junction().unwrap();
                let keyword = old
                    .new_script_filter("Book", &generated_search("book"), "book")
                    .unwrap();
                old.connect(router, &junction, 0, None).unwrap();
                old.connect(&junction, &keyword, 0, None).unwrap();
                search = Some(keyword);
            }
            old.save().unwrap();
            patch_plist(&path, &read(LATEST)).unwrap();
            let after = Value::from_file(&path).unwrap();
            let conns = after.as_dictionary().unwrap()["connections"]
                .as_dictionary()
                .unwrap();
            let target = search.as_ref().map_or(UI, |uid| {
                conns[uid].as_array().unwrap()[0].as_dictionary().unwrap()["destinationuid"]
                    .as_string()
                    .unwrap()
            });
            assert_eq!(edges(&after, lookup, UI), 1);
            for trigger in [hotkey, fallback] {
                assert_eq!(edges(&after, &trigger, target), 1);
            }
            assert_graph_integrity(&after);
        }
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

    #[test]
    fn upgrading_replaces_the_reset_dialog_and_adds_the_result_notifications_once() {
        use crate::graph::{IMPORT_NOTIFICATION, RESET_ACTION, RESET_KEYWORD, RESET_NOTIFICATION};
        let t = Tmp::new();
        let path = t.0.join(PLIST);
        let mut old = read(BEFORE);
        let objects = old
            .as_dictionary_mut()
            .unwrap()
            .get_mut("objects")
            .unwrap()
            .as_array_mut()
            .unwrap();
        let reset = objects
            .iter_mut()
            .find(|o| uid_of(o).as_deref() == Some(RESET_KEYWORD))
            .unwrap();
        reset
            .as_dictionary_mut()
            .unwrap()
            .get_mut("config")
            .unwrap()
            .as_dictionary_mut()
            .unwrap()
            .insert("keyword".into(), ".wipe".into());
        old.to_file_xml(&path).unwrap();
        for _ in 0..2 {
            patch_plist(&path, &read(LATEST)).unwrap();
        }
        let wf = Value::from_file(&path).unwrap();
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
    fn a_factory_reset_accepts_an_upgraded_backup() {
        let t = Tmp::new();
        let backup = t.0.join("info.plist.orig");
        std::fs::write(&backup, BEFORE).unwrap();
        patch_plist(&backup, &read(LATEST)).unwrap();
        std::fs::write(t.0.join(PLIST), LATEST).unwrap();
        let data =
            crate::store::DataDir::create(t.0.join("Workflow Data").join(BUNDLE_ID)).unwrap();
        crate::reset::run(&data, &t.0).unwrap();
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

    fn run_ui(dir: &Path, query: &[&str]) -> std::process::Output {
        let ui = dir.join("lookup.alfredui");
        std::fs::create_dir_all(&ui).unwrap();
        std::fs::write(
            ui.join("ui.sh"),
            include_str!("../../lookup.alfredui/ui.sh"),
        )
        .unwrap();
        let mut args = vec![
            "-c",
            "cd lookup.alfredui && exec /bin/bash ./ui.sh \"$@\"",
            "ui.sh",
        ];
        args.extend_from_slice(query);
        run_bash(dir, &args)
    }

    #[test]
    fn the_ui_preview_starts_without_a_source() {
        let ui: serde_json::Value =
            serde_json::from_str(include_str!("../../lookup.alfredui/ui.json")).unwrap();
        let preview = ui["window"]["root"]["components"]
            .as_array()
            .unwrap()
            .iter()
            .find(|component| component["id"] == "preview")
            .unwrap();
        assert_eq!(preview["type"], "webkitview");
        assert!(preview.get("src").is_none());
    }

    #[test]
    fn the_ui_runs_bd_after_setup_or_marker_failure_with_an_optional_query() {
        for (setup, query, expected) in [
            ("exit 1", vec!["retry"], "ui:2:<retry>"),
            ("exit 0", vec!["a b"], "ui:2:<a b>"),
            ("exit 0", vec![], "ui:2:<>"),
        ] {
            let t = Tmp::new();
            let bin = t.0.join("path");
            std::fs::create_dir(&bin).unwrap();
            write_program(&bin.join("xattr"), "exit 1");
            write_program(&bin.join("touch"), "exit 1");
            write_program(&t.0.join("setup.sh"), setup);
            write_program(&t.0.join("bd"), r#"printf '%s:%s:<%s>\n' "$1" "$#" "$2""#);
            let out = run_ui(&t.0, &query);
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            assert_eq!(String::from_utf8_lossy(&out.stdout).trim_end(), expected);
            assert!(!t.0.join(".setup-done").exists());
        }
    }

    #[test]
    fn a_missing_or_failing_ui_backend_prints_one_error_row_and_stops_the_pulse() {
        let t = Tmp::new();
        std::fs::write(t.0.join(".setup-done"), "").unwrap();
        std::fs::write(t.0.join(".dequarantined"), "").unwrap();
        for fails in [false, true] {
            if fails {
                write_program(&t.0.join("bd"), "echo partial; exit 1");
            }
            let out = run_ui(&t.0, &["query"]);
            assert!(out.status.success());
            let action: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
            let rows = action["update"]["ids"]["results"]["data"]["src"]
                .as_array()
                .unwrap();
            assert_eq!(rows.len(), 1);
            assert!(rows[0]["title.text"]
                .as_str()
                .is_some_and(|s| !s.is_empty()));
            assert_eq!(rows[0]["open"], "");
            assert_eq!(rows[0]["page"], "");
            assert!(action["update"]["ids"].get("preview").is_none());
            assert_eq!(action["pulse"], serde_json::json!({"interval": 0}));
        }
    }

    #[test]
    fn the_ui_clears_quarantine_on_bd_even_with_an_existing_marker() {
        let t = Tmp::new();
        let bin = t.0.join("path");
        std::fs::create_dir(&bin).unwrap();
        std::fs::write(t.0.join(".setup-done"), "").unwrap();
        std::fs::write(t.0.join(".dequarantined"), "").unwrap();
        std::fs::write(t.0.join("quarantine"), "").unwrap();
        write_program(
            &bin.join("xattr"),
            r#"
case "$1" in
  -p) [ "$2:$3" = "com.apple.quarantine:./bd" ] && [ -f quarantine ] ;;
  -dr) [ "$2:$3" = "com.apple.quarantine:." ] && rm quarantine ;;
esac"#,
        );
        write_program(&t.0.join("bd"), "test ! -e quarantine && echo ran");
        let out = run_ui(&t.0, &["query"]);
        assert!(out.status.success());
        assert_eq!(out.stdout, b"ran\n");
        assert!(!t.0.join("quarantine").exists());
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
    fn the_import_list_is_not_polluted_by_setup_output() {
        assert_eq!(
            run_script("C6850BD6-BCFE-456F-AF77-59A4F8F5D50A", "", "echo '{}'").0,
            "{}\n"
        );
    }

    #[test]
    fn setup_never_calls_open_or_defaults() {
        let t = Tmp::new();
        std::fs::create_dir(t.0.join("path")).unwrap();
        write_program(&t.0.join("path/open"), "touch unexpected-open; exit 1");
        write_program(
            &t.0.join("path/defaults"),
            "touch unexpected-defaults; exit 1",
        );
        write_program(&t.0.join("path/xattr"), "exit 0");
        write_program(&t.0.join("bd"), "exit 0");
        std::fs::write(t.0.join("setup.sh"), include_str!("../../setup.sh")).unwrap();
        let out = run_bash(&t.0, &["setup.sh"]);
        assert!(out.status.success(), "{out:?}");
        assert!(!t.0.join("unexpected-open").exists());
        assert!(!t.0.join("unexpected-defaults").exists());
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
        std::fs::create_dir(&repo).unwrap();
        for f in FILES
            .iter()
            .filter(|f| **f != PLIST && **f != "lookup.alfredui")
        {
            std::fs::write(repo.join(f), format!("{f} {tag}")).unwrap();
        }
        let ui = repo.join("lookup.alfredui");
        std::fs::create_dir(&ui).unwrap();
        std::fs::write(ui.join("ui.json"), "{}").unwrap();
        write_program(&ui.join("ui.sh"), tag);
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
            .filter(|f| **f != PLIST && **f != "lookup.alfredui")
        {
            std::fs::write(dest.join(f), format!("{f} old")).unwrap();
        }
        std::fs::write(dest.join("AlfredExtraPane.app/Contents/exe"), "old").unwrap();
        std::fs::write(dest.join("AlfredExtraPane.app/Contents/stale"), "old").unwrap();
        let ui = dest.join("lookup.alfredui");
        std::fs::create_dir(&ui).unwrap();
        std::fs::write(ui.join("ui.json"), "old").unwrap();
        std::fs::write(ui.join("stale"), "old").unwrap();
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
    fn upgrade_replaces_the_ui_directory_and_refreshes_workflow_files() {
        let t = Tmp::new();
        let repo = make_repo(&t.0, "new");
        let dest = make_installed(&t.0);
        std::fs::write(dest.join("lookup.alfredui.new"), "interrupted").unwrap();
        upgrade(&repo, Some(&dest), |_| Ok(()), |_, ()| Ok(())).unwrap();
        for f in ["dict-entry.css", "lookup.sh", "sayipa.sh"] {
            assert_eq!(
                std::fs::read_to_string(dest.join(f)).unwrap(),
                format!("{f} new")
            );
        }
        for f in ["ui.json", "ui.sh"] {
            assert_eq!(
                std::fs::read(dest.join("lookup.alfredui").join(f)).unwrap(),
                std::fs::read(repo.join("lookup.alfredui").join(f)).unwrap()
            );
        }
        for gone in [
            "lookup.alfredui/stale",
            "lookup.alfredui.new",
            "lookup.alfredui.old",
        ] {
            assert!(!dest.join(gone).exists(), "{gone}");
        }
        assert!(dest.join("bd").exists());
    }

    #[test]
    fn upgrade_removes_the_old_pane_and_both_forms_of_staging_copy() {
        let t = Tmp::new();
        let repo = make_repo(&t.0, "new");
        let dest = make_installed(&t.0);
        std::fs::create_dir_all(dest.join("AlfredExtraPane.app.new/Contents")).unwrap();
        std::fs::write(dest.join("AlfredExtraPane.app.old"), "old").unwrap();
        std::fs::write(dest.join("extra-pane-config.json"), "{}").unwrap();
        std::fs::write(dest.join("extra-pane-config.json.new"), "{}").unwrap();
        std::fs::write(dest.join("extra-pane-config.json.old"), "{}").unwrap();
        upgrade(&repo, Some(&dest), |_| Ok(()), |_, ()| Ok(())).unwrap();
        for gone in [
            "AlfredExtraPane.app",
            "AlfredExtraPane.app.new",
            "AlfredExtraPane.app.old",
            "extra-pane-config.json",
            "extra-pane-config.json.new",
            "extra-pane-config.json.old",
        ] {
            assert!(!dest.join(gone).exists(), "{gone}");
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn upgrade_stops_only_the_pane_running_inside_the_destination() {
        struct Pane(std::process::Child);

        impl Drop for Pane {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }

        let t = Tmp::new();
        let repo = make_repo(&t.0, "new");
        let dest = make_installed(&t.0);
        let start = |base: &Path| {
            std::fs::create_dir_all(base).unwrap();
            let exe = base.join("AlfredExtraPane");
            std::fs::copy(std::env::current_exe().unwrap(), &exe).unwrap();
            Pane(
                std::process::Command::new(exe)
                    .args(["--ignored", "--exact", "legacy_server::tests::fake_server"])
                    .stdout(std::process::Stdio::null())
                    .spawn()
                    .unwrap(),
            )
        };
        let mut inside = start(&dest);
        let mut outside = start(&t.0.join("installed-other"));
        assert!(inside.0.try_wait().unwrap().is_none());
        assert!(outside.0.try_wait().unwrap().is_none());
        upgrade(&repo, Some(&dest), |_| Ok(()), |_, ()| Ok(())).unwrap();
        for _ in 0..100 {
            if inside.0.try_wait().unwrap().is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(inside.0.try_wait().unwrap().is_some());
        assert!(outside.0.try_wait().unwrap().is_none());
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
    fn upgrade_refuses_an_incomplete_ui_before_installing_anything() {
        let t = Tmp::new();
        let repo = make_repo(&t.0, "new");
        let dest = make_installed(&t.0);
        let before = std::fs::read(dest.join(PLIST)).unwrap();
        std::fs::remove_file(repo.join("lookup.alfredui/ui.sh")).unwrap();
        let error = upgrade(&repo, Some(&dest), |_| Ok(()), |_, ()| Ok(())).unwrap_err();
        assert!(error.to_string().contains("lookup.alfredui"), "{error}");
        assert!(!dest.join("bd").exists());
        assert_eq!(std::fs::read(dest.join(PLIST)).unwrap(), before);
        assert_eq!(
            std::fs::read_to_string(dest.join("lookup.alfredui/ui.json")).unwrap(),
            "old"
        );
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
    fn upgrade_leaves_the_live_graph_untouched_if_the_original_cannot_be_patched() {
        let t = Tmp::new();
        let repo = make_repo(&t.0, "new");
        std::fs::write(repo.join(PLIST), LATEST).unwrap();
        let dest = make_installed(&t.0);
        let live = dest.join(PLIST);
        std::fs::write(&live, V011).unwrap();
        std::fs::write(dest.join("info.plist.orig"), "broken plist").unwrap();
        assert!(upgrade(&repo, Some(&dest), |_| Ok(()), |_, ()| Ok(())).is_err());
        assert_eq!(std::fs::read(&live).unwrap(), V011);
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
            let ui = held_dest.join("lookup.alfredui");
            (
                std::fs::read_to_string(ui.join("ui.json")).unwrap(),
                std::fs::read_to_string(held_dest.join("lookup.sh")).unwrap(),
                held_dest.join("lookup.alfredui.new").exists(),
            )
        });
        rx.recv().unwrap();
        upgrade(&repo, Some(&dest), |_| Ok(()), |_, ()| Ok(())).unwrap();
        let (config, script, staging) = other.join().unwrap();
        assert_eq!(
            (config.as_str(), script.as_str(), staging),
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
    fn package_exports_the_ui_and_stock_graph_without_the_pane_or_local_searches() {
        use std::os::unix::fs::PermissionsExt;
        let t = Tmp::new();
        let repo = make_repo(&t.0, "new");
        let readme = "# Better Dictionaries\n\nLook up words like café & résumé.\n";
        std::fs::write(repo.join("README.md"), readme).unwrap();
        let path = repo.join(PLIST);
        std::fs::write(&path, LATEST).unwrap();
        let mut graph = crate::graph::Graph::load(&path).unwrap();
        let local = graph.new_hotkey("local").unwrap();
        graph
            .connect(crate::graph::LOOKUP_INPUT, &local, 0, None)
            .unwrap();
        graph.connect(&local, UI, 0, None).unwrap();
        graph.save().unwrap();
        std::fs::create_dir(repo.join("AlfredExtraPane.app")).unwrap();
        std::fs::write(repo.join("extra-pane-config.json"), "{}").unwrap();
        let out = t.0.join("output");
        package(&repo, &out).unwrap();
        assert!(out.join("lookup.alfredui/ui.json").is_file());
        let script = out.join("lookup.alfredui/ui.sh");
        assert_eq!(
            std::fs::read(&script).unwrap(),
            std::fs::read(repo.join("lookup.alfredui/ui.sh")).unwrap()
        );
        assert_ne!(
            std::fs::metadata(script).unwrap().permissions().mode() & 0o111,
            0
        );
        for gone in ["AlfredExtraPane.app", "extra-pane-config.json"] {
            assert!(!out.join(gone).exists(), "{gone}");
        }
        let wf = Value::from_file(out.join(PLIST)).unwrap();
        let root = wf.as_dictionary().unwrap();
        assert!(super::find_object(root, &local).is_none());
        assert_eq!(root.get("readme").and_then(Value::as_string), Some(readme));
        assert_eq!(edges(&wf, crate::graph::LOOKUP_INPUT, UI), 1);
        assert_graph_integrity(&wf);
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
    fn a_retry_after_a_stop_between_the_renames_keeps_the_installed_ui() {
        let root = std::env::temp_dir().join(format!("bd-repl-{}", uuid::Uuid::new_v4()));
        let to = root.join("lookup.alfredui");
        let old = root.join("lookup.alfredui.old");
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join("bin"), "installed").unwrap();
        // A failed retry leaves the recovered UI in place.
        assert!(replace_dir(&root.join("missing.alfredui"), &to).is_err());
        assert_eq!(
            std::fs::read_to_string(to.join("bin")).unwrap(),
            "installed"
        );
        std::fs::remove_dir_all(&root).unwrap();
    }
}
