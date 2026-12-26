//! Files in bind-mounted folders go into the home trash when that is on the same filesystem, and
//! come back from there. With real mounts of real filesystems, so only for root, and only in a
//! mount namespace of its own, where nobody else sees them:
//!
//!   cargo build --example trash
//!   cargo test --test bind_mounts --no-run
//!   CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER="sudo unshare --mount" \
//!     cargo test --test bind_mounts -- --ignored
//!
//! It needs the programs for ext4 and btrfs.

#![cfg(all(target_os = "linux", feature = "freedesktop"))]

use serial_test::serial;
use std::{
    ffi::OsStr,
    fs,
    io::ErrorKind,
    os::unix::{ffi::OsStrExt, fs::symlink, fs::MetadataExt},
    path::{Path, PathBuf},
    process::Command,
};
use trash2::{os_limited, Error, TrashItem, TrashItemSize};

const CONTENT: &[u8] = b"what is in it";

/// A disk mounted at `persist`, and folders of it mounted once more where they are used, as
/// impermanence does it on NixOS:
///
/// ```text
///   persist/home  at  my home
///   persist/docs  at  my home/docs
/// ```
struct Disk {
    dir: PathBuf,
    home: PathBuf,
    docs: PathBuf,
    _dir: tempfile::TempDir,
}

impl Disk {
    fn new(filesystem: &str) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().canonicalize().unwrap();
        let (home, docs) = (dir.join("my home"), dir.join("my home/docs"));
        let disk = Self { dir, home, docs, _dir: temp };
        disk.sh("chmod 755 . && mkdir persist 'my home' && truncate -s 300M disk");
        disk.sh(&format!("mkfs.{filesystem} -q disk && mount -o loop disk persist"));
        if filesystem == "btrfs" {
            // It is a subvolume there, and the top of the filesystem is seen nowhere.
            disk.sh("btrfs subvolume create persist/@persist && umount persist && \
                 mount -o loop,subvol=@persist disk persist");
        }
        disk.sh("mkdir -p persist/home/docs persist/docs && \
             mount --bind persist/home 'my home' && mount --bind persist/docs 'my home/docs'");
        std::env::set_var("XDG_DATA_HOME", disk.home.join("share"));
        disk
    }

    fn sh(&self, script: &str) {
        let output = Command::new("sh").args(["-euc", script]).current_dir(&self.dir).output().unwrap();
        assert!(output.status.success(), "{script}: {output:?}");
    }

    /// The example `trash`, for what another user is to do.
    fn bring_the_program(&self) {
        let test = std::env::current_exe().unwrap();
        let program = test.ancestors().map(|dir| dir.join("examples/trash")).find(|path| path.is_file());
        fs::copy(program.expect("cargo build --example trash"), self.dir.join("trash")).unwrap();
    }

    fn home_trash(&self) -> PathBuf {
        self.home.join("share/Trash")
    }

    fn file(&self, path: &str) -> PathBuf {
        let path = self.home.join(path);
        fs::write(&path, CONTENT).unwrap();
        path
    }

    /// What lies in any trash from this disk, by its original path.
    fn trashed(&self) -> Vec<TrashItem> {
        let mut items = os_limited::list().unwrap();
        items.retain(|item| item.original_path().starts_with(&self.dir));
        items.sort_by_key(TrashItem::original_path);
        items
    }

    /// Deletes a file, finds it in that trash and nowhere else, and gets it back.
    fn goes_there_and_back(&self, file: &Path, trash: &Path) {
        let inode = inode(file);
        let item = trash2::delete_with_info(file).unwrap();
        assert!(!file.exists());
        let in_trash = trash.join("files").join(file.file_name().unwrap());
        assert!(in_trash.exists(), "{in_trash:?} is missing, listed are {:?}", self.trashed());
        assert_eq!(self::inode(&in_trash), inode, "it was copied, not moved");

        let items = self.trashed();
        assert_eq!(items.len(), 1, "{items:?}");
        assert_eq!(items[0].original_path(), file);
        assert_eq!(item.as_ref(), Some(&items[0]));
        assert_eq!(item.unwrap().original_path(), file);
        os_limited::restore_all(items).unwrap();
        assert_eq!(self::inode(file), inode);
        assert_eq!(self.trashed(), []);
        assert!(is_empty(&trash.join("files")) && is_empty(&trash.join("info")));
    }
}

