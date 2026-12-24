//! Command-line parsing and dispatch. Each subcommand does its work in its own module.
use crate::import::{self, Objects};
use crate::migrate::{self, Backup};
use crate::store::{imported_ids, share_data, storage_id, DataDir, Job};
use crate::{dict, env, graph, lookup, pkg, reset, say, setup, ui};
use anyhow::{bail, Context, Result};
use serde_json::json;
use std::path::{Path, PathBuf};

const USAGE: &str = "usage: bd <import|search|lookup|ui|setup|list-unimported|prepare-workflow|migrate|factory-reset|package|upgrade|say-ipa|version> ...";

/// One parsed `bd` invocation. A missing `data` means the workflow's default data folder.
#[derive(Debug, PartialEq, Eq)]
enum Command {
    Import {
        dict: PathBuf,
        data: Option<PathBuf>,
    },
    ListUnimported {
        data: Option<PathBuf>,
    },
    Migrate {
        data: Option<PathBuf>,
        backup: Backup,
    },
    Setup {
        data: Option<PathBuf>,
        background: bool,
    },
    PrepareWorkflow {
        no_orig: bool,
    },
    Search {
        id: String,
        query: String,
        data: Option<PathBuf>,
    },
    Lookup {
        query: String,
        data: Option<PathBuf>,
    },
    Ui {
        query: String,
    },
    FactoryReset {
        data: Option<PathBuf>,
    },
    Package {
        repo: String,
        out: String,
    },
    Upgrade {
        repo: String,
        dest: Option<String>,
        migrate: bool,
        backup: Backup,
    },
    SayIpa {
        ipa: String,
        voice: String,
        out: Option<String>,
        play: bool,
    },
    Version,
}

/// The arguments after the subcommand name, consumed flag by flag and then positionally.
struct Args(Vec<String>);

impl Args {
    /// Remove `--name` wherever it appears; true if it was there.
    fn flag(&mut self, name: &str) -> bool {
        let before = self.0.len();
        self.0.retain(|a| a != name);
        self.0.len() != before
    }

    /// Remove `--name <value>`; an error if the flag has no value.
    fn value(&mut self, name: &str) -> Result<Option<String>> {
        let Some(at) = self.0.iter().position(|a| a == name) else {
            return Ok(None);
        };
        if at + 1 >= self.0.len() {
            bail!("{name} needs a value");
        }
        let value = self.0.remove(at + 1);
        self.0.remove(at);
        Ok(Some(value))
    }

    /// Fail on any `--option` nobody consumed (a typo such as `--keep-backups`).
    fn no_unknown_flags(&self) -> Result<()> {
        match self.0.iter().find(|a| a.starts_with("--")) {
            Some(f) => bail!("unknown option {f}"),
            None => Ok(()),
        }
    }

    /// The next positional argument.
    fn next(&mut self) -> Option<String> {
        (!self.0.is_empty()).then(|| self.0.remove(0))
    }

    /// The next positional argument, or a usage error.
    fn required(&mut self, usage: &str) -> Result<String> {
        self.next().with_context(|| format!("usage: {usage}"))
    }

    /// The optional data folder argument; an empty one (an unset Alfred variable) means the default.
    fn data(&mut self) -> Option<PathBuf> {
        self.next().filter(|d| !d.is_empty()).map(PathBuf::from)
    }
}

fn backup_of(keep: bool) -> Backup {
    if keep {
        Backup::Keep
    } else {
        Backup::Discard
    }
}

