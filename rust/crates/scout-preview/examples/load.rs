//! `load [--text] FILE...`: what the preview pane gets for each file, and how long it took.
//! `load --hold FILE...`: selects each for 40 ms, as a held key does, and times the last.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use scout_core::Cancel;
use scout_core::entry::FileEntry;
use scout_preview::{ImagePreview, Preview, PreviewOptions, load};

fn picture(image: &ImagePreview) -> String {
    let Some(frame) = image.frames.first() else { return format!("no frame, {}", image.caption) };
    let pixel = |x: u32, y: u32| {
        let at = (y * frame.width + x) as usize * 4;
        frame.rgba.get(at..at + 4).map_or(String::new(), |p| format!("#{:02x}{:02x}{:02x}{:02x}", p[3], p[0], p[1], p[2]))
    };
    let corners = [pixel(1, 1), pixel(frame.width.saturating_sub(2), 1), pixel(1, frame.height.saturating_sub(2))].join(" ");
    let delays: Vec<_> = image.frames.iter().take(4).map(|f| f.delay_ms).collect();
    format!(
        "{}x{} alpha={} frames={} repeat={:?} delays={delays:?} px={corners} [{}]",
        frame.width,
        frame.height,
        image.has_alpha,
        image.frames.len(),
        image.repeat,
        image.caption
    )
}

fn entry(path: PathBuf) -> std::io::Result<FileEntry> {
    let meta = path.metadata()?;
    let name = path.file_name().unwrap_or_default().to_owned();
    Ok(FileEntry { name, is_regular: meta.is_file(), size: meta.len(), path, ..FileEntry::default() })
}

/// 600×400, or a square of `PANE` pixels.
fn pane() -> PreviewOptions {
    let side = std::env::var("PANE").ok().and_then(|side| side.parse().ok());
    PreviewOptions { width: side.unwrap_or(600), height: side.unwrap_or(400), font: None }
}

fn hold(paths: Vec<PathBuf>) -> std::io::Result<()> {
    let entries = paths.into_iter().map(entry).collect::<Result<Vec<_>, _>>()?;
    let Some((last, passed)) = entries.split_last() else { return Ok(()) };
    std::thread::scope(|scope| {
        for file in passed {
            let cancel = Cancel::default();
            let loading = cancel.clone();
            scope.spawn(move || load(file, 1, None, &pane(), &loading));
            std::thread::sleep(Duration::from_millis(40));
            cancel.cancel();
        }
        let started = Instant::now();
        let shown = load(last, 1, None, &pane(), &Cancel::default()).is_some();
        println!(
            "{} after {}: {:.0} ms, shown={shown}",
            last.name.display(),
            passed.len(),
            started.elapsed().as_secs_f64() * 1000.0
        );
    });
    Ok(())
}

fn main() -> std::io::Result<()> {
    let mut whole_text = false;
    let mut arguments = std::env::args_os().skip(1).peekable();
    if arguments.next_if(|argument| argument == "--hold").is_some() {
        return hold(arguments.map(PathBuf::from).collect());
    }
    for argument in arguments {
        if argument == "--text" {
            whole_text = true;
            continue;
        }
        let entry = entry(PathBuf::from(argument).canonicalize()?)?;
        let started = Instant::now();
        let preview = load(&entry, 1, None, &pane(), &Cancel::default());
        let took = started.elapsed().as_secs_f64() * 1000.0;
        let shown = match preview {
            Some(Preview::Text(text)) if whole_text => {
                print!("{}", text.lines.join("\n"));
                continue;
            }
            Some(Preview::Text(text)) => {
                let colored = text.tokens.iter().filter(|line| line.len() > 1).count();
                format!("text, {} lines, {colored} colored, file={}", text.lines.len(), text.is_file_text)
            }
            Some(Preview::Image(image)) => picture(&image),
            Some(Preview::Pdf { image, page, pages }) => format!("page {page} of {pages:?}: {}", picture(&image)),
            Some(Preview::Info { description, note }) => format!("card: {description} / {note}"),
            None => "cancelled".into(),
        };
        println!("{}: {took:.0} ms, {shown}", entry.name.display());
    }
    Ok(())
}
