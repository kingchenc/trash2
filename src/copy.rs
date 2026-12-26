//! Moves from one filesystem to another, where no rename goes: by copy.
//!
//! The copy is made under a name of its own beside its place, is written to the disk, and only
//! then gets its place, at once and only if that is free. After that the source is removed. So at
//! any moment one of the two is whole, nobody takes a half-made copy for the item, and nothing
//! that came to the place meanwhile is replaced.

use std::{
    fs::{self, DirBuilder, File, OpenOptions, Permissions},
    io::{self, ErrorKind},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU32, Ordering},
};

use log::warn;

use super::{get_mount_points, FsError};

#[derive(Debug)]
pub enum CopyError {
    /// The source is as it was, and nothing is left of the copy.
    NotMoved(FsError),
    /// The same, because something has taken the place.
    PlaceTaken,
    /// The copy has its place and is whole. A part of the source could not be removed.
    SourceLeft(FsError),
}

/// Moves `source` to `target`, where nothing may be. Nothing keeps the place during the copy: what
/// another program wrote into an empty file there would be lost.
pub fn move_by_copy(source: &Path, target: &Path) -> Result<(), CopyError> {
    let not_moved = |path: &Path, error| CopyError::NotMoved((path.to_owned(), error));
    // What is mounted below a folder is not that folder's. It would be copied along, and then
    // emptied when the folder is removed.
    let mounts = get_mount_points().map_err(|error| not_moved(source, io::Error::other(error.to_string())))?;
    if let Some(mount) = mounts.iter().find(|mount| mount.starts_with(source)) {
        return Err(not_moved(mount, io::Error::new(ErrorKind::ResourceBusy, "a filesystem is mounted there")));
    }

    // Who may not write to the folder of the source could not remove it in the end: that is seen
    // before all is copied for nothing.
    let source_parent = source.parent().ok_or_else(|| not_moved(source, ErrorKind::InvalidInput.into()))?;
    drop(Stage::new(source_parent).map_err(|error| not_moved(source_parent, error))?);

    let parent = target.parent().ok_or_else(|| not_moved(target, ErrorKind::InvalidInput.into()))?;
    let stage = Stage::new(parent).map_err(|error| not_moved(parent, error))?;
    let copy = stage.0.join("copy");
    let metadata = source.symlink_metadata().map_err(|error| not_moved(source, error))?;
    copy_tree(source, &copy, metadata.dev()).map_err(CopyError::NotMoved)?;
    flush(&stage.0).map_err(|error| not_moved(target, error))?;
    if metadata.is_dir() {
        // A folder can only be moved by who may write to it. Its own rights come after that.
        fs::set_permissions(&copy, Permissions::from_mode(0o700)).map_err(|error| not_moved(target, error))?;
    }
    #[cfg(test)]
    if let Some(action) = BEFORE_ITS_PLACE.take() {
        action();
    }
    rename_to_free_place(&copy, target, metadata.is_dir()).map_err(|error| match error.kind() {
        ErrorKind::AlreadyExists => CopyError::PlaceTaken,
        _ => not_moved(target, error),
    })?;
    drop(stage);
    let rights = if metadata.is_dir() {
        File::open(target).and_then(|folder| take_over_rights(&folder, &metadata))
    } else {
        Ok(())
    };
    if let Err(error) = rights.and_then(|()| flush(parent)) {
        discard(target);
        return Err(not_moved(target, error));
    }

    // Should another program have removed the source by now, the copy is all there is.
    let gone = |error: &io::Error| error.kind() == ErrorKind::NotFound && source.symlink_metadata().is_err();
    if metadata.is_dir() {
        fs::remove_dir_all(source).or_else(|error| if gone(&error) { Ok(()) } else { Err(error) }).map_err(|error| {
            let message = format!("could not be removed whole ({error}); all of it is in {target:?}");
            // Not of its own kind: a refused permission here must not pass for a trash that cannot be used.
            CopyError::SourceLeft((source.to_owned(), io::Error::other(message)))
        })
    } else {
        fs::remove_file(source).or_else(|error| if gone(&error) { Ok(()) } else { Err(error) }).map_err(|error| {
            // It is still whole, other than a folder of which a part may be gone.
            discard(target);
            not_moved(source, error)
        })
    }
}

