//! The program itself, with real files and the real bin of the system.

use std::{
    ffi::OsStr,
    fs,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};

use serde_json::Value;
use serial_test::serial;

/// A folder for one test. It goes when the test ends, passed or failed, with everything from it
/// that lies in the bin. Nothing else there is touched.
struct Place {
    dir: Option<tempfile::TempDir>,
    root: PathBuf,
    /// Stands in the name of everything that a test trashes: on macOS it is found by that.
    mark: String,
}

impl Place {
    fn new() -> Self {
        // Not in the folder for temporary files, which can be on a filesystem without a bin.
        let dir = tempfile::Builder::new().prefix("trash2-cli-").tempdir_in(".").unwrap();
        let root = dir.path().canonicalize().unwrap();
        let root = PathBuf::from(root.to_str().unwrap().trim_start_matches(r"\\?\"));
        let mark = root.file_name().unwrap().to_str().unwrap().replace("trash2-cli-", "mark");
        Self { dir: Some(dir), root, mark }
    }

    fn name(&self, name: &str) -> String {
        format!("{name}-{}", self.mark)
    }

    /// The name of a file that holds its content.
    fn file(&self, name: &str, content: &str) -> String {
        let name = self.name(name);
        fs::write(self.root.join(&name), content).unwrap();
        name
    }

    #[cfg(not(target_os = "macos"))]
    fn read(&self, name: &str) -> String {
        fs::read_to_string(self.root.join(name)).unwrap()
    }

    fn has(&self, name: &str) -> bool {
        self.root.join(name).symlink_metadata().is_ok()
    }

    fn command<S: AsRef<OsStr>>(&self, arguments: &[S]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_trash2"));
        command.args(arguments).current_dir(&self.root).stdin(Stdio::null());
        command
    }

    /// Runs the program in this folder: its exit code, what it answered, and what it complained of.
    fn run<S: AsRef<OsStr>>(&self, arguments: &[S]) -> (i32, String, String) {
        said(self.command(arguments).output().unwrap())
    }

    /// The same, and at its question it is told `answer`.
    #[cfg(not(target_os = "macos"))]
    fn run_and_say(&self, arguments: &[&str], answer: &str) -> (i32, String, String) {
        let mut command = self.command(arguments);
        let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        std::io::Write::write_all(&mut child.stdin.take().unwrap(), answer.as_bytes()).unwrap();
        said(child.wait_with_output().unwrap())
    }

    /// The names of what is in the bin from here, sorted.
    #[cfg(not(target_os = "macos"))]
    fn in_the_bin(&self) -> Vec<String> {
        let mut names: Vec<_> = from(&self.root).iter().map(|item| item.name.to_string_lossy().into_owned()).collect();
        names.sort();
        names
    }

    #[cfg(target_os = "macos")]
    fn in_the_bin(&self) -> Vec<String> {
        let trash = Path::new(&std::env::var_os("HOME").unwrap()).join(".Trash");
        let entries =
            fs::read_dir(trash).unwrap().map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned());
        let mut names: Vec<_> = entries.filter(|name| name.contains(&self.mark)).collect();
        names.sort();
        names
    }

    fn empty_the_bin_of_it(&self) {
        #[cfg(not(target_os = "macos"))]
        trash2::os_limited::purge_all(from(&self.root)).unwrap();
        #[cfg(target_os = "macos")]
        for name in self.in_the_bin() {
            let path = Path::new(&std::env::var_os("HOME").unwrap()).join(".Trash").join(name);
            if path.symlink_metadata().unwrap().is_dir() {
                fs::remove_dir_all(path).unwrap();
            } else {
                fs::remove_file(path).unwrap();
            }
        }
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        self.empty_the_bin_of_it();
        self.dir.take().unwrap().close().unwrap();
    }
}

#[cfg(not(target_os = "macos"))]
fn from(folder: &Path) -> Vec<trash2::TrashItem> {
    let mut items = trash2::os_limited::list().unwrap();
    items.retain(|item| item.original_path() != folder && item.original_path().starts_with(folder));
    items
}

fn said(output: Output) -> (i32, String, String) {
    let text = |bytes| String::from_utf8(bytes).unwrap();
    (output.status.code().unwrap(), text(output.stdout), text(output.stderr))
}

fn assert_quiet((code, answer, complaint): (i32, String, String)) {
    assert_eq!((code, answer.as_str(), complaint.as_str()), (0, "", ""));
}

#[test]
#[serial]
fn files_and_folders_go_into_the_bin() {
    let place = Place::new();
    let (one, two) = (place.file("one.txt", "1"), place.file("two words.txt", "2"));
    let folder = place.name("folder");
    fs::create_dir(place.root.join(&folder)).unwrap();
    fs::write(place.root.join(&folder).join("inside"), "3").unwrap();

    assert_quiet(place.run(&[&one]));
    assert!(!place.has(&one) && place.has(&two) && place.has(&folder));
    let whole = place.root.join(&two);
    assert_quiet(place.run(&[whole.to_str().unwrap(), &format!("{folder}/")]));
    assert!(!place.has(&two) && !place.has(&folder));
    assert_eq!(place.in_the_bin(), [folder, one, two]);
}

#[test]
#[serial]
fn what_fails_is_named_and_the_rest_goes_on() {
    let place = Place::new();
    let (first, missing, last) = (place.file("first", ""), place.name("missing"), place.file("last", ""));

    let (code, answer, complaint) = place.run(&[first.as_str(), &missing, "", &last, &first]);
    assert_eq!((code, answer.as_str()), (1, ""));
    let complaints: Vec<_> = complaint.lines().collect();
    assert_eq!(complaints.len(), 3, "{complaint}");
    assert_eq!(complaints[0], format!("trash2: {missing}: there is no such file or folder"));
    assert_eq!(complaints[1], "trash2: : an empty name");
    assert_eq!(complaints[2], format!("trash2: {first}: there is no such file or folder"));
    assert_eq!(place.in_the_bin(), [first, last]);
}

/// A path that the library cannot take keeps a whole call of it where it is, but not the others
/// here.
#[cfg(windows)]
#[test]
#[serial]
fn a_name_that_windows_cannot_tell_does_not_keep_the_others() {
    let place = Place::new();
    let (first, file, last) = (place.file("first", ""), place.file("file", ""), place.file("last", ""));
    let (code, _, complaint) = place.run(&[&first, &format!("{file}."), &last]);
    assert_eq!(code, 1);
    assert_eq!(complaint.lines().count(), 1, "{complaint}");
    assert_eq!(place.in_the_bin(), [first, last]);
    assert!(place.has(&file));
}

/// Deep enough that both are folders of this test, should they ever be taken.
#[test]
#[serial]
fn a_folder_is_not_taken_by_its_dots() {
    let place = Place::new();
    let (outer, inner) = (place.name("outer"), place.name("inner"));
    fs::create_dir_all(place.root.join(&outer).join(&inner)).unwrap();
    let within = place.root.join(&outer).join(&inner);
    for dots in [".", "..", "./", "../."] {
        let (code, answer, complaint) = said(place.command(&[dots]).current_dir(&within).output().unwrap());
        assert_eq!((code, answer.as_str()), (1, ""));
        assert_eq!(complaint, format!("trash2: {dots}: is refused: name the folder itself\n"));
    }
    assert!(within.is_dir());
    assert!(place.in_the_bin().is_empty());
}

#[test]
#[serial]
fn the_options_of_rm_do_what_the_help_says() {
    let place = Place::new();
    let missing = place.name("missing");
    for flags in ["-r", "-R", "-f", "-rf", "-fR", "--recursive", "--force"] {
        let file = place.file("file", "");
        assert_quiet(place.run(&[flags, &file]));
        assert!(!place.has(&file), "{flags}");
    }
    assert_quiet(place.run(&["-f", &missing]));
    assert_quiet(place.run(&["-f"]));
    assert_eq!(place.run(&["-r", &missing]).0, 1);
    // Forced is not deleted.
    assert_eq!(place.in_the_bin().len(), 7);
    // An empty name is a mistake in a script, forced or not.
    assert_eq!(place.run(&["-f", ""]).0, 1);
}

#[test]
#[serial]
fn a_name_that_looks_like_an_option_or_a_command() {
    let place = Place::new();
    let (dash, list) = (place.file("-rf", ""), place.file("list", ""));
    assert_eq!(place.run(&[&dash]).0, 2);
    assert!(place.has(&dash));
    assert_quiet(place.run(&["--", &dash]));
    assert_quiet(place.run(&[&list]));
    let other = place.file("-other", "");
    assert_quiet(place.run(&[&format!("./{other}")]));
    assert_eq!(place.in_the_bin(), [other, dash, list]);
}

#[test]
#[serial]
fn what_is_not_understood_does_nothing() {
    let place = Place::new();
    let file = place.file("file", "");
    for arguments in [
        &["-i", &file][..],
        &["-rfv", &file],
        &["--empty", &file],
        &["--list", "--purge", &file],
        &["--restore", "--purge", &file],
        &["--yes", &file],
        &["--restore", "--yes", &file],
        &["--purge", "-f", &file],
        &["--list", "-r"],
        &["--restore", "--home-trash", &file],
        &["--list", "--elevate"],
        &["--force=yes", &file],
        &[],
        &["-r"],
        &["--restore"],
        &["--purge", "--yes"],
    ] {
        let (code, answer, complaint) = place.run(arguments);
        assert_eq!((code, answer.as_str()), (2, ""), "{arguments:?}: {complaint}");
        assert!(complaint.starts_with("trash2: ") && complaint.contains("--help"), "{complaint}");
    }
    assert!(place.has(&file));
    assert!(place.in_the_bin().is_empty());
}

#[test]
#[serial]
fn help_and_version() {
    let place = Place::new();
    let file = place.file("file", "");
    for flag in ["--help", "-h"] {
        let (code, answer, complaint) = place.run(&[file.as_str(), flag]);
        assert_eq!((code, complaint.as_str()), (0, ""));
        for word in ["--list", "--restore", "--purge", "--yes", "--json", "-r", "-f", "--version", "macOS"] {
            assert!(answer.contains(word), "{word} is not in the help");
        }
        assert!(answer.lines().all(|line| line.len() <= 80), "a line is too long");
    }
    for flag in ["--version", "-V"] {
        assert_eq!(place.run(&[flag]), (0, format!("trash2 {}\n", env!("CARGO_PKG_VERSION")), String::new()));
    }
    assert!(place.has(&file));
}

#[test]
#[serial]
fn no_control_character_of_a_name_reaches_the_terminal() {
    let place = Place::new();
    let name = place.name("red\u{1b}[31m\u{202e}\u{9b}2J\n");
    let complaint = place.run(&[&name]).2;
    assert!(complaint.contains(r"red\u{1b}[31m\u{202e}\u{9b}2J\n"), "{complaint}");
    let hidden = |text: &str| !text.trim_end_matches('\n').chars().any(|c| c.is_control() || c == '\u{202e}');
    assert!(hidden(&complaint));
    assert!(hidden(place.run(&[format!("--{name}")]).2.lines().next().unwrap()));

    // Windows has no such names.
    #[cfg(unix)]
    {
        fs::write(place.root.join(&name), "").unwrap();
        assert_quiet(place.run(&[&name]));
        #[cfg(not(target_os = "macos"))]
        {
            let (code, answer, _) = place.run(&["--list", &place.mark]);
            assert_eq!(code, 0);
            assert!(hidden(&answer) && answer.contains(r"red\u{1b}"), "{answer:?}");
            let answer = place.run(&["--restore", &name]).1;
            assert!(hidden(&answer) && answer.starts_with("restored: "), "{answer:?}");
        }
    }
}

#[test]
#[serial]
fn the_home_trash_is_a_choice_of_linux() {
    let place = Place::new();
    let file = place.file("file", "");
    let (code, _, complaint) = place.run(&["--home-trash", &file]);
    if cfg!(any(windows, target_os = "macos")) {
        assert_eq!(code, 2);
        assert!(complaint.contains("only for Linux and BSD"), "{complaint}");
        assert!(place.has(&file));
    } else {
        assert_eq!((code, complaint.as_str()), (0, ""));
        assert_eq!(place.in_the_bin(), [file]);
    }
}

/// What is not there never gets as far as a question. No test here may come nearer to one.
#[test]
#[serial]
fn administrator_rights_are_a_choice_of_windows() {
    let place = Place::new();
    let (code, _, complaint) = place.run(&["--elevate", &place.name("missing")]);
    if cfg!(windows) {
        assert_eq!(code, 1);
        assert!(complaint.contains("no such file"), "{complaint}");
    } else {
        assert_eq!(code, 2);
        assert!(complaint.contains("only for Windows"), "{complaint}");
    }
}

fn json(answer: &str) -> Vec<Value> {
    match serde_json::from_str(answer) {
        Ok(Value::Array(list)) => list,
        other => panic!("no list: {other:?} in {answer}"),
    }
}

#[test]
#[serial]
fn json_says_what_became_of_each_path() {
    let place = Place::new();
    let (file, missing) = (
        place.file(r#"a "quoted" ü"#.replace('"', if cfg!(windows) { "'" } else { "\"" }).as_str(), ""),
        place.name("missing"),
    );
    let (code, answer, complaint) = place.run(&["--json", &file, &missing]);
    assert_eq!((code, complaint.as_str()), (1, ""));
    let list = json(&answer);
    assert_eq!(list.len(), 2);
    assert_eq!(list[0], serde_json::json!({ "path": file, "done": true }));
    assert_eq!(list[1]["path"], missing.as_str());
    assert_eq!(list[1]["done"], false);
    assert_eq!(list[1]["error"], "there is no such file or folder");
}

/// Two folders of the same name are two places.
#[cfg(not(target_os = "macos"))]
#[test]
#[serial]
fn what_was_trashed_last_comes_back_first() {
    let place = Place::new();
    let (name, other) = (place.name("file.txt"), place.file("other.txt", "other"));
    for content in ["old", "new"] {
        fs::write(place.root.join(&name), content).unwrap();
        assert_quiet(place.run(&[&name]));
        // The bin of Windows tells them apart by the second.
        std::thread::sleep(std::time::Duration::from_millis(1100));
    }
    assert_quiet(place.run(&[&other]));

    // The newest first, and by words of the path.
    let paths = |arguments: &[&str]| -> Vec<String> {
        let (code, answer, _) = place.run(arguments);
        assert_eq!(code, 0);
        json(&answer).iter().map(|entry| entry["path"].as_str().unwrap().to_owned()).collect()
    };
    let whole = |name: &str| place.root.join(name).to_str().unwrap().to_owned();
    assert_eq!(paths(&["--list", "--json", &place.mark]), [whole(&other), whole(&name), whole(&name)]);
    assert_eq!(paths(&["--json", "FILE.TXT", "--list", &place.mark.to_uppercase()]), [whole(&name), whole(&name)]);
    assert!(paths(&["--list", "--json", &place.mark, "nowhere"]).is_empty());
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
    let deleted: Vec<_> = json(&place.run(&["--list", "--json", &place.mark]).1)
        .iter()
        .map(|entry| entry["deleted"].as_i64().unwrap())
        .collect();
    assert!(deleted.is_sorted_by(|a, b| a >= b) && deleted.iter().all(|time| (now - 60..=now).contains(time)));
    let lines = place.run(&["--list", &place.mark, "other"]).1;
    assert_eq!(lines, format!("{:>14}  {}\n", "just now", whole(&other)));

    let (code, answer, complaint) = place.run(&["--restore", &name]);
    assert_eq!((code, answer, complaint.as_str()), (0, format!("restored: {name}\n"), ""));
    assert_eq!(place.read(&name), "new");

    // The place is taken now: the older one stays, and what is there too.
    let (code, answer, complaint) = place.run(&["--restore", &name, &other]);
    assert_eq!((code, answer), (1, format!("restored: {other}\n")));
    assert!(complaint.contains("something else is there"), "{complaint}");
    assert_eq!((place.read(&name), place.read(&other)), ("new".to_owned(), "other".to_owned()));
    assert_eq!(place.in_the_bin(), std::slice::from_ref(&name));
    fs::remove_file(place.root.join(&name)).unwrap();
    assert_eq!(place.run(&["--restore", &name]).0, 0);
    assert_eq!(place.read(&name), "old");
    let (code, _, complaint) = place.run(&["--restore", &name]);
    assert_eq!((code, complaint), (1, format!("trash2: {name}: nothing from there is in the bin\n")));
}

#[cfg(not(target_os = "macos"))]
#[test]
#[serial]
fn a_restore_finds_the_place_in_every_spelling() {
    let place = Place::new();
    let folder = place.name("folder");
    let inside = format!("{folder}/inside");
    let trash_it = || {
        fs::create_dir_all(place.root.join(&folder)).unwrap();
        fs::write(place.root.join(&inside), "content").unwrap();
        assert_quiet(place.run(&[&inside]));
        fs::remove_dir(place.root.join(&folder)).unwrap();
    };
    let whole = place.root.join(&folder).join("inside").to_str().unwrap().to_owned();
    for spelling in [inside.clone(), format!("./{folder}//./inside"), whole] {
        trash_it();
        let (code, _, complaint) = place.run(&["--restore", &spelling]);
        assert_eq!((code, complaint.as_str()), (0, ""), "{spelling}");
        assert_eq!(place.read(&inside), "content");
    }
    // Through a link to the folder.
    let link = place.root.join("link");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&place.root, &link).unwrap();
    #[cfg(windows)]
    assert!(Command::new("cmd")
        .args(["/c", "mklink", "/J"])
        .arg(&link)
        .arg(&place.root)
        .output()
        .unwrap()
        .status
        .success());
    trash_it();
    assert_eq!(place.run(&["--restore", &format!("link/{inside}")]).0, 0);
    assert_eq!(place.read(&inside), "content");
    #[cfg(unix)]
    fs::remove_file(link).unwrap();
    #[cfg(windows)]
    fs::remove_dir(link).unwrap();
}

/// Two files that lie side by side are two, however alike their names look.
#[cfg(not(target_os = "macos"))]
#[test]
#[serial]
fn a_name_that_only_looks_alike_is_another() {
    let place = Place::new();
    let (k, kelvin) = (place.name("k"), place.file("\u{212a}", "of Lord Kelvin"));
    fs::write(place.root.join(&k), "k").unwrap();
    assert_quiet(place.run(&[&kelvin]));
    for arguments in [["--purge", "--yes", &k], ["--restore", "--json", &k]] {
        let (code, _, _) = place.run(&arguments);
        assert_eq!(code, 1, "{arguments:?}");
    }
    assert_eq!(place.in_the_bin(), std::slice::from_ref(&kelvin));
    assert_eq!(place.run(&["--restore", &kelvin]).0, 0);
    assert_eq!((place.read(&k), place.read(&kelvin)), ("k".to_owned(), "of Lord Kelvin".to_owned()));
}

#[cfg(not(target_os = "macos"))]
#[test]
#[serial]
fn purge_asks_and_takes_only_a_yes() {
    let place = Place::new();
    let (file, kept) = (place.file("file", ""), place.file("kept", ""));
    assert_quiet(place.run(&[&file, &kept]));
    for no in ["", "\n", "n\n", "no\n", "yess\n", "\u{4}"] {
        let (code, answer, complaint) = place.run_and_say(&["--purge", &file], no);
        assert_eq!((code, answer.as_str()), (1, ""), "{no:?}");
        assert!(complaint.starts_with("Delete for good: ") && complaint.contains("stays in the bin"), "{complaint}");
    }
    assert_eq!(place.in_the_bin().len(), 2);

    for yes in ["y\n", "YES\n"] {
        let (code, answer, _) = place.run_and_say(&["--purge", &file], yes);
        assert_eq!((code, answer), (0, format!("deleted for good: {file}\n")));
        assert_eq!(place.in_the_bin(), std::slice::from_ref(&kept));
        place.file("file", "");
        assert_quiet(place.run(&[&file]));
    }
    // One question for each.
    let (code, answer, complaint) = place.run_and_say(&["--purge", &file, &kept], "n\ny\n");
    assert_eq!((code, answer), (1, format!("deleted for good: {kept}\n")));
    assert_eq!(complaint.matches("Delete for good: ").count(), 2);

    let (code, answer, complaint) = place.run(&["--purge", "--yes", "--json", &file]);
    assert_eq!((code, complaint.as_str()), (0, ""));
    assert_eq!(json(&answer), [serde_json::json!({ "path": file, "done": true })]);
    assert!(place.in_the_bin().is_empty() && !place.has(&file));
    assert_eq!(place.run(&["--purge", "--yes", &file]).0, 1);
}

/// `trash2 --list | head`
#[cfg(not(target_os = "macos"))]
#[test]
#[serial]
fn a_reader_that_has_enough_is_no_error() {
    let place = Place::new();
    let (code, _, complaint) =
        said(place.command(&["--list"]).stdout(nobody()).stderr(Stdio::piped()).output().unwrap());
    assert_eq!((code, complaint.as_str()), (0, ""));
}

/// The end of a pipe that nobody reads from any more.
fn nobody() -> Stdio {
    std::io::pipe().unwrap().1.into()
}

#[test]
#[serial]
fn the_exit_code_holds_where_nobody_hears_the_complaint() {
    let place = Place::new();
    let missing = place.name("missing");
    let code = |arguments: &[&str]| place.command(arguments).stderr(nobody()).status().unwrap().code();
    assert_eq!(code(&[&missing]), Some(1));
    assert_eq!(code(&["--restore", &missing]), Some(1));
    assert_eq!(code(&["--nonsense"]), Some(2));
    let file = place.file("file", "");
    assert_eq!(code(&[&missing, &file]), Some(1));
    assert_eq!(place.in_the_bin(), [file]);
}

/// A yes to a question that could not be put is none.
#[cfg(not(target_os = "macos"))]
#[test]
#[serial]
fn purge_takes_no_answer_to_a_question_nobody_saw() {
    let place = Place::new();
    let file = place.file("file", "");
    assert_quiet(place.run(&[&file]));
    let (reader, mut writer) = std::io::pipe().unwrap();
    std::io::Write::write_all(&mut writer, b"y\ny\n").unwrap();
    let status = place.command(&["--purge", &file]).stdin(reader).stderr(nobody()).status().unwrap();
    assert_eq!(status.code(), Some(1));
    assert_eq!(place.in_the_bin(), [file]);
}

#[cfg(target_os = "macos")]
#[test]
#[serial]
fn macos_says_why_there_is_no_list_and_no_restore() {
    let place = Place::new();
    let file = place.file("file", "");
    assert_quiet(place.run(&[&file]));
    for flag in ["--list", "--restore", "--purge"] {
        let (code, answer, complaint) = place.run(&[flag, &file]);
        assert_eq!((code, answer.as_str()), (1, ""));
        assert!(complaint.contains("not there on macOS") && complaint.contains("Finder"), "{complaint}");
    }
    assert_eq!(place.in_the_bin(), [file]);
}

/// Each file of a package lies in its folder, so there are two.
#[test]
fn the_licence_is_that_of_the_library() {
    let read = |path: &str| fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(path)).unwrap();
    assert_eq!(read("LICENSE.txt"), read("../LICENSE.txt"));
}

#[test]
fn the_versions_are_the_same() {
    let library = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../Cargo.toml")).unwrap();
    assert!(library.contains(&format!("\nversion = \"{}\"\n", env!("CARGO_PKG_VERSION"))));
}
