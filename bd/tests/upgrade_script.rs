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
fn a_relative_workflow_folder_is_found_from_where_the_script_was_run() {
    let root = std::env::temp_dir().join(format!("bd-upgrade-sh-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(root.join("elsewhere/MyWorkflow")).unwrap();
    let root = root.canonicalize().unwrap();
    stub(&root.join("bin/cargo"), "pwd -P > ../../cargo.cwd");
    // prints the folders it is given, as it would find them
    stub(
        &root.join("repo/bd/target/release/bd"),
        r#"echo "$1"; (cd "$2" && pwd -P); (cd "$3" && pwd -P); echo "$4""#,
    );
    std::fs::copy(SCRIPT, root.join("repo/upgrade.sh")).unwrap();
    let path = std::env::var("PATH").unwrap();
    let path = format!("{}:{path}", root.join("bin").display());

    // a CDPATH makes `cd` print where it went, which must not end up in the checkout's path
    for (cwd, script, folder) in [
        ("elsewhere", "../repo/upgrade.sh", "./MyWorkflow"),
        ("", "repo/upgrade.sh", "elsewhere/MyWorkflow"),
    ] {
        let out = Command::new("bash")
            .args([script, folder, "--no-migrate"])
            .current_dir(root.join(cwd))
            .env("PATH", &path)
            .env("CDPATH", &root)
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
                "upgrade\n{}\n{}\n--no-migrate\n",
                root.join("repo").display(),
                root.join("elsewhere/MyWorkflow").display()
            )
        );
        let built_in = std::fs::read_to_string(root.join("cargo.cwd")).unwrap();
        assert_eq!(built_in.trim(), root.join("repo/bd").to_str().unwrap());
        std::fs::remove_file(root.join("cargo.cwd")).unwrap();
    }
    std::fs::remove_dir_all(&root).unwrap();
}
