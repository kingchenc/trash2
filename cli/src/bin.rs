//! What is done with the bin.

use std::{
    ffi::OsString,
    io::ErrorKind,
    path::{Path, PathBuf},
    time::SystemTime,
};

use trash2::{Error, TrashContext, TrashItem};

use crate::{text, Outcome, Request};

/// Something in the bin: where it was, and when it was put there, in seconds since the Unix epoch.
pub struct Entry {
    pub path: PathBuf,
    pub deleted: Option<i64>,
}

pub fn now() -> i64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |since| since.as_secs() as i64)
}

fn is_missing(path: &Path) -> bool {
    let missing = |kind| matches!(kind, ErrorKind::NotFound | ErrorKind::NotADirectory | ErrorKind::InvalidFilename);
    path.symlink_metadata().is_err_and(|error| missing(error.kind()))
}

fn not_there(path: &Path) -> String {
    let mut message = "there is no such file or folder".to_owned();
    // The shells of Windows leave that to the program.
    if cfg!(windows) && path.to_string_lossy().contains(['*', '?']) {
        message.push_str("; * and ? are not filled in, in PowerShell write (Get-Item ...)");
    }
    message
}

/// `.` and `..`, also at the end of a path. The library would take the folder that is meant, which
/// is hardly what somebody wants who writes `.*`.
fn is_dot(path: &Path) -> bool {
    let text = path.to_string_lossy();
    let name = text.trim_end_matches(std::path::is_separator).rsplit(std::path::is_separator).next();
    matches!(name, Some("." | ".."))
}

/// `/` or `C:\`, however it is written. The library refuses it too, and with it all of a call.
fn is_root(path: &Path) -> bool {
    std::path::absolute(path).is_ok_and(|path| path.parent().is_none())
}

#[cfg(windows)]
pub use trash2::Elevation;
#[cfg(not(windows))]
pub type Elevation = ();

/// `ask` says whether the user may be asked for administrator rights.
#[cfg(windows)]
fn context(_request: &Request, ask: bool, elevation: Elevation) -> TrashContext {
    let context = TrashContext::new();
    if ask {
        context.ask_for_elevation(elevation)
    } else {
        context
    }
}

#[cfg(target_os = "macos")]
fn context(_request: &Request, _ask: bool, (): Elevation) -> TrashContext {
    let mut context = TrashContext::new();
    // It needs no permission, and works where no Finder runs, over SSH for one.
    trash2::macos::TrashContextExtMacos::set_delete_method(&mut context, trash2::macos::DeleteMethod::NsFileManager);
    context
}

#[cfg(not(any(windows, target_os = "macos")))]
fn context(request: &Request, _ask: bool, (): Elevation) -> TrashContext {
    TrashContext::new().home_trash_only(request.home_trash)
}

/// Whether it was refused for want of rights: `COPYENGINE_E_REQUIRES_ELEVATION`,
/// `COPYENGINE_E_ACCESS_DENIED_SRC` or `E_ACCESSDENIED`.
fn needs_rights(error: &Error) -> bool {
    cfg!(windows)
        && matches!(error, Error::Os { code, .. } if [0x8027_0002, 0x8027_0021, 0x8007_0005].contains(&(*code as u32)))
}

type Answers = Vec<Result<Option<TrashItem>, Error>>;

/// Has `call` trash all the paths, with one question for administrator rights at the most. `call`
/// is told whether it may ask.
fn with_one_question(
    paths: &[&PathBuf],
    ask: bool,
    call: impl Fn(&[&PathBuf], bool) -> Result<Answers, Error>,
) -> Answers {
    if let Ok(answers) = call(paths, ask) {
        return answers;
    }
    // One path that the library cannot take keeps all of a call where they are. So each goes for
    // itself, and nobody is asked yet.
    let alone = |path: &&PathBuf| call(&[path], false)?.pop().expect("there is an answer for each path");
    let mut answers: Answers = paths.iter().map(alone).collect();
    let refused: Vec<_> = (0..paths.len()).filter(|&index| answers[index].as_ref().is_err_and(needs_rights)).collect();
    if ask && !refused.is_empty() {
        // The library took each of them a moment ago, so it takes them together.
        let again: Vec<_> = refused.iter().map(|&index| paths[index]).collect();
        if let Ok(again) = call(&again, true) {
            refused.into_iter().zip(again).for_each(|(index, answer)| answers[index] = answer);
        }
    }
    answers
}

