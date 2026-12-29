//! Replacing an installed folder and removing retired files.
use super::*;
use crate::pkg::files::{or_two_renames, remove_entry};

#[test]
fn a_retry_after_a_stop_between_the_renames_keeps_the_installed_ui() {
    let root = std::env::temp_dir().join(format!("bd-repl-{}", uuid::Uuid::new_v4()));
    let to = root.join("lookup.alfredui");
    let old = root.join("lookup.alfredui.old");
    std::fs::create_dir_all(&old).unwrap();
    std::fs::write(old.join("bin"), "installed").unwrap();
    // A failed retry leaves the recovered UI in place.
    assert!(replace_dir(&root.join("missing.alfredui"), &to).is_err());
    assert_eq!(
        std::fs::read_to_string(to.join("bin")).unwrap(),
        "installed"
    );
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn a_folder_is_installed_where_there_was_none() {
    let t = Tmp::new();
    let from = t.0.join("new.alfredui");
    let to = t.0.join("lookup.alfredui");
    std::fs::create_dir(&from).unwrap();
    std::fs::write(from.join("ui.sh"), "new").unwrap();
    replace_dir(&from, &to).unwrap();
    assert_eq!(std::fs::read_to_string(to.join("ui.sh")).unwrap(), "new");
}

#[test]
fn a_copy_left_over_from_an_earlier_upgrade_does_not_replace_the_installed_one() {
    let t = Tmp::new();
    let from = t.0.join("new.alfredui");
    let to = t.0.join("lookup.alfredui");
    let old = t.0.join("lookup.alfredui.old");
    for (dir, text) in [(&from, "new"), (&to, "installed"), (&old, "stale")] {
        std::fs::create_dir(dir).unwrap();
        std::fs::write(dir.join("ui.sh"), text).unwrap();
    }
    replace_dir(&from, &to).unwrap();
    assert_eq!(std::fs::read_to_string(to.join("ui.sh")).unwrap(), "new");
    assert!(!old.exists());
}

#[test]
fn only_a_missing_file_counts_as_already_removed() {
    let t = Tmp::new();
    let file = t.0.join("file");
    remove_entry(&file).unwrap();
    std::fs::write(&file, "").unwrap();
    assert!(remove_entry(&file.join("inside")).is_err());
    remove_entry(&file).unwrap();
    assert!(!file.exists());
}

/// Stands in for a `renamex_np` failure, which no Linux file system can produce.
fn swap_fails_with(errno: i32) -> (Tmp, std::io::Result<()>) {
    let t = Tmp::new();
    let (new, to) = (t.0.join("ui.new"), t.0.join("ui"));
    for (dir, text) in [(&new, "new"), (&to, "installed")] {
        std::fs::create_dir(dir).unwrap();
        std::fs::write(dir.join("ui.sh"), text).unwrap();
    }
    let swapped = Err(std::io::Error::from_raw_os_error(errno));
    let result = or_two_renames(swapped, &new, &to, &t.0.join("ui.old"));
    (t, result)
}

#[test]
fn a_volume_that_cannot_swap_folders_still_gets_the_new_one() {
    for errno in [libc::ENOTSUP, libc::EOPNOTSUPP, libc::EINVAL] {
        let (t, result) = swap_fails_with(errno);
        result.unwrap();
        let installed = std::fs::read_to_string(t.0.join("ui/ui.sh")).unwrap();
        assert_eq!(installed, "new");
        assert!(!t.0.join("ui.new").exists() && !t.0.join("ui.old").exists());
    }
}

#[test]
fn any_other_swap_failure_is_reported_and_keeps_the_installed_folder() {
    let (t, result) = swap_fails_with(libc::EACCES);
    assert_eq!(result.unwrap_err().raw_os_error(), Some(libc::EACCES));
    let installed = std::fs::read_to_string(t.0.join("ui/ui.sh")).unwrap();
    assert_eq!(installed, "installed");
}
