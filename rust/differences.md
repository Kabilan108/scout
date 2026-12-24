# Differences from the Qt build

Each needs Tony's approval before the switch.

- The right-click menu is drawn inside the window, so it scrolls in a small one.
- Image formats only KImageFormats reads show the info card.
- Names that put digits of two scripts side by side or against each other (`٣` and `10`) sort by script first. Qt's rule gives these no consistent order, which Rust's sort can panic on.
- A folder that fails halfway through being read shows the error. Qt shows the part it read as if it were everything.
- A shown folder that is renamed, deleted and made again, or reached through a symlink that now points elsewhere is noticed and watched again. Qt stops watching until something else reloads it.
- A path given as `a/.` or `a/b/..` describes `a`. Qt gives `a`'s path with the size, times and permissions of the folder above it, and the name `.` or `..`.
- Files in a folder that may be entered but not listed are described. Qt shows them as empty.
