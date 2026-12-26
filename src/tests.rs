#[allow(dead_code, clippy::new_without_default)]
#[path = "../tests/place/mod.rs"]
mod place;

pub use place::{get_unique_name, init_logging, Place};

#[test]
fn delete_all_rejects_terminal_parent_component_before_moving_anything() {
    let dir = tempfile::tempdir().unwrap();
    let first = dir.path().join("first");
    std::fs::File::create_new(&first).unwrap();
    let child = dir.path().join("child");
    std::fs::create_dir(&child).unwrap();
    let ambiguous = child.join("..");

    assert!(matches!(
        crate::delete_all([&first, &ambiguous]),
        Err(crate::Error::CanonicalizePath { original }) if original == ambiguous
    ));
    assert!(first.is_file());
    assert!(child.is_dir());
}

#[cfg(any(
    target_os = "windows",
    all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"), feature = "freedesktop")
))]
mod os_limited {
    use super::{get_unique_name, init_logging, Place};
    use serial_test::serial;
    use std::collections::{hash_map::Entry, HashMap};
    use std::ffi::OsString;
    use std::path::PathBuf;

    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    use std::{ffi::OsStr, os::unix::ffi::OsStringExt};

    /// What a test deleted leaves the trash with its place, also when the test fails, and
    /// something of the same name from elsewhere stays there.
    #[test]
    #[serial]
    fn a_place_takes_its_own_out_of_the_trash_and_nothing_else() {
        init_logging();
        let other = Place::new();
        let name = get_unique_name();
        trash2::delete(other.file(&name)).unwrap();

        let deleted = std::thread::scope(|scope| {
            let failing = scope.spawn(|| {
                let place = Place::new();
                let path = place.file(&name);
                trash2::delete(&path).unwrap();
                assert_eq!(place.trashed().len(), 1);
                std::panic::resume_unwind(Box::new(path));
            });
            *failing.join().unwrap_err().downcast::<PathBuf>().unwrap()
        });

        let left = trash2::os_limited::list().unwrap();
        assert!(!left.iter().any(|item| item.original_path() == deleted), "{deleted:?} is still in the trash");
        assert!(!deleted.parent().unwrap().exists());
        assert_eq!(other.trashed().len(), 1);
    }

    #[test]
    #[serial]
    fn list() {
        const MAX_SECONDS_DIFFERENCE: i64 = 10;
        init_logging();
        let place = Place::new();

        let actual_unix_deletion_time = jiff::Timestamp::now().as_second();
        let file_name_prefix = get_unique_name();
        let batches: usize = 2;
        let files_per_batch: usize = 3;
        let names: Vec<OsString> = (0..files_per_batch).map(|i| format!("{}#{}", file_name_prefix, i).into()).collect();
        for _ in 0..batches {
            let paths: Vec<_> = names.iter().map(|name| place.file(name)).collect();
            trash2::delete_all(&paths).unwrap();
        }
        let items: HashMap<_, Vec<_>> = place.trashed().into_iter().fold(HashMap::new(), |mut map, x| {
            match map.entry(x.name.clone()) {
                Entry::Occupied(mut entry) => {
                    entry.get_mut().push(x);
                }
                Entry::Vacant(entry) => {
                    entry.insert(vec![x]);
                }
            }
            map
        });
        for name in names {
            match items.get(&name) {
                Some(items) => {
                    assert_eq!(items.len(), batches);
                    for item in items {
                        if cfg!(feature = "jiff") {
                            let diff = (item.time_deleted - actual_unix_deletion_time).abs();
                            if diff > MAX_SECONDS_DIFFERENCE {
                                panic!(
                                    "The deleted item does not have the timestamp that represents its deletion time. Expected: {}. Got: {}",
                                    actual_unix_deletion_time,
                                    item.time_deleted
                                );
                            }
                        }
                    }
                }
                None => panic!("ERROR Could not find '{:?}' in {:#?}", name, items),
            }
        }

        // Purging takes references as well.
        trash2::os_limited::purge_all(items.values().flatten()).unwrap();
        assert!(place.trashed().is_empty());
    }

    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    #[test]
    #[serial]
    fn list_invalid_utf8() {
        let place = Place::new();
        let mut name = OsStr::new(&get_unique_name()).to_os_string().into_encoded_bytes();
        name.push(168);
        let name = OsString::from_vec(name);
        let path = place.file(&name);

        // Delete, list, and remove file with an invalid UTF8 name
        // Listing items is already exhaustively checked above, so this test is mainly concerned
        // with checking that listing non-Unicode names does not panic
        trash2::delete(&path).unwrap();
        let item = trash2::os_limited::list().unwrap().into_iter().find(|item| item.name == name).unwrap();
        assert_eq!(item.original_path(), path);
        trash2::os_limited::purge_all([item]).unwrap();
    }

