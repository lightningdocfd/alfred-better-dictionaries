//! Alfred workflow graph editing (port of WorkflowGraph.py), and the one way `bd` writes a plist.
use crate::pkg::{connects_to, remove_objects};
use crate::store::{lock_exclusive, write_atomic_with, Durability};
use anyhow::{Context, Result};
use plist::{Dictionary, Value};
use quick_xml::{events::Event, Reader};
use std::borrow::Cow;
use std::collections::HashSet;
use std::fs::File;
use std::io::Cursor;
use std::path::{Path, PathBuf};

/// Lock serialising every editor of the plists in the workflow folder `wf_dir`; it lives in that
/// folder, so processes using different data folders still exclude each other.
pub fn lock_workflow(wf_dir: &Path) -> Result<File> {
    let lock = lock_exclusive(&wf_dir.join(".info.plist.lock"))?;
    // a killed editor's or upgrade's half-written files; this folder may be synced
    crate::sweep::workflow_folder(wf_dir);
    Ok(lock)
}

/// Write `value` to `path` as XML atomically; a failure leaves `path` untouched.
pub fn write_plist(path: &Path, value: &Value) -> Result<()> {
    write_atomic_with(path, Durability::Sync, |w| Ok(value.to_writer_xml(w)?))
}

/// The plist at `path`, its CDATA sections kept (see [`without_cdata`]).
pub fn read_plist(path: &Path) -> Result<Value> {
    let context = || format!("reading {}", path.display());
    let bytes = std::fs::read(path).with_context(context)?;
    Value::from_reader(Cursor::new(without_cdata(&bytes))).with_context(context)
}

/// `bytes` with each CDATA section of an XML plist rewritten as escaped text. `plist` drops CDATA
/// without an error, so a rewrite would save the emptied string over the original; parse through
/// this, never the file's bytes directly.
pub fn without_cdata(bytes: &[u8]) -> Cow<'_, [u8]> {
    const OPEN: &[u8] = b"<![CDATA[";
    const CLOSE: &[u8] = b"]]>";
    // binary and OpenStep plists are left alone: the latter's quoted strings take CDATA literally
    let text = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    if !text.trim_ascii_start().starts_with(b"<") || !text.windows(OPEN.len()).any(|w| w == OPEN) {
        return Cow::Borrowed(bytes);
    }
    let mut out = bytes[..bytes.len() - text.len()].to_vec();
    let mut copied = 0;
    // the tokenizer `plist` itself uses, so comments, instructions and DOCTYPE strings that only
    // look like a section are never taken for one
    let mut reader = Reader::from_reader(text);
    let mut buf = Vec::new();
    loop {
        buf.clear();
        match reader.read_event_into(&mut buf) {
            Ok(Event::CData(section)) => {
                let end = reader.buffer_position() as usize;
                let content = end - CLOSE.len() - section.len()..end - CLOSE.len();
                out.extend_from_slice(&text[copied..content.start - OPEN.len()]);
                for &c in &text[content] {
                    match c {
                        b'&' => out.extend_from_slice(b"&amp;"),
                        b'<' => out.extend_from_slice(b"&lt;"),
                        b'>' => out.extend_from_slice(b"&gt;"),
                        _ => out.push(c),
                    }
                }
                copied = end;
            }
            // what cannot be read is left as it is for the parser to reject
            Ok(Event::Eof) | Err(_) => break,
            Ok(_) => {}
        }
    }
    out.extend_from_slice(&text[copied..]);
    Cow::Owned(out)
}

/// The combined lookup input’s stable Alfred object ID.
pub const LOOKUP_INPUT: &str = "18D17FBB-4E03-4E94-9802-19E31E8C516C";
/// The browser opener’s stable Alfred object ID.
pub const LOOKUP_OPENER: &str = "07542750-62D5-4658-B992-090595513ACF";

