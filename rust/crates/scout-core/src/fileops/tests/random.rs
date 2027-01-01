//! Random sequences of operations, checked after every step against a model that knows nothing of system calls.

use std::collections::BTreeMap;
use std::os::unix::ffi::OsStringExt;
use std::sync::atomic::AtomicUsize;

use landlock::{ABI, AccessFs, PathBeneath, PathFd, Ruleset, RulesetAttr, RulesetCreatedAttr, RulesetStatus};

use super::faults::{Mount, child_root, with_mounts};
use super::*;
use crate::undo::{SkipReason, UndoAction, UndoStack};

#[derive(Clone, Debug, PartialEq, Eq)]
enum Kind {
    File { content: String, mode: u32, mtime: i64 },
    Folder,
    Link(PathBuf),
    Pipe,
}

/// `id` stands for the identity that undo relies on: a rename keeps it, a copy gets a new one.
#[derive(Clone, Debug)]
struct Node {
    id: usize,
    kind: Kind,
}

/// Every path below the two roots, which are on different file systems.
#[derive(Default)]
struct Model {
    nodes: BTreeMap<PathBuf, Node>,
    ids: usize,
    roots: Vec<PathBuf>,
}

type Pairs = Vec<(PathBuf, PathBuf)>;

/// Mirrors `UndoStack`: what each step recorded, and the ids at that time.
struct ModelStep {
    /// Pairs of the original path, or `None` for things that undo trashes, and the current one.
    items: Vec<(Option<PathBuf>, PathBuf, Option<usize>)>,
    renames: bool,
}

impl Model {
    fn add(&mut self, path: PathBuf, kind: Kind) {
        self.ids += 1;
        self.nodes.insert(path, Node { id: self.ids, kind });
    }
    fn id(&self, path: &Path) -> Option<usize> {
        self.nodes.get(path).map(|node| node.id)
    }
    fn is_folder(&self, path: &Path) -> bool {
        self.roots.iter().any(|root| root == path) || self.nodes.get(path).is_some_and(|node| node.kind == Kind::Folder)
    }
    fn root(&self, path: &Path) -> usize {
        self.roots.iter().position(|root| path.starts_with(root)).unwrap()
    }
    /// The entry and everything below it.
    fn below(&self, path: &Path) -> Vec<PathBuf> {
        self.nodes.keys().filter(|p| p.starts_with(path)).cloned().collect()
    }
    fn remove(&mut self, path: &Path) {
        self.nodes.retain(|p, _| !p.starts_with(path));
    }
    fn free_name(&self, folder: &Path, name: &OsStr) -> PathBuf {
        let bytes = name.as_bytes();
        let dot = if bytes.ends_with(b".tar.gz") { Some(bytes.len() - 7) } else { bytes.iter().rposition(|&b| b == b'.') };
        let (stem, extension) = bytes.split_at(dot.filter(|&dot| dot > 0).unwrap_or(bytes.len()));
        let numbered = (2..).map(|n| folder.join(OsString::from_vec([stem, format!(" ({n})").as_bytes(), extension].concat())));
        std::iter::once(folder.join(name)).chain(numbered).find(|path| !self.nodes.contains_key(path)).unwrap()
    }
    fn copy(&mut self, from: &Path, to: &Path) {
        for path in self.below(from) {
            let kind = self.nodes[&path].kind.clone();
            self.add(moved_path(&path, from, to), kind);
        }
    }
    /// Takes a tree out, with its paths as they will be at `to`.
    fn take(&mut self, from: &Path, to: &Path) -> BTreeMap<PathBuf, Node> {
        let paths = self.below(from).into_iter();
        paths.map(|path| (moved_path(&path, from, to), self.nodes.remove(&path).unwrap())).collect()
    }
    /// False if it has to be copied and can't be.
    fn relocate(&mut self, from: &Path, to: &Path) -> bool {
        if self.root(from) == self.root(to) {
            let nodes = self.take(from, to);
            self.nodes.extend(nodes);
        } else {
            if !self.can_copy(from) {
                return false;
            }
            self.copy(from, to);
            self.remove(from);
        }
        true
    }
    fn can_copy(&self, path: &Path) -> bool {
        self.below(path).iter().all(|path| self.nodes[path].kind != Kind::Pipe)
    }
    fn add_parents(&mut self, path: &Path) -> bool {
        let missing: Vec<PathBuf> = path
            .ancestors()
            .skip(1)
            .take_while(|folder| !self.is_folder(folder) && !self.nodes.contains_key(*folder))
            .map(Path::to_owned)
            .collect();
        let start = missing.last().map_or(path, PathBuf::as_path).parent().unwrap();
        if !self.is_folder(start) {
            return false;
        }
        missing.into_iter().for_each(|folder| self.add(folder, Kind::Folder));
        true
    }
    /// Undo would go through a symlink that has taken a folder's place, which the model has no idea of.
    fn crosses_a_link(&self, path: &Path) -> bool {
        path.ancestors().skip(1).any(|p| self.nodes.get(p).is_some_and(|node| matches!(node.kind, Kind::Link(_))))
    }
}

