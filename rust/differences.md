# Differences from the Qt build

Each needs Tony's approval before the switch.

- The right-click menu is drawn inside the window, so it scrolls in a small one.
- Image formats only KImageFormats reads show the info card.
- scout.log: a Rust panic is logged as "F crash: panic in thread … at file:line:column: message, backtrace follows", with the backtrace indented under it. `--report` shows it like a crash.
- scout.log: a crash backtrace leaves out the signal handler's own frames, and names functions the binary doesn't export.
- scout.log: Rune prints its own warnings to stderr only, where Qt's went to the log. Its `rune-log` messages can be logged once the app sets a logger.
- `scout --report` names Rune's revision where it named Qt's version.
