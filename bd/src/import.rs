//! `bd import`: bring one Apple dictionary into the data folder and, optionally, the workflow.
use crate::graph::{self, Graph};
use crate::store::{register_dict, share_data, DataDir};
use crate::{appledict, dict, pack, ui};
use anyhow::{bail, Context, Result};
use std::path::Path;

/// Whether an import also gives the dictionary its own keyword and hotkey in the workflow.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Objects {
    Create,
    Skip,
}

/// Import the dictionary at `dict_path`; an id that is already imported is rebuilt in place.
/// Holds the data folder shared throughout, so a factory reset never runs halfway through.
pub fn import(data: &DataDir, wf_dir: &Path, dict_path: &Path, objects: Objects) -> Result<()> {
    let _writing = share_data(data)?;
    let info = dict::read_info(dict_path)?;
    let id = dict::id_of(&info);
    let name = dict::name_of(&info);
    let body = dict::body_path(dict_path).context("no Body.data in dictionary")?;

    ui::notify(data, &format!("Importing {name}"), "reading dictionary…");
    let words = pack::group_by_title(appledict::definitions(&body)?);
    // an import with nothing in it would replace a working dictionary with an empty one
    if words.is_empty() {
        bail!("{name} has no definitions; nothing was imported");
    }
    let n = pack::pack_and_index(data, &id, words)?;

    // Register first: a failure while editing the workflow then leaves a searchable dictionary,
    // and the next import finds the keyword missing and adds it.
    let added = register_dict(data, &name, &id)?;
    if objects == Objects::Create {
        // two imports at once must not both load, edit and save the same plist
        let _wf_lock = graph::lock_workflow(wf_dir)?;
        let plist = wf_dir.join("info.plist");
        if !Graph::load(&plist)?.has_search_for(&id) {
            create_workflow_objects(&plist, &name, &id)?;
        }
    }
    let (title, detail) = if added {
        (format!("Imported {name}"), format!("{n} entries"))
    } else {
        (
            format!("Re-imported {name}"),
            format!("{n} entries (already in the workflow)"),
        )
    };
    ui::notify(data, &title, &detail);
    Ok(())
}

/// Add the keyword, hotkey, fallback and wiring for one dictionary to the workflow at `plist`.
pub fn create_workflow_objects(plist: &Path, name: &str, id: &str) -> Result<()> {
    let mut wf = Graph::load(plist)?;
    let junction = wf.new_junction()?;
    let hotkey = wf.new_hotkey(name)?;
    let fallback = wf.new_fallback(name, &format!("search {name}"))?;
    let sf = wf.new_script_filter(
        &format!("search {name}"),
        &format!(
            "open -g ./AlfredExtraPane.app\n\nquery=\"$1\"\n\n./search.sh \"$query\" \"{id}\""
        ),
        name,
    )?;
    let label = |wf: &Graph, l: &str| {
        wf.uid_with_label(l)
            .with_context(|| format!("workflow object '{l}' not found"))
    };
    let router = label(&wf, "router")?;
    let (router_out, rows) = wf.add_router_output(&router, id)?;
    let ipa = label(&wf, "Play pronunciation audio")?;
    let opener = label(&wf, "Open definition in browser")?;
    wf.connect(&hotkey, &sf, 0, None)?;
    wf.connect(&fallback, &sf, 0, None)?;
    wf.connect(&junction, &sf, 0, None)?;
    wf.connect(&sf, &ipa, graph::CMD, None)?;
    wf.connect(&sf, &opener, 0, None)?;
    if let Some(text) = wf.uid_with_label("Show definition as text") {
        wf.connect(&sf, &text, graph::ALT, None)?;
    }
    wf.connect(&router, &junction, 0, Some(&router_out))?;

    let off = 180 * (i64::try_from(rows)? - 1);
    for (obj, dummy) in [
        (&junction, "dummy junction"),
        (&hotkey, "dummy hotkey"),
        (&fallback, "dummy fallback search"),
        (&sf, "dummy script filter"),
    ] {
        let d = label(&wf, dummy)?;
        let (x, y) = (wf.x(&d), wf.y(&d));
        wf.set_pos(obj, "xpos", x)?;
        wf.set_pos(obj, "ypos", y + off)?;
    }
    let y = wf.y(&sf);
    wf.set_pos(&opener, "ypos", y)?;
    wf.save()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn template_in_tmp(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("bd-{tag}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::copy(
            concat!(env!("CARGO_MANIFEST_DIR"), "/../info.plist"),
            dir.join("info.plist"),
        )
        .unwrap();
        dir
    }

    #[test]
    fn a_dictionary_with_no_definitions_leaves_the_existing_import_alone() {
        let root = std::env::temp_dir().join(format!("bd-empty-{}", uuid::Uuid::new_v4()));
        let bundle = root.join("Empty.dictionary");
        std::fs::create_dir_all(bundle.join("Contents/Resources")).unwrap();
        let mut info = plist::Dictionary::new();
        info.insert("CFBundleIdentifier".into(), "com.example.empty".into());
        info.insert("CFBundleName".into(), "Empty".into());
        plist::Value::Dictionary(info)
            .to_file_xml(bundle.join("Contents/Info.plist"))
            .unwrap();
        // a header whose body ends where it starts: no sections at all
        let mut body = vec![0u8; 0x4c];
        body[0x40..0x44].copy_from_slice(&4i32.to_le_bytes());
        std::fs::write(bundle.join("Contents/Resources/Body.data"), body).unwrap();
        let data = DataDir::create(root.join("data")).unwrap();
        let id = "com-example-empty";
        let defn = r#"<d:entry d:title="kept">x</d:entry>"#.to_string();
        pack::pack_and_index(&data, id, vec![("kept".into(), vec![defn])]).unwrap();
        let before = std::fs::read(data.pack(id)).unwrap();
        let err = import(&data, &root, &bundle, Objects::Skip).unwrap_err();
        assert!(format!("{err:#}").contains("no definitions"), "{err:#}");
        assert_eq!(std::fs::read(data.pack(id)).unwrap(), before);
        assert!(crate::pack::index_ok(&data, id));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_new_dictionary_search_gets_option_return_for_the_text_view() {
        let dir = template_in_tmp("textview-wiring");
        let plist_path = dir.join("info.plist");
        create_workflow_objects(&plist_path, "Extra", "extra-dict").unwrap();
        let v = plist::Value::from_file(&plist_path).unwrap();
        let conns = v.as_dictionary().unwrap()["connections"]
            .as_dictionary()
            .unwrap();
        let to_text = |c: &plist::Value| {
            let c = c.as_dictionary().unwrap();
            c["destinationuid"].as_string() == Some("5D7A3F10-2B4E-4C8A-9E61-7A1C0B94D2E3")
                && c["modifiers"].as_signed_integer() == Some(graph::ALT)
        };
        let wired = conns
            .values()
            .filter(|l| l.as_array().unwrap().iter().any(to_text))
            .count();
        assert_eq!(
            wired, 3,
            "the lookup search, the template search and the new one"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_new_search_is_found_afterwards_so_a_reimport_does_not_add_it_twice() {
        let dir = template_in_tmp("has-search");
        let plist_path = dir.join("info.plist");
        assert!(!Graph::load(&plist_path)
            .unwrap()
            .has_search_for("extra-dict"));
        create_workflow_objects(&plist_path, "Extra", "extra-dict").unwrap();
        let wf = Graph::load(&plist_path).unwrap();
        assert!(wf.has_search_for("extra-dict"));
        assert!(
            !wf.has_search_for("extra"),
            "ids match whole, not by suffix"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
