//! Finding and describing the dictionaries installed on this Mac.
use anyhow::{anyhow, bail, Context, Result};
use serde::de::{DeserializeSeed, Deserializer, MapAccess, SeqAccess, Visitor};
use std::collections::HashSet;
use std::io::Read;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

/// Apple's own English dictionaries and thesauri (US and UK), imported automatically.
const BUILTIN_SUFFIXES: [&str; 4] = ["NOAD", "OAWT", "ODE", "OTE"];

/// Thesauri among the built-in set, by id suffix.
const THESAURUS_SUFFIXES: [&str; 2] = ["OAWT", "OTE"];

/// Names in the data folder that belong to the workflow (its `cache` folder, the `<name>.lock`
/// files of its global locks, and the old `db` folder migration deletes), so no dictionary id may
/// take them.
const RESERVED_IDS: [&str; 6] = ["cache", "data", "db", "imported", "migrate", "setup"];

/// True for a name in [`RESERVED_IDS`], in any case since the volume may ignore it.
pub fn is_reserved(id: &str) -> bool {
    RESERVED_IDS.contains(&id.to_ascii_lowercase().as_str())
}

/// The bundle identifier, if it has a non-empty one.
fn identifier(info: &plist::Dictionary) -> Option<&str> {
    info.get("CFBundleIdentifier")
        .and_then(plist::Value::as_string)
        .filter(|s| !s.is_empty())
}

/// `s` with every character that is unsafe in a file name replaced by `-`.
fn filename_safe(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect()
}

/// The bundle folder's own name (`Book.dictionary`).
fn bundle_name(path: &Path) -> Result<String> {
    let name = match path.file_name() {
        Some(name) => name.to_os_string(),
        None => path
            .canonicalize()?
            .file_name()
            .context("dictionary path has no name")?
            .to_os_string(),
    };
    name.into_string()
        .ok()
        .context("dictionary path is not UTF-8")
}

/// The id all bundles without an identifier once shared.
pub const UNIDENTIFIED_ID: &str = "dict";

/// Longest part of a bundle's folder name kept in the id of a bundle without an identifier.
const ID_STEM_MAX: usize = 40;

/// Safe-for-filenames id of the bundle at `path`: from its identifier (never one of the workflow's
/// own names, which get a `dict-` prefix), or else from its folder name plus a hash of it.
pub fn id_of(info: &plist::Dictionary, path: &Path) -> String {
    let Some(identifier) = identifier(info) else {
        let name = bundle_name(path).unwrap_or_default();
        let stem: String = filename_safe(name.strip_suffix(".dictionary").unwrap_or(&name))
            .chars()
            .take(ID_STEM_MAX)
            .collect();
        // FNV-1a, stable across builds
        let hash = name.bytes().fold(0x811c_9dc5_u32, |h, b| {
            (h ^ u32::from(b)).wrapping_mul(0x0100_0193)
        });
        return format!("{UNIDENTIFIED_ID}-{stem}-{hash:08x}");
    };
    let id = filename_safe(identifier);
    if is_reserved(&id) {
        format!("dict-{id}")
    } else {
        id
    }
}

/// Folders only macOS or an administrator installs into.
const TRUSTED_ROOTS: [&str; 4] = [
    "/System/Library",
    "/Library/Dictionaries",
    "/System/Volumes/Data/System/Library",
    "/System/Volumes/Data/Library/Dictionaries",
];

/// True if `path` lies in one of `roots`, either as written or once links are resolved.
fn is_within(path: &Path, roots: &[&str]) -> bool {
    let inside = |p: &Path| {
        p.components().all(|c| c != std::path::Component::ParentDir)
            && roots.iter().any(|root| p.starts_with(root))
    };
    inside(path) || path.canonicalize().is_ok_and(|p| inside(&p))
}

/// True if the bundle uses the identifier of one of Apple's built-in books (in any case, since the
/// volume may ignore it) but was not installed where macOS installs them.
pub fn is_impostor(info: &plist::Dictionary, path: &Path) -> bool {
    claims_builtin(info) && !is_within(path, &TRUSTED_ROOTS)
}

fn claims_builtin(info: &plist::Dictionary) -> bool {
    identifier(info).is_some_and(|i| {
        let id = filename_safe(i).to_ascii_lowercase();
        BUILTIN_SUFFIXES
            .iter()
            .any(|s| id == format!("{APPLE_PREFIX}{s}").to_ascii_lowercase())
    })
}

