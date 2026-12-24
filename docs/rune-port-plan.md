# Porting scout to Rune

Status: phase 0 spikes finished 2026-12-24, under review. No port code exists yet.

Rune (github.com/anomalyco/rune) is a Rust UI framework, so this is a rewrite of
about 10,000 lines of C++ in `src/`, plus 2,761 lines of tests. The goal is the
same program: same keys, commands, config file, CLI, D-Bus names, state file and
file-safety rules. The Qt version stays in the tree, unchanged and buildable,
until the Rune version replaces it.

## What the spike showed

Tested against Rune `fe9b5cfd5409a32d66958d3ecad4645197ae2c75`.

| Question | Result |
| --- | --- |
| Builds on NixOS with stock nixpkgs? | Yes. Rust 1.99.1 is what both sides use. Cold debug build of Rune's `hello`: 2m09s. |
| 10,000-row list driven by `j` `k` `G`? | Works, in a unit test and in scout's headless sway with real `wtype` input. |
| Starts and quits cleanly? | Yes. Window in 84 to 145 ms (debug build). |
| CPU renderer in the headless harness? | Every key arrived, every screenshot correct, 111 MB resident. |
| GPU renderer in the headless harness? | Event loop froze about 1.7 s during the switch from CPU to GPU. Keys sent in that gap were lost. 404 MB resident. |

The freeze was measured in a debug build with software Vulkan. Whether a release
build freezes on the real GPU under niri is unknown, and phase 0 has to answer it.
The keys were lost because `wtype` removes its virtual keyboard after each call.
A physical keyboard would probably see a stall instead.

A cargo target dir reached 20 GB. `mbx` shares compiled crates between checkouts,
which keeps one build per delegate affordable.

## What phase 0 found

Raw data and proof programs: `/vault/userdata/cache/scout-rune/spikes/`.

- **Launch.** In a release build on the real GPU, the CPU-to-GPU switch blocks the
  event loop for 12.8 ms at the median, 77 ms at worst on a loaded machine (52
  launches). No input was lost. The 1.7 s freeze was a debug build on software
  Vulkan.
- **Scrolling.** 100,000 rows at 2560x1440, held `j` at 25 keys/s: 3.8 ms from key
  to frame submitted on the GPU, 8.3 ms to frame shown. CPU-only submits in 8.7 ms.
  Two or three runs each, over the first 73 rows, with keys injected in the app. Qt
  scout was not measured. Without batching, a loaded machine once fell to 4 fps.
- **Memory.** Rune costs more. Proportional memory (PSS) is 102 MiB with the GPU and
  56 MiB CPU-only, against 31 MiB for Qt scout. Resident: 171, 61 and 113 MiB. The
  GPU version also holds 32 MiB of video memory. The 100,000 names in the spike
  explain under 10 MiB of that.
- **Service.** Portal dialogs, separate replies, xdg-foreign parents, activation
  tokens and idle exit all work. CPU-only windows stay flat at 41 MiB. GPU windows
  leak when the process has no window open between them: about 5 MiB per cycle on a
  working GPU. With one window kept open, ten more open/close cycles added nothing.
- **Transfer.** Clipboard bytes match Qt's, except that Rune does not offer
  `application/vnd.portal.filetransfer`, which sandboxed apps need. Drag in, out and within a window work.
  `rune_kit::context_menu` covers the right-click menu.
- **Images.** PNG, JPEG, WebP, AVIF, JPEG XL, HEIC, SVG shapes and animated GIF and
  WebP decode. TIFF does not. SVG text needs a separate call with font bytes.

Decisions that follow:

1. Ordinary windows use `CpuFirst::Auto`. Every window opened by `scout --service`
   uses `CpuFirst::Only`. `Ctrl-n` starts a separate process, as it does today, so no
   GPU process ever drops to zero windows and opens another.
2. Only plain cursor moves are batched: the handler adds to a pending count with
   `Tx::live_only` and `Tx::request_poll`, and `AppSpec::poll` applies it. Every other
   handler (keys, clicks, drops, paste) applies the pending count first and commits
   normally. `spikes/checks` proves the order holds when `/` and typed letters, an IME
   commit, a click or a command land in the same frame. Those tests move into the port.
   Use `AppSpec::on_key`, not `App::on_key_capture`, which turns off Rune's
   batching of text edits.
3. The service runs `zbus` on its own thread without tokio. Each request opens a
   window that owns its reply; dropping the reply answers "failed". Export objects
   first, take the bus names once the UI loop runs. Stay up if either name is ours;
   exit non-zero if neither is, or D-Bus fails (the spike wrongly exits 0). No fixed
   sleeps when retiring. `writable` is returned for open dialogs only.
