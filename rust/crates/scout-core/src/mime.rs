//! File types from the freedesktop shared-mime-info database, chosen the way QMimeDatabase does.
//!
//! Reads the `mime.cache` files update-mime-database writes, whose layout is in the
//! shared-mime-info specification, "The mime.cache files". Their order decides between types
//! that match equally well, so the lookups below walk them exactly as Qt does. Like Qt they
//! compare magic values as stored, whatever the word size: the host16 and host32 rules match
//! big-endian files only, unless the database lists both orders.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::Read;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, RwLock, TryLockError};
use std::time::{Duration, Instant};

const OCTET_STREAM: &str = "application/octet-stream";
const PLAIN_TEXT: &str = "text/plain";
const MAGIC_BYTES: u64 = 16 * 1024;
const BETWEEN_CHECKS: Duration = Duration::from_secs(5);
/// Answers of [`MimeDatabase::inherits`] that are kept. Every preview asks the same few questions.
const MOST_ANSWERS: usize = 10_000;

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
    comments: RwLock<HashMap<String, String>>,
    /// By type and ancestor. A database that changed on disk is loaded as a new one.
    inherited: RwLock<HashMap<String, HashMap<String, bool>>>,
}

#[derive(Debug)]
struct Layer {
    folder: PathBuf,
    cache: Cache,
    /// Sorted by their lowercase form, and otherwise in the file's order.
    literals: Vec<Literal>,
    /// Patterns that aren't in the tree of suffixes.
    globs: Vec<Glob>,
    /// Types whose globs in the layers below don't count.
    without_globs: HashSet<String>,
    types: OnceLock<HashSet<String>>,
}

/// A name without wildcards, like Makefile.
#[derive(Debug)]
struct Literal {
    lower: String,
    text: String,
    rule: NameRule,
}

#[derive(Debug)]
struct Glob {
    pattern: Pattern,
    rule: NameRule,
}

/// What a matching name says.
#[derive(Debug)]
struct NameRule {
    mime: String,
    weight: usize,
    /// Of the pattern, in characters.
    length: usize,
    case_sensitive: bool,
}

/// Which files a database was read from, to notice an update: time, length and inode.
type Stamp = Vec<(PathBuf, i64, i64, u64, u64)>;

/// The database in use. Lookups never wait for the disk once there is one: the thread that finds
/// a check due reads the files, and the others go on with what is there, however long it takes.
struct Current {
    /// Held by the one thread that looks for a newer database, so none can put an older one back.
    reloading: Mutex<()>,
    /// Milliseconds since the first load.
    checked: AtomicU64,
    state: RwLock<(Arc<MimeDatabase>, Stamp)>,
}

impl Current {
    fn new(database: Arc<MimeDatabase>, stamp: Stamp) -> Self {
        Self { reloading: Mutex::new(()), checked: AtomicU64::new(0), state: RwLock::new((database, stamp)) }
    }

    /// `reload` gets the stamp in use and answers with a newer database, if there is one.
    fn get(&self, now: Duration, reload: impl Fn(&Stamp) -> Option<(Arc<MimeDatabase>, Stamp)>) -> Arc<MimeDatabase> {
        let now = u64::try_from(now.as_millis()).unwrap_or(u64::MAX);
        let due = || {
            let since = now.saturating_sub(self.checked.load(Ordering::Acquire));
            u128::from(since) >= BETWEEN_CHECKS.as_millis()
        };
        if due() {
            let turn = match self.reloading.try_lock() {
                Ok(turn) => Some(turn),
                Err(TryLockError::Poisoned(turn)) => Some(turn.into_inner()),
                Err(TryLockError::WouldBlock) => None,
            };
            // Another thread may have finished between the question and the lock.
            if turn.is_some() && due() {
                let stamp = self.state.read().unwrap_or_else(PoisonError::into_inner).1.clone();
                if let Some(newer) = reload(&stamp) {
                    *self.state.write().unwrap_or_else(PoisonError::into_inner) = newer;
                }
                self.checked.store(now, Ordering::Release);
            }
        }
        self.state.read().unwrap_or_else(PoisonError::into_inner).0.clone()
    }
}

impl MimeDatabase {
    /// The user's database. Picks up types installed while scout runs.
    pub fn shared() -> Arc<Self> {
        static CURRENT: OnceLock<(Instant, Current)> = OnceLock::new();
        let load =
            |data: &[PathBuf]| Arc::new(Self { languages: languages(|name| std::env::var(name).ok()), ..Self::load(data) });
        let (start, current) = CURRENT.get_or_init(|| {
            let data = data_folders();
            let stamp = stamp(&data);
            (Instant::now(), Current::new(load(&data), stamp))
        });
        current.get(start.elapsed(), |old| {
            let data = data_folders();
            let new = stamp(&data);
            (new != *old).then(|| (load(&data), new))
        })
    }

    /// `data` holds folders like /usr/share, the ones that win first.
    pub fn load(data: &[PathBuf]) -> Self {
        Self { layers: data.iter().filter_map(|d| Layer::load(d.join("mime"))).collect(), ..Self::default() }
    }

    fn resolve<'a>(&'a self, name: &'a str) -> &'a str {
        self.layers.iter().find_map(|l| l.cache.alias(name)).unwrap_or(name)
    }

