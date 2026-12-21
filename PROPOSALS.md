# Structural improvement proposals

Reviewed: `main` at `a89d63e`, 2026-12-21. No code was changed. `OPEN_ISSUES.md` is in the parent folder; its items are cited by number (B2, C10) and not repeated.

**Measured** means I ran it, either on the current code or on a scratch copy with the change applied. **Estimated** means reasoned from a measurement but not built. Machine: M1 Pro, 10 cores, macOS 27.3, Rust 1.100.1, Alfred 6.0.6.

## Summary, most valuable first

| # | Proposal | Parameter | Baseline → expected | Effort / risk | Build it? |
|---|---|---|---|---|---|
| 1 | Remove AppleScript | `osascript` calls in a first-run setup | 31 → 0 (baseline Measured, target by design) | 0.5–1 day / low | **Yes** |
| 2 | Call `bd` directly from Alfred, without the second shell | Time per lookup, shell included | 14.6 → 8.4 ms (Measured) | 1–2 h / low | **Yes** |
| 3 | Repair and slim the preview pane bundle | `.alfredworkflow` size | 8.66 → 3.25 MB, with #4 and #5 (Measured) | 2–3 h / low-medium | **Yes** |
| 4 | Drop the `regex` crate | `bd` size | 3.33 → 2.23 MB (Measured) | 1 h / low | **Yes** |
| 5 | Set `opt-level = "s"` | `bd` size, with #4 | 2.23 → 1.96 MB (Measured) | 5 min / low | **Yes** |
| 6 | Run tests in the dev profile | Test rebuild after an edit | 28.8 → 1.0 s (Measured) | 15 min / low | **Yes** |
| 7 | Delete clutter | Working folder size | about 1.0 GB → about 40 MB (Estimated) | 15 min / low | **Yes** |
| 8 | Fewer macOS CI jobs | macOS runners needed per push | 3 → 1 (by design) | 1–2 h / low | **Yes** |
| 9 | Compress definitions in blocks | `defs.pack`, both dictionaries | 91 → about 35 MB (Estimated) | 1–2 days / medium | **Yes**, after 1–8 |
| 10 | Free memory during import | Peak memory footprint | 377–470 → 284–289 MB (Measured) | 1–2 h / low | **Yes** |
| 11 | Split `query::search`, small tidying | Longest function | 217 → under 80 lines (target) | 0.5 day / low | Maybe |
| 12 | Write our own preview pane | Pane size on disk | 6.4 MB → under 0.5 MB (Estimated) | 2–4 days / medium | Maybe |

**Needs attention first: CI on `main` is red and 0.10.0 has not been released.** This is not a code failure. GitHub never assigned a macOS runner to the two macOS jobs, and they were cancelled after 15 minutes (run 50897857067: "The job was not acquired by Runner"). The Linux jobs passed. Re-run it; #8 makes a repeat less likely.

## Baselines

| What | Value (Measured) |
|---|---|
| Clean release build / rebuild after an edit | 29.2 s / 19–20 s |
| Clean debug build / rebuild | 7.8 s / about 1 s |
| Tests in release: clean build / rebuild / run | 36.0 / 28.8 / 2.4 s |
| Packages in `Cargo.lock` | 117, including `bd`; no unused direct dependencies (`cargo machete`) |
| `bd` binary | 3.33 MB |
| Packaged workflow | 8.66 MB zipped, 28.1 MB unpacked (pane 24.5 MB, `bd` 3.3 MB, `icon.png` 0.25 MB) |
| Installed data folder (still on `bd` 0.9.0) | 113 MB |
| The same data built by 0.10.0 | 132 MB (NOAD pack 79 + index 37; thesaurus 12 + 4) |
| `bd lookup`, median by query | 5.6–8.4 ms, 6–11 MB peak RSS |
| Import of both dictionaries | 4.3–5.0 s on a quiet machine, 470–490 MB peak RSS |
| Preview pane process | 29 MB footprint |

Lookup medians moved by about ±1 ms between runs, so I treat smaller differences as no change.

---

## 1. Remove AppleScript: Yes

There are only two uses in the repo, and neither controls another app:

| Where | What you see |
|---|---|
| `bd/src/ui.rs:25` (`display notification`) | Notification banners. macOS files them under **Script Editor**, so any permission request names Script Editor, and clicking a banner opens it. |
| `info.plist:540` (`display alert`) | The "Do you really want to delete…" dialog from `.dict-factory-reset`. |

