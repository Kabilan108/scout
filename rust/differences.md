# Differences from the Qt build

Each needs Tony's approval before the switch.

- The right-click menu is drawn inside the window, so it scrolls in a small one.
- Image formats only KImageFormats reads show the info card.
- Pasting `file://localhost/a` gives `/a`, and a file URL with any other host is ignored. Qt makes `//localhost/a` and `//other/a`, which don't exist.
- Apps, terminals and new windows start with `/dev/null` as input and output, and none of scout's open files. Qt hands them scout's own input and output, so their messages reach its terminal or the journal.
- An action or app that is a script without a `#!` line runs with `/bin/sh`. Qt says "Exec format error".
- A file opened by the desktop's default handler, because no installed app takes its type, comes without an activation token, so the compositor may not focus the new window. Qt asks Wayland for a token first.
- File types come only from shared-mime-info's `mime.cache` files. Qt also reads folders where update-mime-database never ran, and has a built-in copy for systems without shared-mime-info.
