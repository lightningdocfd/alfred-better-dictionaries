//! Finding and describing the dictionaries installed on this Mac.
use anyhow::{Context, Result};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// Apple's own English dictionaries and thesauri (US and UK), imported automatically.
const BUILTIN_SUFFIXES: [&str; 4] = ["NOAD", "OAWT", "ODE", "OTE"];

/// Thesauri among the built-in set, by id suffix.
const THESAURUS_SUFFIXES: [&str; 2] = ["OAWT", "OTE"];

/// Safe-for-filenames id of a dictionary, from its bundle identifier.
pub fn id_of(info: &plist::Dictionary) -> String {
    let id = info
        .get("CFBundleIdentifier")
        .and_then(|v| v.as_string())
        .unwrap_or("dict");
    id.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect()
}

/// Display name of a dictionary.
pub fn name_of(info: &plist::Dictionary) -> String {
    ["CFBundleDisplayName", "CFBundleName", "CFBundleIdentifier"]
        .iter()
        .find_map(|k| info.get(k).and_then(|v| v.as_string()))
        .unwrap_or("Dictionary")
        .to_string()
}

/// The `Info.plist` of the `.dictionary` bundle at `dict_path`.
pub fn read_info(dict_path: &Path) -> Result<plist::Dictionary> {
    plist::Value::from_file(dict_path.join("Contents/Info.plist"))?
        .into_dictionary()
        .context("Info.plist is not a dictionary")
}

/// The bundle's `Body.data`, if it has one.
pub fn body_path(dict_path: &Path) -> Option<PathBuf> {
    ["Contents/Resources/Body.data", "Contents/Body.data"]
        .into_iter()
        .map(|rel| dict_path.join(rel))
        .find(|p| p.exists())
}

/// Every `.dictionary` bundle with a body under the macOS dictionary folders.
pub fn all_paths() -> Vec<PathBuf> {
    let home = std::env::var("HOME").unwrap_or_default();
    let roots = [
        PathBuf::from("/System/Library/AssetsV2"),
        PathBuf::from("/Library/Dictionaries"),
        Path::new(&home).join("Library/Dictionaries"),
    ];
    let mut out = vec![];
    for root in roots {
        let mut it = walkdir::WalkDir::new(&root).sort_by_file_name().into_iter();
        while let Some(entry) = it.next() {
            let Ok(e) = entry else { continue };
            if e.file_type().is_dir() && e.file_name().to_string_lossy().ends_with(".dictionary") {
                it.skip_current_dir();
                if body_path(e.path()).is_some() {
                    out.push(e.path().to_path_buf());
                }
            }
        }
    }
    out
}

/// True for Apple's own dictionaries and thesauri.
pub fn is_builtin(id: &str) -> bool {
    BUILTIN_SUFFIXES
        .iter()
        .any(|s| id.strip_prefix("com-apple-dictionary-") == Some(s))
}

/// True for the thesauri among the built-in set (searched after the dictionaries).
pub fn is_thesaurus(id: &str) -> bool {
    THESAURUS_SUFFIXES
        .iter()
        .any(|s| id.ends_with(&format!("-{s}")))
}

/// Paths of the built-in dictionaries found on this Mac, one per dictionary, with their ids.
pub fn builtin_paths() -> Vec<(PathBuf, String)> {
    let mut seen = HashSet::new();
    all_paths()
        .into_iter()
        .filter_map(|p| {
            let id = id_of(&read_info(&p).ok()?);
            (is_builtin(&id) && seen.insert(id.clone())).then_some((p, id))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_apples_own_dictionaries_are_builtin() {
        assert!(is_builtin("com-apple-dictionary-NOAD"));
        assert!(is_builtin("com-apple-dictionary-OAWT"));
        assert!(!is_builtin("com-apple-dictionary-Wikipedia"));
        assert!(!is_builtin("com-apple-dictionary-NOAD-extra"));
    }

    #[test]
    fn thesauri_are_told_from_dictionaries() {
        assert!(is_thesaurus("com-apple-dictionary-OAWT"));
        assert!(is_thesaurus("com-apple-dictionary-OTE"));
        assert!(!is_thesaurus("com-apple-dictionary-NOAD"));
    }

    #[test]
    fn ids_keep_only_filename_safe_characters() {
        let mut d = plist::Dictionary::new();
        d.insert(
            "CFBundleIdentifier".into(),
            plist::Value::String("com.apple/dictionary NOAD".into()),
        );
        assert_eq!(id_of(&d), "com-apple-dictionary-NOAD");
        assert_eq!(id_of(&plist::Dictionary::new()), "dict");
    }

    #[test]
    fn names_fall_back_through_the_bundle_keys() {
        let mut d = plist::Dictionary::new();
        assert_eq!(name_of(&d), "Dictionary");
        d.insert("CFBundleName".into(), plist::Value::String("Short".into()));
        assert_eq!(name_of(&d), "Short");
        d.insert(
            "CFBundleDisplayName".into(),
            plist::Value::String("Long".into()),
        );
        assert_eq!(name_of(&d), "Long");
    }
}
