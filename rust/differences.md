# Differences from the Qt build

Everything else is meant to be the same, and is compared with the Qt build by `tools/parity`.
Tony decides on the first section before the switch. The others are for reference.

## What you would notice

1. **The left column is a little darker**, also in dialogs. The Qt build asks for this shade too, but its stylesheet overrides it
   until the theme changes.
2. **Code has other colors in places.** Rune's highlighter sorts words differently, and colors are moved to where they can be
   read. Some rarer languages show plain: see "Previews".
3. **Keys typed right after changing folders wait for the new folder**, for a second at most. The Qt build applies them to the
   folder before. Escape never waits, and calls the waiting keys off. So does opening the menu.
4. **The right-click menu opens when the button is let go**, not on the press, and with the menu key or Shift-F10, and j, k, h, l
   and Space work in it. If its file goes away or the marks change meanwhile, it still acts on what it was opened on, and the
   action says what is missing. The Qt build does nothing then.
5. **Shift moves files dropped from other programs.** The Qt build copies them. The cursor can still say "copy" until the drop,
   since the compositor doesn't tell scout about the key.
6. **A file dialog stays above the window that asked for it.** The Qt build opens a window of its own.
7. **Closing and zooming don't wait for a busy disk.** After a power cut, the last change of tabs or zoom may be forgotten.
8. **A previewed file that changes is shown again** at once. The Qt build shows the old contents until the cursor leaves.
9. **While a preview loads, the last one stays** for 0.15 seconds at most. Then the caption or "reading archive…" shows.
   `J` and `K` do nothing until the new preview is there.
   While `j` or `k` is held down, photos show as fast as they load, a little behind the cursor. The Qt build only shows files
   that load before the next key.
10. **Going back to a tab shows its files at once**, then lists the folder again.
11. **It takes more memory and processor time.** In a folder of 200 text files, drawn by the graphics card, an idle window takes
    about 210 MB and the Qt build 65; with 100,000 files 260 and 100. Holding `j` at 120 keys a second takes about half of one
    core, and the Qt build a twentieth. Both keep up with the keys.
12. **There is no `layered` theme.** `set theme layered` is an error here, and the palette doesn't offer it.
13. **Scrolling has other distances.** A notch of the mouse wheel moves a list by six rows, and by three in the Qt build. On a
    touchpad a slow drag moves less than in the Qt build, and a flick keeps going for a while where the Qt build stops at once.
14. **A key that is held down only moves, scrolls, zooms, marks and types.** Everything else needs a press each time: trashing,
    pasting, undoing, opening, closing, and the second key of a sequence such as `pp`. The Qt build repeats all of them. If the
    computer stalls, the release can arrive late and one tap then counts as several.

## Safer with files

- Nothing touches a copy that is still being made: "is still being copied". This also holds for a second scout.
- A copied access list never gives the copy's new group more than others get. In the Qt build it can for the instant before the
  mode is set.
  The same goes for a folder's default list, which is for what is made there later. A move that had to take rights from it keeps
  the original. The Qt build copies that list as it is and says nothing.
- A move to another disk that would lose a program's file capabilities keeps the original and says so. The Qt build drops them.
- When a failed bulk rename leaves files under other names and scout.log can't take the list, the card has all of it and scrolls.
  The Qt build says that they are listed in the log.
- Undoing the move of two names of one file works on a disk without creation times too. The Qt build leaves the second one alone
  there, since moving the first changes the only time it has to go by.
- While a copy or a move runs, renames and new files also keep away from a copy that had to be called "name (2)".
- A restore also keeps other tasks away from the item's info file in the trash, and trashing on another disk from the same name in
  the home trash.
- A folder is held open while something goes into it or into its trash, so a link that is swapped right then can't send that
  elsewhere. Undo to another disk also notices a file that was replaced right before it was copied.
- The check before a bulk rename waits 0.2 seconds at most for tasks that are starting, however many files there are. It says "in
  use" at once if one of them is. The Qt build waits for each file.
- A folder that can't be read to the end shows an error when it is listed. The Qt build shows the part it could read.
- Saving several files, or choosing a folder, says so when the folder is gone.
- A `state.json` that can't be read is left alone. The Qt build replaces it.

## Files and names

- Names that aren't UTF-8 work in every file operation, in tabs, dialogs and "Show in folder". The Qt build can't find such files.
  A bulk rename refuses to write such names.
- Very deep trees, and names of up to 255 bytes, can be copied and deleted.
- Failed copies and restores leave nothing behind: no hidden copy, no empty folders. The Qt build leaves the folders it made for
  something it then couldn't restore.
- Errors name the file as it will be called, not the hidden name it has while it is copied. Only "partial copy left behind" gives
  the hidden name, which is where to look for it.
- Creating something where a dangling symlink is says "already exists".
- A symlink given with a trailing slash is copied as the symlink. A file that claims to be empty but isn't is copied whole.
- Copying "/" is refused as copying a folder into itself.
- Without support for renames that never replace, a rename that can't remove the old name takes the new one back.
- Moves to another disk go in groups of up to 64 items or 3 seconds. A copy keeps its hidden name until it is on the disk.
  Cancelling takes back the ones that aren't done, and so does a disk that can't write them: "not moved, because …". The Qt build
  keeps such copies. One that was moved away meanwhile doesn't count as made.
  The cursor goes to the first in the order they were given. The Qt build counts what stayed on its disk first.
- A path given as `a/.` or `a/b/..` describes `a`. Trashing and bulk renames refuse it, as in the Qt build.
- Digits of two scripts side by side sort by script first.
- A folder on screen that is renamed, replaced, or reached through a changed symlink is noticed.
- Files in a folder that may be entered but not listed are described.

## Previews

- HEIC, AVIF, JPEG XL, WebP, PNG, JPEG, GIF, BMP, TIFF, TGA and SVG show. JPEG 2000, WBMP, MNG, old ICNS and formats only
  KImageFormats reads show the info card. XBM and XPM show as text.
- An image shows the info card over 200 megapixels, 256 MB of file, or 512 MB to decode: about 57 megapixels for HEIC, 43 for
  AVIF, 80 for a progressive JPEG with full color detail, 125 for a lossless one, 74 for a WebP that is lossless or has an alpha
  channel. JPEG XL in CMYK over 7 megapixels ignores its color profile. A BMP or GIF that was cut short shows the card; JPEGs
  still show what is there.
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
- Trashing never copies. A file on a disk where the user can't create a trash stays, with "can't trash it on this disk".
- Where a file system keeps no creation times (NFS, sshfs, ext3), a task that waited for another one leaves alone any file or folder
  that changed in between, even if it is still the same one.
- On overlayfs, a folder moved to another disk can stay behind empty, with an error: it gets a new creation time when what is in
  it goes.
- Undo can't tell a file from one that replaced it within the same few milliseconds.
- Without creation times, undoing a second bulk rename of the same files can be refused, as undoing the first changed the only time
  there is to go by.
- If a folder's default access list names a user, that user can read a copy made there of a file they couldn't read. `cp -p` does
  the same.
- A file can shut out its group and let in everybody else, as mode 0604 does. In a copy that gets another group, members of the old
  one count as everybody else.
- On a disk where every file has the same group (vfat, some network disks), a move of a file from another group keeps the original
  if that group may do more than others, as with mode 0640 or 0664.
- A new file can get the number of one that a running task has just deleted. Until that task ends, it can't be renamed: "a task is
  using it".
- Names longer than 245 bytes can't be trashed.
- Programs started from scout get no activation token, so the compositor may not give them the focus.
