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

Rune is pinned to one revision in `Cargo.toml` and in the manifests of two crates. Moving to another revision means running
every check below again.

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

## Diagnostics

Numbers about how scout runs, to judge it by after a week of use. They are off. This line in scout.conf turns them on for windows,
file dialogs and the service, which all read that file:

```
set diagnostics true
```

With home-manager it is `programs.scout.settings.diagnostics = true;`. Scout reads it when it starts. A service that is running
has to end first, which it does after ten minutes without a window.

`scout --diagnostics` sums up the last 7 days, and `scout --diagnostics=14` up to 14.

What is recorded:

- each minute: processor time, memory, swap, pictures drawn, and what draws each window: the graphics card or the processor
- when that changes, and the problems with drawing that Rune reports, by their fixed names
- each time the UI thread is busy for more than 100 ms without a break, and with which part of its work
- how long folders and previews take until they can be drawn, how many fail, and how many the user doesn't wait for
- how many files were copied, trashed, renamed, opened and so on, as counts of operations that worked, failed or were cancelled
- when each process started, its build, and how it ended

Nothing else gets in: no paths, file names, keys, typed text or error messages. The code that records takes only numbers and words
that are fixed in the program.

The records are in `~/.local/state/scout/diagnostics` (`$XDG_STATE_HOME`), one file for each process and day, which only the user
can read. They never leave the computer. Every scout that starts or records removes files before they are 14 days old, and the
oldest ones past 32 MiB, also once the option is off. If no scout runs any more, delete the folder by hand. scout.log and crash
reports stay as they are.

What the numbers can't tell:

- **A session that broke off** left no end. That can be a kill, too little memory, the display going away, or a power loss. If the
  computer went on, as later records of the same start show, the summary says so, but not which of the others it was.
- **A crash or a request to end** (SIGTERM, as when the user logs out) is recorded as such. In these sessions, and in those that
  broke off, the counts of the last minute are missing. Single stalls and drawing problems are written at once.
- Processor time is of scout alone, without pdftoppm, ffmpegthumbnailer and programs it opened. Battery use isn't measured.
- Memory is what the process has in RAM (RSS), with libraries that other programs share. Memory of the graphics card isn't in it.
- Waits end when there is something to draw, not when it is on the screen. What drawing adds shows up as a stall if it is long.
- Times don't include sleep: their clock stops with the computer.
- Rune repeats a problem with drawing only so often, so those counts are "at least".
- The service draws its windows with the processor on purpose. That is no fallback.
- The first pictures of every window are drawn by the processor. Going from there to the graphics card is normal.

## Rules of this code

- `../CLAUDE.md` holds for it too: the invariants, and that tests stay in their temp folders.
- `unsafe` is denied, apart from small modules that say why they are safe.
- File names may be any bytes: paths are `PathBuf`, and names become text only to be shown.
- Nothing slow runs on the interface's thread.
- Moving the cursor may be batched (`Tx::live_only`). Everything else that reads or changes it calls `settle` first.