impl Drop for Disk {
    fn drop(&mut self) {
        // The deepest first. All of them, or the folder could not go.
        let table = fs::read("/proc/self/mounts").unwrap();
        let mut points: Vec<_> = table
            .split(|&byte| byte == b'\n')
            .filter_map(|line| line.split(|&byte| byte == b' ').nth(1))
            .map(|point| String::from_utf8_lossy(point).replace("\\040", " "))
            .filter(|point| Path::new(point).starts_with(&self.dir))
            .collect();
        points.reverse();
        for point in points {
            let status = Command::new("umount").arg(&point).status();
            assert!(status.is_ok_and(|status| status.success()) || std::thread::panicking(), "umount {point}");
        }
    }
}

fn inode(path: &Path) -> u64 {
    path.symlink_metadata().unwrap_or_else(|error| panic!("{path:?}: {error}")).ino()
}

fn is_empty(folder: &Path) -> bool {
    fs::read_dir(folder).unwrap().next().is_none()
}

fn into_the_home_trash_and_back(filesystem: &str) {
    let disk = Disk::new(filesystem);
    let (docs, trash) = (&disk.docs, disk.home_trash());

    // Why it is not enough to rename: it is one filesystem, and the kernel refuses all the same.
    let plain = disk.file("docs/plain");
    assert_eq!(plain.metadata().unwrap().dev(), disk.home.metadata().unwrap().dev());
    let refused = fs::rename(&plain, disk.home.join("plain")).unwrap_err();
    assert_eq!(refused.kind(), ErrorKind::CrossesDevices);

    let folder = docs.join("folder");
    fs::create_dir_all(folder.join("nested")).unwrap();
    disk.file("docs/folder/nested/file");
    let (link, broken_link) = (docs.join("link"), docs.join("broken link"));
    symlink("plain", &link).unwrap();
    symlink("missing", &broken_link).unwrap();
    let odd = docs.join(OsStr::from_bytes(b"100% \xff.txt"));
    fs::write(&odd, CONTENT).unwrap();
    let mut paths = [plain.clone(), folder.clone(), link, broken_link, odd.clone()];
    paths.sort();
    let inodes = paths.each_ref().map(|path| inode(path));

    trash2::delete_all(&paths).unwrap();
    assert!(is_empty(docs), "what was deleted is gone, and no trash was made there");
    assert!(!disk.dir.join("persist/.Trash-0").exists());
    for (path, inode) in paths.iter().zip(inodes) {
        let in_trash = trash.join("files").join(path.file_name().unwrap());
        assert_eq!(self::inode(&in_trash), inode, "{path:?} was copied, not moved");
    }
    // Other programs read this: in the home trash the path is absolute.
    let info = fs::read_to_string(trash.join("info/plain.trashinfo")).unwrap();
    let expected = format!("Path={}/my%20home/docs/plain", disk.dir.display());
    assert_eq!(info.lines().nth(1), Some(expected.as_str()));

    let items = disk.trashed();
    assert_eq!(items.iter().map(TrashItem::original_path).collect::<Vec<_>>(), paths);
    let size = |path: &Path| {
        let item = items.iter().find(|item| item.original_path() == path).unwrap();
        os_limited::metadata(item).unwrap().size
    };
    assert_eq!(size(&plain), TrashItemSize::Bytes(CONTENT.len() as u64));
    assert_eq!(size(&folder), TrashItemSize::Entries(1));

    os_limited::restore_all(items).unwrap();
    assert_eq!(paths.each_ref().map(|path| inode(path)), inodes);
    for file in [&plain, &folder.join("nested/file"), &odd] {
        assert_eq!(fs::read(file).unwrap(), CONTENT);
    }
    assert_eq!(fs::read_link(docs.join("link")).unwrap(), Path::new("plain"));
    assert_eq!(disk.trashed(), []);
    assert!(is_empty(&trash.join("files")) && is_empty(&trash.join("info")));

    // Two of one name lie there side by side.
    trash2::delete(&plain).unwrap();
    disk.file("docs/plain");
    trash2::delete(&plain).unwrap();
    let items = disk.trashed();
    assert_eq!(items.len(), 2);
    assert!(trash.join("files/plain").is_file() && trash.join("files/plain.2").is_file());

    // Something is in the way: nothing is overwritten, and all of it stays in the trash.
    fs::write(&plain, "new").unwrap();
    match os_limited::restore_all([items[0].clone()]) {
        Err(Error::RestoreCollision { path, remaining_items }) => {
            assert_eq!((path, remaining_items.len()), (plain.clone(), 1));
        }
        other => panic!("expected a collision, got {other:?}"),
    }
    assert_eq!(fs::read(&plain).unwrap(), b"new");
    assert_eq!(disk.trashed().len(), 2);

    os_limited::purge_all(items).unwrap();
    assert_eq!(disk.trashed(), []);
    assert!(is_empty(&trash.join("files")) && is_empty(&trash.join("info")));
}