#[cfg(test)]
thread_local! {
    /// Done once, when a copy is whole and has not got its place yet.
    pub static BEFORE_ITS_PLACE: std::cell::Cell<Option<Box<dyn FnOnce()>>> = const { std::cell::Cell::new(None) };
}

/// Renames within a filesystem. If something is at `to`, the error is `AlreadyExists`.
fn rename_to_free_place(from: &Path, to: &Path, is_folder: bool) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    match rename_no_replace(from, to) {
        // Not every filesystem knows how, NFS for one.
        Err(error) if matches!(error.raw_os_error(), Some(libc::EINVAL | libc::ENOSYS | libc::EOPNOTSUPP)) => {}
        result => return result,
    }
    rename_to_free_place_by_two_steps(from, to, is_folder)
}

#[cfg(target_os = "linux")]
fn rename_no_replace(from: &Path, to: &Path) -> io::Result<()> {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};

    let (from, to) = (CString::new(from.as_os_str().as_bytes())?, CString::new(to.as_os_str().as_bytes())?);
    // As a system call: older C libraries have no function for it.
    // SAFETY: Both paths end with a zero byte.
    let result = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

fn rename_to_free_place_by_two_steps(from: &Path, to: &Path, is_folder: bool) -> io::Result<()> {
    if is_folder {
        fs::create_dir(to)?;
        // It replaces the empty folder, and none with something in it.
        return fs::rename(from, to).map_err(|error| match fs::remove_dir(to) {
            Err(kept) if kept.kind() == ErrorKind::DirectoryNotEmpty => ErrorKind::AlreadyExists.into(),
            _ => error,
        });
    }
    match fs::hard_link(from, to) {
        // The other name goes with its folder.
        Ok(()) => return Ok(()),
        Err(error) if error.kind() == ErrorKind::AlreadyExists => return Err(error),
        // Not every filesystem has more than one name for a file.
        Err(_) => {}
    }
    drop(OpenOptions::new().create_new(true).write(true).open(to)?);
    fs::rename(from, to).inspect_err(|_| {
        let _ = fs::remove_file(to);
    })
}

/// A folder of our own beside others, for the copy while it is made. It goes with all that is in it.
struct Stage(PathBuf);

