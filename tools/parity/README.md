# Comparing the Qt and the Rust scout

`parity` gives two builds the same input and reports every difference. The first
program named is the reference.

| Command | Compares |
| --- | --- |
| `parity keys A B [SCRIPT...]` | the window's state after each key, and the files at the end |
| `parity fileops A B [LIST...]` | what file operations answer, and the trees they leave |
| `parity fileops --random SEED COUNT A B` | the same for made-up lists, one per seed |
| `parity treecmp A B` | two folders |

Exit status: 0 nothing differs, 1 something does, 2 the comparison could not be
made. `--verbose` prints A's answers, `--keep` keeps the folders both worked in.
`qtdump.cpp` and `dump.sh` are separate: they write `rust/golden`.

## Running it

```sh
cargo build --release --manifest-path tools/parity/Cargo.toml --target-dir "$OUT/parity"
nix develop -c bash -c 'cmake -S tools/parity/qt -B "$0" -G Ninja && cmake --build "$0" --target qtkeys qtfileops' "$OUT/qt"
nix develop -c "$OUT/parity/release/parity" keys "$OUT/qt/qtkeys" "path/to/scout --key-script" > /tmp/keys.log 2>&1; echo "exit=$?"
nix develop -c "$OUT/parity/release/parity" fileops "$OUT/qt/qtfileops" path/to/program > /tmp/fileops.log 2>&1; echo "exit=$?"
```

After changing anything here, run `PARITY=... selftest.sh qtkeys qtfileops`. It
compares Qt with itself, then with programs that lie a little, and fails unless
each lie is caught.

## Safety

Both programs run in a temporary folder, one after the other at the same path.
Landlock confines them: they can write only there (and in a folder in `/dev/shm`,
the other file system), and execute only themselves. `parity` checks this with a
probe file before each start, and the Qt programs refuse to run without it. The
environment is scrubbed: no display or session bus, and a home, config, state,
trash and `PATH` of its own. A program that is a wrapper script needs
`--allow-exec` for what it starts.

A program started through `parity` also gets:

- `SCOUT_PARITY_ROOT`: the folder it works in.
- `TZ=UTC`, `LC_ALL=C.UTF-8`, `TERMINAL=foot`, `EDITOR=nvim`. `foot` and `nvim`
  exist on `PATH`, but can't be run.

## File operations: what lane C1 implements

`PROGRAM OPERATIONS.json TRASH`. The file is an array. Apply its operations in
order, wait for each to end, and print one line of JSON after each. Paths are
absolute. `TRASH` is an absolute path that may not exist yet; use it instead of
the user's trash. Exit with 0 even if operations fail.

```json
{"op": "copy", "sources": ["/w/a", "/w/b"], "into": "/w/to"}
{"op": "move", "sources": ["/w/a"], "into": "/w/to", "cancel_at_bytes": 5000000}
{"op": "link", "sources": ["/w/a"], "into": "/w/to"}
{"op": "trash", "sources": ["/w/a"]}
{"op": "delete", "sources": ["/w/a"]}
{"op": "restore", "moves": [["/w/trash/files/a", "/w/a"]]}
{"op": "rename_all", "renames": [["/w/a", "/w/b"], ["/w/b", "/w/a"]]}
```

These are the variants of `fileops::Job`, plus `rename_all`. `cancel_at_bytes`
means: call `cancel()` once `done_bytes` has reached that number. Poll at least
every millisecond.

```json
{"state": "failed", "errors": ["/w/a: No such file or directory"], "created": ["/w/to/b"], "moved": [["/w/b", "/w/to/b"]]}
```

`state` is `done`, `failed` or `cancelled`; the rest are the fields of
`Progress`. For `rename_all`, `moved` holds the applied pairs, `created` is empty,
and `state` is `failed` if there are errors. `errors` is compared without regard
to order, since folders list their entries in none. Two things that are random in
Qt are ignored: the digits in `.scout-partial-…`, and the inode number Qt adds to
a name that is taken in the trash (`note.txt-82462217`).

