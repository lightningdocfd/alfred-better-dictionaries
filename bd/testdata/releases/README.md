# Data folders written by earlier releases

Each version folder holds what that release left in the data folder after `bd import` of
`MadeUp.dictionary` here (and, for 0.9.0, one preview page from `bd lookup glimmerwick`).
`bd/tests/commands.rs` reads them with the current `bd`. Do not regenerate them with current code.

They were written by `bd` built on Linux from the release's tag (the released binaries are arm64
macOS only). `MadeUp.dictionary` is a frozen copy of what `.github/fixtures/make_dictionary.py`
wrote then. To add a release, build its tag, run `bd import` on the bundle with `BD_WORKFLOW_DIR`
holding that tag's `info.plist` and an empty `alfred_workflow_data`, and copy `imported.json` and
the dictionary's `defs.pack` and `index.bin`.