/// The shared lookup interface and its result dispatcher.
pub const LOOKUP_UI: &str = "5A9E0001-0000-4000-8000-000000000001";
pub const LOOKUP_DISPATCH: &str = "5A9E0002-0000-4000-8000-000000000002";
/// The router removed when upgrading an older workflow.
pub const ROUTER: &str = "F7170828-96FA-4241-A50B-974496E7A1FC";
/// The object that speaks a pronunciation.
pub const PRONOUNCE: &str = "4304F5B0-5EE4-4190-8C7A-3D3BF945DBD9";
/// The `.dict-factory-reset` script filter (a plain keyword in `bd` 0.9.0 and earlier).
pub const RESET_KEYWORD: &str = "B1C33335-D970-4488-8953-913D6C7E3D6F";
/// The script that runs the factory reset.
pub const RESET_ACTION: &str = "402C89C1-C3F3-4786-9683-19ACD884E06E";
/// The notification showing the factory reset's result line.
pub const RESET_NOTIFICATION: &str = "9C1F4B7A-2E83-4D6A-B5F0-8A3E1D7C6B24";
/// The notification showing an import's result line.
pub const IMPORT_NOTIFICATION: &str = "6E224CAA-82D7-45F9-9037-58E8D3C2F854";

/// The script of the search object for the dictionary `id`.
pub fn search_script(id: &str) -> String {
    format!("exec ./bd search \"{id}\" \"$1\"")
}

/// Where the script earlier versions generated for a dictionary's search begins; the id and a
/// closing quote follow.
const LEGACY_SEARCH: &str =
    "open -g ./AlfredExtraPane.app\n\nquery=\"$1\"\n\n./search.sh \"$query\" \"";

/// The dictionary id, if `script` is exactly what earlier versions generated for a dictionary's
/// search object (through `search.sh`); an edited script is not recognised.
pub fn legacy_search_id(script: &str) -> Option<&str> {
    script
        .trim_end()
        .strip_prefix(LEGACY_SEARCH)?
        .strip_suffix('"')
        .filter(|id| !id.is_empty() && !id.contains(['"', '\n']))
}

pub const KEYWORD: &str = "alfred.workflow.input.keyword";
pub const SCRIPT_FILTER: &str = "alfred.workflow.input.scriptfilter";
pub const ARGUMENT: &str = "alfred.workflow.utility.argument";
pub const HOTKEY: &str = "alfred.workflow.trigger.hotkey";
pub const FALLBACK: &str = "alfred.workflow.trigger.fallback";

#[derive(Debug)]
pub struct Graph {
    path: PathBuf,
    pub root: Dictionary,
}

fn d(pairs: Vec<(&str, Value)>) -> Dictionary {
    let mut m = Dictionary::new();
    for (k, v) in pairs {
        m.insert(k.to_string(), v);
    }
    m
}
fn s(x: &str) -> Value {
    Value::String(x.into())
}
fn i(x: i64) -> Value {
    Value::Integer(x.into())
}
fn b(x: bool) -> Value {
    Value::Boolean(x)
}

pub(crate) fn objects(root: &Dictionary) -> impl Iterator<Item = &Dictionary> {
    root.get("objects")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_dictionary)
}

impl Graph {
    pub fn load(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let v = read_plist(path)?;
        Ok(Graph {
            path: path.to_path_buf(),
            root: v
                .into_dictionary()
                .context("info.plist is not a dictionary")?,
        })
    }

    /// Point the generated search objects of `old` (see [`legacy_search_id`], which does not
    /// take an empty one) at `new`; true if there were any.
    pub fn retarget_legacy_search(&mut self, old: &str, new: &str) -> bool {
        let script = |id: &str| format!("{LEGACY_SEARCH}{id}\"");
        let mut found = false;
        let objects = self.root.get_mut("objects").and_then(Value::as_array_mut);
        for config in objects.into_iter().flatten().filter_map(|o| {
            o.as_dictionary_mut()?
                .get_mut("config")?
                .as_dictionary_mut()
        }) {
            let current = config.get("script").and_then(Value::as_string);
            if current.is_some_and(|c| c.trim_end() == script(old)) {
                config.insert("script".into(), script(new).into());
                found = true;
            }
        }
        found
    }

    /// Write the plist atomically, so Alfred never reads half of it. Callers hold [`lock_workflow`].
    pub fn save(&self) -> Result<()> {
        write_plist(&self.path, &Value::Dictionary(self.root.clone()))
    }

