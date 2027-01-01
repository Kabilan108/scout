use std::mem::MaybeUninit;
use std::os::fd::{AsRawFd, BorrowedFd};
use std::path::Path;

use rustix::fd::OwnedFd;
use rustix::fs::inotify;

use super::watcher::{ENTRIES, open_inotify};

/// Watches one folder from before it is listed until someone asks whether anything happened since.
/// It tells a listing that is still right from one that missed a change before a [`super::FolderWatcher`] began.
pub struct Vigil {
    /// `None` once closed.
    inotify: Option<OwnedFd>,
    /// Device and inode.
    folder: (u64, u64),
}

impl Vigil {
    /// `None` where watching isn't possible.
    pub(super) fn begin(folder: BorrowedFd<'_>) -> Option<Self> {
        let stat = rustix::fs::fstat(folder).ok()?;
        let inotify = open_inotify().ok()?;
        // The open folder itself, whatever its path leads to by now.
        inotify::add_watch(&inotify, format!("/proc/self/fd/{}", folder.as_raw_fd()), ENTRIES).ok()?;
        Some(Self { inotify: Some(inotify), folder: (stat.st_dev, stat.st_ino) })
    }

    /// True if `path` still leads to the folder and nothing was reported about it. May wait for a slow disk.
    pub fn is_undisturbed(mut self, path: &Path) -> bool {
        let Some(inotify) = self.inotify.take() else { return false };
        let is_same = rustix::fs::stat(path).is_ok_and(|stat| (stat.st_dev, stat.st_ino) == self.folder);
        let mut buffer = [MaybeUninit::uninit(); 1024];
        is_same && matches!(inotify::Reader::new(&inotify, &mut buffer).next(), Err(rustix::io::Errno::AGAIN))
    }
}

impl Drop for Vigil {
    /// Closing one can take the kernel several milliseconds, too long for the UI thread.
    fn drop(&mut self) {
        if let Some(inotify) = self.inotify.take() {
            // Without a thread it closes here.
            let _ = std::thread::Builder::new().name("end-vigil".into()).spawn(move || drop(inotify));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::{PermissionsExt, symlink};

    use super::super::list_watched;
    use super::*;

    fn disturbed_by(change: impl FnOnce(&Path)) -> bool {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("a");
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("file"), "").unwrap();
        let (listed, vigil) = list_watched(&folder);
        assert_eq!(listed.unwrap().len(), 1);
        change(&folder);
        !vigil.unwrap().is_undisturbed(&folder)
    }

    #[test]
    fn only_changes_disturb_it() {
        assert!(!disturbed_by(|_| {}));
        assert!(!disturbed_by(|folder| {
            super::super::list_directory(folder).unwrap();
            fs::read(folder.join("file")).unwrap();
        }));
        assert!(disturbed_by(|folder| fs::write(folder.join("new"), "").unwrap()));
        assert!(disturbed_by(|folder| fs::remove_file(folder.join("file")).unwrap()));
        assert!(disturbed_by(|folder| fs::rename(folder.join("file"), folder.join("other")).unwrap()));
        assert!(disturbed_by(|folder| fs::set_permissions(folder.join("file"), PermissionsExt::from_mode(0o600)).unwrap()));
    }

    #[test]
    fn a_path_that_leads_elsewhere_disturbs_it() {
        assert!(disturbed_by(|folder| {
            fs::rename(folder, folder.with_file_name("b")).unwrap();
            fs::create_dir(folder).unwrap();
        }));
        assert!(disturbed_by(|folder| fs::remove_dir_all(folder).unwrap()));

        let dir = tempfile::tempdir().unwrap();
        let link = dir.path().join("link");
        for name in ["old", "new"] {
            fs::create_dir(dir.path().join(name)).unwrap();
        }
        symlink("old", &link).unwrap();
        let (_, vigil) = list_watched(&link);
        fs::remove_file(&link).unwrap();
        symlink("new", &link).unwrap();
        assert!(!vigil.unwrap().is_undisturbed(&link));
    }

    #[test]
    fn a_folder_that_cannot_be_opened_has_none() {
        let dir = tempfile::tempdir().unwrap();
        let (listed, vigil) = list_watched(&dir.path().join("missing"));
        assert!(listed.is_err() && vigil.is_none());
    }
}
