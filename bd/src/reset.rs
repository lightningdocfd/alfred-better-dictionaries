//! `bd factory-reset`: forget every import and restore the workflow's original `info.plist`.
use crate::pkg::keep_copy;
use crate::store::{
    copy_atomic, is_lock_file, try_own_data, write_atomic_with, DataDir, Durability, Job,
};
use crate::{cache, env, graph};
use anyhow::{bail, Context, Result};
use plist::{Dictionary, Value};
use std::io::Write;
use std::path::{Path, PathBuf};

/// Alfred keeps each workflow's data in `<this folder>/<bundle id>`.
const ALFRED_DATA_PARENT: &str = "Workflow Data";

/// The canonical data folder if it is safe to delete: the folder named for this workflow's bundle
/// id (from `wf_dir`'s plist) directly inside Alfred's `Workflow Data`, so never another
/// workflow's data, that shared folder itself, `$HOME` or the filesystem root.
fn checked_target(data: &DataDir, wf_dir: &Path) -> Result<PathBuf> {
    let path = data
        .path()
        .canonicalize()
        .with_context(|| format!("resolving {}", data.path().display()))?;
    let parent_ok = path
        .parent()
        .and_then(Path::file_name)
        .is_some_and(|n| n == ALFRED_DATA_PARENT);
    if !parent_ok {
        bail!(
            "refusing to delete {}: not a folder inside Alfred's '{ALFRED_DATA_PARENT}'",
            path.display()
        );
    }
    let id = env::bundle_id(&wf_dir.join("info.plist"))?;
    if path.file_name() != Some(std::ffi::OsStr::new(&id)) {
        bail!(
            "refusing to delete {}: it is not the data folder of this workflow ({id})",
            path.display()
        );
    }
    Ok(path)
}

/// Delete everything in `dir` except lock files, which other processes may hold or wait on.
fn clear_except_locks(dir: &Path) -> Result<()> {
    let mut failed = vec![];
    for e in std::fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))? {
        let e = e?;
        let is_dir = e.file_type()?.is_dir();
        if !is_dir && is_lock_file(&e.file_name()) {
            continue;
        }
        let path = e.path();
        let res = if is_dir {
            std::fs::remove_dir_all(&path)
        } else {
            std::fs::remove_file(&path)
        };
        match res {
            Err(err) if err.kind() != std::io::ErrorKind::NotFound => {
                failed.push(format!("{}: {err}", path.display()));
            }
            _ => {}
        }
    }
    if !failed.is_empty() {
        bail!("could not delete {}", failed.join("; "));
    }
    Ok(())
}

/// Write the live plist to `original` without the objects of imported dictionaries: a reset
/// deletes their data, so it must not restore their shortcuts.
fn save_baseline(live: &Path, original: &Path) -> Result<()> {
    if let Ok(mut graph) = graph::Graph::load(live) {
        if graph.remove_dictionaries() {
            return graph::write_plist(original, &Value::Dictionary(graph.root));
        }
    }
    copy_atomic(live, original)
}

/// Save the workflow plist on first run, or replace a reset backup that is obsolete or that a
/// reset would refuse as damaged (the latter is first kept as `info.plist.orig.damaged`).
pub fn save_original(wf_dir: &Path) -> Result<()> {
    let _wf = graph::lock_workflow(wf_dir)?;
    let live = wf_dir.join("info.plist");
    let original = wf_dir.join("info.plist.orig");
    if !original.is_file() {
        return save_baseline(&live, &original);
    }
    // a failed read may pass, so only a backup that was read is ever replaced
    let Ok(bytes) = std::fs::read(&original) else {
        return Ok(());
    };
    let saved = Value::from_reader(std::io::Cursor::new(bytes))
        .ok()
        .and_then(Value::into_dictionary);
    let owner = saved
        .as_ref()
        .and_then(|saved| saved.get("bundleid")?.as_string());
    let usable = owner.is_some()
        && saved
            .as_ref()
            .is_some_and(|saved| has_required_graph(saved) == Some(true));
    let old = |saved| !has_lookup_ui(saved) || references_retired_runtime(saved);
    if usable && !saved.as_ref().is_some_and(old) {
        return Ok(());
    }
    let current = graph::Graph::load(&live)?;
    if current.has_object(graph::LOOKUP_UI)
        && owner
            .is_none_or(|id| current.root.get("bundleid").and_then(Value::as_string) == Some(id))
        && has_required_graph(&current.root) == Some(true)
        && !references_retired_runtime(&current.root)
    {
        if !usable {
            copy_atomic(&original, &wf_dir.join("info.plist.orig.damaged"))?;
        }
        save_baseline(&live, &original)?;
    }
    Ok(())
}

