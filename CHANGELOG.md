# Changelog

Every release of this fork. Downloads are on the
[releases page](https://github.com/lightningdocfd/alfred-better-dictionaries/releases).

## 0.12.3 (2026-12-29)

### Dictionaries and search
- A new edition of a dictionary, or a renamed dictionary folder, replaces the old import.
- The exact title spelled as you typed it comes first, and searches no longer miss matches in
  very large candidate lists.
- Cyrillic letters such as й are kept distinct.
- The selected result stays put while setup runs in the background.
- Deleted or disconnected keywords and hotkeys are reconnected on re-import.
- Search indexes from earlier versions are rebuilt automatically on the next lookup.

### Safety
- Hostile or malformed dictionary files can no longer exhaust memory, hang or crash `bd`.
- Upgrading from older versions keeps the old database and the dictionaries stored in it.
- Factory reset keeps earlier settings backups, and repairs a backup that cannot be read.

### Reliability
- Failed background setup, upgrades and repairs back off and say why.
- Temporary files left by interrupted runs are cleared.
- Installing works on drives that cannot swap folders, and `upgrade.sh` accepts relative paths.
- The workflow shows its own About text, refreshed on upgrade.

## 0.12.2 (2026-12-29)

- Previews show each pronunciation once, in IPA, instead of two spellings run together.
- A dictionary file whose contents are out of order is reported as damaged and offered for
  re-import, instead of all its entries becoming unavailable.
- Upgrading keeps the old database while any dictionary is known to be damaged.
- A dictionary file written by a much newer version is no longer mistaken for a damaged one.

## 0.12.1 (2026-12-29)

### Search
- Synonym lists no longer push the dictionary's own entries out of multi-word searches:
  the books now take turns, and a thesaurus entry with only some of your words comes last.
- Among equal matches, entries whose result line holds your words come first, then common
  words before names and places.
- A half-typed last word ranks like the whole word.
- Swapped first letters are corrected (`eblieve` finds *believe*).

### Reliability
- Mismatched or damaged dictionary files are detected. A damaged one is reported and
  offered for re-import instead of being rebuilt over and over.
- Upgrades check both settings files before installing anything.
- Fixed two problems when upgrading from 0.9.0 or earlier.
- A read-only data folder shows one clear message.
- Old preview pages are cleared in the background, so searching never waits for it.

### Project
- Release files carry a build attestation.
- Large source files split into modules, with 40 more tests.

## 0.12.0 (2026-12-23)

- **Requires Alfred 6.** Results and definitions now share one Alfred window.
- The separate preview pane app is gone. The download shrank from 3.3 MB to 1.2 MB.
- Definition colors follow light and dark appearance.
- `⌘1` to `⌘9` select a result, and `↩` opens it.
- Removed the `⌥↩` text view: text in the window can be selected directly.

## 0.11.0 (2026-12-23)

### Search
- The whole entry is searchable, including idioms near the end of long entries.
- Better handling of non-Latin text, symbols and letters such as ø, ł, æ, œ and ß.

### Safety
- Definition pages are rebuilt from an allowlist: no scripts, forms, frames or remote content.
- The preview page cache is limited to two days of use and about 50 MB.
- Imports are stricter about dictionary identity and size.
- The pronunciation request no longer shows its signed address to other processes.
- Releases publish a `.sha256` checksum.

### Fixes
- A dictionary whose folder was renamed can be imported again.
- Dictionary cross-reference links keep working.

Existing search indexes rebuild themselves on the first search after upgrading.

## 0.10.2 (2026-12-22)

- Internal placeholder objects in the workflow editor are now labeled as layout templates,
  in existing installs too.

## 0.10.1 (2026-12-22)

- The workflow shows this fork's author and website, and keeps them through upgrades.

## 0.10.0 (2026-12-22)

### Faster and smaller
- Definitions are compressed in blocks, so each dictionary takes less disk space.
- Lookups are faster: result lines are prepared at import, and typo matching is quicker.
- Lower memory use during import, and a smaller program.

### Behavior
- No more AppleScript. Setup progress shows in the waiting search row, and factory reset
  asks for confirmation with two rows in Alfred.
- All inflected forms are searchable (`ran` finds *run*).
- Swapped letters count as one typo (`beleive` finds *believe*).

### Reliability
- Imports, rebuilds and upgrades survive crashes and damaged files without losing a working
  dictionary.
- Factory reset and upgrade refuse to touch folders that are not this workflow's.
- Automated tests, dependency audit and a packaged-workflow smoke test gate each release.

Existing data converts on the first search after upgrading. Older versions cannot read it.

## 0.9.0 (2026-11-25)

- Press `⌥↩` to open an entry as selectable text.

## 0.8.3 (2026-11-23)

- Typo searches list the closest spelling first.

## 0.8.2 (2026-11-23)

- Equal matches list the dictionary before the thesaurus.
- Multi-word searches with common words ("coffee with milk") search definitions properly.
- Fixed blank previews, double imports and damaged indexes.
- Failed first-run setup retries less and less often, without notification banners.

## 0.8.1 (2026-11-23)

- More forgiving prefixes: `d:`, `dict:`, `dictionary:`, `t:`, `thes:`, `thesaurus:`.

## 0.8.0 (2026-11-23)

- Search only the dictionary (`lookup d: word`) or only the thesaurus (`lookup t: word`).
- Removed leftover files from the Python and Meilisearch version.

## 0.7.1 (2026-11-23)

- No repeated "Setup failed" message for people who already have dictionaries.

## 0.7.0 (2026-11-23)

- The built-in dictionary and thesaurus import themselves on the first `lookup`.
- `.dict-import` adds third-party dictionaries to the same search.
- Setup retries safely after a crash or a partial import.

## 0.6.0 (2026-11-23)

- The backend is rewritten in Rust (`bd`): no Python and no Meilisearch server.
- Much faster import and lookup, and far less disk space.
- Better multi-word ranking.
- Apple Silicon only.
