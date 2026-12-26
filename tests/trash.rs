use std::fs::File;
#[cfg(windows)]
use std::path::{Path, PathBuf};

use log::trace;

use serial_test::serial;
use trash2::{delete, delete_all};

#[allow(dead_code, clippy::new_without_default)]
mod place;
use place::{get_unique_name, init_logging, Place};

#[test]
#[serial]
fn test_delete_file() {
    init_logging();
    trace!("Started test_delete_file");

    let place = Place::new();
    let path = place.file(get_unique_name());

    delete(&path).unwrap();
    assert!(File::open(&path).is_err());
    trace!("Finished test_delete_file");
}

#[test]
#[serial]
fn test_delete_folder() {
    init_logging();
    trace!("Started test_delete_folder");

    let place = Place::new();
    let path = place.folder(get_unique_name());
    File::create_new(path.join("file_in_folder")).unwrap();

    assert!(path.exists());
    delete(&path).unwrap();
    assert!(!path.exists());

    trace!("Finished test_delete_folder");
}

#[test]
fn test_delete_all() {
    init_logging();
    trace!("Started test_delete_all");
    let count: usize = 3;

    let place = Place::new();
    let paths: Vec<_> = (0..count).map(|i| place.file(format!("test_file_to_delete_{i}"))).collect();

    delete_all(&paths).unwrap();
    for path in paths.iter() {
        assert!(File::open(path).is_err());
    }
    trace!("Finished test_delete_all");
}

#[cfg(unix)]
mod unix {
    use log::trace;
    use std::{
        fs::{create_dir, File},
        os::unix::fs::symlink,
    };

    use super::{get_unique_name, init_logging, Place};
    use crate::delete;
    // use crate::init_logging;

    #[test]
    #[cfg_attr(target_os = "macos", ignore = "permission denied in more recent macOS versions")]
    #[cfg_attr(
        all(feature = "portal", not(feature = "freedesktop")),
        ignore = "the portal does not take symbolic links"
    )]
    fn test_delete_symlink() {
        init_logging();
        trace!("Started test_delete_symlink");
        let place = Place::new();
        let target_path = place.file(get_unique_name());

        let link_path = place.join("test_link_to_delete");
        symlink(&target_path, &link_path).unwrap();
        place.note(&link_path);

        delete(&link_path).unwrap();
        assert!(!link_path.is_symlink());
        assert!(File::open(&target_path).is_ok());
        trace!("Finished test_delete_symlink");
    }

    #[test]
    #[cfg_attr(target_os = "macos", ignore = "permission denied in more recent macOS versions")]
    #[cfg_attr(
        all(feature = "portal", not(feature = "freedesktop")),
        ignore = "the portal does not take symbolic links"
    )]
    fn test_delete_symlink_in_folder() {
        init_logging();
        trace!("Started test_delete_symlink_in_folder");
        let place = Place::new();
        let target_path = place.file("test_link_target_for_delete_from_folder");

        let folder = place.join("test_parent_folder_for_link_to_delete");
        create_dir(&folder).unwrap();
        let link_path = folder.join("test_link_to_delete_from_folder");
        symlink(&target_path, &link_path).unwrap();
        place.note(&link_path);

        delete(&link_path).unwrap();
        assert!(!link_path.is_symlink());
        assert!(File::open(&target_path).is_ok());
        trace!("Finished test_delete_symlink_in_folder");
    }
}

#[test]
#[serial]
fn create_remove_single_file() {
    // Let's create and remove a single file, named from the current folder
    let place = Place::new();
    let name = get_unique_name();
    let path = place.file(&name);
    trash2::delete(place.relative(&name)).unwrap();
    assert!(File::open(path).is_err());
}

/// The answer of `delete_with_info` is the item itself: told apart from another of the same path,
/// equal to the one `list` gives, and good for a restore.
#[cfg(any(
    windows,
    all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"), feature = "freedesktop")
))]
mod with_info {
    use super::{get_unique_name, init_logging, Place};
    use serial_test::serial;
    use std::fs;
    use trash2::{
        delete_all_with_info, delete_with_info,
        os_limited::{metadata, purge_all, restore_all},
        TrashItemSize,
    };