pub fn trash(paths: Vec<PathBuf>, request: &Request, elevation: Elevation) -> Vec<Outcome> {
    // Looked at before the first is moved, so that the order of the answers is that of the paths.
    let refusals: Vec<_> = paths
        .iter()
        .map(|path| match path {
            path if path.as_os_str().is_empty() => Some("an empty name".to_owned()),
            path if is_dot(path) => Some("is refused: name the folder itself".to_owned()),
            path if is_root(path) => Some("is a whole drive".to_owned()),
            path if is_missing(path) => Some(not_there(path)),
            _ => None,
        })
        .collect();
    let taken: Vec<_> =
        paths.iter().zip(&refusals).filter(|(_, refusal)| refusal.is_none()).map(|(path, _)| path).collect();
    let call = |paths: &[&PathBuf], ask: bool| context(request, ask, elevation).delete_all_with_info(paths);
    let mut answers = with_one_question(&taken, request.elevate, call).into_iter();

    let mut outcomes = Vec::with_capacity(paths.len());
    for (path, refusal) in paths.into_iter().zip(refusals) {
        let error = refusal.or_else(|| {
            let error = answers.next().expect("there is an answer for each path").err()?;
            // Given twice, or gone meanwhile.
            if is_missing(&path) {
                return Some(not_there(&path));
            }
            let hint = if needs_rights(&error) && !request.elevate { "; --elevate asks for the rights" } else { "" };
            Some(describe(error) + hint)
        });
        if request.force && error.is_some() && !path.as_os_str().is_empty() && is_missing(&path) {
            continue;
        }
        outcomes.push(Outcome { path, error });
    }
    outcomes
}

/// Why something did not work, in words for the person at the terminal.
fn describe(error: Error) -> String {
    let words = match error {
        Error::Unknown { description } | Error::Os { description, .. } => description,
        #[cfg(all(unix, not(target_os = "macos")))]
        Error::FileSystem { path, source } => format!("{}: {source}", path.display()),
        Error::TargetedRoot => "is a whole drive".to_owned(),
        Error::CouldNotAccess { target } => format!("{target} cannot be reached"),
        Error::CanonicalizePath { original } => format!("{} cannot be reached", original.display()),
        Error::ConvertOsString { .. } => "its name is no text".to_owned(),
        Error::RestoreCollision { .. } => "something else is there by now, so it stays in the bin".to_owned(),
        #[allow(unreachable_patterns)]
        other => other.to_string(),
    };
    text::clean(words.trim())
}

#[cfg(target_os = "macos")]
mod items {
    //! The library restores what it trashed itself, by the item it got then. That is gone when the
    //! program ends.

    use super::*;

    const WHY: &str = "is not there on macOS, which has no function that tells what is in its bin";

    pub fn list(_words: &[OsString]) -> Result<Vec<Entry>, String> {
        Err(format!("--list {WHY}: Finder shows it"))
    }

    fn refuse(paths: Vec<PathBuf>, why: &str) -> Vec<Outcome> {
        paths.into_iter().map(|path| Outcome { path, error: Some(why.to_owned()) }).collect()
    }

    pub fn restore(paths: Vec<PathBuf>) -> Vec<Outcome> {
        refuse(paths, &format!("--restore {WHY}: drag it out of the bin in Finder"))
    }

    pub fn purge(paths: Vec<PathBuf>, _yes: bool) -> Vec<Outcome> {
        refuse(paths, &format!("--purge {WHY}: use Finder"))
    }
}

#[cfg(not(target_os = "macos"))]
mod items {
    use std::io::{self, Write};

    use trash2::os_limited::{self, purge_all, restore_all};

    use super::*;

    /// `None` where the bin does not say it.
    fn time(item: &TrashItem) -> Option<i64> {
        (item.time_deleted >= 0).then_some(item.time_deleted)
    }

    pub fn list(words: &[OsString]) -> Result<Vec<Entry>, String> {
        let words: Vec<_> = words.iter().map(|word| word.to_string_lossy().to_lowercase()).collect();
        let items = os_limited::list().map_err(describe)?;
        let entries = items.iter().map(|item| Entry { path: item.original_path(), deleted: time(item) });
        let mut entries: Vec<_> = entries
            .filter(|entry| {
                let path = entry.path.to_string_lossy().to_lowercase();
                words.iter().all(|word| path.contains(word))
            })
            .collect();
        entries.sort_by(|a, b| b.deleted.cmp(&a.deleted).then_with(|| a.path.cmp(&b.path)));
        Ok(entries)
    }

