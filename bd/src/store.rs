//! The workflow data folder: typed paths, file locks, atomic writes and the registry of
//! imported dictionaries (`imported.json`).
use crate::dict;
use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::fs::{File, OpenOptions, TryLockError};
use std::io::Write;
use std::path::{Path, PathBuf};

/// The folder holding every imported dictionary, its caches, locks and logs.
/// Never empty, so a missing setting cannot turn into paths at the filesystem root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataDir(PathBuf);

impl DataDir {
    /// Wrap `path`, rejecting an empty one.
    pub fn new(path: impl Into<PathBuf>) -> Result<Self> {
        let path = path.into();
        if path.as_os_str().is_empty() {
            bail!("the workflow data folder is not set");
        }
        Ok(DataDir(path))
    }

    /// Wrap `path` and create the folder.
    pub fn create(path: impl Into<PathBuf>) -> Result<Self> {
        let dir = Self::new(path)?;
        std::fs::create_dir_all(&dir.0).with_context(|| format!("creating {}", dir.0.display()))?;
        Ok(dir)
    }

    /// The folder itself.
    pub fn path(&self) -> &Path {
        &self.0
    }

    /// A file or folder directly inside the data folder.
    pub fn file(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    /// A dictionary's own folder.
    pub fn dict_dir(&self, id: &str) -> PathBuf {
        self.0.join(id)
    }

    /// A dictionary's compressed definitions.
    pub fn pack(&self, id: &str) -> PathBuf {
        self.dict_dir(id).join("defs.pack")
    }

    /// A dictionary's search index.
    pub fn index(&self, id: &str) -> PathBuf {
        self.dict_dir(id).join("index.bin")
    }

    /// A dictionary's pre-Rust folder of HTML pages.
    pub fn legacy_html(&self, id: &str) -> PathBuf {
        self.dict_dir(id).join("html")
    }

    /// The rendered-page cache, and one dictionary's part of it.
    pub fn cache(&self) -> PathBuf {
        self.0.join("cache")
    }

    /// One dictionary's rendered pages.
    pub fn cache_of(&self, id: &str) -> PathBuf {
        self.cache().join(id)
    }

    /// Lock file serialising writers of one dictionary. A `bd` before 0.10.0 reserved no names,
    /// so a dictionary it registered as `data` or `migrate` gets `<id>.dict.lock`: `<id>.lock`
    /// is a global lock, which its writer may already hold and would then wait on for ever.
    pub fn dict_lock(&self, id: &str) -> PathBuf {
        // no id `bd` derives holds a `.`, so this is no other dictionary's lock
        let kind = if dict::is_reserved(id) {
            "dict.lock"
        } else {
            "lock"
        };
        self.0.join(format!("{id}.{kind}"))
    }
}

/// `path` with `.suffix` appended to its file name (`index.bin` -> `index.bin.tmp`).
pub fn sibling(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".");
    name.push(suffix);
    PathBuf::from(name)
}

/// True if `path` was modified within the last `secs` seconds.
pub fn modified_within(path: &Path, secs: u64) -> bool {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .is_some_and(|e| e.as_secs() < secs)
}

/// The private temp file a writer of `path` uses before renaming it into place.
pub fn temp_path(path: &Path) -> PathBuf {
    sibling(path, &format!("{}.tmp", std::process::id()))
}

/// Whether an atomic write also flushes the new contents to disk before the rename.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Durability {
    Sync,
    Buffered,
}

