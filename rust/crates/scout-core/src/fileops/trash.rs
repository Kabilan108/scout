//! The freedesktop trash: <https://specifications.freedesktop.org/trash-spec/1.0/>

use std::ffi::{OsStr, OsString};
use std::fs::DirBuilder;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Component, Path, PathBuf};

use rustix::fs::{CWD, Mode, OFlags, mkdirat, openat};
use rustix::io::{Errno, Result};

use super::numbered_name;
use super::rename::rename_at;
use super::run::{Run, Step};
use super::sys::{self, Place, Stat};
use crate::os_message;

/// $XDG_DATA_HOME/Trash
pub fn home_trash() -> PathBuf {
    trash_below(std::env::var_os("XDG_DATA_HOME"), std::env::var_os("HOME"))
}

/// The basedir specification says to ignore a relative $XDG_DATA_HOME.
fn trash_below(data: Option<OsString>, home: Option<OsString>) -> PathBuf {
    let data = data.filter(|d| sys::is_absolute(d)).map(PathBuf::from);
    let home = || PathBuf::from(home.filter(|h| !h.is_empty()).unwrap_or_else(|| "/".into()));
    data.unwrap_or_else(|| home().join(".local/share")).join("Trash")
}

/// The `.trashinfo` file of `<trash>/files/<name>`, if there is one.
pub fn trash_info_path(trashed: &Path) -> Option<PathBuf> {
    info_place(trashed).filter(|info| info.exists())
}

/// Where that file is, or would be.
pub(super) fn info_place(trashed: &Path) -> Option<PathBuf> {
    let files = trashed.parent().filter(|files| files.file_name() == Some(OsStr::new("files")))?;
    Some(files.with_file_name("info").join(info_name(trashed.file_name()?)))
}

pub(super) fn info_name(name: &OsStr) -> OsString {
    let mut info = name.to_owned();
    info.push(".trashinfo");
    info
}

/// Where a file in a trash (`<trash>/files/<name>`) came from.
pub fn trash_original_path(trashed: &Path) -> Option<PathBuf> {
    let text = std::fs::read(trash_info_path(trashed)?).ok()?;
    let mut in_section = false;
    let recorded = text.split(|&b| b == b'\n').map(<[u8]>::trim_ascii).find_map(|line| {
        if line.starts_with(b"[") {
            in_section = line == b"[Trash Info]";
        }
        line.strip_prefix(b"Path=").filter(|_| in_section)
    })?;
    let recorded = PathBuf::from(OsString::from_vec(percent_decoded(recorded)));
    if recorded.as_os_str().is_empty() || recorded.as_os_str().as_bytes().contains(&0) {
        return None;
    }
    if recorded.is_absolute() {
        return Some(clean(&recorded));
    }
    // A trash on another mount stores paths relative to the top of that mount, and none may lead out of it.
    if recorded.components().any(|part| part == Component::ParentDir) {
        return None;
    }
    let trash = trashed.parent()?.parent()?;
    let above = trash.parent()?;
    let top = if trash.file_name()?.as_bytes().starts_with(b".Trash-") {
        above
    } else if above.file_name()? == ".Trash" {
        above.parent()?
    } else {
        return None;
    };
    Some(clean(&top.join(recorded)))
}

/// Resolves "." and ".." by name only.
pub(crate) fn clean(path: &Path) -> PathBuf {
    let mut clean = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir if matches!(clean.components().next_back(), Some(Component::Normal(_))) => {
                clean.pop();
            }
            Component::ParentDir if clean.has_root() => {}
            part => clean.push(part),
        }
    }
    clean
}

fn percent_encoded(path: &Path) -> String {
    let mut text = String::new();
    for &b in path.as_os_str().as_bytes() {
        if b.is_ascii_alphanumeric() || b"-._~/".contains(&b) {
            text.push(char::from(b));
        } else {
            text.push_str(&format!("%{b:02X}"));
        }
    }
    text
}

fn percent_decoded(text: &[u8]) -> Vec<u8> {
    let digit = |i: usize| text.get(i).and_then(|&b| char::from(b).to_digit(16));
    let mut bytes = Vec::with_capacity(text.len());
    let mut i = 0;
    while i < text.len() {
        match (text[i], digit(i + 1), digit(i + 2)) {
            (b'%', Some(high), Some(low)) => {
                bytes.push((high * 16 + low) as u8);
                i += 3;
            }
            (b, ..) => {
                bytes.push(b);
                i += 1;
            }
        }
    }
    bytes
}

