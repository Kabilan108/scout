# Porting brief

Every delegate reads this first, then `../CLAUDE.md` ("Invariants" and "Tests stay
inside their temp dirs" apply here too) and `../docs/rune-port-plan.md`.

The Qt program in `../src` is the specification. Match what it does, including
wording of messages. If it has a bug, keep the behavior and report the bug. If
something can't match, add a line to `differences.md` with the reason. Never drop
behavior silently.

## Rules

- Own only the files your task names. Files have an `Owner:` line. If you need a
  shared type or a signature in someone else's file changed, stop and say so.
  Within your own files you may add functions and private modules.
- Replace every `todo!` in your files. No stubs, no `unwrap` on anything a user's
  files can trigger, no swallowed errors.
- `unsafe` is denied. Use `rustix` or another safe wrapper. Where none exists, put
  the call in one small module with `#[allow(unsafe_code)]` and a safety comment.
- Paths are `PathBuf`. File names may be any bytes. Test one that isn't UTF-8.
- Blocking work never runs on the UI thread.
- Comments say why, not what. No comments about the port or the old code.
- Prefer few, well-known crates. Say which you added and why.

## Tests

- Port every test `parity.tsv` lists under your lane, with the same checks, and
  fill in its third column. `./check-parity.sh LANE` must pass.
- `golden/*.json` holds the Qt build's real answers. Test all rows of the topics
  that concern your files. Don't edit golden files. A row you can't match goes in
  `differences.md` and the test names it explicitly.
- Tests touch only their own `tempfile` folders and set XDG paths there. Take paths
  as arguments where you can: environment variables are shared between test threads.
- No test starts a real program except stand-ins it wrote, and `pdftoppm`,
  `pdfinfo` and `ffmpegthumbnailer` on files it wrote.

## Building

`R=/vault/userdata/cache/scout-rune`. Run everything as `$R/run mbx <cargo command>`
from this folder, for example `$R/run mbx test -p scout-core`. `mbx` shares compiled
crates between worktrees. Scratch files go in `$R/tmp/<lane>`, never `/tmp`. More
packages: `nix-shell -p`, and report them so the Nix package can add them.

Capture exit statuses (`cmd > log 2>&1; echo $?`). Never judge by piped output.

## Done

`mbx fmt --check`, `mbx clippy -p <crate> --all-targets -- -D warnings` and the
crate's tests pass, `check-parity.sh` passes for your lane, and your work is
committed on your worktree's branch. Report the commit, the crates you added,
differences, bugs found in the Qt version, and anything you didn't verify.