/// Write `path` through this process's temp file and a rename, so readers never see half a file;
/// the temp file is removed if `fill` or the rename fails.
pub fn write_atomic_with(
    path: &Path,
    durability: Durability,
    fill: impl FnOnce(&mut std::io::BufWriter<File>) -> Result<()>,
) -> Result<()> {
    let tmp = temp_path(path);
    let res = (|| {
        let file = File::create(&tmp).with_context(|| format!("creating {}", tmp.display()))?;
        let mut w = std::io::BufWriter::new(file);
        fill(&mut w).with_context(|| format!("writing {}", tmp.display()))?;
        w.flush()?;
        if durability == Durability::Sync {
            w.get_ref()
                .sync_all()
                .with_context(|| format!("syncing {}", tmp.display()))?;
        }
        drop(w);
        std::fs::rename(&tmp, path).with_context(|| format!("replacing {}", path.display()))
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res
}

/// Replace `to` with a copy of `from` through a temp file and a rename, so a reader (or a running
/// script) never sees it half-written; a failure leaves `to` as it was.
pub fn copy_atomic(from: &Path, to: &Path) -> Result<()> {
    let tmp = temp_path(to);
    let res = std::fs::copy(from, &tmp)
        .with_context(|| format!("copying {}", from.display()))
        .and_then(|_| {
            std::fs::rename(&tmp, to).with_context(|| format!("replacing {}", to.display()))
        });
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res
}

/// Write `bytes` to `path` atomically (see [`write_atomic_with`]).
pub fn write_atomic(path: &Path, bytes: impl AsRef<[u8]>) -> Result<()> {
    write_atomic_with(path, Durability::Buffered, |w| {
        Ok(w.write_all(bytes.as_ref())?)
    })
}

/// Open `path` (creating it) and take an exclusive lock, released when the file drops.
pub fn lock_exclusive(path: &Path) -> Result<File> {
    let f = open_lock_file(path)?;
    f.lock()
        .with_context(|| format!("locking {}", path.display()))?;
    Ok(f)
}

/// Open `path` and take a shared lock, released when the file drops.
pub fn lock_shared(path: &Path) -> Result<File> {
    let f = open_lock_file(path)?;
    f.lock_shared()
        .with_context(|| format!("locking {}", path.display()))?;
    Ok(f)
}

fn open_lock_file(path: &Path) -> Result<File> {
    OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)
        .with_context(|| format!("opening {}", path.display()))
}

/// Take the lock at `path` without waiting; `None` when another process holds it.
/// The kernel drops the lock when its holder exits, so a crashed job never leaves it stuck.
pub fn try_lock_exclusive(path: &Path) -> Result<Option<File>> {
    let f = open_lock_file(path)?;
    match f.try_lock() {
        Ok(()) => Ok(Some(f)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(e)) => {
            Err(e).with_context(|| format!("locking {}", path.display()))
        }
    }
}

/// Lock every writer of the data folder holds shared while it runs, and factory reset exclusively.
fn data_lock_path(data: &DataDir) -> PathBuf {
    data.file("data.lock")
}

/// Hold the data folder for writing alongside other writers; waits while a factory reset runs.
pub fn share_data(data: &DataDir) -> Result<File> {
    lock_shared(&data_lock_path(data))
}

/// Hold the data folder alone, or `None` while an import or upgrade is writing to it.
pub fn try_own_data(data: &DataDir) -> Result<Option<File>> {
    try_lock_exclusive(&data_lock_path(data))
}

/// True for the lock files that must outlive a factory reset (their holders keep the inode).
pub fn is_lock_file(name: &std::ffi::OsStr) -> bool {
    Path::new(name).extension().is_some_and(|e| e == "lock")
}

const PROBE_GRACE_TRIES: u32 = 20;
const PROBE_GRACE_STEP: std::time::Duration = std::time::Duration::from_millis(5);

/// Fail with the underlying error if the data folder cannot hold lock files or new ones.
pub fn check_writable(data: &DataDir) -> Result<()> {
    open_lock_file(&Job::Setup.lock_path(data))?;
    // an existing lock file opens even in a folder where nothing can be created
    can_create_in(data.path()).with_context(|| format!("writing to {}", data.path().display()))
}

/// Ask the system, without writing anything, whether files can be created in `dir`.
fn can_create_in(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let dir = std::ffi::CString::new(dir.as_os_str().as_bytes())?;
    // SAFETY: The path is a valid NUL-terminated string.
    let status = unsafe { libc::access(dir.as_ptr(), libc::W_OK | libc::X_OK) };
    if status == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

/// A background job (`setup`, `migrate`) that holds its lock file for as long as it runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Job {
    Setup,
    Migrate,
}

impl Job {
    /// The `bd` subcommand that runs the job.
    pub fn command(self) -> &'static str {
        match self {
            Job::Setup => "setup",
            Job::Migrate => "migrate",
        }
    }

    /// The job's lock file.
    pub fn lock_path(self, data: &DataDir) -> PathBuf {
        data.file(&format!("{}.lock", self.command()))
    }

    /// The marker file left when the job fails.
    pub fn failed_path(self, data: &DataDir) -> PathBuf {
        data.file(&format!("{}.failed", self.command()))
    }

    /// True while some process holds the job's lock.
    pub fn is_running(self, data: &DataDir) -> bool {
        // an unopenable lock file is reported by `check_writable`, not mistaken for a running job
        try_lock_exclusive(&self.lock_path(data)).is_ok_and(|held| held.is_none())
    }

    /// True while a `bd` before 0.10.0 runs the job: it wrote its pid into the lock file (and
    /// deletes the file when done) instead of holding a flock. `name` is that program's file name.
    pub fn held_by_older_bd(self, data: &DataDir, name: &str) -> bool {
        let Ok(text) = std::fs::read_to_string(self.lock_path(data)) else {
            return false;
        };
        let Ok(pid) = text.trim().parse::<i32>() else {
            return false;
        };
        // an upgrade writes its own pid to hold an older bd off
        if pid <= 0 || pid.unsigned_abs() == std::process::id() {
            return false;
        }
        #[cfg(target_os = "macos")]
        return crate::legacy_server::executable_path(pid)
            .is_some_and(|p| p.file_name().is_some_and(|n| n == name));

        #[cfg(not(target_os = "macos"))]
        std::process::Command::new("ps")
            .args(["-p", &pid.to_string(), "-o", "comm="])
            .output()
            .is_ok_and(|o| {
                let comm = String::from_utf8_lossy(&o.stdout);
                o.status.success()
                    && Path::new(comm.trim())
                        .file_name()
                        .is_some_and(|n| n == name)
            })
    }

    /// Take the job's lock, or `None` when the job is already running. Waits a moment first:
    /// a lookup probing the lock (`is_running`) holds it for an instant and must not make a
    /// starting job give up.
    pub fn acquire(self, data: &DataDir) -> Result<Option<File>> {
        for _ in 0..PROBE_GRACE_TRIES {
            if let Some(held) = try_lock_exclusive(&self.lock_path(data))? {
                return Ok(Some(held));
            }
            std::thread::sleep(PROBE_GRACE_STEP);
        }
        Ok(None)
    }
}