    #[test]
    fn purge_empty() {
        init_logging();
        trash2::os_limited::purge_all::<Vec<trash2::TrashItem>>(vec![]).unwrap();
    }

    #[test]
    fn restore_empty() {
        init_logging();
        trash2::os_limited::restore_all(vec![]).unwrap();
    }

    #[test]
    #[serial]
    fn purge() {
        init_logging();
        let place = Place::new();
        let file_name_prefix = get_unique_name();
        let batches: usize = 2;
        let files_per_batch: usize = 3;
        let names: Vec<_> = (0..files_per_batch).map(|i| format!("{}#{}", file_name_prefix, i)).collect();
        for _ in 0..batches {
            let paths: Vec<_> = names.iter().map(|name| place.file(name)).collect();
            trash2::delete_all(&paths).unwrap();
        }

        let targets = place.trashed();
        assert_eq!(targets.len(), batches * files_per_batch);
        trash2::os_limited::purge_all(targets).unwrap();
        assert_eq!(place.trashed().len(), 0);
    }

    #[test]
    #[serial]
    fn restore() {
        init_logging();
        let place = Place::new();
        let file_name_prefix = get_unique_name();
        let file_count: usize = 3;
        let paths: Vec<_> = (0..file_count).map(|i| place.file(format!("{}#{}", file_name_prefix, i))).collect();
        trash2::delete_all(&paths).unwrap();

        let targets = place.trashed();
        assert_eq!(targets.len(), file_count);
        trash2::os_limited::restore_all(targets).unwrap();
        assert_eq!(place.trashed().len(), 0);

        // They are not in the trash anymore but they should be at their original location
        let missing: Vec<_> = paths.iter().filter(|path| !path.is_file()).collect();
        assert_eq!(missing, Vec::<&PathBuf>::new());
    }

    /// The name of a listed item is its file name, extension included, and
    /// restoring brings the file back under that name. On Windows the shell's
    /// display names drop the extension of registered file types while the
    /// "hide extensions for known file types" setting is on — the default —
    /// so a name taken from them loses `.txt` here and the restored file is
    /// renamed.
    #[test]
    #[serial]
    fn list_and_restore_keep_the_extension() {
        init_logging();
        let place = Place::new();
        let file_name_prefix = get_unique_name();
        let names: Vec<String> = ["txt", "png", "html"].iter().map(|ext| format!("{file_name_prefix}.{ext}")).collect();
        let paths: Vec<_> = names.iter().map(|name| place.file(name)).collect();
        trash2::delete_all(&paths).unwrap();

        let targets = place.trashed();
        let mut listed: Vec<OsString> = targets.iter().map(|item| item.name.clone()).collect();
        listed.sort();
        let mut expected: Vec<OsString> = names.iter().map(OsString::from).collect();
        expected.sort();
        // Three files that differ only in their extension would also be
        // taken for twins of one original, and the restore refused.
        assert_eq!(listed, expected);

        trash2::os_limited::restore_all(targets).unwrap();
        let missing: Vec<_> = paths.iter().filter(|path| !path.is_file()).collect();
        assert_eq!(missing, Vec::<&PathBuf>::new());
    }

