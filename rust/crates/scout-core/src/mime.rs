//! File types from the freedesktop shared-mime-info database, chosen the way QMimeDatabase does.

use std::collections::{BTreeSet, HashMap};
use std::fs::File;
use std::io::Read;
use std::os::unix::fs::FileTypeExt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

const OCTET_STREAM: &str = "application/octet-stream";
const PLAIN_TEXT: &str = "text/plain";
const MAGIC_BYTES: u64 = 16 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MimeType {
    /// "text/x-rust"
    pub name: String,
    /// "Rust source code"
    pub comment: String,
}

impl MimeType {
    /// This type or an ancestor is `name`.
    pub fn inherits(&self, name: &str) -> bool {
        MimeDatabase::shared().inherits(&self.name, name)
    }
    /// Nearest first, without this type.
    pub fn ancestors(&self) -> Vec<String> {
        MimeDatabase::shared().ancestors(&self.name)
    }
    pub fn aliases(&self) -> Vec<String> {
        MimeDatabase::shared().aliases_of(&self.name)
    }
}

/// By name, then by content when the name doesn't settle it. "inode/directory" for folders.
pub fn for_path(path: &Path) -> MimeType {
    MimeDatabase::shared().for_path(path)
}
pub fn for_name(name: &str) -> MimeType {
    MimeDatabase::shared().for_name(name)
}
/// By type name or alias.
pub fn for_mime(mime: &str) -> Option<MimeType> {
    MimeDatabase::shared().for_mime(mime)
}

struct Glob {
    weight: u32,
    mime: String,
    pattern: Vec<char>,
    case_sensitive: bool,
}

struct MagicRule {
    indent: usize,
    offset: usize,
    value: Vec<u8>,
    mask: Option<Vec<u8>>,
    range: usize,
}

struct Magic {
    priority: u32,
    mime: String,
    rules: Vec<MagicRule>,
}

/// One set of `mime` folders. The app uses [`MimeDatabase::shared`]; tests may load their own.
#[derive(Default)]
pub struct MimeDatabase {
    folders: Vec<PathBuf>,
    globs: Vec<Glob>,
    parents: HashMap<String, Vec<String>>,
    aliases: HashMap<String, String>,
    magic: Vec<Magic>,
}