/// What identifies the bundle's source in the registry: its identifier and folder name; the
/// identifier alone for Apple's own, whose folders move with macOS updates; or the canonical path
/// for a bundle without an identifier.
pub fn source_of(info: &plist::Dictionary, path: &Path) -> Result<String> {
    if let Some(id) = identifier(info) {
        let apples = claims_builtin(info) || is_within(path, &[TRUSTED_ROOTS[0], TRUSTED_ROOTS[2]]);
        return Ok(if apples {
            format!("bundle:{id}")
        } else {
            format!("bundle:{id}/{}", bundle_name(path)?)
        });
    }
    let path = path.canonicalize()?;
    Ok(format!(
        "path:{}",
        path.to_str().context("dictionary path is not UTF-8")?
    ))
}

/// True if nothing is at `path`; an error, such as a denied permission, does not show that.
fn is_gone(path: &Path) -> bool {
    matches!(path.try_exists(), Ok(false))
}

/// True if both paths lead to one file or folder, however each is spelled.
fn same_file(a: &Path, b: &Path) -> bool {
    let id = |p: &Path| std::fs::metadata(p).ok().map(|m| (m.dev(), m.ino()));
    id(a).is_some_and(|found| id(b) == Some(found))
}

/// True if the recorded source of an earlier import may stand for this bundle although it differs:
/// the identifier alone (as earlier versions recorded it), or the path a moved bundle has left.
pub fn is_earlier_source(info: &plist::Dictionary, path: &Path, recorded: &str) -> bool {
    match identifier(info) {
        Some(id) => recorded == format!("bundle:{id}"),
        None => recorded.strip_prefix("path:").is_some_and(|old| {
            let old = Path::new(old);
            is_gone(old) && bundle_name(old).ok() == bundle_name(path).ok()
        }),
    }
}

/// True if `recorded` may be where this bundle was before its folder was renamed: its identifier
/// under some folder name, or without an identifier a path that has gone, or one that still opens
/// the bundle at `path` (as after a change of case on a volume that ignores it).
pub fn is_renamed_source(info: &plist::Dictionary, path: &Path, recorded: &str) -> bool {
    match identifier(info) {
        Some(id) => recorded
            .strip_prefix("bundle:")
            .and_then(|r| r.strip_prefix(id))
            .is_some_and(|folder| folder.starts_with('/')),
        None => recorded
            .strip_prefix("path:")
            .map(Path::new)
            .is_some_and(|old| is_gone(old) || same_file(old, path)),
    }
}

/// True if `recorded` is a path whose folder name gives another id than that of `path`.
pub fn is_other_folder(info: &plist::Dictionary, path: &Path, recorded: &str) -> bool {
    recorded
        .strip_prefix("path:")
        .is_some_and(|old| id_of(info, Path::new(old)) != id_of(info, path))
}

/// The bundle under `recorded`'s folder name beside the one at `path`, if it has a body and is
/// another folder: an old name that opens this same one (a volume ignoring case) is not.
pub fn old_bundle_beside(path: &Path, recorded: &str) -> Option<PathBuf> {
    let (_, folder) = recorded.rsplit_once('/')?;
    let old = path.with_file_name(folder);
    (body_path(&old).is_some() && !same_file(&old, path)).then_some(old)
}

/// True if the bundle has no identifier.
pub fn is_unidentified(info: &plist::Dictionary) -> bool {
    identifier(info).is_none()
}

/// Longest display name kept, in characters.
const NAME_MAX_CHARS: usize = 100;

/// The keys that may name a dictionary, best first.
const NAME_KEYS: [&str; 3] = ["CFBundleDisplayName", "CFBundleName", "CFBundleIdentifier"];

/// The first name key as the bundle writes it, which is what identifies it: cleaning is lossy,
/// so two dictionaries may share a display name.
pub fn written_name_of(info: &plist::Dictionary) -> &str {
    NAME_KEYS
        .iter()
        .find_map(|k| info.get(k).and_then(|v| v.as_string()))
        .unwrap_or("Dictionary")
}

/// Display name of a dictionary.
pub fn name_of(info: &plist::Dictionary) -> String {
    NAME_KEYS
        .iter()
        .find_map(|k| info.get(k).and_then(|v| v.as_string()).and_then(clean_name))
        .unwrap_or_else(|| "Dictionary".to_string())
}