fn moved_path(path: &Path, from: &Path, to: &Path) -> PathBuf {
    let below = path.strip_prefix(from).unwrap();
    if below.as_os_str().is_empty() { to.to_owned() } else { to.join(below) }
}

/// xorshift64*
struct Random(u64);

impl Random {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        ((self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 33) as usize) % n
    }
    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }
}

/// Within one clock tick, a new file can get the inode and the birth time of one just deleted, and
/// then nothing tells them apart. Only a test is that fast.
pub(super) fn let_a_tick_pass() {
    let now = || rustix::time::clock_gettime(rustix::time::ClockId::RealtimeCoarse);
    let start = now();
    while now() == start {
        std::thread::sleep(Duration::from_micros(200));
    }
}

struct World {
    model: Model,
    random: Random,
    stack: UndoStack,
    steps: Vec<ModelStep>,
    /// Paths in either trash, with what was put there.
    trash: BTreeMap<PathBuf, BTreeMap<PathBuf, Node>>,
    home_trash: PathBuf,
    tops: Vec<PathBuf>,
    clock: i64,
    log: Vec<String>,
}

const NAMES: [&[u8]; 8] = [b"a", b"b", b"c.txt", b"d.tar.gz", b".hidden", b"a (2)", b"\xff\xfe", "ü \n".as_bytes()];

impl World {
    fn new(seed: u64, tops: Vec<PathBuf>) -> Self {
        let roots: Vec<PathBuf> = tops.iter().map(|top| top.join("root")).collect();
        roots.iter().for_each(|root| fs::create_dir(root).unwrap());
        let home_trash = tops[0].join("Trash");
        World {
            model: Model { roots, ..Model::default() },
            random: Random(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1),
            stack: UndoStack::with_trash(home_trash.clone()),
            steps: Vec::new(),
            trash: BTreeMap::new(),
            home_trash,
            tops,
            clock: 1_000_000_000,
            log: Vec::new(),
        }
    }

    fn id(&self, path: &Path) -> Option<usize> {
        self.model.id(path).or_else(|| Some(self.trash.get(path)?.get(path)?.id))
    }
    fn name(&mut self) -> OsString {
        OsString::from_vec(self.random.pick(&NAMES).to_vec())
    }
    fn folder(&mut self) -> PathBuf {
        let nodes = &self.model.nodes;
        let folders = nodes.iter().filter(|(_, node)| node.kind == Kind::Folder).map(|(path, _)| path);
        let folders: Vec<PathBuf> = self.model.roots.iter().chain(folders).cloned().collect();
        self.random.pick(&folders).clone()
    }
    fn some_paths(&mut self) -> Vec<PathBuf> {
        let all: Vec<PathBuf> = self.model.nodes.keys().cloned().collect();
        if all.is_empty() {
            return Vec::new();
        }
        (0..=self.random.below(3)).map(|_| self.random.pick(&all).clone()).collect()
    }

