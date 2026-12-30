//! Command-line parsing and dispatch. Each subcommand does its work in its own module.
use crate::import::{self, Objects};
use crate::migrate::{self, Backup};
use crate::store::{
    has_namesake, import_id, imported_ids, read_registry, share_data, storage_id, DataDir, Job,
    OlderBdClaim,
};
use crate::{dict, env, graph, jobs, lookup, pkg, reset, say, setup, sweep, ui};
use anyhow::{bail, Context, Result};
use serde_json::json;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

const USAGE: &str = "usage: bd <import|search|lookup|ui|setup|list-unimported|prepare-workflow|migrate|factory-reset|prune|package|upgrade|say-ipa|version> ...";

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
        shown: Option<String>,
    },
    FactoryReset {
        data: Option<PathBuf>,
    },
    Prune {
        data: Option<PathBuf>,
    },
    Package {
        repo: PathBuf,
        out: PathBuf,
    },
    Upgrade {
        repo: PathBuf,
        dest: Option<PathBuf>,
        migrate: bool,
        backup: Backup,
    },
    SayIpa {
        ipa: String,
        voice: String,
        out: Option<PathBuf>,
        play: bool,
    },
    Version,
}

/// The arguments after the subcommand name, consumed flag by flag and then positionally.
/// Paths are kept as given; text (queries, ids) has bytes that are not UTF-8 replaced, so no
/// argument can stop a script filter from printing its JSON.
struct Args(Vec<OsString>);

impl Args {
    /// Remove `--name` wherever it appears; true if it was there.
    fn flag(&mut self, name: &str) -> bool {
        let before = self.0.len();
        self.0.retain(|a| a != name);
        self.0.len() != before
    }

    /// Remove `--name <value>`; an error if the flag has no value.
    fn value(&mut self, name: &str) -> Result<Option<OsString>> {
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
        match self
            .0
            .iter()
            .find(|a| a.as_encoded_bytes().starts_with(b"--"))
        {
            Some(f) => bail!("unknown option {}", f.to_string_lossy()),
            None => Ok(()),
        }
    }

    /// The next positional argument.
    fn next(&mut self) -> Option<OsString> {
        (!self.0.is_empty()).then(|| self.0.remove(0))
    }

    /// The next positional argument as text.
    fn text(&mut self) -> Option<String> {
        self.next().map(lossy)
    }

    /// The next positional argument, or a usage error.
    fn required(&mut self, usage: &str) -> Result<OsString> {
        self.next().with_context(|| format!("usage: {usage}"))
    }

    /// The optional data folder argument; an empty one (an unset Alfred variable) means the default.
    fn data(&mut self) -> Option<PathBuf> {
        self.next().filter(|d| !d.is_empty()).map(PathBuf::from)
    }
}

fn lossy(arg: OsString) -> String {
    arg.to_string_lossy().into_owned()
}

fn backup_of(keep: bool) -> Backup {
    if keep {
        Backup::Keep
    } else {
        Backup::Discard
    }
}

