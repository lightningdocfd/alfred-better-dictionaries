//! Identify and stop Meilisearch processes left by this installed workflow.
use crate::store::DataDir;
use libc::{c_int, CTL_KERN, KERN_ARGMAX, KERN_PROCARGS2, PROC_PIDPATHINFO_MAXSIZE, SIGTERM};
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

const SERVER: &str = "alfred-dict-server";
/// Terminate verified processes for this workflow, including legacy launches without a pid file.
pub fn stop(data: &DataDir, wf_dir: &Path) {
    let (Ok(wf), Ok(db_dir)) = (wf_dir.canonicalize(), data.path().canonicalize()) else {
        return;
    };
    let executable = wf.join(SERVER);
    let pidfile = data.file("server.pid");
    if !executable.is_file() && !pidfile.is_file() {
        return;
    }
    let recorded = std::fs::read_to_string(pidfile)
        .ok()
        .and_then(|s| s.trim().parse::<c_int>().ok());
    let databases = [db_dir.join("db"), db_dir.join("db.new")];
    for pid in recorded
        .into_iter()
        .chain(list_pids().into_iter().filter(|p| Some(*p) != recorded))
    {
        // only a recorded pid may be known by the path it was started from
        let folder = (recorded == Some(pid)).then_some(wf.as_path());
        if is_ours(pid, &executable, folder, &databases) {
            // SAFETY: A positive PID targets one process.
            unsafe { libc::kill(pid, SIGTERM) };
        }
    }
}

/// True if `pid` serves one of `databases` and its executable is `executable` now, or, given
/// `folder`, was started as the server in it: a moved or deleted binary no longer has its old path.
fn is_ours(pid: c_int, executable: &Path, folder: Option<&Path>, databases: &[PathBuf]) -> bool {
    let here = || executable_path(pid).as_deref() == Some(executable);
    let at_path = pid > 0 && here();
    if pid <= 0 || (!at_path && folder.is_none()) {
        return false;
    }
    verified(|| arguments(pid), || at_path && here(), folder, databases)
}

/// Judge what `read` reports for a process, then look at the process again, by `read` or `here`:
/// the checks take time, in which its pid may have passed to another one.
fn verified(
    mut read: impl FnMut() -> Option<Arguments>,
    here: impl FnOnce() -> bool,
    folder: Option<&Path>,
    databases: &[PathBuf],
) -> bool {
    let Some(seen) = read() else {
        return false;
    };
    uses_database(&seen.1, databases)
        && (folder.is_some_and(|folder| started_in(&seen.0, folder))
            && read().as_ref() == Some(&seen)
            || here())
}

/// True if `launched` is an absolute path, through any links, to the server in `folder`, which
/// is canonical. A relative path never counts, since it does not say which folder it was in.
fn started_in(launched: &[u8], folder: &Path) -> bool {
    let path = Path::new(OsStr::from_bytes(launched));
    path.is_absolute()
        && path.file_name().is_some_and(|name| name == SERVER)
        && path
            .parent()
            .is_some_and(|parent| parent.canonicalize().is_ok_and(|p| p == folder))
}

/// True if `pid` runs a program called `name`, by its file now or by the name it was started
/// with, which outlives the file being moved or deleted.
pub fn is_program(pid: c_int, name: &str) -> bool {
    executable_path(pid).is_some_and(|p| p.file_name().is_some_and(|n| n == name))
        || process_name(pid).is_some_and(|n| n == name.as_bytes())
}

/// The name the kernel recorded for a PID when its program started.
fn process_name(pid: c_int) -> Option<Vec<u8>> {
    let mut name = [0u8; 64];
    // SAFETY: The buffer is writable for exactly name.len() bytes.
    let n = unsafe { libc::proc_name(pid, name.as_mut_ptr().cast(), name.len() as u32) };
    let name = name.get(..usize::try_from(n).ok()?)?;
    (!name.is_empty()).then(|| name.to_vec())
}

fn list_pids() -> Vec<c_int> {
    // SAFETY: A null buffer with size zero asks for the current process count.
    let count = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
    if count <= 0 {
        return vec![];
    }
    let mut pids = vec![0; count as usize + 64];
    let Ok(size) = c_int::try_from(std::mem::size_of_val(pids.as_slice())) else {
        return vec![];
    };
    // SAFETY: The buffer is writable for exactly size bytes.
    let filled = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), size) };
    pids.truncate(filled.max(0) as usize);
    pids
}

