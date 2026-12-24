//! What the preview pane shows, loaded off the UI thread. Owner: C5. Qt source: preview.cpp.
//! No views here: the app draws a [`Preview`].

use std::path::Path;
use std::sync::Arc;

use scout_core::Cancel;
use scout_core::entry::FileEntry;

/// Where and how big the pane is, in device pixels, and what SVG text is drawn with.
#[derive(Clone, Debug)]
pub struct PreviewOptions {
    pub width: u32,
    pub height: u32,
    pub dark: bool,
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
    /// Per line: `(byte length, token)`, covering the line in order.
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
    /// One, or an animation's.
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

/// Loads a file's preview (never a folder's) on the calling thread. `page` is for PDFs.
/// Returns `None` once cancelled, and kills any helper program.
pub fn load(
    _entry: &FileEntry,
    _page: u32,
    _options: &PreviewOptions,
    _cancel: &Cancel,
) -> Option<Preview> {
    todo!("C5")
}
/// An action's icon: one-color ones redrawn in `ink`. `None` if it can't be read.
pub fn icon(_path: &Path, _size: u32, _ink: [u8; 3]) -> Option<Frame> {
    todo!("C5")
}
