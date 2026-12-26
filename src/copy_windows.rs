//! Out of the recycle bin to another drive, where no move goes: by copy.
//!
//! The copy is made under a name of its own beside its place, is written to the disk, and only
//! then gets its place, at once and only if that is free. So nobody takes a half-made copy for the
//! item, and nothing that is there is replaced.
//!
//! Not by the Shell. `ITransferSource::MoveItem` refuses another drive. `IFileOperation::MoveItem`
//! goes there, but leaves a folder half here and half there if a part of it cannot be moved, and
//! it makes an empty folder of a junction, as `CopyItem` does.

use std::{
    ffi::OsStr,
    fs::{self, File, FileTimes, OpenOptions},
    io::{self, ErrorKind},
    os::windows::fs::{FileTimesExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU32, Ordering},
};

use log::warn;

use windows::{
    core::{Result, PCWSTR},
    Win32::Storage::FileSystem::*,
};

use super::to_wide_path;

/// A whole copy that has not got its place yet. It goes when this is dropped.
pub struct Copy {
    /// A folder of our own in that of the place, for the copy while it is made.
    stage: PathBuf,
    place: PathBuf,
}

impl Copy {
    /// Copies the item at `source`. Its place is `name` in `folder`.
    pub fn new(source: &Path, folder: &Path, name: &OsStr) -> Result<Self> {
        // Resolved paths can be of any length. The item itself is not: it can be a link.
        let source_name = source.file_name().ok_or(io::Error::from(ErrorKind::InvalidInput))?;
        let source = source.parent().unwrap_or(Path::new("")).canonicalize()?.join(source_name);
        let folder = folder.canonicalize()?;
        let copy = Self { stage: new_stage(&folder)?, place: folder.join(name) };
        copy_tree(&source, &copy.path())?;
        Ok(copy)
    }

    fn path(&self) -> PathBuf {
        self.stage.join("copy")
    }

    /// Moves it to its place, and says where that is. It fails if something is there.
    pub fn take_place(self) -> Result<PathBuf> {
        #[cfg(test)]
        if let Some(action) = BEFORE_ITS_PLACE.take() {
            action();
        }
        let (from, to) = (to_wide_path(self.path()), to_wide_path(&self.place));
        // It would need a flag to replace what is there.
        unsafe { MoveFileExW(PCWSTR(from.as_ptr()), PCWSTR(to.as_ptr()), MOVEFILE_WRITE_THROUGH) }?;
        Ok(self.place.clone())
    }
}

impl Drop for Copy {
    fn drop(&mut self) {
        if let Err(error) = remove(&self.stage) {
            warn!("Cannot remove the copy {:?}: {error}", self.stage);
        }
    }
}

#[cfg(test)]
thread_local! {
    /// Done once, when a copy is whole and has not got its place yet.
    static BEFORE_ITS_PLACE: std::cell::Cell<Option<Box<dyn FnOnce()>>> = const { std::cell::Cell::new(None) };
}