/// The running executable path reported by macOS for a PID.
pub fn executable_path(pid: c_int) -> Option<PathBuf> {
    let mut path = [0u8; PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: The buffer is writable for exactly path.len() bytes.
    let n = unsafe { libc::proc_pidpath(pid, path.as_mut_ptr().cast(), path.len() as u32) };
    let path = path.get(..usize::try_from(n).ok()?)?;
    (!path.is_empty())
        .then(|| PathBuf::from(OsStr::from_bytes(path.strip_suffix(&[0]).unwrap_or(path))))
}

fn read_sysctl(mut mib: impl AsMut<[c_int]>, bytes: &mut [u8]) -> Option<usize> {
    let mib = mib.as_mut();
    let mut size = bytes.len();
    // SAFETY: Both buffers have the supplied lengths and newp is null for a read.
    let err = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            mib.len() as u32,
            bytes.as_mut_ptr().cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    (err == 0 && size <= bytes.len()).then_some(size)
}

/// The path a program was started from, as given then, and its arguments.
type Arguments = (Vec<u8>, Vec<Vec<u8>>);

fn arguments(pid: c_int) -> Option<Arguments> {
    let mut limit = [0; size_of::<c_int>()];
    read_sysctl([CTL_KERN, KERN_ARGMAX], &mut limit)?;
    let mut bytes = vec![0; usize::try_from(c_int::from_ne_bytes(limit)).ok()?];
    let len = read_sysctl([CTL_KERN, KERN_PROCARGS2, pid], &mut bytes)?;
    let (argc, rest) = bytes.get(..len)?.split_at_checked(size_of::<c_int>())?;
    let argc = usize::try_from(c_int::from_ne_bytes(argc.try_into().ok()?)).ok()?;
    if argc == 0 || argc > rest.len() {
        return None;
    }
    // The executable path and its NUL padding precede argc NUL-terminated arguments.
    let end = rest.iter().position(|b| *b == 0)?;
    let argv = &rest[end + 1..];
    let start = argv.iter().position(|b| *b != 0)?;
    let args: Vec<_> = argv[start..]
        .split(|b| *b == 0)
        .take(argc)
        .map(<[u8]>::to_vec)
        .collect();
    (args.len() == argc).then(|| (rest[..end].to_vec(), args))
}

fn uses_database(args: &[Vec<u8>], databases: &[PathBuf]) -> bool {
    let mut values = args
        .iter()
        .enumerate()
        .skip(1)
        .filter_map(|(at, arg)| match arg.as_slice() {
            b"--db-path" => Some(args.get(at + 1).map(Vec::as_slice)),
            arg => arg.strip_prefix(b"--db-path=").map(Some),
        });
    let Some(Some(value)) = values.next() else {
        return false;
    };
    if values.next().is_some() {
        return false;
    }
    let path = Path::new(OsStr::from_bytes(value));
    path.is_absolute()
        && (databases.iter().any(|db| db == path)
            || path.canonicalize().is_ok_and(|p| databases.contains(&p)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::BufRead;
    use std::os::unix::ffi::OsStringExt;

    struct Child(std::process::Child);

    impl Drop for Child {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    #[test]
    #[ignore = "helper process for legacy server verification"]
    fn fake_server() {
        std::thread::sleep(std::time::Duration::from_secs(60));
    }

    /// Start this test binary as `executable`, a fake server on `database`, its output piped.
    fn serve(executable: &Path, database: &Path) -> Child {
        std::fs::copy(std::env::current_exe().unwrap(), executable).unwrap();
        // The test harness accepts its helper arguments before the database flag via --.
        Child(
            std::process::Command::new(executable)
                .args([
                    "--ignored",
                    "--exact",
                    "legacy_server::tests::fake_server",
                    "--",
                    "--db-path",
                ])
                .arg(database)
                .stdout(std::process::Stdio::piped())
                .spawn()
                .unwrap(),
        )
    }

    /// Start a fake server and wait for its first line. macOS now and then holds a freshly copied
    /// program in the loader and never lets it run, so a silent one is killed and started again.
    fn serve_running(executable: &Path, database: &Path) -> Child {
        for attempt in 1..=3 {
            let mut child = serve(executable, database);
            let output = child.0.stdout.take().unwrap();
            let (sender, receiver) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let mut output = std::io::BufReader::new(output);
                let read = output.read_line(&mut String::new());
                if read.is_ok_and(|bytes| bytes > 0) {
                    let _ = sender.send(output.into_inner());
                }
            });
            if let Ok(output) = receiver.recv_timeout(std::time::Duration::from_secs(10)) {
                // kept open, or the server's later output would fail
                child.0.stdout = Some(output);
                return child;
            }
            eprintln!("fake server did not run, attempt {attempt}");
        }
        panic!("the fake server never ran");
    }

    fn exits(child: &mut Child) -> bool {
        (0..100).any(|_| {
            if child.0.try_wait().unwrap().is_some() {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
            false
        })
    }

    #[test]
    fn a_recorded_server_is_stopped_after_its_binary_is_moved_or_deleted() {
        let root = std::env::temp_dir().join(format!("bd-moved-server-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let root = root.canonicalize().unwrap();
        let data = DataDir::create(root.join("data")).unwrap();
        let executable = root.join(SERVER);
        let link = root.join("link");
        std::os::unix::fs::symlink(&root, &link).unwrap();
        let moves = [Some(root.join("old server")), None];
        let launches = [executable.clone(), link.join(SERVER)];
        for (launch, moved) in launches
            .iter()
            .flat_map(|launch| moves.iter().map(move |moved| (launch, moved)))
        {
            // macOS kills a program that is moved or deleted while it is still starting
            let mut child = serve_running(launch, &data.file("db"));
            match moved {
                Some(to) => std::fs::rename(&executable, to).unwrap(),
                None => std::fs::remove_file(&executable).unwrap(),
            }
            let pid = child.0.id();
            // without the pid record, the path it was started from is not enough
            std::fs::write(data.file("server.pid"), "0").unwrap();
            stop(&data, &root);
            assert!(
                !exits(&mut child),
                "unrecorded, {launch:?} moved to {moved:?}"
            );
            std::fs::write(data.file("server.pid"), pid.to_string()).unwrap();
            stop(&data, &root);
            assert!(exits(&mut child), "recorded, {launch:?} moved to {moved:?}");
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_relative_start_path_does_not_identify_a_server() {
        let root =
            std::env::temp_dir().join(format!("bd-relative-server-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let root = root.canonicalize().unwrap();
        let relative = Path::new(".").join(SERVER);
        let database = root.join("db");
        std::fs::copy(std::env::current_exe().unwrap(), root.join(SERVER)).unwrap();
        let child = Child(
            std::process::Command::new(&relative)
                .current_dir(&root)
                .args(["--ignored", "--exact", "legacy_server::tests::fake_server"])
                .args(["--", "--db-path"])
                .arg(&database)
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap(),
        );
        let pid = child.0.id() as c_int;
        let launched = arguments(pid).unwrap().0;
        assert_eq!(launched, relative.as_os_str().as_bytes());
        // the path would name the server in our own folder, were it resolved from here
        let here = std::env::current_dir().unwrap().canonicalize().unwrap();
        let elsewhere = root.join("elsewhere");
        let databases = std::slice::from_ref(&database);
        assert!(!is_ours(pid, &elsewhere, Some(&here), databases));
        drop(child);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_start_path_must_name_the_server_in_the_folder() {
        let root = std::env::temp_dir().join(format!("bd-start-path-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join("other")).unwrap();
        let root = root.canonicalize().unwrap();
        let link = root.join("other").join("link");
        std::os::unix::fs::symlink(&root, &link).unwrap();
        let started = |path: PathBuf| started_in(path.as_os_str().as_bytes(), &root);
        assert!(started(link.join(SERVER)));
        assert!(!started(link.join("another program")));
        assert!(!started(root.join("other").join(SERVER)));
        assert!(!started(root.join("missing").join(SERVER)));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_process_that_changed_while_it_was_checked_is_not_identified() {
        let folder = std::env::temp_dir().canonicalize().unwrap();
        let database = folder.join("db");
        let server = |database: &Path| {
            let args = [b"server".as_slice(), b"--db-path"]
                .into_iter()
                .chain([database.as_os_str().as_bytes()])
                .map(<[u8]>::to_vec)
                .collect::<Vec<_>>();
            Some((folder.join(SERVER).into_os_string().into_vec(), args))
        };
        let judge = |second: Option<Arguments>| {
            let mut reads = [server(&database), second].into_iter();
            let databases = std::slice::from_ref(&database);
            verified(|| reads.next().unwrap(), || false, Some(&folder), databases)
        };
        assert!(judge(server(&database)));
        assert!(!judge(server(&folder.join("another"))));
        assert!(!judge(None));
    }

    #[test]
    fn legacy_server_verifies_both_executable_and_database() {
        let root = std::env::temp_dir().join(format!("bd-legacy-server-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let root = root.canonicalize().unwrap();
        let other = root.join("different installation");
        std::fs::create_dir_all(&other).unwrap();
        let executable = root.join(SERVER);
        let other_executable = other.join(SERVER);
        let data = DataDir::create(root.join("data with spaces")).unwrap();
        let wrong_data = DataDir::create(other.join("data")).unwrap();
        let database = data.file("db");
        for path in [&executable, &other_executable] {
            std::fs::copy(std::env::current_exe().unwrap(), path).unwrap();
        }
        // The test harness accepts its helper arguments before the database flag via --.
        let mut child = Child(
            std::process::Command::new(&executable)
                .args([
                    "--ignored",
                    "--exact",
                    "legacy_server::tests::fake_server",
                    "--",
                    "--db-path",
                ])
                .arg(&database)
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap(),
        );
        let pid = child.0.id() as c_int;
        assert!(!is_ours(
            pid,
            &other_executable,
            Some(&other),
            std::slice::from_ref(&database)
        ));
        assert!(!is_ours(pid, &executable, Some(&root), &[other.join("db")]));
        assert!(
            is_ours(pid, &executable, None, std::slice::from_ref(&database)),
            "path {:?}, arguments {:?}",
            executable_path(pid),
            arguments(pid)
        );
        std::fs::write(wrong_data.file("server.pid"), pid.to_string()).unwrap();
        stop(&data, &other);
        stop(&wrong_data, &root);
        assert!(child.0.try_wait().unwrap().is_none());
        stop(&data, &root);
        assert!(
            (0..100).any(|_| {
                if child.0.try_wait().unwrap().is_some() {
                    return true;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
                false
            }),
            "the verified server should receive SIGTERM"
        );
        drop(child);
        std::fs::remove_dir_all(root).unwrap();
    }
}
