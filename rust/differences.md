# Differences from the Qt build

Each needs Tony's approval before the switch.

- The right-click menu is drawn inside the window, so it scrolls in a small one.
- Image formats only KImageFormats reads show the info card.

File operations (C1):

- Names that aren't UTF-8 can be copied, moved, trashed, restored and renamed. The Qt build can't find such files.
- Trees deeper than the longest path (4,096 bytes) or the open file limit are copied and deleted instead of failing.
- Cleaning up a failed copy also removes finished read-only folders in it. The Qt build leaves the hidden partial copy behind.
- A failed restore or undo removes the parent folders it had made.
- Without RENAME_NOREPLACE, a rename that can't remove the old name takes the new one back. The Qt build leaves both.
- Bulk rename refuses to rename a folder together with something inside it. The Qt build can leave the inner file under a hidden name.
- Trashing never overwrites a trashed file that has lost its info file, and fails if the original can't be removed. Qt's
  library does the first, and reports the second as done with the file in both places.
- Trashing works for a named pipe on another file system, where Qt's library hangs, and for a dangling symlink whose name is
  already in the trash, where it fails.
- A folder that can't be read to the end fails the copy. The Qt build copies what it could read and reports success.
- Bulk rename refuses names and edited lines that aren't UTF-8, where the Qt build puts U+FFFD into the new names.
- Bulk rename keeps a carriage return at the end of a name. The Qt build strips it when it reads the edited file, and offers to
  rename such files.
- Copying "/" is refused as copying a folder into itself.