fn new_stage(folder: &Path) -> io::Result<PathBuf> {
    static COUNT: AtomicU32 = AtomicU32::new(0);
    loop {
        let count = COUNT.fetch_add(1, Ordering::Relaxed);
        let path = folder.join(format!(".trash2-copy-{}-{count}", std::process::id()));
        match fs::create_dir(&path) {
            Ok(()) => return Ok(path),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
}

fn copy_tree(source: &Path, target: &Path) -> Result<()> {
    let metadata = source.symlink_metadata()?;
    let is_folder = metadata.file_attributes() & FILE_ATTRIBUTE_DIRECTORY.0 != 0;
    // Junctions too. The link itself is copied, wherever it leads.
    let is_link = metadata.is_symlink();
    let (from, to) = (to_wide_path(source), to_wide_path(target));
    let (from, to) = (PCWSTR(from.as_ptr()), PCWSTR(to.as_ptr()));
    if is_folder {
        // With its attributes and streams, and with what makes it a link.
        if let Err(error) = unsafe { CreateDirectoryExW(from, to, None) } {
            if is_link {
                return Err(error);
            }
            // The other filesystem may not know all of that. It is a folder all the same.
            fs::create_dir(target)?;
        }
        if !is_link {
            for entry in fs::read_dir(source)? {
                let name = entry?.file_name();
                copy_tree(&source.join(&name), &target.join(&name))?;
            }
        }
    } else {
        unsafe { CopyFileExW(from, to, None, None, None, COPY_FILE_FAIL_IF_EXISTS | COPY_FILE_COPY_SYMLINK) }?;
    }

    let mut times = FileTimes::new();
    if let Ok(time) = metadata.created() {
        times = times.set_created(time);
    }
    if let Ok(time) = metadata.accessed() {
        times = times.set_accessed(time);
    }
    if let Ok(time) = metadata.modified() {
        times = times.set_modified(time);
    }
    if is_folder || is_link {
        let flags = FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT;
        let copy = OpenOptions::new().access_mode(FILE_WRITE_ATTRIBUTES.0).custom_flags(flags.0).open(target)?;
        copy.set_times(times)?;
        return Ok(());
    }
    // It has to be on the disk before the item leaves the bin, and that needs the right to write.
    let read_only = metadata.permissions().readonly();
    if read_only {
        set_read_only(target, false)?;
    }
    let copy = File::options().write(true).open(target)?;
    copy.set_times(times)?;
    copy.sync_all()?;
    drop(copy);
    if read_only {
        set_read_only(target, true)?;
    }
    Ok(())
}

fn set_read_only(path: &Path, read_only: bool) -> io::Result<()> {
    let mut permissions = path.symlink_metadata()?.permissions();
    permissions.set_readonly(read_only);
    fs::set_permissions(path, permissions)
}

/// Removes a file, a link or a folder with all that is in it, read-only or not.
pub fn remove(path: &Path) -> io::Result<()> {
    let metadata = path.symlink_metadata()?;
    if metadata.is_dir() {
        // Not every filesystem removes what is read-only.
        make_writable(path, &metadata)?;
        return fs::remove_dir_all(path);
    }
    if metadata.file_attributes() & FILE_ATTRIBUTE_DIRECTORY.0 != 0 {
        // A link to a folder.
        return fs::remove_dir(path);
    }
    if !metadata.permissions().readonly() {
        return fs::remove_file(path);
    }
    set_read_only(path, false)?;
    fs::remove_file(path).inspect_err(|_| {
        let _ = set_read_only(path, true);
    })
}

/// A folder and all that is in it. What a link leads to is not in it.
fn make_writable(path: &Path, metadata: &fs::Metadata) -> io::Result<()> {
    if metadata.is_symlink() {
        return Ok(());
    }
    if metadata.permissions().readonly() {
        set_read_only(path, false)?;
    }
    if metadata.is_dir() {
        for entry in fs::read_dir(path)? {
            let path = entry?.path();
            make_writable(&path, &path.symlink_metadata()?)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::BEFORE_ITS_PLACE;
    use crate::{
        os_limited::restore_all,
        tests::{init_logging, Place},
        Error, TrashItem,
    };
    use serial_test::serial;
    use std::{
        fs::{self, File, FileTimes, OpenOptions},
        os::windows::fs::{FileTimesExt, MetadataExt, OpenOptionsExt},
        path::{Path, PathBuf},
        process::Command,
        time::{Duration, SystemTime},
    };
    use windows::{
        core::HRESULT,
        Win32::{Foundation::ERROR_SHARING_VIOLATION, Storage::FileSystem::FILE_SHARE_READ},
    };

    /// Something was trashed from the folder `home`, which leads to another drive since then.
    struct Moved {
        item: TrashItem,
        home: PathBuf,
        place: Place,
        /// Where `home` leads.
        far: tempfile::TempDir,
    }

    impl Moved {
        fn new(name: &str, make: impl FnOnce(&Path)) -> Option<Self> {
            init_logging();
            let (place, far) = (Place::new(), tempfile::tempdir().unwrap());
            let drive = |path: &Path| path.canonicalize().unwrap().components().next().unwrap().as_os_str().to_owned();
            if drive(place.path()) == drive(far.path()) {
                eprintln!("skipped: the folder for temporary files is on the drive of the tests");
                return None;
            }
            let home = place.folder("home");
            make(&home.join(name));
            let item = crate::delete_with_info(home.join(name)).unwrap().unwrap();
            fs::remove_dir(&home).unwrap();
            junction(&home, far.path());
            Some(Self { item, home, place, far })
        }

        fn names_there(&self) -> Vec<String> {
            names_in(self.far.path())
        }

        fn assert_is_in_the_bin(&self) {
            assert_eq!(self.place.trashed(), std::slice::from_ref(&self.item));
        }
    }

    fn junction(link: &Path, target: &Path) {
        let output = Command::new("cmd").args(["/c", "mklink", "/J"]).arg(link).arg(target).output().unwrap();
        assert!(output.status.success(), "{output:?}");
    }

    fn names_in(folder: &Path) -> Vec<String> {
        let entries = fs::read_dir(folder).unwrap();
        let mut names: Vec<_> = entries.map(|entry| entry.unwrap().file_name().into_string().unwrap()).collect();
        names.sort();
        names
    }

    fn stream(path: &Path) -> PathBuf {
        let mut path = path.as_os_str().to_owned();
        path.push(":stream");
        path.into()
    }

    fn time() -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000)
    }

    fn make_old(path: &Path) {
        // FILE_WRITE_ATTRIBUTES and FILE_FLAG_BACKUP_SEMANTICS: folders too.
        let file = OpenOptions::new().access_mode(0x100).custom_flags(0x0200_0000).open(path).unwrap();
        file.set_times(FileTimes::new().set_modified(time()).set_created(time())).unwrap();
    }

    fn assert_old(path: &Path) {
        let metadata = path.symlink_metadata().unwrap();
        assert_eq!((metadata.modified().unwrap(), metadata.created().unwrap()), (time(), time()), "{path:?}");
    }

    /// Read-only, hidden, old, and with a second stream.
    fn make_file(path: &Path) {
        fs::write(path, "content").unwrap();
        fs::write(stream(path), "more").unwrap();
        make_old(path);
        assert!(Command::new("attrib").args(["+R", "+H"]).arg(path).status().unwrap().success());
    }

    fn assert_file(path: &Path) {
        assert_eq!(fs::read_to_string(path).unwrap(), "content");
        assert_eq!(fs::read_to_string(stream(path)).unwrap(), "more");
        assert_old(path);
        assert_eq!(path.metadata().unwrap().file_attributes() & 3, 3, "read-only and hidden");
    }

    #[test]
    #[serial]
    fn a_file_is_restored_to_another_drive_as_it_was() {
        let Some(moved) = Moved::new("file.txt", make_file) else { return };
        restore_all([moved.item.clone()]).unwrap();
        assert_file(&moved.home.join("file.txt"));
        assert_eq!(moved.names_there(), ["file.txt"]);
        assert_eq!(moved.place.trashed(), []);
    }

    #[test]
    #[serial]
    fn a_folder_is_restored_to_another_drive_as_it_was() {
        let elsewhere = tempfile::tempdir().unwrap();
        fs::write(elsewhere.path().join("kept"), "kept").unwrap();
        let mut links = vec!["junction"];
        let make = |folder: &Path| {
            fs::create_dir_all(folder.join("inner/empty")).unwrap();
            make_file(&folder.join("inner/file"));
            junction(&folder.join("junction"), elsewhere.path());
            // Not everybody may make these.
            let to_file = std::os::windows::fs::symlink_file(r"inner\file", folder.join("link"));
            if to_file.and_then(|()| std::os::windows::fs::symlink_dir("inner", folder.join("links"))).is_ok() {
                links.extend(["link", "links"]);
            }
            make_old(&folder.join("inner"));
            make_old(folder);
        };
        let Some(moved) = Moved::new("folder", make) else { return };

        restore_all([moved.item.clone()]).unwrap();

        let folder = moved.home.join("folder");
        assert_file(&folder.join("inner/file"));
        assert_old(&folder.join("inner"));
        assert_old(&folder);
        assert_eq!(names_in(&folder.join("inner")), ["empty", "file"]);
        let mut expected = links.clone();
        expected.push("inner");
        expected.sort_unstable();
        assert_eq!(names_in(&folder), expected);
        assert_eq!(fs::read_link(folder.join("junction")).unwrap(), elsewhere.path());
        if links.contains(&"link") {
            assert_eq!(fs::read_link(folder.join("link")).unwrap(), Path::new(r"inner\file"));
            assert_eq!(fs::read_link(folder.join("links")).unwrap(), Path::new("inner"));
        }
        assert_eq!(names_in(elsewhere.path()), ["kept"]);
        assert_eq!(moved.names_there(), ["folder"]);
        assert_eq!(moved.place.trashed(), []);
    }

    /// The copy of something large takes minutes, and what comes to the place meanwhile stays.
    #[test]
    #[serial]
    fn what_takes_the_place_during_the_copy_is_not_replaced() {
        let folder = |path: &Path| fs::create_dir(path).unwrap();
        let file = |path: &Path| fs::write(path, "content").unwrap();
        for make in [&folder as &dyn Fn(&Path), &file] {
            for theirs in [&folder as &dyn Fn(&Path), &file] {
                let Some(moved) = Moved::new("item", make) else { return };
                let taken = moved.home.join("item");
                theirs(&taken);
                let before = taken.metadata().unwrap();
                fs::rename(&taken, moved.home.join("theirs")).unwrap();
                let home = moved.home.clone();
                let arrives = move || fs::rename(home.join("theirs"), home.join("item")).unwrap();
                BEFORE_ITS_PLACE.set(Some(Box::new(arrives)));

                match restore_all([moved.item.clone()]) {
                    Err(Error::RestoreCollision { path, remaining_items }) => {
                        assert_eq!(path, taken);
                        assert_eq!(remaining_items, std::slice::from_ref(&moved.item));
                    }
                    other => panic!("expected a collision, got {other:?}"),
                }
                let after = taken.metadata().unwrap();
                assert_eq!((after.is_dir(), after.len()), (before.is_dir(), before.len()));
                assert_eq!(after.creation_time(), before.creation_time());
                assert_eq!(moved.names_there(), ["item"]);
                moved.assert_is_in_the_bin();
            }
        }
    }

    #[test]
    #[serial]
    fn a_copy_stays_if_the_bin_is_emptied_meanwhile() {
        for make in [|path: &Path| fs::write(path, "content").unwrap(), |path: &Path| fs::create_dir(path).unwrap()] {
            let Some(moved) = Moved::new("item", make) else { return };
            let item = moved.item.clone();
            BEFORE_ITS_PLACE.set(Some(Box::new(move || crate::os_limited::purge_all([item]).unwrap())));
            restore_all([moved.item.clone()]).unwrap();
            assert_eq!(moved.names_there(), ["item"]);
            assert_eq!(moved.place.trashed(), []);
        }
    }

    fn assert_in_use(result: Result<(), Error>) -> String {
        match result {
            Err(Error::Os { code, description }) => {
                let in_use = [
                    HRESULT::from_win32(ERROR_SHARING_VIOLATION.0),
                    windows::Win32::UI::Shell::COPYENGINE_E_SHARING_VIOLATION_SRC,
                ];
                assert!(in_use.contains(&HRESULT(code)), "{code:#010x}: {description}");
                description
            }
            other => panic!("expected Error::Os, got {other:?}"),
        }
    }

    #[test]
    #[serial]
    fn what_cannot_be_copied_whole_stays_in_the_bin() {
        let make = |folder: &Path| {
            fs::create_dir(folder).unwrap();
            fs::write(folder.join("a"), "a").unwrap();
            fs::write(folder.join("b"), "b").unwrap();
        };
        let Some(moved) = Moved::new("folder", make) else { return };
        let in_bin = Path::new(&moved.item.id);
        let in_use = OpenOptions::new().read(true).share_mode(0).open(in_bin.join("b")).unwrap();

        let result = restore_all([moved.item.clone()]);
        drop(in_use);

        assert_in_use(result);
        assert_eq!(moved.names_there(), [""; 0]);
        moved.assert_is_in_the_bin();
        assert_eq!(names_in(in_bin), ["a", "b"]);
    }

    #[test]
    #[serial]
    fn what_cannot_leave_the_bin_is_there_whole() {
        let hold = |path: PathBuf| File::options().read(true).share_mode(FILE_SHARE_READ.0).open(path).unwrap();

        // A file is still whole in the bin, and a copy would be one too many.
        let Some(moved) = Moved::new("file", make_file) else { return };
        let in_use = hold(PathBuf::from(&moved.item.id));
        let result = restore_all([moved.item.clone()]);
        drop(in_use);
        assert_in_use(result);
        assert_eq!(moved.names_there(), [""; 0]);
        moved.assert_is_in_the_bin();

        // Of a folder a part can be gone from there: it stays where it was.
        let make = |folder: &Path| {
            fs::create_dir(folder).unwrap();
            fs::write(folder.join("a"), "a").unwrap();
            fs::write(folder.join("b"), "b").unwrap();
        };
        let Some(moved) = Moved::new("folder", make) else { return };
        let in_use = hold(Path::new(&moved.item.id).join("b"));
        let result = restore_all([moved.item.clone()]);
        drop(in_use);
        let description = assert_in_use(result);
        assert!(description.contains("all of it is back"), "{description}");
        assert_eq!(moved.names_there(), ["folder"]);
        assert_eq!(names_in(&moved.home.join("folder")), ["a", "b"]);
        moved.assert_is_in_the_bin();
    }
}
