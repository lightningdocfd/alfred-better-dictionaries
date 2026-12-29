//! The checks that decide whether a process is a legacy server, apart from the macOS calls in
//! `legacy_server`, so they are tested on every platform.
use std::ffi::{c_int, OsStr};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

/// The pid written in `server.pid`, if it names one process.
pub fn recorded_pid(text: &str) -> Option<c_int> {
    text.trim().parse().ok().filter(|pid| *pid > 0)
}

/// The path a process was started with, and its arguments.
pub type Arguments = (Vec<u8>, Vec<Vec<u8>>);

/// Both of those from a `KERN_PROCARGS2` buffer: argc, the executable path and its NUL padding,
/// then argc NUL-terminated arguments followed by the environment.
pub fn parse(bytes: &[u8]) -> Option<Arguments> {
    let (argc, rest) = bytes.split_at_checked(size_of::<c_int>())?;
    let argc = usize::try_from(c_int::from_ne_bytes(argc.try_into().ok()?)).ok()?;
    if argc == 0 || argc > rest.len() {
        return None;
    }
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

/// True if exactly one `--db-path` argument is an absolute path to one of `databases`.
pub fn uses_database(args: &[Vec<u8>], databases: &[PathBuf]) -> bool {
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

    fn buffer(argc: c_int, rest: &[u8]) -> Vec<u8> {
        [argc.to_ne_bytes().as_slice(), rest].concat()
    }

    fn strings(args: &[&str]) -> Vec<Vec<u8>> {
        args.iter().map(|a| a.as_bytes().to_vec()).collect()
    }

    #[test]
    fn a_recorded_pid_names_one_process() {
        assert_eq!(recorded_pid(" 42\n"), Some(42));
        for text in ["", "0", "-1", "-42", "42x", "4 2", "99999999999"] {
            assert_eq!(recorded_pid(text), None, "{text:?}");
        }
    }

    #[test]
    fn parse_reads_argc_arguments() {
        let cases: &[(c_int, &[u8], &[&str])] = &[
            (2, b"/x/s\0\0\0s\0-a\0E=1\0", &["s", "-a"]),
            (2, b"/x/s\0s\0-a", &["s", "-a"]),
            (2, b"/x/s\0s\0\0E=1\0", &["s", ""]),
            // an empty argv[0] is taken for padding, so the environment moves into argv
            (2, b"/x/s\0\0\0-a\0E=1\0", &["-a", "E=1"]),
            // an argc past the real arguments takes in what follows them
            (3, b"/x/s\0s\0-a\0E=1\0", &["s", "-a", "E=1"]),
            (3, b"/x/s\0s\0-a\0", &["s", "-a", ""]),
        ];
        for (argc, rest, args) in cases {
            let parsed = parse(&buffer(*argc, rest));
            let path = parsed.as_ref().map(|p| p.0.as_slice());
            assert_eq!(path, Some(&b"/x/s"[..]), "{argc} {rest:?}");
            let parsed = parsed.map(|p| p.1);
            assert_eq!(parsed, Some(strings(args)), "{argc} {rest:?}");
        }
    }

    #[test]
    fn parse_refuses_a_malformed_buffer() {
        let cases: &[(c_int, &[u8])] = &[
            (0, b"/x/s\0s\0"),
            (-1, b"/x/s\0s\0"),
            (c_int::MAX, b"/x/s\0s\0"),
            (4, b"/x/s\0s\0-a\0"), // more arguments than strings
            (1, b"/x/s"),          // the path is not terminated
            (1, b"/x/s\0\0\0"),    // nothing after the path
            (1, b""),
        ];
        for (argc, rest) in cases {
            assert_eq!(parse(&buffer(*argc, rest)), None, "{argc} {rest:?}");
        }
        assert_eq!(parse(&[1, 0]), None);
    }

    #[test]
    fn a_database_is_named_by_one_absolute_db_path() {
        // `$` is a folder that is never created, so nothing below it resolves
        let root = std::env::temp_dir().join(format!("bd-procargs-{}", uuid::Uuid::new_v4()));
        let databases = [root.join("db"), root.join("db.new")];
        let root = root.to_str().unwrap();
        let ours: &[&[&str]] = &[
            &["s", "--db-path", "$/db"],
            &["s", "--db-path=$/db"],
            &["s", "-v", "--db-path", "$/db.new", "-v"],
            &["s", "--db-path=$/db/"],
        ];
        let not_ours: &[&[&str]] = &[
            &[],
            &["s"],
            &["s", "--db-path"],
            &["s", "--db-path="],
            &["s", "--db-path", ""],
            &["s", "--db-path", "d/db"],
            &["s", "--db-path", "$/db2"],
            &["s", "--db-path", "$"],
            &["s", "--db-path", "$/db/../db"], // nothing on disk to resolve
            &["s", "--db-paths=$/db"],
            &["--db-path=$/db"], // argv[0] is not a flag
            &["s", "--db-path", "$/db", "--db-path", "$/db"],
            &["s", "--db-path=$/db", "--db-path=$/e"],
            &["s", "--db-path=$/e", "--db-path=$/db"],
            &["s", "--db-path=$/db", "--db-path"],
        ];
        for (cases, expected) in [(ours, true), (not_ours, false)] {
            for args in cases {
                let filled: Vec<_> = args
                    .iter()
                    .map(|a| a.replace('$', root).into_bytes())
                    .collect();
                let found = uses_database(&filled, &databases);
                assert_eq!(found, expected, "{args:?}");
            }
        }
    }

    #[test]
    fn a_relative_db_path_is_refused_even_if_it_resolves_to_a_database() {
        // tests run in the package folder, so "src" resolves from here
        let databases = [Path::new("src").canonicalize().unwrap()];
        assert!(!uses_database(
            &strings(&["s", "--db-path", "src"]),
            &databases
        ));
    }

    #[test]
    fn a_db_path_is_resolved_before_it_is_compared() {
        let root = std::env::temp_dir().join(format!("bd-procargs-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join("db")).unwrap();
        let root = root.canonicalize().unwrap();
        std::os::unix::fs::symlink(&root, root.join("link")).unwrap();
        let databases = [root.join("db")];
        for value in ["db/../db", "link/db"] {
            let args = [
                b"s".to_vec(),
                b"--db-path".to_vec(),
                root.join(value).as_os_str().as_bytes().to_vec(),
            ];
            assert!(uses_database(&args, &databases), "{value}");
        }
        std::fs::remove_dir_all(root).unwrap();
    }
}
