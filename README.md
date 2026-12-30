<div align="center">

<img src="icon.png" width="128" alt="">

# Better Dictionaries

**Fast search and live previews for the dictionaries built into macOS, right in Alfred.**

[![Latest release](https://img.shields.io/github/v/release/lightningdocfd/alfred-better-dictionaries?color=purple&label=release)](https://github.com/lightningdocfd/alfred-better-dictionaries/releases/latest)
[![Downloads](https://img.shields.io/github/downloads/lightningdocfd/alfred-better-dictionaries/total?color=purple&label=downloads)](https://github.com/lightningdocfd/alfred-better-dictionaries/releases/latest)
![Alfred 6](https://img.shields.io/badge/Alfred-6-5c1f87)
![Apple silicon](https://img.shields.io/badge/Apple%20silicon-only-555)

[**Download**](https://github.com/lightningdocfd/alfred-better-dictionaries/releases/latest) ·
[Getting started](#-getting-started) ·
[Performance](#-rebuilt-in-rust) ·
[Changelog](CHANGELOG.md)

<img src="images/lookup.png" width="720" alt="Searching for &quot;run away&quot;: results on the left, the full definition on the right">

</div>

## ✨ Features

- 📖 **One search, both books.** The built-in dictionary and thesaurus set themselves up.
- 👀 **Live previews.** The definition updates as you move through the results.
- 🔎 **Search by meaning.** Describe a word to find it.
- ✏️ **Forgives typos.** Swapped and wrong letters still find the word.
- 🗣️ **Pronunciation.** Press `⌘↩` to hear a word.
- ➕ **Your own dictionaries.** Add any compatible third-party one.
- ⚡ **Native and light.** A single Rust program: no Python and no search server.

### Don't know the word? Describe it

<img src="images/reverse-search.png" width="640" alt="Searching for &quot;large african animal&quot; lists giraffe first">

### Typos are fine

<img src="images/typo.png" width="640" alt="Searching for &quot;beleive&quot; finds &quot;believe&quot;">

### Just the thesaurus

<img src="images/thesaurus.png" width="640" alt="Searching for &quot;t: happy&quot; lists thesaurus entries only">

## 🚀 Getting started

1. [Download](https://github.com/lightningdocfd/alfred-better-dictionaries/releases/latest)
   the workflow and open it. You need Alfred 6 with the Powerpack, on Apple silicon.
2. Type `lookup`, a word, and press `↩`.

The first time, the workflow imports macOS's dictionary and thesaurus in a few seconds.
Both must be downloaded in Dictionary.app (Settings). If one is missing, the other is
imported and setup tries again later.

| Key | Does |
|---|---|
| `↑` `↓` or `⌘1` – `⌘9` | Select a result |
| `↩` | Open the definition in your browser |
| `⌘↩` | Hear the pronunciation |

| Type | Searches |
|---|---|
| `lookup happy` | Dictionary and thesaurus together |
| `lookup d: happy` | Dictionaries only (also `dict:` or `dictionary:`) |
| `lookup t: happy` | Apple's thesauri only (also `thes:` or `thesaurus:`) |

The prefixes work only after `lookup`. Third-party books, thesauri included, count as
dictionaries.

## ➕ Your own dictionaries

Type `.dict-import` and pick a dictionary installed on your Mac, such as one added in
Dictionary.app. It joins the `lookup` search and also gets its own keyword and hotkey,
which you can assign in the workflow editor.

After installing a new edition of a dictionary, remove the old one and pick the new one in
`.dict-import`; it replaces the old import.

`.dict-factory-reset` removes everything imported. It asks first, with **Cancel** as the
safe default, and the next `lookup` sets up the built-in books again.

## 🦀 Rebuilt in Rust

This fork replaces the original Python + Meilisearch backend with `bd`, a single native
Rust binary (v0.12.3, source in [`bd/`](bd/)).

Measured head-to-head against the original
([6829ce8](https://github.com/mr-pennyworth/alfred-better-dictionaries),
Python 3.14 + Meilisearch 1.6.1) on the New Oxford American Dictionary
(111,579 entries), on an Apple silicon Mac:

| | Original | `bd` 0.12.1 | |
|---|---|---|---|
| Import time | 47.3 s | **3.4 s** | ~14× faster |
| Disk per dictionary | 929 MB | **71 MB** | ~13× smaller |
| Peak memory during import | 1.13 GB | **0.47 GB** | ~2.4× less |
| Warm lookup (whole command, process start included) | 40–46 ms | **6.9–11 ms** | ~4–7× faster |
| First lookup after a fresh import | 56–198 ms (first call could return nothing) | **12 ms** | |
| Background processes | permanent Meilisearch server | temporary setup, repair and cleanup jobs | |
| Runtime dependencies | Python, venv, `uv`, Meilisearch, first-run download | **none** (pronunciation needs the internet) | |

The download is 1.2 MB, and both built-in books take about 84 MB once imported.

<details>
<summary><b>How these were measured</b></summary>

<br>

The `bd` figures are for 0.12.1 on an M1 Pro, started once the one-minute load average
fell to 5.9:

- **Import and memory:** median of five imports.
- **First lookup:** median of five fresh imports.
- **Warm lookup:** the range of the medians of 100 runs each of `run`, `set`, `law`,
  `run away`, `kick the bucket` and `beleive`. An empty process cost 3.2 ms.

`bd` searches the dictionary and thesaurus together, as the workflow does by default. The
original was measured on the dictionary alone, in an earlier session that was not
repeated. Its import time is a single run.

</details>

<details>
<summary><b>How results are ranked</b></summary>

<br>

1. The exact title. Where several differ only in punctuation, accents or capitals (*C*, *C++*),
   the one spelled as you typed it comes first, then one differing only in capitals.
2. Inflected forms (`ran` finds *run*).
3. Titles that start with your words, then titles containing them.
4. Parts of a longer query, the longer the better.
5. Typos, fewest edits first. A swap of neighbouring letters counts as one edit. The first
   letter must be right, unless the first two are swapped.
6. Words anywhere in the definition.

Among definition matches that hold every word, those whose first sense or synonyms hold
your query come first, then common words before names and places, then shorter entries.
The books take turns, so synonym lists cannot crowd out the dictionary. A thesaurus entry
with only some of the words comes last. The same search always gives the same order.

Full questions ("where do babies come from") still give only loose matches.

</details>

## 🔒 Privacy and safety

- **Your searches stay on your Mac.** The one exception is `⌘↩`, which sends the
  pronunciation text to Amazon Polly, using the public credentials of
  [ipa-reader.com](https://ipa-reader.com/). It stops working if that site changes.
- **Previews are inert.** Definition pages are rebuilt from an allowlist, so a
  dictionary's scripts, forms, frames and remote content never reach them.
- **The program is unsigned.** First-run setup removes the Gatekeeper quarantine flag from
  the workflow folder.

## ⬆️ Upgrading

Opening a newer `.alfredworkflow` over an installed one loses your per-dictionary keywords
and hotkeys. To keep them, upgrade in place. Quit Alfred Preferences, unzip the new
`.alfredworkflow`, and run its `bd`:

```bash
./bd upgrade <unzipped folder> <installed workflow folder>
```

From a checkout of this repository, run `./upgrade.sh` instead. Either way your imported
dictionaries are kept.

<details>
<summary><b>Upgrade details</b></summary>

<br>

- Stock lookup and dictionary filters become keywords that open the lookup window.
- The workflow's description and About text are replaced with the new release's.
- An edited `dict-entry.css` is kept as `dict-entry.css.pre-<version>`.
- Coming from the Meilisearch version, `bd` builds its index from your existing data, then
  deletes the old server, database and Python files. `--keep-backup` keeps the database, and
  one you kept that way on 0.9.0 or earlier stays too.
  `--no-migrate` leaves the conversion to the first `lookup`.
- Upgrade refuses a folder that is not this workflow. If an older version is still
  converting your dictionaries, run it again later.

</details>

## 🛠️ Building from source

You need Rust (`rustup`; the version is pinned in `bd/rust-toolchain.toml`) and the Xcode
Command Line Tools. On an Intel Mac, also run
`rustup target add aarch64-apple-darwin`.

```bash
./build.sh
```

This makes `Better Dictionaries.arm64.alfredworkflow`. Every release is published with a
`.sha256` checksum, after formatting, clippy, tests, dependency audit and shellcheck pass.

<details>
<summary><b>Good to know</b></summary>

<br>

- Each dictionary is stored as a compressed pack of definitions (`defs.pack`) and a
  memory-mapped search index (`index.bin`). Preview pages are made only for the results on
  screen, and the cache is pruned automatically.
- A damaged index is rebuilt from its pack. A damaged pack is reported: import it again
  with `.dict-import` (the built-in books are re-imported automatically).
- Accents on Latin and Greek letters are ignored, and ø ł æ œ ß match o l ae oe ss. In
  Cyrillic, stress marks are ignored and ё matches е, but letters such as й, ќ and ӧ are kept.
  Searching inside Chinese and Japanese definitions is limited.
- Earlier releases turned on an Alfred preference for their preview pane. To clear it:
  `defaults delete com.runningwithcrayons.Alfred experimental.presssecretary`

</details>

---

<div align="center">

Workflow design, UI and idea by
[mr-pennyworth](https://github.com/mr-pennyworth/alfred-better-dictionaries).

</div>