    /// Something outside scout makes a new entry.
    fn make(&mut self, path: PathBuf) {
        let content = format!("{}", self.model.ids);
        self.clock += 1;
        let kind = match self.random.below(8) {
            0..4 => Kind::File { content, mode: *self.random.pick(&[0o600, 0o700, 0o400]), mtime: self.clock },
            4..7 => Kind::Folder,
            _ => Kind::Pipe,
        };
        match &kind {
            Kind::File { content, mode, mtime } => {
                create(&path, false).unwrap();
                fs::write(&path, content).unwrap();
                let file = fs::File::open(&path).unwrap();
                file.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(*mtime as u64)).unwrap();
                chmod(&path, *mode);
            }
            Kind::Folder => create(&path, true).unwrap(),
            Kind::Pipe | Kind::Link(_) => fifo(&path),
        }
        self.model.add(path, kind);
    }

    /// Runs a task, possibly cancelling it at a random moment.
    fn run(&mut self, job: Job, may_cancel: bool) -> (TaskId, Progress) {
        self.log.push(format!("{job:?}"));
        let cancel_at = if may_cancel && self.random.below(6) == 0 { self.random.below(12) } else { usize::MAX };
        let count = AtomicUsize::new(0);
        let tops = self.tops.clone();
        let base = host(|_, _, _| {});
        let host = Host {
            mount_top: Box::new(move |path| tops.iter().find(|top| path.starts_with(top)).cloned()),
            step: Box::new(move |_, _, cancel| {
                if count.fetch_add(1, Ordering::Relaxed) == cancel_at {
                    cancel.cancel();
                }
            }),
            ..base
        };
        let task = Task::start_on(host, job.clone(), || {});
        let progress = task.wait(LIMIT).expect("the task ends");
        self.log.push(format!("  {progress:?}"));
        if matches!(job, Job::Move { .. } | Job::Delete { .. } | Job::Restore { .. }) {
            let_a_tick_pass();
        }
        (task.id(), progress)
    }

    fn record(&mut self, id: TaskId, job: &Job, progress: &Progress) {
        self.stack.record_task(id, job, progress);
        let with_ids = |original: Option<PathBuf>, now: &PathBuf| (original, now.clone(), self.id(now));
        let items: Vec<_> = match job {
            Job::Move { .. } | Job::Trash { .. } => {
                progress.moved.iter().map(|(from, to)| with_ids(Some(from.clone()), to)).collect()
            }
            Job::Copy { .. } | Job::Link { .. } | Job::Restore { .. } => {
                progress.created.iter().map(|to| with_ids(None, to)).collect()
            }
            Job::Delete { .. } => Vec::new(),
        };
        if !items.is_empty() {
            self.steps.push(ModelStep { items, renames: false });
        }
    }

    /// Checks a task's outcome, given whether each source should have worked and what for.
    fn check(&self, progress: &Progress, sources: usize, expected: &[Option<PathBuf>]) {
        let failed = expected.iter().any(Option::is_none);
        if progress.state == TaskState::Cancelled {
            assert!(failed || progress.errors.is_empty(), "{:?}", progress.errors);
            return;
        }
        assert_eq!(expected.len(), sources);
        assert_eq!(progress.state, if failed { TaskState::Failed } else { TaskState::Done });
        assert_eq!(progress.errors.is_empty(), !failed);
    }

    fn is_possible(&self, source: &Path, into: &Path, moving: bool) -> bool {
        self.model.id(source).is_some()
            && !into.starts_with(source)
            && (moving && self.model.root(source) == self.model.root(into) || self.model.can_copy(source))
    }

    fn copy_or_move(&mut self, moving: bool) {
        let (sources, into) = (self.some_paths(), self.folder());
        if sources.is_empty() {
            return;
        }
        let job = if moving { move_to(&sources, into.clone()) } else { copy(&sources, into.clone()) };
        let (id, progress) = self.run(job.clone(), true);
        let mut done = progress.created.iter();
        let mut expected = Vec::new();
        for (i, source) in sources.iter().enumerate() {
            let stays = moving && source.parent() == Some(&into);
            let possible = self.is_possible(source, &into, moving);
            if stays && self.model.id(source).is_some() {
                expected.push(Some(source.clone()));
                continue;
            }
            if stays || !possible {
                // Moving a vanished source into its own folder is no error, since nothing looks at it.
                expected.push(stays.then(|| source.clone()));
                continue;
            }
            let to = self.model.free_name(&into, source.file_name().unwrap());
            let Some(created) = done.next() else {
                // Only a cancelled task may stop short.
                assert_eq!(progress.state, TaskState::Cancelled);
                // This one can have been waiting for the others, of which one had failed by then.
                if sources[i..].iter().any(|source| !self.is_possible(source, &into, moving)) {
                    expected.push(None);
                }
                break;
            };
            assert_eq!(*created, to);
            if moving {
                assert!(self.model.relocate(source, &to));
                assert!(progress.moved.contains(&(source.clone(), to.clone())));
            } else {
                self.model.copy(source, &to);
            }
            expected.push(Some(to));
        }
        assert_eq!(done.next(), None);
        self.check(&progress, sources.len(), &expected);
        self.record(id, &job, &progress);
    }

    fn link(&mut self) {
        let (sources, into) = (self.some_paths(), self.folder());
        let job = Job::Link { sources: sources.clone(), into: into.clone() };
        let (id, progress) = self.run(job.clone(), false);
        let mut expected = Vec::new();
        for source in sources {
            let to = self.model.free_name(&into, source.file_name().unwrap());
            self.model.add(to.clone(), Kind::Link(source));
            expected.push(to);
        }
        assert_eq!((progress.state, &progress.created), (TaskState::Done, &expected));
        self.record(id, &job, &progress);
    }

    fn trash(&mut self, sources: Vec<PathBuf>, undoing: bool) {
        let job = Job::Trash { sources: sources.clone(), trash: self.home_trash.clone() };
        let (id, progress) = self.run(job.clone(), false);
        let mut moved = progress.moved.iter();
        for source in &sources {
            if self.model.id(source).is_none() {
                continue;
            }
            let (from, to) = moved.next().expect("it was trashed");
            assert_eq!(from, source);
            assert!(self.tops[self.model.root(source)..].iter().any(|top| to.starts_with(top)));
            assert_eq!(trash_original_path(to).as_ref(), Some(source));
            let nodes = self.model.take(source, to);
            assert!(self.trash.insert(to.clone(), nodes).is_none(), "{} was replaced", to.display());
        }
        assert_eq!(moved.next(), None);
        if undoing {
            self.stack.mark_undo_task(id);
            self.stack.record_task(id, &job, &progress);
        } else {
            self.record(id, &job, &progress);
        }
    }

    fn restore(&mut self, moves: Pairs, undoing: bool) {
        let job = Job::Restore { moves: moves.clone() };
        let (id, progress) = self.run(job.clone(), !undoing);
        let mut done = progress.moved.iter().peekable();
        let mut expected = Vec::new();
        for (from, to) in &moves {
            let there = self.trash.contains_key(from) || self.model.id(from).is_some();
            let inside = to.starts_with(from) && to != from;
            let across = !self.trash.contains_key(from) && there && self.model.root(from) != self.model.root(to);
            let possible = there
                && !inside
                && self.model.id(to).is_none()
                && !(across && !self.model.can_copy(from))
                // Parents made for a failed restore are removed again, so the model only adds them for one that works.
                && self.model.add_parents(to);
            if !possible {
                expected.push(None);
                continue;
            }
            if done.next_if(|(_, created)| created == to).is_none() {
                assert_eq!(progress.state, TaskState::Cancelled);
                let made: Vec<PathBuf> = to.ancestors().skip(1).map(Path::to_owned).collect();
                made.iter().take_while(|folder| !exists(folder)).for_each(|folder| self.model.remove(folder));
                break;
            }
            if let Some(nodes) = self.trash.remove(from) {
                self.model.nodes.extend(nodes.into_iter().map(|(path, node)| (moved_path(&path, from, to), node)));
            } else {
                assert!(self.model.relocate(from, to));
            }
            expected.push(Some(to.clone()));
        }
        assert_eq!(done.next(), None);
        self.check(&progress, moves.len(), &expected);
        if undoing {
            self.stack.mark_undo_task(id);
            self.stack.record_task(id, &job, &progress);
        } else {
            self.record(id, &job, &progress);
        }
    }

    fn restore_some(&mut self) {
        let trashed: Vec<PathBuf> = self.trash.keys().cloned().collect();
        if trashed.is_empty() {
            return;
        }
        let picked = self.random.pick(&trashed).clone();
        let Ok(Job::Restore { moves }) = Job::restore_trashed(&[picked]) else { panic!("it is in the trash") };
        if !self.model.crosses_a_link(&moves[0].1) {
            self.restore(moves, false);
        }
    }

    fn delete(&mut self) {
        let sources = self.some_paths();
        let (_, progress) = self.run(Job::Delete { sources: sources.clone() }, false);
        let mut failed = false;
        for source in sources {
            failed |= self.model.id(&source).is_none();
            self.model.remove(&source);
        }
        assert_eq!(progress.state, if failed { TaskState::Failed } else { TaskState::Done });
        assert_eq!((progress.created, progress.moved), (vec![], vec![]));
    }

    /// Shuffles names within a folder, sometimes onto one that is taken.
    fn bulk_rename(&mut self) {
        let folder = self.folder();
        let mut inside: Vec<PathBuf> = self.model.nodes.keys().filter(|p| p.parent() == Some(&folder)).cloned().collect();
        while inside.len() > 4 {
            let i = self.random.below(inside.len());
            inside.remove(i);
        }
        let mut names: Vec<OsString> = inside.iter().map(|p| p.file_name().unwrap().to_owned()).collect();
        for i in 0..names.len() {
            let j = self.random.below(names.len());
            names.swap(i, j);
        }
        if !names.is_empty() && self.random.below(2) == 0 {
            names[0] = self.name();
        }
        let renames: Pairs = inside.into_iter().zip(names).map(|(from, name)| (from, folder.join(name))).collect();
        let done = self.rename(&renames);
        self.stack.record_renames(&done);
        if !done.is_empty() {
            let items = done.into_iter().map(|(from, to)| {
                let id = self.model.id(&to);
                (Some(from), to, id)
            });
            self.steps.push(ModelStep { items: items.collect(), renames: true });
        }
    }

    fn clashes(&self, renames: &Pairs) -> bool {
        let mut targets: Vec<&PathBuf> = renames.iter().map(|(_, to)| to).collect();
        targets.sort();
        targets.windows(2).any(|pair| pair[0] == pair[1])
            || targets.iter().any(|to| self.model.id(to).is_some() && !renames.iter().any(|(from, _)| from == *to))
            || renames.iter().any(|(from, _)| self.model.id(from).is_none())
    }

    fn rename(&mut self, renames: &Pairs) -> Pairs {
        self.log.push(format!("rename {renames:?}"));
        let (done, errors) = rename_all(renames);
        if self.clashes(renames) {
            assert_eq!((done, errors.len()), (vec![], 1));
            return Vec::new();
        }
        let expected: Pairs = renames.iter().filter(|(from, to)| from != to).cloned().collect();
        assert_eq!((&done, errors), (&expected, vec![]));
        let staged: Vec<_> = expected.iter().map(|(from, to)| self.model.take(from, to)).collect();
        staged.into_iter().for_each(|nodes| self.model.nodes.extend(nodes));
        done
    }

    fn undo(&mut self) {
        // Tasks of other tests share the queue, and one of them can be in the way for a moment. The step stays till then.
        let start = std::time::Instant::now();
        let undone = loop {
            match self.stack.undo() {
                None => return assert!(self.steps.is_empty()),
                Some(undone) if undone.busy.is_none() => break undone,
                Some(busy) => assert!(start.elapsed() < LIMIT, "{busy:?}"),
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        self.log.push(format!("undo {undone:?}"));
        let step = self.steps.pop().expect("the model has the step too");
        let mut back = Vec::new();
        let mut skipped = Vec::new();
        for (original, now, id) in step.items {
            match self.id(&now) {
                None => skipped.push((now, SkipReason::Gone)),
                current if current != id => skipped.push((now, SkipReason::Replaced)),
                _ => back.push((now, original)),
            }
        }
        assert_eq!(undone.skipped, skipped);
        assert_eq!(undone.action.is_none(), back.is_empty());
        let restored = || back.iter().map(|(now, original)| (now.clone(), original.clone().unwrap())).collect::<Pairs>();
        match undone.action {
            None => {}
            Some(UndoAction::Rename(renames, stamps)) => {
                assert!(step.renames);
                assert_eq!(check_renames(&renames).ok(), (!self.clashes(&renames)).then_some(stamps));
                assert_eq!(renames, restored());
                self.rename(&renames);
            }
            Some(UndoAction::Run(Job::Restore { moves }, _)) => {
                assert_eq!(moves, restored());
                if !moves.iter().any(|(_, to)| self.model.crosses_a_link(to)) {
                    self.restore(moves, true);
                }
            }
            Some(UndoAction::Run(Job::Trash { sources, trash }, _)) => {
                assert_eq!(trash, self.home_trash);
                assert!(back.iter().all(|(_, original)| original.is_none()));
                assert_eq!(sources, back.into_iter().map(|(now, _)| now).collect::<Vec<_>>());
                self.trash(sources, true);
            }
            Some(UndoAction::Run(job, _)) => panic!("undo wants to run {job:?}"),
        }
    }

    /// Another program puts a new file where an old one was.
    fn replace(&mut self) {
        let Some(path) = self.some_paths().pop() else { return };
        self.log.push(format!("replace {path:?}"));
        if self.model.is_folder(&path) {
            fs::remove_dir_all(&path).unwrap();
        } else {
            fs::remove_file(&path).unwrap();
        }
        self.model.remove(&path);
        let_a_tick_pass();
        self.make(path);
    }

    fn step(&mut self) {
        match self.random.below(20) {
            0..5 => {
                let (folder, name) = (self.folder(), self.name());
                let path = self.model.free_name(&folder, &name);
                self.log.push(format!("make {path:?}"));
                self.make(path);
            }
            5..8 => self.copy_or_move(false),
            8..11 => self.copy_or_move(true),
            11 => self.link(),
            12 => {
                let sources = self.some_paths();
                self.trash(sources, false);
            }
            13 => self.restore_some(),
            14 => self.delete(),
            15 => self.bulk_rename(),
            16 => self.replace(),
            _ => self.undo(),
        }
    }

    fn compare(&self) {
        let mut found = BTreeMap::new();
        self.model.roots.iter().for_each(|root| read_tree(root, &mut found));
        let expected: BTreeMap<PathBuf, Kind> =
            self.model.nodes.iter().map(|(path, node)| (path.clone(), node.kind.clone())).collect();
        assert_eq!(found, expected);
        assert_eq!(self.stack.len(), self.steps.len());

        let user = rustix::process::getuid().as_raw();
        let mut found = BTreeMap::new();
        let mut infos = 0;
        for trash in std::iter::once(self.home_trash.clone()).chain(self.tops.iter().map(|t| t.join(format!(".Trash-{user}")))) {
            if exists(&trash) {
                read_tree(&trash.join("files"), &mut found);
                infos += names(trash.join("info")).len();
            }
        }
        let expected: BTreeMap<PathBuf, Kind> = self.trash.values().flatten().map(|(p, n)| (p.clone(), n.kind.clone())).collect();
        assert_eq!(found, expected);
        assert_eq!(infos, self.trash.len());
    }
}

fn read_tree(folder: &Path, into: &mut BTreeMap<PathBuf, Kind>) {
    for entry in fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        let m = path.symlink_metadata().unwrap();
        let kind = if m.is_symlink() {
            Kind::Link(fs::read_link(&path).unwrap())
        } else if m.is_dir() {
            read_tree(&path, into);
            Kind::Folder
        } else if m.is_file() {
            Kind::File { content: read(&path), mode: m.mode() & 0o7777, mtime: m.mtime() }
        } else {
            Kind::Pipe
        };
        into.insert(path, kind);
    }
}