4. Drops read `Tx::drag_mods()` at the drop. Drag-out items need `.within_app()`, and
   use Rune's own URL list, because supplying ours turns off its portal file transfer.
   The clipboard encodes URLs as Qt does and must add the portal format itself.
5. TIFF gets its own decoder.
6. Use the dotfiles' nixpkgs revision, which has Rust 1.99.1. scout's lock has
   1.98.1.

Still untested, each owned by a lane or checkpoint: `set font`, zoom and font memory
(first interface step), fractional scaling, xdg-foreign and activation tokens on
niri (U6), SVG text and highlighting speed on long lines (C5), clipboard ownership
changes (U5), Nautilus and a sandboxed app (phase 4), transfer tests on the GPU
renderer (phase 4), and Qt against Rune scrolling in one real 100,000-file folder
(phase 4).

## Where Rune doesn't cover what scout uses

| Today | On Rune | Plan |
| --- | --- | --- |
| Portal replies sent after the user picks (`setDelayedReply`) | `rune-dbus` handlers must return the reply immediately | Use `zbus` on its own thread for the service |
| `QMenu` context menu | No native popup menus on Linux | Draw it inside the window. It can't extend past the window edge any more |
| KSyntaxHighlighting | `rune-highlights`, 191 languages | Use it. Compare coverage against the file types we care about |
| KImageFormats | PNG, JPEG, WebP, GIF, BMP, ICO, SVG by default. AVIF, HEIF, JPEG XL behind features | Turn those on, wrap `libdav1d` and `libheif`. Long-tail formats fall back to the info card |
| SVG text | Off by default, needs fonts supplied by the app | Enable `svg-text` and pass the UI font |
| PDF | macOS only | Keep `pdftoppm` and `pdfinfo` |
| `QMimeDatabase` | Nothing equivalent | Freedesktop MIME crate, checked against Qt's answers |
| libarchive | Nothing equivalent | Keep libarchive through a small FFI wrapper |

Rune does have these, confirmed in its source: inotify watching, clipboard and
drag-out with custom MIME types, copy/move/link drops, activation tokens, IME,
windowless start with windows opened later, and dialogs attached to the calling
app's window (xdg-foreign, which is on scout's "not done yet" list).

Project risks:

- Rune is two months old and pre-release. Pin one revision and bump it on
  purpose, with the full verification run each time.
- They take no pull requests, only issues. A blocking bug means waiting or
  carrying a fork.
- Open issues that touch us: #11899 (window appears 200 ms late on sway),
  #11587 (fonts under `/nix/store` are copied into private memory), #11907
  (a drag can stay open after the pointer leaves).

## Structure

Three crates in a `rust/` workspace:

- `scout-core`: file operations, trash, undo, listing, sorting, keymap, command
  table, config, fuzzy match, desktop entries, preview decoding, logging. It
  does not depend on Rune, so it builds in seconds, lanes can run in parallel,
  and it survives if Rune doesn't work out.
- `scout-service`: D-Bus names and portal types. No Rune either.
- `scout-app`: Rune state, views and key handling.

Paths are `PathBuf` everywhere. Names that aren't valid UTF-8 are escaped only for
display and row keys. `unsafe` is forbidden outside the syscall and libarchive
modules.

## Phases

### Phase 0: go or no-go

Three throwaway spikes, run in parallel. Nothing else starts until they pass.

1. Release build on real niri: launch stall, memory, idle CPU and scrolling
   100,000 rows, next to the Qt build. Compare GPU and CPU-only rendering.
2. `--service`: start with no window, open two chooser windows with separate
   state, attach one to a parent, answer both over `zbus`, exit when idle.
3. Drag out to and in from another app, clipboard exchange with Nautilus,
   and an in-window context menu.

Stop if launch stalls visibly with no setting that avoids it, or if spike 2 fails.
**Checkpoint A:** Neon reviews the evidence and the go/no-go.

### Phase 1: contracts (lead only, not parallel)

Workspace, Nix dev shell, public types and function signatures of `scout-core`,
the command table as plain data, theme tokens, and the reference data from the
Qt build described under Verification. Every later lane depends on these, so
splitting this phase would cause rework.

**Checkpoint B:** Neon reviews the contracts before any delegate starts.

### Phase 2: core, seven lanes in parallel

Each lane is an Opus 5.6 delegate in its own worktree and owns only its files.

