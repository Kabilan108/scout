//! File types from the freedesktop shared-mime-info database, chosen the way QMimeDatabase does.
//!
//! Reads the `mime.cache` files update-mime-database writes, whose layout is in the
//! shared-mime-info specification, "The mime.cache files". Their order decides between types
//! that match equally well, so the lookups below walk them exactly as Qt does.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::Read;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

const OCTET_STREAM: &str = "application/octet-stream";
const PLAIN_TEXT: &str = "text/plain";
const MAGIC_BYTES: u64 = 16 * 1024;
const BETWEEN_CHECKS: Duration = Duration::from_secs(5);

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

/// One set of `mime` folders. The app uses [`MimeDatabase::shared`]; tests may load their own.
#[derive(Debug, Default)]
pub struct MimeDatabase {
    /// The one that wins first.
    layers: Vec<Layer>,
    /// For comments, the preferred one first. Empty for English.
    languages: Vec<String>,
    comments: Mutex<HashMap<String, String>>,
}

#[derive(Debug)]
struct Layer {
    folder: PathBuf,
    cache: Cache,
    /// Types whose globs in the layers below don't count.
    without_globs: HashSet<String>,
    types: OnceLock<HashSet<String>>,
}

/// Which files a database was read from, to notice an update.
type Stamp = Vec<(PathBuf, i64, i64, u64)>;

struct Shared {
    database: Arc<MimeDatabase>,
    stamp: Stamp,
    checked: Instant,
}

impl MimeDatabase {
    /// The user's database. Picks up types installed while scout runs.
    pub fn shared() -> Arc<Self> {
        static SHARED: Mutex<Option<Shared>> = Mutex::new(None);
        let mut shared = SHARED.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(current) = shared.as_mut() {
            if current.checked.elapsed() < BETWEEN_CHECKS {
                return current.database.clone();
            }
            current.checked = Instant::now();
            if current.stamp == stamp(&data_folders()) {
                return current.database.clone();
            }
        }
        let data = data_folders();
        let stamp = stamp(&data);
        let database = Arc::new(Self { languages: languages(|name| std::env::var(name).ok()), ..Self::load(&data) });
        *shared = Some(Shared { database: database.clone(), stamp, checked: Instant::now() });
        database
    }

    /// `data` holds folders like /usr/share, the ones that win first.
    pub fn load(data: &[PathBuf]) -> Self {
        Self { layers: data.iter().filter_map(|d| Layer::load(d.join("mime"))).collect(), ..Self::default() }
    }

    fn resolve(&self, name: &str) -> String {
        self.layers.iter().find_map(|l| l.cache.alias(name)).unwrap_or(name).to_owned()
    }

    fn parents_of(&self, name: &str) -> Vec<String> {
        let mut found: Vec<String> = Vec::new();
        for parent in self.layers.iter().flat_map(|l| l.cache.parents(name)) {
            if !found.iter().any(|f| f == parent) {
                found.push(parent.to_owned());
            }
        }
        if found.is_empty() {
            let group = name.split('/').next().unwrap_or_default();
            if group == "text" && name != PLAIN_TEXT {
                found.push(PLAIN_TEXT.into());
            } else if !["inode", "all", "fonts", "print", "uri"].contains(&group) && name != OCTET_STREAM {
                found.push(OCTET_STREAM.into());
            }
        }
        found
    }

    pub fn ancestors(&self, name: &str) -> Vec<String> {
        let mut found = Vec::new();
        self.collect_ancestors(&self.resolve(name), &mut found);
        found
    }

    fn collect_ancestors(&self, name: &str, found: &mut Vec<String>) {
        let mut new = self.parents_of(name);
        new.retain(|p| !found.contains(p));
        found.extend(new.iter().cloned());
        for parent in new {
            self.collect_ancestors(&parent, found);
        }
    }

    fn inherits(&self, name: &str, ancestor: &str) -> bool {
        let ancestor = self.resolve(ancestor);
        let mut seen = HashSet::new();
        let mut open = vec![self.resolve(name)];
        while let Some(name) = open.pop() {
            if name == ancestor {
                return true;
            }
            for parent in self.parents_of(&name) {
                let parent = self.resolve(&parent);
                if seen.insert(parent.clone()) {
                    open.push(parent);
                }
            }
        }
        false
    }

