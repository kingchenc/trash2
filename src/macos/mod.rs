use std::{
    borrow::Cow,
    ffi::{CStr, CString, OsStr},
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
    process::Command,
    ptr::NonNull,
    time::SystemTime,
};

use log::{trace, warn};
use objc2::{msg_send, rc::Retained, ClassType};
use objc2_foundation::{NSFileManager, NSURL};

use crate::{into_unknown, Error, TrashContext, TrashItem, Trashed};

mod items;
pub(crate) use items::{metadata, purge_all, restore_all};

#[derive(Copy, Clone, Debug)]
/// There are 2 ways to trash files: via the ≝Finder app or via the OS NsFileManager call
///
///   | <br>Feature            |≝<br>Finder     |<br>NsFileManager |
///   |:-----------------------|:--------------:|:----------------:|
///   |Undo via "Put back"     | ✓              | ✗                |
///   |Speed                   | ✗<br>Slower    | ✓<br>Faster      |
///   |No sound                | ✗              | ✓                |
///   |No extra permissions    | ✗              | ✓                |
///
pub enum DeleteMethod {
    /// Use an `osascript`, asking the Finder application to delete the files.
    ///
    /// - Might ask the user to give additional permissions to the app
    /// - Produces the sound that Finder usually makes when deleting a file
    /// - Shows the "Put Back" option in the context menu, when using the Finder application
    /// - Requires paths to be valid UTF-8
    ///
    /// This is the default.
    Finder,

    /// Use `trashItemAtURL` from the `NSFileManager` object to delete the files.
    ///
    /// - Somewhat faster than the `Finder` method
    /// - Does *not* require additional permissions
    /// - Does *not* produce the sound that Finder usually makes when deleting a file
    /// - Does *not* show the "Put Back" option on some systems (the file may be restored by for
    ///   example dragging out from the Trash folder). This is a macOS bug. Read more about it
    ///   at:
    ///   - <https://github.com/sindresorhus/macos-trash/issues/4>
    ///   - <https://github.com/Byron/trash-rs/issues/14>
    NsFileManager,
}
impl DeleteMethod {
    /// Returns `DeleteMethod::Finder`
    pub const fn new() -> Self {
        DeleteMethod::Finder
    }
}
impl Default for DeleteMethod {
    fn default() -> Self {
        Self::new()
    }
}
#[derive(Clone, Default, Debug)]
pub struct PlatformTrashContext {
    delete_method: DeleteMethod,
}
impl PlatformTrashContext {
    pub const fn new() -> Self {
        Self { delete_method: DeleteMethod::new() }
    }
}
pub trait TrashContextExtMacos {
    fn set_delete_method(&mut self, method: DeleteMethod);
    fn delete_method(&self) -> DeleteMethod;
}
impl TrashContextExtMacos for TrashContext {
    fn set_delete_method(&mut self, method: DeleteMethod) {
        self.platform_specific.delete_method = method;
    }
    fn delete_method(&self) -> DeleteMethod {
        self.platform_specific.delete_method
    }
}
impl TrashContext {
    pub(crate) fn delete_all_canonicalized(&self, full_paths: Vec<PathBuf>) -> Result<(), Error> {
        match self.platform_specific.delete_method {
            DeleteMethod::Finder => delete_using_finder(&full_paths),
            DeleteMethod::NsFileManager => delete_using_file_mgr(&full_paths),
        }
    }

    pub(crate) fn delete_all_canonicalized_with_info(&self, full_paths: Vec<PathBuf>) -> Result<Vec<Trashed>, Error> {
        let originals = full_paths.into_iter().map(Original::new).collect::<Vec<_>>();
        match self.platform_specific.delete_method {
            DeleteMethod::Finder => delete_using_finder_with_info(&originals),
            DeleteMethod::NsFileManager => delete_using_file_mgr_with_info(&originals),
        }
    }
}

/// A file before it is trashed. It stays the same file in the trash, under whatever name.
struct Original {
    path: PathBuf,
    /// Its device and inode, if it was there.
    file: Option<(u64, u64)>,
}

impl Original {
    fn new(path: PathBuf) -> Self {
        let file = path.symlink_metadata().ok().map(|metadata| (metadata.dev(), metadata.ino()));
        Self { path, file }
    }

    fn has_gone(&self) -> bool {
        let is_missing = |error: std::io::Error| error.kind() == std::io::ErrorKind::NotFound;
        self.file.is_some() && self.path.symlink_metadata().is_err_and(is_missing)
    }

    /// The item at `in_trash`, unless another file is there. To look at it can be forbidden to
    /// us; then the word of the system counts.
    fn trashed_as(&self, in_trash: PathBuf) -> Option<TrashItem> {
        if in_trash.symlink_metadata().is_ok_and(|metadata| Some((metadata.dev(), metadata.ino())) != self.file) {
            warn!("{:?} is said to be {in_trash:?}, which is another file", self.path);
            return None;
        }
        let time_deleted = items::time_added(&in_trash).ok().flatten().unwrap_or_else(|| {
            let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
            now.map_or(-1, |since| since.as_secs() as i64)
        });
        Some(TrashItem {
            id: in_trash.into(),
            name: self.path.file_name().unwrap_or_default().to_owned(),
            original_parent: self.path.parent().unwrap_or(Path::new("/")).to_owned(),
            time_deleted,
        })
    }
}