/// Put the original workflow plist back (keeping the current one as `info.plist.bkp`, or `.bkp-2`,
/// `.bkp-3`, … so that no earlier backup is overwritten), then empty the data folder. Refuses while
/// a setup, upgrade or import is running; the plist is replaced first so a failure there deletes
/// nothing, and lock files stay so their holders keep excluding each other.
pub fn run(data: &DataDir, wf_dir: &Path) -> Result<()> {
    let target = checked_target(data, wf_dir)?;
    let original = wf_dir.join("info.plist.orig");
    if !original.is_file() {
        bail!("{} is missing; nothing was deleted", original.display());
    }
    let busy = || {
        anyhow::anyhow!(
            "a setup, import or upgrade is still running; try again when it has finished"
        )
    };
    let _setup = Job::Setup.acquire(data)?.ok_or_else(busy)?;
    let _migrate = Job::Migrate.acquire(data)?.ok_or_else(busy)?;
    let _alone = try_own_data(data)?.ok_or_else(busy)?;
    // lookups do not hold the data lock: wait for their page writes and pruning
    let _cache = cache::lock_for_removal(data)?;
    {
        let _wf = graph::lock_workflow(wf_dir)?;
        let plist = wf_dir.join("info.plist");
        let live = graph::Graph::load(&plist)?;
        let bundle_id = live
            .root
            .get("bundleid")
            .and_then(Value::as_string)
            .context("the live plist has no bundleid")?;
        let restored = checked_original(&original, bundle_id, live.has_object(graph::LOOKUP_UI))?;
        keep_copy(&plist, "bkp")?;
        write_atomic_with(&plist, Durability::Sync, |w| Ok(w.write_all(&restored)?))?;
    }
    clear_except_locks(&target)
}

/// The bytes of the original plist after checking its identity and essential wiring.
fn checked_original(path: &Path, bundle_id: &str, needs_ui: bool) -> Result<Vec<u8>> {
    let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    let damaged = || {
        format!(
            "{} is damaged; nothing was deleted. Delete that file, run .dict-import to save it \
             again, then retry",
            path.display()
        )
    };
    let value = plist::Value::from_reader(std::io::Cursor::new(graph::without_cdata(&bytes)))
        .with_context(damaged)?;
    let root = value.as_dictionary().with_context(damaged)?;
    if root.get("bundleid").and_then(Value::as_string) != Some(bundle_id)
        || !has_required_graph(root).unwrap_or(false)
    {
        bail!("{}", damaged());
    }
    if references_retired_runtime(root) || (needs_ui && !has_lookup_ui(root)) {
        bail!(
            "{} is from an older workflow; nothing was deleted",
            path.display()
        );
    }
    Ok(bytes)
}

fn has_lookup_ui(root: &Dictionary) -> bool {
    graph::objects(root)
        .any(|object| object.get("uid").and_then(Value::as_string) == Some(graph::LOOKUP_UI))
}

fn references_retired_runtime(root: &Dictionary) -> bool {
    graph::objects(root)
        .filter_map(|object| object.get("config")?.as_dictionary())
        .flat_map(|config| {
            ["script", "scriptfile", "path", "sourcefile", "openwith"]
                .into_iter()
                .filter_map(|key| config.get(key)?.as_string())
        })
        .flat_map(|value| {
            value.split(|c: char| !(c.is_alphanumeric() || matches!(c, '.' | '_' | '-')))
        })
        .any(|word| {
            matches!(word, "text-view" | "cocoadialog.app") || crate::pkg::OBSOLETE.contains(&word)
        })
}

