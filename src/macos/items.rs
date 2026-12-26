//! What can be done with an item that `delete_with_info` gave.
//!
//! macOS has no function for any of it, but the item is a file at a path we know, on the volume it
//! always was on.
//!
//! There is no `list`. The old places stand in the `.DS_Store` of the trash, in a format that Apple
//! does not document, and not all of them. As seen on macOS 26.7: `NSFileManager` writes its own at
//! once. What Finder deleted was still missing after 20 seconds, and came with the next change.
//! What was moved there by a rename never came, and what had left stayed.

use std::{
    borrow::Borrow,
    ffi::CString,
    fs,
    io::{self, ErrorKind},
    mem::size_of,
    os::unix::ffi::OsStrExt,
    path::Path,
};

use crate::{Error, TrashItem, TrashItemMetadata, TrashItemSize};

/// When something came to the folder it is in, in seconds since the Unix epoch: for what lies in
/// the trash, when it was put there. Nothing that is done to the file itself changes that. `None`
/// if the filesystem does not note it. A link is not followed.
pub fn time_added(path: &Path) -> io::Result<Option<i64>> {
    #[repr(C, packed(4))]
    struct Answer {
        length: u32,
        given: libc::attribute_set_t,
        added: libc::timespec,
    }

    let path = CString::new(path.as_os_str().as_bytes())?;
    // SAFETY: All of both is plain numbers.
    let (mut wanted, mut answer) = unsafe { std::mem::zeroed::<(libc::attrlist, Answer)>() };
    wanted.bitmapcount = libc::ATTR_BIT_MAP_COUNT;
    wanted.commonattr = libc::ATTR_CMN_RETURNED_ATTRS | libc::ATTR_CMN_ADDEDTIME;
    // SAFETY: The path ends with a zero byte, and the answer has the size that is said.
    let result = unsafe {
        libc::getattrlist(
            path.as_ptr(),
            (&raw mut wanted).cast(),
            (&raw mut answer).cast(),
            size_of::<Answer>(),
            libc::FSOPT_NOFOLLOW,
        )
    };
    if result != 0 {
        return Err(io::Error::last_os_error());
    }
    let (given, added) = (answer.given, answer.added);
    Ok((given.commonattr & libc::ATTR_CMN_ADDEDTIME != 0).then_some(added.tv_sec))
}

/// Where the item is. Its path alone does not say that: once the item has left the trash, another
/// file of its name gets the same. If that is trashed within the same second, the two items are
/// alike in every field, and it passes for the old one.
fn place_in_trash(item: &TrashItem) -> Result<&Path, Error> {
    let path = Path::new(&item.id);
    match time_added(path) {
        Ok(Some(time)) if time == item.time_deleted => Ok(path),
        Ok(Some(_)) => Err(Error::Unknown {
            description: format!("{:?} has left the trash, another file is at {path:?}", item.original_path()),
        }),
        Ok(None) => Err(Error::Unknown {
            description: format!("the filesystem of {path:?} does not tell whether it is still the same file"),
        }),
        Err(error) => Err(os_error(path, error)),
    }
}

fn os_error(path: &Path, error: io::Error) -> Error {
    let description = format!("{path:?}: {error}");
    match error.raw_os_error() {
        Some(code) => Error::Os { code, description },
        None => Error::Unknown { description },
    }
}

pub fn metadata(item: &TrashItem) -> Result<TrashItemMetadata, Error> {
    let path = place_in_trash(item)?;
    let metadata = path.symlink_metadata().map_err(|error| os_error(path, error))?;
    let size = if metadata.is_dir() {
        TrashItemSize::Entries(fs::read_dir(path).map_err(|error| os_error(path, error))?.count())
    } else {
        TrashItemSize::Bytes(metadata.len())
    };
    Ok(TrashItemMetadata { size })
}

