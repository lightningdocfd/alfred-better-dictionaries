//! Finding the workflow folder Alfred has installed.
use super::{BUNDLE_ID, PLIST};
use plist::Value;
use std::path::{Path, PathBuf};

/// The most discovery reads of one workflow's plist; ours is a small fraction of this.
const PLIST_MAX_BYTES: u64 = 16 << 20;

/// Alfred preference folders to search, synced location first.
pub(super) fn pref_roots(home: &Path, synced: Option<&str>) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(s) = synced.map(str::trim).filter(|s| !s.is_empty()) {
        // only a leading `~` means the home folder; one inside a name is part of it
        let s = match s.strip_prefix('~') {
            Some(rest) if rest.is_empty() || rest.starts_with('/') => {
                format!("{}{rest}", home.to_string_lossy())
            }
            _ => s.to_string(),
        };
        roots.push(Path::new(s.trim_end_matches('/')).join("Alfred.alfredpreferences"));
    }
    roots.push(home.join("Library/Application Support/Alfred/Alfred.alfredpreferences"));
    roots
}

/// Alfred 5/6 keep the sync folder in the Alfred-Preferences domain (older builds used Alfred's).
fn synced_folder() -> Option<String> {
    [
        "com.runningwithcrayons.Alfred-Preferences",
        "com.runningwithcrayons.Alfred",
    ]
    .iter()
    .find_map(|d| {
        let o = std::process::Command::new("/usr/bin/defaults")
            .args(["read", d, "syncfolder"])
            .output()
            .ok()?;
        let s = String::from_utf8_lossy(&o.stdout).trim().to_string();
        (o.status.success() && !s.is_empty()).then_some(s)
    })
}

/// The installed Better Dictionaries workflow folder, if Alfred has one.
pub(super) fn find_installed() -> Option<PathBuf> {
    let home = PathBuf::from(std::env::var_os("HOME")?);
    find_in(&pref_roots(&home, synced_folder().as_deref()))
}

fn find_in(roots: &[PathBuf]) -> Option<PathBuf> {
    for r in roots {
        for e in std::fs::read_dir(r.join("workflows"))
            .into_iter()
            .flatten()
            .flatten()
        {
            let plist = e.path().join(PLIST);
            // any workflow's plist is read here, whole: skip one too large to be ours
            if !std::fs::metadata(&plist).is_ok_and(|m| m.is_file() && m.len() <= PLIST_MAX_BYTES) {
                continue;
            }
            if let Ok(Value::Dictionary(d)) = crate::graph::read_plist(&plist) {
                if d.get("bundleid").and_then(|b| b.as_string()) == Some(BUNDLE_ID) {
                    return Some(e.path());
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_oversized_plist_is_not_read() {
        let root = std::env::temp_dir().join(format!("bd-find-{}", std::process::id()));
        let wf = root.join("workflows/a");
        std::fs::create_dir_all(&wf).unwrap();
        let plist = format!(
            "<plist version=\"1.0\"><dict><key>bundleid</key><string>{BUNDLE_ID}</string></dict></plist>"
        );
        std::fs::write(wf.join(PLIST), &plist).unwrap();
        let found = find_in(std::slice::from_ref(&root));
        let padding = " ".repeat(17 << 20);
        std::fs::write(wf.join(PLIST), format!("{plist}<!--{padding}-->")).unwrap();
        let oversized = find_in(std::slice::from_ref(&root));
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(found, Some(wf));
        assert_eq!(oversized, None);
    }
}