impl MimeDatabase {
    pub fn shared() -> &'static Self {
        static SHARED: OnceLock<MimeDatabase> = OnceLock::new();
        SHARED.get_or_init(|| Self::load(&data_folders()))
    }

    /// `data` holds folders like /usr/share, the ones that win first.
    pub fn load(data: &[PathBuf]) -> Self {
        let mut db = Self { folders: data.iter().map(|d| d.join("mime")).collect(), ..Self::default() };
        for folder in db.folders.clone().iter().rev() {
            for line in lines(&folder.join("globs2")) {
                db.add_glob(&line);
            }
            for line in lines(&folder.join("subclasses")) {
                if let Some((child, parent)) = line.split_once(' ') {
                    let parents = db.parents.entry(child.into()).or_default();
                    if !parents.iter().any(|p| p == parent) {
                        parents.push(parent.into());
                    }
                }
            }
            for line in lines(&folder.join("aliases")) {
                if let Some((alias, name)) = line.split_once(' ') {
                    db.aliases.insert(alias.into(), name.into());
                }
            }
            if let Ok(bytes) = std::fs::read(folder.join("magic")) {
                db.magic.extend(parse_magic(&bytes));
            }
        }
        db.magic.sort_by_key(|m| std::cmp::Reverse(m.priority));
        db
    }

    fn add_glob(&mut self, line: &str) {
        let mut parts = line.splitn(4, ':');
        let (Some(weight), Some(mime), Some(pattern)) = (parts.next(), parts.next(), parts.next()) else { return };
        if pattern == "__NOGLOBS__" {
            self.globs.retain(|g| g.mime != mime);
            return;
        }
        let case_sensitive = parts.next().is_some_and(|flags| flags.split(',').any(|f| f == "cs"));
        let Ok(weight) = weight.parse() else { return };
        self.globs.push(Glob { weight, mime: mime.into(), pattern: pattern.chars().collect(), case_sensitive });
    }

    fn resolve<'a>(&'a self, name: &'a str) -> &'a str {
        self.aliases.get(name).map_or(name, String::as_str)
    }

    fn parents_of(&self, name: &str) -> Vec<String> {
        match self.parents.get(name) {
            Some(parents) => parents.clone(),
            None if name.starts_with("text/") && name != PLAIN_TEXT => vec![PLAIN_TEXT.into()],
            None if name.starts_with("inode/") || name.starts_with("all/") || name == OCTET_STREAM => Vec::new(),
            None => vec![OCTET_STREAM.into()],
        }
    }

    pub fn ancestors(&self, name: &str) -> Vec<String> {
        let mut found: Vec<String> = Vec::new();
        let mut next = self.parents_of(self.resolve(name));
        while !next.is_empty() {
            let mut following = Vec::new();
            for parent in next {
                let parent = self.resolve(&parent).to_owned();
                if !found.contains(&parent) {
                    following.extend(self.parents_of(&parent));
                    found.push(parent);
                }
            }
            next = following;
        }
        found
    }

    fn inherits(&self, name: &str, ancestor: &str) -> bool {
        let ancestor = self.resolve(ancestor);
        self.resolve(name) == ancestor || self.ancestors(name).iter().any(|a| a == ancestor)
    }

    fn aliases_of(&self, name: &str) -> Vec<String> {
        let mut found: Vec<_> =
            self.aliases.iter().filter(|(_, target)| *target == name).map(|(alias, _)| alias.clone()).collect();
        found.sort();
        found
    }

    fn describe(&self, name: &str) -> MimeType {
        let comment = self.folders.iter().find_map(|folder| {
            let text = std::fs::read_to_string(folder.join(format!("{name}.xml"))).ok()?;
            let start = text.find("<comment>")? + "<comment>".len();
            let end = start + text[start..].find("</comment>")?;
            Some(unescape(&text[start..end]))
        });
        MimeType { name: name.into(), comment: comment.unwrap_or_else(|| name.into()) }
    }

    fn for_mime(&self, mime: &str) -> Option<MimeType> {
        let name = self.resolve(mime);
        let known = name == OCTET_STREAM || self.folders.iter().any(|f| f.join(format!("{name}.xml")).exists());
        known.then(|| self.describe(name))
    }

    /// The types whose best glob matches: heaviest, then longest pattern.
    fn by_glob(&self, name: &str) -> BTreeSet<&str> {
        let exact: Vec<char> = name.chars().collect();
        let lower: Vec<char> = name.to_lowercase().chars().collect();
        let mut best = (0, 0);
        let mut found = BTreeSet::new();
        for glob in &self.globs {
            let rank = (glob.weight, glob.pattern.len());
            if rank < best || !glob_matches(&glob.pattern, if glob.case_sensitive { &exact } else { &lower }) {
                continue;
            }
            if rank > best {
                found.clear();
                best = rank;
            }
            found.insert(glob.mime.as_str());
        }
        found
    }

    fn for_name(&self, name: &str) -> MimeType {
        self.describe(self.by_glob(name).first().copied().unwrap_or(OCTET_STREAM))
    }

    pub fn for_path(&self, path: &Path) -> MimeType {
        let Ok(meta) = path.metadata() else {
            return self.for_name(&path.file_name().unwrap_or_default().to_string_lossy());
        };
        let kind = meta.file_type();
        let special = [
            (kind.is_dir(), "inode/directory"),
            (kind.is_char_device(), "inode/chardevice"),
            (kind.is_block_device(), "inode/blockdevice"),
            (kind.is_fifo(), "inode/fifo"),
            (kind.is_socket(), "inode/socket"),
        ];
        if let Some((_, name)) = special.iter().find(|(is, _)| *is) {
            return self.describe(name);
        }
        let globs = self.by_glob(&path.file_name().unwrap_or_default().to_string_lossy());
        if globs.len() == 1 {
            return self.describe(globs.first().expect("one match"));
        }
        let mut data = Vec::new();
        let readable = File::open(path).and_then(|f| f.take(MAGIC_BYTES).read_to_end(&mut data)).is_ok();
        let sniffed = if readable { self.sniff(&data) } else { None };
        if let Some(sniffed) = sniffed {
            let name = globs.iter().find(|g| self.inherits(g, sniffed)).copied().unwrap_or(sniffed);
            return self.describe(name);
        }
        match globs.first() {
            Some(name) => self.describe(name),
            None if readable && data.is_empty() => self.describe("application/x-zerosize"),
            None if readable && looks_like_text(&data) => self.describe(PLAIN_TEXT),
            None => self.describe(OCTET_STREAM),
        }
    }

    fn sniff(&self, data: &[u8]) -> Option<&str> {
        self.magic.iter().find(|m| rules_match(&m.rules, 0, data)).map(|m| m.mime.as_str())
    }
}

fn data_folders() -> Vec<PathBuf> {
    let set = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty());
    let user = set("XDG_DATA_HOME").map(PathBuf::from).or_else(|| Some(PathBuf::from(set("HOME")?).join(".local/share")));
    let system = set("XDG_DATA_DIRS").unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    user.into_iter().chain(std::env::split_paths(&system)).collect()
}

fn lines(path: &Path) -> Vec<String> {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    text.lines().filter(|l| !l.is_empty() && !l.starts_with('#')).map(str::to_owned).collect()
}

fn unescape(text: &str) -> String {
    text.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&amp;", "&")
}

/// As QMimeDatabase: control characters other than whitespace mean binary.
fn looks_like_text(data: &[u8]) -> bool {
    if data.starts_with(b"\xFE\xFF") || data.starts_with(b"\xFF\xFE") {
        return true;
    }
    !data.iter().take(128).any(|&b| b < 32 && !matches!(b, 9 | 10 | 12 | 13))
}