/// From here on this thread, and any that it starts, can only change files below `folders`.
fn confine(folders: &[&Path]) -> bool {
    let changes = AccessFs::from_write(ABI::V3);
    let ruleset = Ruleset::default().handle_access(changes).unwrap().create().unwrap();
    let allowed = folders
        .iter()
        .fold(ruleset, |ruleset, folder| ruleset.add_rule(PathBeneath::new(PathFd::new(folder).unwrap(), changes)).unwrap());
    allowed.restrict_self().unwrap().ruleset == RulesetStatus::FullyEnforced
}

/// Under some kernels, Linux 7.3 for one, no confined thread can move anything to another folder when a Landlock domain
/// around it says nothing about files. Nix puts one around every build.
fn can_move_between_folders(folder: &Path) -> bool {
    let [from, to] = ["from", "to"].map(|name| folder.join(name));
    [&from, &to].into_iter().for_each(|folder| fs::create_dir(folder).unwrap());
    fs::write(from.join("file"), "").unwrap();
    let moved = fs::rename(from.join("file"), to.join("file"));
    [from, to].iter().for_each(|folder| fs::remove_dir_all(folder).unwrap());
    match moved {
        Err(error) if error.kind() == std::io::ErrorKind::CrossesDevices => false,
        other => other.map(|()| true).unwrap(),
    }
}

