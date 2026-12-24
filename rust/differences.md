# Differences from the Qt build

Each needs Tony's approval before the switch.

- The right-click menu is drawn inside the window, so it scrolls in a small one.
- Image formats only KImageFormats reads show the info card.
- Pasting `file://localhost/a` gives `/a`, and a file URL with any other host is ignored. Qt makes `//localhost/a` and `//other/a`, which don't exist.
- A paste that falls back to plain text always copies. Qt moves the files if another format on the clipboard said "cut", even though that format named none of them.
- Relative folders in `PATH` are ignored. Qt looks in them from the folder scout runs in, then starts what it found from the folder being browsed.
- An action or app that is a script without a `#!` line runs with `/bin/sh`. Qt says "Exec format error".
- File types come only from shared-mime-info's `mime.cache` files. Qt also reads folders where update-mime-database never ran, and has a built-in copy for systems without shared-mime-info.