/// `raw` as a one-line name, or None if nothing is left of it. It goes into `info.plist`, so
/// controls and the other characters XML cannot hold become spaces, and braces become
/// parentheses so that it never reads as an Alfred placeholder.
pub fn clean_name(raw: &str) -> Option<String> {
    let name: String = raw
        .chars()
        .map(|c| match c {
            '\u{2028}' | '\u{2029}' | '\u{fffe}' | '\u{ffff}' => ' ',
            c if c.is_control() => ' ',
            '{' => '(',
            '}' => ')',
            c => c,
        })
        .collect();
    let name: String = name.trim().chars().take(NAME_MAX_CHARS).collect();
    let name = name.trim_end();
    (!name.is_empty()).then(|| name.to_string())
}

/// Largest `Info.plist` read.
const INFO_MAX_BYTES: u64 = 1 << 20;
/// Deepest nesting and most values accepted in an `Info.plist`.
const INFO_MAX_DEPTH: usize = 64;
const INFO_MAX_VALUES: usize = 100_000;
/// Most bytes of strings and data, counting a shared object at every reference: a binary plist
/// repeats one by reference, so the file's size does not bound what it expands to.
const INFO_MAX_DECODED: usize = 4 << 20;

/// What is left of an `Info.plist`'s allowances.
struct Budget {
    values: usize,
    bytes: usize,
}

/// Walks a plist without building it, failing once it is nested too deeply or expands too far.
struct Bounded<'a> {
    depth: usize,
    left: &'a mut Budget,
}

impl Bounded<'_> {
    fn child<E: serde::de::Error>(&mut self) -> Result<Bounded<'_>, E> {
        let Some(values) = self.left.values.checked_sub(1) else {
            return Err(too_large());
        };
        if self.depth >= INFO_MAX_DEPTH {
            return Err(too_large());
        }
        self.left.values = values;
        Ok(Bounded {
            depth: self.depth + 1,
            left: self.left,
        })
    }

    fn spend<E: serde::de::Error>(self, len: usize) -> Result<(), E> {
        self.left.bytes = self.left.bytes.checked_sub(len).ok_or_else(too_large)?;
        Ok(())
    }
}

fn too_large<E: serde::de::Error>() -> E {
    E::custom("too deeply nested or too large")
}

impl<'de> DeserializeSeed<'de> for Bounded<'_> {
    type Value = ();
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        d.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Bounded<'_> {
    type Value = ();
    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a property list")
    }
    fn visit_bool<E>(self, _: bool) -> Result<(), E> {
        Ok(())
    }
    fn visit_i64<E>(self, _: i64) -> Result<(), E> {
        Ok(())
    }
    fn visit_u64<E>(self, _: u64) -> Result<(), E> {
        Ok(())
    }
    fn visit_f64<E>(self, _: f64) -> Result<(), E> {
        Ok(())
    }
    fn visit_str<E: serde::de::Error>(self, s: &str) -> Result<(), E> {
        self.spend(s.len())
    }
    fn visit_bytes<E: serde::de::Error>(self, b: &[u8]) -> Result<(), E> {
        self.spend(b.len())
    }
    fn visit_newtype_struct<D: Deserializer<'de>>(mut self, d: D) -> Result<(), D::Error> {
        self.child()?.deserialize(d)
    }
    fn visit_seq<A: SeqAccess<'de>>(mut self, mut seq: A) -> Result<(), A::Error> {
        while seq.next_element_seed(self.child()?)?.is_some() {}
        Ok(())
    }
    fn visit_map<A: MapAccess<'de>>(mut self, mut map: A) -> Result<(), A::Error> {
        while map.next_key_seed(self.child()?)?.is_some() {
            map.next_value_seed(self.child()?)?;
        }
        Ok(())
    }
}

/// A plist that passed [`Bounded`].
struct Checked;

impl<'de> serde::Deserialize<'de> for Checked {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let mut left = Budget {
            values: INFO_MAX_VALUES,
            bytes: INFO_MAX_DECODED,
        };
        let root = Bounded {
            depth: 0,
            left: &mut left,
        };
        root.deserialize(d).map(|()| Checked)
    }
}