    /// Runs `action` for what was last trashed from each path.
    fn for_each(paths: Vec<PathBuf>, mut action: impl FnMut(TrashItem, usize) -> Result<(), String>) -> Vec<Outcome> {
        let mut items = match os_limited::list() {
            Ok(items) => items,
            Err(error) => {
                let error = describe(error);
                return paths.into_iter().map(|path| Outcome { path, error: Some(error.clone()) }).collect();
            }
        };
        let outcome = |path: PathBuf| {
            let done = take_newest(&mut items, &path).and_then(|(item, others)| action(item, others));
            Outcome { path, error: done.err() }
        };
        paths.into_iter().map(outcome).collect()
    }

    pub fn restore(paths: Vec<PathBuf>) -> Vec<Outcome> {
        for_each(paths, |item, _others| restore_all([item]).map_err(describe))
    }

    pub fn purge(paths: Vec<PathBuf>, yes: bool) -> Vec<Outcome> {
        for_each(paths, |item, others| {
            if !yes && !confirmed(&item, others) {
                return Err("stays in the bin".to_owned());
            }
            purge_all([item]).map_err(describe)
        })
    }

    fn confirmed(item: &TrashItem, others: usize) -> bool {
        let older = match others {
            0 => String::new(),
            _ => format!(", {others} older from there will stay"),
        };
        let (path, age) = (text::path(&item.original_path()), text::age(time(item), now()));
        let question = format!("Delete for good: {path} (put into the bin {age}{older})? [y/N] ");
        let mut terminal = io::stderr();
        // A question that nobody can have read has no answer.
        if terminal.write_all(question.as_bytes()).and_then(|()| terminal.flush()).is_err() {
            return false;
        }
        let mut answer = String::new();
        // No answer is a no.
        io::stdin().read_line(&mut answer).is_ok() && matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes")
    }

    /// Takes the item that was last trashed from `path` out of `items`, and says how many more are
    /// from there.
    pub(super) fn take_newest(items: &mut Vec<TrashItem>, path: &Path) -> Result<(TrashItem, usize), String> {
        let spellings = spellings(path);
        let find = |is_it: fn(&Path, &Path) -> bool| -> Vec<_> {
            let is_from_there = |item: &TrashItem| {
                let original = item.original_path();
                spellings.iter().any(|spelling| is_it(spelling, &original))
            };
            (0..items.len()).filter(|&index| is_from_there(&items[index])).collect()
        };
        // Written just so it is meant, where a folder tells `A` and `a` apart too.
        let mut from_there = find(|a, b| a == b);
        if from_there.is_empty() {
            from_there = find(is_one_name);
        }
        from_there.sort_by_key(|&index| order(&items[index]));
        let newest = from_there.pop().ok_or("nothing from there is in the bin")?;
        if from_there.last().is_some_and(|&other| order(&items[other]) == order(&items[newest])) {
            return Err("two from there were trashed at the same time, so it cannot be told which was the last; \
                        choose in the bin itself"
                .to_owned());
        }
        Ok((items.remove(newest), from_there.len()))
    }

    /// By the time of deletion. On Linux and BSD the bin notes that in whole seconds, but the file
    /// it is noted in is written just then.
    fn order(item: &TrashItem) -> (i64, Option<SystemTime>) {
        let written =
            if cfg!(unix) { Path::new(&item.id).metadata().and_then(|info| info.modified()).ok() } else { None };
        (item.time_deleted, written)
    }

    /// How the bin can have noted a path: as it is written, and with the links in its folders
    /// resolved. The folders themselves can be gone by now.
    fn spellings(path: &Path) -> Vec<PathBuf> {
        let Ok(absolute) = std::path::absolute(path) else { return Vec::new() };
        let resolved = absolute.ancestors().skip(1).find_map(|folder| {
            let rest = absolute.strip_prefix(folder).ok()?;
            Some(ordinary(folder.canonicalize().ok()?).join(rest))
        });
        let mut spellings = vec![absolute];
        spellings.extend(resolved);
        spellings
    }