fn parse(args: Vec<String>) -> Result<Command> {
    let mut args = Args(args);
    let Some(cmd) = args.next() else {
        bail!(USAGE);
    };
    // Search commands take raw query text, which may begin with dashes.
    let free_text = matches!(cmd.as_str(), "lookup" | "search" | "ui");
    let takes = |names: &[&str]| names.contains(&cmd.as_str());
    let keep_backup = takes(&["migrate", "upgrade"]) && args.flag("--keep-backup");
    let migrate_after = !(takes(&["upgrade"]) && args.flag("--no-migrate"));
    let voice = if takes(&["say-ipa"]) {
        args.value("--voice")?
    } else {
        None
    };
    let out = if takes(&["say-ipa"]) {
        args.value("--out")?
    } else {
        None
    };
    let background = takes(&["setup"]) && args.flag("--background");
    let no_orig = takes(&["prepare-workflow"]) && args.flag("--no-orig");
    let play = !(takes(&["say-ipa"]) && args.flag("--no-play"));
    if !free_text {
        args.no_unknown_flags()?;
    }
    let command = match cmd.as_str() {
        "import" => Command::Import {
            dict: args.required("bd import <dict_path> [data_dir]")?.into(),
            data: args.data(),
        },
        "list-unimported" => Command::ListUnimported { data: args.data() },
        "migrate" => Command::Migrate {
            data: args.data(),
            backup: backup_of(keep_backup),
        },
        "setup" => Command::Setup {
            data: args.data(),
            background,
        },
        "prepare-workflow" => Command::PrepareWorkflow { no_orig },
        "search" => Command::Search {
            id: args.required("bd search <dict_id> <query>")?,
            query: args.next().unwrap_or_default(),
            data: args.data(),
        },
        "lookup" => Command::Lookup {
            query: args.next().unwrap_or_default(),
            data: args.data(),
        },
        "ui" => Command::Ui {
            query: args.next().unwrap_or_default(),
        },
        "factory-reset" => Command::FactoryReset { data: args.data() },
        "package" => {
            let usage = "bd package <repo> <out_dir>";
            Command::Package {
                repo: args.required(usage)?,
                out: args.required(usage)?,
            }
        }
        "upgrade" => Command::Upgrade {
            repo: args
                .required("bd upgrade <repo> [workflow_dir] [--no-migrate] [--keep-backup]")?,
            dest: args.next(),
            migrate: migrate_after,
            backup: backup_of(keep_backup),
        },
        "say-ipa" => Command::SayIpa {
            ipa: args.required("bd say-ipa <ipa> [--voice Salli]")?,
            voice: voice.unwrap_or_else(|| "Salli".into()),
            out,
            play,
        },
        "version" => Command::Version,
        _ => bail!(USAGE),
    };
    // a stray argument is a mistake (a misplaced flag value, an unquoted path), never ignored
    if let Some(extra) = args.next() {
        bail!("unexpected argument {extra:?} for bd {cmd}");
    }
    Ok(command)
}

/// Parse `args` (everything after the program name) and run the subcommand.
pub fn run(args: Vec<String>) -> Result<()> {
    execute(parse(args)?)
}

fn data_dir(data: Option<PathBuf>, wf_dir: &Path) -> Result<DataDir> {
    match data {
        Some(path) => DataDir::create(path),
        None => env::data_dir(wf_dir),
    }
}

