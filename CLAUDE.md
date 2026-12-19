# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## What this is

An Alfred workflow ("Better Dictionaries") for searching macOS dictionaries. This fork replaces the upstream Python + Meilisearch backend with `bd`, a single native Rust binary in `bd/`. The workflow itself is only `bd`, four tiny shell scripts, `info.plist`, and the bundled `AlfredExtraPane.app` (live preview pane). Apple Silicon only.

The git repo is this directory (`alfred-better-dictionaries/`); its parent folder is not a repo.

## Commands

```bash
cd bd && cargo test --release --locked          # all tests (what CI runs)
cd bd && cargo test --release <name>            # single test, e.g. cargo test --release run_away
cd bd && cargo fmt --check && cargo clippy --locked --all-targets -- -D warnings   # CI lint job
cd bd && cargo deny --locked check              # advisories/licenses/sources (CI job; config in bd/deny.toml)
shellcheck ./*.sh                               # CI shellcheck job
./build.sh                                      # release bd + "Better Dictionaries.arm64.alfredworkflow"
./upgrade.sh [workflow folder] [--no-migrate] [--keep-backup]   # patch the installed workflow in place
```

CI (`.github/workflows/build.yml`, also `workflow_dispatch`): `lint` (fmt + clippy, warnings denied), `test` (ubuntu + macOS), `deny` (cargo-deny) and `shellcheck` run in parallel; `build` (macOS) needs all four, runs `build.sh`, smoke-tests the packaged workflow and uploads it. `release` runs only on pushes to the default branch, needs `build`, and publishes a GitHub release tagged with the `info.plist` version at the exact commit; it skips with a notice (never overwrites) if that release or tag already exists, so bump the version for every release. `lint` also checks that `bd/Cargo.toml` and `info.plist` carry the same version. Third-party actions are pinned to commit SHAs (Dependabot updates them weekly, as well as cargo deps). `build.sh` pins AlfredExtraPane to a release URL plus SHA-256 and builds with `--locked`. Quit Alfred Preferences before `upgrade.sh`.

## Architecture

`bd` subcommands: `import`, `list-unimported`, `migrate`, `setup`, `search`, `lookup`, `text-view`, `factory-reset`, `package`, `upgrade`, `say-ipa`, `version`. The shell scripts are thin wrappers (`lookup.sh` → `bd lookup`, `search.sh` → `bd search`, `sayipa.sh` → `bd say-ipa`); each `cd`s to its own folder, and they also clear the Gatekeeper quarantine flag and run `setup.sh` once (marker files `.dequarantined`, `.setup-done`).

Modules in `bd/src` (`main.rs` is only the entry point):
- **CLI**: `cli.rs` parses arguments and dispatches subcommands; `env.rs` reads runtime paths/environment; `ui.rs` notifications, status file and log (`BD_QUIET=1` silences banners); `text.rs` shared text helpers.
- **Storage**: `store.rs` (`DataDir`, flock-based `Job` locks, dictionary registry); `dict.rs` dictionary metadata; `pack.rs` `defs.pack`; `index.rs` `index.bin` (mmap layout documented at the top).
- **Import pipeline**: `appledict.rs` parses Apple's `Body.data`; `item.rs` extracts title/forms/text and plain text; `import.rs` imports and reindexes; `setup.rs` first-run background import (`bd setup`); `migrate.rs` migrates the old Meilisearch layout; `reset.rs` factory reset; `jobs.rs` background job orchestration.
- **Search**: `query.rs` tiered ranking over the index; `lookup.rs` builds Alfred script-filter JSON, with `cache.rs` (rendered-page cache), `scope.rs` (`d:`/`t:` prefixes) and `retry.rs` (setup retry backoff).
- **Workflow editing**: `graph.rs` edits `info.plist` objects/connections; `pkg.rs` implements `package` and `upgrade`.
- **Speech**: `say.rs` IPA speech via Amazon Polly using the system `curl` (no TLS stack in `bd`).

Concurrency: every lock is a flock, so there are no PID files and a crashed process releases its locks automatically. Job locks (`setup.lock`, `migrate.lock`) are held by the job process itself; `<data>/<id>.lock` serialises writers of one dictionary; `imported.lock` guards the registry. Every writer (import, setup, migrate) holds `<data>/data.lock` shared for its whole run and factory reset takes it exclusively (non-blocking, so reset refuses rather than waits). All `info.plist` edits (import, upgrade, reset) hold `<workflow>/.info.plist.lock`, which lives beside the plist so processes with different data folders still exclude each other. Lock order: data → job → dictionary → registry → workflow. Factory reset only touches a folder directly inside Alfred's `Workflow Data`: it restores the plist first (so a failure deletes nothing), then deletes everything in the data folder except `*.lock` files, whose inodes other processes may hold.

Atomic writes go through `store::write_atomic_with` / `write_atomic` / `copy_atomic` (per-process temp name `<file>.<pid>.tmp`, removed on failure; `store::sibling` builds every derived name) and every plist is written by `graph::write_plist`. Don't add another temp-file-and-rename helper.

