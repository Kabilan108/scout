# Differences from the Qt build

Each needs Tony's approval before the switch.

- The right-click menu is drawn inside the window, so it scrolls in a small one.
- Image formats only KImageFormats reads show the info card.
- `map` works with an emoji as a key. The Qt build splits it into two halves, so the binding never runs.
- A tab in a folder whose name isn't valid UTF-8 is restored. `state.json` holds its exact path under `tab-urls`, which the Qt build ignores.
- A `state.json` that can't be read, for example because of its permissions, is left alone and saving fails. The Qt build treats it as empty and replaces it.
- A base16 color with an alpha channel (`#AARRGGBB`) is drawn opaque.
- File dialogs and "Show in folder" keep the bytes of names that aren't valid UTF-8. Qt replaced them and lost the file.
- An "&" in a dialog's accept label or folder name is dropped from the button as in Qt, but makes no Alt shortcut.
- Saving several files: when no free name is left the dialog says so (Qt returned an empty path), and a "%1" in a name stays as it is.
- Dialog filters don't know POSIX classes such as `[[:digit:]]`. No toolkit is known to send them.
- The idle service gives up its names, keeps answering late calls, then exits. If the bus goes away it exits with 1 once its windows are closed; Qt waited out the idle time and exited with 0.
- Saving where the target can't be checked (name too long, folder not searchable) shows the error. Qt took the name for free and accepted it.
- Dialog requests are refused when a file to save is named "", "." or "..", or when their handle is already in use. Qt opened the dialog.
- A dialog's starting folder or file counts only as an absolute path. Qt resolved relative ones against the service's own folder.
- Names that put digits of two scripts side by side or against each other (`٣` and `10`) sort by script first. Qt's rule gives these no consistent order, which Rust's sort can panic on.
- A folder that fails halfway through being read shows the error. Qt shows the part it read as if it were everything.
- A shown folder that is renamed, deleted and made again, or reached through a symlink that now points elsewhere is noticed and watched again. Qt stops watching until something else reloads it.
- A path given as `a/.` or `a/b/..` describes `a`. Qt gives `a`'s path with the size, times and permissions of the folder above it, and the name `.` or `..`.
- Files in a folder that may be entered but not listed are described. Qt shows them as empty.
- Pasting `file://localhost/a` gives `/a`, and a file URL with any other host is ignored. Qt makes `//localhost/a` and `//other/a`, which don't exist.
- A paste that falls back to plain text always copies. Qt moves the files if another format on the clipboard said "cut", even though that format named none of them.
- Relative folders in `PATH` are ignored. Qt looks in them from the folder scout runs in, then starts what it found from the folder being browsed.
- An action or app that is a script without a `#!` line runs with `/bin/sh`. Qt says "Exec format error".
- File types come only from shared-mime-info's `mime.cache` files. Qt also reads folders where update-mime-database never ran, and has a built-in copy for systems without shared-mime-info.
- scout.log: a Rust panic is logged as "F crash: panic in thread … at file:line:column: message, backtrace follows", with the backtrace indented under it. `--report` shows it like a crash.
- scout.log: a crash backtrace leaves out the signal handler's own frames, and names functions the binary doesn't export.
- scout.log: Rune prints its own warnings to stderr only, where Qt's went to the log. Its `rune-log` messages can be logged once the app sets a logger.
- `scout --report` names Rune's revision where it named Qt's version.
- JPEG 2000, WBMP, MNG and old ICNS (without PNG inside) images show the info card too: nothing in the Rust build decodes them. XBM and XPM images show as text.
- Animated GIF and WebP frames are all decoded before they play, in 192 MB at most (the first frame shows at once). Longer
  animations are shrunk, to half the pane's side at most, then play every second, third, … frame at the same speed. Decoding
  stops after 5 seconds, and the animation is what was reached by then.