    pub fn aliases_of(&self, name: &str) -> Vec<String> {
        let mut found: Vec<String> = Vec::new();
        for alias in self.layers.iter().flat_map(|l| l.cache.aliases_of(name)) {
            if !found.iter().any(|f| f == alias) {
                found.push(alias.to_owned());
            }
        }
        found
    }

    fn describe(&self, name: &str) -> MimeType {
        let mut comments = self.comments.lock().unwrap_or_else(PoisonError::into_inner);
        let comment = match comments.get(name) {
            Some(comment) => comment.clone(),
            None => {
                let comment = self.read_comment(name).unwrap_or_else(|| name.to_owned());
                comments.insert(name.to_owned(), comment.clone());
                comment
            }
        };
        MimeType { name: name.to_owned(), comment }
    }

    fn read_comment(&self, name: &str) -> Option<String> {
        self.layers.iter().find_map(|layer| {
            let read = |name: &str| std::fs::read_to_string(layer.folder.join(format!("{name}.xml"))).ok();
            let text = read(&name.to_lowercase()).or_else(|| read(name))?;
            pick_comment(&comments_in(&text), &self.languages)
        })
    }

    /// The real name of a type the database lists, given its name or an alias.
    fn known(&self, name: &str) -> Option<String> {
        let name = self.resolve(name);
        (name == OCTET_STREAM || self.layers.iter().any(|l| l.types().contains(&name))).then_some(name)
    }

    pub fn for_mime(&self, mime: &str) -> Option<MimeType> {
        self.known(mime).map(|name| self.describe(&name))
    }

    fn by_glob(&self, name: &str) -> GlobMatches {
        let mut found = GlobMatches::default();
        let exact: Vec<char> = name.chars().collect();
        let lower: Vec<char> = name.to_lowercase().chars().collect();
        if exact.is_empty() {
            return found;
        }
        for (i, layer) in self.layers.iter().enumerate() {
            let excluded = |mime: &str| self.layers[..i].iter().any(|above| above.without_globs.contains(mime));
            let cache = &layer.cache;
            let _ = cache.match_globs(LITERALS, &exact, &lower, &excluded, &mut found)
                || cache.match_suffix(&lower, false, &excluded, &mut found)
                || cache.match_suffix(&exact, true, &excluded, &mut found)
                || cache.match_globs(GLOBS, &exact, &lower, &excluded, &mut found);
        }
        found
    }

    pub fn for_name(&self, name: &str) -> MimeType {
        if name.ends_with('/') {
            return self.describe("inode/directory");
        }
        self.best_name(&self.by_glob(name))
    }

    fn best_name(&self, globs: &GlobMatches) -> MimeType {
        let known = globs.best.iter().min().and_then(|name| self.known(name));
        self.describe(known.as_deref().unwrap_or(OCTET_STREAM))
    }

    pub fn for_path(&self, path: &Path) -> MimeType {
        if let Ok(meta) = path.metadata() {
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
        }
        let mut globs = self.by_glob(&path.file_name().unwrap_or_default().to_string_lossy());
        if let [only] = &globs.all[..] {
            match self.known(only) {
                Some(name) => return self.describe(&name),
                None => globs = GlobMatches::default(),
            }
        }
        if let Some(sniffed) = read_start(path).and_then(|data| self.sniff(&data)) {
            if globs.all.is_empty() || globs.best.contains(&sniffed) {
                return self.describe(&sniffed);
            }
            if let Some(name) = globs.all.iter().find(|g| self.inherits(g, &sniffed)) {
                return self.describe(&self.resolve(name));
            }
        }
        self.best_name(&globs)
    }

    /// `None` when the bytes say nothing about the type.
    fn sniff(&self, data: &[u8]) -> Option<String> {
        if data.is_empty() {
            return Some("application/x-zerosize".into());
        }
        let mut best: Option<(usize, &str)> = None;
        for found in self.layers.iter().filter_map(|l| l.cache.magic(data)) {
            if found.0 > best.map_or(0, |b| b.0) {
                best = Some(found);
            }
        }
        match best {
            Some((_, name)) => Some(name.to_owned()),
            None => looks_like_text(data).then(|| PLAIN_TEXT.to_owned()),
        }
    }
}