    /// Windows writes a resolved path as `\\?\C:\folder` or `\\?\UNC\server\share`, and the bin does not.
    #[cfg(windows)]
    fn ordinary(path: PathBuf) -> PathBuf {
        use std::path::{Component, Prefix};

        let mut components = path.components();
        let Some(Component::Prefix(prefix)) = components.next() else { return path };
        let start = match prefix.kind() {
            Prefix::VerbatimDisk(drive) => format!("{}:", char::from(drive)).into(),
            Prefix::VerbatimUNC(server, share) => {
                let mut start = OsString::from(r"\\");
                start.push(server);
                start.push(r"\");
                start.push(share);
                start
            }
            _ => return path,
        };
        let mut ordinary = PathBuf::from(start);
        ordinary.extend(components);
        ordinary
    }

    #[cfg(not(windows))]
    fn ordinary(path: PathBuf) -> PathBuf {
        path
    }

    /// Whether Windows takes two paths for one, as it does with `A` and `a`. It has a table of its own
    /// for that, by which other letters are not one that are for people: the sign for Kelvin and `k`.
    #[cfg(windows)]
    fn is_one_name(a: &Path, b: &Path) -> bool {
        use std::os::windows::ffi::OsStrExt;

        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn CompareStringOrdinal(
                a: *const u16,
                a_length: i32,
                b: *const u16,
                b_length: i32,
                ignore_case: i32,
            ) -> i32;
        }
        const EQUAL: i32 = 2;

        // By its parts, so that it has the same separators and none at its end.
        let units = |path: &Path| path.components().collect::<PathBuf>().as_os_str().encode_wide().collect::<Vec<_>>();
        let (a, b) = (units(a), units(b));
        let (Ok(a_length), Ok(b_length)) = (a.len().try_into(), b.len().try_into()) else { return false };
        // SAFETY: Both are as long as is said.
        unsafe { CompareStringOrdinal(a.as_ptr(), a_length, b.as_ptr(), b_length, 1) == EQUAL }
    }

