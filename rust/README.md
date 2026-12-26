# scout on Rune

The Rust version of scout, drawn by [Rune](https://github.com/anomalyco/rune) instead of Qt. It has the same keys, commands,
`scout.conf`, command line, D-Bus names and state file. The Qt version in `../src` is the reference until this one replaces it;
[differences.md](differences.md) lists where they differ.

| Crate | Holds |
| --- | --- |
| `scout-core` | file operations, trash, undo, listing, keys, commands, config, starting programs, log and report. No Rune. |
| `scout-preview` | loading images, PDFs, archives, video frames and highlighted text |
| `scout-service` | the file chooser portal and `org.freedesktop.FileManager1` over D-Bus. No Rune. |
| `scout-app` | the window, the dialogs and the `scout` program |

Rune is pinned to one revision in `Cargo.toml`, and `vendor/` holds one patched crate of it. Moving to another revision
means running every check below again.

## Checks

```sh
# From the repository's root:
nix build .#scout-rune      # builds the package and runs the tests
nix develop .#rune -c just rust-check
nix develop .#rune -c just rust-test
nix develop .#rune -c rust/check-parity.sh  # every test of the Qt version has its counterpart here (parity.tsv)
```

Rune loads its libraries at runtime. The `rune` shell sets `LD_LIBRARY_PATH` for runs outside the package.

From the repository root, run `burst run --cloud -- just rust-test` to test in a disposable Modal VM. `../burst.toml` selects the `rune` shell.

- `../tools/parity` gives both versions the same keys and file operations, written or random, and compares the results.
- `golden/` holds answers of the Qt version that the tests compare with. `../tools/parity/dump.sh` writes them.
- `../tools/harness` drives the packaged program in a headless compositor, as it does the Qt version.

## Rules of this code

- `../CLAUDE.md` holds for it too: the invariants, and that tests stay in their temp folders.
- `unsafe` is denied, apart from small modules that say why they are safe.
- File names may be any bytes: paths are `PathBuf`, and names become text only to be shown.
- Nothing slow runs on the interface's thread.
- Moving the cursor may be batched (`Tx::live_only`). Everything else that reads or changes it calls `settle` first.