/// The types whose globs match a name, gathered from every layer.
#[derive(Default)]
struct GlobMatches {
    /// Those with the heaviest and then longest pattern.
    best: Vec<String>,
    /// Those and the lighter ones, the best first.
    all: Vec<String>,
    weight: usize,
    length: usize,
}

impl GlobMatches {
    fn add(&mut self, mime: &str, weight: usize, length: usize) {
        if self.all.iter().any(|m| m == mime) {
            return;
        }
        if weight < self.weight {
            self.all.push(mime.to_owned());
            return;
        }
        let replaces = weight > self.weight || length > self.length;
        if !replaces && length < self.length {
            return;
        }
        if replaces {
            self.best.clear();
            self.weight = weight;
            self.length = length;
            self.all.insert(0, mime.to_owned());
        } else {
            self.all.push(mime.to_owned());
        }
        self.best.push(mime.to_owned());
    }
}

impl Layer {
    fn load(folder: PathBuf) -> Option<Self> {
        let cache = Cache::new(std::fs::read(folder.join("mime.cache")).ok()?)?;
        let globs = read_lossy(&folder.join("globs2"));
        let without_globs = globs
            .lines()
            .filter_map(|line| line.strip_suffix(":__NOGLOBS__")?.split_once(':'))
            .map(|(_, mime)| mime.to_owned())
            .collect();
        Some(Self { folder, cache, without_globs, types: OnceLock::new() })
    }

    fn types(&self) -> &HashSet<String> {
        self.types.get_or_init(|| read_lossy(&self.folder.join("types")).lines().map(str::to_owned).collect())
    }
}

/// The bytes of a mime.cache. Every read is checked, so a damaged file finds nothing.
struct Cache(Vec<u8>);

// Where the header keeps the offset of each list.
const ALIASES: usize = 4;
const PARENTS: usize = 8;
const LITERALS: usize = 12;
const SUFFIXES: usize = 16;
const GLOBS: usize = 20;
const MAGIC: usize = 24;

/// Deeper than any real rule, so a damaged file can't recurse without end.
const MAX_RULE_DEPTH: usize = 32;

impl std::fmt::Debug for Cache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Cache({} bytes)", self.0.len())
    }
}

impl Cache {
    fn new(bytes: Vec<u8>) -> Option<Self> {
        let version = bytes.first_chunk::<4>()?;
        matches!(version, [0, 1, 0, 1 | 2]).then_some(Self(bytes))
    }

    fn number(&self, at: usize) -> Option<usize> {
        let bytes = self.0.get(at..)?.first_chunk::<4>()?;
        usize::try_from(u32::from_be_bytes(*bytes)).ok()
    }

    /// The string whose offset is stored at `at`.
    fn text(&self, at: usize) -> Option<&str> {
        let bytes = self.0.get(self.number(at)?..)?;
        let end = bytes.iter().position(|&b| b == 0)?;
        std::str::from_utf8(&bytes[..end]).ok()
    }

    /// Offsets of the entries of a list that starts with its length.
    fn entries(&self, list: Option<usize>, size: usize) -> impl Iterator<Item = usize> {
        let start = list.unwrap_or(self.0.len());
        let count = self.number(start).unwrap_or(0).min(self.0.len() / size);
        (0..count).map(move |i| start + 4 + i * size)
    }

    /// The entry for `key` in a list of string pairs sorted by the first.
    fn lookup(&self, list: usize, key: &str) -> Option<usize> {
        let start = self.number(list)?;
        let (mut low, mut high) = (0, self.number(start)?);
        while low < high {
            let middle = (low + high) / 2;
            let entry = start + 4 + middle * 8;
            match self.text(entry)?.cmp(key) {
                std::cmp::Ordering::Less => low = middle + 1,
                std::cmp::Ordering::Greater => high = middle,
                std::cmp::Ordering::Equal => return Some(entry),
            }
        }
        None
    }

    fn alias(&self, name: &str) -> Option<&str> {
        self.text(self.lookup(ALIASES, name)? + 4)
    }

    fn aliases_of(&self, name: &str) -> impl Iterator<Item = &str> {
        self.entries(self.number(ALIASES), 8)
            .filter(move |&entry| self.text(entry + 4) == Some(name))
            .filter_map(|entry| self.text(entry))
    }

