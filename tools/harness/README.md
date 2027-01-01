# Headless verification

These scripts run the real scout binary in a headless sway that only they can
see. It gets XDG dirs of its own, so the user's desktop, config, state and trash
stay untouched. Unit tests run offscreen and miss real Wayland input, drawing
and D-Bus activation. Use these scripts for those.

Run them inside `nix develop`, which provides sway, grim, dbus and the portal.
Output lands in `~/.cache/scout-harness` (`$SCOUT_HARNESS_DIR`): screenshots in
`out/`, scout's log in `xdg/state/scout/scout.log`, sway's log in `run/`. Give
each run its own `SCOUT_HARNESS_DIR` and any number can go side by side.

| Variable | Meaning |
| --- | --- |
| `SCOUT_HARNESS_DIR` | where everything goes; one per run |
| `SCOUT_HARNESS_RENDERER` | `cpu` (default): sway draws with pixman, and Rune gets `RUNE_CPU_FIRST=only`. `gpu`: sway draws with GLES on the graphics card, so Rune gets a real GPU surface. Refuses to run if sway only finds a software renderer. |
| `SCOUT_HARNESS_LIMIT` | how long a step waits for the screen, in ms (8000) |
| `SCOUT_HARNESS_CONFIG` | lines for the end of scout.conf, such as `set diagnostics true` |
| `SCOUT_HARNESS_INPUT` | a `harness-input` binary to use instead of the one nix builds |

## Which script

| Change | Run |
| --- | --- |
| Anything the user sees: keys, prompts, popups, previews, colors, layout | `ui-tour.sh` |
| File chooser dialogs, "Show in folder", `src/service.cpp`, startup | `portal-e2e.sh` |
| A build about to go to the user | both, against the dotfiles binary |
| `lib.sh` or `input/` | `selftest.sh` with `SCOUT_INSTALLED` set to an installed scout, then both, then `../bench` with `--parts validate --repeats 1` |

## Steps

1. Build the binary: `nix build .#scout`. The user runs a different build: their
   dotfiles compile scout against their own nixpkgs, so its Qt can differ. Before
   a hand-off, test that one too:

   ```sh
   p=$(nix build --no-link --print-out-paths \
       ~/dotfiles#nixosConfigurations.jacurutu.config.home-manager.users.kabilan.home.path)
   bin=$(readlink -f "$p/bin/scout")
   ```

2. Run the script and capture its exit status:

   ```sh
   nix develop -c tools/harness/ui-tour.sh result/bin/scout > /tmp/ui-tour.log 2>&1; echo "exit=$?"
   ```

   Exit 0 means scout started, never crashed, exited with 0 every time, printed
   no error that its log lacks, and reacted on screen to every key. It says nothing about how things look. Add
   theme names to run only those. The Rust version has no `layered`: give it `dark light`.
3. Read every screenshot of the surfaces you changed, in `dark-*`,
   `light-*` and `layered-*`. Done when each changed surface appears in a shot and reads
   correctly. If a shot doesn't show the surface (a popup that never opened),
   fix the flow and run again.
4. For dialog changes, run `portal-e2e.sh` the same way. It checks its own
   results: exit 0 means every dialog returned the expected path, the cancelled
   one answered "cancelled", the answers named the chosen filter and allowed
   writing, "Show in folder" opened a window, and one service process did all of
   it without a crash.

   ```sh
   nix develop -c tools/harness/portal-e2e.sh result/bin/scout > /tmp/portal-e2e.log 2>&1; echo "exit=$?"
   ```

## Adding a flow

Add steps to `ui-tour.sh`'s `tour` function using the helpers in `lib.sh`:
`launch`, `keys`, `keys_during`, `await_change`, `shot`, `quit_scout`, `fail`.

`input/` is a small Rust program that holds one virtual keyboard for the whole
run and watches the screen. No step sleeps for a fixed time: `keys` types, waits
until the picture changes, then until it has held still for a moment. If it never
changes, the step fails. A blinking text cursor doesn't count as a change.

- A run of keys goes in one word: `keys vjj`. Separate words get a space typed
  between them, and Space marks a file. The other arguments are `wtype`'s.
- Every key has to change the screen by itself, so a lost one fails the step
  wherever it is in the call. Leave out keys that show nothing, such as `j` on
  the last row, or give them a `keys --same` of their own.
- `keys --same` is for keys that must do nothing: it fails if the screen
  changes. `keys --any` accepts both.
- Work that finishes later (a finder walk, an action) needs a longer
  `keys --settle MS`, or `await_change` after the step that started it.
- Something that never holds still, such as an animated preview, needs
  `launch --settle 0`, `keys --any --settle 0` and `shot NAME 0`.
- Screenshot a popup that waits for more keys with `keys_during`. It ends the
  sequence with Escape, so leave Escape out of its keys.
- A script started by another one (see `portal-e2e.sh`) sources `lib.sh` and
  calls `open_keyboard`. Close descriptors 8 and 9 for programs that may outlive
  the script.
- Background jobs: wait on the job's pid (`wait $!`). A bare `wait` also waits
  for scout and hangs.

## Safety

`start_sway` refuses to run unless a new headless display came up, so a broken
start can't put windows on the user's session. It compares the sockets
themselves, by real path and inode, so a private `XDG_RUNTIME_DIR` is fine and a
second name for the session's socket is not. `harness-input` then checks that the
process behind the socket is the sway this script started, and types nowhere else.
Everything runs with a runtime folder of its own and no session bus, except the
private one in `portal-e2e.sh`. Keep new flows pointed at
`$HARNESS/tree` or other folders under `$HARNESS`, and never at the user's own
files.