    #[test]
    #[serial]
    fn the_item_is_the_one_of_the_list_and_can_be_restored() {
        init_logging();
        let place = Place::new();
        let (file, folder) = (place.join("a file.txt"), place.folder("folder"));
        fs::write(&file, "content").unwrap();
        fs::write(folder.join("inside"), "in the folder").unwrap();

        for path in [&file, &folder] {
            let item = delete_with_info(path).unwrap().expect("the system names it");
            assert!(!path.exists());
            let listed = place.trashed();
            assert_eq!(listed.len(), 1);
            assert_eq!(item, listed[0], "they are the same by their id");
            assert_eq!((&item.name, &item.original_parent), (&listed[0].name, &listed[0].original_parent));
            assert_eq!(item.time_deleted, listed[0].time_deleted, "it is the time of the trash, not of our clock");
            assert_eq!(item.original_path(), *path);
            let size = if path == &file { TrashItemSize::Bytes(7) } else { TrashItemSize::Entries(1) };
            assert_eq!(metadata(&item).unwrap().size, size);

            restore_all([item]).unwrap();
            assert!(place.trashed().is_empty());
        }
        assert_eq!(fs::read_to_string(&file).unwrap(), "content");
        assert_eq!(fs::read_to_string(folder.join("inside")).unwrap(), "in the folder");
    }

    #[test]
    #[serial]
    fn two_from_one_place_are_told_apart() {
        init_logging();
        let place = Place::new();
        let path = place.join(get_unique_name());
        let [first, second, third] = ["first", "second", "third"].map(|content| {
            fs::write(&path, content).unwrap();
            delete_with_info(&path).unwrap().expect("the system names it")
        });
        assert!(first != second && second != third);
        assert_eq!(place.trashed().len(), 3);

        restore_all([first]).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "first");
        fs::remove_file(&path).unwrap();
        purge_all([third]).unwrap();
        restore_all([second]).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "second");
        assert!(place.trashed().is_empty());
    }

    #[test]
    #[serial]
    fn each_path_has_its_own_answer() {
        init_logging();
        let place = Place::new();
        let (first, missing, last) = (place.file("first"), place.join("missing"), place.file("last"));

        let answers = delete_all_with_info([&first, &missing, &last]).unwrap();
        assert_eq!(answers.len(), 3);
        assert_eq!(answers[0].as_ref().unwrap().as_ref().unwrap().original_path(), first);
        answers[1].as_ref().unwrap_err();
        assert_eq!(answers[2].as_ref().unwrap().as_ref().unwrap().original_path(), last);
        assert!(!first.exists() && !last.exists());

        // A path that could mean another file keeps all of them where they are.
        let (file, folder) = (place.file("file"), place.folder("folder"));
        delete_all_with_info([file.clone(), folder.join("..")]).unwrap_err();
        assert!(file.exists() && folder.exists());

        assert!(delete_all_with_info::<_, &str>([]).unwrap().is_empty());
    }
}

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[test]
#[serial]
fn create_remove_single_file_invalid_utf8() {
    use std::ffi::OsStr;
    let name = unsafe { OsStr::from_encoded_bytes_unchecked(&[168]) };
    let place = Place::new();
    trash2::delete(place.file(name)).unwrap();
}

#[test]
fn recursive_file_deletion() {
    let place = Place::new();
    let parent_dir = place.folder(get_unique_name());
    let dir1 = parent_dir.join("dir1");
    let dir2 = parent_dir.join("dir2");
    std::fs::create_dir_all(&dir1).unwrap();
    std::fs::create_dir_all(&dir2).unwrap();
    File::create_new(dir1.join("same-name")).unwrap();
    File::create_new(dir2.join("same-name")).unwrap();

    trash2::delete(&parent_dir).unwrap();
    assert!(!parent_dir.exists());
}

#[test]
fn recursive_file_with_content_deletion() {
    let place = Place::new();
    let parent_dir = place.folder(get_unique_name());
    let dir1 = parent_dir.join("dir1");
    let dir2 = parent_dir.join("dir2");
    std::fs::create_dir_all(&dir1).unwrap();
    std::fs::create_dir_all(&dir2).unwrap();
    File::create_new(dir1.join("same-name")).unwrap();
    std::fs::write(dir2.join("same-name"), b"some content").unwrap();

    trash2::delete(&parent_dir).unwrap();
    assert!(!parent_dir.exists());
}

