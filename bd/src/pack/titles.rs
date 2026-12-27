//! Entry titles as a definition's markup writes them, and the cache file names made from them.
use crate::item;
use std::collections::HashMap;

/// The `d:title` attribute of the `<d:entry>` opening tag: the byte range of the whole attribute
/// and its value, in either quote style and with space around `=`.
fn title_attribute(defn: &str) -> Option<(std::ops::Range<usize>, &str)> {
    const OPEN: &str = "<d:entry";
    let mut at = defn.find(OPEN)? + OPEN.len();
    let bytes = defn.as_bytes();
    let skip_space = |mut i: usize| {
        while bytes.get(i).is_some_and(u8::is_ascii_whitespace) {
            i += 1;
        }
        i
    };
    loop {
        at = skip_space(at);
        let name_end = at + defn[at..].find(|c: char| c == '=' || c == '>' || c.is_whitespace())?;
        let equals = skip_space(name_end);
        if bytes.get(equals) != Some(&b'=') {
            // the tag's end, or an attribute without a value
            if equals == at {
                return None;
            }
            at = equals;
            continue;
        }
        let open = skip_space(equals + 1);
        let quote = *bytes.get(open).filter(|&&q| q == b'"' || q == b'\'')?;
        let close = open + 1 + defn[open + 1..].find(char::from(quote))?;
        if &defn[at..name_end] == "d:title" {
            return Some((at..close + 1, &defn[open + 1..close]));
        }
        at = close + 1;
    }
}

/// The `d:title` of a definition's opening tag, as written between double quotes; an empty title
/// counts as none, so migration and the pack builder accept exactly the same definitions.
pub fn title_of(defn: &str) -> Option<String> {
    let (_, value) = title_attribute(defn)?;
    // a value does not run across lines
    (!value.is_empty() && !value.contains('\n')).then(|| value.replace('"', "&quot;"))
}

/// How far into a definition a page check looks for its title.
const TITLE_WITHIN: usize = 4096;

/// `defn` with its title written the one way a cached page is checked for: `d:title="…"` near the
/// start. A definition already like that is returned unchanged.
fn with_findable_title(mut defn: String, title: &str) -> String {
    let needle = format!("d:title=\"{title}\"");
    let head = &defn.as_bytes()[..defn.len().min(TITLE_WITHIN)];
    if head.windows(needle.len()).any(|w| w == needle.as_bytes()) {
        return defn;
    }
    if let Some((range, _)) = title_attribute(&defn) {
        defn.replace_range(range, "");
        if let Some(at) = defn.find("<d:entry") {
            defn.insert_str(at + "<d:entry".len(), &format!(" {needle}"));
        }
    }
    defn
}

/// Definitions grouped by title, titles in first-seen order; definitions without a title are dropped.
pub fn group_by_title(defs: Vec<String>) -> Vec<(String, Vec<String>)> {
    let mut at: HashMap<String, usize> = HashMap::new();
    let mut out: Vec<(String, Vec<String>)> = vec![];
    for defn in defs {
        let Some(word) = title_of(&defn) else {
            continue;
        };
        let defn = with_findable_title(defn, &word);
        let i = *at.entry(word.clone()).or_insert_with(|| {
            out.push((word, vec![]));
            out.len() - 1
        });
        out[i].1.push(defn);
    }
    out
}

/// Longest hex stem a cache file name keeps verbatim; longer ones are cut and given a hash, so
/// every name stays well under the 255-byte file name limit.
const NAME_STEM_MAX: usize = 160;

/// 64-bit FNV-1a hash of `s`.
fn fnv1a(s: &str) -> u64 {
    s.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// Cache file name of the n-th entry titled `word`; the separator keeps ("X1", 0) and ("X", 10) apart.
pub fn entry_name(word: &str, n: usize) -> String {
    let key = format!("{word}\u{1}{n}");
    let hex = item::base16(&key);
    if hex.len() <= NAME_STEM_MAX {
        return format!("{hex}.html");
    }
    format!("{}-{:016x}.html", &hex[..NAME_STEM_MAX], fnv1a(&key))
}

/// Hands out `entry_name`s, counting the entries of each word.
#[derive(Debug, Default)]
pub(super) struct Namer(HashMap<String, usize>);

impl Namer {
    pub(super) fn next(&mut self, word: &str) -> String {
        let n = self.0.entry(word.to_string()).or_insert(0);
        let name = entry_name(word, *n);
        *n += 1;
        name
    }
}
