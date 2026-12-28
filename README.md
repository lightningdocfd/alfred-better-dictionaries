<h1 align="center">
  
<a href="https://github.com/lightningdocfd/alfred-better-dictionaries/releases/latest/">
  <img src="icon.png" width="16%"><br/>
  <img alt="Download"
       src="https://img.shields.io/github/downloads/lightningdocfd/alfred-better-dictionaries/total?color=purple&label=Download"><br/>
</a>
  Better Dictionaries
</h1>
Better search and live previews for built-in macOS dictionaries.

### Rebuilt in Rust
This fork replaces the original Python + Meilisearch backend with `bd`, a
single native Rust binary (v0.12.1, source in `bd/`). The Alfred 6 lookup UI
shows the search field, results, and live definition preview in one window.

**How it is built.** `bd` handles imports, search, first-run setup, upgrades,
and factory reset. There is no server and no AppleScript. The lookup UI in
`lookup.alfredui/` runs `bd ui <query>`
for live results. The binary is compiled for size with link-time optimisation
and stripped.
CI builds the Apple silicon package on an Intel Mac runner, because Apple
silicon runners are often unavailable.

Measured head-to-head against the original
([6829ce8](https://github.com/mr-pennyworth/alfred-better-dictionaries),
Python 3.14 + Meilisearch 1.6.1) on the New Oxford American Dictionary
(111,579 entries), same Apple Silicon Mac:

| | Original | Rust `bd` | |
|---|---|---|---|
| Import time | 47.3 s | 2.9–3.1 s | ~16× faster |
| Disk per dictionary | 929 MB | 71 MB | ~13× smaller |
| Peak memory during import | 1.13 GB | 0.45 GB | ~2.5× less |
| Warm lookup (whole command, process start included) | 40–46 ms | 6.9–7.9 ms | ~5–7× faster |
| First lookup after a fresh import | 56–198 ms (first call could return nothing) | 10 ms | |
| Background processes | permanent Meilisearch server | temporary setup and repair jobs | |
| Runtime dependencies | Python, venv, `uv`, Meilisearch, first-run download | none (pronunciation needs the internet) | |

**Storage.** The original stored every entry twice: a 449 MB search database
plus 111,606 pre-rendered HTML files (480 MB). `bd` keeps only the source
definitions, compressed together in blocks of about 32 KB in one pack file
(`defs.pack`, 33 MB), and a compact memory-mapped index (`index.bin`, 38 MB,
which includes each entry's precomputed result line so a lookup parses no HTML).
The HTML shown in Alfred's preview is generated on demand for the handful of
results on screen and cached. That is 929 MB down to 71 MB, and the 480 MB of
HTML becomes the 33 MB pack, about 15× smaller, with nothing pre-rendered. With
the thesaurus as well, the data folder is about 83 MB. The workflow itself is a
1.2 MB download, and `bd` is 2.0 MB.

**Preview (0.12.0).** The separate preview pane app is gone: Alfred 6's own UI now
shows the results and definition. The download went from 3.3 MB to 1.2 MB (63%
smaller), and there is no pane process to keep running (it used about 29 MB; the
preview's web view now runs inside Alfred and was not measured). Speed is
unchanged from 0.11.0. Measured side by side on one M1 Pro, alternating the two
builds:

| | 0.11.0 | 0.12.0 |
|---|---|---|
| Download | 3.3 MB | 1.2 MB |
| Import of both built-in dictionaries, median of 5 | 4.18 s | 4.05 s |
| Warm lookup, overall median | 9.5 ms | 10.1 ms |
| Empty process, for scale | 4.4 ms | 4.2 ms |

The machine was not idle (load average 5.6–7.2), so these lookups are slower than
the figures above and differences under about 1 ms are noise. The 0.12.0 lookup
is `bd ui`, the command the window runs.

**Ranking.** Results are tiered: exact title, inflected form (`ran` finds
*run*), title prefix, title words, sub-phrases of a longer query (the longer the better),
typo-tolerant match (fewer edits first; swapped neighbouring letters count as
one typo, so `beleive` finds *believe*; the first letter must be right, except
that the first two may be swapped, as in `eblieve`), then the words of the
definition (the whole entry, so an idiom at the end of *go* is found). Among
entries that hold every word, those whose result line (first sense or synonyms)
holds the query come first, then common words before names and places, then shorter
entries. Matches in definition text are
ranked within each book, and the books then take turns, so a thesaurus full of
synonym lists cannot push the dictionary's entries out; a thesaurus entry with only
some of the words waits until everything else is listed. For multi-word queries,
entries whose title is the query or part
of it come first. The fallback counts each query term once, prefers exact
matches to prefixes and gives rare words more weight than common or function words (`run away` returns *run*, `kick the bucket` returns
*croak* and *expire*). Output is deterministic.

**Dependencies.** `bd` builds from a handful of well-known crates, and CI runs
`cargo deny` (advisories, licenses, sources) on every push, and a release is
published only when formatting, clippy (warnings denied) and the tests on Linux and
macOS, the audit and shellcheck all pass, so an unmaintained or vulnerable
dependency blocks the release. Search results and the generated
HTML were verified byte-identical across the last dependency upgrade.

**Caveats.** Timings are from one Apple Silicon Mac in everyday use. The Rust
figures were re-measured on the v0.10.0 build (import: five runs;
first lookup: median of five fresh setups; warm lookups: 100 runs each of
`run`, `set`, `law`, `run away`, `kick the bucket` and `beleive`, timed as
whole `bd lookup` commands, where an empty process already costs 3.4 ms). Small
differences in lookup time between releases are mostly the state of the machine.
A spot check of the published v0.10.2 binary on a heavily loaded Mac gave warm
lookups of 7.6–8.8 ms with an empty process at 4.0 ms, and imports of
3.5–4.8 s.
The Rust lookups search the dictionary and the thesaurus together, as the
workflow does by default; the original was measured on the dictionary alone.
The original's figures are from the earlier head-to-head and were not re-run: its
import time is a single run (it hung twice on Python 3.14 until a fork-safety
workaround was set). The "first lookup" figures had a warm OS page cache. Natural-language
questions ("where do babies come from") still return only loose matches.

Credit: the workflow design, UI and idea are
[mr-pennyworth's](https://github.com/mr-pennyworth/alfred-better-dictionaries).

### Features
 - IPA (phonetic) pronunciations:
   Press `⌘↩` to hear the pronunciation.
 - Live previews in Alfred. Use `↑` and `↓` or `⌘1` through `⌘9` to select
   a result. Press `↩` to open it in your browser.

 - Reverse search:
   ![](images/reverse-search.png)

 - More relevant search results:  
   left: macOS/Alfred built-in search, right: BetterDict
   ![](images/built-in-vs-workflow.png)

 - If one word has multiple, unrelated meanings with different
   origin, they are shown as different entries
   (in the above example, see "arm" has two entries at the top) 

 - Dictionary and thesaurus set up automatically; add any compatible
   third-party dictionary


### Getting started
Import the workflow and type `lookup` followed by a word. The first time,
the workflow sets itself up: it imports macOS's built-in dictionary and
thesaurus in the background (a few seconds) and searches them together as
one. Nothing to choose or import. If one of the two is not downloaded yet
(Dictionary.app > Settings), setup imports the other and quietly tries again later. Each result is tagged with the book it
came from, and `⌘↩` plays the pronunciation.

To search only one kind of book, type `lookup` first, then a prefix before
the word. The prefix works only after `lookup`; typing `dict:` or `t:` on its
own in Alfred does not start a search.

| Type | Searches |
|---|---|
| `lookup happy` | dictionary and thesaurus together |
| `lookup d: happy` | dictionaries only (also `dict:` or `dictionary:`) |
| `lookup t: happy` | thesauri only (also `thes:` or `thesaurus:`) |

`t:` means Apple's own thesauri; every third-party dictionary, a thesaurus
included, counts as a dictionary.

### Adding a third-party dictionary
Type `.dict-import` and pick a dictionary installed on your Mac (for
example one added in Dictionary.app). It is added to the same `lookup`
search, and also gets its own keyword and hotkey, which you can assign in
the workflow editor to search only that dictionary. If lookup suggests
re-importing a dictionary, the picker offers the installed bundle again
when its search files are missing or fail the pack and index checks.
Imports record each bundle's identity (its identifier and folder name) and
refuse a different bundle that claims the same one. Apple's built-in
identifiers are trusted only from `/System/Library` and `/Library/Dictionaries`.
Older entries can be re-imported by a bundle matching the stored ID and
display name when no other installed bundle also matches.
Definitions larger than 64 MiB, or more than 2 GiB in all, are rejected before
an import is published. Definition pages are rebuilt from an allowlist, so a
dictionary's scripts, forms, frames and remote content never reach the preview
or the browser; only web, in-page and Dictionary.app cross-reference links work.

`.dict-factory-reset` shows two rows, "Cancel" and "Delete all imported
dictionaries"; the second removes everything imported, and the next `lookup`
sets the built-in dictionary and thesaurus up again. It refuses while an import,
setup or upgrade is still running (a notification says so), and restores the
original workflow (keeping the current one as `info.plist.bkp`) before deleting
anything. The original copy (`info.plist.orig`) must belong to this workflow
and contain runnable lookup and reset objects with their required connections.
Setup saves the backup under the same lock that upgrade uses to patch it. If
you import the new workflow over an older version, setup refreshes a backup
that depends on retired workflow files.


### Notes and Warnings
 - Everything is done by `bd`, a single native Rust binary (source in
   `bd/`): importing, the search index and the lookups themselves. No
   Python, no virtual environment, no search server.
   Apple Silicon only.

 - No AppleScript. Alfred shows one notification when an import or a factory
   reset finishes or fails; setup and upgrade progress shows in the `lookup`
   row that is waiting for them.

 - Searches take a few milliseconds: the index is a single file per
   dictionary that is memory-mapped on demand and fully checked once per
   file. Results are ranked: exact
   title, then inflected forms ("ran" finds *run*), then title prefixes
   and words, then sub-phrases and typos, then the words of the definition itself.

 - `⌘↩` pronunciation uses the internet: the pronunciation text is sent to
   Amazon Polly, using the public credentials and `Referer` of
   [ipa-reader.com](https://ipa-reader.com/). Nothing else leaves your Mac, and
   it stops working if that site changes its setup.

 - First-run setup removes the Gatekeeper quarantine flag from the workflow
   folder (the programs are not signed by a registered developer). Earlier
   releases enabled Alfred's `experimental.presssecretary` preference for the
   floating preview. To clear that preference, run
   `defaults delete com.runningwithcrayons.Alfred experimental.presssecretary`.

 - In search, accents on Latin and Greek letters are ignored, and ø ł æ œ ß
   match o l ae oe ss. Search inside Chinese and Japanese definitions is
   limited, as unspaced text counts as one word.

 - The live lookup UI requires Alfred 6.

 - The first-run setup needs the dictionaries to be downloaded in
   Dictionary.app (Settings). If they are missing, `lookup` says so.

 - Definitions are stored in one compressed pack file per dictionary
   (`<dict>/defs.pack`) next to its search index (`<dict>/index.bin`); the
   HTML that Alfred previews is generated on demand for the few results
   shown and cached under `cache/`, in a folder per version of the pack, so a
   re-import never changes a page already shown. Pruning removes pages unused
   for two days, then trims toward 50 MB while keeping pages used in the last
   minute. Definition pages embed the workflow's
   `dict-entry.css` when present. Lookup refreshes a cached page when its
   definition or stylesheet changes.

 - A damaged search index is rebuilt from its pack. A damaged pack cannot be:
   lookup says so, `.dict-import` offers the dictionary for re-import, and the
   built-in dictionary and thesaurus are imported again automatically.

### Building and upgrading without re-importing
You need only Rust (`rustup`, version pinned in `bd/rust-toolchain.toml`) and the Xcode Command Line Tools (on an Intel Mac,
also `rustup target add aarch64-apple-darwin`). `./build.sh`
makes `Better Dictionaries.arm64.alfredworkflow` with the arm64 `bd` and
`lookup.alfredui/`. Each release also publishes the workflow's `.sha256`.

To upgrade an installed workflow without a checkout, unzip the new
`.alfredworkflow` and run its `bd`: `bd upgrade <unzipped folder> <installed
workflow folder>` (quit Alfred Preferences first).

Re-importing a newer `.alfredworkflow` over an installed one loses the
per-dictionary keywords/hotkeys. To upgrade in place instead, quit Alfred
Preferences and run `./upgrade.sh` from a checkout of this repo (pass the
workflow folder if it isn't found automatically). Your imported
dictionaries, keywords and hotkeys are kept, and no re-import from the
macOS dictionary files is needed.

It builds `bd`, installs the lookup UI, and patches `info.plist.orig` before
the live `info.plist`. Existing stock lookup and dictionary search filters
become keywords that launch the UI. If you are upgrading from the old
Meilisearch layout, it builds the search index from your existing dictionaries,
then deletes the old Meilisearch server and database and any leftover Python/`uv` files
(`--keep-backup` keeps the database; `--no-migrate` lets the first `lookup`
do the conversion in the background, still honouring `--keep-backup`).
Migration imports the readable old HTML pages, logs page read errors in
`import.log` and keeps the source folder if any page was skipped. A directory
listing error stops conversion of that dictionary. Legacy server cleanup
signals only a process verified against this workflow's executable and
database path. `upgrade.sh` refuses while the previous version is still
converting your dictionaries. `upgrade.sh` only touches a folder holding the Better Dictionaries workflow,
and an edited `dict-entry.css` is kept as `dict-entry.css.pre-<version>`
(`-2`, `-3`, … when an earlier backup with other contents has that name).