/// An administrator's program can hold the right to pass over every access list. It counts only
/// while it is switched on, which Git Bash does for all that it starts.
#[cfg(windows)]
fn switch_off_the_right_to_pass_over_access_lists() {
    use windows::Win32::{
        Foundation::{CloseHandle, HANDLE, LUID},
        Security::{
            AdjustTokenPrivileges, LookupPrivilegeValueW, LUID_AND_ATTRIBUTES, SE_BACKUP_NAME, SE_RESTORE_NAME,
            TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES, TOKEN_PRIVILEGES_ATTRIBUTES,
        },
        System::Threading::{GetCurrentProcess, OpenProcessToken},
    };

    let mut token = HANDLE::default();
    unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES, &mut token) }.unwrap();
    for name in [SE_BACKUP_NAME, SE_RESTORE_NAME] {
        let mut luid = LUID::default();
        unsafe { LookupPrivilegeValueW(None, name, &mut luid) }.unwrap();
        let off = LUID_AND_ATTRIBUTES { Luid: luid, Attributes: TOKEN_PRIVILEGES_ATTRIBUTES(0) };
        let privileges = TOKEN_PRIVILEGES { PrivilegeCount: 1, Privileges: [off] };
        unsafe { AdjustTokenPrivileges(token, false, Some(&privileges), 0, None, None) }.unwrap();
    }
    unsafe { CloseHandle(token) }.unwrap();
}

/// A file the shell refuses to recycle comes back as `Error::Os` carrying the
/// reason the shell gave for that item, and naming it — not as a bare "Some
/// operations were aborted" (issue #96). No elevation needed: everyone,
/// owner included, is denied deleting the file and anything in its folder,
/// and the owner may still change the access list back.
#[cfg(windows)]
#[test]
#[serial]
fn delete_reports_why_an_item_was_refused() {
    use windows::{
        core::HRESULT,
        Win32::{Foundation::E_ACCESSDENIED, UI::Shell::COPYENGINE_E_ACCESS_DENIED_SRC},
    };

    init_logging();
    let place = Place::new();
    let dir = place.folder(get_unique_name());
    let file = dir.join("locked.txt");
    File::create_new(&file).unwrap();

    let icacls = |path: &Path, args: &[&str]| {
        let output = std::process::Command::new("icacls").arg(path).args(args).output().unwrap();
        assert!(output.status.success(), "icacls {path:?} {args:?}: {output:?}");
    };
    const EVERYONE: &str = "*S-1-1-0";
    icacls(&file, &["/deny", &format!("{EVERYONE}:(DE)")]);
    icacls(&dir, &["/deny", &format!("{EVERYONE}:(DC)")]);

    switch_off_the_right_to_pass_over_access_lists();
    let result = delete(&file);

    let kept = file.exists();
    if kept {
        icacls(&file, &["/remove:d", EVERYONE]);
    }
    icacls(&dir, &["/remove:d", EVERYONE]);
    assert!(kept, "the file is gone: {result:?}, in the trash: {:?}", place.trashed());

    match result {
        Err(trash2::Error::Os { code, description }) => {
            assert!(
                [COPYENGINE_E_ACCESS_DENIED_SRC, E_ACCESSDENIED].contains(&HRESULT(code)),
                "unexpected code {:#010x}: {description}",
                code as u32
            );
            assert!(description.contains("locked.txt"), "the item is not named: {description}");
            if HRESULT(code) == COPYENGINE_E_ACCESS_DENIED_SRC {
                assert!(description.contains("access denied"), "the reason is missing: {description}");
            } else {
                let message = windows::core::Error::from(HRESULT(code)).message();
                assert!(description.contains(&message), "the system reason is missing: {description}");
            }
        }
        other => panic!("expected Error::Os, got {other:?}"),
    }
}