fn glob_matches(pattern: &[char], name: &[char]) -> bool {
    let Some((&first, rest)) = pattern.split_first() else { return name.is_empty() };
    match first {
        '*' => (0..=name.len()).any(|skip| glob_matches(rest, &name[skip..])),
        '?' => !name.is_empty() && glob_matches(rest, &name[1..]),
        '[' => {
            let Some(end) = rest.iter().skip(1).position(|&c| c == ']').map(|i| i + 1) else {
                return name.first() == Some(&'[') && glob_matches(rest, &name[1..]);
            };
            let Some(&c) = name.first() else { return false };
            let (negated, set) = match rest[0] {
                '!' | '^' => (true, &rest[1..end]),
                _ => (false, &rest[..end]),
            };
            let mut inside = false;
            let mut i = 0;
            while i < set.len() {
                if i + 2 < set.len() && set[i + 1] == '-' {
                    inside |= set[i] <= c && c <= set[i + 2];
                    i += 3;
                } else {
                    inside |= set[i] == c;
                    i += 1;
                }
            }
            inside != negated && glob_matches(&rest[end + 1..], &name[1..])
        }
        c => name.first() == Some(&c) && glob_matches(rest, &name[1..]),
    }
}

/// A rule matches with its own bytes and, when it has deeper rules below it, one of those.
fn rules_match(rules: &[MagicRule], indent: usize, data: &[u8]) -> bool {
    let mut i = 0;
    while i < rules.len() {
        let below = i + 1 + rules[i + 1..].iter().take_while(|r| r.indent > indent).count();
        if rules[i].matches(data) && (below == i + 1 || rules_match(&rules[i + 1..below], indent + 1, data)) {
            return true;
        }
        i = below;
    }
    false
}

impl MagicRule {
    fn matches(&self, data: &[u8]) -> bool {
        (self.offset..self.offset + self.range).any(|start| {
            data.get(start..start + self.value.len()).is_some_and(|window| match &self.mask {
                None => window == self.value,
                Some(mask) => window.iter().zip(&self.value).zip(mask).all(|((d, v), m)| d & m == v & m),
            })
        })
    }
}

/// The binary format described in the shared-mime-info specification, "The magic files".
fn parse_magic(bytes: &[u8]) -> Vec<Magic> {
    let mut found: Vec<Magic> = Vec::new();
    let Some(mut rest) = bytes.strip_prefix(b"MIME-Magic\0\n") else { return found };
    while !rest.is_empty() {
        if rest[0] == b'[' {
            let Some(end) = rest.iter().position(|&b| b == b'\n') else { break };
            let header = String::from_utf8_lossy(&rest[1..end.saturating_sub(1)]).into_owned();
            let Some((priority, mime)) = header.split_once(':') else { break };
            found.push(Magic { priority: priority.parse().unwrap_or(0), mime: mime.into(), rules: Vec::new() });
            rest = &rest[end + 1..];
        } else {
            let (Some(magic), Some((rule, after))) = (found.last_mut(), parse_rule(rest)) else { break };
            magic.rules.push(rule);
            rest = after;
        }
    }
    found
}

/// `[indent]>offset=<length><value>[&mask][~word size][+range]\n`
fn parse_rule(bytes: &[u8]) -> Option<(MagicRule, &[u8])> {
    let (indent, rest) = number(bytes);
    let (offset, rest) = number(rest.strip_prefix(b">")?);
    let rest = rest.strip_prefix(b"=")?;
    let length = usize::from(u16::from_be_bytes([*rest.first()?, *rest.get(1)?]));
    let mut value = rest.get(2..2 + length)?.to_vec();
    let mut rest = &rest[2 + length..];
    let mut mask = None;
    if let Some(after) = rest.strip_prefix(b"&") {
        mask = Some(after.get(..length)?.to_vec());
        rest = &after[length..];
    }
    if let Some(after) = rest.strip_prefix(b"~") {
        let (word, after) = number(after);
        if cfg!(target_endian = "little") && word? > 1 {
            value.chunks_mut(word?).for_each(<[u8]>::reverse);
            mask.iter_mut().for_each(|m| m.chunks_mut(word.unwrap_or(1)).for_each(<[u8]>::reverse));
        }
        rest = after;
    }
    let mut range = 1;
    if let Some(after) = rest.strip_prefix(b"+") {
        let (n, after) = number(after);
        range = n?;
        rest = after;
    }
    let end = rest.iter().position(|&b| b == b'\n')?;
    Some((MagicRule { indent: indent.unwrap_or(0), offset: offset?, value, mask, range }, &rest[end + 1..]))
}

fn number(bytes: &[u8]) -> (Option<usize>, &[u8]) {
    let digits = bytes.iter().take_while(|b| b.is_ascii_digit()).count();
    (std::str::from_utf8(&bytes[..digits]).ok().and_then(|d| d.parse().ok()), &bytes[digits..])
}