fn delete_using_file_mgr_with_info(originals: &[Original]) -> Result<Vec<Trashed>, Error> {
    // Reject an unrepresentable path before trashing any item in the batch.
    let urls = originals.iter().map(|original| file_manager_url(&original.path)).collect::<Result<Vec<_>, _>>()?;
    let file_mgr = NSFileManager::defaultManager();
    let trash = |(original, url): (&Original, Retained<NSURL>)| {
        let mut in_trash = None;
        match file_mgr.trashItemAtURL_resultingItemURL_error(&url, Some(&mut in_trash)) {
            Ok(()) => Ok(in_trash.and_then(|url| url_path(&url)).and_then(|path| original.trashed_as(path))),
            Err(err) => Err(Error::Unknown {
                description: format!("While deleting '{:?}', `trashItemAtURL` failed: {err}", original.path),
            }),
        }
    };
    Ok(originals.iter().zip(urls).map(trash).collect())
}

/// The path of a file URL, byte for byte.
fn url_path(url: &NSURL) -> Option<PathBuf> {
    let mut path = vec![0u8; 4096];
    let buffer = NonNull::new(path.as_mut_ptr().cast()).unwrap();
    // SAFETY: `buffer` points to `path.len()` writable bytes.
    let ok = unsafe { url.getFileSystemRepresentation_maxLength(buffer, path.len()) };
    let path = CStr::from_bytes_until_nul(&path).ok().filter(|_| ok)?;
    Some(PathBuf::from(OsStr::from_bytes(path.to_bytes())))
}

fn delete_using_finder_with_info(originals: &[Original]) -> Result<Vec<Trashed>, Error> {
    if originals.is_empty() {
        return Ok(Vec::new());
    }
    let script = finder_script_with_info(originals)?;
    let result = Command::new("osascript").args(["-e", &script]).output().map_err(into_unknown)?;
    if !result.status.success() {
        // How far it came is not known, but a file that has gone was moved.
        let stderr = String::from_utf8_lossy(&result.stderr);
        let answer = |original: &Original| match original.has_gone() {
            true => Ok(None),
            false => Err(finder_error(result.status.code(), &stderr)),
        };
        return Ok(originals.iter().map(answer).collect());
    }
    let answers = String::from_utf8_lossy(&result.stdout);
    Ok(finder_answers(&answers, originals))
}

fn finder_error(code: Option<i32>, message: &str) -> Error {
    let description = format!("The AppleScript exited with error. stderr: {message}");
    match code {
        Some(code) => Error::Os { code, description },
        None => Error::Unknown { description },
    }
}

/// Ends each answer of the script. It hardly stands in a name.
const END_OF_ANSWER: char = '\u{1e}';

/// Deletes one item after the other. Answers a line with a `+` or a `-` for each, and then for
/// each its path in the trash, or the number of the error and its words.
fn finder_script_with_info(originals: &[Original]) -> Result<String, Error> {
    let posix_files = posix_files(originals.iter().map(|original| original.path.as_path()))?;
    Ok(format!(
        r#"set theMarks to ""
set theAnswers to ""
tell application "Finder"
    repeat with theFile in {{ {posix_files} }}
        try
            set theTrashed to delete (contents of theFile)
            set theMarks to theMarks & "+"
            try
                set theAnswers to theAnswers & POSIX path of (theTrashed as alias)
            end try
        on error theMessage number theNumber
            set theMarks to theMarks & "-"
            set theAnswers to theAnswers & theNumber & " " & theMessage
        end try
        set theAnswers to theAnswers & (character id {})
    end repeat
end tell
return theMarks & linefeed & theAnswers"#,
        END_OF_ANSWER as u32
    ))
}

fn finder_answers(answers: &str, originals: &[Original]) -> Vec<Trashed> {
    let (marks, answers) = answers.split_once('\n').unwrap_or((answers, ""));
    let mut answers: Vec<_> = answers.split(END_OF_ANSWER).collect();
    // Behind the last one comes the end of the line. If the count is another, a name holds the
    // sign that ends an answer, and none of them can be told for sure.
    answers.pop();
    if answers.len() != originals.len() {
        answers = vec![""; originals.len()];
    }
    let mut marks = marks.chars();
    let answer = |(original, answer): (&Original, &str)| match marks.next() {
        Some('+') if answer.is_empty() => Ok(None),
        // A folder has a slash at its end.
        Some('+') => Ok(original.trashed_as(PathBuf::from(answer.trim_end_matches('/')))),
        // Finder can give up waiting for something that is done all the same.
        _ if original.has_gone() => Ok(None),
        _ => {
            let (code, message) = answer.split_once(' ').unwrap_or(("", answer));
            Err(finder_error(code.parse().ok(), message))
        }
    };
    originals.iter().zip(answers).map(answer).collect()
}

