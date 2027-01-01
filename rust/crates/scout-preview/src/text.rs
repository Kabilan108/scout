//! Text files, and hex dumps of everything else.

use scout_core::mime::MimeType;

pub const TEXT_BYTES: usize = 128 * 1024;
const TEXT_LINES: usize = 3000;
const HEX_BYTES: usize = 4096;
const SNIFFED_BYTES: usize = 8192;

const TEXT_TYPES: [&str; 12] = [
    "text/plain",
    "application/json",
    "application/xml",
    "application/javascript",
    "application/x-shellscript",
    "application/toml",
    "application/x-yaml",
    "application/yaml",
    "application/x-desktop",
    "application/sql",
    "application/x-wine-extension-ini",
    "application/x-zerosize",
];

/// The lines of a text file from its first [`TEXT_BYTES`], or `None` for one to show as a hex dump.
pub fn read(data: &[u8], mime: &MimeType) -> Option<Vec<String>> {
    if data.iter().take(SNIFFED_BYTES).any(|&b| b == 0) {
        return None;
    }
    let (mut text, valid) = decode(data);
    // A chunk boundary can split one multibyte character; tolerate that.
    if !valid && data.len() != TEXT_BYTES && !TEXT_TYPES.iter().any(|name| mime.inherits(name)) {
        return None;
    }
    if let Some((cut, _)) = text.match_indices('\n').nth(TEXT_LINES - 1) {
        text.truncate(cut);
    }
    Some(lines(&text))
}

/// Decodes UTF-8 as QStringDecoder: one U+FFFD per invalid byte, and nothing for a character cut off at the end.
fn decode(data: &[u8]) -> (String, bool) {
    let mut rest = data.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(data);
    let mut text = String::with_capacity(rest.len());
    let mut valid = true;
    loop {
        match std::str::from_utf8(rest) {
            Ok(good) => {
                text.push_str(good);
                return (text, valid);
            }
            Err(error) => {
                let (good, bad) = rest.split_at(error.valid_up_to());
                text.push_str(&String::from_utf8_lossy(good));
                let Some(length) = error.error_len() else { return (text, valid) };
                valid = false;
                text.extend(std::iter::repeat_n(char::REPLACEMENT_CHARACTER, length));
                rest = &bad[length..];
            }
        }
    }
}

/// Splits where a QTextDocument starts a new block.
pub fn lines(text: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find(['\n', '\r', '\u{2029}', '\u{FDD0}', '\u{FDD1}']) {
        found.push(rest[..at].to_owned());
        let ending = if rest[at..].starts_with("\r\n") { 2 } else { rest[at..].chars().next().map_or(1, char::len_utf8) };
        rest = &rest[at + ending..];
    }
    found.push(rest.to_owned());
    found
}

pub fn hex_dump(data: &[u8]) -> Vec<String> {
    let rows = data[..data.len().min(HEX_BYTES)].chunks(16).enumerate().map(|(row, bytes)| {
        let mut line = format!("{:08x}  ", row * 16);
        for i in 0..16 {
            line += &bytes.get(i).map_or("   ".to_owned(), |b| format!("{b:02x} "));
            if i == 7 {
                line.push(' ');
            }
        }
        line += " |";
        line.extend(bytes.iter().map(|&b| if (0x20..0x7f).contains(&b) { char::from(b) } else { '.' }));
        line.push('|');
        line
    });
    // The dump ends in a line break, which shows as one more empty line.
    rows.chain([String::new()]).collect()
}