/// The time is what Explorer shows for the item, to the last digit. The record of the bin beside
/// the item is finer, and says the same second.
#[cfg(windows)]
#[test]
#[serial]
fn deletion_filetime_is_what_windows_says() {
    use trash2::os_limited::{deletion_filetime, purge_all};

    const UNIX_EPOCH_AS_FILETIME: u64 = 116_444_736_000_000_000;
    const SECOND: u64 = 10_000_000;

    init_logging();
    let place = Place::new();
    let now = || {
        let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap();
        UNIX_EPOCH_AS_FILETIME + since.as_nanos() as u64 / 100
    };
    let before = now();
    let item = trash2::delete_with_info(place.file("file.txt")).unwrap().unwrap();
    let time = deletion_filetime(&item).unwrap();
    assert!((before - SECOND..=now()).contains(&time), "{time} is not between {before} and now");
    assert_eq!(((time - UNIX_EPOCH_AS_FILETIME) / SECOND) as i64, item.time_deleted);

    let in_bin = Path::new(&item.id);
    let record = in_bin.file_name().unwrap().to_str().unwrap().replacen("$R", "$I", 1);
    let record = std::fs::read(in_bin.with_file_name(record)).unwrap();
    assert_eq!(time / SECOND, u64::from_le_bytes(record[16..24].try_into().unwrap()) / SECOND);

    let output = std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", r#"
            $item = (New-Object -ComObject Shell.Application).NameSpace(10).Items() | Where-Object Path -eq $env:TRASH_TEST_ITEM
            $item.ExtendedProperty('System.Recycle.DateDeleted').ToFileTimeUtc()
        "#])
        .env("TRASH_TEST_ITEM", &item.id)
        .output()
        .unwrap();
    let shown: u64 = String::from_utf8_lossy(&output.stdout).trim().parse().unwrap_or_else(|_| panic!("{output:?}"));
    assert_eq!(shown, time);

    purge_all([&item]).unwrap();
    deletion_filetime(&item).unwrap_err();
}

/// The bin notes of each item where it was. That goes with the item, and not before.
#[cfg(windows)]
#[test]
#[serial]
fn purge_takes_the_record_of_the_bin_along() {
    use std::os::windows::fs::OpenOptionsExt;
    use trash2::os_limited::purge_all;

    init_logging();
    let place = Place::new();
    let read_only = place.file("read-only");
    let mut permissions = read_only.metadata().unwrap().permissions();
    permissions.set_readonly(true);
    std::fs::set_permissions(&read_only, permissions).unwrap();
    let folder = place.folder("folder");
    File::create_new(folder.join("inside")).unwrap();
    let paths = [place.file("file.txt"), read_only, folder, place.file("in use")];
    let items = paths.map(|path| trash2::delete_with_info(path).unwrap().unwrap());
    let records = items.each_ref().map(|item| {
        let payload = Path::new(&item.id);
        payload.with_file_name(payload.file_name().unwrap().to_str().unwrap().replacen("$R", "$I", 1))
    });
    let are_there = || records.each_ref().map(|record| record.exists());
    assert_eq!(are_there(), [true; 4]);

    let in_use = File::options().read(true).share_mode(0).open(&items[3].id).unwrap();
    purge_all(&items).unwrap_err();
    drop(in_use);
    assert_eq!(are_there(), [false, false, false, true]);
    assert_eq!(place.trashed(), items[3..]);

    purge_all(&items[3..]).unwrap();
    assert_eq!(are_there(), [false; 4]);
}

/// The default quota and percentage-based policies are bounded by the volume
/// size. Also account for an explicit per-volume MaxCapacity (in MiB).
#[cfg(windows)]
fn recycle_bin_quota_upper_bound(path: &Path) -> Option<u64> {
    let output = std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", r#"
            $ErrorActionPreference = 'Stop'
            $volume = Get-Volume -FilePath $env:TRASH_TEST_FIXTURE
            if ($volume.DriveType -ne 'Fixed' -or $volume.Size -le 0) { exit 1 }
            if ($volume.Path -notmatch '^\\\\\?\\Volume(\{[0-9a-f-]{36}\})\\$') { exit 1 }
            $key = "HKEY_CURRENT_USER\Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket\Volume\$($Matches[1])"
            $maxMiB = [Microsoft.Win32.Registry]::GetValue($key, 'MaxCapacity', 0)
            if ($null -ne $maxMiB -and $maxMiB -isnot [int]) { exit 1 }
            [Math]::Max([uint64]$volume.Size, [uint64]$maxMiB * 1MB)
        "#])
        .env("TRASH_TEST_FIXTURE", path.canonicalize().ok()?)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    std::str::from_utf8(&output.stdout).ok()?.trim().parse().ok()
}

