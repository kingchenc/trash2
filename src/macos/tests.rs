use crate::{
    macos::{
        file_manager_url, file_url_from_bytes, finder_answers, finder_script, url_preserves_path, DeleteMethod,
        Original, TrashContextExtMacos,
    },
    tests::{get_unique_name, init_logging, Place},
    Error, TrashContext,
};
use serial_test::serial;
use std::ffi::{CString, OsStr};
use std::fs::{self, File};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

#[test]
#[serial]
fn test_delete_with_finder_quoted_paths() {
    init_logging();
    let mut trash_ctx = TrashContext::default();
    trash_ctx.set_delete_method(DeleteMethod::Finder);

    let mut path1 = PathBuf::from(get_unique_name());
    let mut path2 = PathBuf::from(get_unique_name());
    path1.set_extension(r#"a"b,"#);
    path2.set_extension(r#"x80=%80 slash=\ pc=% quote=" comma=,"#);
    let place = Place::new();
    let (path1, path2) = (place.file(path1), place.file(path2));
    trash_ctx.delete_all([&path1, &path2]).unwrap();
    assert!(!path1.exists());
    assert!(!path2.exists());
}

#[test]
#[serial]
fn test_delete_with_ns_file_manager() {
    init_logging();
    let mut trash_ctx = TrashContext::default();
    trash_ctx.set_delete_method(DeleteMethod::NsFileManager);

    let place = Place::new();
    let path = place.file(get_unique_name());
    trash_ctx.delete(&path).unwrap();
    assert!(File::open(&path).is_err());
}

/// Both ways name the file itself, and it is moved back under its old name by that alone.
#[test]
#[serial]
fn both_methods_say_where_the_file_is_in_the_trash() {
    init_logging();
    for method in [DeleteMethod::Finder, DeleteMethod::NsFileManager] {
        let mut trash_ctx = TrashContext::default();
        trash_ctx.set_delete_method(method);
        let place = Place::new();
        let name = get_unique_name();
        let odd = place.file(format!(r#"{name} "quoted" back\slash 100% ü, comma"#));
        let folder = place.folder(format!("{name}-folder"));
        fs::write(folder.join("inside"), "in the folder").unwrap();
        // Two of one name, one after the other.
        let twin = place.join(format!("{name}-twin"));

        let mut items = Vec::new();
        for path in [&odd, &folder] {
            items.push((path.clone(), trash_ctx.delete_with_info(path).unwrap().expect("macOS names it")));
        }
        for content in ["first", "second"] {
            fs::write(&twin, content).unwrap();
            place.note(&twin);
            let item = trash_ctx.delete_with_info(&twin).unwrap().expect("macOS names it");
            assert_eq!(fs::read_to_string(&item.id).unwrap(), content, "{method:?}");
        }

        for (path, item) in items {
            assert!(!path.exists());
            assert_eq!(item.original_path(), path, "{method:?}");
            fs::rename(&item.id, &path).unwrap();
        }
        assert!(odd.is_file());
        assert_eq!(fs::read_to_string(folder.join("inside")).unwrap(), "in the folder");

        let missing = place.join("missing");
        let answers = trash_ctx.delete_all_with_info([&missing, &odd]).unwrap();
        assert!(matches!(answers[..], [Err(_), Ok(Some(_))]), "{method:?}: {answers:?}");
        assert!(!odd.exists());
        assert!(trash_ctx.delete_all_with_info::<_, PathBuf>([]).unwrap().is_empty());
    }
}

#[test]
fn answers_of_finder_are_told_apart() {
    let dir = tempfile::tempdir().unwrap();
    let here = |name: &str| {
        let path = dir.path().join(name);
        File::create_new(&path).unwrap();
        Original::new(path)
    };
    let in_trash = |name: &str| dir.path().join(name).into_os_string();
    let (kept, unnamed) = (here("kept"), here("unnamed"));
    // The file itself under another name, as it is in the trash, and a folder.
    let moved = here("moved");
    fs::rename(&moved.path, dir.path().join("moved 1")).unwrap();
    fs::create_dir(dir.path().join("folder")).unwrap();
    let folder = Original::new(dir.path().join("folder"));
    // Said to be another file, and given up though it is done.
    let (wrong, late) = (here("wrong"), here("late"));
    fs::remove_file(&late.path).unwrap();
    let missing = Original::new(dir.path().join("missing"));

    let originals = [moved, kept, unnamed, folder, wrong, late, missing];
    let path = |name: &str| in_trash(name).into_string().unwrap();
    let said = format!(
        "+-+++--\n{}\u{1e}-1728 no such\u{1e}\u{1e}{}/\u{1e}{}\u{1e}-1712 timed out\u{1e}-1728 no such\u{1e}\n",
        path("moved 1"),
        path("folder"),
        path("kept")
    );
    let answers = finder_answers(&said, &originals);
    let id = |answer: &Result<Option<crate::TrashItem>, Error>| match answer {
        Ok(Some(item)) => item.id.clone(),
        other => panic!("no item: {other:?}"),
    };
    assert_eq!(answers.len(), originals.len());
    assert_eq!(id(&answers[0]), in_trash("moved 1"));
    assert!(matches!(&answers[1], Err(Error::Os { code: -1728, description }) if description.contains("no such")));
    assert!(matches!(answers[2], Ok(None)));
    assert_eq!(id(&answers[3]), in_trash("folder"));
    assert!(matches!(answers[4], Ok(None)));
    assert!(matches!(answers[5], Ok(None)));
    assert!(matches!(answers[6], Err(Error::Os { code: -1728, .. })));

    // One answer too many: what was moved is still told right, but not as what.
    let answers = finder_answers("+-\na\u{1e}b\u{1e}c\u{1e}\n", &originals[1..3]);
    assert!(matches!(answers[..], [Ok(None), Err(_)]), "{answers:?}");
}

#[test]
fn test_path_preflight_file_manager_distinguishes_literal_percent_from_raw_byte() {
    // HFS+ can resolve both spellings to the same file. Test the URL representation, not lookup.
    let literal = Path::new("/tmp/%80");
    let invalid = Path::new(OsStr::from_bytes(b"/tmp/\x80"));
    let literal_bytes = CString::new(literal.as_os_str().as_bytes()).unwrap();
    let invalid_bytes = CString::new(invalid.as_os_str().as_bytes()).unwrap();

    let literal_url = file_manager_url(literal).unwrap();
    assert!(url_preserves_path(&literal_url, &literal_bytes));
    assert!(!url_preserves_path(&literal_url, &invalid_bytes));

    match file_manager_url(invalid) {
        Ok(url) => {
            assert!(url_preserves_path(&url, &invalid_bytes));
            assert!(!url_preserves_path(&url, &literal_bytes));
        }
        Err(Error::Unknown { .. }) => {
            // It is OK to reject this path only if Foundation cannot represent it byte-for-byte.
            let is_dir = invalid.symlink_metadata().is_ok_and(|metadata| metadata.is_dir());
            let candidate = file_url_from_bytes(&invalid_bytes, is_dir);
            assert!(!candidate.is_some_and(|url| url_preserves_path(&url, &invalid_bytes)));
        }
        Err(err) => panic!("unexpected path conversion error: {err}"),
    }
}

#[test]
fn test_path_preflight_file_manager_preserves_utf8_directory() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().canonicalize().unwrap().join(r#"café %80 " \"#);
    fs::create_dir(&dir).unwrap();

    let url = file_manager_url(&dir).unwrap();
    assert!(url.hasDirectoryPath());
    assert!(url_preserves_path(&url, &CString::new(dir.as_os_str().as_bytes()).unwrap()));

    let link = dir.with_file_name("link");
    std::os::unix::fs::symlink(&dir, &link).unwrap();
    let url = file_manager_url(&link).unwrap();
    assert!(!url.hasDirectoryPath());
    assert!(url_preserves_path(&url, &CString::new(link.as_os_str().as_bytes()).unwrap()));
}

#[test]
fn test_path_preflight_finder_preserves_literal_percent_and_rejects_raw_byte() {
    let literal = Path::new(r#"/tmp/café %80 " \"#);
    let invalid = Path::new(OsStr::from_bytes(b"/tmp/caf\xc3\xa9 \x80 \" \\"));
    assert_eq!(
        finder_script(&[literal]).unwrap(),
        r#"tell application "Finder" to delete { POSIX file "/tmp/café %80 \" \\" }"#,
    );
    assert!(matches!(
        finder_script(&[literal, invalid]),
        Err(Error::ConvertOsString { original }) if original == invalid.as_os_str()
    ));
}

#[test]
fn test_path_preflight_rejects_nul() {
    let invalid = Path::new("/tmp/%80\0suffix");
    assert!(file_manager_url(invalid).is_err());
    assert!(finder_script(&[invalid]).is_err());
}
