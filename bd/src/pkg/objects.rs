//! Finding, adding and removing the objects of a workflow's `info.plist`.
use anyhow::{Context, Result};
use plist::{Dictionary, Value};

pub(super) fn dict(v: &mut Value) -> Result<&mut Dictionary> {
    v.as_dictionary_mut().context("not a dictionary")
}

pub(super) fn uid_of(o: &Value) -> Option<String> {
    o.as_dictionary()?.get("uid")?.as_string().map(String::from)
}

/// Remove objects with their canvas metadata and all incoming and outgoing connections.
pub(super) fn remove_objects(root: &mut Dictionary, removed: &[&str]) {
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

pub(super) fn find_object<'a>(root: &'a Dictionary, uid: &str) -> Option<&'a Value> {
    root.get("objects")
        .and_then(Value::as_array)?
        .iter()
        .find(|o| uid_of(o).as_deref() == Some(uid))
}

pub(super) fn object_type(object: &Value) -> Option<&str> {
    object.as_dictionary()?.get("type")?.as_string()
}

/// Copy each of `uids` the installed workflow lacks, with its canvas entry and connections,
/// from the release's plist.
pub(super) fn add_objects(root: &mut Dictionary, new_root: &Dictionary, uids: &[&str]) {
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

pub(super) fn connection(destination: &str, modifiers: i64) -> Value {
    let mut c = Dictionary::new();
    c.insert("destinationuid".into(), Value::String(destination.into()));
    c.insert("modifiers".into(), Value::Integer(modifiers.into()));
    c.insert("modifiersubtext".into(), Value::String(String::new()));
    c.insert("vitoclose".into(), Value::Boolean(false));
    Value::Dictionary(c)
}

pub(super) fn connects_to(c: &Value, destination: &str) -> bool {
    c.as_dictionary()
        .and_then(|c| c.get("destinationuid"))
        .and_then(Value::as_string)
        == Some(destination)
}