/// This process's pid in a job's lock file, which a `bd` before 0.10.0 reads as the job running
/// (it knows no flock). Cleared on drop; a crash leaves a dead pid, which every `bd` ignores.
#[derive(Debug)]
pub struct OlderBdClaim(PathBuf);

impl OlderBdClaim {
    /// Write the pid into the lock file `held`, the job's own, whose flock the caller holds.
    pub fn new(data: &DataDir, job: Job, mut held: &File) -> Result<Self> {
        let path = job.lock_path(data);
        held.set_len(0)
            .and_then(|()| held.write_all(std::process::id().to_string().as_bytes()))
            .with_context(|| format!("writing {}", path.display()))?;
        Ok(OlderBdClaim(path))
    }
}

impl Drop for OlderBdClaim {
    fn drop(&mut self) {
        let ours = std::process::id().to_string();
        // in place, never removed: another process may hold a flock on the file
        if std::fs::read_to_string(&self.0).is_ok_and(|pid| pid == ours) {
            let _ = std::fs::write(&self.0, "");
        }
    }
}

/// True if `id` can name a dictionary's folder: one plain file name inside the data folder,
/// never a path (`/abs`, `a/b`), `.`, `..` or empty.
pub fn is_safe_id(id: &str) -> bool {
    !id.is_empty() && id != "." && id != ".." && !id.contains(['/', '\0'])
}

/// One imported dictionary as listed in `imported.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DictRef {
    pub title: String,
    pub id: String,
}

fn registry_path(data: &DataDir) -> PathBuf {
    data.file("imported.json")
}

/// The registry; a missing file is an empty one, an unreadable or malformed one is an error
/// (so a damaged list is reported, never silently replaced).
fn read_registry(data: &DataDir) -> Result<Value> {
    let path = registry_path(data);
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(json!({"items": []})),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    let v: Value =
        serde_json::from_str(&text).with_context(|| format!("{} is damaged", path.display()))?;
    if !v["items"].is_array() {
        bail!("{} is damaged: it has no items list", path.display());
    }
    Ok(v)
}