| Lane | Owns | Replaces | Effort |
| --- | --- | --- | --- |
| C1 | copy, move, trash, delete, restore, renames, undo records | `fileops.cpp`, undo in `mainwindow.cpp` | xhigh |
| C2 | listing, sorting, watching, filters, marks, finder walk, fuzzy | `dirmodel`, `finder`, `fuzzy` | high |
| C3 | keymap, command parsing, config, `--check-config`, state file | `keymap`, `commands`, `config`, `state` | high |
| C4 | desktop entries, MIME, launching, actions, clipboard formats | `desktopentry`, `launcher`, `actions`, `clipboard` | high |
| C5 | image, PDF, video, archive, hex and highlighted-text loading | data half of `preview.cpp` | high |
| C6 | FileManager1, portal, chooser rules | `service`, `chooser` | high |
| C7 | log, crash handler, `--report`, comparison tools and harness changes | `logging`, `report`, `tools/harness` | high |

**Checkpoint C:** one Neon review per lane as it finishes. C1 gets a second,
independent one, because it can lose user data. The lead merges, C1 last.

### Phase 3: interface

The lead first builds the frame alone: three columns, header, status bar, key
dispatch, theme. Then these lanes run in parallel:

| Lane | Owns |
| --- | --- |
| U1 | prompts, palette, finder, search and filter bars |
| U2 | which-key, key map, tasks, failure card, confirmations |
| U3 | preview pane, animation, checkerboard, properties shelf |
| U4 | tabs, session restore, visual mode, bulk rename flow |
| U5 | context menu, open-with, drag and drop |
| U6 | chooser windows, wired to C6 |

**Checkpoint D:** Neon reviews each lane's diff together with its screenshots.

### Phase 4: parity and packaging

Nix package, home-manager module, desktop and D-Bus files, then the whole
verification list against the packaged binary. Four checks run in parallel: file
operations, key-script comparison, screenshots, portal.

**Checkpoint E:** a fresh Neon reviewer gets the README, the Qt source and the
Rust source, and lists every behavior that is missing or different. It is not
told what we think is finished.

### Phase 5: daily use, then switch

1. Ship as `scout-rune` beside the current scout. Same config, separate state.
2. Tony uses it as the window app. Qt scout keeps the portal and "Show in folder".
3. Move the D-Bus service over once a week passes with no crash or wrong result.
4. Rename it to `scout`, delete the Qt source, and rewrite `CLAUDE.md`, whose Qt
   traps no longer apply. Rolling back is one `flake.lock` revert.

## Verification

The running Qt build is the reference. Tests written from memory of the code would
repeat the port's mistakes.

1. **Every existing test has a counterpart.** `tests/test_scout.cpp` has 73 tests
   and about 849 assertions. A manifest maps each to a Rust test or to a written
   reason it no longer applies, and a check fails on any unmapped entry.
2. **Reference data from Qt.** A small tool linked to `scoutcore` writes JSON for
   sort orders, fuzzy ranking, `--check-config` output, key bindings, `Exec`
   expansion, clipboard bytes and portal results. Rust must match it exactly.
3. **File operations side by side.** Both versions run the same random operations
   on identical trees, then we compare names, types, modes, times, contents, links
   and trash info. Includes cross-device moves, unreadable folders, a full disk,
   cancelling halfway, and files appearing mid-copy. Runs in a child confined with
   Landlock, under fixed temp roots.
4. **Same keys, same state.** One key script drives both versions. After each step
   we compare folder, cursor, marks, tabs, status text and undo depth.
5. **Real Wayland.** `ui-tour.sh` in dark and light, `portal-e2e.sh`, both on the
   CPU and the GPU renderer. Before that, the harness needs one keyboard held open
   for the whole run and a check that the screen changed after input. The spike
   exited 0 while its screenshots were wrong, so exit status alone proves nothing.
6. **Someone looks at the screenshots.** Qt and Rune side by side for each
   surface. Font rendering will differ. Layout, color and text should not.
7. **Speed and memory.** Release builds on niri: launch, 100,000-file folder, idle
   CPU, memory. An independent reviewer recomputes the numbers.

Contrast, key-shadowing and undo-identity tests carry over as they are.

## Rules for delegates

- Implementation: `claude-opus-5-6`, `isolation: "worktree"`.
- Review: `gemini-4-neon` at high, given a commit, the brief and the relevant
  invariants from `CLAUDE.md`. Reviewers don't edit and don't start subagents.
- Every brief names owned files, the contract commit, the Qt source to match, the
  tests to port and the command that proves it's done.
- A delegate that needs a contract change stops and asks the lead.
- Build with `mbx`, whose shared cache on `/vault` already holds Rune. Cargo home,
  temp files and harness output go under `/vault/userdata/cache/scout-rune`.
- Two review rounds per lane, three for C1. Then the lead decides.
- Behavior that can't match goes in a "differences" list Tony approves. Nobody
  drops one silently.