    /// In the order of the layers, and maybe more than once.
    fn parents_of<'a>(&'a self, name: &str) -> Vec<&'a str> {
        let mut found: Vec<&str> = self.layers.iter().flat_map(|l| l.cache.parents(name)).collect();
        if found.is_empty() {
            let group = name.split('/').next().unwrap_or_default();
            if group == "text" && name != PLAIN_TEXT {
                found.push(PLAIN_TEXT);
            } else if !["inode", "all", "fonts", "print", "uri"].contains(&group) && name != OCTET_STREAM {
                found.push(OCTET_STREAM);
            }
        }
        found
    }

    pub fn ancestors(&self, name: &str) -> Vec<String> {
        let name = self.resolve(name);
        let mut found: Vec<&str> = Vec::new();
        let mut seen = HashSet::from([name]);
        let mut open = vec![name];
        while let Some(next) = open.pop() {
            let first = found.len();
            found.extend(self.parents_of(next).into_iter().filter(|&parent| seen.insert(parent)));
            open.extend(found[first..].iter().rev());
        }
        found.into_iter().map(str::to_owned).collect()
    }

    /// `name` is `ancestor`, or one of its ancestors is.
    pub fn inherits(&self, name: &str, ancestor: &str) -> bool {
        let known = self.inherited.read().unwrap_or_else(PoisonError::into_inner);
        if let Some(&answer) = known.get(name).and_then(|answers| answers.get(ancestor)) {
            return answer;
        }
        drop(known);
        let answer = self.is_below(name, ancestor);
        let mut known = self.inherited.write().unwrap_or_else(PoisonError::into_inner);
        if known.values().map(HashMap::len).sum::<usize>() < MOST_ANSWERS {
            known.entry(name.to_owned()).or_default().insert(ancestor.to_owned(), answer);
        }
        answer
    }

    fn is_below(&self, name: &str, ancestor: &str) -> bool {
        let ancestor = self.resolve(ancestor);
        let mut seen = HashSet::new();
        let mut open = vec![self.resolve(name)];
        while let Some(name) = open.pop() {
            if name == ancestor {
                return true;
            }
            let parents = self.parents_of(name).into_iter().map(|parent| self.resolve(parent));
            open.extend(parents.filter(|&parent| seen.insert(parent)));
        }
        false
    }

    pub fn aliases_of(&self, name: &str) -> Vec<String> {
        let mut seen = HashSet::new();
        let aliases = self.layers.iter().flat_map(|l| l.cache.aliases_of(name));
        aliases.filter(|&alias| seen.insert(alias)).map(str::to_owned).collect()
    }

    fn describe(&self, name: &str) -> MimeType {
        let known = self.comments.read().unwrap_or_else(PoisonError::into_inner).get(name).cloned();
        let comment = known.unwrap_or_else(|| {
            let comment = self.read_comment(name).unwrap_or_else(|| name.to_owned());
            let mut comments = self.comments.write().unwrap_or_else(PoisonError::into_inner);
            comments.insert(name.to_owned(), comment.clone());
            comment
        });
        MimeType { name: name.to_owned(), comment }
    }

    fn read_comment(&self, name: &str) -> Option<String> {
        if !is_type_name(name) {
            return None;
        }
        self.layers.iter().find_map(|layer| {
            let read = |name: &str| std::fs::read_to_string(layer.folder.join(format!("{name}.xml"))).ok();
            let text = read(&name.to_lowercase()).or_else(|| read(name))?;
            pick_comment(&comments_in(&text), &self.languages)
        })
    }

    /// The real name of a type the database lists, given its name or an alias.
    fn known<'a>(&'a self, name: &'a str) -> Option<&'a str> {
        let name = self.resolve(name);
        let listed = || is_type_name(name) && self.layers.iter().any(|l| l.types().contains(name));
        (name == OCTET_STREAM || listed()).then_some(name)
    }

    pub fn for_mime(&self, mime: &str) -> Option<MimeType> {
        self.known(mime).map(|name| self.describe(name))
    }

    fn by_glob(&self, name: &str) -> GlobMatches<'_> {
        let mut found = GlobMatches::default();
        let mut buffer = [0; 256];
        let lowered;
        let lower = match lowercase_in(&mut buffer, name) {
            Some(lower) => lower,
            None => {
                lowered = name.to_lowercase();
                &lowered
            }
        };
        for (i, layer) in self.layers.iter().enumerate() {
            let excluded = |mime: &str| self.layers[..i].iter().any(|above| above.without_globs.contains(mime));
            let suffix = |name: &str, exact, found: &mut _| layer.cache.match_suffix(name, exact, &excluded, found);
            let _ = found.add_all(layer.literals_named(name, lower), &excluded)
                || suffix(lower, false, &mut found)
                || suffix(name, true, &mut found)
                || found.add_all(layer.globs_matching(name, lower), &excluded);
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
        self.describe(globs.best().min().and_then(|name| self.known(name)).unwrap_or(OCTET_STREAM))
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
        if let [(only, _)] = globs.all[..] {
            match self.known(only) {
                Some(name) => return self.describe(name),
                None => globs = GlobMatches::default(),
            }
        }
        let data = read_start(path);
        if let Some(sniffed) = data.as_deref().and_then(|data| self.sniff(data)) {
            if globs.all.is_empty() || globs.best().any(|name| name == sniffed) {
                return self.describe(sniffed);
            }
            if let Some((name, _)) = globs.all.iter().find(|(name, _)| self.inherits(name, sniffed)) {
                return self.describe(self.resolve(name));
            }
        }
        self.best_name(&globs)
    }

    /// `None` when the bytes say nothing about the type.
    fn sniff(&self, data: &[u8]) -> Option<&str> {
        if data.is_empty() {
            return Some("application/x-zerosize");
        }
        let mut best: Option<(usize, &str)> = None;
        for found in self.layers.iter().filter_map(|l| l.cache.magic(data)) {
            if found.0 > best.map_or(0, |b| b.0) {
                best = Some(found);
            }
        }
        best.map(|(_, name)| name).or_else(|| looks_like_text(data).then_some(PLAIN_TEXT))
    }
}

