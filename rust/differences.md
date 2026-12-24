# Differences from the Qt build

Each needs Tony's approval before the switch.

- The right-click menu is drawn inside the window, so it scrolls in a small one.
- Image formats only KImageFormats reads show the info card.
- File dialogs and "Show in folder" keep the bytes of names that aren't valid UTF-8. Qt replaced them and lost the file.
- An "&" in a dialog's accept label or folder name is dropped from the button as in Qt, but makes no Alt shortcut.
- Saving several files: when no free name is left the dialog says so (Qt returned an empty path), and a "%1" in a name stays as it is.
- Dialog filters don't know POSIX classes such as `[[:digit:]]`. No toolkit is known to send them.
- The idle service gives up its names, keeps answering late calls, then exits. If the bus goes away it exits with 1 once its windows are closed; Qt waited out the idle time and exited with 0.