/// The `Info.plist` of the `.dictionary` bundle at `dict_path`: a regular file of modest size,
/// nesting and expanded size, so a hostile bundle is an error rather than a hang or a crash.
pub fn read_info(dict_path: &Path) -> Result<plist::Dictionary> {
    let path = dict_path.join("Contents/Info.plist");
    // checked before opening, since opening a named pipe blocks
    if !std::fs::metadata(&path)?.is_file() {
        bail!("Info.plist is not a regular file");
    }
    let mut bytes = vec![];
    std::fs::File::open(&path)?
        .take(INFO_MAX_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > INFO_MAX_BYTES {
        bail!("Info.plist is larger than {INFO_MAX_BYTES} bytes");
    }
    let bytes = crate::graph::without_cdata(&bytes);
    // the plist crate panics on some values, such as a date before the year 0
    std::panic::catch_unwind(|| {
        plist::from_reader::<_, Checked>(std::io::Cursor::new(&bytes))?;
        plist::Value::from_reader(std::io::Cursor::new(&bytes))
    })
    .map_err(|_| anyhow!("Info.plist holds a value that cannot be read"))??
    .into_dictionary()
    .context("Info.plist is not a dictionary")
}

/// The bundle's `Body.data`, if it has one.
pub fn body_path(dict_path: &Path) -> Option<PathBuf> {
    ["Contents/Resources/Body.data", "Contents/Body.data"]
        .into_iter()
        .map(|rel| dict_path.join(rel))
        .find(|p| p.is_file())
}

/// Every `.dictionary` bundle with a body under the macOS dictionary folders.
pub fn all_paths() -> Vec<PathBuf> {
    let home = std::env::var("HOME").unwrap_or_default();
    let roots = [
        PathBuf::from("/System/Library/AssetsV2"),
        PathBuf::from("/Library/Dictionaries"),
        Path::new(&home).join("Library/Dictionaries"),
    ];
    bundles_under(&roots)
}

fn bundles_under(roots: &[PathBuf]) -> Vec<PathBuf> {
    let mut out = vec![];
    for root in roots {
        let mut it = walkdir::WalkDir::new(root).sort_by_file_name().into_iter();
        while let Some(entry) = it.next() {
            let Ok(e) = entry else { continue };
            // `Path::is_dir` follows a symlinked bundle; only a real folder is being walked into
            if e.file_name().to_string_lossy().ends_with(".dictionary") && e.path().is_dir() {
                if e.file_type().is_dir() {
                    it.skip_current_dir();
                }
                if body_path(e.path()).is_some() {
                    out.push(e.path().to_path_buf());
                }
            }
        }
    }
    out
}

/// Id prefix of Apple's own dictionaries.
const APPLE_PREFIX: &str = "com-apple-dictionary-";

/// True for Apple's own dictionaries and thesauri.
pub fn is_builtin(id: &str) -> bool {
    BUILTIN_SUFFIXES
        .iter()
        .any(|s| id.strip_prefix(APPLE_PREFIX) == Some(s))
}

/// True for the thesauri among the built-in set (searched after the dictionaries); every other
/// dictionary counts as a dictionary, whatever its id ends with.
pub fn is_thesaurus(id: &str) -> bool {
    THESAURUS_SUFFIXES
        .iter()
        .any(|s| id.strip_prefix(APPLE_PREFIX) == Some(s))
}

/// Paths of the built-in dictionaries found on this Mac, one per dictionary, with their ids.
pub fn builtin_paths() -> Vec<(PathBuf, String)> {
    builtins_among(all_paths())
}

fn builtins_among(paths: Vec<PathBuf>) -> Vec<(PathBuf, String)> {
    let mut seen = HashSet::new();
    paths
        .into_iter()
        .filter_map(|p| {
            let info = read_info(&p).ok()?;
            if is_impostor(&info, &p) {
                return None;
            }
            let id = id_of(&info, &p);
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
        assert!(
            !is_thesaurus("com-example-OTE"),
            "only Apple's own thesauri"
        );
    }

    #[test]
    fn ids_keep_only_filename_safe_characters() {
        let mut d = plist::Dictionary::new();
        d.insert(
            "CFBundleIdentifier".into(),
            plist::Value::String("com.apple/dictionary NOAD".into()),
        );
        assert_eq!(id_of(&d, Path::new("x")), "com-apple-dictionary-NOAD");
    }

    fn named(id: &str) -> plist::Dictionary {
        let mut d = plist::Dictionary::new();
        d.insert("CFBundleIdentifier".into(), plist::Value::String(id.into()));
        d
    }

    fn temp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("bd-dict-{tag}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn bundles_without_an_identifier_get_distinct_ids_that_follow_the_folder_name() {
        let none = plist::Dictionary::new();
        let a = id_of(&none, Path::new("/x/First.dictionary"));
        let b = id_of(&none, Path::new("/x/Second.dictionary"));
        assert_ne!(a, b);
        assert!(a.starts_with("dict-First-"), "{a}");
        assert_eq!(a, id_of(&none, Path::new("/elsewhere/First.dictionary")));
        let c = id_of(&none, Path::new("/x/\u{e9}.dictionary"));
        let d = id_of(&none, Path::new("/x/\u{e8}.dictionary"));
        assert_ne!(c, d, "the hash tells apart names that sanitize alike");
    }

    #[test]
    fn a_third_party_source_is_the_identifier_and_the_folder_name() {
        let d = named("com.example.book");
        let source = |p: &str| source_of(&d, Path::new(p)).unwrap();
        assert_eq!(
            source("/a/One.dictionary"),
            "bundle:com.example.book/One.dictionary"
        );
        assert_eq!(source("/a/One.dictionary"), source("/b/One.dictionary"));
        assert_ne!(source("/a/One.dictionary"), source("/a/Two.dictionary"));
        // Apple's asset paths change with macOS updates
        let apple = named("com.apple.dictionary.fr");
        assert_eq!(
            source_of(&apple, Path::new("/System/Library/AssetsV2/h/F.dictionary")).unwrap(),
            "bundle:com.apple.dictionary.fr"
        );
    }

    #[test]
    fn apples_identifiers_are_trusted_only_where_macos_installs_them() {
        let noad = named("com.apple.dictionary.NOAD");
        for ok in [
            "/System/Library/AssetsV2/x/N.dictionary",
            "/Library/Dictionaries/N.dictionary",
        ] {
            assert!(!is_impostor(&noad, Path::new(ok)), "{ok}");
        }
        for bad in [
            "/Users/x/Library/Dictionaries/N.dictionary",
            "/Library/Dictionaries/../../Users/x/N.dictionary",
        ] {
            assert!(is_impostor(&noad, Path::new(bad)), "{bad}");
            assert!(is_impostor(
                &named("com.apple.dictionary.noad"),
                Path::new(bad)
            ));
        }
        assert!(!is_impostor(
            &named("com.example.x"),
            Path::new("/Users/x/N.dictionary")
        ));
    }

    fn bundle(dir: &Path, id: &str) {
        std::fs::create_dir_all(dir.join("Contents")).unwrap();
        plist::Value::Dictionary(named(id))
            .to_file_xml(dir.join("Contents/Info.plist"))
            .unwrap();
        std::fs::write(dir.join("Contents/Body.data"), "").unwrap();
    }

    #[test]
    fn setup_never_picks_up_a_user_bundle_claiming_to_be_apples() {
        let root = temp("impostor");
        let fake = root.join("N.dictionary");
        bundle(&fake, "com.apple.dictionary.NOAD");
        assert!(builtins_among(vec![fake]).is_empty());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_symlinked_bundle_is_found_without_hiding_its_neighbours() {
        let root = temp("symlink");
        let target = root.join("store/Real.dictionary");
        bundle(&target, "x.real");
        let dicts = root.join("dicts");
        std::fs::create_dir_all(&dicts).unwrap();
        std::os::unix::fs::symlink(&target, dicts.join("A.dictionary")).unwrap();
        bundle(&dicts.join("B.dictionary"), "x.b");
        assert_eq!(
            bundles_under(std::slice::from_ref(&dicts)),
            [dicts.join("A.dictionary"), dicts.join("B.dictionary")]
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_hostile_info_plist_is_an_error() {
        let root = temp("hostile");
        let contents = root.join("Contents");
        std::fs::create_dir_all(&contents).unwrap();
        let info = contents.join("Info.plist");
        let xml = |body: String| {
            format!("<?xml version=\"1.0\"?><plist version=\"1.0\"><dict><key>a</key>{body}</dict></plist>")
        };
        let nested = |n: usize| format!("{}{}", "<array>".repeat(n), "</array>".repeat(n));
        std::fs::write(&info, xml(nested(10))).unwrap();
        assert!(read_info(&root).is_ok());
        std::fs::write(&info, xml("<date>2020-01-01T00:00:00Z</date><key>d</key><data>AA==</data><key>r</key><real>1.5</real>".into())).unwrap();
        assert!(read_info(&root).is_ok(), "every value type is walked");
        std::fs::write(&info, xml(nested(60_000))).unwrap();
        assert!(read_info(&root).is_err(), "deep");
        std::fs::write(
            &info,
            xml(format!("<string>{}</string>", "x".repeat(2 << 20))),
        )
        .unwrap();
        let err = read_info(&root).unwrap_err().to_string();
        assert!(err.contains("larger"), "{err}");
        std::fs::remove_file(&info).unwrap();
        let made = std::process::Command::new("mkfifo")
            .arg(&info)
            .status()
            .unwrap();
        assert!(made.success());
        let err = read_info(&root).unwrap_err().to_string();
        assert!(err.contains("regular file"), "{err}");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_name_in_cdata_is_read() {
        let root = temp("cdata");
        std::fs::create_dir_all(root.join("Contents")).unwrap();
        std::fs::write(
            root.join("Contents/Info.plist"),
            "<plist><dict><key>CFBundleName</key><string><![CDATA[A & B]]></string></dict></plist>",
        )
        .unwrap();
        assert_eq!(name_of(&read_info(&root).unwrap()), "A & B");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_binary_info_plist_cannot_expand_by_sharing_objects() {
        let root = temp("shared");
        std::fs::create_dir_all(root.join("Contents")).unwrap();
        let info = root.join("Contents/Info.plist");
        // the binary writer stores a repeated value once and references it
        let write = |value: plist::Value, refs: usize| {
            let mut d = named("x.shared");
            d.insert("k".into(), plist::Value::Array(vec![value; refs]));
            plist::Value::Dictionary(d).to_file_binary(&info).unwrap();
            assert!(std::fs::metadata(&info).unwrap().len() < 200_000, "shared");
        };
        let string = plist::Value::String("A".repeat(100_000));
        let data = plist::Value::Data(vec![0; 100_000]);
        write(string.clone(), 10);
        assert!(read_info(&root).is_ok(), "modest sharing is fine");
        for value in [string, data] {
            write(value, 100);
            assert!(read_info(&root).is_err());
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_date_the_plist_crate_cannot_hold_is_an_error_not_a_panic() {
        let root = temp("date");
        std::fs::create_dir_all(root.join("Contents")).unwrap();
        // a binary plist {"k": <date>}, the date some 3000 years before 2001
        let mut bytes = b"bplist00\xd1\x01\x02\x51k\x33".to_vec();
        bytes.extend((-1e11f64).to_be_bytes());
        bytes.extend([8, 11, 13]);
        bytes.extend([0, 0, 0, 0, 0, 0, 1, 1]);
        for n in [3u64, 0, 22] {
            bytes.extend(n.to_be_bytes());
        }
        std::fs::write(root.join("Contents/Info.plist"), bytes).unwrap();
        let error = read_info(&root).unwrap_err().to_string();
        assert!(error.contains("cannot be read"), "{error}");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn ids_never_take_the_workflows_own_names() {
        let id = |b: &str| id_of(&named(b), Path::new("x"));
        assert_eq!(
            id("data"),
            "dict-data",
            "data.lock is the data folder's lock"
        );
        assert_eq!(id("Cache"), "dict-Cache", "cache/ holds rendered pages");
        for b in ["db", "imported", "migrate", "setup"] {
            assert_eq!(id(b), format!("dict-{b}"));
        }
        assert_eq!(id("database"), "database");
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

    #[test]
    fn names_are_one_safe_line() {
        let named = |display: &str| {
            let mut d = plist::Dictionary::new();
            d.insert("CFBundleDisplayName".into(), display.into());
            d.insert("CFBundleName".into(), "Short".into());
            name_of(&d)
        };
        for blank in ["", "  ", "\n\t", "\u{1}"] {
            assert_eq!(named(blank), "Short", "{blank:?}");
        }
        let forbidden = "a\u{1}b\u{b}c\u{1f}d\u{fffe}e\u{ffff}f\ng\th\u{2028}i";
        assert_eq!(named(forbidden), "a b c d e f g h i");
        assert_eq!(named(" {query} {var:x} "), "(query) (var:x)");
        assert_eq!(named(&"é".repeat(500)), "é".repeat(100));
    }
}