/// The imported dictionaries, in import order; an entry whose id is not a safe folder name
/// (see [`is_safe_id`]) is skipped like one missing a field.
pub fn imported_dicts(data: &DataDir) -> Result<Vec<DictRef>> {
    let registry = read_registry(data)?;
    Ok(registry["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|i| {
            let id = i["arg"].as_str().filter(|id| is_safe_id(id))?;
            Some(DictRef {
                title: i["title"].as_str()?.to_string(),
                id: id.to_string(),
            })
        })
        .collect())
}

/// Ids of the imported dictionaries.
pub fn imported_ids(data: &DataDir) -> Result<Vec<String>> {
    Ok(imported_dicts(data)?.into_iter().map(|d| d.id).collect())
}

/// Run `edit` on the registry under its lock; it returns true when it changed the list,
/// which is then written back atomically.
pub fn update_registry<T>(
    data: &DataDir,
    edit: impl FnOnce(&mut Vec<Value>) -> Result<(T, bool)>,
) -> Result<T> {
    let _lock = lock_exclusive(&data.file("imported.lock"))?;
    let mut registry = read_registry(data)?;
    let Some(items) = registry["items"].as_array_mut() else {
        bail!("imported.json has no items list");
    };
    let (out, changed) = edit(items)?;
    if changed {
        // flushed to disk: losing the registry loses track of every import
        let text = serde_json::to_string_pretty(&registry)?;
        write_atomic_with(&registry_path(data), Durability::Sync, |w| {
            Ok(w.write_all(text.as_bytes())?)
        })?;
    }
    Ok(out)
}

/// True if the registry file exists, whatever it holds.
pub fn has_registry(data: &DataDir) -> bool {
    registry_path(data).is_file()
}

/// True if a recorded title, perhaps from before names were cleaned, stands for `name`.
fn names(recorded: &Value, name: &str) -> bool {
    recorded.as_str().and_then(dict::clean_name).as_deref() == Some(name)
}

/// The storage id for the bundle at `path`: [`dict::id_of`], except that a bundle without an
/// identifier keeps the shared `dict` entry an earlier import of it made.
pub fn storage_id(data: &DataDir, info: &plist::Dictionary, path: &Path) -> Result<String> {
    if dict::is_unidentified(info) {
        let registry = read_registry(data)?;
        let legacy = registry["items"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|i| i["arg"] == dict::UNIDENTIFIED_ID);
        if let Some(item) = legacy {
            let same = match item["source"].as_str() {
                None => names(&item["title"], &dict::name_of(info)),
                Some(s) => {
                    s == dict::source_of(info, path)? || dict::is_earlier_source(info, path, s)
                }
            };
            if same {
                return Ok(dict::UNIDENTIFIED_ID.to_string());
            }
        }
    }
    Ok(dict::id_of(info, path))
}

/// Check an import's storage id against the registry under its lock, run `publish`, and only
/// then record the entry, so a failed publish leaves no entry. `may_claim` is given the source an
/// entry of the same id records (none for a legacy entry) and whether its title equals `title`,
/// and says whether this source may take it over.
pub fn register_import(
    data: &DataDir,
    title: &str,
    id: &str,
    source: &str,
    may_claim: impl FnOnce(Option<&str>, bool) -> bool,
    publish: impl FnOnce() -> Result<()>,
) -> Result<bool> {
    register(data, title, id, Some(source), may_claim, publish)
}

/// Register fixture data in the legacy registry format.
#[cfg(test)]
pub fn register_dict(data: &DataDir, title: &str, id: &str) -> Result<bool> {
    register(data, title, id, None, |_, _| true, || Ok(()))
}