#[test]
fn random_operations_match_the_model_1() {
    random_operations("random_operations_match_the_model_1", 1..=25);
}
#[test]
fn random_operations_match_the_model_2() {
    random_operations("random_operations_match_the_model_2", 26..=50);
}
#[test]
fn random_operations_match_the_model_3() {
    random_operations("random_operations_match_the_model_3", 51..=75);
}
#[test]
fn random_operations_match_the_model_4() {
    random_operations("random_operations_match_the_model_4", 76..=100);
}

/// The other confinement, also where Landlock would do.
#[test]
fn random_operations_match_the_model_among_read_only_mounts() {
    match child_root() {
        Some(root) => walk_among_read_only_mounts(&root, 101..=105),
        None => {
            confine_with_mounts("random_operations_match_the_model_among_read_only_mounts");
        }
    }
}

fn random_operations(test: &str, seeds: std::ops::RangeInclusive<u64>) {
    if let Some(root) = child_root() {
        return walk_among_read_only_mounts(&root, seeds);
    }
    let outside = tree();
    let first = tree();
    // Without a second file system everything still runs, only never across.
    let second = other_device(&first).unwrap_or_else(tree);
    let walked = std::thread::scope(|scope| {
        let confined = scope.spawn(|| {
            if !confine(&[first.path(), second.path()]) {
                skipped!("needs Landlock with the truncate right, Linux 6.2 or later");
                return true;
            }
            let possible = can_move_between_folders(first.path());
            if possible {
                walk(outside.path(), [first.path(), second.path()], seeds);
            }
            possible
        });
        confined.join().unwrap()
    });
    if !walked {
        // Where mounts aren't possible either, as in a Nix build on GitHub's runners, this says so and skips the test.
        confine_with_mounts(test);
    }
}