fn parse(args: Vec<OsString>) -> Result<Command> {
    let mut args = Args(args);
    let Some(cmd) = args.text() else {
        bail!(USAGE);
    };
    // Search commands take raw query text, which may begin with dashes.
    let free_text = matches!(cmd.as_str(), "lookup" | "search" | "ui");
    let takes = |names: &[&str]| names.contains(&cmd.as_str());
    let keep_backup = takes(&["migrate", "upgrade"]) && args.flag("--keep-backup");
    let migrate_after = !(takes(&["upgrade"]) && args.flag("--no-migrate"));
    let voice = if takes(&["say-ipa"]) {
        args.value("--voice")?.map(lossy)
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
            id: lossy(args.required("bd search <dict_id> <query>")?),
            query: args.text().unwrap_or_default(),
            data: args.data(),
        },
        "lookup" => Command::Lookup {
            query: args.text().unwrap_or_default(),
            data: args.data(),
        },
        "ui" => Command::Ui {
            query: args.text().unwrap_or_default(),
            shown: args.text(),
        },
        "factory-reset" => Command::FactoryReset { data: args.data() },
        "prune" => Command::Prune { data: args.data() },
        "package" => {
            let usage = "bd package <repo> <out_dir>";
            Command::Package {
                repo: args.required(usage)?.into(),
                out: args.required(usage)?.into(),
            }
        }
        "upgrade" => Command::Upgrade {
            repo: args
                .required("bd upgrade <repo> [workflow_dir] [--no-migrate] [--keep-backup]")?
                .into(),
            dest: args.next().map(PathBuf::from),
            migrate: migrate_after,
            backup: backup_of(keep_backup),
        },
        "say-ipa" => Command::SayIpa {
            ipa: lossy(args.required("bd say-ipa <ipa> [--voice Salli]")?),
            voice: voice.unwrap_or_else(|| "Salli".into()),
            out: out.map(PathBuf::from),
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
pub fn run(args: Vec<OsString>) -> Result<()> {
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
            reset::save_original(&wf_dir, !no_orig)?;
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
        Command::Ui { query, shown } => {
            let id = std::env::var("dict_id").unwrap_or_default();
            let data = data_dir(None, &wf_dir)
                .and_then(|data| DataDir::new(std::path::absolute(data.path())?));
            show_and_prune(data, Some((&query, shown.as_deref())), |data| {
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
            let reset =
                env::alfred_data_parent().and_then(|alfred| reset::run(&data, &wf_dir, &alfred));
            let r = reset.map(|()| {
                "All imported dictionaries were deleted; the next lookup sets up the built-in ones"
                    .to_string()
            });
            announced(&data, "Factory reset", r)
        }
        Command::Prune { data } => {
            let data = data_dir(data, &wf_dir)?;
            lookup::prune_cache(&data);
            sweep::data_folder(&data);
            Ok(())
        }
        Command::Package { repo, out } => pkg::package(&repo, &out),
        Command::Upgrade {
            repo,
            dest,
            migrate,
            backup,
        } => pkg::upgrade(
            &repo,
            dest.as_deref(),
            |dest| {
                let data = env::data_dir(dest)?;
                let upgrading = prepare_upgrade(&data, backup)?;
                // before the graph is patched, which converts only a search that names an id
                // so a failure stops the upgrade: its keyword would never be converted afterwards
                migrate::adopt_empty_id(&data, dest).context(
                    "keeping a dictionary stored under an empty id; nothing was upgraded",
                )?;
                Ok((data, upgrading))
            },
            |dest, (data, _upgrading)| {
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
            out.as_deref(),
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

/// Print search output for the caller and leave pruning old rendered pages to another process.
fn show_and_prune(
    data: Result<DataDir>,
    ui: Option<(&str, Option<&str>)>,
    search: impl FnOnce(&DataDir) -> Result<serde_json::Value>,
) {
    let opened = data.as_ref().ok().cloned();
    let setup_running = || {
        opened
            .as_ref()
            .is_some_and(|data| Job::Setup.is_running(data))
    };
    // Keep polling if setup finishes while the search is still using partial results.
    let setup_was_running = ui.is_some() && setup_running();
    let mut result = script_filter(data, search);
    if let Some((query, shown)) = ui {
        if setup_was_running || setup_running() {
            result["rerun"] = json!(1);
        }
        println!(
            "{}",
            lookup::ui_action(opened.as_ref(), query, &result, shown)
        );
    } else {
        println!("{result}");
    }
    if let Some(data) = opened.filter(lookup::prune_due) {
        jobs::spawn_prune(&data);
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

/// What an upgrade holds until its end; dropping it releases both.
struct Upgrading {
    /// Keeps factory reset out.
    _writing: std::fs::File,
    /// Keeps a `bd` that is being replaced from starting a migration.
    _claim: OlderBdClaim,
}

/// Before an upgrade changes any file: refuse while a migration runs, record `--keep-backup` so
/// a migration that a lookup starts with the new `bd` keeps the old data too, and hold the data
/// folder for writing so a factory reset cannot run during the upgrade. The migrate
/// lock is held while the choice is recorded, so no migration can start before it is.
fn prepare_upgrade(data: &DataDir, backup: Backup) -> Result<Upgrading> {
    let Some(no_migration) = Job::Migrate.acquire(data)? else {
        bail!("an upgrade of the dictionaries is already running; try again when it has finished");
    };
    // a bd before 0.10.0 marks its migration with its pid in the lock file instead of a flock
    if Job::Migrate.held_by_older_bd(data, "bd") {
        bail!("the dictionaries are still being upgraded (by another upgrade or the previous version); try again when it has finished");
    }
    // replaces any pid such a bd left when it crashed. One that starts a migration would ignore
    // the choice to keep a backup, and reads this pid as one already running
    let claim = OlderBdClaim::new(data, Job::Migrate, &no_migration)?;
    let writing = share_data(data)?;
    migrate::remember_backup(data, backup)?;
    Ok(Upgrading {
        _writing: writing,
        _claim: claim,
    })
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

/// Alfred JSON listing the dictionaries at `paths` whose id is not imported yet, imported ones
/// that need a re-import (`pack::needs_reimport`) or whose per-dictionary keyword is missing, and
/// other bundles (such as a new edition) with an imported identifier under another folder name,
/// under the recorded one with another title, or under another title than an entry from before
/// folder names were recorded.
fn list_unimported(
    data: &DataDir,
    wf_dir: &Path,
    paths: Vec<PathBuf>,
) -> Result<serde_json::Value> {
    let imported = imported_ids(data)?;
    let registry = read_registry(data)?;
    let listed: Vec<(String, String)> = paths
        .iter()
        .filter_map(|p| {
            let info = dict::read_info(p).ok()?;
            Some((dict::id_of(&info, p), dict::source_of(&info, p).ok()?))
        })
        .collect();
    let wf = graph::Graph::load(wf_dir.join("info.plist")).ok();
    let unwired =
        |id: &str| !dict::is_builtin(id) && wf.as_ref().is_some_and(|g| !g.has_search_for(id));
    let mut items = vec![];
    for p in &paths {
        match dict::read_info(p) {
            Ok(info) => {
                let (id, name, arg) = (
                    storage_id(data, &info, p).unwrap_or_else(|_| dict::id_of(&info, p)),
                    dict::name_of(&info),
                    p.to_string_lossy(),
                );
                // a renamed dictionary that import would give an entry other than `id`
                let renamed = import_id(data, &info, p, || has_namesake(&info, p, &paths))
                    .is_ok_and(|to| to != id);
                if !imported.contains(&id) {
                    items.push(json!({"title": name, "arg": arg}));
                } else if renamed {
                    let sub = "Imported under its old folder name: select to update";
                    items.push(json!({"title": name, "subtitle": sub, "arg": arg}));
                } else if let Some((sub, valid)) = registry["items"]
                    .as_array()
                    .and_then(|items| items.iter().find(|e| e["arg"] == *id))
                    .and_then(|e| other_bundle(e, &info, p, &id, &listed))
                {
                    items.push(json!({"title": name, "subtitle": sub, "arg": arg, "valid": valid}));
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

/// For a bundle that is not the one `entry` records: the picker's subtitle, and whether import
/// would let it take the entry over. `listed` holds the id and source of every listed bundle.
fn other_bundle(
    entry: &serde_json::Value,
    info: &plist::Dictionary,
    path: &Path,
    id: &str,
    listed: &[(String, String)],
) -> Option<(String, bool)> {
    // import refuses these, whatever the entry records
    if dict::is_impostor(info, path) {
        return None;
    }
    let source = dict::source_of(info, path).ok()?;
    let written = entry["title"].as_str()?;
    let title = dict::clean_name(written).unwrap_or_else(|| "Dictionary".to_string());
    let recorded = entry["source"].as_str();
    if recorded == Some(source.as_str()) {
        // a new edition under the same folder name; another copy may still be installed
        return (written != dict::written_name_of(info)).then(|| {
            let sub = format!("Same folder name as \"{title}\", new title: select to replace it");
            (sub, true)
        });
    }
    let in_the_way = match recorded.filter(|r| dict::is_renamed_source(info, path, r)) {
        Some(recorded) => {
            // import also looks beside this bundle, where discovery may not have listed it
            let beside = dict::old_bundle_beside(path, recorded).is_some_and(|old| {
                dict::read_info(&old)
                    .and_then(|i| dict::source_of(&i, &old))
                    .is_ok_and(|s| s == recorded)
            });
            (beside || listed.iter().any(|(_, s)| s == recorded))
                .then(|| recorded.rsplit('/').next().unwrap_or(recorded))
        }
        // an older entry does not say which folder: only a new title tells a new edition apart
        None => {
            if written == dict::written_name_of(info)
                || recorded.is_some_and(|r| !dict::is_earlier_source(info, path, r))
            {
                return None;
            }
            listed
                .iter()
                .any(|(other, s)| other == id && *s != source)
                .then_some("the other one")
        }
    };
    Some(match in_the_way {
        Some(what) => (
            format!("Same identifier as \"{title}\": remove {what} to import this instead"),
            false,
        ),
        None => (
            format!("Replaces \"{title}\", whose bundle is no longer installed"),
            true,
        ),
    })
}

#[cfg(test)]
mod tests;