fn has_required_graph(root: &Dictionary) -> Option<bool> {
    let objects = root.get("objects")?.as_array()?;
    let connections = root.get("connections")?.as_dictionary()?;
    let object = |uid, kind| {
        let mut matches = objects
            .iter()
            .filter_map(Value::as_dictionary)
            .filter(|o| o.get("uid").and_then(Value::as_string) == Some(uid));
        let o = matches.next()?;
        (matches.next().is_none() && o.get("type")?.as_string()? == kind)
            .then(|| o.get("config")?.as_dictionary())
            .flatten()
    };
    let wired = |source, dest| {
        connections.get(source)?.as_array().map(|edges| {
            edges.iter().filter_map(Value::as_dictionary).any(|edge| {
                edge.get("destinationuid").and_then(Value::as_string) == Some(dest)
                    && edge.get("modifiers").and_then(Value::as_signed_integer) == Some(0)
                    && (source != graph::LOOKUP_DISPATCH || !edge.contains_key("sourceoutputuid"))
            })
        })
    };
    let nonempty = |config: &Dictionary, key| {
        config
            .get(key)
            .and_then(Value::as_string)
            .is_some_and(|s| !s.trim().is_empty())
    };
    let runnable = |config: &Dictionary| match config.get("type").and_then(Value::as_signed_integer)
    {
        Some(8) => nonempty(config, "scriptfile"),
        Some(_) => nonempty(config, "script"),
        None => false,
    };
    let lookup = graph::LOOKUP_INPUT;
    let opener = graph::LOOKUP_OPENER;
    let reset = graph::RESET_KEYWORD;
    let action = graph::RESET_ACTION;
    // a script filter with a confirmation row; a plain keyword in a backup no upgrade has patched
    let reset_config = object(reset, graph::SCRIPT_FILTER)
        .filter(|config| runnable(config))
        .or_else(|| object(reset, graph::KEYWORD))?;
    object(opener, "alfred.workflow.action.openfile")?;
    let lookup_usable = if let Some(config) = object(lookup, graph::KEYWORD) {
        let ui = graph::LOOKUP_UI;
        let dispatch = graph::LOOKUP_DISPATCH;
        let ui_config = object(ui, "alfred.workflow.userinterface.alfredui")?;
        object(dispatch, "alfred.workflow.utility.conditional")?;
        nonempty(config, "keyword")
            && nonempty(ui_config, "path")
            && wired(lookup, ui)?
            && wired(ui, dispatch)?
            && wired(dispatch, opener)?
    } else {
        let config = object(lookup, graph::SCRIPT_FILTER)?;
        nonempty(config, "keyword") && runnable(config) && wired(lookup, opener)?
    };
    Some(
        lookup_usable
            && nonempty(reset_config, "keyword")
            && runnable(object(action, "alfred.workflow.action.script")?)
            && wired(reset, action)?,
    )
}