    #[test]
    #[serial]
    fn restore_collision() {
        init_logging();
        let place = Place::new();
        let file_name_prefix = get_unique_name();
        let file_count: usize = 3;
        let collision_remaining = file_count - 1;
        let names: Vec<_> = (0..file_count).map(|i| format!("{}#{}", file_name_prefix, i)).collect();
        let paths: Vec<_> = names.iter().map(|name| place.file(name)).collect();
        trash2::delete_all(&paths).unwrap();
        for name in names.iter().skip(file_count - collision_remaining) {
            place.file(name);
        }
        let mut targets = place.trashed();
        targets.sort_by(|a, b| a.name.cmp(&b.name));
        assert_eq!(targets.len(), file_count);
        let remaining_count = match trash2::os_limited::restore_all(targets) {
            Err(trash2::Error::RestoreCollision { remaining_items, .. }) => {
                // Are all items that got restored reside in the folder?
                for path in &paths {
                    if !remaining_items.iter().any(|item| item.original_path() == *path) {
                        assert!(path.is_file());
                    }
                }
                remaining_items.len()
            }
            other => panic!("restore_all was expected to return `Error::RestoreCollision`, not {other:?}"),
        };
        let remaining = place.trashed();
        assert_eq!(remaining.len(), remaining_count);
        trash2::os_limited::purge_all(remaining).unwrap();
    }

    #[test]
    #[serial]
    fn restore_twins() {
        init_logging();
        let place = Place::new();
        let file_name_prefix = get_unique_name();
        let file_count: usize = 4;
        let names: Vec<_> = (0..file_count).map(|i| format!("{}#{}", file_name_prefix, i)).collect();
        let paths: Vec<_> = names.iter().map(|name| place.file(name)).collect();
        trash2::delete_all(&paths).unwrap();

        let twin_name = &names[1];
        trash2::delete(place.file(twin_name)).unwrap();

        let mut targets = place.trashed();
        targets.sort_by(|a, b| a.name.cmp(&b.name));
        assert_eq!(targets.len(), file_count + 1); // plus one for one of the twins
        match trash2::os_limited::restore_all(targets) {
            Err(trash2::Error::RestoreTwins { path, items }) => {
                assert_eq!(path.file_name().unwrap().to_str().unwrap(), twin_name);
                trash2::os_limited::purge_all(items).unwrap();
            }
            other => panic!("restore_all was expected to return `Error::RestoreTwins`, not {other:?}"),
        }
    }

    /// Where the case of a name does not count, two items can come from one place without being
    /// twins by their paths. The second finds the first there, and must not replace it.
    #[cfg(windows)]
    #[test]
    #[serial]
    fn restore_does_not_replace_a_name_that_differs_in_case() {
        init_logging();
        let place = Place::new();
        for (name, content) in [("Report.txt", "first"), ("REPORT.TXT", "second")] {
            let path = place.join(name);
            std::fs::write(&path, content).unwrap();
            trash2::delete(&path).unwrap();
        }
        let mut items = place.trashed();
        items.sort_by_key(|item| std::cmp::Reverse(item.name.clone()));
        assert_eq!(items.len(), 2);

        match trash2::os_limited::restore_all(items) {
            Err(trash2::Error::RestoreCollision { path, remaining_items }) => {
                assert_eq!(path, place.join("REPORT.TXT"));
                assert_eq!(remaining_items.len(), 1);
                assert_eq!(remaining_items[0].name, "REPORT.TXT");
            }
            other => panic!("expected a collision, got {other:?}"),
        }
        assert_eq!(std::fs::read_to_string(place.join("Report.txt")).unwrap(), "first");
        assert_eq!(place.trashed().len(), 1);

        std::fs::remove_file(place.join("Report.txt")).unwrap();
        trash2::os_limited::restore_all(place.trashed()).unwrap();
        assert_eq!(std::fs::read_to_string(place.join("Report.txt")).unwrap(), "second");
    }