fn delete_using_file_mgr<P: AsRef<Path>>(full_paths: &[P]) -> Result<(), Error> {
    trace!("Starting delete_using_file_mgr");
    // Reject an unrepresentable path before trashing any item in the batch.
    let urls = full_paths.iter().map(|path| file_manager_url(path.as_ref())).collect::<Result<Vec<_>, _>>()?;
    let file_mgr = NSFileManager::defaultManager();
    for (path, url) in full_paths.iter().zip(urls) {
        let path = path.as_ref();

        trace!("Calling trashItemAtURL");
        let res = file_mgr.trashItemAtURL_resultingItemURL_error(&url, None);
        trace!("Finished trashItemAtURL");

        if let Err(err) = res {
            return Err(Error::Unknown {
                description: format!("While deleting '{path:?}', `trashItemAtURL` failed: {err}"),
            });
        }
    }
    Ok(())
}

fn file_manager_url(path: &Path) -> Result<Retained<NSURL>, Error> {
    let bytes = CString::new(path.as_os_str().as_bytes()).map_err(|_| nul_in_path(path))?;
    // A URL can preserve bytes that its text `path` property cannot represent. Never substitute
    // text such as `%80` for a raw byte: that would name a different file on some file systems.
    // Do not append a directory separator to a symlink that points to a directory.
    let is_dir = path.symlink_metadata().is_ok_and(|metadata| metadata.is_dir());
    file_url_from_bytes(&bytes, is_dir).filter(|url| url_preserves_path(url, &bytes)).ok_or_else(|| Error::Unknown {
        description: format!("Foundation could not represent {path:?} as a file URL without changing its bytes"),
    })
}

fn file_url_from_bytes(path: &CStr, is_dir: bool) -> Option<Retained<NSURL>> {
    // Accept a nil result: the generated binding assumes a path in canonical UTF-8.
    // SAFETY: `path` is a NUL-terminated C string that remains valid throughout the call.
    unsafe {
        msg_send![NSURL::class(), fileURLWithFileSystemRepresentation: path.as_ptr(), isDirectory: is_dir, relativeToURL: None::<&NSURL>]
    }
}

fn url_preserves_path(url: &NSURL, path: &CStr) -> bool {
    // Leave room for a directory URL's trailing slash, even though it is stripped on output.
    let mut round_trip = vec![0u8; path.to_bytes_with_nul().len() + 1];
    let buffer = NonNull::new(round_trip.as_mut_ptr().cast()).unwrap();
    // SAFETY: `buffer` points to `round_trip.len()` writable bytes.
    let ok = unsafe { url.getFileSystemRepresentation_maxLength(buffer, round_trip.len()) };
    ok && CStr::from_bytes_until_nul(&round_trip).is_ok_and(|bytes| bytes == path)
}

fn nul_in_path(path: &Path) -> Error {
    Error::Unknown { description: format!("Path {path:?} contains a NUL byte") }
}

fn delete_using_finder<P: AsRef<Path>>(full_paths: &[P]) -> Result<(), Error> {
    let script = finder_script(full_paths)?;
    let result = Command::new("osascript").args(["-e", &script]).output().map_err(into_unknown)?;
    if !result.status.success() {
        let stderr = String::from_utf8_lossy(&result.stderr);
        match result.status.code() {
            None => {
                return Err(Error::Unknown {
                    description: format!("The AppleScript exited with error. stderr: {}", stderr),
                })
            }

            Some(code) => {
                return Err(Error::Os {
                    code,
                    description: format!("The AppleScript exited with error. stderr: {}", stderr),
                })
            }
        };
    }
    Ok(())
}

fn finder_script<P: AsRef<Path>>(full_paths: &[P]) -> Result<String, Error> {
    let posix_files = posix_files(full_paths.iter().map(AsRef::as_ref))?;
    Ok(format!("tell application \"Finder\" to delete {{ {posix_files} }}"))
}

fn posix_files<'a>(full_paths: impl Iterator<Item = &'a Path>) -> Result<String, Error> {
    let posix_files = full_paths
        .map(|path| {
            let text = path.to_str().ok_or_else(|| Error::ConvertOsString { original: path.as_os_str().to_owned() })?;
            if text.contains('\0') {
                return Err(nul_in_path(path));
            }
            Ok(format!(r#"POSIX file "{}""#, esc_quote(text)))
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(posix_files.join(", "))
}

/// Escapes `"` or `\` with `\` for use in AppleScript text
fn esc_quote(s: &str) -> Cow<'_, str> {
    if s.contains(['"', '\\']) {
        let mut r = String::with_capacity(s.len());
        let chars = s.chars();
        for c in chars {
            match c {
                '"' | '\\' => {
                    r.push('\\');
                    r.push(c);
                } // escapes quote/escape char
                _ => {
                    r.push(c);
                } // no escape required
            }
        }
        Cow::Owned(r)
    } else {
        Cow::Borrowed(s)
    }
}

#[cfg(test)]
mod tests;
