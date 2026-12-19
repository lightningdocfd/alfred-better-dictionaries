//! The workflow data folder: typed paths, file locks, atomic writes and the registry of
//! imported dictionaries (`imported.json`).
use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::fs::{File, OpenOptions, TryLockError};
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

    /// Lock file serialising writers of one dictionary.
    pub fn dict_lock(&self, id: &str) -> PathBuf {
        self.0.join(format!("{id}.lock"))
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

/// Write `bytes` to `path` through a temp file and a rename, so readers never see half a file.
pub fn write_atomic(path: &Path, bytes: impl AsRef<[u8]>) -> Result<()> {
    let tmp = sibling(path, &format!("{}.tmp", std::process::id()));
    std::fs::write(&tmp, bytes).with_context(|| format!("writing {}", tmp.display()))?;
    std::fs::rename(&tmp, path).with_context(|| format!("replacing {}", path.display()))
}

/// Open `path` (creating it) and take an exclusive lock, released when the file drops.
pub fn lock_exclusive(path: &Path) -> Result<File> {
    let f = open_lock_file(path)?;
    f.lock()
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

const PROBE_GRACE_TRIES: u32 = 20;
const PROBE_GRACE_STEP: std::time::Duration = std::time::Duration::from_millis(5);

/// Fail with the underlying error if the data folder cannot hold lock files.
pub fn check_writable(data: &DataDir) -> Result<()> {
    open_lock_file(&Job::Setup.lock_path(data)).map(drop)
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

/// One imported dictionary as listed in `imported.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DictRef {
    pub title: String,
    pub id: String,
}

fn registry_path(data: &DataDir) -> PathBuf {
    data.file("imported.json")
}

fn read_registry(data: &DataDir) -> Value {
    std::fs::read_to_string(registry_path(data))
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .filter(|v| v["items"].is_array())
        .unwrap_or_else(|| json!({"items": []}))
}

/// The imported dictionaries, in import order.
pub fn imported_dicts(data: &DataDir) -> Vec<DictRef> {
    read_registry(data)["items"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|i| {
                    Some(DictRef {
                        title: i["title"].as_str()?.to_string(),
                        id: i["arg"].as_str()?.to_string(),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Ids of the imported dictionaries.
pub fn imported_ids(data: &DataDir) -> Vec<String> {
    imported_dicts(data).into_iter().map(|d| d.id).collect()
}

/// Run `edit` on the registry under its lock; it returns true when it changed the list,
/// which is then written back atomically.
pub fn update_registry<T>(
    data: &DataDir,
    edit: impl FnOnce(&mut Vec<Value>) -> Result<(T, bool)>,
) -> Result<T> {
    let _lock = lock_exclusive(&data.file("imported.lock"))?;
    let mut registry = read_registry(data);
    let Some(items) = registry["items"].as_array_mut() else {
        bail!("imported.json has no items list");
    };
    let (out, changed) = edit(items)?;
    if changed {
        write_atomic(
            &registry_path(data),
            serde_json::to_string_pretty(&registry)?,
        )?;
    }
    Ok(out)
}

/// Add a dictionary to the registry; false if its id was already listed.
pub fn register_dict(data: &DataDir, title: &str, id: &str) -> Result<bool> {
    update_registry(data, |items| {
        if items.iter().any(|i| i["arg"] == id) {
            return Ok((false, false));
        }
        items.push(json!({"title": title, "arg": id}));
        Ok((true, true))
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
            imported_dicts(&data),
            vec![DictRef {
                title: "Oxford".into(),
                id: "oxford".into()
            }]
        );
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
        assert_eq!(imported_ids(&data).len(), 8);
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