fn execute(command: Command) -> Result<()> {
    let wf_dir = env::workflow_dir();
    match command {
        Command::Import { dict, data } => {
            let data = data_dir(data, &wf_dir)?;
            ui::log_line(
                &data,
                &format!(
                    "\n=== import {}  (bd {}, workflow_dir={})",
                    dict.display(),
                    env!("CARGO_PKG_VERSION"),
                    wf_dir.display()
                ),
            );
            let r = import::import(&data, &wf_dir, &dict, Objects::Create);
            if r.is_ok() {
                ui::log_line(&data, "OK: import finished");
            }
            announced(&data, "Import", r)
        }
        Command::ListUnimported { data } => {
            let out = script_filter(data_dir(data, &wf_dir), |data| {
                list_unimported(data, &wf_dir, dict::all_paths())
            });
            println!("{}", serde_json::to_string_pretty(&out)?);
            Ok(())
        }
        Command::Migrate { data, backup } => {
            migrate::run(&data_dir(data, &wf_dir)?, &wf_dir, backup)
        }
        Command::Setup { data, background } => {
            setup::run(&data_dir(data, &wf_dir)?, &wf_dir, background)
        }
        Command::PrepareWorkflow { no_orig } => {
            if !no_orig {
                reset::save_original(&wf_dir)?;
            }
            if let Ok(data) = data_dir(None, &wf_dir) {
                migrate::stop_old_server(&data, &wf_dir);
            }
            Ok(())
        }
        Command::Search { id, query, data } => {
            show_and_prune(data_dir(data, &wf_dir), None, |data| {
                lookup::search_dict(data, &wf_dir, &id, &query)
            });
            Ok(())
        }
        Command::Lookup { query, data } => {
            show_and_prune(data_dir(data, &wf_dir), None, |data| {
                lookup::lookup(data, &wf_dir, &query)
            });
            Ok(())
        }
        Command::Ui { query } => {
            let id = std::env::var("dict_id").unwrap_or_default();
            let data = data_dir(None, &wf_dir)
                .and_then(|data| DataDir::new(std::path::absolute(data.path())?));
            show_and_prune(data, Some(&query), |data| {
                if id.is_empty() {
                    lookup::lookup(data, &wf_dir, &query)
                } else {
                    lookup::search_dict(data, &wf_dir, &id, &query)
                }
            });
            Ok(())
        }
        Command::FactoryReset { data } => {
            let data = data_dir(data, &wf_dir)?;
            let r = reset::run(&data, &wf_dir).map(|()| {
                "All imported dictionaries were deleted; the next lookup sets up the built-in ones"
                    .to_string()
            });
            announced(&data, "Factory reset", r)
        }
        Command::Package { repo, out } => pkg::package(Path::new(&repo), Path::new(&out)),
        Command::Upgrade {
            repo,
            dest,
            migrate,
            backup,
        } => pkg::upgrade(
            Path::new(&repo),
            dest.as_deref().map(Path::new),
            |dest| {
                let data = env::data_dir(dest)?;
                let writing = prepare_upgrade(&data, backup)?;
                Ok((data, writing))
            },
            |dest, (data, _writing)| {
                if !migrate {
                    return Ok(());
                }
                println!(
                    "Building the search index for your imported dictionaries (a minute or two)..."
                );
                migrate::run(&data, dest, backup)
            },
        ),
        Command::SayIpa {
            ipa,
            voice,
            out,
            play,
        } => say::say_ipa(
            &ipa,
            &voice,
            out.as_deref().map(Path::new),
            if play {
                say::Playback::Play
            } else {
                say::Playback::Skip
            },
        ),
        Command::Version => {
            println!("bd {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
    }
}

/// Print search output for the caller and then prune old rendered pages.
fn show_and_prune(
    data: Result<DataDir>,
    ui_query: Option<&str>,
    search: impl FnOnce(&DataDir) -> Result<serde_json::Value>,
) {
    let opened = data.as_ref().ok().cloned();
    let setup_running = || {
        opened
            .as_ref()
            .is_some_and(|data| Job::Setup.is_running(data))
    };
    // Keep polling if setup finishes while the search is still using partial results.
    let setup_was_running = ui_query.is_some() && setup_running();
    let mut result = script_filter(data, search);
    if let Some(query) = ui_query {
        if setup_was_running || setup_running() {
            result["rerun"] = json!(1);
        }
        println!("{}", lookup::ui_action(opened.as_ref(), query, &result));
    } else {
        println!("{result}");
    }
    if let Some(data) = opened {
        lookup::prune_cache(&data);
    }
}

/// Print the one line Alfred's notification shows for an action: what it did, or why it failed.
fn announced(data: &DataDir, what: &str, r: Result<String>) -> Result<()> {
    let r = reported(data, what, r);
    println!("{}", result_line(what, &r));
    r.map(drop)
}

fn result_line(what: &str, r: &Result<String>) -> String {
    match r {
        Ok(done) => done.clone(),
        Err(e) => format!("{what} failed: {e}").replace('\n', " "),
    }
}

/// Log a failure of a command Alfred runs and record it in the status file.
fn reported<T>(data: &DataDir, what: &str, r: Result<T>) -> Result<T> {
    if let Err(e) = &r {
        ui::log_line(data, &format!("ERROR ({what}): {e:?}"));
        ui::notify(data, &format!("{what} failed"), &format!("{e}"));
    }
    r
}

/// Before an upgrade changes any file: refuse while a migration runs, record `--keep-backup` so
/// a migration that a lookup starts with the new `bd` keeps the old data too, and hold the data
/// folder for writing (returned) so a factory reset cannot run during the upgrade. The migrate
/// lock is held while the choice is recorded, so no migration can start before it is.
fn prepare_upgrade(data: &DataDir, backup: Backup) -> Result<std::fs::File> {
    let Some(no_migration) = Job::Migrate.acquire(data)? else {
        bail!("an upgrade of the dictionaries is already running; try again when it has finished");
    };
    // a bd before 0.10.0 marks its migration with its pid in the lock file instead of a flock
    if Job::Migrate.held_by_older_bd(data, "bd") {
        bail!("the previous version is still upgrading the dictionaries; try again when it has finished");
    }
    // a pid such a bd left when it crashed is cleared, so a later process given it is not taken for it
    no_migration.set_len(0).context("clearing migrate.lock")?;
    let writing = share_data(data)?;
    migrate::remember_backup(data, backup)?;
    Ok(writing)
}

/// Script-filter output for Alfred: a data folder that cannot be opened, or a failed search,
/// becomes a message row, since Alfred shows nothing for a script filter that prints no JSON.
fn script_filter(
    data: Result<DataDir>,
    search: impl FnOnce(&DataDir) -> Result<serde_json::Value>,
) -> serde_json::Value {
    let (title, err) = match data {
        Err(e) => ("The workflow data folder is not usable", e),
        Ok(data) => match search(&data) {
            Ok(v) => return v,
            Err(e) => ("The search failed", e),
        },
    };
    json!({"items": [{"title": title, "subtitle": format!("{err:#}"), "valid": false}]})
}

/// Alfred JSON listing the dictionaries at `paths` whose id is not imported yet, and imported
/// ones whose pack and index are unusable or whose per-dictionary keyword is missing.
fn list_unimported(
    data: &DataDir,
    wf_dir: &Path,
    paths: Vec<PathBuf>,
) -> Result<serde_json::Value> {
    let imported = imported_ids(data)?;
    let wf = graph::Graph::load(wf_dir.join("info.plist")).ok();
    let unwired =
        |id: &str| !dict::is_builtin(id) && wf.as_ref().is_some_and(|g| !g.has_search_for(id));
    let mut items = vec![];
    for p in paths {
        match dict::read_info(&p) {
            Ok(info) => {
                let (id, name, arg) = (
                    storage_id(data, &info, &p).unwrap_or_else(|_| dict::id_of(&info, &p)),
                    dict::name_of(&info),
                    p.to_string_lossy(),
                );
                if !imported.contains(&id) {
                    items.push(json!({"title": name, "arg": arg}));
                } else if crate::pack::needs_reimport(data, &id) {
                    let sub = "Imported, but its search data is unavailable: select to re-import";
                    items.push(json!({"title": name, "subtitle": sub, "arg": arg}));
                } else if unwired(&id) {
                    let sub =
                        "Imported, but its search is missing or disconnected: select to repair it";
                    items.push(json!({"title": name, "subtitle": sub, "arg": arg}));
                }
            }
            Err(e) => eprintln!("Unable to process \"{}\": {e}", p.display()),
        }
    }
    Ok(json!({"items": items}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(args: &[&str]) -> Result<Command> {
        parse(args.iter().map(ToString::to_string).collect())
    }

    #[test]
    fn upgrade_takes_the_folder_after_any_flag() {
        for args in [
            ["upgrade", ".", "--no-migrate", "/wf"],
            ["upgrade", ".", "/wf", "--no-migrate"],
        ] {
            let Ok(Command::Upgrade { dest, migrate, .. }) = parsed(&args) else {
                panic!("did not parse");
            };
            assert_eq!(dest.as_deref(), Some("/wf"));
            assert!(!migrate);
        }
        let Ok(Command::Upgrade { dest, migrate, .. }) = parsed(&["upgrade", ".", "--no-migrate"])
        else {
            panic!("did not parse");
        };
        assert_eq!(dest, None);
        assert!(!migrate);
        assert!(matches!(
            parsed(&["upgrade", "."]),
            Ok(Command::Upgrade {
                dest: None,
                migrate: true,
                ..
            })
        ));
    }

    #[test]
    fn keep_backup_applies_to_migrate_and_upgrade() {
        assert_eq!(
            parsed(&["migrate", "--keep-backup"]).unwrap(),
            Command::Migrate {
                data: None,
                backup: Backup::Keep
            }
        );
        assert_eq!(
            parsed(&["migrate", "/d"]).unwrap(),
            Command::Migrate {
                data: Some("/d".into()),
                backup: Backup::Discard
            }
        );
    }

    #[test]
    fn a_flag_without_its_value_is_an_error_not_a_default() {
        assert!(parsed(&["say-ipa", "ipa", "--voice"]).is_err());
        let Ok(Command::SayIpa { voice, play, .. }) =
            parsed(&["say-ipa", "ipa", "--voice", "Joanna", "--no-play"])
        else {
            panic!("did not parse");
        };
        assert_eq!(voice, "Joanna");
        assert!(!play);
    }

    #[test]
    fn unknown_options_are_rejected() {
        assert!(parsed(&["setup", "--bogus"]).is_err());
        assert!(parsed(&["upgrade", ".", "--keep-backups"]).is_err());
        assert!(parsed(&["frobnicate"]).is_err());
        assert!(parsed(&[]).is_err());
    }

    #[test]
    fn lookup_text_may_start_with_dashes() {
        assert_eq!(
            parsed(&["lookup", "--weird", "/d"]).unwrap(),
            Command::Lookup {
                query: "--weird".into(),
                data: Some("/d".into())
            }
        );
    }

    #[test]
    fn ui_takes_one_raw_query() {
        for query in ["", "--data", "-word", " d: word "] {
            assert_eq!(
                parsed(&["ui", query]).unwrap(),
                Command::Ui {
                    query: query.into()
                }
            );
        }
        assert!(parsed(&["ui", "word", "extra"]).is_err());
    }

    #[test]
    fn the_removed_text_view_is_not_a_subcommand() {
        assert!(parsed(&["text-view", "/p.html"]).is_err());
    }

    #[test]
    fn an_empty_data_argument_means_the_default_folder() {
        assert_eq!(
            parsed(&["lookup", "word", ""]).unwrap(),
            Command::Lookup {
                query: "word".into(),
                data: None
            }
        );
    }

    #[test]
    fn a_data_folder_that_cannot_be_created_still_gives_alfred_a_row() {
        let file = std::env::temp_dir().join(format!("bd-cli-{}", uuid::Uuid::new_v4()));
        std::fs::write(&file, "a file where the folder should be").unwrap();
        let out = script_filter(data_dir(Some(file.join("data")), Path::new(".")), |_| {
            panic!("never searched")
        });
        assert_eq!(out["items"][0]["valid"], false);
        assert!(out["items"][0]["title"]
            .as_str()
            .unwrap()
            .contains("not usable"));
        let failed = script_filter(DataDir::new("/x"), |_| bail!("imported.json is damaged"));
        assert!(failed["items"][0]["subtitle"]
            .as_str()
            .unwrap()
            .contains("damaged"));
        std::fs::remove_file(&file).unwrap();
    }

    #[test]
    fn stray_arguments_are_rejected_not_ignored() {
        assert!(parsed(&["setup", "/d", "extra"]).is_err());
        assert!(parsed(&["upgrade", ".", "/wf", "extra"]).is_err());
        assert!(parsed(&["lookup", "word", "/d", "extra"]).is_err());
        assert!(parsed(&["version", "x"]).is_err());
        assert!(parsed(&["search", "id", "--q", "/d"]).is_ok());
    }

    #[test]
    fn a_keyword_search_prunes_old_pages_like_lookup() {
        let root = std::env::temp_dir().join(format!("bd-cli-prune-{}", uuid::Uuid::new_v4()));
        let data = DataDir::create(&root).unwrap();
        let page = data.cache_of("x").join("rev").join("a.html");
        std::fs::create_dir_all(page.parent().unwrap()).unwrap();
        let file = std::fs::File::create(&page).unwrap();
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(30 * 86400);
        file.set_modified(old).unwrap();
        execute(Command::Search {
            id: "x".into(),
            query: String::new(),
            data: Some(root.clone()),
        })
        .unwrap();
        assert!(!page.exists());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_failed_factory_reset_is_reported_where_the_user_sees_it() {
        let root = std::env::temp_dir().join(format!("bd-cli-reset-{}", uuid::Uuid::new_v4()));
        let data = DataDir::create(root.join("Workflow Data").join("x")).unwrap();
        // no info.plist.orig: the reset refuses
        let r = reported(&data, "Factory reset", reset::run(&data, &root));
        assert!(r.is_err());
        let status = std::fs::read_to_string(data.file("progress.txt")).unwrap();
        assert!(status.starts_with("Factory reset failed"), "{status}");
        let log = std::fs::read_to_string(data.file("import.log")).unwrap();
        assert!(log.contains("Factory reset"), "{log}");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn an_upgrade_prepares_before_touching_anything() {
        let root = std::env::temp_dir().join(format!("bd-cli-up-{}", uuid::Uuid::new_v4()));
        let data = DataDir::create(&root).unwrap();
        let running = Job::Migrate.acquire(&data).unwrap().unwrap();
        assert!(prepare_upgrade(&data, Backup::Keep).is_err());
        assert!(!data.file("migrate.keep-backup").exists());
        drop(running);
        let writing = prepare_upgrade(&data, Backup::Keep).unwrap();
        assert!(
            data.file("migrate.keep-backup").exists(),
            "recorded before bd is replaced"
        );
        assert!(
            crate::store::try_own_data(&data).unwrap().is_none(),
            "a factory reset refuses while the upgrade runs"
        );
        assert!(
            !Job::Migrate.is_running(&data),
            "the upgrade's own migration can start"
        );
        drop(writing);
        assert!(crate::store::try_own_data(&data).unwrap().is_some());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn unimported_dictionaries_are_told_apart_by_id_not_name() {
        let root = std::env::temp_dir().join(format!("bd-cli-lu-{}", uuid::Uuid::new_v4()));
        let data = DataDir::create(root.join("data")).unwrap();
        let bundle = |dir: &str, id: &str| {
            let p = root.join(dir);
            std::fs::create_dir_all(p.join("Contents")).unwrap();
            let mut info = plist::Dictionary::new();
            info.insert("CFBundleIdentifier".into(), id.into());
            info.insert("CFBundleDisplayName".into(), "Same Name".into());
            plist::Value::Dictionary(info)
                .to_file_xml(p.join("Contents/Info.plist"))
                .unwrap();
            p
        };
        let (a, b) = (bundle("a.dictionary", "x.a"), bundle("b.dictionary", "x.b"));
        crate::store::register_dict(&data, "Same Name", "x-a").unwrap();
        crate::pack::pack_and_index(
            &data,
            "x-a",
            vec![(
                "word".into(),
                vec![r#"<d:entry d:title="word">x</d:entry>"#.into()],
            )],
        )
        .unwrap();
        let out = list_unimported(&data, &root, vec![a.clone(), b.clone()]).unwrap();
        let args: Vec<&str> = out["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["arg"].as_str().unwrap())
            .collect();
        assert_eq!(args, [b.to_string_lossy()]);
        // an import whose workflow edit failed is offered again until its keyword exists
        std::fs::copy(
            concat!(env!("CARGO_MANIFEST_DIR"), "/../info.plist"),
            root.join("info.plist"),
        )
        .unwrap();
        let offered = |data: &DataDir| {
            let out = list_unimported(data, &root, vec![a.clone()]).unwrap();
            out["items"].as_array().unwrap().len()
        };
        assert_eq!(offered(&data), 1);
        import::create_workflow_objects(&root.join("info.plist"), "Same Name", "x-a").unwrap();
        assert_eq!(offered(&data), 0);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_failed_lookup_repair_leads_to_a_working_reimport() {
        let root = std::env::temp_dir().join(format!("bd-picker-repair-{}", uuid::Uuid::new_v4()));
        let data = DataDir::create(root.join("data")).unwrap();
        std::fs::copy(
            concat!(env!("CARGO_MANIFEST_DIR"), "/../info.plist"),
            root.join("info.plist"),
        )
        .unwrap();
        let bundle = root.join("book.dictionary");
        let id = "example-book";
        crate::appledict::test_bundle(&bundle, "example.book", "Book", "book");
        import::import(&data, &root, &bundle, Objects::Create).unwrap();
        // The legacy registry lacks the original bundle identifier.
        std::fs::write(
            data.file("imported.json"),
            r#"{"items":[{"title":"Book","arg":"example-book"}]}"#,
        )
        .unwrap();
        let pick = || list_unimported(&data, &root, vec![bundle.clone()]).unwrap();
        assert_eq!(pick()["items"], json!([]));
        std::fs::write(data.file("setup.done"), "").unwrap();
        std::fs::OpenOptions::new()
            .write(true)
            .open(data.pack(id))
            .unwrap()
            .set_len(2)
            .unwrap();
        migrate::run(&data, &root, Backup::Keep).unwrap_err();
        let notice = lookup::lookup(&data, &root, "").unwrap();
        assert!(notice["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["subtitle"]
                .as_str()
                .is_some_and(|s| s.contains(".dict-import"))));
        let selected = pick();
        let arg = selected["items"][0]["arg"].as_str().unwrap();
        assert_eq!(Path::new(arg), bundle);
        import::import(&data, &root, Path::new(arg), Objects::Create).unwrap();
        assert!(crate::pack::index_ok(&data, id));
        assert_eq!(pick()["items"], json!([]));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_picker_offers_disconnected_searches_and_reimport_repairs_them_in_place() {
        let root = std::env::temp_dir().join(format!("bd-picker-wire-{}", uuid::Uuid::new_v4()));
        let data = DataDir::create(root.join("data")).unwrap();
        let root = root.canonicalize().unwrap();
        let path = root.join("info.plist");
        std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/../info.plist"), &path).unwrap();
        let bundle = root.join("book.dictionary");
        let id = "example-book";
        crate::appledict::test_bundle(&bundle, "example.book", "Book", "book");
        import::import(&data, &root, &bundle, Objects::Create).unwrap();
        let original = graph::Graph::load(&path).unwrap();
        let mut disconnected = graph::Graph::load(&path).unwrap();
        let connections = disconnected
            .root
            .get_mut("connections")
            .unwrap()
            .as_dictionary_mut()
            .unwrap();
        let (_, argument_edges) = connections
            .iter_mut()
            .find(|(uid, edges)| {
                uid.as_str() != graph::LOOKUP_INPUT
                    && edges.as_array().unwrap().iter().any(|edge| {
                        edge.as_dictionary().unwrap()["destinationuid"].as_string()
                            == Some(graph::LOOKUP_UI)
                    })
            })
            .unwrap();
        argument_edges.as_array_mut().unwrap().clear();
        disconnected.save().unwrap();
        let pick = || list_unimported(&data, &root, vec![bundle.clone()]).unwrap();
        assert_eq!(pick()["items"][0]["arg"].as_str(), bundle.to_str());
        assert!(!disconnected.has_search_for(id));
        import::import(&data, &root, &bundle, Objects::Create).unwrap();
        assert_eq!(graph::Graph::load(&path).unwrap().root, original.root);
        assert_eq!(pick()["items"], json!([]));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_picker_flags_only_dictionaries_that_lookup_cannot_repair() {
        let root = std::env::temp_dir().join(format!("bd-picker-flag-{}", uuid::Uuid::new_v4()));
        let data = DataDir::create(root.join("data")).unwrap();
        std::fs::copy(
            concat!(env!("CARGO_MANIFEST_DIR"), "/../info.plist"),
            root.join("info.plist"),
        )
        .unwrap();
        let bundle = root.join("book.dictionary");
        let id = "example-book";
        crate::appledict::test_bundle(&bundle, "example.book", "Book", "book");
        import::import(&data, &root, &bundle, Objects::Create).unwrap();
        let offered = |data: &DataDir| {
            list_unimported(data, &root, vec![bundle.clone()]).unwrap()["items"]
                .as_array()
                .unwrap()
                .len()
        };
        assert_eq!(offered(&data), 0);
        // a missing or stale index next to a readable pack is rebuilt by lookup
        std::fs::remove_file(data.index(id)).unwrap();
        assert_eq!(offered(&data), 0, "missing index");
        std::fs::write(data.index(id), b"OLDMAGIC").unwrap();
        assert_eq!(offered(&data), 0, "older index format");
        // a recently failed migration means the repair does not work
        std::fs::write(Job::Migrate.failed_path(&data), "boom").unwrap();
        assert_eq!(offered(&data), 1, "failed repair");
        std::fs::remove_file(Job::Migrate.failed_path(&data)).unwrap();
        // no pack and no legacy pages: nothing to rebuild from
        std::fs::remove_file(data.index(id)).unwrap();
        std::fs::remove_file(data.pack(id)).unwrap();
        assert_eq!(offered(&data), 1, "nothing to rebuild from");
        std::fs::remove_dir_all(root).unwrap();
    }

    /// Stands in for a running older `bd` when a copy of this test binary named `bd` runs it.
    #[test]
    #[ignore = "helper process for an_upgrade_waits_for_an_older_bds_migration"]
    fn older_bd_stand_in() {
        if std::env::var_os("BD_FAKE_OLD_BD").is_some() {
            std::thread::sleep(std::time::Duration::from_secs(60));
        }
    }

    #[test]
    fn an_upgrade_waits_for_an_older_bds_migration() {
        let root = std::env::temp_dir().join(format!("bd-cli-old-{}", uuid::Uuid::new_v4()));
        let data = DataDir::create(&root).unwrap();
        // a copy of this (linker-signed) test binary named bd, sleeping in a helper test
        let fake = root.join("bd");
        std::fs::copy(std::env::current_exe().unwrap(), &fake).unwrap();
        // a fork by another test thread may briefly hold the new copy open for writing
        let mut old = (0..100)
            .find_map(|_| {
                match std::process::Command::new(&fake)
                    .args(["--ignored", "--exact", "cli::tests::older_bd_stand_in"])
                    .env("BD_FAKE_OLD_BD", "1")
                    .stdout(std::process::Stdio::null())
                    .spawn()
                {
                    Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy => {
                        std::thread::sleep(std::time::Duration::from_millis(20));
                        None
                    }
                    r => Some(r.unwrap()),
                }
            })
            .unwrap();
        std::fs::write(Job::Migrate.lock_path(&data), old.id().to_string()).unwrap();
        assert!(Job::Migrate.held_by_older_bd(&data, "bd"));
        assert!(prepare_upgrade(&data, Backup::Discard).is_err());
        assert!(
            !Job::Migrate.held_by_older_bd(&data, "sleep"),
            "another program's pid"
        );
        old.kill().unwrap();
        old.wait().unwrap();
        assert!(!Job::Migrate.held_by_older_bd(&data, "bd"), "it has exited");
        assert!(prepare_upgrade(&data, Backup::Discard).is_ok());
        assert_eq!(
            std::fs::read_to_string(Job::Migrate.lock_path(&data)).unwrap(),
            "",
            "the stale pid is cleared"
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn an_action_prints_one_line_that_depends_on_success() {
        let ok: Result<String> = Ok("Imported Book: 3 entries".into());
        assert_eq!(result_line("Import", &ok), "Imported Book: 3 entries");
        let failed: Result<String> = Err(anyhow::anyhow!("bad\nfile"));
        assert_eq!(result_line("Import", &failed), "Import failed: bad file");
    }

    #[test]
    fn required_arguments_are_enforced() {
        assert!(parsed(&["import"]).is_err());
        assert!(parsed(&["search"]).is_err());
        assert!(parsed(&["package", "repo"]).is_err());
        assert_eq!(parsed(&["version"]).unwrap(), Command::Version);
    }
}