    /// Recognize arguments wired to the shared UI and script filters from earlier releases.
    pub fn has_search_for(&self, id: &str) -> bool {
        if self.has_object(LOOKUP_UI)
            && self
                .dictionary_arguments(id)
                .any(|uid| self.connects_to_ui(uid))
        {
            return true;
        }
        let current = search_script(id);
        let through_shell = format!("\"{id}\"");
        objects(&self.root).any(|object| {
            if object.get("type").and_then(Value::as_string) != Some(SCRIPT_FILTER) {
                return false;
            }
            object
                .get("config")
                .and_then(Value::as_dictionary)
                .and_then(|c| c.get("script")?.as_string())
                .map(str::trim_end)
                .is_some_and(|script| {
                    script.ends_with(&current) || script.ends_with(&through_shell)
                })
        })
    }

    fn dictionary_arguments<'a>(&'a self, id: &'a str) -> impl Iterator<Item = &'a str> {
        objects(&self.root)
            .filter(move |object| dictionary_id(object) == Some(id))
            .filter_map(|object| object.get("uid")?.as_string())
    }

    fn connects_to_ui(&self, uid: &str) -> bool {
        self.destinations(uid).any(|dst| dst == LOOKUP_UI)
    }

    fn destinations<'a>(&'a self, uid: &str) -> impl Iterator<Item = &'a str> {
        self.edges(uid)
            .filter_map(|edge| edge.get("destinationuid")?.as_string())
    }

    fn edges<'a>(&'a self, uid: &str) -> impl Iterator<Item = &'a Dictionary> {
        self.root
            .get("connections")
            .and_then(Value::as_dictionary)
            .and_then(|conns| conns.get(uid)?.as_array())
            .into_iter()
            .flatten()
            .filter_map(Value::as_dictionary)
    }

    /// True if `uid` leads to an object without a modifier key held.
    fn has_plain_route(&self, uid: &str) -> bool {
        self.edges(uid).any(|edge| {
            modifiers(edge) == 0
                && edge
                    .get("destinationuid")
                    .and_then(Value::as_string)
                    .is_some_and(|dst| self.has_object(dst))
        })
    }

    /// Restore an existing dictionary argument's connection to the shared UI.
    pub fn repair_dictionary_argument(&mut self, id: &str) -> Result<bool> {
        let existing = self.dictionary_arguments(id).next().map(str::to_owned);
        let Some(uid) = existing else {
            return Ok(false);
        };
        if !self.connects_to_ui(&uid) {
            self.connect(&uid, LOOKUP_UI, 0, None)?;
        }
        Ok(true)
    }

    /// Generated objects of type `kind`, noted with the dictionary's `name`, whose unmodified action
    /// leads nowhere: the triggers left behind when their argument was deleted.
    pub fn orphaned_triggers(&self, kind: &str, name: &str) -> Vec<String> {
        objects(&self.root)
            .filter(|o| o.get("type").and_then(Value::as_string) == Some(kind))
            .filter_map(|o| o.get("uid")?.as_string())
            .filter(|uid| {
                self.ui(uid).is_some_and(|ui| {
                    ui.contains_key("noexport")
                        && ui.get("note").and_then(Value::as_string) == Some(name)
                }) && !self.has_plain_route(uid)
            })
            .map(str::to_owned)
            .collect()
    }

    /// Point `src`'s connections to deleted objects at `dst`, keeping their settings, and add an
    /// unmodified one if it still has none.
    pub fn reconnect(&mut self, src: &str, dst: &str) -> Result<()> {
        let live: HashSet<String> = objects(&self.root)
            .filter_map(|o| Some(o.get("uid")?.as_string()?.to_owned()))
            .collect();
        let edges = self.dict("connections")?.get_mut(src);
        if let Some(edges) = edges.and_then(Value::as_array_mut) {
            // two dead connections with the same key would run the dictionary twice
            let mut retargeted = Vec::new();
            edges.retain_mut(|edge| {
                let Some(edge) = edge.as_dictionary_mut() else {
                    return true;
                };
                let dead = edge
                    .get("destinationuid")
                    .and_then(Value::as_string)
                    .is_none_or(|old| !live.contains(old));
                if !dead {
                    return true;
                }
                let key = (modifiers(edge), edge.get("sourceoutputuid").cloned());
                if retargeted.contains(&key) {
                    return false;
                }
                retargeted.push(key);
                edge.insert("destinationuid".into(), s(dst));
                true
            });
        }
        if !self.has_plain_route(src) {
            self.connect(src, dst, 0, None)?;
        }
        Ok(())
    }

    /// The canvas row of an object; Alfred saves positions as reals, `bd` as integers.
    pub fn ypos(&self, uid: &str) -> Option<i64> {
        let y = self.ui(uid)?.get("ypos")?;
        y.as_signed_integer()
            .or_else(|| y.as_real().map(|y| y.round() as i64))
    }

    fn ui(&self, uid: &str) -> Option<&Dictionary> {
        self.root
            .get("uidata")?
            .as_dictionary()?
            .get(uid)?
            .as_dictionary()
    }

    /// Remove every dictionary's argument, with the triggers and junctions that only led to one.
    /// Returns whether there was anything to remove.
    pub fn remove_dictionaries(&mut self) -> bool {
        let mut removed: Vec<String> = objects(&self.root)
            // an empty id is the combined lookup, and a `{var:…}` one names no import
            .filter(|o| dictionary_id(o).is_some_and(|id| !id.is_empty() && !id.contains('{')))
            .filter_map(|o| Some(o.get("uid")?.as_string()?.to_owned()))
            .collect();
        if removed.is_empty() {
            return false;
        }
        let gone =
            |edge: &Value, removed: &[String]| removed.iter().any(|uid| connects_to(edge, uid));
        loop {
            let conns = self.root.get("connections").and_then(Value::as_dictionary);
            let more: Vec<String> = objects(&self.root)
                .filter(|o| {
                    o.get("type").and_then(Value::as_string).is_some_and(|t| {
                        t == KEYWORD
                            || t.starts_with("alfred.workflow.trigger.")
                            || t == "alfred.workflow.utility.junction"
                    })
                })
                .filter_map(|o| o.get("uid")?.as_string())
                .filter(|uid| !removed.iter().any(|r| r == uid))
                .filter(|uid| {
                    conns
                        .and_then(|c| c.get(uid)?.as_array())
                        .is_some_and(|e| !e.is_empty() && e.iter().all(|e| gone(e, &removed)))
                })
                .map(str::to_owned)
                .collect();
            if more.is_empty() {
                break;
            }
            removed.extend(more);
        }
        let removed: Vec<&str> = removed.iter().map(String::as_str).collect();
        remove_objects(&mut self.root, &removed);
        true
    }

    fn arr(&mut self, key: &str) -> Result<&mut Vec<Value>> {
        self.root
            .get_mut(key)
            .and_then(|v| v.as_array_mut())
            .with_context(|| format!("info.plist has no '{key}' array"))
    }
    fn dict(&mut self, key: &str) -> Result<&mut Dictionary> {
        self.root
            .get_mut(key)
            .and_then(|v| v.as_dictionary_mut())
            .with_context(|| format!("info.plist has no '{key}' dictionary"))
    }

    fn add_object(
        &mut self,
        typ: &str,
        version: i64,
        config: Option<Dictionary>,
        note: Option<&str>,
    ) -> Result<String> {
        let uid = uuid::Uuid::new_v4().to_string().to_uppercase();
        let mut o = d(vec![
            ("type", s(typ)),
            ("uid", s(&uid)),
            ("version", i(version)),
        ]);
        if let Some(c) = config {
            o.insert("config".into(), Value::Dictionary(c));
        }
        self.arr("objects")?.push(Value::Dictionary(o));
        let mut ui = Dictionary::new();
        if let Some(n) = note {
            ui.insert("note".into(), s(n));
        }
        ui.insert("noexport".into(), i(1));
        ui.insert("xpos".into(), i(0));
        ui.insert("ypos".into(), i(0));
        self.dict("uidata")?
            .insert(uid.clone(), Value::Dictionary(ui));
        self.dict("connections")?
            .insert(uid.clone(), Value::Array(vec![]));
        Ok(uid)
    }

    pub fn new_keyword(&mut self, title: &str, note: &str) -> Result<String> {
        self.add_object(KEYWORD, 1, Some(keyword_config(title)), Some(note))
    }

    /// Add a scoped argument on the next dictionary row and connect it to the shared UI.
    pub fn add_dictionary_argument(&mut self, id: &str) -> Result<(String, i64)> {
        let rows = objects(&self.root)
            .filter(|o| dictionary_id(o).is_some())
            .count();
        let y = 750 + 140 * i64::try_from(rows)?;
        let config = d(vec![
            ("argument", s("{query}")),
            ("passthroughargument", b(true)),
            ("variables", Value::Dictionary(d(vec![("dict_id", s(id))]))),
        ]);
        let uid = self.add_object(ARGUMENT, 1, Some(config), Some(id))?;
        self.set_pos(&uid, "xpos", 550)?;
        self.set_pos(&uid, "ypos", y)?;
        self.connect(&uid, LOOKUP_UI, 0, None)?;
        Ok((uid, y))
    }

    #[cfg(test)]
    pub fn new_junction(&mut self) -> Result<String> {
        self.add_object("alfred.workflow.utility.junction", 1, None, None)
    }

    pub fn new_hotkey(&mut self, note: &str) -> Result<String> {
        let c = d(vec![
            ("action", i(0)),
            ("argument", i(0)),
            ("focusedappvariable", b(false)),
            ("focusedappvariablename", s("")),
            ("hotkey", i(0)),
            ("hotmod", i(0)),
            ("hotstring", s("")),
            ("leftcursor", b(false)),
            ("modsmode", i(0)),
            ("relatedAppsMode", i(0)),
        ]);
        self.add_object(HOTKEY, 2, Some(c), Some(note))
    }

    pub fn new_fallback(&mut self, note: &str, title: &str) -> Result<String> {
        self.add_object(FALLBACK, 1, Some(d(vec![("text", s(title))])), Some(note))
    }

    #[cfg(test)]
    pub fn new_script_filter(&mut self, title: &str, script: &str, note: &str) -> Result<String> {
        let c = d(vec![
            ("title", s(title)),
            ("script", s(script)),
            ("runningsubtext", s("loading...")),
            ("subtext", s("")),
            ("alfredfiltersresults", b(false)),
            ("alfredfiltersresultsmatchmode", i(1)),
            ("argumenttreatemptyqueryasnil", b(true)),
            ("argumenttrimmode", i(0)),
            ("argumenttype", i(0)),
            ("escaping", i(102)),
            ("queuedelaycustom", i(3)),
            ("queuedelayimmediatelyinitially", b(true)),
            ("queuedelaymode", i(0)),
            ("queuemode", i(2)),
            ("scriptargtype", i(1)),
            ("scriptfile", s("")),
            ("type", i(0)),
            ("withspace", b(true)),
        ]);
        self.add_object(SCRIPT_FILTER, 3, Some(c), Some(note))
    }

    /// True if some object has the id `uid`.
    pub fn has_object(&self, uid: &str) -> bool {
        objects(&self.root).any(|o| o.get("uid").and_then(Value::as_string) == Some(uid))
    }

    pub fn connect(
        &mut self,
        src: &str,
        dst: &str,
        modifiers: i64,
        src_out: Option<&str>,
    ) -> Result<()> {
        let mut c = d(vec![
            ("destinationuid", s(dst)),
            ("modifiers", i(modifiers)),
            ("modifiersubtext", s("")),
            ("vitoclose", b(false)),
        ]);
        if let Some(o) = src_out {
            c.insert("sourceoutputuid".into(), s(o));
        }
        let conns = self.dict("connections")?;
        if !conns.contains_key(src) {
            conns.insert(src.into(), Value::Array(vec![]));
        }
        conns
            .get_mut(src)
            .and_then(|v| v.as_array_mut())
            .with_context(|| format!("connections for {src} is not an array"))?
            .push(Value::Dictionary(c));
        Ok(())
    }

    pub fn set_pos(&mut self, uid: &str, key: &str, v: i64) -> Result<()> {
        if let Some(u) = self
            .dict("uidata")?
            .get_mut(uid)
            .and_then(|u| u.as_dictionary_mut())
        {
            u.insert(key.into(), i(v));
        }
        Ok(())
    }
}