    /// A folder comes back to where a file of its name in another case is by then, and a file to
    /// where a folder is.
    #[cfg(windows)]
    #[test]
    #[serial]
    fn restore_tells_a_folder_in_the_place_of_a_file_and_a_file_in_that_of_a_folder() {
        init_logging();
        for (first, second, first_is_folder) in [("Thing", "THING", false), ("Q", "q", true)] {
            let place = Place::new();
            let make = |name: &str, folder: bool| {
                let path = place.join(name);
                if folder {
                    std::fs::create_dir(&path).unwrap();
                    std::fs::write(path.join("inside"), name).unwrap();
                } else {
                    std::fs::write(&path, name).unwrap();
                }
                trash2::delete_with_info(&path).unwrap().unwrap()
            };
            let content = |name: &str, folder: bool| {
                let path = place.join(name);
                std::fs::read_to_string(if folder { path.join("inside") } else { path }).unwrap()
            };
            let items = [make(first, first_is_folder), make(second, !first_is_folder)];

            match trash2::os_limited::restore_all(items.clone()) {
                Err(trash2::Error::RestoreCollision { path, remaining_items }) => {
                    assert_eq!(path, place.join(second));
                    assert_eq!(remaining_items, items[1..]);
                }
                other => panic!("{second} after {first}: expected a collision, got {other:?}"),
            }
            assert_eq!(content(first, first_is_folder), first);
            assert_eq!(place.trashed(), items[1..]);

            if first_is_folder {
                std::fs::remove_dir_all(place.join(first)).unwrap();
            } else {
                std::fs::remove_file(place.join(first)).unwrap();
            }
            trash2::os_limited::restore_all(place.trashed()).unwrap();
            assert_eq!(content(second, !first_is_folder), second);
        }
    }

    #[test]
    #[serial]
    fn restore_makes_the_folder_again() {
        init_logging();
        let place = Place::new();
        let folder = place.folder("folder");
        let path = folder.join("deeper").join("file");
        std::fs::create_dir(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "content").unwrap();
        trash2::delete(&path).unwrap();
        std::fs::remove_dir_all(&folder).unwrap();
        trash2::os_limited::restore_all(place.trashed()).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "content");
    }

    /// An item can have left the trash since it was listed.
    #[test]
    #[serial]
    fn restore_of_what_has_left_the_trash_is_an_error() {
        init_logging();
        let place = Place::new();
        let path = place.file("file");
        trash2::delete(&path).unwrap();
        let items = place.trashed();
        trash2::os_limited::purge_all(&items).unwrap();
        trash2::os_limited::restore_all(items).unwrap_err();
        assert!(path.symlink_metadata().is_err(), "nothing may pass for the restored item");
    }

    /// The caller keeps the items, and those in an error are good for the next try.
    #[test]
    #[serial]
    fn restore_and_purge_take_references() {
        init_logging();
        let place = Place::new();
        let paths = ["a", "b", "c"].map(|name| place.file(name));
        trash2::delete_all(&paths).unwrap();
        let mut items = place.trashed();
        items.sort_by_key(trash2::TrashItem::original_path);

        // A twin, and then a file in the way of the second.
        match trash2::os_limited::restore_all_by_ref([&items[0], &items[1], &items[0]]) {
            Err(trash2::Error::RestoreTwins { path, items: twins }) => {
                assert_eq!((path, twins.len()), (paths[0].clone(), 3));
            }
            other => panic!("expected twins, got {other:?}"),
        }
        place.file("b");
        let remaining = match trash2::os_limited::restore_all_by_ref(&items) {
            Err(trash2::Error::RestoreCollision { path, remaining_items }) => {
                assert_eq!(path, paths[1]);
                assert!(remaining_items.contains(&items[1]) && remaining_items.contains(&items[2]));
                remaining_items
            }
            other => panic!("expected a collision, got {other:?}"),
        };
        std::fs::remove_file(&paths[1]).unwrap();
        trash2::os_limited::restore_all_by_ref(&remaining).unwrap();
        assert!(paths.iter().all(|path| path.is_file()));
        assert!(place.trashed().is_empty());

        trash2::delete_all(&paths).unwrap();
        let items = place.trashed();
        trash2::os_limited::purge_all(items.iter().filter(|item| item.name != "c")).unwrap();
        trash2::os_limited::purge_all(items.into_iter().filter(|item| item.name == "c")).unwrap();
        assert!(place.trashed().is_empty());
    }

    #[test]
    #[serial]
    fn is_empty_matches_list() {
        init_logging();

        let is_empty_list = trash2::os_limited::list().unwrap().is_empty();
        let is_empty = trash2::os_limited::is_empty().unwrap();
        assert_eq!(is_empty, is_empty_list, "is_empty() should match empty status from list()");
    }
}