#[test]
#[ignore = "mounts filesystems: needs root and a mount namespace"]
#[serial]
fn ext4_into_the_home_trash_and_back() {
    into_the_home_trash_and_back("ext4");
}

#[test]
#[ignore = "mounts filesystems: needs root and a mount namespace"]
#[serial]
fn btrfs_into_the_home_trash_and_back() {
    into_the_home_trash_and_back("btrfs");
}

/// The home folder and its trash can be mounted too, each for itself.
#[test]
#[ignore = "mounts filesystems: needs root and a mount namespace"]
#[serial]
fn a_home_trash_that_is_bind_mounted_itself() {
    let disk = Disk::new("ext4");
    disk.sh("mkdir -p persist/trash 'my home/share/Trash' && mount --bind persist/trash 'my home/share/Trash'");
    let file = disk.file("docs/file");
    disk.goes_there_and_back(&file, &disk.home_trash());
}

/// Without a mount that shows both, no rename can do it: the trash of the mount is used.
#[test]
#[ignore = "mounts filesystems: needs root and a mount namespace"]
#[serial]
fn without_a_common_mount_it_stays_on_its_own() {
    let disk = Disk::new("ext4");
    disk.sh("umount persist");
    let file = disk.file("docs/file");
    disk.goes_there_and_back(&file, &disk.docs.join(".Trash-0"));
    assert!(!disk.home_trash().exists(), "no home trash is made for a file that does not go there");
}

/// The same when it is there and cannot be written to.
#[test]
#[ignore = "mounts filesystems: needs root and a mount namespace"]
#[serial]
fn a_read_only_common_mount_is_not_used() {
    let disk = Disk::new("ext4");
    disk.sh("mount -o remount,bind,ro persist");
    let file = disk.file("docs/file");
    disk.goes_there_and_back(&file, &disk.docs.join(".Trash-0"));
}

/// A folder that is mounted read-only keeps its files, though they could be moved away through
/// the common mount.
#[test]
#[ignore = "mounts filesystems: needs root and a mount namespace"]
#[serial]
fn nothing_is_moved_out_of_a_read_only_mount() {
    let disk = Disk::new("ext4");
    let file = disk.file("docs/file");
    disk.sh("mount -o remount,bind,ro 'my home/docs'");
    match trash2::delete(&file) {
        Err(Error::FileSystem { source, .. }) => assert_eq!(source.kind(), ErrorKind::ReadOnlyFilesystem),
        other => panic!("expected a refusal, got {other:?}"),
    }
    assert_eq!(fs::read(&file).unwrap(), CONTENT);
    assert_eq!(disk.trashed(), []);
    assert!(!disk.docs.join(".Trash-0").exists() && !disk.home_trash().exists());
}

/// The same for a restore out of a trash that is mounted read-only: its record could not be
/// taken away, so the item stays there whole and listed.
#[test]
#[ignore = "mounts filesystems: needs root and a mount namespace"]
#[serial]
fn nothing_is_restored_out_of_a_read_only_mount() {
    let disk = Disk::new("ext4");
    let (file, folder) = (disk.file("docs/file"), disk.docs.join("folder"));
    fs::create_dir(&folder).unwrap();
    trash2::delete_all([&file, &folder]).unwrap();
    disk.sh("mount -o remount,bind,ro 'my home'");
    for item in disk.trashed() {
        match os_limited::restore_all([item]) {
            Err(Error::FileSystem { source, .. }) => assert_eq!(source.kind(), ErrorKind::ReadOnlyFilesystem),
            other => panic!("expected a refusal, got {other:?}"),
        }
    }
    assert!(is_empty(&disk.docs), "nothing may pass for the restored item");
    assert_eq!(disk.trashed().len(), 2);
    assert_eq!(fs::read(disk.home_trash().join("files/file")).unwrap(), CONTENT);
}