pub fn purge_all<I>(items: I) -> Result<(), Error>
where
    I: IntoIterator,
    <I as IntoIterator>::Item: Borrow<TrashItem>,
{
    // All are looked up before the first is removed.
    let items: Vec<_> = items.into_iter().collect();
    for item in &items {
        place_in_trash(item.borrow())?;
    }
    for item in &items {
        let path = place_in_trash(item.borrow())?;
        let is_dir = path.symlink_metadata().is_ok_and(|metadata| metadata.is_dir());
        let removed = if is_dir { fs::remove_dir_all(path) } else { fs::remove_file(path) };
        removed.map_err(|error| os_error(path, error))?;
    }
    Ok(())
}

pub fn restore_all<T: Borrow<TrashItem>>(items: Vec<T>, own: fn(T) -> TrashItem) -> Result<(), Error> {
    // If a place is taken already, nothing is restored at all. A link that leads nowhere takes it too.
    for item in items.iter() {
        let path = item.borrow().original_path();
        if path.symlink_metadata().is_ok() {
            return Err(Error::RestoreCollision { path, remaining_items: items.into_iter().map(own).collect() });
        }
    }
    // The same if one of them has left the trash.
    for item in items.iter() {
        place_in_trash(item.borrow())?;
    }
    let mut rest = items.into_iter();
    while let Some(item) = rest.next() {
        let path = item.borrow().original_path();
        let from = place_in_trash(item.borrow())?;
        // If it fails, the move says why.
        let _ = fs::create_dir_all(&item.borrow().original_parent);
        match rename_to_free_place(from, &path) {
            Ok(()) => {}
            // The place was free a moment ago. Another program can have taken it, or an item before
            // this one whose name differs only in case.
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                let remaining_items = std::iter::once(item).chain(rest).map(own).collect();
                return Err(Error::RestoreCollision { path, remaining_items });
            }
            Err(error) => return Err(os_error(&path, error)),
        }
    }
    Ok(())
}