/// Type names become file names, so none may lead out of the database's folder.
fn is_type_name(name: &str) -> bool {
    !name.starts_with('/') && !name.split('/').any(|part| part == "..")
}

/// The lowercase form of a short ASCII name, which is nearly every name, without allocating.
fn lowercase_in<'a>(buffer: &'a mut [u8; 256], name: &str) -> Option<&'a str> {
    let lower = buffer.get_mut(..name.len()).filter(|_| name.is_ascii())?;
    lower.copy_from_slice(name.as_bytes());
    lower.make_ascii_lowercase();
    std::str::from_utf8(lower).ok()
}

/// The types whose globs match a name, gathered from every layer.
#[derive(Default)]
struct GlobMatches<'a> {
    /// Each with whether it has the heaviest and then longest pattern. The last to win comes first.
    all: Vec<(&'a str, bool)>,
    weight: usize,
    length: usize,
}

impl<'a> GlobMatches<'a> {
    fn best(&self) -> impl Iterator<Item = &'a str> {
        self.all.iter().filter(|(_, best)| *best).map(|(mime, _)| *mime)
    }

    fn add_all(&mut self, rules: impl Iterator<Item = &'a NameRule>, excluded: &dyn Fn(&str) -> bool) -> bool {
        let mut any = false;
        for rule in rules.filter(|rule| !excluded(&rule.mime)) {
            self.add(&rule.mime, rule.weight, rule.length);
            any = true;
        }
        any
    }

    fn add(&mut self, mime: &'a str, weight: usize, length: usize) {
        if self.all.iter().any(|(m, _)| *m == mime) {
            return;
        }
        if weight < self.weight {
            self.all.push((mime, false));
        } else if weight > self.weight || length > self.length {
            self.all.iter_mut().for_each(|(_, best)| *best = false);
            self.all.insert(0, (mime, true));
            self.weight = weight;
            self.length = length;
        } else if length == self.length {
            self.all.push((mime, true));
        }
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
        let mut left = MAX_PATTERNS;
        let mut literals: Vec<_> = cache
            .name_rules(LITERALS, &mut left)
            .map(|(text, rule)| Literal { lower: text.to_lowercase(), text: text.to_owned(), rule })
            .collect();
        literals.sort_by(|a, b| a.lower.cmp(&b.lower));
        let globs = cache
            .name_rules(GLOBS, &mut left)
            .map(|(text, rule)| {
                let pattern = if rule.case_sensitive { Pattern::new(text) } else { Pattern::new(&text.to_lowercase()) };
                Glob { pattern, rule }
            })
            .collect();
        Some(Self { folder, literals, globs, cache, without_globs, types: OnceLock::new() })
    }

    fn literals_named(&self, name: &str, lower: &str) -> impl Iterator<Item = &NameRule> {
        let first = self.literals.partition_point(|literal| literal.lower.as_str() < lower);
        let alike = self.literals[first..].iter().take_while(move |literal| literal.lower == lower);
        alike.filter(move |literal| !literal.rule.case_sensitive || literal.text == name).map(|literal| &literal.rule)
    }

    fn globs_matching(&self, name: &str, lower: &str) -> impl Iterator<Item = &NameRule> {
        let matching = self.globs.iter().filter(move |g| g.pattern.matches(if g.rule.case_sensitive { name } else { lower }));
        matching.map(|glob| &glob.rule)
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

// Limits for damaged files, whose entries may lead back to themselves. shared-mime-info has suffixes
// of 18 characters, rules 5 deep and patterns of 1 kB in all, and compares at most 6 million bytes.
const MAX_SUFFIX: usize = 255;
const MAX_RULE_DEPTH: usize = 32;
const MAX_COMPARED: usize = 64_000_000;
/// Bytes in any one string.
const MAX_TEXT: usize = 4096;
/// Bytes in the names and patterns kept from one file, with their types.
const MAX_PATTERNS: usize = 1_000_000;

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

    /// The string whose offset is stored at `at`, unless it is absurdly long.
    fn text(&self, at: usize) -> Option<&str> {
        let bytes = self.0.get(self.number(at)?..)?;
        let end = bytes.iter().take(MAX_TEXT).position(|&b| b == 0)?;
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

    /// The names or patterns of a list, until `left` bytes are used up.
    fn name_rules(&self, list: usize, left: &mut usize) -> impl Iterator<Item = (&str, NameRule)> {
        let rules = self.entries(self.number(list), 12).filter_map(|entry| {
            let (text, mime) = (self.text(entry)?, self.text(entry + 4)?);
            let (weight, case_sensitive) = self.flags(entry + 8)?;
            Some((text, NameRule { mime: mime.to_owned(), weight, length: text.chars().count(), case_sensitive }))
        });
        rules.map_while(|(text, rule)| {
            *left = left.checked_sub(text.len() + rule.mime.len())?;
            Some((text, rule))
        })
    }

    /// Patterns like *.txt, kept as a tree of their characters from the last to the first.
    fn match_suffix<'a>(
        &'a self,
        name: &str,
        case_sensitive: bool,
        excluded: &dyn Fn(&str) -> bool,
        found: &mut GlobMatches<'a>,
    ) -> bool {
        let Some(tree) = self.number(SUFFIXES) else { return false };
        let (Some(count), Some(first)) = (self.number(tree), self.number(tree + 4)) else { return false };
        self.match_node(Nodes { count, first, depth: 1 }, name, case_sensitive, excluded, found)
    }

    fn match_node<'a>(
        &'a self,
        nodes: Nodes,
        name: &str,
        case_sensitive: bool,
        excluded: &dyn Fn(&str) -> bool,
        found: &mut GlobMatches<'a>,
    ) -> bool {
        let mut before = name.chars();
        // A zero marks the end of a pattern in the tree.
        let Some(wanted) = before.next_back().map(|c| c as usize).filter(|&c| c != 0) else { return false };
        let (mut low, mut high) = (0, nodes.count);
        let node = loop {
            if low >= high {
                return false;
            }
            let middle = (low + high) / 2;
            let node = nodes.first + middle * 12;
            match self.number(node) {
                None => return false,
                Some(c) if c < wanted => low = middle + 1,
                Some(c) if c > wanted => high = middle,
                Some(_) => break node,
            }
        };
        let (Some(count), Some(first)) = (self.number(node + 4), self.number(node + 8)) else { return false };
        // A pattern never matches the whole name: ".txt" is a hidden file, not text by extension.
        let more = before.clone().nth(1).is_some() && nodes.depth < MAX_SUFFIX;
        let children = Nodes { count, first, depth: nodes.depth + 1 };
        if more && self.match_node(children, before.as_str(), case_sensitive, excluded, found) {
            return true;
        }
        let mut any = false;
        for leaf in (0..count).map(|i| first + i * 12).take_while(|&leaf| self.number(leaf) == Some(0)) {
            let (Some(mime), Some((weight, only_exact))) = (self.text(leaf + 4), self.flags(leaf + 8)) else { continue };
            if !excluded(mime) && (case_sensitive || !only_exact) {
                found.add(mime, weight, nodes.depth + 1);
                any = true;
            }
        }
        any
    }

    /// Priority and type of the first rule that matches; the file has the highest first.
    fn magic(&self, data: &[u8]) -> Option<(usize, &str)> {
        let list = self.number(MAGIC)?;
        let first = self.number(list + 8)?;
        let mut budget = MAX_COMPARED;
        for entry in (0..self.number(list)?).map(|i| first + i * 16) {
            if self.rules_match(self.number(entry + 8)?, self.number(entry + 12)?, data, 0, &mut budget)? {
                return Some((self.number(entry)?, self.text(entry + 4)?));
            }
        }
        None
    }

    /// A rule matches with its own bytes and, when it has rules below it, one of those.
    /// `None` when the budget is used up.
    fn rules_match(&self, count: usize, first: usize, data: &[u8], depth: usize, budget: &mut usize) -> Option<bool> {
        if depth >= MAX_RULE_DEPTH {
            return Some(false);
        }
        for rule in (0..count).map_while(|i| self.rule(first + i * 32)) {
            *budget = budget.checked_sub(rule.cost(data))?;
            if rule.matches(data)
                && (rule.children == 0 || self.rules_match(rule.children, rule.first_child, data, depth + 1, budget)?)
            {
                return Some(true);
            }
        }
        Some(false)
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

/// Siblings in the tree of suffixes, and how many characters a name has matched with one of them.
#[derive(Clone, Copy)]
struct Nodes {
    count: usize,
    first: usize,
    depth: usize,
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
        // Nearly every place is ruled out by its first byte, long before a comparison would have begun.
        let first = (self.value[0], self.mask.map_or(0xFF, |mask| mask[0]));
        let may_match = |window: &&[u8]| window[0] & first.1 == first.0 & first.1;
        data.windows(self.value.len()).take(self.range).filter(may_match).any(|window| match self.mask {
            None => window == self.value,
            Some(mask) => window.iter().zip(self.value).zip(mask).all(|((d, v), m)| d & m == v & m),
        })
    }

    /// The most bytes `matches` can compare, and something for the rule itself.
    fn cost(&self, data: &[u8]) -> usize {
        let positions = (data.len() + 1).saturating_sub(self.start + self.value.len()).min(self.range);
        64 + positions * self.value.len()
    }
}