- Animations over 24 megapixels a frame show their first frame only.
- An image shows the info card when it has over 200 megapixels, its file is over 256 MB, or decoding it would take over 512 MB
  besides the file: over about 57 megapixels for HEIC, 43 for AVIF, 80 for a progressive JPEG with full color detail and 125 for a lossless one.
  Qt's limit is 256 MB of pixels.
- JPEG XL images in CMYK over about 7 megapixels have their inks mixed without their color profile.
- pdftoppm, pdfinfo and ffmpegthumbnailer are stopped after 20 seconds. Qt waits for ever.
- An archive listing stops after 10 seconds, or 8 GB unpacked to get past compressed contents, and says so in its last line.
- TGA images show. Qt takes most of them for cursor files and fails.
- A BMP or single-frame GIF that was cut short shows the info card. Qt draws the part that's there. JPEGs still do.
- SVG sizes in mm, cm or in follow the web's 96 dpi, Qt's 90, so the caption's size differs. An SVG with neither size nor
  viewBox is 100×100, where Qt measures the drawing.
- SVG text uses the app's font for every family.
- Highlighting comes from Rune's lexers, so colors fall on slightly different words. Lines over 20 KB stay plain, and a file
  gets half a second. These have no lexer and show plain: AsciiDoc, reStructuredText, man pages, PostScript, RTF,
  .gitignore, fstab, Doxyfile, Ninja, qmake, Graphviz, YARA, linker scripts, sed, M4, ANTLR, FlatBuffers, Cap'n Proto, Robot,
  Agda, Stan, log files, SRT and VTT subtitles, email, vCard and iCalendar, Debian control and changelog files.
- Scripts with no telling name or type are highlighted by their `#!` line, which Qt doesn't look at.
- Icons for actions follow a photo's EXIF orientation.
- With more tabs than fit, the first ones are cut off beside the path. Qt draws the path over them.
- Going back to a tab shows the files it had at once and then lists its folder again. Qt keeps the other tab's files on screen
  until the listing is there.
- The which-key card shows its longest label whole. Qt measures the column a little too narrow and cuts it: "Go to the first entry (or line …".

File operations (C1):

- Names that aren't UTF-8 can be copied, moved, trashed, restored and renamed. The Qt build can't find such files.
- Trees deeper than the longest path (4,096 bytes) or the open file limit are copied and deleted instead of failing.
- Files with names of up to 255 bytes can be copied, moved to another file system and bulk renamed. The Qt build fails from 232 bytes.
- Cleaning up a failed copy also removes finished read-only folders in it. The Qt build leaves the hidden partial copy behind.
- A single file that fails halfway no longer adds "partial copy left behind" to its errors, since nothing is left.
- A failed restore or undo, or a name that can't be created, leaves no new parent folders behind.
- Creating something where a dangling symlink is says "already exists". The Qt build says "could not create".
- Without RENAME_NOREPLACE, a rename that can't remove the old name takes the new one back. The Qt build leaves both.
- A folder that can't be read to the end fails the copy. The Qt build copies what it could read and reports success.
- A file that reports size 0 but has contents is always read to its end. The Qt build trusts `copy_file_range` when that says there
  is nothing to copy. Both copy /proc/version whole on Linux 6.18.
- A symlink given with a trailing slash is copied or moved as the symlink. The Qt build copies the folder behind it.
- Copying "/" is refused as copying a folder into itself, and linking to it as "Invalid argument". The Qt build links it as " (2)".

Trash (C1). Where these differ, it is from Qt's library:

- Trashing never overwrites a trashed file that has lost its info file, and fails if the original can't be removed. Qt does the
  first, and reports the second as done with the file in both places.
- Trashing works for a named pipe on another file system, where Qt hangs, and for a dangling symlink whose name is already in the
  trash, where Qt fails.
- The folders above the home trash are created, for example on a new profile. Qt fails.
- A home trash that can't be opened doesn't stop files on other mounts from going to the trash there. In Qt it does.
- On other mounts, `files` and `info` have to be real folders owned by the user, and a `.Trash` that can't be listed is used. Qt follows
  symlinks for the first, and passes over the second.
