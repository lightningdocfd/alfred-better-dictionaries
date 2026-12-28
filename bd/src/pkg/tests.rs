mod edited;
mod files;
mod graph;
mod package;
mod scripts;
mod upgrade;

use super::installed::pref_roots;
use super::objects::{connects_to, find_object, object_type, uid_of};
use super::{package, patched_plist, replace_dir, upgrade, BUNDLE_ID, FILES, PLIST};
use plist::Value;
use std::path::{Path, PathBuf};

/// Patch and save, as `upgrade` does.
fn patch_plist(path: &Path, new: &Value) -> anyhow::Result<()> {
    patched_plist(path, new)?.map_or(Ok(()), |wf| wf.save())
}

fn plist(xml: &str) -> Value {
    let doc = format!("<?xml version=\"1.0\"?><plist version=\"1.0\">{xml}</plist>");
    Value::from_reader_xml(doc.as_bytes()).unwrap()
}

/// The released workflow before Alfred called `bd` directly and before AppleScript went.
const BEFORE: &[u8] = include_bytes!("../../testdata/info-before-direct-bd.plist");
const LATEST: &[u8] = include_bytes!("../../../info.plist");

const V011: &[u8] = include_bytes!("../../testdata/info-0.11.0.plist");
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
    let positions = root["uidata"].as_dictionary().unwrap();
    let dangling: Vec<_> = positions.keys().filter(|k| !uids.contains(*k)).collect();
    assert!(
        dangling.is_empty(),
        "canvas positions of no object: {dangling:?}"
    );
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

fn read(bytes: &[u8]) -> Value {
    Value::from_reader_xml(bytes).unwrap()
}

fn config<'a>(wf: &'a Value, uid: &str) -> &'a plist::Dictionary {
    find_object(wf.as_dictionary().unwrap(), uid)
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
        .map_or(0, |l| l.iter().filter(|c| connects_to(c, to)).count())
}

fn write_program(path: &Path, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::write(path, format!("#!/bin/bash\n{body}\n")).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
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