/// Moves `source` into `home`, or into the trash of its own mount if `home` is on another one.
/// Returns where it went, or why it couldn't. Nothing is ever copied, which could take long and fill the disk of the
/// home trash, so a failure leaves the source as it was.
pub(super) fn trash(source: &Path, home: &Path, run: &Run<'_>) -> std::result::Result<PathBuf, String> {
    let text = |error: Errno| os_message(&error.into());
    let failed = |error: Errno| format!("could not move to trash: {}", text(error));
    if !names_an_entry(source) {
        return Err(text(Errno::INVAL));
    }
    let source = std::path::absolute(source).map_err(|e| os_message(&e))?;
    let place = Place::find(&source).map_err(text)?;
    Stat::at(&place.folder, &place.name).map_err(text)?;
    let parent = source.parent().ok_or_else(|| text(Errno::INVAL))?;
    let real = || parent.canonicalize().map(|parent| parent.join(&place.name));

    // A home trash on another mount can't take the file, and whatever is wrong with it doesn't matter.
    if on_same_mount(home, &Stat::of(&place.folder).map_err(text)?) {
        let unusable = |why: String| format!("could not move to trash: {}: {why}", home.display());
        if let Some(above) = home.parent() {
            DirBuilder::new().recursive(true).mode(0o700).create(above).map_err(|e| unusable(os_message(&e)))?;
        }
        let climbs = source.components().any(|part| part == Component::ParentDir);
        let recorded = if climbs { real().map_err(|e| os_message(&e))? } else { source.clone() };
        let trash = Trash::open(CWD, home, home, Owner::Home).map_err(|e| unusable(text(e)))?;
        match trash.take(run, &place, &recorded) {
            Err(Errno::XDEV) => {}
            other => return other.map_err(failed),
        }
    }

    let refused = |why: String| format!("can't trash it on this disk: {why}");
    // The path as seen from the mount, since the source's own may lead through symlinks.
    let found = (run.host.mount_top)(parent).zip(real().ok());
    let (top, real) = found.ok_or_else(|| refused("its mount wasn't found".into()))?;
    let below = if top == Path::new("/") { Ok(&*real) } else { real.strip_prefix(&top) };
    let recorded = below.map_err(|_| refused(format!("it isn't below {}", top.display())))?;
    let [shared, own] = trashes_at(&top);
    // Users may lack the right to list it.
    if let (Some(above), Some(user)) = (shared.parent(), shared.file_name())
        && let Ok(folder) = sys::open_real_path(CWD, above)
        && Stat::of(&folder).is_ok_and(|stat| stat.mode.contains(Mode::SVTX))
        && let Ok(trash) = Trash::open(&folder, Path::new(user), &shared, Owner::Mount)
        && let Ok(trashed) = trash.take(run, &place, recorded)
    {
        return Ok(trashed);
    }
    let trash = Trash::open(CWD, &own, &own, Owner::Mount);
    let trash = trash.map_err(|e| refused(format!("{}: {}", own.display(), text(e))))?;
    trash.take(run, &place, recorded).map_err(|error| match error {
        Errno::XDEV => refused(format!("{} is on another one", own.display())),
        error => failed(error),
    })
}

/// False for paths like "folder/.", which would name the folder itself once they are cleaned up.
fn names_an_entry(path: &Path) -> bool {
    let path = path.as_os_str().as_bytes();
    let end = path.iter().rposition(|&b| b != b'/').map_or(0, |last| last + 1);
    let name = path[..end].rsplit(|&b| b == b'/').next().unwrap_or_default();
    !matches!(name, b"" | b"." | b"..")
}

/// The user's part of the shared trash that an administrator may have made on a mount, and the user's own trash there.
pub(super) fn trashes_at(top: &Path) -> [PathBuf; 2] {
    let user = rustix::process::getuid().as_raw();
    [top.join(".Trash").join(user.to_string()), top.join(format!(".Trash-{user}"))]
}