- Info files can only be read by the user (0600), and never record a path with "..".
- An info file whose path has a NUL, or leads out of its mount through "..", counts as unknown.

Bulk rename (C1):

- Renaming a folder together with something inside it is refused, also when a symlink leads there. The Qt build can leave the inner
  file under a hidden name.
- Names and edited lines that aren't UTF-8 are refused, where the Qt build puts U+FFFD into the new names. A line with a NUL is
  refused, where the Qt build cuts the name off there.
- A byte order mark at the start is ignored as in the Qt build, unless the first name really starts with one.
- A carriage return at the end of a name is kept. The Qt build strips it when it reads the edited file, and offers to rename such
  files.
- A previewed file that is written to, replaced or changes its permissions is shown again. Qt keeps showing what it first
  read until the cursor leaves. The place a text was scrolled to and a PDF's page stay.
- While a preview loads, the last one stays, for 0.15 seconds at most. Then the file's caption shows, or "reading archive…".
  Qt shows those at once.
- An image that was cut down for a small pane is drawn again when the pane or the display's scale grows. Qt stretches it.
- Highlighting uses the theme's own colors, moved to where they can be read: comments are darker than Qt's on light themes
  and lighter on dark ones.
- `J` and `K` do nothing until the preview of the file under the cursor is there. Qt scrolls the one before.
- Byte counts in the properties are grouped with commas in every locale.
- The which-key card shows its longest label whole. Qt measures the column a little too narrow and cuts it: "Go to the first entry (or line …".
- The right-click menu opens when the button is let go, where Qt opens it on the press.
- The menu key and Shift-F10 open the menu under the cursor's row. In Qt they do nothing. In the menu j, k, h and l work
  like the arrows, and Space like Enter.
- Rune tells programs it starts no activation token: it has them for global shortcuts only, not for a key pressed in a window.
  Qt gives none either.
- With Shift, Ctrl or both pressed during a drag, the keys held at the drop decide. The cursor can still show the operation without
  them: sway tells no window about keys during a drag, niri only the one with the keyboard, so not scout for another program's
  drag. In those cases Qt also does what the cursor shows, a copy for Shift over files from another program.