**Which pop-up is the one you hate?** Most likely the banners. One first-run setup calls `osascript` 31 times in about 4 seconds: 28 of those are progress messages such as "12% [ETA 00:00] carnivorous". On this Mac, Script Editor's notification entry has no recorded authorisation, while Alfred's does. That fits a permission request that was never answered, but the format is undocumented, so I can't confirm it.

**It is not the "wants to control" Automation prompt.** Nothing here contains `tell application`, and I found no AppleScript in the pane's source or its `AlfredSwift` library, or in the strings of its main program.

**What changes**
- **Background work (setup, upgrade):** delete the `osascript` call. `lookup` already shows "Setting up…" and "Upgrading…" rows that refresh themselves (`lookup.rs:352`, `lookup.rs:462`). Put the text of `progress.txt`, which `ui::notify` already writes, in the row's subtitle. The row at `lookup.rs:445` says "progress is in the notifications" and needs new wording.
- **Import and reset results:** have `bd` print one result line and send it to Alfred's own Post Notification object. Import already has one (`6E224CAA`), but it is hard-coded to "Dictionary Imported!" and isn't set to depend on the result, so a failed import probably shows success too. Reset needs one added.
- **Reset confirmation:** replace the dialog with two rows inside Alfred, "Cancel" and "Delete all imported dictionaries".
- **Existing installs:** `upgrade` only patches scripts (`pkg.rs:379`), so it must also add the new objects, as `add_text_view` does. `reset::has_required_graph` (`reset.rs:122`) expects the current reset objects and must accept the new ones.

**Does it really avoid the prompt?** Yes for Script Editor, since nothing would run `osascript`. Alfred appears to be authorised already on this Mac. On a new Mac, Alfred may ask once in its own name.