/// Judged by the closest folder above `home` that exists.
fn on_same_mount(home: &Path, folder: &Stat) -> bool {
    let closest = home.ancestors().find_map(|path| sys::open_path(path).ok());
    closest.and_then(|path| Stat::of(path).ok()).is_some_and(|stat| stat.same_mount(folder))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Owner {
    /// In the user's own folder, who may have put symlinks there.
    Home,
    /// At the top of a mount, where others can write as well, so a symlink could be a trap.
    Mount,
}

struct Trash {
    path: PathBuf,
    files: OwnedFd,
    info: OwnedFd,
}

impl Trash {
    fn open(parent: impl AsFd, name: &Path, path: &Path, owner: Owner) -> Result<Self> {
        let trash = open_or_create(parent, name, owner)?;
        let user = rustix::process::getuid().as_raw();
        if Stat::of(&trash)?.uid != user {
            return Err(Errno::PERM);
        }
        let files = open_or_create(&trash, Path::new("files"), owner)?;
        let info = open_or_create(&trash, Path::new("info"), owner)?;
        if owner == Owner::Mount && (Stat::of(&files)?.uid != user || Stat::of(&info)?.uid != user) {
            return Err(Errno::PERM);
        }
        Ok(Self { path: path.to_owned(), files, info })
    }

    /// Under its own name or the first free numbered one. An entry without its info, or an info without its entry, as a
    /// crash leaves them, keeps its name too. `recorded` is what the info file says about where the entry came from.
    fn take(&self, run: &Run<'_>, place: &Place, recorded: &Path) -> Result<PathBuf> {
        let deleted = jiff::Zoned::now().strftime("%Y-%m-%dT%H:%M:%S");
        let text = format!("[Trash Info]\nPath={}\nDeletionDate={deleted}\n", percent_encoded(recorded));
        for n in 1..10_000 {
            let name = if n == 1 { place.name.clone() } else { numbered_name(&place.name, n) };
            match self.try_name(run, place, &name, &text) {
                Err(Errno::EXIST) => {}
                other => return other,
            }
        }
        Err(Errno::EXIST)
    }

    /// The info file comes first, and claims the name.
    fn try_name(&self, run: &Run<'_>, place: &Place, name: &OsStr, text: &str) -> Result<PathBuf> {
        let info = info_name(name);
        let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC;
        let file = openat(&self.info, &info, flags, Mode::RUSR | Mode::WUSR)?;
        let made = Stat::of(&file);
        let entry = self.path.join("files").join(name);
        let taken = sys::write_all(&file, text.as_bytes()).and_then(|()| sys::close(file)).and_then(|()| {
            run.step(Step::Rename, &entry);
            rename_at(&place.folder, &place.name, &self.files, name)
        });
        taken.map(|()| entry).inspect_err(|_| {
            // At worst it stays, which only costs the name. Another program's in its place isn't ours to remove.
            let _ = made.and_then(|made| sys::remove_ours(&self.info, &info, &made));
        })
    }
}

fn open_or_create(parent: impl AsFd, name: &Path, owner: Owner) -> Result<OwnedFd> {
    let follow = if owner == Owner::Home { OFlags::empty() } else { OFlags::NOFOLLOW };
    let flags = follow | OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
    match openat(&parent, name, flags, Mode::empty()) {
        Err(Errno::NOENT) => {}
        other => return other,
    }
    match mkdirat(&parent, name, Mode::RWXU) {
        Ok(()) | Err(Errno::EXIST) => openat(&parent, name, flags, Mode::empty()),
        Err(error) => Err(error),
    }
}

/// The top folder of the mount that holds `folder`.
pub(super) fn mount_top(folder: &Path) -> Option<PathBuf> {
    let real = folder.canonicalize().ok()?;
    let mount = Stat::at(CWD, &real).ok()?;
    let same = |f: &&Path| Stat::at(CWD, *f).is_ok_and(|stat| stat.same_mount(&mount));
    real.ancestors().take_while(same).last().map(Path::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_home_trash_follows_the_basedir_rules() {
        let below = |data: Option<&str>, home: Option<&str>| trash_below(data.map(Into::into), home.map(Into::into));
        assert_eq!(below(Some("/data"), Some("/home/you")), Path::new("/data/Trash"));
        assert_eq!(below(Some("relative"), Some("/home/you")), Path::new("/home/you/.local/share/Trash"));
        assert_eq!(below(Some(""), Some("/home/you")), Path::new("/home/you/.local/share/Trash"));
        assert_eq!(below(None, None), Path::new("/.local/share/Trash"));
    }

    #[test]
    fn percent_encoding_keeps_every_byte() {
        let all = PathBuf::from(OsString::from_vec((1..=255).collect()));
        assert_eq!(percent_decoded(percent_encoded(&all).as_bytes()), all.as_os_str().as_bytes());
        assert_eq!(percent_encoded(Path::new("/a b/ü%~_-.x")), "/a%20b/%C3%BC%25~_-.x");
        assert_eq!(percent_decoded(b"%4"), b"%4");
        assert_eq!(percent_decoded(b"%zz%41"), b"%zzA");
    }

    #[test]
    fn clean_paths() {
        for (path, expected) in
            [("/a/./b//c/", "/a/b/c"), ("/a/../b", "/b"), ("/../a", "/a"), ("/", "/"), ("a/../..", ".."), ("../../a", "../../a")]
        {
            assert_eq!(clean(Path::new(path)).as_os_str(), expected);
        }
    }
}