/// `std::fs::rename` would replace a file at `to`.
fn rename_to_free_place(from: &Path, to: &Path) -> io::Result<()> {
    let (from, to) = (CString::new(from.as_os_str().as_bytes())?, CString::new(to.as_os_str().as_bytes())?);
    // SAFETY: Both paths end with a zero byte.
    if unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_EXCL) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        macos::{DeleteMethod, TrashContextExtMacos},
        os_limited::{metadata, purge_all, restore_all, restore_all_by_ref},
        tests::{init_logging, Place},
        Error, TrashContext, TrashItem, TrashItemSize,
    };
    use serial_test::serial;
    use std::{
        fs::{self, File, FileTimes, Permissions},
        os::unix::fs::{symlink, MetadataExt, PermissionsExt},
        path::{Path, PathBuf},
        process::Command,
        time::{Duration, SystemTime},
    };

    fn trash_by(method: DeleteMethod, path: &Path) -> TrashItem {
        let mut context = TrashContext::new();
        context.set_delete_method(method);
        context.delete_with_info(path).unwrap().expect("macOS names it")
    }

    /// The faster way, where it does not matter which.
    fn trash(path: &Path) -> TrashItem {
        trash_by(DeleteMethod::NsFileManager, path)
    }

    fn write(place: &Place, name: &str, content: &str) -> PathBuf {
        let path = place.file(name);
        fs::write(&path, content).unwrap();
        path
    }

    fn run(program: &str, args: &[&str], path: &Path) -> String {
        let output = Command::new(program).args(args).arg(path).output().unwrap();
        assert!(output.status.success(), "{program} {args:?} {path:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap()
    }

    fn assert_refused(result: Result<(), Error>) {
        assert!(matches!(result, Err(Error::Os { .. } | Error::Unknown { .. })), "{result:?}");
    }

    /// Runs until the next second begins: what is trashed then has another time of deletion.
    fn wait_for_the_next_second() {
        let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap();
        std::thread::sleep(Duration::from_nanos(u64::from(1_010_000_000 - now.subsec_nanos())));
    }

    #[test]
    #[serial]
    fn an_item_comes_back_as_it_was() {
        init_logging();
        for method in [DeleteMethod::Finder, DeleteMethod::NsFileManager] {
            let place = Place::new();
            let folder = place.folder("folder");
            let file = write(&place, r#"a "quoted" back\slash 100% ü, comma"#, "content");
            fs::create_dir(folder.join("inner")).unwrap();
            fs::write(folder.join("inner/file"), "in the folder").unwrap();
            symlink("inner/file", folder.join("link")).unwrap();
            let time = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
            File::options().write(true).open(&file).unwrap().set_times(FileTimes::new().set_modified(time)).unwrap();
            for path in [&file, &folder] {
                Command::new("xattr").args(["-w", "org.example.note", "kept"]).arg(path).status().unwrap();
                fs::set_permissions(path, Permissions::from_mode(0o741)).unwrap();
            }
            let inodes = [&file, &folder].map(|path| path.metadata().unwrap().ino());

            let before = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_secs() as i64;
            let items = [&file, &folder].map(|path| trash_by(method, path));
            let after = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_secs() as i64;
            for item in &items {
                assert!((before..=after).contains(&item.time_deleted), "{method:?}: {item:?}");
                assert!(!item.original_path().exists());
            }
            assert_eq!(metadata(&items[0]).unwrap().size, TrashItemSize::Bytes(7));
            assert_eq!(metadata(&items[1]).unwrap().size, TrashItemSize::Entries(2));

            restore_all_by_ref(&items).unwrap();

            for (path, inode) in [&file, &folder].into_iter().zip(inodes) {
                let metadata = path.metadata().unwrap();
                assert_eq!(metadata.ino(), inode, "{path:?} was copied, not moved");
                assert_eq!(metadata.permissions().mode() & 0o777, 0o741);
                assert_eq!(run("xattr", &["-p", "org.example.note"], path).trim_end(), "kept");
            }
            assert_eq!(fs::read_to_string(&file).unwrap(), "content");
            assert_eq!(file.metadata().unwrap().modified().unwrap(), time);
            assert_eq!(fs::read_to_string(folder.join("inner/file")).unwrap(), "in the folder");
            assert_eq!(fs::read_link(folder.join("link")).unwrap(), Path::new("inner/file"));
            for item in items {
                assert!(!Path::new(&item.id).exists(), "{method:?}");
                assert_refused(restore_all([TrashItem { name: "elsewhere".into(), ..item }]));
            }
            assert!(!place.join("elsewhere").exists());
        }
    }

    #[test]
    #[serial]
    fn a_link_comes_back_as_a_link() {
        let place = Place::new();
        let link = place.join("link");
        symlink("nowhere", &link).unwrap();
        place.note(&link);
        restore_all([trash(&link)]).unwrap();
        assert_eq!(fs::read_link(&link).unwrap(), Path::new("nowhere"));
    }

    #[test]
    #[serial]
    fn twins_are_told_apart() {
        let place = Place::new();
        let path = place.join("twin");
        let items = ["first", "second"].map(|content| {
            fs::write(&path, content).unwrap();
            place.note(&path);
            trash(&path)
        });
        match restore_all(items.clone()) {
            Err(Error::RestoreTwins { path: twins, items: given }) => {
                assert_eq!((twins, given), (path.clone(), items.to_vec()))
            }
            other => panic!("expected twins, got {other:?}"),
        }
        let [first, second] = items;
        restore_all([first]).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "first");
        assert!(matches!(restore_all([second.clone()]), Err(Error::RestoreCollision { .. })));
        assert_eq!(fs::read_to_string(&path).unwrap(), "first");
        fs::remove_file(&path).unwrap();
        restore_all([second]).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "second");
    }

    #[test]
    #[serial]
    fn a_restore_replaces_nothing() {
        for (index, make) in [
            |path: &Path| fs::write(path, "theirs").unwrap(),
            |path: &Path| fs::create_dir(path).unwrap(),
            |path: &Path| symlink("nowhere", path).unwrap(),
        ]
        .into_iter()
        .enumerate()
        {
            let place = Place::new();
            let (file, folder) = (write(&place, "file", "ours"), place.folder("folder"));
            fs::write(folder.join("inside"), "ours").unwrap();
            let other = write(&place, "other", "other");
            let items = [&other, &file, &folder].map(|path| trash(path));
            make(&file);
            make(&folder);
            let inodes = [&file, &folder].map(|path| path.symlink_metadata().unwrap().ino());

            match restore_all(items.clone()) {
                Err(Error::RestoreCollision { path, remaining_items }) => {
                    assert_eq!(path, file);
                    assert_eq!(remaining_items, items);
                }
                result => panic!("{index}: expected a collision, got {result:?}"),
            }
            assert!(!other.exists(), "nothing is restored then");
            // The same where the place is taken only after it was looked at.
            for (item, path) in items[1..].iter().zip([&file, &folder]) {
                let error = super::rename_to_free_place(Path::new(&item.id), path).unwrap_err();
                assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists, "{index}: {error}");
            }
            assert_eq!([&file, &folder].map(|path| path.symlink_metadata().unwrap().ino()), inodes);
            assert_eq!(fs::read_to_string(&items[1].id).unwrap(), "ours");
            assert_eq!(metadata(&items[2]).unwrap().size, TrashItemSize::Entries(1));
        }
    }

    /// Where `A` and `a` are one name, the item before takes the place of the next.
    #[test]
    #[serial]
    fn a_name_that_differs_in_case_is_not_replaced() {
        let place = Place::new();
        let items = ["Report", "REPORT"].map(|name| trash(&write(&place, name, name)));
        let result = restore_all(items.clone());
        assert_eq!(fs::read_to_string(place.join("Report")).unwrap(), "Report");
        if !place.join("report").exists() {
            // The filesystem keeps them apart.
            result.unwrap();
            assert_eq!(fs::read_to_string(place.join("REPORT")).unwrap(), "REPORT");
            return;
        }
        match result {
            Err(Error::RestoreCollision { path, remaining_items }) => {
                assert_eq!(path, place.join("REPORT"));
                assert_eq!(remaining_items, items[1..]);
            }
            other => panic!("expected a collision, got {other:?}"),
        }
        assert_eq!(fs::read_to_string(&items[1].id).unwrap(), "REPORT");
    }

    #[test]
    #[serial]
    fn an_item_that_has_left_the_trash_is_refused() {
        let place = Place::new();
        let (kept, path) = (trash(&write(&place, "kept", "kept")), write(&place, "file", "first"));
        let item = trash(&path);
        purge_all([&item]).unwrap();
        assert_refused(purge_all([&kept, &item]));
        assert_refused(restore_all_by_ref([&kept, &item]));
        assert_refused(metadata(&item).map(|_| ()));
        assert!(!path.exists() && !place.join("kept").exists(), "nothing is restored then");

        // Another file gets the path it had there.
        wait_for_the_next_second();
        fs::write(&path, "second").unwrap();
        place.note(&path);
        let other = trash(&path);
        assert_eq!(other.id, item.id, "the test needs this");
        assert_refused(purge_all([&item]));
        assert_refused(restore_all([item.clone()]));
        assert_refused(metadata(&item).map(|_| ()));
        assert_eq!(fs::read_to_string(&other.id).unwrap(), "second");

        // What is done to a file in the trash does not make it another one.
        wait_for_the_next_second();
        fs::set_permissions(&other.id, Permissions::from_mode(0o600)).unwrap();
        run("xattr", &["-w", "org.example.note", "new"], Path::new(&other.id));
        File::options().append(true).open(&other.id).unwrap().set_modified(SystemTime::UNIX_EPOCH).unwrap();
        restore_all([other]).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "second");
        restore_all([kept]).unwrap();
    }

    #[test]
    #[serial]
    fn purge_removes_the_item_and_nothing_else() {
        let place = Place::new();
        let (file, folder, link) = (place.file("file"), place.folder("folder"), place.join("link"));
        let kept = place.folder("kept");
        fs::write(kept.join("inside"), "kept").unwrap();
        fs::write(folder.join("inside"), "gone").unwrap();
        symlink(&kept, folder.join("link")).unwrap();
        symlink(&kept, &link).unwrap();
        place.note(&link);
        let neighbour = trash(&place.file("neighbour"));
        let items = [&file, &folder, &link].map(|path| trash(path));

        purge_all(&items).unwrap();

        for item in &items {
            assert!(Path::new(&item.id).symlink_metadata().is_err(), "{item:?}");
            assert!(item.original_path().symlink_metadata().is_err());
        }
        assert_eq!(fs::read_to_string(kept.join("inside")).unwrap(), "kept");
        restore_all([neighbour]).unwrap();
        purge_all(Vec::<TrashItem>::new()).unwrap();
        restore_all(vec![]).unwrap();
    }

    #[test]
    #[serial]
    fn a_restore_makes_the_folder_again() {
        let place = Place::new();
        let folder = place.folder("folder");
        fs::create_dir(folder.join("deeper")).unwrap();
        let path = write(&place, "folder/deeper/file", "content");
        let item = trash(&path);
        fs::remove_dir_all(&folder).unwrap();
        restore_all([item]).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "content");
    }

    /// A volume of its own, in a file.
    struct Disk {
        root: PathBuf,
        _dir: tempfile::TempDir,
    }

    impl Disk {
        fn new(filesystem: &str) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let (image, root) = (dir.path().join("disk.dmg"), dir.path().canonicalize().unwrap().join("mounted"));
            let name = format!("trash2-{}", std::process::id());
            run("hdiutil", &["create", "-size", "64m", "-fs", filesystem, "-volname", &name], &image);
            run("hdiutil", &["attach", "-nobrowse", "-mountpoint", root.to_str().unwrap()], &image);
            Self { root, _dir: dir }
        }
    }

    impl Drop for Disk {
        fn drop(&mut self) {
            // Something may still look at the new volume, so it is not asked.
            let output = Command::new("hdiutil").args(["detach", "-force"]).arg(&self.root).output();
            eprintln!("{output:?}");
        }
    }

    #[test]
    #[serial]
    fn an_item_of_another_volume_comes_back_there() {
        init_logging();
        for filesystem in ["APFS", "HFS+J"] {
            let disk = Disk::new(filesystem);
            let (file, folder) = (disk.root.join("file"), disk.root.join("folder"));
            fs::write(&file, "content").unwrap();
            fs::create_dir(&folder).unwrap();
            fs::write(folder.join("inside"), "in the folder").unwrap();
            let items = [&file, &folder].map(|path| trash(path));
            assert!(items.iter().all(|item| Path::new(&item.id).starts_with(&disk.root)), "{items:?}");
            assert!(!file.exists() && !folder.exists());

            fs::write(&file, "theirs").unwrap();
            assert!(matches!(restore_all(items.clone()), Err(Error::RestoreCollision { .. })));
            fs::remove_file(&file).unwrap();
            restore_all(items).unwrap();
            assert_eq!(fs::read_to_string(&file).unwrap(), "content");
            assert_eq!(fs::read_to_string(folder.join("inside")).unwrap(), "in the folder");
            purge_all([trash(&file)]).unwrap();
            assert!(!file.exists());
        }
    }

    /// It cannot be told there whether it is still the same file.
    #[test]
    #[serial]
    fn an_item_whose_filesystem_notes_no_time_is_refused_and_stays() {
        let disk = Disk::new("ExFAT");
        let file = disk.root.join("file");
        fs::write(&file, "content").unwrap();
        let item = trash(&file);
        for result in [restore_all([item.clone()]), purge_all([&item]), metadata(&item).map(|_| ())] {
            match result {
                Err(Error::Unknown { description }) => assert!(description.contains("does not tell"), "{description}"),
                other => panic!("expected an error, got {other:?}"),
            }
        }
        assert!(!file.exists());
        assert_eq!(fs::read_to_string(&item.id).unwrap(), "content");
    }

    #[test]
    #[serial]
    fn a_restore_to_another_volume_is_an_error_and_moves_nothing() {
        let (place, disk) = (Place::new(), Disk::new("APFS"));
        let folder = place.folder("folder");
        let item = trash(&write(&place, "folder/file", "content"));
        fs::remove_dir(&folder).unwrap();
        symlink(&disk.root, &folder).unwrap();
        assert_refused(restore_all([item.clone()]));
        assert!(!disk.root.join("file").exists());
        assert_eq!(fs::read_to_string(&item.id).unwrap(), "content");
    }
}