/// A common mount that something else lies over is not used either.
#[test]
#[ignore = "mounts filesystems: needs root and a mount namespace"]
#[serial]
fn a_hidden_common_mount_is_not_used() {
    let disk = Disk::new("ext4");
    disk.sh("mount -t tmpfs tmpfs persist && mkdir -p persist/home/share persist/docs");
    let file = disk.file("docs/file");
    disk.goes_there_and_back(&file, &disk.docs.join(".Trash-0"));
    disk.sh("test -z \"$(find persist -type f)\"");
}

#[test]
#[ignore = "mounts filesystems: needs root and a mount namespace"]
#[serial]
fn another_filesystem_keeps_its_own_trash() {
    let disk = Disk::new("ext4");
    disk.sh("mount -t tmpfs tmpfs 'my home/docs'");
    let file = disk.file("docs/file");
    disk.goes_there_and_back(&file, &disk.docs.join(".Trash-0"));
}

/// Another subvolume is another filesystem for `rename`, though the mounts look the same.
#[test]
#[ignore = "mounts filesystems: needs root and a mount namespace"]
#[serial]
fn another_btrfs_subvolume_keeps_its_own_trash() {
    let disk = Disk::new("btrfs");
    disk.sh("btrfs subvolume create persist/other && mount --bind persist/other 'my home/docs'");
    let file = disk.file("docs/file");
    disk.goes_there_and_back(&file, &disk.docs.join(".Trash-0"));
}

/// A mount point itself cannot be moved, and what is mounted there must not go either.
#[test]
#[ignore = "mounts filesystems: needs root and a mount namespace"]
#[serial]
fn a_mount_point_is_refused_and_what_holds_one_is_not_moved_away_from_it() {
    let disk = Disk::new("ext4");
    let settings = disk.file("settings");
    fs::write(disk.dir.join("persist/settings"), "kept").unwrap();
    disk.sh("mount --bind persist/settings 'my home/settings'");
    trash2::delete(&settings).unwrap_err();
    trash2::delete(&disk.docs).unwrap_err();
    assert_eq!(fs::read(&settings).unwrap(), b"kept");
    assert_eq!(fs::read(disk.dir.join("persist/settings")).unwrap(), b"kept");
    assert!(disk.docs.is_dir());
    assert_eq!(disk.trashed(), []);

    disk.sh("mkdir -p 'my home/docs/folder/mounted' && mount -t tmpfs tmpfs 'my home/docs/folder/mounted'");
    disk.file("docs/folder/mounted/file");
    disk.goes_there_and_back(&disk.docs.join("folder"), &disk.docs.join(".Trash-0"));
    assert_eq!(fs::read(disk.docs.join("folder/mounted/file")).unwrap(), CONTENT);
}

/// When the common mount has gone in the meantime, it comes back by copy.
#[test]
#[ignore = "mounts filesystems: needs root and a mount namespace"]
#[serial]
fn a_restore_does_not_need_the_common_mount() {
    let disk = Disk::new("ext4");
    let (file, folder) = (disk.file("docs/file"), disk.docs.join("folder"));
    fs::create_dir(&folder).unwrap();
    trash2::delete_all([&file, &folder]).unwrap();
    assert!(is_empty(&disk.docs));

    disk.sh("umount persist");
    os_limited::restore_all(disk.trashed()).unwrap();
    assert_eq!(fs::read(&file).unwrap(), CONTENT);
    assert!(folder.is_dir());
    assert_eq!(fs::read_dir(&disk.docs).unwrap().count(), 2, "nothing else is left there");
    assert_eq!(disk.trashed(), []);
}

/// The folder may be gone when its file is restored; it is made again.
#[test]
#[ignore = "mounts filesystems: needs root and a mount namespace"]
#[serial]
fn a_restore_makes_the_folder_again() {
    let disk = Disk::new("btrfs");
    fs::create_dir_all(disk.docs.join("a/b")).unwrap();
    let file = disk.file("docs/a/b/file");
    trash2::delete(&file).unwrap();
    fs::remove_dir_all(disk.docs.join("a")).unwrap();
    os_limited::restore_all(disk.trashed()).unwrap();
    assert_eq!(fs::read(&file).unwrap(), CONTENT);
}