Lists in `fileops/` use `files/…`, `other/…` (another file system) and
`trash/…` instead of absolute paths. A `tree` entry is one of:

```json
{"path": "files/a.txt", "text": "content", "mode": "0600", "modified": 1500000000}
{"path": "files/big", "bytes": 5000000}
{"path": "files/folder/"}
{"path": "files/link", "link": "a.txt"}
{"path": "files/pair", "same_as": "files/a.txt"}
{"path": "files/pipe", "pipe": true}
```

`%ff` in a path is that byte. Without `modified`, times are fixed and a minute
apart.

Not covered: a full disk, files that appear during a copy, trashing from another
file system (Qt would use a trash there, outside the workspace), and the source
paths themselves not being UTF-8, which Qt can't express.

## Keys: what the app lane implements

`scout --key-script STEPS.json [PATH]`. Start as `scout [PATH]` would, config and
saved session included, but show no window, start no program and write no log.
Print the state as one line of JSON at startup and after each step, then close
the window the usual way, so that the session is saved, and exit with 0.

`STEPS.json` is an array of steps:

- `{"keys": "gg<C-d>"}`: these keys, in the notation of `map` in scout.conf
  (`KeyMap::parseSequence`). Send each through the handler a real key press
  reaches, prompts included.
- `{"editor": ["one", "two"]}`: the editor for a bulk rename is done. The last
  two arguments of the last program launched are the names file and the done file.
  Write these lines to the first, each with a line break, then `0` to the second.

A step is over when nothing is running (listing, finder walk, tasks, timers that
change the state) and the state has held still long enough for the folder
watcher to report what the step changed. The Qt program waits for 150 ms. The
which-key delay doesn't count: the popup isn't in the state.

Exactly these fields, in any order:

| Field | Meaning |
| --- | --- |
| `folder` | the current folder, absolute |
| `cursor` | name under the cursor, `null` in an empty folder |
| `marks` | marked paths, absolute, in any order |
| `tabs` | each tab's folder |
| `active_tab` | from 0 |
| `mode` | `normal`, `visual`, `confirm` (y/N questions), `palette` (command palette, find and open-with), `prompt` and the label the bar shows (`prompt rename`, `prompt create`, `prompt filter`, `prompt /`, `prompt ?`), `tasks`, `keymap`, or `closed` once the window is closed |
| `prompt` | text in the prompt or palette, `null` when there is none or it is a question |
| `message` | the last message in the status bar. It must not time out here |
| `status` | the other texts in the status bar, left to right: permissions, size, time, link target, then marks, clipboard, sort, `hidden`, filter, tasks, actions, pending keys, position. The VISUAL badge and drag chip are left out |
| `names` | every name in the current folder's list, in order, after filtering and hiding, scrolled out of view or not |
| `undo_depth` | how many steps `uu` can take back |
| `launched` | every program scout would have started so far, as `[program, arguments...]`. A new window's program is `scout`. A file handed to the desktop is `["open-url", URL]` |

Names that aren't UTF-8 have U+FFFD where a byte is invalid. Lay the window out
so that exactly 20 rows fit, since `Ctrl-d` and `PageDown` move by what fits.
`launcher::set_filter` sees every launch and can refuse it.

`parity` replaces times that fall in the run with `(now)`, and random names below
`TMPDIR` with `*`.

A script in `keys/` starts from the files in `keys/tree.json` and may add
`tree`, `config` (the text of scout.conf) and `open` (a path below home; without
it scout restores its session). Every step must change the state in program A, so
that a script can't pass by doing nothing. Write `{"keys": "x", "same": true}`
where nothing should change.

## treecmp

Compares names as bytes, types, permission bits, modification times to the
nanosecond, sizes, contents, link targets, and which names are hard links of each
other. It doesn't compare owners, extended attributes, or access, change and birth
times. With `--since-a SECONDS --since-b SECONDS`, times from then on count as
"during the run" and equal each other, and so do the dates in trash info files.