fn register(
    data: &DataDir,
    title: &str,
    id: &str,
    source: Option<&str>,
    may_claim: impl FnOnce(Option<&str>, bool) -> bool,
    publish: impl FnOnce() -> Result<()>,
) -> Result<bool> {
    if !is_safe_id(id) {
        bail!("'{id}' cannot name a dictionary folder");
    }
    update_registry(data, |items| {
        let existing = items.iter_mut().find(|i| {
            i["arg"]
                .as_str()
                .is_some_and(|arg| arg.eq_ignore_ascii_case(id))
        });
        let Some(item) = existing else {
            publish()?;
            let mut item = json!({"title": title, "arg": id});
            if let Some(source) = source {
                item["source"] = json!(source);
            }
            items.push(item);
            return Ok((true, true));
        };
        let Some(source) = source else {
            return Ok((false, false));
        };
        let same_title = names(&item["title"], title);
        if item["arg"] == id
            && (item["source"] == source || may_claim(item["source"].as_str(), same_title))
        {
            publish()?;
            let changed = item["source"] != source || item["title"] != title;
            item["source"] = json!(source);
            item["title"] = json!(title);
            return Ok((false, changed));
        }
        let from = item["source"]
            .as_str()
            .map_or_else(String::new, |s| format!(" (from {s})"));
        bail!(
            "'{title}' maps to storage id '{id}', already used by {}{from}; nothing was imported",
            item["title"]
        );
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> DataDir {
        let d = std::env::temp_dir().join(format!("bd-store-{tag}-{}", uuid::Uuid::new_v4()));
        DataDir::create(d).unwrap()
    }

    #[test]
    fn an_empty_data_dir_is_rejected() {
        assert!(DataDir::new("").is_err());
        assert!(DataDir::create("").is_err());
    }

    #[test]
    fn sibling_appends_to_the_file_name() {
        assert_eq!(
            sibling(Path::new("/a/b/index.bin"), "tmp"),
            PathBuf::from("/a/b/index.bin.tmp")
        );
    }

    #[test]
    fn no_dictionary_lock_is_one_of_the_workflows_own() {
        let data = DataDir::new("/d").unwrap();
        for id in ["data", "Migrate", "imported", "setup", "cache"] {
            let lock = data.dict_lock(id);
            let own = data.file(&format!("{}.lock", id.to_ascii_lowercase()));
            let name = lock.file_name().unwrap();
            assert_ne!(name.to_ascii_lowercase(), own.file_name().unwrap(), "{id}");
            assert!(is_lock_file(name), "{id}");
        }
        assert_eq!(data.dict_lock("oxford"), data.file("oxford.lock"));
    }

    #[test]
    fn a_held_job_lock_reads_as_running_and_frees_on_drop() {
        let data = tmp("job");
        assert!(!Job::Setup.is_running(&data));
        let held = Job::Setup.acquire(&data).unwrap().unwrap();
        assert!(Job::Setup.is_running(&data));
        assert!(Job::Setup.acquire(&data).unwrap().is_none());
        assert!(!Job::Migrate.is_running(&data), "jobs lock independently");
        drop(held);
        // a process another test thread is forking at this instant holds a copy of the lock until it execs
        let freed = (0..200).any(|_| {
            let free = !Job::Setup.is_running(&data);
            if !free {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            free
        });
        assert!(freed, "the lock is released when its holder drops it");
        std::fs::remove_dir_all(data.path()).unwrap();
    }

    #[test]
    fn registering_twice_lists_the_dictionary_once() {
        let data = tmp("reg");
        assert!(register_dict(&data, "Oxford", "oxford").unwrap());
        assert!(!register_dict(&data, "Oxford", "oxford").unwrap());
        assert_eq!(
            imported_dicts(&data).unwrap(),
            vec![DictRef {
                title: "Oxford".into(),
                id: "oxford".into()
            }]
        );
        std::fs::remove_dir_all(data.path()).unwrap();
    }

    #[test]
    fn a_legacy_entry_is_claimed_on_reimport_whatever_its_title() {
        let data = tmp("legacy-claim");
        std::fs::write(
            registry_path(&data),
            r#"{"items": [{"title": "Oxford X", "arg": "com-foo-x"}]}"#,
        )
        .unwrap();
        let register = |title: &str, claim: bool| {
            register_import(&data, title, "com-foo-x", "src", |_, _| claim, || Ok(()))
        };
        assert!(
            register("Oxford X 2", false).is_err(),
            "ambiguous, new title"
        );
        assert!(register("Oxford X 2", true).is_ok());
        let items = read_registry(&data).unwrap()["items"].clone();
        assert_eq!(items[0]["title"], "Oxford X 2");
        assert_eq!(items[0]["source"], "src");
        std::fs::remove_dir_all(data.path()).unwrap();
    }

    #[test]
    fn a_failed_publish_leaves_no_registry_entry() {
        let data = tmp("publish-fails");
        let err = register_import(&data, "New", "new", "src", |_, _| true, || bail!("disk"));
        assert!(err.is_err());
        assert!(imported_ids(&data).unwrap().is_empty());
        std::fs::remove_dir_all(data.path()).unwrap();
    }

    #[test]
    fn a_read_only_folder_is_unwritable_even_with_its_lock_file() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("bd-store-ro-{}", uuid::Uuid::new_v4()));
        let data = DataDir::create(&dir).unwrap();
        check_writable(&data).unwrap();
        let mode = |m| std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(m)).unwrap();
        mode(0o555);
        // root writes to it all the same, so there is nothing to see as root
        let enforced = std::fs::write(data.file("probe"), "").is_err();
        let checked = check_writable(&data);
        mode(0o755);
        assert!(!enforced || checked.is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn an_id_that_is_a_path_is_never_used_as_one() {
        let data = tmp("unsafe");
        for bad in ["/abs/folder", "a/b", "..", ".", ""] {
            assert!(!is_safe_id(bad), "{bad}");
            assert!(register_dict(&data, "X", bad).is_err(), "{bad}");
        }
        assert!(is_safe_id("com.apple.dictionary.NOAD"));
        std::fs::write(
            registry_path(&data),
            r#"{"items": [{"title": "Abs", "arg": "/tmp/elsewhere"}, {"title": "Up", "arg": ".."}, {"title": "Ok", "arg": "ok"}]}"#,
        )
        .unwrap();
        assert_eq!(imported_ids(&data).unwrap(), ["ok"]);
        std::fs::remove_dir_all(data.path()).unwrap();
    }

    #[test]
    fn concurrent_registrations_all_land() {
        let data = tmp("regrace");
        let hs: Vec<_> = (0..8)
            .map(|n| {
                let data = data.clone();
                std::thread::spawn(move || {
                    register_dict(&data, &format!("D{n}"), &format!("d{n}")).unwrap();
                })
            })
            .collect();
        for h in hs {
            h.join().unwrap();
        }
        assert_eq!(imported_ids(&data).unwrap().len(), 8);
        std::fs::remove_dir_all(data.path()).unwrap();
    }

    #[test]
    fn a_damaged_registry_is_an_error_and_is_never_overwritten() {
        let data = tmp("badreg");
        assert!(
            imported_dicts(&data).unwrap().is_empty(),
            "no file is empty"
        );
        for bad in ["{not json", r#"{"items": "x"}"#] {
            std::fs::write(registry_path(&data), bad).unwrap();
            assert!(imported_dicts(&data).is_err());
            assert!(register_dict(&data, "New", "new").is_err());
            assert_eq!(std::fs::read_to_string(registry_path(&data)).unwrap(), bad);
        }
        std::fs::remove_dir_all(data.path()).unwrap();
    }

    #[test]
    fn a_failed_atomic_write_leaves_the_old_file_and_no_temp() {
        let data = tmp("atomicfail");
        let p = data.file("x.json");
        write_atomic(&p, "old").unwrap();
        let r = write_atomic_with(&p, Durability::Sync, |w| {
            w.write_all(b"half")?;
            bail!("disk full")
        });
        assert!(r.is_err());
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "old");
        assert!(!temp_path(&p).exists());
        std::fs::remove_dir_all(data.path()).unwrap();
    }

    #[test]
    fn a_shared_data_hold_keeps_reset_out_and_frees_on_drop() {
        let data = tmp("datalock");
        let a = share_data(&data).unwrap();
        let b = share_data(&data).unwrap();
        assert!(try_own_data(&data).unwrap().is_none());
        drop((a, b));
        // a process another test thread is forking at this instant holds a copy of the lock until it execs
        let freed = (0..200).any(|_| {
            let free = try_own_data(&data).unwrap().is_some();
            if !free {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            free
        });
        assert!(freed);
        std::fs::remove_dir_all(data.path()).unwrap();
    }

    #[test]
    fn write_atomic_replaces_without_leaving_temp_files() {
        let data = tmp("atomic");
        let p = data.file("x.json");
        write_atomic(&p, "one").unwrap();
        write_atomic(&p, "two").unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "two");
        let left: Vec<_> = std::fs::read_dir(data.path()).unwrap().flatten().collect();
        assert_eq!(left.len(), 1);
        std::fs::remove_dir_all(data.path()).unwrap();
    }
}
