//! What the preview pane shows, loaded off the UI thread. Owner: C5. Qt source: preview.cpp.
//! No views here: the app draws a [`Preview`].

use std::path::Path;
use std::sync::Arc;

use scout_core::Cancel;
use scout_core::entry::FileEntry;

/// The pane in device pixels, before Qt's clamps (imageTargetSize in preview.cpp), and the font for SVG text.
#[derive(Clone, Debug)]
pub struct PreviewOptions {
    pub width: u32,
    pub height: u32,
    pub font: Option<Arc<[u8]>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Token {
    Plain,
    Comment,
    Keyword,
    String,
    Number,
    Type,
    Function,
    Variable,
    Constant,
    Operator,
    Punctuation,
    Tag,
    Attribute,
    Heading,
    Emphasis,
    Link,
    Added,
    Removed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextPreview {
    /// Without line endings.
    pub lines: Vec<String>,
    /// Empty when nothing is highlighted. Otherwise one entry per line: `(byte length, token)` runs covering it.
    pub tokens: Vec<Vec<(u32, Token)>>,
    /// Line numbers make sense: a file's text, not a hex dump or a listing.
    pub is_file_text: bool,
}

#[derive(Clone, Debug)]
pub struct Frame {
    /// Straight-alpha RGBA, `width * height * 4` bytes.
    pub rgba: Arc<[u8]>,
    pub width: u32,
    pub height: u32,
    pub delay_ms: u32,
}

#[derive(Clone, Debug)]
pub struct ImagePreview {
    /// One, or an animation's. None when a PDF page after the first can't be drawn; the caption says so.
    pub frames: Vec<Frame>,
    pub has_alpha: bool,
    pub caption: String,
}

#[derive(Clone, Debug)]
pub enum Preview {
    Text(TextPreview),
    Image(ImagePreview),
    /// `page` counts from 1. `pages` is `None` when pdfinfo can't tell.
    Pdf {
        image: ImagePreview,
        page: u32,
        pages: Option<u32>,
    },
    /// The file card, with the type's description and an extra line such as "empty file".
    Info {
        description: String,
        note: String,
    },
}

/// Loads a file's preview (never a folder's) on the calling thread. `page` is for PDFs; `pages` is
/// their count from an earlier load, so turning a page doesn't run pdfinfo again.
/// Returns `None` once cancelled, and kills any helper program.
pub fn load(_entry: &FileEntry, _page: u32, _pages: Option<u32>, _options: &PreviewOptions, _cancel: &Cancel) -> Option<Preview> {
    todo!("C5")
}
/// An action's icon, `size` device pixels: ones in a single black, white or grey tone are redrawn in `ink`. `None` if it can't be read.
pub fn icon(_path: &Path, _size: u32, _ink: [u8; 3]) -> Option<Frame> {
    todo!("C5")
}
