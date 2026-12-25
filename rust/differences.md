# Differences from the Qt build

Everything else is meant to be the same, and is compared with the Qt build by `tools/parity`.
Tony decides on the first section before the switch. The others are for reference.

## What you would notice

1. **`A` creates a folder where you are.** The Qt build puts the cursor after the "/", so typing "photos" tries to create
   `/photos` and fails.
2. **The left column is a little darker**, also in dialogs. The Qt build asks for this shade too, but its stylesheet overrides it
   until the theme changes.
3. **Code has other colors in places.** Rune's highlighter sorts words differently, and colors are moved to where they can be
   read. Some rarer languages show plain: see "Previews".
4. **Keys typed right after changing folders wait for the new folder**, for a second at most. The Qt build applies them to the
   folder before. Escape never waits, and calls the waiting keys off. So does opening the menu.
5. **The menu acts on the file it was opened on**, even if that file goes away meanwhile. In the Qt build most entries take whatever
   is under the cursor by then. It also opens when the button is let go, not on the press, and with the menu key or Shift-F10,
   and j, k, h, l and Space work in it.
6. **Shift moves files dropped from other programs.** The Qt build copies them. The cursor can still say "copy" until the drop,
   since the compositor doesn't tell scout about the key.
7. **A file dialog stays above the window that asked for it.** The Qt build opens a window of its own.
8. **Closing and zooming don't wait for a busy disk.** After a power cut, the last change of tabs or zoom may be forgotten.
9. **A bulk rename that fails takes everything back.** The Qt build keeps the renames that worked.
10. **A previewed file that changes is shown again** at once. The Qt build shows the old contents until the cursor leaves.
11. **While a preview loads, the last one stays** for 0.15 seconds at most. Then the caption or "reading archive…" shows.
    `J` and `K` do nothing until the new preview is there.
12. **Going back to a tab shows its files at once**, then lists the folder again.
13. **It takes more memory and processor time.** In a folder of 200 text files, drawn by the graphics card, an idle window takes
    about 210 MB and the Qt build 65; with 100,000 files 260 and 100. Holding `j` at 120 keys a second takes about half of one
    core, and the Qt build a twentieth. Both keep up with the keys.

## Safer with files

- A move to another disk removes the originals only once the copies are on that disk, and shows "writing to the disk…" meanwhile.
  The Qt build removes them at once, and a power cut or an unplugged disk can lose them.
- Two tasks whose files overlap take turns. In the Qt build, deleting a folder while something moves into it can lose files.
- Deleting stops at a file system that is mounted inside the folder: "is a mount point". The Qt build deletes what is on it.
- Nothing touches a copy that is still being made: "is still being copied". This also holds for a second scout.
- Nobody else can read a copy until it is finished. Copies keep access lists and extended attributes, and exactly the
  original's mode (without setuid and setgid). The Qt build drops the first two and applies the umask.
- A folder that can't be read to the end fails the copy, and shows an error when it is listed. The Qt build takes the part it
  could read for everything.
- Trashing never overwrites a trashed file that lost its info file, and fails if the original can't be removed.
- Info files in the trash can be read by the user only.
- Saving as "name/" says there is no such folder. The Qt build saves or replaces a file called "name". Saving several files, or
  choosing a folder, also says so when the folder is gone.
- Pasted plain text always copies. The Qt build moves the files if another format on the clipboard said "cut".
- A `state.json` that can't be read is left alone. The Qt build replaces it.

## Files and names

- Names that aren't UTF-8 work in every file operation, in tabs, dialogs and "Show in folder". The Qt build can't find such files.
  A bulk rename refuses to write such names.
- Very deep trees, and names of up to 255 bytes, can be copied and deleted.
- Failed copies, restores and trashings leave nothing behind: no hidden copy, no empty folders, no empty trash.
- Errors name the file as it will be called, not the hidden name it has while it is copied.
- Creating something where a dangling symlink is says "already exists".
- A symlink given with a trailing slash is copied as the symlink. A file that claims to be empty but isn't is copied whole.
- Copying "/" is refused as copying a folder into itself.
- Without support for renames that never replace, a rename that can't remove the old name takes the new one back.
- Moves to another disk go in groups of up to 64 items or 3 seconds. Cancelling takes back the ones that aren't done.
- Trashing works for named pipes on another disk and for dangling symlinks. The home trash is created with its parent folders, and
  one that can't be opened doesn't stop trashing on other disks. There, `files` and `info` must be real folders of the user.
- An info file that leads out of its disk counts as unknown.
- Bulk rename: names are hidden only to break up a circle, one at a time. Listing an entry twice, or a folder together with
  something inside it, is refused. A carriage return at the end of a name stays, and a line with a NUL is refused.
- A path given as `a/.` or `a/b/..` describes `a`.
- Digits of two scripts side by side sort by script first.
- A folder on screen that is renamed, replaced, or reached through a changed symlink is noticed.
- Files in a folder that may be entered but not listed are described.

## Previews

