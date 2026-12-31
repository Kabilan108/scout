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

Both programs run in a temporary folder, one after the other at the same path,
with a home, config, state, trash and `PATH` of their own.

- Bubblewrap gives them a file system that holds nothing else: that folder, one
  in `/dev/shm` (the other file system), and read-only `/nix/store` and `/etc`.
  The user's files, the session bus and the compositor aren't there, so they
  can't be changed or connected to. There is no network either.
- Landlock lets them write only in those two folders, and execute only
  themselves, the preview helpers and the fixture's own `~/bin`.
- `parity` checks both before each start, and the Qt programs refuse to run
  without them.

`bwrap` comes from `PATH`, or nix builds it. A program that is a wrapper script
needs `--allow-exec` for what it starts.

A program started through `parity` also gets:

- `SCOUT_PARITY_ROOT`: the folder it works in.
- `TZ=UTC`, `LC_ALL=C.UTF-8`, `TERMINAL=foot`, `EDITOR=nvim`. `foot` and `nvim`
  exist on `PATH`, but can't be run. `pdftoppm` and `pdfinfo` do run.

## File operations: what the Rust side implements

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
to order, since folders list their entries in none. The random digits in
`.scout-partial-…` and `.scout-rename-…` are ignored. Files left under such names
are matched by what they hold.

Two differences that `../../rust/differences.md` lists are accepted, each by an
exact rule. A move lists what it moved in the order of its sources in the Rust
version, while Qt lists what stayed on its disk first (`grouped` in
`src/fileops.rs`). And `qtfileops` removes the empty folders that Qt made for
something it then couldn't restore, or later operations would start from different
files. Anything else counts as a difference.

An operation with `cancel_at_bytes` has to end as `cancelled` in both. If one
finished first, the whole list is tried again, and after three tries it counts as
broken: nothing was compared.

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

Random lists also cancel copies halfway, swap names, and include unreadable
entries, pipes, hard links and symlinked target folders. Every fourth has names
that aren't UTF-8 inside a folder, and then no copies: Qt can't copy those.

Not covered: a full disk, files that appear during a copy, trashing from another
file system (Qt would use a trash there, outside the workspace), and the source
paths themselves not being UTF-8, which Qt can't express.

## Keys: what the Rust side implements

`scout --key-script STEPS.json [PATH]`. Start as `scout [PATH]` would, config and
saved session included, but show no window, start no program and write no log.
Print the state as one line of JSON at startup and after each step, then close
the window the usual way, so that the session is saved, and exit with 0.

`STEPS.json` is an array of steps:

- `{"keys": "gg<C-d>"}`: these keys, in the notation of `map` in scout.conf
  (`KeyMap::parseSequence`). Send each to whatever has the focus, the way a real
  key press arrives.
- `{"menu": true}`: a right click on the row under the cursor. Later keys go to
  the menu until it closes.
- `{"editor": ["one", "two"]}`: the editor for a bulk rename is done. The last
  two arguments of the last program launched are the names file and the done file.
  Write these lines to the first, each with a line break, then `0` to the second.

A step is over when nothing that can change the state is running, and the state
has held still long enough for the folder watcher to report what the step
changed (150 ms in the Qt program). Running means: listings, previews and their
helper programs, file tasks, the finder's walk, counting a folder's size, a key
sequence that could go on, actions, and a finished editor whose names haven't
been read. Never wait for a fixed time instead: give up with an error after 20
seconds. The which-key delay doesn't count: the popup isn't in the state.

Start nothing but actions (`launcher::run`) whose program is in `~/bin`. Those
run for real, so that their output and failures can be compared. Let one whose
program isn't on `PATH` through as well, since scout reports that itself.

Exactly these fields, in any order:

| Field | Meaning |
| --- | --- |
| `folder` | the current folder, absolute |
| `cursor` | name under the cursor, `null` in an empty folder |
| `marks` | marked paths, absolute, in any order |
| `tabs` | each tab's folder |
| `active_tab` | from 0 |
| `mode` | the first that applies: `closed` (the window), `menu` (right click), `confirm` (y/N questions), `find`, `open-with`, `palette`, `prompt` and the label the bar shows (`prompt rename`, `prompt create`, `prompt filter`, `prompt /`, `prompt ?`), `tasks`, `keymap`, `failure` (the card of a failed action), `visual`, `normal` |
| `focus` | what gets the next key: `list`, `prompt` (questions included) or `menu` |
| `title` | the window's title |
| `header` | the path in the header as two strings: the folder, and the name under the cursor or `""` |
| `prompt` | text in the prompt or palette, `null` when there is none or it is a question |
| `picker` | `null`, or what the palette, find, open-with, a question or the menu lists: `selected`, the text of the selected row (`null` in a question, or with nothing selected), and `items`, their number without dividers |
| `search` | `text`: the pattern lit up in the folder, `null` for none. `match`: what the search bar says on its right (`"3 of 41"`, `"no matches"`), `null` when it is closed or empty |
| `preview` | see below |
| `properties` | whether the properties are open |
| `text_size` | in points, zoom included |
| `failure` | `null`, or the card's title, its right-hand text and its lines, as one array |
| `message` | the last message in the status bar. It must not time out here |
| `status` | the other texts in the status bar, left to right: permissions, size, time, link target, then marks, clipboard, sort, `hidden`, filter, tasks, actions, pending keys, position. The VISUAL badge and drag chip are left out |
| `names` | every name in the current folder's list, in order, after filtering and hiding, scrolled out of view or not |
| `first_row` | the topmost row of that list in sight, from 1, `null` in an empty folder |
| `undo_depth` | how many steps `uu` can take back |
| `launched` | every program scout would have started so far, as `[program, arguments...]`. A new window's program is `scout`. A file handed to the desktop is `["open-url", URL]` |

`preview` has seven fields. All but `shown` are `null` where they don't apply, and
always when the preview is hidden.

| Field | Meaning |
| --- | --- |
| `shown` | whether the preview is visible |
| `kind` | `none`, `folder`, `text` (also hex dumps and archive listings), `image` (also PDF pages and video frames) or `info` (the card) |
| `name` | name of the entry it shows |
| `page`, `pages` | of a PDF, from 1 |
| `line` | first visible line of a text or row of a folder, from 1 |
| `text` | that line, or that row's name |

Names that aren't UTF-8 have U+FFFD where a byte is invalid. Lay the window out
so that exactly 20 rows fit, no part of a 21st, since `Ctrl-d` and `PageDown` move
by what fits. The list scrolls only as far as it must to keep three rows in sight
above and below the cursor, or as many as there are: from the top of a long
folder, row 17 leaves `first_row` at 1 and row 18 makes it 2.
`launcher::set_filter` sees every launch and can refuse it.

`parity` replaces times between the run's start and its end with `(now)`, and random names below
`TMPDIR` with `*`.

A script in `keys/` starts from the files in `keys/tree.json` and may add
`tree`, `config` (the text of scout.conf) and `open` (a path below home; without
it scout restores its session). In a file's `text`, `@HOME@` is the home folder
and `@SH@` a shell. Every step must change the state in program A, so
that a script can't pass by doing nothing. Write `{"keys": "x", "same": true}`
where nothing should change.

## treecmp

Compares names as bytes, types, permission bits, modification times to the
nanosecond, sizes, contents, link targets, and which names are hard links of each
other. It doesn't compare owners, extended attributes, access, change and birth
times, or sparseness: a file with holes equals one full of zeros. With
`--since-a SECONDS --since-b SECONDS`, times between then and now count as
"during the run" and equal each other. So do the dates in trash info files, read
as UTC, and any other date there is a difference even if both sides have it.
