//! Installed graphs whose searches the user edited, or that lack an object the patch expects.
use super::*;
use crate::graph::{self, Graph};

/// An installed plist with one dictionary search of `script`, whose config `edit` changes, once
/// patched to the release: the search's type afterwards.
fn search_type_after_the_patch(script: &str, edit: impl FnOnce(&mut plist::Dictionary)) -> String {
    let t = Tmp::new();
    let path = t.0.join(PLIST);
    std::fs::write(&path, V011).unwrap();
    let mut old = Graph::load(&path).unwrap();
    let uid = old.new_script_filter("Book", script, "book").unwrap();
    let objects = old.root.get_mut("objects").unwrap().as_array_mut().unwrap();
    let search = objects.last_mut().unwrap().as_dictionary_mut().unwrap();
    edit(
        search
            .get_mut("config")
            .unwrap()
            .as_dictionary_mut()
            .unwrap(),
    );
    old.save().unwrap();
    patch_plist(&path, &read(LATEST)).unwrap();
    let after = Value::from_file(&path).unwrap();
    let search = find_object(after.as_dictionary().unwrap(), &uid).unwrap();
    object_type(search).unwrap().to_string()
}

#[test]
fn a_search_becomes_a_keyword_only_if_it_runs_the_script_bd_wrote() {
    let stock = graph::search_script("book");
    assert_eq!(
        search_type_after_the_patch(&stock, |_| {}),
        graph::KEYWORD,
        "the stock search is converted"
    );
    // a script file in its place, another shell, and the query passed as `{query}`
    for (key, value) in [
        ("scriptfile", Value::from("my-search.sh")),
        ("type", Value::Integer(5.into())),
        ("scriptargtype", Value::Integer(0.into())),
    ] {
        assert_eq!(
            search_type_after_the_patch(&stock, |c| {
                c.insert(key.into(), value);
            }),
            graph::SCRIPT_FILTER,
            "{key}"
        );
    }
    // neither names a dictionary: a path, and a second quoted argument
    for id in ["../elsewhere", "book\" \"more"] {
        let script = format!("exec ./bd search \"{id}\" \"$1\"");
        assert_eq!(
            search_type_after_the_patch(&script, |_| {}),
            graph::SCRIPT_FILTER,
            "{script}"
        );
    }
}

#[test]
fn a_workflow_without_the_reset_action_gets_no_connection_from_it() {
    let t = Tmp::new();
    let path = t.0.join(PLIST);
    let mut old = read(BEFORE);
    let root = old.as_dictionary_mut().unwrap();
    crate::pkg::objects::remove_objects(root, &[graph::RESET_ACTION]);
    old.to_file_xml(&path).unwrap();
    patch_plist(&path, &read(LATEST)).unwrap();
    let after = Value::from_file(&path).unwrap();
    let conns = after.as_dictionary().unwrap()["connections"]
        .as_dictionary()
        .unwrap();
    assert!(!conns.contains_key(graph::RESET_ACTION));
}