    fn parents(&self, name: &str) -> impl Iterator<Item = &str> {
        let list = self.lookup(PARENTS, name).and_then(|entry| self.number(entry + 4));
        self.entries(list, 4).filter_map(|entry| self.text(entry))
    }

    /// Weight, and whether the pattern is case-sensitive.
    fn flags(&self, at: usize) -> Option<(usize, bool)> {
        self.number(at).map(|flags| (flags & 0xff, flags & 0x100 != 0))
    }

    fn match_globs(
        &self,
        list: usize,
        exact: &[char],
        lower: &[char],
        excluded: &dyn Fn(&str) -> bool,
        found: &mut GlobMatches,
    ) -> bool {
        let mut any = false;
        for entry in self.entries(self.number(list), 12) {
            let (Some(pattern), Some(mime), Some((weight, case_sensitive))) =
                (self.text(entry), self.text(entry + 4), self.flags(entry + 8))
            else {
                continue;
            };
            let matches = if case_sensitive {
                glob_matches(&pattern.chars().collect::<Vec<_>>(), exact)
            } else {
                glob_matches(&pattern.to_lowercase().chars().collect::<Vec<_>>(), lower)
            };
            if matches && !excluded(mime) {
                found.add(mime, weight, pattern.chars().count());
                any = true;
            }
        }
        any
    }

    /// Patterns like *.txt, kept as a tree of their characters from the last to the first.
    fn match_suffix(
        &self,
        name: &[char],
        case_sensitive: bool,
        excluded: &dyn Fn(&str) -> bool,
        found: &mut GlobMatches,
    ) -> bool {
        let Some(tree) = self.number(SUFFIXES) else { return false };
        let (Some(count), Some(first)) = (self.number(tree), self.number(tree + 4)) else { return false };
        self.match_node(count, first, name, name.len(), case_sensitive, excluded, found)
    }

    #[allow(clippy::too_many_arguments)]
    fn match_node(
        &self,
        count: usize,
        first: usize,
        name: &[char],
        end: usize,
        case_sensitive: bool,
        excluded: &dyn Fn(&str) -> bool,
        found: &mut GlobMatches,
    ) -> bool {
        let Some(position) = end.checked_sub(1) else { return false };
        let wanted = name[position] as usize;
        if wanted == 0 {
            return false; // Marks the end of a pattern in the tree.
        }
        let (mut low, mut high) = (0, count);
        let node = loop {
            if low >= high {
                return false;
            }
            let middle = (low + high) / 2;
            let node = first + middle * 12;
            match self.number(node) {
                None => return false,
                Some(c) if c < wanted => low = middle + 1,
                Some(c) if c > wanted => high = middle,
                Some(_) => break node,
            }
        };
        let (Some(children), Some(offset)) = (self.number(node + 4), self.number(node + 8)) else { return false };
        // A pattern never matches the whole name: ".txt" is a hidden file, not text by extension.
        if position > 1 && self.match_node(children, offset, name, position, case_sensitive, excluded, found) {
            return true;
        }
        let mut any = false;
        for leaf in (0..children).map(|i| offset + i * 12).take_while(|&leaf| self.number(leaf) == Some(0)) {
            let (Some(mime), Some((weight, only_exact))) = (self.text(leaf + 4), self.flags(leaf + 8)) else { continue };
            if !excluded(mime) && (case_sensitive || !only_exact) {
                found.add(mime, weight, name.len() - position + 1);
                any = true;
            }
        }
        any
    }

    /// Priority and type of the first rule that matches; the file has the highest first.
    fn magic(&self, data: &[u8]) -> Option<(usize, &str)> {
        let list = self.number(MAGIC)?;
        let first = self.number(list + 8)?;
        for entry in (0..self.number(list)?).map(|i| first + i * 16) {
            if self.rules_match(self.number(entry + 8)?, self.number(entry + 12)?, data, 0) {
                return Some((self.number(entry)?, self.text(entry + 4)?));
            }
        }
        None
    }

    /// A rule matches with its own bytes and, when it has rules below it, one of those.
    fn rules_match(&self, count: usize, first: usize, data: &[u8], depth: usize) -> bool {
        depth < MAX_RULE_DEPTH
            && (0..count).map_while(|i| self.rule(first + i * 32)).any(|rule| {
                rule.matches(data) && (rule.children == 0 || self.rules_match(rule.children, rule.first_child, data, depth + 1))
            })
    }

