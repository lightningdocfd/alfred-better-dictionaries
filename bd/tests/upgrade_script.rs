//! `upgrade.sh` run from outside the checkout, with stand-ins for `cargo` and the built `bd`.
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

const SCRIPT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../upgrade.sh");

fn stub(path: &Path, script: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, format!("#!/bin/sh\nset -e\nunset CDPATH\n{script}\n")).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn relative_paths_are_found_from_where_the_script_was_run() {
    let root = std::env::temp_dir().join(format!("bd-upgrade-sh-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(root.join("elsewhere/MyWorkflow")).unwrap();
    let root = root.canonicalize().unwrap();
    std::fs::create_dir_all(root.join("elsewhere/data")).unwrap();
    stub(&root.join("bin/cargo"), r#"pwd -P > "$CWD_FILE""#);
    // the second checkout's name ends in a newline, which `$(...)` would drop
    for repo in ["repo", "repo\n", "-dash"] {
        // prints the folders it is given, as it would find them
        stub(
            &root.join(repo).join("bd/target/release/bd"),
            r#"echo "$1"; (cd -P "$2" && pwd -P); (cd -P "$3" && pwd -P); echo "$4"
(cd -P "$alfred_workflow_data" && pwd -P)"#,
        );
        std::fs::copy(SCRIPT, root.join(repo).join("upgrade.sh")).unwrap();
    }
    // from a symlinked folder, `..` in the script's path means what it means to the system,
    // not the parent of the link, where another checkout may be
    std::fs::create_dir_all(root.join("a/b")).unwrap();
    std::os::unix::fs::symlink(root.join("elsewhere/MyWorkflow"), root.join("a/b/link")).unwrap();
    stub(
        &root.join("a/repo/bd/target/release/bd"),
        "echo wrong checkout",
    );
    let path = std::env::var("PATH").unwrap();
    let path = format!("{}:{path}", root.join("bin").display());

    let elsewhere = root.join("elsewhere");
    let absolute = format!("{}/repo/upgrade.sh", root.display());
    for (cwd, script, folder, repo) in [
        ("elsewhere", "../repo/upgrade.sh", "./MyWorkflow", "repo"),
        ("", "repo/upgrade.sh", "elsewhere/MyWorkflow", "repo"),
        ("repo", "upgrade.sh", "../elsewhere/MyWorkflow", "repo"),
        ("a/b/link", "../../repo/upgrade.sh", ".", "repo"),
        (
            "repo\n",
            "./upgrade.sh",
            "../elsewhere/MyWorkflow",
            "repo\n",
        ),
        ("", "repo\n/upgrade.sh", "elsewhere/MyWorkflow", "repo\n"),
        ("", "-dash/upgrade.sh", "elsewhere/MyWorkflow", "-dash"),
        ("elsewhere", absolute.as_str(), "MyWorkflow", "repo"),
    ] {
        // the data folder is relative to the caller too
        let data = match cwd {
            "elsewhere" => "data",
            "" => "elsewhere/data",
            "a/b/link" => "../data",
            _ => "../elsewhere/data",
        };
        let out = Command::new("bash")
            .args(["--", script, folder, "--no-migrate"])
            .current_dir(root.join(cwd))
            .env("PWD", root.join(cwd)) // as a shell sets it, symlinks and all
            .env("PATH", &path)
            // a CDPATH makes `cd` print where it went, and could send it to another folder
            .env("CDPATH", &root)
            .env("CWD_FILE", root.join("cargo.cwd"))
            .env("alfred_workflow_data", data)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            format!(
                "upgrade\n{}\n{}\n--no-migrate\n{}\n",
                root.join(repo).display(),
                elsewhere.join("MyWorkflow").display(),
                elsewhere.join("data").display()
            )
        );
        let built_in = std::fs::read_to_string(root.join("cargo.cwd")).unwrap();
        assert_eq!(
            built_in,
            format!("{}\n", root.join(repo).join("bd").display())
        );
        std::fs::remove_file(root.join("cargo.cwd")).unwrap();
    }
    std::fs::remove_dir_all(&root).unwrap();
}