pub fn keyword_config(title: &str) -> Dictionary {
    d(vec![
        ("keyword", s("")),
        ("text", s(title)),
        ("subtext", s("")),
        ("argumenttype", i(1)),
        ("withspace", b(true)),
    ])
}

fn modifiers(edge: &Dictionary) -> i64 {
    edge.get("modifiers")
        .and_then(Value::as_signed_integer)
        .unwrap_or(0)
}

fn dictionary_id(object: &Dictionary) -> Option<&str> {
    if object.get("type")?.as_string()? != ARGUMENT {
        return None;
    }
    object
        .get("config")?
        .as_dictionary()?
        .get("variables")?
        .as_dictionary()?
        .get("dict_id")?
        .as_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn empty() -> Graph {
        Graph {
            path: PathBuf::new(),
            root: Dictionary::new(),
        }
    }

    #[test]
    fn searches_match_scoped_arguments_and_legacy_filters() {
        let mut g = empty();
        g.root.insert(
            "objects".into(),
            Value::Array(vec![
                Value::Dictionary(d(vec![
                    ("type", s("alfred.workflow.utility.argument")),
                    ("uid", s("book-argument")),
                    (
                        "config",
                        Value::Dictionary(d(vec![(
                            "variables",
                            Value::Dictionary(d(vec![("dict_id", s("new-book"))])),
                        )])),
                    ),
                ])),
                Value::Dictionary(d(vec![("uid", s(LOOKUP_UI))])),
                Value::Dictionary(d(vec![
                    ("type", s("alfred.workflow.input.scriptfilter")),
                    (
                        "config",
                        Value::Dictionary(d(vec![(
                            "script",
                            s("echo edited\n./search.sh \"$1\" \"old-book\"\n"),
                        )])),
                    ),
                ])),
            ]),
        );
        g.root
            .insert("connections".into(), Value::Dictionary(Dictionary::new()));
        g.connect("book-argument", LOOKUP_UI, 0, None).unwrap();
        assert!(g.has_search_for("new-book"));
        assert!(g.has_search_for("old-book"));
        assert!(!g.has_search_for("book"));
    }

    #[test]
    fn plist_without_objects_is_an_error_not_a_panic() {
        let mut g = empty();
        assert!(g.new_junction().is_err());
        assert!(g.new_hotkey("n").is_err());
        assert!(g.new_fallback("n", "t").is_err());
        assert!(g.new_script_filter("t", "s", "n").is_err());
        assert!(g.connect("a", "b", 0, None).is_err());
        assert!(g.new_keyword("t", "n").is_err());
        assert!(g.add_dictionary_argument("a").is_err());
        assert!(g.set_pos("a", "xpos", 1).is_err());
    }

    #[test]
    fn objects_are_added_and_connected() {
        let mut g = empty();
        g.root.insert("objects".into(), Value::Array(vec![]));
        g.root
            .insert("uidata".into(), Value::Dictionary(Dictionary::new()));
        g.root
            .insert("connections".into(), Value::Dictionary(Dictionary::new()));
        let a = g.new_junction().unwrap();
        let b = g.new_hotkey("hk").unwrap();
        g.connect(&a, &b, 0, None).unwrap();
        g.set_pos(&a, "xpos", 7).unwrap();
        let x = g.root["uidata"].as_dictionary().unwrap()[&a]
            .as_dictionary()
            .unwrap();
        assert_eq!(x["xpos"].as_signed_integer(), Some(7));
        assert!(g.has_object(&b));
        assert!(!g.has_object("hk"));
    }

    #[test]
    fn a_modifier_connection_neither_hides_an_orphan_nor_is_lost_in_its_repair() {
        let mut g = empty();
        g.root.insert("objects".into(), Value::Array(vec![]));
        for key in ["uidata", "connections"] {
            g.root
                .insert(key.into(), Value::Dictionary(Dictionary::new()));
        }
        let keyword = g.new_keyword("search Book", "Book").unwrap();
        let other = g.new_junction().unwrap();
        let argument = g.new_junction().unwrap();
        g.connect(&keyword, "deleted", 0, Some("out")).unwrap();
        g.connect(&keyword, "also-deleted", 0, Some("out")).unwrap();
        g.connect(&keyword, &other, 1_048_576, None).unwrap();
        assert_eq!(
            g.orphaned_triggers(KEYWORD, "Book"),
            std::slice::from_ref(&keyword)
        );
        let mut expected = g.root["connections"].as_dictionary().unwrap()[&keyword].clone();
        g.reconnect(&keyword, &argument).unwrap();
        // only the dead destination changes, and its twin goes
        expected.as_array_mut().unwrap().remove(1);
        expected.as_array_mut().unwrap()[0]
            .as_dictionary_mut()
            .unwrap()
            .insert("destinationuid".into(), s(&argument));
        let edges = &g.root["connections"].as_dictionary().unwrap()[&keyword];
        assert_eq!(edges, &expected);
        assert!(g.orphaned_triggers(KEYWORD, "Book").is_empty());
    }

    #[test]
    fn a_trigger_left_with_only_a_modifier_connection_gets_a_plain_one() {
        let mut g = empty();
        g.root.insert("objects".into(), Value::Array(vec![]));
        for key in ["uidata", "connections"] {
            g.root
                .insert(key.into(), Value::Dictionary(Dictionary::new()));
        }
        let keyword = g.new_keyword("search Book", "Book").unwrap();
        let other = g.new_junction().unwrap();
        let argument = g.new_junction().unwrap();
        g.connect(&keyword, &other, 1_048_576, None).unwrap();
        assert_eq!(
            g.orphaned_triggers(KEYWORD, "Book"),
            std::slice::from_ref(&keyword)
        );
        g.reconnect(&keyword, &argument).unwrap();
        let destinations: Vec<_> = g.destinations(&keyword).collect();
        assert_eq!(destinations, [other.as_str(), argument.as_str()]);
    }

    const CDATA: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?><plist version=\"1.0\"><dict>\
<key><![CDATA[script]]></key><string><![CDATA[echo \"a\" && b <c>]]></string>\
<key>mixed</key><string>a<![CDATA[b &amp;]]><![CDATA[]]>c</string></dict></plist>";

    #[test]
    fn cdata_survives_a_load_and_save() {
        let dir = std::env::temp_dir().join(format!("bd-cdata-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("info.plist");
        std::fs::write(&path, CDATA).unwrap();
        Graph::load(&path).unwrap().save().unwrap();
        let root = Graph::load(&path).unwrap().root;
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(root["script"].as_string(), Some("echo \"a\" && b <c>"));
        assert_eq!(root["mixed"].as_string(), Some("ab &amp;c"));
    }

    #[test]
    fn cdata_openings_in_a_doctype_are_not_sections() {
        for entity in ["<![CDATA[", "<!--", "<?"] {
            let xml = format!(
                "<?xml version=\"1.0\"?><!DOCTYPE plist [<!ENTITY x \"{entity}\">]>\
<plist version=\"1.0\"><dict><key>k</key><string><![CDATA[a&b]]></string></dict></plist>"
            );
            let out = without_cdata(xml.as_bytes());
            assert_eq!(&*out, xml.replace("<![CDATA[a&b]]>", "a&amp;b").as_bytes());
        }
    }

    #[test]
    fn without_cdata_leaves_comments_and_broken_sections_alone() {
        for same in [
            "<string>a</string>",
            "<!-- <![CDATA[ --><string>a</string><!-- ]]> -->",
            "<string><![CDATA[never closed</string>",
            "bplist00<![CDATA[a]]>",
            "{ k = \"<![CDATA[a&b]]>\"; }",
        ] {
            assert_eq!(&*without_cdata(same.as_bytes()), same.as_bytes());
        }
        assert_eq!(
            &*without_cdata(b"<!--x--><![CDATA[<!--]]><?p <![CDATA[ ?>"),
            b"<!--x-->&lt;!--<?p <![CDATA[ ?>"
        );
        assert_eq!(
            &*without_cdata(b"\xef\xbb\xbf\r\n <![CDATA[&]]>"),
            b"\xef\xbb\xbf\r\n &amp;"
        );
    }
}