    fn rule(&self, at: usize) -> Option<MagicRule<'_>> {
        let length = self.number(at + 12)?;
        let bytes = |offset: usize| self.0.get(offset..offset.checked_add(length)?);
        let mask = match self.number(at + 20)? {
            0 => None,
            offset => Some(bytes(offset)?),
        };
        Some(MagicRule {
            start: self.number(at)?,
            range: self.number(at + 4)?,
            value: bytes(self.number(at + 16)?)?,
            mask,
            children: self.number(at + 24)?,
            first_child: self.number(at + 28)?,
        })
    }
}

struct MagicRule<'a> {
    start: usize,
    /// How many positions from `start` on to try.
    range: usize,
    value: &'a [u8],
    mask: Option<&'a [u8]>,
    children: usize,
    first_child: usize,
}

impl MagicRule<'_> {
    fn matches(&self, data: &[u8]) -> bool {
        let Some(data) = data.get(self.start..).filter(|_| !self.value.is_empty()) else { return false };
        data.windows(self.value.len()).take(self.range).any(|window| match self.mask {
            None => window == self.value,
            Some(mask) => window.iter().zip(self.value).zip(mask).all(|((d, v), m)| d & m == v & m),
        })
    }
}

fn data_folders() -> Vec<PathBuf> {
    let set = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty());
    let user = set("XDG_DATA_HOME").map(PathBuf::from).filter(|p| p.is_absolute());
    let user = user.or_else(|| Some(PathBuf::from(set("HOME")?).join(".local/share")));
    let system = set("XDG_DATA_DIRS").unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    let mut folders: Vec<PathBuf> = Vec::new();
    for folder in user.into_iter().chain(std::env::split_paths(&system)) {
        if folder.is_absolute() && !folders.contains(&folder) {
            folders.push(folder);
        }
    }
    folders
}

fn stamp(data: &[PathBuf]) -> Stamp {
    let caches = data.iter().map(|d| d.join("mime/mime.cache"));
    caches.filter_map(|c| c.metadata().ok().map(|m| (c, m.mtime(), m.mtime_nsec(), m.ino()))).collect()
}

/// The user's languages as the database spells them, up to the first English one.
fn languages(variable: impl Fn(&str) -> Option<String>) -> Vec<String> {
    let set = |name: &str| variable(name).filter(|v| !v.is_empty());
    let plain = |locale: &str| locale.split(['.', '@']).next().unwrap_or_default().to_owned();
    let locale = ["LC_ALL", "LC_MESSAGES", "LANG"].into_iter().find_map(set).map(|l| plain(&l)).unwrap_or_default();
    if ["", "C", "POSIX"].contains(&locale.as_str()) {
        return Vec::new();
    }
    let wanted = set("LANGUAGE").map_or_else(|| vec![locale], |list| list.split(':').map(plain).collect());
    let mut found = Vec::new();
    for language in wanted.iter().filter(|l| !l.is_empty()) {
        if ["C", "en", "en_US"].contains(&language.as_str()) {
            break;
        }
        found.push(language.clone());
        if let Some((short, _)) = language.split_once('_') {
            if short == "en" {
                break;
            }
            found.push(short.to_owned());
        }
    }
    found
}

/// Each comment in a type's XML file, with its language or "".
fn comments_in(xml: &str) -> Vec<(&str, String)> {
    xml.split("<comment")
        .skip(1)
        .filter_map(|rest| {
            let (attributes, rest) = rest.split_once('>')?;
            let (text, _) = rest.split_once("</comment>")?;
            let language = attributes.split_once("xml:lang=").and_then(|(_, value)| value.split(['"', '\'']).nth(1));
            Some((language.unwrap_or_default(), unescape(text)))
        })
        .collect()
}

fn pick_comment(comments: &[(&str, String)], languages: &[String]) -> Option<String> {
    let wanted = languages.iter().map(String::as_str).chain([""]);
    wanted.filter_map(|l| comments.iter().find(|(language, text)| *language == l && !text.is_empty())).map(|c| c.1.clone()).next()
}

fn read_lossy(path: &Path) -> String {
    String::from_utf8_lossy(&std::fs::read(path).unwrap_or_default()).into_owned()
}