/// What is mounted below a folder is not that folder's: a copy into the home trash would take it
/// along, and removing the folder would empty it.
#[test]
#[ignore = "mounts filesystems: needs root and a mount namespace"]
#[serial]
fn a_folder_that_holds_a_mount_is_not_copied_away() {
    let disk = Disk::new("ext4");
    disk.bring_the_program();
    disk.sh("umount persist && mkdir -p 'my home/docs/folder/mounted' 'my home/share' && \
         mount -t tmpfs tmpfs 'my home/docs/folder/mounted'");
    disk.file("docs/folder/mounted/file");
    disk.sh("chown -R nobody 'my home/docs/folder' 'my home/share'");
    disk.sh(
        "! runuser -u nobody -- env XDG_DATA_HOME=\"$PWD/my home/share\" ./trash delete 'my home/docs/folder/' && \
         test -f 'my home/docs/folder/mounted/file' && test -z \"$(ls -A 'my home/share/Trash/files')\"",
    );
}

/// A protected folder is seen through a bind mount, and what holds it on the disk is to go: by
/// their paths the one is not in the other.
#[test]
#[ignore = "mounts filesystems: needs root and a mount namespace"]
#[serial]
fn a_bind_mount_does_not_lead_around_what_is_protected() {
    let disk = Disk::new("ext4");
    disk.sh("mkdir -p persist/all/kept 'my home/kept' && mount --bind persist/all/kept 'my home/kept'");
    disk.sh("echo content > 'my home/kept/file' && mkdir persist/beside");
    for protected in ["my home/kept", "my home/kept/file"] {
        let trash = trash2::TrashContext::new().protect_paths([disk.dir.join(protected)]).unwrap();
        for path in ["persist/all/kept", "persist/all"] {
            match trash.delete(disk.dir.join(path)) {
                Err(trash2::GuardedError::Protected { protected: because, .. }) => {
                    assert_eq!(because, disk.dir.join(protected));
                }
                other => panic!("{path} was not refused: {other:?}"),
            }
        }
        disk.sh("test -f persist/all/kept/file");
    }
    let trash = trash2::TrashContext::new().protect_paths([disk.dir.join("my home/kept")]).unwrap();
    trash.delete(disk.dir.join("persist/beside")).unwrap();
}

/// A user who may not go through the common mount has the trash of the mount, as before; one who
/// may has the home trash, without any right to list the folders on the way.
#[test]
#[ignore = "mounts filesystems: needs root and a mount namespace"]
#[serial]
fn a_user_needs_to_reach_the_common_mount() {
    let disk = Disk::new("ext4");
    disk.bring_the_program();
    let delete = |name: &str| {
        disk.sh(&format!(
            "chown -R nobody 'my home' && \
             runuser -u nobody -- env XDG_DATA_HOME=\"$PWD/my home/share\" ./trash delete 'my home/docs/{name}'"
        ));
    };

    disk.file("docs/first");
    disk.sh("chmod 700 persist");
    delete("first");
    assert_eq!(fs::read(disk.docs.join(".Trash-65534/files/first")).unwrap(), CONTENT);

    disk.file("docs/second");
    disk.sh("chmod 711 persist");
    delete("second");
    assert_eq!(fs::read(disk.home_trash().join("files/second")).unwrap(), CONTENT);
}

/// A home on ext4, and a folder in it that is a filesystem of its own.
fn with_another_filesystem() -> Disk {
    let disk = Disk::new("ext4");
    disk.sh("mount -t tmpfs tmpfs 'my home/docs'");
    disk
}

const HOME_ONLY: trash2::TrashContext = trash2::TrashContext::new().home_trash_only(true);