- Under a drag, folders are listed again only after it ends, so that rows don't move under the pointer.
- A folder dropped on itself is refused. Qt starts a task that fails.
- Lists on cards scroll with a touchpad. Qt drops steps smaller than a wheel's notch, so they stay put.
- Finder results with the same score and length keep the order they were found in. Qt's order among them is arbitrary.
- scout.log: messages from libwayland itself (Qt's `captureWaylandLog`) aren't logged. Rune speaks Wayland without libwayland.
- `scout --report` also redacts the home folder where Qt shows it: after a host in a URL (`file://localhost/home/you`), with encoded or doubled slashes, `.` or `..` in it, as `$HOME` or `~you`, and under its real path when `/home` is a symlink.
- `scout --report` redacts a file name that holds a line break to its end. Qt stops at the break and shows the rest of the name.
- `scout --report` starts its log lines at the start of an entry, so it can show a few more than 50, and shows the panic that led to an abort along with it.
- `scout --version` names the commit without "-dirty".

File operations (C1):

- Names that aren't UTF-8 can be copied, moved, trashed, restored and renamed. The Qt build can't find such files.
- Trees deeper than the longest path (4,096 bytes) or the open file limit are copied and deleted instead of failing.
- Files with names of up to 255 bytes can be copied, moved to another file system and bulk renamed. The Qt build fails from 232 bytes.
- Cleaning up a failed copy also removes finished read-only folders in it. The Qt build leaves the hidden partial copy behind.
- A single file that fails halfway no longer adds "partial copy left behind" to its errors, since nothing is left.
- A failed restore or undo, or a name that can't be created, leaves no new parent folders behind.
- Creating something where a dangling symlink is says "already exists". The Qt build says "could not create".
- Without RENAME_NOREPLACE, a rename that can't remove the old name takes the new one back. The Qt build leaves both.
- A folder that can't be read to the end fails the copy. The Qt build copies what it could read and reports success.
- A file that reports size 0 but has contents is always read to its end. The Qt build trusts `copy_file_range` when that says there
  is nothing to copy. Both copy /proc/version whole on Linux 6.18.
- A symlink given with a trailing slash is copied or moved as the symlink. The Qt build copies the folder behind it.
- Deleting never empties a file system that is mounted inside the folder. The mount and the folders above it stay, with "is a mount
  point". The same goes for the source of a move to another file system. The Qt build deletes what is on the mount.
- A move to another file system waits until the copies are on the disk before it removes the originals, and shows "writing to the
  disk…". If the disk reports an error, or the move is cancelled meanwhile, nothing is moved. The Qt build removes the originals at
  once, and a power cut or an unplugged disk can then lose the files.
- Such a move handles items that go from one folder to one other together, up to 64 of them or 3 seconds' worth. Cancelling takes back
  the ones that aren't done yet. An original also stays when the folder its copy went into has been moved away meanwhile.
- Two tasks whose files could overlap take turns, in the order they were started, also when a mount or a symlink hides that they do.
  The Qt build runs them together, and deleting a folder while something is being moved into it can lose files for good.
- No task, in this process or another scout, touches a copy that is still being made: it says "is still being copied".
- Copies have exactly the original's mode, except setuid and setgid on files. The Qt build applies the umask to files.
- Copies keep the user's extended attributes and access lists. The Qt build drops them. Where the file system has no access lists, a
  copy of a file with one is for its owner only, since the mode alone can't say whom the list kept out.
- Nobody else can read a copy until it is finished. In the Qt build, it has the original's mode from the start.
- Copying "/" is refused as copying a folder into itself, and linking to it as "Invalid argument". The Qt build links it as " (2)".

Trash (C1). Where these differ, it is from Qt's library:

- Trashing never overwrites a trashed file that has lost its info file, and fails if the original can't be removed. Qt does the
  first, and reports the second as done with the file in both places.
- Trashing works for a named pipe on another file system, where Qt hangs, and for a dangling symlink whose name is already in the
  trash, where Qt fails.
- The folders above the home trash are created, for example on a new profile. Qt fails.
- A home trash that can't be opened doesn't stop files on other mounts from going to the trash there. In Qt it does.
- On other mounts, `files` and `info` have to be real folders owned by the user, and a `.Trash` that can't be listed is used. Qt follows
  symlinks for the first, and passes over the second.
- Info files can only be read by the user (0600), and never record a path with "..".
- An info file whose path has a NUL, or leads out of its mount through "..", counts as unknown.

Bulk rename (C1):

- When one name can't be changed, all names stay as they were, and the message gives the old and the new one. The Qt build keeps the
  renames that worked.
- Names are only hidden for a moment to break up a circle, such as two files that swap names, and one at a time. The Qt build hides
  all of them first, and leaves them so if it is killed.
- Listing an entry twice is refused, and so is renaming a folder together with something inside it, also when a symlink leads there.
  The Qt build can leave the inner file under a hidden name.
- Names and edited lines that aren't UTF-8 are refused, where the Qt build puts U+FFFD into the new names. A line with a NUL is
  refused, where the Qt build cuts the name off there.
- A byte order mark at the start is ignored as in the Qt build, unless the first name really starts with one.
- A carriage return at the end of a name is kept. The Qt build strips it when it reads the edited file, and offers to rename such
  files.

The same as in the Qt build, and listed here because it can surprise (C1):

- Hard links become separate copies, holes in sparse files are filled, and copied symlinks get new times.
- Files can still change unnoticed in the instant between scout's last look and their removal, or through a memory mapping.
- Two scout processes don't take turns. If one is deleting the folder that the other moves something into, just when the copies get
  their final names, files can be lost. While the copies are being made, or when the folder is only moved or trashed, nothing is.
- Trashing never copies. A file on a mount where the user can't create a trash stays where it is, with "could not move to trash".
- Undo can't tell a file from one that replaced it within the same few milliseconds.
- Names longer than 245 bytes can't be trashed.
- Lists on cards scroll with a touchpad. Qt drops steps smaller than a wheel's notch, so they stay put.
- Finder results with the same score and length keep the order they were found in. Qt's order among them is arbitrary.
- `A` puts the cursor before the "/" that makes it a folder, so typing a name creates that folder here. The Qt build puts it after,
  so "photos" becomes `/photos` and fails with "could not create /photos".
- Copying or cutting text in a prompt drops files cut or copied before, as copying in another program does. The Qt build keeps them.

File dialogs and the service (U6):

- A file dialog belongs to the window that asked for it: it stays above it and is modal, where the compositor supports that. The
  Qt build opens it as a window of its own.
- The file type and the caller's own choices open as a list inside the window, drawn like scout's other cards. After a click on
  them or on a checkbox, keys go where they went before. In the Qt build they stay with what was clicked, so `j` does nothing.
  Enter only picks from the list; in the Qt build it can also open the folder under the cursor.
- Only a wheel's notches change a closed drop-down. In the Qt build a touchpad does too.
- In a narrow dialog the hint is cut first, with "…", then the other labels. The Qt build squeezes the name field to one letter.
- Opening a file whose name isn't UTF-8 while saving puts its name in the field, and Enter replaces that file wherever the cursor
  is by then. The Qt build makes a new file with U+FFFD in its name.
- A dialog whose window can't be opened is answered "failed". Keys typed after a dialog was answered do nothing.
- Windows of one service zoom and take `set theme` and `set font` each for itself. The Qt build changes all that are open.
- A card's hint that is wider than the card is cut at its edge. In Qt it runs on past it.
- The parent column has the darker shade the Qt build asks for but only shows after a change of theme: its stylesheet
  overrides the color when the window opens.
- A dialog closes when the program that asked for it goes away. The Qt build misses that if it happens right after asking.
- The parent column of a dialog has the same darker background as in other windows. The Qt build paints it like the middle one.
- Zoom and tabs are remembered without waiting for the disk. The Qt build waits, which holds up closing and zooming for seconds while
  the disk is busy. After a power cut the last change may be forgotten.
- Trashing that fails leaves no empty trash folder behind.
- If the file a tab remembers was renamed in another tab, the cursor goes to the row it had. The Qt build may go to the first row.
- Alt with a letter or digit types nothing in a prompt. In the Qt build it types the character.
- Saving as "name/" says there is no such folder unless there is one. The Qt build saves a file called "name", or offers to replace it.
- Choosing a folder, or saving several files into one, says so when the folder is gone by then. The Qt build answers with it.
- Escape acts at once while a folder is being read, and calls off the keys typed before it that still wait. In the Qt build no
  key waits.
- In a dialog too narrow for a useful piece of the hint, there is none.
- A line separates a dialog's bar from the columns, since both have the same color on the left.
- Closing a window of the service while it copies or deletes doesn't wait for that to stop. The service stays until it has.
- The rows of the right-click menu act on the files it was opened on, even if another program took them away meanwhile. In the Qt build
  Open, Copy, Cut, Rename, Move to Trash, Copy Path and Other Application take whatever is under the cursor by then.
- Keys typed before a folder is listed are dropped when the menu opens. They would act behind it, or on the file it was opened on.
- Keys typed right after changing folders wait until the new folder is listed, for a second at most. The Qt build applies them to
  the folder before.
- After zooming, the list scrolls so that the cursor stays in sight.
- `new-tab some/folder` counts from the folder on screen. In the Qt build it counts from the one scout was started in.
- Dragging a row ends visual mode and leaves the marked range as it was.
- A click on the tab that is already on screen does nothing, and a click on another one closes an open prompt first.