impl Stage {
    fn new(parent: &Path) -> io::Result<Self> {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        loop {
            let count = COUNT.fetch_add(1, Ordering::Relaxed);
            let path = parent.join(format!(".trash2-copy-{}-{count}", std::process::id()));
            match DirBuilder::new().mode(0o700).create(&path) {
                Ok(()) => return Ok(Self(path)),
                Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        }
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        discard(&self.0);
    }
}

fn copy_tree(source: &Path, target: &Path, device: u64) -> Result<(), FsError> {
    let from = |error| (source.to_owned(), error);
    let to = |error| (target.to_owned(), error);

    let metadata = source.symlink_metadata().map_err(from)?;
    let file_type = metadata.file_type();
    if file_type.is_symlink() {
        // The link itself, wherever it leads.
        let link = fs::read_link(source).map_err(from)?;
        std::os::unix::fs::symlink(link, target).map_err(to)?;
        take_over_owner(target, &metadata);
        return Ok(());
    }
    if file_type.is_dir() {
        if metadata.dev() != device {
            return Err(from(io::Error::new(ErrorKind::ResourceBusy, "another filesystem begins there")));
        }
        DirBuilder::new().mode(0o700).create(target).map_err(to)?;
        for entry in fs::read_dir(source).map_err(from)? {
            let entry = entry.map_err(from)?;
            copy_tree(&entry.path(), &target.join(entry.file_name()), device)?;
        }
    } else if file_type.is_file() {
        // Not followed and not waited for, should it have become a link or a pipe by now.
        let flags = libc::O_NOFOLLOW | libc::O_NONBLOCK;
        let mut input = OpenOptions::new().read(true).custom_flags(flags).open(source).map_err(from)?;
        if !input.metadata().map_err(from)?.is_file() {
            return Err(from(cannot_be_copied()));
        }
        let mut output = OpenOptions::new().write(true).create_new(true).mode(0o600).open(target).map_err(to)?;
        io::copy(&mut input, &mut output).map_err(from)?;
    } else {
        return Err(from(cannot_be_copied()));
    }

    take_over_owner(target, &metadata);
    let copy = File::open(target).map_err(to)?;
    let mut times = fs::FileTimes::new();
    if let Ok(time) = metadata.accessed() {
        times = times.set_accessed(time);
    }
    if let Ok(time) = metadata.modified() {
        times = times.set_modified(time);
    }
    copy.set_times(times).map_err(to)?;
    take_over_rights(&copy, &metadata).map_err(to)?;
    // Linux writes all of it to the disk at once, see `flush`.
    #[cfg(not(target_os = "linux"))]
    copy.sync_all().map_err(to)?;
    Ok(())
}

fn cannot_be_copied() -> io::Error {
    io::Error::new(ErrorKind::Unsupported, "is no file, folder or link, and can only be moved within its filesystem")
}

/// Only root may give a file to another user, so for others it stays theirs.
fn take_over_owner(copy: &Path, metadata: &fs::Metadata) {
    let _ = std::os::unix::fs::lchown(copy, Some(metadata.uid()), Some(metadata.gid()));
}

fn take_over_rights(copy: &File, metadata: &fs::Metadata) -> io::Result<()> {
    const SET_ID: u32 = 0o6000;

    let mut mode = metadata.permissions().mode() & 0o7777;
    let made = copy.metadata()?;
    if (made.uid(), made.gid()) != (metadata.uid(), metadata.gid()) {
        // It would run with the rights of another than before.
        mode &= !SET_ID;
    }
    copy.set_permissions(Permissions::from_mode(mode))
}

/// Has the filesystem that `folder` is on write all to the disk that it still holds in memory:
/// the source is removed next.
fn flush(folder: &Path) -> io::Result<()> {
    let folder = File::open(folder)?;
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;
        // SAFETY: The descriptor is open.
        if unsafe { libc::syncfs(folder.as_raw_fd()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
    #[cfg(not(target_os = "linux"))]
    folder.sync_all()
}

/// Removes a copy, also where the rights it took over from its source would not let us.
fn discard(path: &Path) {
    fn remove(path: &Path) -> io::Result<()> {
        if !path.symlink_metadata()?.is_dir() {
            return fs::remove_file(path);
        }
        fs::set_permissions(path, Permissions::from_mode(0o700))?;
        for entry in fs::read_dir(path)? {
            remove(&entry?.path())?;
        }
        fs::remove_dir(path)
    }
    if let Err(error) = remove(path) {
        warn!("Cannot remove the copy {path:?}: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type Rename = fn(&Path, &Path, bool) -> io::Result<()>;

    /// Both ways: the second is for filesystems and systems that do not know the first.
    #[test]
    fn a_rename_to_a_free_place_replaces_nothing() {
        for rename in [rename_to_free_place as Rename, rename_to_free_place_by_two_steps] {
            let dir = tempfile::tempdir_in(".").unwrap();
            let path = |name: &str| dir.path().join(name);
            fs::write(path("file"), "content").unwrap();
            fs::create_dir(path("folder")).unwrap();
            fs::write(path("folder/inside"), "content").unwrap();
            std::os::unix::fs::symlink("nowhere", path("link")).unwrap();

            fs::write(path("their file"), "").unwrap();
            fs::create_dir(path("their folder")).unwrap();
            std::os::unix::fs::symlink("elsewhere", path("their link")).unwrap();
            for (ours, is_folder) in [("file", false), ("folder", true), ("link", false)] {
                for theirs in ["their file", "their folder", "their link"] {
                    let inode = path(theirs).symlink_metadata().unwrap().ino();
                    let error = rename(&path(ours), &path(theirs), is_folder).unwrap_err();
                    assert_eq!(error.kind(), ErrorKind::AlreadyExists, "{ours} to {theirs}: {error}");
                    assert_eq!(path(theirs).symlink_metadata().unwrap().ino(), inode, "{ours} replaced {theirs}");
                    assert!(path(ours).symlink_metadata().is_ok());
                }
                let free = path(&format!("new {ours}"));
                rename(&path(ours), &free, is_folder).unwrap();
            }
            assert_eq!(fs::read_to_string(path("new file")).unwrap(), "content");
            assert_eq!(fs::read_to_string(path("new folder/inside")).unwrap(), "content");
            assert_eq!(fs::read_link(path("new link")).unwrap(), Path::new("nowhere"));
        }
    }
}
