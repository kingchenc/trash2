//! What the caller protects is not trashed, however its path is written.

#[cfg(windows)]
use std::process::Command;
use std::{
    fs,
    path::{Path, PathBuf},
};
use trash2::{Error, GuardedError, TrashContext};

#[allow(dead_code, clippy::new_without_default)]
mod place;
use place::Place;

/// A link to a folder. On Windows a junction, which needs no right of its own.
fn link_folder(target: &Path, link: &Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).unwrap();
    #[cfg(windows)]
    {
        let output = Command::new("cmd").args(["/c", "mklink", "/J"]).arg(link).arg(target).output().unwrap();
        assert!(output.status.success(), "{output:?}");
    }
}

/// `keep/inside` and `other` beside it.
fn folders(place: &Place) -> (PathBuf, PathBuf) {
    let keep = place.folder("Keep this");
    fs::write(keep.join("inside"), "content").unwrap();
    (keep, place.folder("other"))
}

fn assert_refused(result: Result<(), GuardedError>, path: &Path, protected: &Path) {
    match result {
        Err(GuardedError::Protected { path: refused, protected: because }) => {
            let same = |a: &Path, b: &Path| a.canonicalize().unwrap() == b.canonicalize().unwrap();
            assert!(same(&refused, path), "{refused:?} was refused, not {path:?}");
            assert!(same(&because, protected), "because of {because:?}, not {protected:?}");
        }
        other => panic!("{path:?} was not refused: {other:?}"),
    }
}

#[test]
fn a_protected_path_and_each_folder_that_holds_it_are_refused() {
    let place = Place::new();
    let deep = place.join("a/b/c");
    fs::create_dir_all(&deep).unwrap();
    let file = deep.join("file");
    fs::write(&file, "content").unwrap();
    let trash = TrashContext::new().protect_paths([&file]).unwrap();

    for path in ["a/b/c/file", "a/b/c", "a/b", "a"].map(|path| place.join(path)) {
        assert_refused(trash.delete(&path), &path, &file);
        assert_refused(trash.delete_with_info(&path).map(|_| ()), &path, &file);
        assert!(file.is_file());
    }
    // What lies in a protected folder is not protected by that, nor is what lies beside it.
    let trash = TrashContext::new().protect_paths([&deep]).unwrap();
    let beside = place.file("a/b/beside");
    place.note(&file);
    trash.delete_all([&file, &beside]).unwrap();
    assert!(!file.exists() && !beside.exists() && deep.is_dir());
}

#[test]
fn one_protected_path_keeps_all_of_a_call() {
    let place = Place::new();
    let (keep, other) = folders(&place);
    let trash = TrashContext::new().protect_paths([&keep]).unwrap();
    assert_refused(trash.delete_all([&other, &keep]), &keep, &keep);
    assert_refused(trash.delete_all_with_info([&other, &keep]).map(|_| ()), &keep, &keep);
    assert!(other.is_dir() && keep.is_dir());

    // The errors of a plain context stay, and nothing is protected but what was said.
    let missing = place.join("missing");
    assert!(matches!(trash.delete(keep.join("..")), Err(GuardedError::Trash(Error::CanonicalizePath { .. }))));
    assert!(matches!(trash.delete(&missing), Err(GuardedError::Trash(_))));
    assert!(TrashContext::new().protect_paths([""]).is_err());
    let nothing = TrashContext::new().protect_paths::<_, &str>([]).unwrap();
    nothing.delete_all([&other, &keep]).unwrap();
    assert!(!other.exists() && !keep.exists());
}

#[test]
fn links_do_not_lead_around_it() {
    let place = Place::new();
    let (keep, other) = folders(&place);
    let holder = place.folder("holder");
    let (to_all, to_keep) = (place.join("to all"), holder.join("to keep"));
    link_folder(place.path(), &to_all);
    link_folder(&keep, &to_keep);
    place.note(&to_all);

    // The way to it leads over a link, in what is to be trashed and in what is protected.
    let trash = TrashContext::new().protect_paths([&keep]).unwrap();
    assert_refused(trash.delete(to_all.join("Keep this")), &keep, &keep);
    let trash = TrashContext::new().protect_paths([to_all.join("Keep this")]).unwrap();
    assert_refused(trash.delete(&keep), &keep, &keep);

    // What is protected is a link: it, what it leads to, and the folders of both.
    let trash = TrashContext::new().protect_paths([&to_keep]).unwrap();
    for path in [&to_keep, &holder, &keep] {
        assert_refused(trash.delete(path), path, &to_keep);
    }
    assert!(to_keep.join("inside").is_file());
    trash.delete(&other).unwrap();

    // A link that only leads to it can go: that takes nothing along.
    #[allow(unused_mut)]
    let mut context = TrashContext::new();
    // On the machines of GitHub Finder takes two minutes to refuse a link.
    #[cfg(target_os = "macos")]
    trash2::macos::TrashContextExtMacos::set_delete_method(&mut context, trash2::macos::DeleteMethod::NsFileManager);
    let trash = context.protect_paths([keep.join("inside")]).unwrap();
    let result = trash.delete(&to_all);
    if cfg!(any(windows, target_os = "macos", feature = "freedesktop")) {
        result.unwrap();
        assert!(to_all.symlink_metadata().is_err());
    } else {
        // The portal does not take links, but that is another error.
        assert!(!matches!(result, Err(GuardedError::Protected { .. })), "{result:?}");
    }
    assert_eq!(fs::read_to_string(keep.join("inside")).unwrap(), "content");
}