- HEIC, AVIF, JPEG XL, WebP, PNG, JPEG, GIF, BMP, TIFF, TGA and SVG show. JPEG 2000, WBMP, MNG, old ICNS and formats only
  KImageFormats reads show the info card. XBM and XPM show as text.
- An image shows the info card over 200 megapixels, 256 MB of file, or 512 MB to decode: about 57 megapixels for HEIC, 43 for AVIF,
  80 for a progressive JPEG with full color detail, 125 for a lossless one. JPEG XL in CMYK over 7 megapixels ignores its color
  profile. A BMP or GIF that was cut short shows the card; JPEGs still show what is there.
- Animations are decoded before they play, in 192 MB and 5 seconds at most; longer ones are shrunk and skip frames. Over 24
  megapixels a frame, only the first shows.
- An image is drawn again when the pane or the display's scale grows. Icons of actions follow a photo's rotation.
- pdftoppm, pdfinfo and ffmpegthumbnailer are stopped after 20 seconds, archives after 10 seconds or 8 GB unpacked. The Qt build
  waits for ever.
- SVG sizes in mm, cm or in follow 96 dpi, one without any size is 100×100, and its text uses the app's font.
- Plain, for lack of a lexer: AsciiDoc, reStructuredText, man pages, PostScript, RTF, .gitignore, fstab, Doxyfile, Ninja, qmake,
  Graphviz, YARA, linker scripts, sed, M4, ANTLR, FlatBuffers, Cap'n Proto, Robot, Agda, Stan, log files, SRT, VTT, email, vCard,
  iCalendar, Debian control and changelog files. So are lines over 20 KB. Scripts are recognized by their `#!` line.
- Byte counts in the properties always have commas.

## The window

- With more tabs than fit, the first ones are cut off. The Qt build draws the path over them.
- A click on the tab on screen does nothing. A click on another one closes an open prompt first.
- `new-tab some/folder` counts from the folder on screen, not from the one scout was started in.
- If the file a tab remembers was renamed in another tab, the cursor goes to the row it had.
- After zooming, the cursor stays in sight.
- Dragging a row ends visual mode and leaves the marked range. A folder dropped on itself is refused. Folders are listed again
  only after a drag.
- Copying or cutting text in a prompt drops files that were cut or copied before, as copying in another program does.
- In a prompt, Alt with a letter or digit types nothing.
- Alt is not seen on a keyboard whose layout has no Alt key, as `wtype` makes: `wtype -M alt -k Return` is a plain Enter.
  Rune looks for the key in the layout.
- `map` works with an emoji as a key.
- Lists on cards scroll with a touchpad. The key card shows its longest label whole. A hint wider than its card is cut.
- Equal finder results keep the order they were found in.
- The menu is drawn inside the window, so it scrolls in a small one.
- A base16 color with an alpha channel is drawn opaque.

## File dialogs and the service

- Drop-downs open as lists inside the window. After a click on one, or on a checkbox, keys go where they went before. Only a wheel's
  notches change a closed one.
- In a narrow dialog the hint goes first, then other labels are cut. A line separates the bar from the columns.
- A dialog closes when the program that asked for it goes away. The Qt build can miss that. One whose window can't be opened is
  answered "failed".
- Opening a file whose name isn't UTF-8 while saving, then Enter, replaces that file. The Qt build makes a new one.
- Saving where the target can't be checked shows the error. Saving several files says so when no free name is left.
- Requests to save a file called "", "." or ".." are refused, and so is a handle that is in use. A starting folder counts only as an
  absolute path. Filters don't know classes such as `[[:digit:]]`.
- An "&" in a button's label is dropped as in the Qt build, but makes no Alt shortcut.
- Each window of the service zooms and takes `set theme` and `set font` for itself.
- Closing a window of the service while it copies doesn't wait for that to stop. The service stays until it has.
- If the bus goes away, the service exits with 1 once its windows are closed.

## Programs, the log and reports

- Relative folders in `PATH` are ignored.
- Pasting `file://localhost/a` gives `/a`, and a file address with another host is ignored.
- File types come only from shared-mime-info's `mime.cache`.
- scout.log: a Rust panic is logged as a crash with its backtrace. Backtraces leave out the signal handler's own frames. Rune's
  warnings go to stderr, and libwayland's messages aren't there.
- `scout --report` hides the home folder in more spellings, hides file names with line breaks whole, starts its log lines at an
  entry, and names Rune's revision instead of Qt's version. `scout --version` never says "-dirty".

## The same in both, but it can surprise

- Hard links become separate copies, holes in sparse files are filled, and copied symlinks get new times.
- If a second scout deletes the destination folder just when copies get their final names, files can be lost.
- Files can still change unnoticed in the instant between scout's last look and their removal, or through a memory mapping.
- Trashing never copies. A file on a disk where the user can't create a trash stays, with "could not move to trash".
- Undo can't tell a file from one that replaced it within the same few milliseconds.
- Names longer than 245 bytes can't be trashed.
- Programs started from scout get no activation token, so the compositor may not give them the focus.