Data flow:
1. **Import** (`appledict.rs`, `item.rs`) → per dictionary, `defs.pack` (compressed source definitions) plus `index.bin` (memory-mapped index). No HTML is pre-rendered. A truncated `Body.data` (shorter than its header declares) is an error, never a partial import. Imports and reindexes hold the dictionary lock and build both files under temp names, then publish in `pack::PUBLISH` order: delete the old index, rename the pack, rename the index. Whatever step a crash stops at, `index.bin` is either missing (rebuilt from the pack) or pairs with `defs.pack`. `index.bin` also records the pack's byte length (`pack::open_paired`). The inflected forms indexed are every `.infg .inf` (present and past groups), so bump `index::MAGIC` whenever what the index holds changes: older indexes are then rebuilt from their packs on the next lookup.
2. **Query** (`query.rs`) runs over the mmap'd index with tiered ranking (exact title → inflected form → title prefix → title words → sub-phrase of the query → typos → definition words). The tier table is in the module doc; ties are deterministic (shorter title, then dictionary order; in the typo tier, fewer edits come before title length).
3. **Lookup output** (`lookup.rs`) combines dictionary + thesaurus as one search (`d:`/`t:` scope prefixes; on equal tier and title length, dictionaries rank before thesauri). Each shown result's HTML is rendered on demand into `cache/` (pruned after a week unused; a cached page is reused only if its bytes are exactly the page for the current definition). A definition whose `d:title` doesn't match the index entry (a lookup that opened the old index while a re-import published) is shown as "Definition unavailable" and never cached. Titles are stored as the XML writes them (`Q &amp; A`) and decoded for display (`text::unescape_entities`). `bd search` (each dictionary's own keyword) shares lookup's pairing check and background repair. Script filters always print JSON: a data folder that cannot be created, or a damaged `imported.json`, becomes a message row (`cli::script_filter`). `imported.json` that is malformed is reported, never treated as empty and overwritten.
4. **Workflow editing** (`graph.rs`) adds/removes per-dictionary keyword/hotkey objects in `info.plist` on import and factory reset. `pkg.rs` implements `package` (release-ready folder for `build.sh`; refuses an output folder that holds the checkout, or a non-empty one that is not an earlier build) and `upgrade` (in-place patch of an installed workflow, including migration from the old Meilisearch layout). Upgrade refuses a folder whose `bundleid` is not Better Dictionaries, installs the files and `bd` first and patches the plists last (so the plist never names scripts that are not installed), and keeps a user-edited `dict-entry.css` as `dict-entry.css.pre-<version>`. `--keep-backup` is remembered in `<data>/migrate.keep-backup` until a migration succeeds, so a deferred (`--no-migrate`) or retried migration keeps the old data too. Migration carries on past a dictionary that fails and reports all failures together.
5. `⌥↩` on a result runs `bd text-view <cached page>` (plain text, `item::plain_text`) into an Alfred Text View object; `bd upgrade` adds those two objects and the ⌥ connections to an installed plist (`pkg::add_text_view`).
6. First `lookup` auto-imports the built-in dictionary and thesaurus in the background (`bd setup`, guarded by `setup.lock`; failed retries back off 60 s × 2ⁿ up to 24 h, stored in `setup.tried`, but only once something is imported).

Runtime paths come from `alfred_workflow_data` (data dir) and `BD_WORKFLOW_DIR` (workflow dir); outside Alfred set both, e.g. `alfred_workflow_data=/tmp/wfdata BD_WORKFLOW_DIR=<wfbuild or installed workflow> bd/target/release/bd lookup "word"`.

## Things to know

- `wfbuild/` and `AlfredExtraPane.app` are build products/gitignored; `build.sh` regenerates `wfbuild/` via `bd package` and patches the pane's hard-coded Alfred 4 path to Alfred 6 (then re-signs).
- Version lives in `bd/Cargo.toml` and `info.plist`, and is quoted in the README ("Rebuilt in Rust" section); bump all together. Release tag = `info.plist` version.
- Search output is meant to be deterministic; the README documents benchmarks and ranking behavior, so update it with ranking or storage changes.
- Keep dependencies lean and `cargo deny` clean; `bd` deliberately has no Python, no server process, and no bundled TLS.
- Known residual races, accepted by design: a lookup that opened the old `index.bin` just before a re-import publishes reads the new pack and shows "Definition unavailable (try again)" for that one query; a lookup running during a factory reset may recreate small files (`setup.tried`, `cache/`) in the emptied folder, which only means setup's first retry window applies. Pairing is checked by publish order plus the recorded pack length, not a content hash, so a hand-copied old `index.bin` of identical pack length is not detected.
- `<workflow>/.info.plist.lock` is created in the installed workflow folder (and so in a synced Alfred preferences folder); it is empty and never exported by `bd package`.