#[test]
fn dots_do_not_lead_around_it() {
    let place = Place::new();
    let (keep, other) = folders(&place);
    let written = [other.join("../Keep this"), place.join("./other/.././Keep this/."), place.relative("Keep this")];
    for protected in &written {
        let trash = TrashContext::new().protect_paths([protected]).unwrap();
        for path in &written {
            assert_refused(trash.delete(path), &keep, &keep);
        }
    }
    // A path that ends in `..` names the folder above.
    let trash = TrashContext::new().protect_paths([keep.join("..")]).unwrap();
    assert_refused(trash.delete(place.path()), place.path(), place.path());
}

/// Where the case of a name does not count, on Windows and as a rule on macOS.
#[test]
fn another_case_does_not_lead_around_it() {
    let place = Place::new();
    let (keep, _) = folders(&place);
    let shouted = place.join("KEEP THIS");
    if cfg!(any(windows, target_os = "macos")) {
        assert!(shouted.exists());
    } else {
        assert!(!shouted.exists(), "it is another path here");
        return;
    }
    let file = keep.join("inside");
    for (protected, path) in [(&keep, &shouted), (&shouted, &keep), (&shouted.join("INSIDE"), &keep), (&file, &shouted)]
    {
        let trash = TrashContext::new().protect_paths([protected]).unwrap();
        assert_refused(trash.delete(path), path, protected);
    }
    // A check sees the name that is on the disk.
    let trash = TrashContext::new().protect_by(|path| path.ends_with("Keep this"));
    assert_refused(trash.delete(&shouted), &keep, &keep);
}

/// `KEEPTH~1` is `Keep this`, on drives that have such names.
#[cfg(windows)]
#[test]
fn a_short_name_does_not_lead_around_it() {
    // Nothing is moved here, so it can be on the drive of the system, which has them as a rule.
    let dir = tempfile::tempdir().unwrap();
    let keep = dir.path().join("Keep this folder");
    fs::create_dir(&keep).unwrap();
    let output = Command::new("cmd").args(["/c", "dir", "/x"]).arg(dir.path()).output().unwrap();
    let listing = String::from_utf8_lossy(&output.stdout).into_owned();
    let Some(short) = listing.split_whitespace().find(|word| word.starts_with("KEEP") && word.contains('~')) else {
        eprintln!("skipped: this drive has no short names");
        return;
    };
    let short = dir.path().join(short);
    assert!(short.is_dir());
    for (protected, path) in [(&keep, &short), (&short, &keep)] {
        let trash = TrashContext::new().protect_paths([protected]).unwrap();
        assert_refused(trash.delete(path), path, protected);
    }
    let trash = TrashContext::new().protect_by(|path| path.ends_with("Keep this folder"));
    assert_refused(trash.delete(&short), &keep, &keep);
    assert!(keep.is_dir());
}

#[test]
fn a_check_is_asked_for_all_that_would_go() {
    let place = Place::new();
    let (keep, other) = folders(&place);
    let deep = other.join("x/y");
    fs::create_dir_all(&deep).unwrap();
    fs::write(deep.join("file.key"), "secret").unwrap();
    let is_key = |path: &Path| path.extension().is_some_and(|extension| extension == "key");
    let trash = TrashContext::new().protect_by(is_key);

    assert_refused(trash.delete(&other), &other, &deep.join("file.key"));
    assert_refused(trash.delete(deep.join("file.key")), &deep.join("file.key"), &deep.join("file.key"));
    assert!(deep.join("file.key").is_file());

    // A link in the folder does not take along what it leads to.
    link_folder(&other, &keep.join("link"));
    trash.delete(&keep).unwrap();
    assert!(!keep.exists() && deep.join("file.key").is_file());

    // Paths and checks count together, and a copy of the context has them too.
    let both = trash.protect_paths([&deep]).unwrap().protect_by(|path| path.ends_with("never"));
    fs::remove_file(deep.join("file.key")).unwrap();
    assert_refused(both.clone().delete(&other), &other, &deep);
    assert!(format!("{both:?}").contains("checks: 2"));
}

/// What cannot be looked into could hold something protected.
#[cfg(unix)]
#[test]
fn what_cannot_be_told_is_not_moved() {
    use std::os::unix::fs::PermissionsExt;
    let place = Place::new();
    let (_, other) = folders(&place);
    let locked = other.join("locked");
    fs::create_dir(&locked).unwrap();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    let by_check = TrashContext::new().protect_by(|_| false).delete(&other);
    let by_path = TrashContext::new().protect_paths([locked.join("inside")]).unwrap().delete(&other);
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
    for result in [by_check, by_path] {
        assert!(matches!(result, Err(GuardedError::Trash(Error::CouldNotAccess { .. }))), "{result:?}");
    }
    assert!(locked.is_dir());
}

#[test]
fn a_path_protects_what_is_there_at_the_time() {
    let place = Place::new();
    let later = place.join("later");
    let trash = TrashContext::new().protect_paths([&later]).unwrap();
    trash.delete(place.file("something else")).unwrap();
    place.file("later");
    assert_refused(trash.delete(&later), &later, &later);
    // Another file by now, and still what is protected.
    fs::remove_file(&later).unwrap();
    place.folder("later");
    let error = trash.delete(&later).unwrap_err();
    assert!(error.to_string().contains("is protected"), "{error}");
}
