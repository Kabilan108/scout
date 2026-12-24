# Differences from the Qt build

Each needs Tony's approval before the switch.

- The right-click menu is drawn inside the window, so it scrolls in a small one.
- Image formats only KImageFormats reads show the info card.
- JPEG 2000, WBMP, MNG and old ICNS (without PNG inside) images show the info card too: nothing in the Rust build decodes them. XBM and XPM images show as text.
- Animated GIF and WebP frames are all decoded before they play, in 192 MB at most (the first frame shows at once). Longer
  animations are shrunk, to half the pane's side at most, then play every second, third, … frame at the same speed. Decoding
  stops after 5 seconds, and the animation is what was reached by then.
- Animations over 24 megapixels a frame show their first frame only.
- An image shows the info card when it has over 200 megapixels, its file is over 256 MB, or decoding it would take over 512 MB
  besides the file: about 57 megapixels for HEIC, 43 for AVIF, 74 for progressive JPEG. Qt's limit is 256 MB of pixels.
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
