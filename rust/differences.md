# Differences from the Qt build

Each needs Tony's approval before the switch.

- The right-click menu is drawn inside the window, so it scrolls in a small one.
- Image formats only KImageFormats reads show the info card.
- Names that put digits of two scripts side by side or against each other (`٣` and `10`) sort by script first. Qt's rule gives these no consistent order, which Rust's sort can panic on.
- A glob with a named class (`[[:alpha:]]*`), ignoring case, also takes `ſ` and the Kelvin sign as letters.
- A folder that fails halfway through being read shows the error. Qt shows the part it read as if it were everything.
- A shown folder that is renamed, or deleted and made again, is noticed and watched again. Qt stops watching until something else reloads it.