**Existing tools considered**
- [Notificator](https://github.com/vitorgalvao/notificator) (Unlicense): builds a small app per workflow, which asks for its own permission. No.
- `terminal-notifier`: another bundled app with its own identity. No.
- Alfred's [Dialog Conditional](https://www.alfredapp.com/help/workflows/utilities/dialog/): no AppleScript, but still a pop-up dialog. Fallback only.

**The pane can show pop-ups of its own, which are not AppleScript:**
- "Alfred Restart Required", if Alfred's preview setting is off. `setup.sh` turns it on first.
- A Sparkle "update available" window. Accepting that update would also replace our Alfred 6 patch. #3 turns the check off.

## 2. Call `bd` directly from Alfred: Yes

**What changes.** Each lookup starts two shells: Alfred runs `./lookup.sh "$1"` in bash (`info.plist:364`), and that script starts bash again. Put the script body in the Alfred object instead:

```bash
[ -e .setup-done ] || { ./setup.sh >/dev/null 2>&1 && touch .setup-done; }
exec ./bd lookup "$1"
```

Move the quarantine step from `lookup.sh` into `setup.sh`. Do the same for `search.sh`, including the script text that `import.rs:86` generates. That text also runs `open -g` on every keystroke, without `lookup`'s 5-second limit.

- **Improvement:** 14.6 → 8.4 ms per lookup, 43% less (Measured with `bash -c`, as I understand Alfred runs it; not timed inside Alfred). This is larger than any gain I found in the Rust code.
- **Risk:** low. `upgrade` already patches script text, but per-dictionary search objects have generated IDs and need their own patch. Keep `lookup.sh` and `search.sh` for one version.
- **Opinion:** the best speed gain for the effort.

## 3. Repair and slim the preview pane bundle: Yes

**The bundle is damaged as shipped.** The upstream zip contains no symlinks, so the Sparkle framework is stored three times and `codesign --verify --deep` fails ("a sealed resource is missing or invalid"). The installed copy fails the same check. It still runs.

**What changes** in `build.sh`, after the download:

| Step | On disk | Zipped |
|---|---|---|
| Today | 24.5 MB | 6.90 MB |
| Restore the framework's symlinks | 18.5 MB | 5.20 MB |
| Keep only the arm64 code | 9.6 MB | 2.65 MB |
| Strip symbols | 6.4 MB | 2.11 MB |

All Measured. Then set `SUEnableAutomaticChecks` to false and re-sign the whole bundle, not just the main program (`build.sh:31`). Add `-y` to the `zip` call at `build.sh:36`, or the symlinks are lost again.

- **Improvement:** with #4 and #5, the workflow goes from 8.66 to 3.25 MB zipped and from 28.1 to 8.6 MB unpacked (Measured).
- **RAM:** no change expected.
- **Risk:** low to medium. The slimmed copy passes strict signature checks, but I did not launch it. Alfred's import must also preserve symlinks, which I did not test. Try one real import first.

## 4. Drop the `regex` crate: Yes

**What changes.** Two simple patterns use it: `d:title="…"` (`pack.rs:20`) and `<body>…</body>` (`migrate.rs:19`). Plain string searches replace them in about 15 lines, and four packages leave the build.

- **Improvement:** `bd` 3.33 → 2.23 MB, 33% smaller (Measured).
- **Evidence:** all 237 tests pass. With #5 also applied, both NOAD files came out byte-identical.
- **Build time:** a clean build took 21.5 s against 29.2 s, but some packages were already compiled, so the true saving is smaller.

## 5. Set `opt-level = "s"`: Yes

**What changes.** One line in `bd/Cargo.toml`, under `[profile.release]`.

- **Improvement:** `bd` 2.23 → 1.96 MB on top of #4, and the rebuild 18.9 → 14.7 s (Measured).
- **Speed:** no lookup or import change beyond noise.
- **Not `"z"`:** it is smaller still, but imports took 6.8–10.4 s.

**Alternative if build time matters more:** `lto = "thin"` with `codegen-units = 16` rebuilds in 6.1 s instead of 20.3 s, but `bd` grows to 3.91 MB (Measured, without #4). I would keep the current settings for releases.

## 6. Run tests in the dev profile: Yes

**What changes.** Use `cargo test --locked` in place of `cargo test --release --locked` in `CLAUDE.md:14-15` and `build.yml:69`. The release settings make every test build slow.

- **Improvement:** rebuild after an edit 28.8 → 1.0 s; clean build 36.0 → 9.4 s (Measured).
- **Cost:** the tests themselves take 6.3 s instead of 2.4 s.
- **Bonus:** debug builds also catch integer overflow. The CI build job still compiles and smoke-tests the release binary.

## 7. Delete clutter: Yes

I checked each item against `info.plist`, the scripts, `build.sh`, `pkg.rs` and CI.

| Item | Size | Status | Action |
|---|---|---|---|
| `bd/target/` | 947 MB | ignored | Delete; it is rebuilt when needed |
| `wfbuild/`, `*.alfredworkflow` | 36 MB | ignored, built 20 Dec, out of date | Delete |
| `.idea/.DS_Store` | 6 KB | **tracked**, unused | `git rm`; add `.idea` to `.gitignore` |
| `images/added-triggers.png` | 120 KB | **tracked**, no references | `git rm` |
| `.claude/worktrees/` | 0 | empty | Delete |
| `../loop-state/` | 1.0 MB | old review notes, cited by `OPEN_ISSUES.md` | Archive, then delete |
| `../OPEN_ISSUES.md` | 10 KB | useful, but not in git | Move into the repo; A2 needs updating |
| `.gitignore`: `*.pyc`, `__pycache__`, `*.spec`, `dist`, `build`, `jq` | – | from the Python version | Remove these lines |
| `info.plist*.pre-0.8.1` … `pre-0.9.0` in the installed workflow | 8 files, about 240 KB | old upgrade backups | Delete once you are happy with 0.10.0 |

**Keep:** `AlfredExtraPane.app` (otherwise downloaded again), the other three images (used in the README), and `../.remember` (written by a Claude plugin that is still active).

**Quit two leftover panes first.** Copies started from `repo/` and `repo/wfbuild/` on 19 and 20 December are still running beside the installed one. They use 43 MB (Measured) and probably draw duplicate previews. I left them running.

**Stop it growing back:** `build.sh:12` and `upgrade.sh:7` force `bd/target`, while your global Cargo setting uses `~/.cargo-target` (8.5 GB, shared by all projects). Using one location avoids building everything twice.

**Not worth it:** rewriting git history to drop the old 7 MB server binary. `.git` is only 13 MB, and a rewrite breaks existing clones and tags.

## 8. Fewer macOS CI jobs: Yes

**What changes.** `build.yml` asks for three macOS runners: lint, test and build. Combine them into one macOS job that runs clippy, the tests, `build.sh` and the smoke test. Keep the Linux jobs as they are.

- **Improvement:** macOS runners per push 3 → 1. There is less to wait for, and dependencies compile in one place.
- **Also add** a small made-up dictionary so the smoke test runs a real search (C10).
- **Trade-off:** a macOS lint failure no longer shows separately from a test failure.

## 9. Compress definitions in blocks: Yes, after 1–8

**What changes.** Each definition is compressed alone (`pack.rs:52`), so the markup they share is stored 127,000 times. Group neighbouring definitions into blocks of about 64 KB and record each one's position within its block.

| Method (Measured outside `bd`, with Python's zlib/zstd) | NOAD | Thesaurus |
|---|---|---|
| Today | 79.0 MB | 12.2 MB |
| 16 KB blocks | about 36 MB | 7.6 MB |
| **64 KB blocks** | **about 29 MB** | **6.3 MB** |
| zstd with a shared 112 KB dictionary | about 27 MB | 5.6 MB |

NOAD figures are scaled up from one eighth of its entries.

- **Improvement:** data folder 132 → about 76 MB (Estimated).
- **Lookup cost:** unpacking a 64 KB block takes 44 µs against 7 µs for one entry (Measured with C zlib). For 9 rows I expect under 1 ms extra (Estimated).
- **Why not zstd:** slightly smaller, but it adds a C library. So does a shared dictionary with `flate2`.
- **Risk:** medium. The pack and index formats both change, so every user gets one automatic rebuild, and `reindex_from_pack` must read both formats.
- **Do B1 at the same time:** it needs a format change too.

## 10. Free memory during import: Yes

**What changes.** `build_and_publish` keeps every definition in memory until the end (`pack.rs:325`). Take them in owned batches so each is freed once packed, and memory-map `Body.data` instead of reading it whole (`appledict.rs:108`).

- **Improvement:** peak memory footprint 377–470 → 284–289 MB (Measured, three runs each). Output is byte-identical.
- **Caveat:** peak RSS, the figure the README quotes, barely moves (466–478 MB). Going much lower means reading the dictionary in a stream, which is a larger change for a 5-second job that runs rarely.

## 11. Code tidying: Maybe

The code is in good shape: clippy passes with warnings denied, and there are no unused direct dependencies. What is left is optional:
- Split `query::search`, which is 217 lines (next longest: `cli::execute`, 113), into one function per ranking tier. Do this with the B2/C9 ranking work, not before.
- Share the batch loop between `build_and_publish` and `reindex_from_pack` (C5) as part of #9.
- Replace `hmac` with about ten lines on top of `sha2`. This saves one direct dependency and little else.

**Opinion:** not worth a separate project.

## 12. Write our own preview pane: Maybe

**What exists.** I found no alternative to [AlfredExtraPane](https://github.com/mr-pennyworth/alfred-extra-pane). Alfred's Text View documents only plain text and Markdown, so it would lose the dictionary styling.

**Licence.** AlfredExtraPane has no licence file, and neither does `AlfredSwift`. Strictly, that gives no right to copy or modify the code, and we already ship a patched copy. Ask the author to add a licence. A replacement should be written from scratch.

**What it would be.** A small Swift app that listens for Alfred's `alfred.presssecretary` notification and shows the page in a web view. It would drop Sparkle, the bundled web server library, the Alfred 6 patch and the pane's own alerts.

- **Improvement:** 6.4 MB after #3 → under 0.5 MB (Estimated; a bare test app was 54 KB).
- **RAM:** little gain. The test app used 20 MB against 21–29 MB for the current pane, because WebKit accounts for most of it.
- **Opinion:** #3 gets most of the size benefit. Build this only if the author won't add a licence or the pane breaks on a future Alfred.

---

## Rejected

| Idea | Why not |
|---|---|
| Keep a background `bd` process for speed | Starting `bd` is only a few ms. A permanent process costs RAM and brings back what the Rust rewrite removed. |
| Replace `scraper` (HTML parser) | It brings in the most packages, but a hand-written parser could change what every entry displays. |
| `panic = "abort"` for a smaller binary | Lookup relies on `catch_unwind` to survive one bad entry. |
| Compress the search index | 37 → about 15 MB is possible (Measured with zstd), but lookups read it directly from disk and would slow down. |
| Remove the stored result lines (13 MB) | They are what makes lookups fast; #9 saves four times as much. |
| Shrink `icon.png` and the README images | Under 2 MB, and the images are not in the packaged workflow. |

## Suggested order

1. **Today:** re-run CI so 0.10.0 can be released. Quit the two leftover panes and delete the clutter (#7).
2. **0.10.1, small and safe:** #4, #5, #6, #8, #10.
3. **0.11.0, what you will notice:** #1 and #2 together, since both change `info.plist` and the upgrade code. Then #3, after a real import test.
4. **0.12.0, format change:** #9 with B1, so users rebuild only once.
5. **Later:** the B2/C9 ranking work with #11. Ask the pane's author about a licence before deciding on #12.

## Not verified

- Which pop-up you actually see. I did not trigger any on your screen.
- Anything inside Alfred: timings came from the command line, and no changed workflow was imported.
- That the slimmed pane launches and shows previews.
- That Alfred carries on to "Dictionary Imported!" after a failed import.