    #[cfg(not(windows))]
    fn is_one_name(a: &Path, b: &Path) -> bool {
        a == b
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn item(id: &str, path: &Path, time_deleted: i64) -> TrashItem {
            let (name, parent) = (path.file_name().unwrap().into(), path.parent().unwrap().into());
            TrashItem { id: id.into(), name, original_parent: parent, time_deleted }
        }

        #[test]
        fn the_newest_from_a_path_is_taken() {
            let dir = std::env::current_dir().unwrap();
            let (a, b) = (dir.join("a"), dir.join("b"));
            let mut items = vec![item("1", &a, 5), item("2", &b, 9), item("3", &a, 7), item("4", &a, -1)];
            let mut take = |path: &Path| take_newest(&mut items, path).map(|(item, others)| (item.id, others));
            assert_eq!(take(Path::new("./a")), Ok(("3".into(), 2)));
            assert_eq!(take(&a), Ok(("1".into(), 1)));
            assert_eq!(take(&a), Ok(("4".into(), 0)));
            assert!(take(&a).unwrap_err().contains("nothing from there"));
            assert_eq!(take(Path::new("b/")), Ok(("2".into(), 0)));
        }

        #[test]
        fn none_is_taken_if_the_last_cannot_be_told() {
            let path = std::env::current_dir().unwrap().join("a");
            let mut items = vec![item("1", &path, 5), item("2", &path, 7), item("3", &path, 7)];
            assert!(take_newest(&mut items, &path).unwrap_err().contains("same time"));
            assert_eq!(items.len(), 3);
        }

        #[cfg(windows)]
        #[test]
        fn paths_are_compared_as_windows_does() {
            assert_eq!(ordinary(r"\\?\C:\a\b".into()), Path::new(r"C:\a\b"));
            assert_eq!(ordinary(r"\\?\UNC\server\share\a".into()), Path::new(r"\\server\share\a"));
            let is_one = |a: &str, b: &str| is_one_name(Path::new(a), Path::new(b));
            assert!(is_one(r"C:\Ä\b", r"c:\ä\B"));
            assert!(is_one(r"C:\a\b\", "c:/A/B"));
            assert!(!is_one(r"C:\a", r"C:\b"));
            assert!(!is_one(r"C:\a", r"C:\a\a"));
            assert!(!is_one("C:\\k.txt", "C:\\\u{212a}.txt"));
            assert!(!is_one("C:\\ß", "C:\\ss"));
            // Halves of pairs, which are no text, are not one because they cannot be shown.
            use std::os::windows::ffi::OsStringExt;
            let half = |unit: u16| PathBuf::from(OsString::from_wide(&[0x43, 0x3a, 0x5c, unit]));
            assert!(!is_one_name(&half(0xd800), &half(0xd801)));
            assert!(is_one_name(&half(0xd800), &half(0xd800)));
        }

        #[cfg(windows)]
        #[test]
        fn a_name_written_just_so_goes_before_one_in_another_case() {
            let dir = std::env::current_dir().unwrap();
            let mut items = vec![item("1", &dir.join("a"), 5), item("2", &dir.join("A"), 9)];
            let mut take =
                |path: &str| take_newest(&mut items, Path::new(path)).map(|(item, others)| (item.id, others));
            assert_eq!(take("a"), Ok(("1".into(), 0)));
            assert_eq!(take("a"), Ok(("2".into(), 0)));
        }
    }
}

pub use items::{list, purge, restore};

#[cfg(test)]
mod tests {
    use super::*;

    /// The library as it is here: a path that ends in a dot it cannot take, one with `admin` in it
    /// needs the rights, and it notes for what it was called.
    #[cfg(windows)]
    #[test]
    fn there_is_one_question_whatever_else_is_wrong() {
        let run = |names: &[&str], ask: bool| {
            let paths: Vec<_> = names.iter().map(PathBuf::from).collect();
            let questions = std::cell::RefCell::new(Vec::new());
            let call = |paths: &[&PathBuf], ask: bool| {
                let names: Vec<_> = paths.iter().map(|path| path.to_str().unwrap().to_owned()).collect();
                if names.iter().any(|name| name.ends_with('.')) {
                    return Err(Error::Unknown { description: "cannot be taken".to_owned() });
                }
                let needs = |name: &String| name.contains("admin");
                if ask && names.iter().any(needs) {
                    questions.borrow_mut().push(names.iter().filter(|name| needs(name)).cloned().collect::<Vec<_>>());
                }
                let refused = || Error::Os { code: 0x8027_0021_u32 as i32, description: "refused".to_owned() };
                Ok(names.iter().map(|name| if needs(name) && !ask { Err(refused()) } else { Ok(None) }).collect())
            };
            let answers = with_one_question(&paths.iter().collect::<Vec<_>>(), ask, call);
            (answers.iter().map(Result::is_ok).collect::<Vec<_>>(), questions.into_inner())
        };
        let one = |names: &[&str]| vec![names.iter().map(|name| name.to_string()).collect::<Vec<_>>()];
        assert_eq!(run(&["a", "admin1", "admin2"], true), (vec![true; 3], one(&["admin1", "admin2"])));
        let mixed = ["admin1", "a", "bad.", "admin2", "admin3"];
        assert_eq!(run(&mixed, true), (vec![true, true, false, true, true], one(&["admin1", "admin2", "admin3"])));
        assert_eq!(run(&mixed, false), (vec![false, true, false, false, false], vec![]));
        assert_eq!(run(&["a", "bad."], true), (vec![true, false], vec![]));
    }

    /// Asked of the function alone: no test hands a drive to the program.
    #[test]
    fn a_whole_drive_is_known_in_every_spelling() {
        let roots =
            if cfg!(windows) { &[r"C:\", "C:/", r"\", r"C:\.\", r"\\server\share\"][..] } else { &["/", "//", "/./"] };
        for root in roots {
            assert!(is_root(Path::new(root)), "{root}");
        }
        let others = if cfg!(windows) { &[r"C:\a", "a", r"\\server\share\a"][..] } else { &["/a", "a", "/a/"] };
        for other in others {
            assert!(!is_root(Path::new(other)), "{other}");
        }
    }

    #[test]
    fn dots_are_known_in_every_spelling() {
        for dot in [".", "..", "./", "a/.", "a/..", "a/../", "a/.//"] {
            assert!(is_dot(Path::new(dot)), "{dot}");
        }
        for name in ["", "a", ".a", "..a", "a.", "./a", "../a", "a/b"] {
            assert!(!is_dot(Path::new(name)), "{name}");
        }
    }
}
