//! The `d:` / `t:` prefixes that limit a lookup to dictionaries or thesauri.
use crate::dict::is_thesaurus;
use crate::store::DictRef;

/// Which dictionaries a lookup searches.
#[derive(Debug, PartialEq, Clone, Copy)]
pub enum Scope {
    All,
    Dictionary,
    Thesaurus,
}

impl Scope {
    /// True if a dictionary with this id is searched under the scope.
    pub fn admits(self, id: &str) -> bool {
        let thesaurus = is_thesaurus(id);
        match self {
            Scope::All => true,
            Scope::Dictionary => !thesaurus,
            Scope::Thesaurus => thesaurus,
        }
    }
}

/// Dictionaries the scope admits, dictionaries before thesauri (ties in the merged ranking follow this order).
pub fn search_order(dicts: &[DictRef], scope: Scope) -> Vec<DictRef> {
    let mut chosen: Vec<DictRef> = dicts
        .iter()
        .filter(|d| scope.admits(&d.id))
        .cloned()
        .collect();
    chosen.sort_by_key(|d| is_thesaurus(&d.id));
    chosen
}

/// Split a leading scope word and colon off the query: `d:`/`dict:`/`dictionary:` (dictionary
/// only) or `t:`/`thes:`/`thesaurus:` (thesaurus only), any case, spaces around the colon allowed.
pub fn parse_scope(query: &str) -> (Scope, &str) {
    let q = query.trim();
    let word_end = q
        .find(|c: char| !c.is_ascii_alphabetic())
        .unwrap_or(q.len());
    let rest = q[word_end..].trim_start();
    let Some(rest) = rest.strip_prefix(':') else {
        return (Scope::All, q);
    };
    let scope = match q[..word_end].to_ascii_lowercase().as_str() {
        "d" | "dict" | "dictionary" => Scope::Dictionary,
        "t" | "thes" | "thesaurus" => Scope::Thesaurus,
        _ => return (Scope::All, q),
    };
    (scope, rest.trim())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefixes_pick_the_scope() {
        assert_eq!(parse_scope("run"), (Scope::All, "run"));
        assert_eq!(parse_scope("d: run"), (Scope::Dictionary, "run"));
        assert_eq!(parse_scope("T:happy"), (Scope::Thesaurus, "happy"));
        assert_eq!(
            parse_scope("thes: kick the bucket"),
            (Scope::Thesaurus, "kick the bucket")
        );
        assert_eq!(parse_scope("d:"), (Scope::Dictionary, ""));
        assert_eq!(parse_scope("döner"), (Scope::All, "döner"));
        assert_eq!(parse_scope("t"), (Scope::All, "t"));
        assert_eq!(parse_scope("dict: happy"), (Scope::Dictionary, "happy"));
        assert_eq!(
            parse_scope("Dictionary : happy"),
            (Scope::Dictionary, "happy")
        );
        assert_eq!(parse_scope("thesaurus:happy"), (Scope::Thesaurus, "happy"));
        assert_eq!(parse_scope("dic: happy"), (Scope::All, "dic: happy"));
    }

    #[test]
    fn dictionaries_are_searched_before_thesauri() {
        let d = |t: &str, id: &str| DictRef {
            title: t.to_string(),
            id: id.to_string(),
        };
        let dicts = vec![
            d("Thesaurus", "com-apple-dictionary-OAWT"),
            d("Wiki", "com-apple-dictionary-Wikipedia"),
            d("Dictionary", "com-apple-dictionary-NOAD"),
        ];
        let ids: Vec<String> = search_order(&dicts, Scope::All)
            .into_iter()
            .map(|x| x.id)
            .collect();
        assert_eq!(
            ids,
            [
                "com-apple-dictionary-Wikipedia",
                "com-apple-dictionary-NOAD",
                "com-apple-dictionary-OAWT"
            ]
        );
        assert_eq!(search_order(&dicts, Scope::Thesaurus).len(), 1);
    }

    #[test]
    fn thesauri_are_told_apart_from_dictionaries() {
        let (nd, ot) = ("com-apple-dictionary-NOAD", "com-apple-dictionary-OTE");
        assert!(Scope::Dictionary.admits(nd) && !Scope::Dictionary.admits(ot));
        assert!(Scope::Thesaurus.admits(ot) && !Scope::Thesaurus.admits(nd));
        assert!(Scope::All.admits(nd) && Scope::All.admits(ot));
    }
}