/// Runs a test again in a child that can only change its own two folders. False if that isn't possible here.
fn confine_with_mounts(test: &str) -> bool {
    let root = tree();
    let first = root.path().join("first");
    ["first", "outside"].iter().for_each(|name| fs::create_dir(root.path().join(name)).unwrap());
    let second = other_device(&root).unwrap_or_else(tree);
    symlink(second.path(), root.path().join("second")).unwrap();
    let mounts = [(Mount::OnlyWritable, first.as_path()), (Mount::OnlyWritable, second.path())];
    with_mounts(&format!("random::{test}"), root.path(), &mounts)
}

fn walk_among_read_only_mounts(root: &Path, seeds: std::ops::RangeInclusive<u64>) {
    let second = fs::read_link(root.join("second")).unwrap();
    walk(&root.join("outside"), [&root.join("first"), &second], seeds);
}

fn walk(outside: &Path, folders: [&Path; 2], seeds: std::ops::RangeInclusive<u64>) {
    assert!(fs::write(outside.join("escaped"), "").is_err(), "the confinement doesn't work");
    for seed in seeds {
        let tops: Vec<PathBuf> = folders.map(|folder| folder.join(format!("seed-{seed}"))).into();
        tops.iter().for_each(|top| fs::create_dir(top).unwrap());
        let mut world = World::new(seed, tops);
        let ended = catch_unwind(AssertUnwindSafe(|| {
            for _ in 0..50 {
                world.step();
                world.compare();
            }
        }));
        assert!(ended.is_ok(), "seed {seed} failed after:\n{}", world.log.join("\n"));
    }
}