/// A file larger than the Recycle Bin may hold is left where it is, the items
/// around it are recycled, and `delete_all` names the file and the reason.
/// The shell used to ask whether to delete such a file permanently instead,
/// in a modal dialog that `FOF_NO_UI` does not suppress, so the call blocked
/// until someone answered it — forever where nobody can see the dialog, as
/// in CI. The file is sparse: 1 TiB long, next to nothing on disk.
#[cfg(windows)]
#[test]
#[serial]
fn delete_all_keeps_an_item_too_large_for_the_recycle_bin() {
    use std::{sync::mpsc, time::Duration};
    use windows::{core::HRESULT, Win32::UI::Shell::COPYENGINE_E_RECYCLE_SIZE_TOO_BIG};

    const FIXTURE_SIZE: u64 = 1 << 40;

    init_logging();
    let dir = Place::new();
    let before = dir.path().join(get_unique_name());
    let too_large = dir.path().join("too-large.bin");
    let after = dir.path().join(get_unique_name());
    File::create_new(&too_large).unwrap();
    let Some(quota_bound) = recycle_bin_quota_upper_bound(&too_large) else {
        eprintln!("skipped: could not determine a Recycle Bin quota bound for {too_large:?}");
        return;
    };
    if FIXTURE_SIZE <= quota_bound {
        eprintln!("skipped: the fixture may fit within the Recycle Bin quota ({quota_bound} byte upper bound)");
        return;
    }
    let output = std::process::Command::new("fsutil").args(["sparse", "setflag"]).arg(&too_large).output().unwrap();
    if !output.status.success() {
        eprintln!("skipped: could not mark {too_large:?} sparse: {output:?}");
        return;
    }
    File::options().write(true).open(&too_large).unwrap().set_len(FIXTURE_SIZE).unwrap();
    File::create_new(&before).unwrap();
    File::create_new(&after).unwrap();

    // Should the dialog come back, fail rather than wait for an answer.
    let (sender, receiver) = mpsc::channel();
    let paths = [before.clone(), too_large.clone(), after.clone()];
    std::thread::spawn(move || sender.send(delete_all(&paths)).ok());
    let result =
        receiver.recv_timeout(Duration::from_secs(60)).expect("`delete_all` did not return: a dialog is open?");

    assert!(too_large.exists(), "the file was deleted: {result:?}");
    let recycled_items = trash2::os_limited::list().expect("could not list the Recycle Bin");
    let original_parent = dir.path().canonicalize().unwrap();
    for path in [&before, &after] {
        assert!(!path.try_exists().unwrap(), "{path:?} is still at its original path");
        let name = path.file_name().unwrap();
        assert!(
            recycled_items.iter().any(|item| {
                item.name == name && item.original_parent.canonicalize().is_ok_and(|parent| parent == original_parent)
            }),
            "{path:?} is missing from the Recycle Bin"
        );
    }
    match result {
        Err(trash2::Error::Os { code, description }) => {
            assert_eq!(HRESULT(code), COPYENGINE_E_RECYCLE_SIZE_TOO_BIG, "unexpected code: {description}");
            assert!(description.contains("too-large.bin"), "the item is not named: {description}");
            assert!(description.contains("too large for the Recycle Bin"), "the reason is missing: {description}");
        }
        other => panic!("expected Error::Os, got {other:?}"),
    }
}

/// A file on a network share is left where it is, and `delete` says why: a
/// share has no Recycle Bin, and the shell used to delete such a file
/// permanently, without asking. The share is the administrative share of the
/// drive the tests run on, `\\localhost\C$`; only an elevated process can
/// reach it, so elsewhere there is nothing to check.
#[cfg(windows)]
#[test]
#[serial]
fn delete_keeps_an_item_on_a_network_share() {
    use windows::{core::HRESULT, Win32::UI::Shell::COPYENGINE_E_RECYCLE_BIN_NOT_FOUND};

    init_logging();
    let place = Place::new();
    let name = get_unique_name();
    let local = place.file(&name);
    let (drive, rest) = local.to_str().unwrap().split_once(":\\").expect("the tests run on a drive");
    let shared = PathBuf::from(format!(r"\\localhost\{drive}$\{rest}"));
    if !shared.exists() {
        eprintln!("skipped: {shared:?} cannot be reached; administrative shares need an elevated process");
        return;
    }

    let result = delete(&shared);

    assert!(local.exists(), "the file was deleted: {result:?}");
    match result {
        Err(trash2::Error::Os { code, description }) => {
            assert_eq!(HRESULT(code), COPYENGINE_E_RECYCLE_BIN_NOT_FOUND, "unexpected code: {description}");
            assert!(description.contains(&name), "the item is not named: {description}");
            assert!(description.contains("Recycle Bin"), "the reason is missing: {description}");
        }
        other => panic!("expected Error::Os, got {other:?}"),
    }
}