fn read_start(path: &Path) -> Option<Vec<u8>> {
    let mut data = Vec::new();
    let file = File::open(path).ok()?;
    // What was read before an error still counts.
    let _ = file.take(MAGIC_BYTES).read_to_end(&mut data);
    Some(data)
}

fn unescape(text: &str) -> String {
    text.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&amp;", "&")
}

/// Control characters near the start, other than tabs and line ends, mean binary.
fn looks_like_text(data: &[u8]) -> bool {
    data.starts_with(b"\xFE\xFF")
        || data.starts_with(b"\xFF\xFE")
        || !data.iter().take(128).any(|&b| b < 32 && !matches!(b, b'\t' | b'\n' | b'\r'))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn comments_follow_the_language() {
        let xml =
            "<comment>A &lt;b&gt; &amp;amp;</comment><comment xml:lang=\"de\">Deutsch</comment><comment xml:lang='pt'></comment>";
        let comments = comments_in(xml);
        let pick =
            |languages: &[&str]| pick_comment(&comments, &languages.iter().map(|&l| l.to_owned()).collect::<Vec<_>>()).unwrap();
        assert_eq!(pick(&[]), "A <b> &amp;");
        assert_eq!(pick(&["de_AT", "de"]), "Deutsch");
        assert_eq!(pick(&["pt"]), "A <b> &amp;");
        assert_eq!(pick(&["fr", "de"]), "Deutsch");
    }

    #[test]
    fn languages_come_from_the_locale() {
        let ask = |set: &[(&str, &str)]| {
            languages(|name| set.iter().find(|(key, _)| *key == name).map(|(_, value)| (*value).to_owned()))
        };
        assert!(ask(&[]).is_empty());
        assert!(ask(&[("LANG", "en_US.UTF-8")]).is_empty());
        assert!(ask(&[("LANG", "de_DE.UTF-8"), ("LC_ALL", "C")]).is_empty());
        assert_eq!(ask(&[("LANG", "de_DE.UTF-8")]), ["de_DE", "de"]);
        assert_eq!(ask(&[("LANG", "de_DE"), ("LC_MESSAGES", "sr_RS@latin")]), ["sr_RS", "sr"]);
        assert_eq!(ask(&[("LANG", "de_DE"), ("LANGUAGE", "fr:en:es")]), ["fr"]);
        assert_eq!(ask(&[("LANG", "en_GB.UTF-8")]), ["en_GB"]);
    }

    #[test]
    fn damaged_databases_find_nothing_and_never_panic() {
        let source = std::env::var_os("SCOUT_MIME_DIR").expect("SCOUT_MIME_DIR names shared-mime-info's share folder");
        let good = std::fs::read(Path::new(&source).join("mime/mime.cache")).unwrap();
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("mime");
        std::fs::create_dir(&folder).unwrap();
        let ask = |bytes: &[u8]| {
            std::fs::write(folder.join("mime.cache"), bytes).unwrap();
            let db = MimeDatabase::load(&[root.path().to_owned()]);
            for name in ["a.txt", "a.tar.gz", "README", "core.1", "Makefile"] {
                db.for_name(name);
            }
            db.sniff(b"#!/bin/sh\n");
            db.ancestors("text/x-csrc");
            db.aliases_of("text/x-csrc");
        };
        for length in [0, 3, 4, 40, 41, good.len() / 3, good.len() / 2, good.len() - 1] {
            ask(&good[..length]);
        }
        for list in (4..40).step_by(4) {
            for value in [[0; 4], [0xff; 4], [0, 0, 0, 4]] {
                let mut bad = good.clone();
                bad[list..list + 4].copy_from_slice(&value);
                ask(&bad);
            }
        }
        let mut state = 1u32;
        for _ in 0..40 {
            let mut bad = good.clone();
            for _ in 0..200 {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let at = state as usize % bad.len();
                bad[at] = (state >> 24) as u8;
            }
            bad[..4].copy_from_slice(&[0, 1, 0, 2]);
            ask(&bad);
        }
    }

    #[test]
    fn without_a_database_names_stand_for_themselves() {
        let db = MimeDatabase::load(&[]);
        let folder = tempfile::tempdir().unwrap();
        assert_eq!(db.for_path(folder.path()).name, "inode/directory");
        assert_eq!(db.for_name("a.txt").name, OCTET_STREAM);
        assert_eq!(db.for_mime("text/plain"), None);
    }
}