#[test]
#[ignore = "mounts filesystems: needs root and a mount namespace"]
#[serial]
fn what_is_to_go_into_the_home_trash_goes_there_from_another_filesystem_and_back() {
    let disk = with_another_filesystem();
    let (docs, trash) = (&disk.docs, disk.home_trash());
    let file = disk.file("docs/file");
    let folder = docs.join("folder");
    fs::create_dir_all(folder.join("nested")).unwrap();
    disk.file("docs/folder/nested/file");
    disk.sh("cd 'my home/docs' && chmod 640 file && chmod 750 folder/nested && ln -s nowhere link && \
         ln -s nested/file folder/link && touch -d 2001-09-09T01:46:40Z file folder/nested folder");
    let mut paths = [file.clone(), folder.clone(), docs.join("link")];
    paths.sort();
    let modes = || [&file, &folder.join("nested")].map(|path| path.metadata().unwrap().mode() & 0o777);
    let times = || [&file, &folder.join("nested"), &folder].map(|path| path.metadata().unwrap().mtime());
    assert_eq!((modes(), times()), ([0o640, 0o750], [1_000_000_000; 3]));

    let mut items: Vec<_> =
        HOME_ONLY.delete_all_with_info(&paths).unwrap().into_iter().map(|item| item.unwrap().unwrap()).collect();
    assert!(is_empty(docs), "what was deleted is gone, and no trash was made there");
    items.sort_by_key(TrashItem::original_path);
    assert_eq!(items, disk.trashed());
    assert_eq!(items.iter().map(TrashItem::original_path).collect::<Vec<_>>(), paths);
    assert!(items.iter().all(|item| Path::new(&item.id).starts_with(&trash)));
    let size = |index: usize| os_limited::metadata(&items[index]).unwrap().size;
    assert_eq!((size(0), size(1)), (TrashItemSize::Bytes(CONTENT.len() as u64), TrashItemSize::Entries(2)));

    os_limited::restore_all(items).unwrap();
    assert_eq!((modes(), times()), ([0o640, 0o750], [1_000_000_000; 3]));
    assert_eq!(fs::read(&file).unwrap(), CONTENT);
    assert_eq!(fs::read(folder.join("nested/file")).unwrap(), CONTENT);
    assert_eq!(fs::read_link(docs.join("link")).unwrap(), Path::new("nowhere"));
    assert_eq!(fs::read_link(folder.join("link")).unwrap(), Path::new("nested/file"));
    assert_eq!(fs::read_dir(docs).unwrap().count(), 3, "nothing else is left there");
    assert_eq!(disk.trashed(), []);
    assert!(is_empty(&trash.join("files")) && is_empty(&trash.join("info")));

    HOME_ONLY.delete(&file).unwrap();
    os_limited::purge_all(disk.trashed()).unwrap();
    assert!(is_empty(&trash.join("files")) && is_empty(&trash.join("info")) && !file.exists());
}

/// What a rename can bring there is not copied.
#[test]
#[ignore = "mounts filesystems: needs root and a mount namespace"]
#[serial]
fn what_is_to_go_into_the_home_trash_is_renamed_where_that_can_be() {
    let disk = Disk::new("ext4");
    for path in ["file", "docs/file"] {
        let file = disk.file(path);
        let inode = inode(&file);
        HOME_ONLY.delete(&file).unwrap();
        let in_trash = disk.home_trash().join("files/file");
        assert_eq!(self::inode(&in_trash), inode, "{path} was copied");
        os_limited::purge_all(disk.trashed()).unwrap();
    }
}

/// It stays where it is, and does not go into the trash of its own filesystem instead.
#[test]
#[ignore = "mounts filesystems: needs root and a mount namespace"]
#[serial]
fn what_the_home_trash_cannot_take_stays() {
    for (prepare, expected) in [
        ("mount -t tmpfs -o size=64k tmpfs 'my home/share'", ErrorKind::StorageFull),
        ("mount -t tmpfs -o ro tmpfs 'my home/share'", ErrorKind::ReadOnlyFilesystem),
        ("mount -o remount,ro 'my home/docs'", ErrorKind::ReadOnlyFilesystem),
    ] {
        let disk = with_another_filesystem();
        let folder = disk.docs.join("folder");
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("large"), vec![7; 1 << 20]).unwrap();
        disk.file("docs/folder/small");
        disk.sh(&format!("mkdir -p 'my home/share' && {prepare}"));

        match HOME_ONLY.delete(&folder) {
            Err(Error::FileSystem { source, .. }) => assert_eq!(source.kind(), expected, "{prepare}: {source}"),
            other => panic!("{prepare}: expected an error, got {other:?}"),
        }
        assert_eq!(fs::read(folder.join("large")).unwrap(), vec![7; 1 << 20]);
        assert_eq!(fs::read(folder.join("small")).unwrap(), CONTENT);
        assert_eq!(fs::read_dir(&disk.docs).unwrap().count(), 1, "{prepare}: something was made there");
        assert_eq!(disk.trashed(), []);
        if disk.home_trash().exists() {
            assert!(is_empty(&disk.home_trash().join("files")) && is_empty(&disk.home_trash().join("info")));
        }
    }
}