#[cfg(test)]
mod backup_tests;

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_root(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("bd-reset-{tag}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&d).unwrap();
        d.canonicalize().unwrap()
    }

    /// The edited workflow plist the tests start from.
    pub(super) const CHANGED: &str = "<?xml version=\"1.0\"?><plist version=\"1.0\"><dict><key>bundleid</key><string>com.example.bd</string></dict></plist>";

    pub(super) fn original() -> String {
        include_str!("../../info.plist").replace("mr.pennyworth.betterDicts", "com.example.bd")
    }

    pub(super) fn workflow_with_data(tag: &str) -> (PathBuf, PathBuf, DataDir) {
        let root = tmp_root(tag);
        let wf = root.join("wf");
        let data_path = root.join(ALFRED_DATA_PARENT).join("com.example.bd");
        std::fs::create_dir_all(&wf).unwrap();
        std::fs::write(wf.join("info.plist"), CHANGED).unwrap();
        std::fs::write(wf.join("info.plist.orig"), original()).unwrap();
        let data = DataDir::create(&data_path).unwrap();
        std::fs::write(data.file("imported.json"), "{}").unwrap();
        (root, wf, data)
    }

    #[test]
    fn first_run_waits_for_upgrade_before_saving_the_plist() {
        let (root, wf, _) = workflow_with_data("backup");
        let backup = wf.join("info.plist.orig");
        std::fs::remove_file(&backup).unwrap();
        let upgrade_lock = graph::lock_workflow(&wf).unwrap();
        let (started, ready) = std::sync::mpsc::channel();
        let (finished, done) = std::sync::mpsc::channel();
        let setup = wf.clone();
        let worker = std::thread::spawn(move || {
            started.send(()).unwrap();
            finished.send(save_original(&setup)).unwrap();
        });
        ready.recv().unwrap();
        let early = done.recv_timeout(std::time::Duration::from_millis(150));
        let existed = backup.exists();
        std::fs::write(wf.join("info.plist"), original()).unwrap();
        drop(upgrade_lock);
        worker.join().unwrap();
        assert!(matches!(
            early,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout)
        ));
        assert!(!existed);
        done.recv().unwrap().unwrap();
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), original());
        std::fs::write(wf.join("info.plist"), CHANGED).unwrap();
        save_original(&wf).unwrap();
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), original());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn reset_clears_the_data_and_restores_the_plist() {
        let (root, wf, data) = workflow_with_data("ok");
        run(&data, &wf).unwrap();
        assert!(data.path().is_dir());
        assert!(!data.file("imported.json").exists());
        assert_eq!(
            std::fs::read_to_string(wf.join("info.plist")).unwrap(),
            original()
        );
        assert_eq!(
            std::fs::read_to_string(wf.join("info.plist.bkp")).unwrap(),
            CHANGED
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_later_reset_keeps_the_earlier_plist_backups() {
        let (root, wf, data) = workflow_with_data("bkp-twice");
        let read = |name: &str| std::fs::read_to_string(wf.join(name)).unwrap();
        // the second reset has only the restored plist to keep
        run(&data, &wf).unwrap();
        run(&data, &wf).unwrap();
        assert_eq!(read("info.plist.bkp"), CHANGED);
        assert_eq!(read("info.plist.bkp-2"), original());
        // another edited plist gets its own name, and a repeated one reuses it
        let edited = CHANGED.replace("</dict>", "<key>x</key><true/></dict>");
        for _ in 0..2 {
            std::fs::write(wf.join("info.plist"), &edited).unwrap();
            run(&data, &wf).unwrap();
        }
        assert_eq!(read("info.plist.bkp"), CHANGED);
        assert_eq!(read("info.plist.bkp-3"), edited);
        assert!(!wf.join("info.plist.bkp-4").exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn reset_clears_nothing_while_the_cache_is_being_written_or_pruned() {
        let (root, wf, data) = workflow_with_data("cache-lock");
        let writing = crate::store::lock_shared(&data.file("cache.lock")).unwrap();
        std::thread::scope(|s| {
            let reset = s.spawn(|| run(&data, &wf));
            std::thread::sleep(std::time::Duration::from_millis(300));
            let kept = data.file("imported.json").exists();
            drop(writing);
            reset.join().unwrap().unwrap();
            assert!(kept, "cleared while the cache was held");
        });
        assert!(!data.file("imported.json").exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn reset_refuses_folders_outside_alfreds_workflow_data() {
        let (root, wf, _data) = workflow_with_data("outside");
        let check = |p: &Path| checked_target(&DataDir::new(p).unwrap(), &wf);
        for bad in [root.clone(), root.join("something")] {
            std::fs::create_dir_all(&bad).unwrap();
            assert!(check(&bad).is_err());
        }
        let alfred = root.join(ALFRED_DATA_PARENT);
        assert!(
            check(&alfred).is_err(),
            "the shared parent holds every workflow's data"
        );
        let home = PathBuf::from(std::env::var("HOME").unwrap());
        assert!(check(&home).is_err());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn reset_refuses_another_workflows_data_folder() {
        let (root, wf, _data) = workflow_with_data("other");
        let other =
            DataDir::create(root.join(ALFRED_DATA_PARENT).join("com.example.other")).unwrap();
        std::fs::write(other.file("settings.json"), "theirs").unwrap();
        let err = run(&other, &wf).unwrap_err();
        assert!(format!("{err}").contains("not the data folder"), "{err}");
        assert!(other.file("settings.json").exists());
        assert_eq!(
            std::fs::read_to_string(wf.join("info.plist")).unwrap(),
            CHANGED
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn reset_deletes_nothing_without_the_original_plist() {
        let (root, wf, data) = workflow_with_data("noorig");
        std::fs::remove_file(wf.join("info.plist.orig")).unwrap();
        assert!(run(&data, &wf).is_err());
        assert!(data.file("imported.json").exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_damaged_or_foreign_original_plist_deletes_nothing() {
        let (root, wf, data) = workflow_with_data("badorig");
        let original = original();
        let truncated = &original[..original.len() / 2];
        let foreign = original.replace("com.example.bd", "com.example.other");
        let no_objects = CHANGED.to_string();
        for bad in [truncated, "original", &foreign, &no_objects] {
            std::fs::write(wf.join("info.plist.orig"), bad).unwrap();
            let err = run(&data, &wf).unwrap_err();
            assert!(format!("{err}").contains("damaged"), "{err}");
            assert!(format!("{err}").contains(".dict-import"), "{err}");
            assert!(data.file("imported.json").exists());
            assert_eq!(
                std::fs::read_to_string(wf.join("info.plist")).unwrap(),
                CHANGED
            );
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn reset_accepts_the_ui_graph_and_legacy_backups_but_requires_the_ui_and_dispatcher() {
        let (root, wf, _) = workflow_with_data("graph-formats");
        let backup = wf.join("info.plist.orig");
        let bundle_id = "com.example.bd";
        let latest = Value::from_reader_xml(original().as_bytes()).unwrap();
        let graph = latest.as_dictionary().unwrap();
        let objects = graph["objects"].as_array().unwrap();
        let has = |wanted| {
            objects
                .iter()
                .any(|o| o.as_dictionary().unwrap()["uid"].as_string() == Some(wanted))
        };
        for (part, id) in [
            ("lookup UI", "5A9E0001-0000-4000-8000-000000000001"),
            ("dispatcher", "5A9E0002-0000-4000-8000-000000000002"),
        ] {
            assert!(has(id));
            let mut broken = graph.clone();
            broken
                .get_mut("objects")
                .unwrap()
                .as_array_mut()
                .unwrap()
                .retain(|o| o.as_dictionary().unwrap()["uid"].as_string() != Some(id));
            Value::Dictionary(broken).to_file_xml(&backup).unwrap();
            let checked = checked_original(&backup, bundle_id, true);
            assert!(checked.is_err(), "accepted without the {part}");
        }
        std::fs::write(&backup, original()).unwrap();
        assert_eq!(
            checked_original(&backup, bundle_id, true).unwrap(),
            original().as_bytes()
        );
        for old in [
            include_str!("../testdata/info-0.11.0.plist"),
            include_str!("../testdata/info-before-direct-bd.plist"),
        ] {
            let old = Value::from_reader_xml(old.as_bytes()).unwrap();
            assert_eq!(has_required_graph(old.as_dictionary().unwrap()), Some(true));
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn setup_replaces_a_stale_original_after_importing_the_new_workflow() {
        let (root, wf, data) = workflow_with_data("stale-backup");
        let live = wf.join("info.plist");
        let backup = wf.join("info.plist.orig");
        let old = include_str!("../testdata/info-0.11.0.plist")
            .replace("mr.pennyworth.betterDicts", "com.example.bd");
        std::fs::write(&backup, old).unwrap();
        std::fs::write(&live, original()).unwrap();
        save_original(&wf).unwrap();
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), original());
        run(&data, &wf).unwrap();
        assert!(graph::Graph::load(&live)
            .unwrap()
            .has_object(graph::LOOKUP_UI));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn reset_rejects_removed_runtime_references_without_deleting_data() {
        let (root, wf, data) = workflow_with_data("removed-runtime");
        let live = wf.join("info.plist");
        let backup = wf.join("info.plist.orig");
        std::fs::write(&live, original()).unwrap();
        for script in ["./bd text-view", "open -g ./AlfredExtraPane.app"] {
            let stale = original().replace("./bd list-unimported", script);
            assert_ne!(stale, original());
            std::fs::write(&backup, stale).unwrap();
            assert!(run(&data, &wf).is_err());
            assert!(data.file("imported.json").is_file());
            assert_eq!(std::fs::read_to_string(&live).unwrap(), original());
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn reset_refuses_to_roll_the_shared_ui_back_to_a_legacy_graph() {
        let (root, wf, data) = workflow_with_data("old-graph");
        let live = wf.join("info.plist");
        let old = include_str!("../testdata/info-0.11.0.plist")
            .replace("mr.pennyworth.betterDicts", "com.example.bd")
            .replace("./bd text-view", "echo legacy");
        std::fs::write(wf.join("info.plist.orig"), old).unwrap();
        std::fs::write(&live, original()).unwrap();
        assert!(run(&data, &wf).is_err());
        assert!(data.file("imported.json").is_file());
        assert_eq!(std::fs::read_to_string(&live).unwrap(), original());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn reset_rejects_empty_incomplete_or_disconnected_backups() {
        let (root, wf, data) = workflow_with_data("unusable");
        let original = Value::from_reader_xml(original().as_bytes()).unwrap();
        for key in [
            "empty",
            "missing lookup",
            "missing opener",
            "missing action",
            "lookup edge",
            "reset edge",
            "empty reset script",
        ] {
            let mut bad = original.clone().into_dictionary().unwrap();
            let objects = bad.get_mut("objects").unwrap().as_array_mut().unwrap();
            let uid = |o: &Value| {
                o.as_dictionary().unwrap()["uid"]
                    .as_string()
                    .unwrap()
                    .to_string()
            };
            match key {
                "empty" => objects.clear(),
                "missing lookup" => objects.retain(|o| !uid(o).starts_with("18D17FBB")),
                "missing opener" => objects.retain(|o| !uid(o).starts_with("07542750")),
                "missing action" => objects.retain(|o| !uid(o).starts_with("402C89C1")),
                "empty reset script" => {
                    let action = objects
                        .iter_mut()
                        .find(|o| uid(o).starts_with("402C89C1"))
                        .unwrap();
                    action
                        .as_dictionary_mut()
                        .unwrap()
                        .get_mut("config")
                        .unwrap()
                        .as_dictionary_mut()
                        .unwrap()
                        .insert("script".into(), "".into());
                }
                edge => {
                    let source = if edge == "lookup edge" {
                        "18D17FBB"
                    } else {
                        "B1C33335"
                    };
                    bad.get_mut("connections")
                        .unwrap()
                        .as_dictionary_mut()
                        .unwrap()
                        .retain(|uid, _| !uid.starts_with(source));
                }
            }
            graph::write_plist(&wf.join("info.plist.orig"), &Value::Dictionary(bad)).unwrap();
            assert!(run(&data, &wf).is_err(), "{key}");
            assert!(data.file("imported.json").exists());
            assert_eq!(
                std::fs::read_to_string(wf.join("info.plist")).unwrap(),
                CHANGED
            );
            assert!(!wf.join("info.plist.bkp").exists());
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn reset_refuses_while_a_job_runs() {
        let (root, wf, data) = workflow_with_data("busy");
        let _held = Job::Setup.acquire(&data).unwrap().unwrap();
        assert!(run(&data, &wf).is_err());
        assert!(data.file("imported.json").exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn reset_refuses_while_a_migration_runs() {
        let (root, wf, data) = workflow_with_data("migrating");
        let _held = Job::Migrate.acquire(&data).unwrap().unwrap();
        assert!(run(&data, &wf).is_err());
        assert!(data.file("imported.json").exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn reset_refuses_while_an_import_writes() {
        let (root, wf, data) = workflow_with_data("importing");
        let _writing = crate::store::share_data(&data).unwrap();
        assert!(run(&data, &wf).is_err());
        assert!(data.file("imported.json").exists());
        assert_eq!(
            std::fs::read_to_string(wf.join("info.plist")).unwrap(),
            CHANGED
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn reset_edits_the_workflow_only_under_its_lock() {
        let (root, wf, data) = workflow_with_data("wflock");
        let held = graph::lock_workflow(&wf).unwrap();
        std::thread::scope(|s| {
            let worker = s.spawn(|| run(&data, &wf).unwrap());
            std::thread::sleep(std::time::Duration::from_millis(300));
            let early = worker.is_finished();
            let plist = std::fs::read_to_string(wf.join("info.plist")).unwrap();
            drop(held);
            assert!(!early);
            assert_eq!(plist, CHANGED);
        });
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_symlinked_backup_name_is_occupied() {
        // to the live plist, so it compares equal; and to nothing
        for target in ["info.plist", "gone"] {
            let (root, wf, data) = workflow_with_data("linkbkp");
            let link = wf.join("info.plist.bkp");
            std::os::unix::fs::symlink(target, &link).unwrap();
            run(&data, &wf).unwrap();
            assert_eq!(std::fs::read_link(&link).unwrap(), Path::new(target));
            assert_eq!(
                std::fs::read_to_string(wf.join("info.plist.bkp-2")).unwrap(),
                CHANGED,
                "{target}"
            );
            std::fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn an_unreadable_earlier_backup_does_not_stop_a_reset() {
        use std::os::unix::fs::PermissionsExt;
        // a directory cannot be read even by root; a file without permissions only by others
        for is_dir in [false, true] {
            let (root, wf, data) = workflow_with_data("unreadbkp");
            let bak = wf.join("info.plist.bkp");
            if is_dir {
                std::fs::create_dir(&bak).unwrap();
            } else {
                std::fs::write(&bak, "older").unwrap();
                std::fs::set_permissions(&bak, std::fs::Permissions::from_mode(0o000)).unwrap();
            }
            run(&data, &wf).unwrap();
            assert_eq!(
                std::fs::read_to_string(wf.join("info.plist.bkp-2")).unwrap(),
                CHANGED
            );
            std::fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn a_plist_that_cannot_be_backed_up_deletes_nothing() {
        let (root, wf, data) = workflow_with_data("badbkp");
        // a directory where the backup's temp file goes makes the copy fail
        let tmp = format!("info.plist.bkp.{}.tmp", std::process::id());
        std::fs::create_dir_all(wf.join(tmp).join("x")).unwrap();
        assert!(run(&data, &wf).is_err());
        assert!(data.file("imported.json").exists());
        assert_eq!(
            std::fs::read_to_string(wf.join("info.plist")).unwrap(),
            CHANGED
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn reset_keeps_lock_files_so_their_holders_still_exclude_each_other() {
        let (root, wf, data) = workflow_with_data("locks");
        std::fs::create_dir_all(data.dict_dir("oxford")).unwrap();
        std::fs::write(data.file("oxford.lock"), "").unwrap();
        std::fs::create_dir_all(data.dict_dir("odd.lock")).unwrap();
        run(&data, &wf).unwrap();
        assert!(!data.dict_dir("oxford").exists());
        assert!(
            !data.dict_dir("odd.lock").exists(),
            "only lock files are kept"
        );
        assert!(data.file("oxford.lock").exists());
        assert!(Job::Setup.lock_path(&data).exists());
        let names: Vec<_> = std::fs::read_dir(data.path())
            .unwrap()
            .flatten()
            .map(|e| e.file_name())
            .filter(|n| !is_lock_file(n))
            .collect();
        assert!(names.is_empty(), "left behind: {names:?}");
        std::fs::remove_dir_all(root).unwrap();
    }
}