fn data_folders() -> Vec<PathBuf> {
    let set = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty());
    let user = set("XDG_DATA_HOME").map(PathBuf::from).filter(|p| p.is_absolute());
    let user = user.or_else(|| Some(PathBuf::from(set("HOME")?).join(".local/share")));
    let system = set("XDG_DATA_DIRS").unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    let mut folders: Vec<PathBuf> = Vec::new();
    // The package names its own copy, for systems without one.
    let packaged = option_env!("SCOUT_PACKAGED_MIME").map(PathBuf::from);
    for folder in user.into_iter().chain(std::env::split_paths(&system)).chain(packaged) {
        if folder.is_absolute() && !folders.contains(&folder) {
            folders.push(folder);
        }
    }
    folders
}

fn stamp(data: &[PathBuf]) -> Stamp {
    let caches = data.iter().map(|d| d.join("mime/mime.cache"));
    caches.filter_map(|c| c.metadata().ok().map(|m| (c, m.mtime(), m.mtime_nsec(), m.len(), m.ino()))).collect()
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

/// A wildcard pattern, matched against whole names.
#[derive(Debug)]
struct Pattern(Vec<Part>);

#[derive(Debug)]
enum Part {
    /// `*`
    Any,
    /// `?`
    One,
    Is(char),
    /// `[a-z]`, or `[!a-z]` when negated.
    In {
        negated: bool,
        ranges: Vec<(char, char)>,
    },
}

impl Pattern {
    fn new(text: &str) -> Self {
        let chars: Vec<char> = text.chars().collect();
        let mut parts = Vec::new();
        // Once no "]" follows one "[", none follows any later one.
        let mut may_close = true;
        let mut i = 0;
        while i < chars.len() {
            parts.push(match chars[i] {
                '*' => Part::Any,
                '?' => Part::One,
                '[' if may_close => {
                    // The set may start with a "]" of its own, after any negation too.
                    let negated = matches!(chars.get(i + 1), Some('!' | '^'));
                    let first = i + 1 + usize::from(negated);
                    match chars.iter().skip(first + 1).position(|&c| c == ']').map(|n| first + 1 + n) {
                        Some(end) => {
                            i = end;
                            Part::In { negated, ranges: ranges(&chars[first..end]) }
                        }
                        None => {
                            may_close = false;
                            Part::Is('[')
                        }
                    }
                }
                c => Part::Is(c),
            });
            i += 1;
        }
        Self(parts)
    }

    /// Only the last star passed ever takes back characters, so this takes at most the product
    /// of both lengths.
    fn matches(&self, name: &str) -> bool {
        let mut at = 0;
        let mut rest = name.chars();
        let mut star = None;
        loop {
            let part = self.0.get(at);
            if let Some(Part::Any) = part {
                at += 1;
                star = Some((at, rest.clone()));
                continue;
            }
            let mut next = rest.clone();
            match (part, next.next()) {
                (None, None) => return true,
                (Some(part), Some(c)) if part.takes(c) => {
                    at += 1;
                    rest = next;
                    continue;
                }
                _ => {}
            }
            let Some((after, from)) = &mut star else { return false };
            if from.next().is_none() {
                return false;
            }
            at = *after;
            rest = from.clone();
        }
    }
}

impl Part {
    fn takes(&self, c: char) -> bool {
        match self {
            Self::Any | Self::One => true,
            Self::Is(own) => *own == c,
            Self::In { negated, ranges } => ranges.iter().any(|(first, last)| (*first..=*last).contains(&c)) != *negated,
        }
    }
}

fn ranges(set: &[char]) -> Vec<(char, char)> {
    let mut found = Vec::new();
    let mut i = 0;
    while i < set.len() {
        if i + 2 < set.len() && set[i + 1] == '-' {
            found.push((set[i], set[i + 2]));
            i += 3;
        } else {
            found.push((set[i], set[i]));
            i += 1;
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::thread_time;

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

    fn installed() -> PathBuf {
        std::env::var_os("SCOUT_MIME_DIR").expect("SCOUT_MIME_DIR names shared-mime-info's share folder").into()
    }

    #[test]
    fn answers_that_are_kept_are_those_worked_out() {
        let db = MimeDatabase::load(&[installed()]);
        let types: Vec<&String> = db.layers[0].types().iter().collect();
        let asked =
            ["text/plain", "application/zip", "application/x-zip-compressed", "application/xml", "text/xml", "no/type", ""];
        for round in 0..2 {
            for name in types.iter().map(|name| name.as_str()).chain(asked) {
                for ancestor in asked {
                    assert_eq!(db.inherits(name, ancestor), db.is_below(name, ancestor), "{round}: {name} and {ancestor}");
                }
            }
        }
        assert!(db.inherits("text/x-csrc", "text/plain") && !db.inherits("image/png", "text/plain"));
        // Other programs can name any type. They can't fill the memory with that.
        let many = MimeDatabase::default();
        (0..MOST_ANSWERS + 500).for_each(|i| assert!(!many.inherits("image/png", &format!("a/{i}"))));
        assert_eq!(many.inherited.read().unwrap()["image/png"].len(), MOST_ANSWERS);
    }

    #[test]
    fn rules_match_wherever_their_bytes_are() {
        let mut x = 7u32;
        let mut next = |below: u32| {
            x = x.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            (x >> 16) % below
        };
        let (mut matched, mut masked) = (0, 0);
        for _ in 0..20_000 {
            let mut bytes = |count: u32, below: u32| (0..count).map(|_| next(below) as u8).collect::<Vec<_>>();
            let (data, value, mask) = (bytes(12, 3), bytes(3, 3), bytes(3, 4));
            let length = 1 + next(3) as usize;
            let (start, range) = (next(14) as usize, next(14) as usize);
            let mask = (next(2) == 0).then_some(&mask[..length]);
            let rule = MagicRule { start, range, value: &value[..length], mask, children: 0, first_child: 0 };
            let is_there = |at: usize| {
                (0..length).all(|i| {
                    let bits = mask.map_or(0xFF, |mask| mask[i]);
                    data.get(at + i).is_some_and(|byte| byte & bits == value[i] & bits)
                })
            };
            let expected = (start..start + range).any(is_there);
            assert_eq!(rule.matches(&data), expected);
            matched += usize::from(expected);
            masked += usize::from(expected && mask.is_some());
        }
        assert!(matched > 2000 && masked > 1000, "{matched}, {masked}");
        assert!(!MagicRule { start: 0, range: 9, value: &[], mask: None, children: 0, first_child: 0 }.matches(b"any"));
    }

    /// A database made of a mime.cache and the types it knows.
    fn database(root: &Path, cache: &[u8], types: &str) -> MimeDatabase {
        std::fs::create_dir_all(root.join("mime/text")).unwrap();
        std::fs::write(root.join("mime/mime.cache"), cache).unwrap();
        std::fs::write(root.join("mime/types"), types).unwrap();
        MimeDatabase::load(&[root.to_owned()])
    }

    /// Builds mime.cache files. Every list starts empty.
    struct Builder(Vec<u8>);

    impl Builder {
        fn new() -> Self {
            let mut bytes = vec![0; 64];
            bytes[..4].copy_from_slice(&[0, 1, 0, 2]);
            (4..40).step_by(4).for_each(|at| bytes[at + 3] = 48);
            Self(bytes)
        }
        fn set(&mut self, at: usize, numbers: &[usize]) {
            for (i, &number) in numbers.iter().enumerate() {
                let bytes = u32::try_from(number).unwrap().to_be_bytes();
                self.0[at + i * 4..at + i * 4 + 4].copy_from_slice(&bytes);
            }
        }
        fn numbers(&mut self, numbers: &[usize]) -> usize {
            let at = self.0.len();
            self.0.resize(at + numbers.len() * 4, 0);
            self.set(at, numbers);
            at
        }
        fn text(&mut self, text: &str) -> usize {
            let at = self.0.len();
            self.0.extend(text.bytes().chain([0]));
            self.0.resize(self.0.len().next_multiple_of(4), 0);
            at
        }
    }

    #[test]
    fn damage_to_one_list_leaves_the_others_right() {
        let good = std::fs::read(installed().join("mime/mime.cache")).unwrap();
        let types = std::fs::read_to_string(installed().join("mime/types")).unwrap();
        let root = tempfile::tempdir().unwrap();
        let ask = |bytes: &[u8]| {
            let db = database(root.path(), bytes, &types);
            let sniffed = db.sniff(b"%PDF-1.7\n").map(str::to_owned);
            [
                (ALIASES, db.for_mime("text/x-c").map(|m| m.name)),
                (PARENTS, db.ancestors("text/x-chdr").first().cloned()),
                (LITERALS, Some(db.for_name("Makefile").name)),
                (SUFFIXES, Some(db.for_name("a.tar.gz").name)),
                (GLOBS, Some(db.for_name("a.anim3").name)),
                (MAGIC, sniffed),
            ]
        };
        let right = ask(&good);
        let expected =
            ["text/x-csrc", "text/x-csrc", "text/x-makefile", "application/x-compressed-tar", "video/x-anim", "application/pdf"];
        assert_eq!(right.clone().map(|(_, name)| name.unwrap()), expected);
        let end = u32::try_from(good.len()).unwrap().to_be_bytes();
        for (list, _) in &right {
            // To its own end, and past any offset: both make the list empty.
            for value in [end, [0xff; 4]] {
                let mut bad = good.clone();
                bad[*list..list + 4].copy_from_slice(&value);
                for ((asked, ours), (_, theirs)) in ask(&bad).iter().zip(&right) {
                    assert_eq!(asked != list, ours == theirs, "list {list}, asked {asked}: {ours:?}");
                }
            }
        }
        for length in [0, 3, 4, 40, 41] {
            let db = database(root.path(), &good[..length], &types);
            assert_eq!(db.for_name("a.tar.gz").name, OCTET_STREAM);
            assert_eq!(db.sniff(b"%PDF-1.7\n"), Some(PLAIN_TEXT));
        }
        let mut state = 1u32;
        for _ in 0..40 {
            let mut bad = good.clone();
            for _ in 0..200 {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let at = 4 + state as usize % (bad.len() - 4);
                bad[at] = (state >> 24) as u8;
            }
            for (_, name) in ask(&bad).into_iter().skip(2).take(3) {
                let name = name.unwrap();
                assert!(name == OCTET_STREAM || types.lines().any(|t| t == name), "{name}");
            }
        }
    }

    #[test]
    fn magic_rules_that_contain_themselves_end() {
        let mut cache = Builder::new();
        let (mime, zero) = (cache.text("text/x-loop"), cache.numbers(&[0]));
        // Two rules that match, each with both of them as its children.
        let rules = cache.0.len();
        for _ in 0..2 {
            cache.numbers(&[0, 1, 1, 1, zero, 0, 2, rules]);
        }
        let entry = cache.numbers(&[50, mime, 2, rules]);
        let list = cache.numbers(&[1, 1, entry]);
        cache.set(MAGIC, &[list]);
        let root = tempfile::tempdir().unwrap();
        let db = database(root.path(), &cache.0, "text/x-loop\n");
        let start = thread_time();
        assert_eq!(db.sniff(b"\0\0"), None);
        let took = thread_time() - start;
        assert!(took < Duration::from_secs(10), "{took:?}");
    }

    #[test]
    fn suffixes_that_contain_themselves_end() {
        let mut cache = Builder::new();
        let node = cache.0.len();
        cache.numbers(&['a' as usize, 1, node]);
        let tree = cache.numbers(&[1, node]);
        cache.set(SUFFIXES, &[tree]);
        let root = tempfile::tempdir().unwrap();
        let db = database(root.path(), &cache.0, "");
        assert_eq!(db.for_name(&"a".repeat(3_000_000)).name, OCTET_STREAM);
    }

    #[test]
    fn many_stars_match_quickly() {
        let pattern = Pattern::new(&"*a".repeat(30));
        let start = thread_time();
        assert!(!pattern.matches(&format!("{}b", "a".repeat(250))));
        assert!(pattern.matches(&"a".repeat(250)));
        let took = thread_time() - start;
        assert!(took < Duration::from_secs(5), "{took:?}");
    }

    #[test]
    fn long_patterns_are_read_quickly() {
        let start = thread_time();
        for text in ["[", "[!", "a", "[]"] {
            assert!(!Pattern::new(&text.repeat(200_000)).matches("a"));
        }
        let took = thread_time() - start;
        assert!(took < Duration::from_secs(5), "{took:?}");
    }

    #[test]
    fn many_patterns_that_share_a_long_text_are_capped() {
        let root = tempfile::tempdir().unwrap();
        let load = |length: usize| {
            let mut cache = Builder::new();
            let (text, mime) = (cache.text(&"[".repeat(length)), cache.text("text/x-long"));
            for list in [LITERALS, GLOBS] {
                let entries = [text, mime, 50].repeat(20_000);
                let at = cache.numbers(&[&[20_000], &entries[..]].concat());
                cache.set(list, &[at]);
            }
            let mut db = database(root.path(), &cache.0, "text/x-long\n");
            db.layers.remove(0)
        };
        let start = thread_time();
        let layer = load(MAX_TEXT - 1);
        let kept = layer.literals.len() + layer.globs.len();
        assert_eq!(kept, MAX_PATTERNS / (MAX_TEXT - 1 + "text/x-long".len()));
        let layer = load(400_000);
        assert_eq!((layer.literals.len(), layer.globs.len()), (0, 0));
        let took = thread_time() - start;
        assert!(took < Duration::from_secs(10), "{took:?}");
    }

    #[test]
    fn everything_in_the_installed_database_fits_the_limits() {
        let layer = Layer::load(installed().join("mime")).unwrap();
        let count = |list: usize| layer.cache.number(layer.cache.number(list).unwrap()).unwrap();
        assert_eq!((layer.literals.len(), layer.globs.len()), (count(LITERALS), count(GLOBS)));
        assert!(!layer.globs.is_empty());
    }

    #[test]
    fn patterns_match_whole_names() {
        let rows = [
            ("", "", true),
            ("", "a", false),
            ("*", "", true),
            ("a*b*c", "abxbc", true),
            ("a*b*c", "abxbcd", false),
            ("*.so.[0-9]*", "lib.so.1.2", true),
            ("*.so.[0-9]*", "lib.so.x", false),
            ("?", "\u{e9}", true),
            ("?", "", false),
            ("[!a-c]x", "dx", true),
            ("[^a-c]x", "bx", false),
            ("[]a]", "]", true),
            ("[a-]", "-", true),
            ("[a", "[a", true),
            ("*[ab]", "xxab", true),
        ];
        for (pattern, name, expected) in rows {
            assert_eq!(Pattern::new(pattern).matches(name), expected, "{pattern} {name}");
        }
    }

    #[test]
    fn ancestors_end_on_cycles_and_leave_out_the_type() {
        let mut cache = Builder::new();
        let names = ["text/a", "text/b", "text/c"].map(|name| cache.text(name));
        let parents = [[1, 2], [2, 0], [0, 1]].map(|[a, b]| cache.numbers(&[2, names[a], names[b]]));
        let list = cache.numbers(&[3, names[0], parents[0], names[1], parents[1], names[2], parents[2]]);
        cache.set(PARENTS, &[list]);
        let root = tempfile::tempdir().unwrap();
        let db = database(root.path(), &cache.0, "text/a\n");
        assert_eq!(db.ancestors("text/a"), ["text/b", "text/c"]);
        assert!(db.inherits("text/a", "text/c"));
        assert!(!db.inherits("text/a", "text/plain"));
    }

    #[test]
    fn a_long_line_of_ancestors_is_followed() {
        let mut cache = Builder::new();
        let names: Vec<_> = (0..200_000).map(|i| cache.text(&format!("text/{i:06}"))).collect();
        let mut pairs = vec![names.len() - 1];
        for pair in names.windows(2) {
            pairs.extend([pair[0], cache.numbers(&[1, pair[1]])]);
        }
        let list = cache.numbers(&pairs);
        cache.set(PARENTS, &[list]);
        let root = tempfile::tempdir().unwrap();
        let db = database(root.path(), &cache.0, "");
        assert!(db.inherits("text/000000", "text/199999"));
        // Those after it, and the text/plain and application/octet-stream every text has.
        let start = thread_time();
        assert_eq!(db.ancestors("text/000000").len(), 199_999 + 2);
        let took = thread_time() - start;
        assert!(took < Duration::from_secs(10), "{took:?}");
    }

    #[test]
    fn type_names_never_lead_out_of_the_database() {
        let root = tempfile::tempdir().unwrap();
        let secret = root.path().join("secret");
        std::fs::write(secret.with_extension("xml"), "<comment>secret</comment>").unwrap();
        let secret = secret.to_str().unwrap();
        let types = format!("text/x-fine\n../secret\ntext/../../secret\n{secret}\n");
        let db = database(root.path(), &Builder::new().0, &types);
        std::fs::write(root.path().join("mime/text/x-fine.xml"), "<comment>Fine</comment>").unwrap();
        assert_eq!(db.for_mime("text/x-fine").unwrap().comment, "Fine");
        for name in ["../secret", "text/../../secret", secret] {
            assert_eq!(db.for_mime(name), None, "{name}");
            assert_eq!(db.describe(name).comment, name);
        }
    }

    #[test]
    fn a_slow_disk_holds_up_no_other_lookup() {
        let root = tempfile::tempdir().unwrap();
        let db = database(root.path(), &Builder::new().0, "text/slow\ntext/fast\n");
        std::fs::write(root.path().join("mime/text/fast.xml"), "<comment>Fast</comment>").unwrap();
        // Opening it waits until something writes.
        let slow = root.path().join("mime/text/slow.xml");
        rustix::fs::mkfifoat(rustix::fs::CWD, &slow, 0o600.into()).unwrap();
        std::thread::scope(|scope| {
            let waiting = scope.spawn(|| db.for_mime("text/slow").unwrap().comment);
            std::thread::sleep(Duration::from_millis(100));
            let (send, receive) = std::sync::mpsc::channel();
            let db = &db;
            scope.spawn(move || send.send(db.for_mime("text/fast").unwrap().comment));
            let fast = receive.recv_timeout(Duration::from_secs(5));
            std::fs::write(&slow, "<comment>Slow</comment>").unwrap();
            assert_eq!(fast.as_deref(), Ok("Fast"));
            assert_eq!(waiting.join().unwrap(), "Slow");
        });
    }

    #[test]
    fn a_check_for_updates_holds_up_no_other_lookup() {
        let [old, new] = [(); 2].map(|()| Arc::new(MimeDatabase::default()));
        let current = Current::new(old.clone(), Vec::new());
        let never = |_: &Stamp| -> Option<(Arc<MimeDatabase>, Stamp)> { panic!("no check is due") };
        assert!(Arc::ptr_eq(&current.get(Duration::from_secs(4), never), &old));
        let (checking, started) = std::sync::mpsc::channel();
        let (go_on, wait) = std::sync::mpsc::channel::<()>();
        std::thread::scope(|scope| {
            let (current, new) = (&current, &new);
            let slow = scope.spawn(move || {
                current.get(Duration::from_secs(5), |_| {
                    checking.send(()).unwrap();
                    wait.recv().unwrap();
                    Some((new.clone(), Vec::new()))
                })
            });
            started.recv().unwrap();
            // The second is late enough for a check of its own, which could overtake the first.
            for seconds in [6, 60] {
                assert!(Arc::ptr_eq(&current.get(Duration::from_secs(seconds), never), &old));
            }
            go_on.send(()).unwrap();
            assert!(Arc::ptr_eq(&slow.join().unwrap(), new));
        });
        assert!(Arc::ptr_eq(&current.get(Duration::from_secs(9), never), &new));
        assert!(Arc::ptr_eq(&current.get(Duration::from_secs(10), |_| None), &new));
    }

    #[test]
    fn an_update_is_noticed_by_length_too() {
        let root = tempfile::tempdir().unwrap();
        let cache = root.path().join("mime/mime.cache");
        std::fs::create_dir(root.path().join("mime")).unwrap();
        let write = |content: &str| {
            std::fs::write(&cache, content).unwrap();
            let file = File::options().write(true).open(&cache).unwrap();
            file.set_modified(std::time::UNIX_EPOCH).unwrap();
            stamp(&[root.path().to_owned()])
        };
        assert_eq!(write("one"), write("two"));
        assert_ne!(write("one"), write("three"));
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
