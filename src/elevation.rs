//! Files that only an administrator may move: the program is started once more, with the rights,
//! and does it there.
//!
//! Not by the Shell. Of its own ways only `IFileOperation` can ask for the rights, and that
//! deletes for good what is too large for the Recycle Bin, though it tells its sink that it
//! recycles. The second start uses `ITransferSource::RecycleItem` like the first, which never
//! deletes.
//!
//! What the two say to each other, and what they do not believe:
//!
//! - The first start gives the second, on its command line, the paths and for each the volume and
//!   the number of the file. The second holds every folder on the way open, so that none can be
//!   swapped, and compares before and after the move.
//! - The second answers through a pipe with a random name, which only this user can open. Each
//!   side asks the system which process is at the other end. The first believes no answer: it
//!   looks for the file itself.

use std::{
    ffi::{OsStr, OsString},
    fs::File,
    io::{self, Write},
    mem::size_of,
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::{Component, Path, PathBuf, Prefix},
};

use windows::{
    core::{Result, HRESULT, PCWSTR, PWSTR},
    Win32::{
        Foundation::*,
        Security::{Authorization::*, *},
        Storage::FileSystem::*,
        System::{Com::CoCreateGuid, Pipes::*, StationsAndDesktops::*, Threading::*, IO::*},
        UI::Shell::*,
    },
};

use super::{
    describe_item_failure, ensure_com_initialized, get_display_name, recycle, recycle_bin, recycled_item, shell_item,
    to_shell_parsing_name, to_wide_path, wstr_to_os_string,
};
use crate::{Error, TrashContext, Trashed};

/// The proof that the program begins with [`Elevation::at_start`], and with that the key to
/// [`TrashContext::ask_for_elevation`].
///
/// # What it is for
///
/// Windows gives administrator rights to a whole program and only when that starts. So if a file
/// needs them, the program is started a second time, with the rights, moves the file into the
/// Recycle Bin and ends. That second start has to be told apart from an ordinary one before
/// anything else happens, by the first line of `main`:
///
/// ```no_run
/// use trash2::{Elevation, TrashContext};
///
/// fn main() {
///     let elevation = Elevation::at_start();
///
///     let trash = TrashContext::new().ask_for_elevation(elevation);
///     trash.delete(r"C:\Users\Public\left-by-an-installer.txt").unwrap();
/// }
/// ```
///
/// In an ordinary start the line does nothing. In the second one it does the work and ends the
/// program: nothing after it runs with the rights.
///
/// # What the user sees
///
/// The question of Windows whether *this program* may make changes to the device, with its name
/// and, if it is signed, who made it. It comes once for all files of a call, and only if one of
/// them was refused without the rights. Somebody who runs the program as administrator already is
/// never asked.
// The example is about where in `main` it has to be.
#[allow(clippy::needless_doctest_main)]
#[derive(Clone, Copy, Debug)]
pub struct Elevation {
    _by_at_start_alone: (),
}

impl Elevation {
    /// To be called first of all in `main`, before threads, windows or anything read from the
    /// command line. See [`Elevation`].
    #[must_use = "it is what `TrashContext::ask_for_elevation` asks for"]
    pub fn at_start() -> Self {
        let mut arguments = std::env::args_os().skip(1);
        if arguments.next().is_some_and(|first| first == MARK) {
            std::process::exit(second_start(&arguments.collect::<Vec<_>>()));
        }
        Self { _by_at_start_alone: () }
    }
}

impl TrashContext {
    /// Windows, with the feature `elevation`: has Windows ask the user for administrator rights
    /// where a file cannot be moved into the Recycle Bin without them. See [`Elevation`] for what
    /// that needs and what the user sees.
    ///
    /// Without it, which is how it begins, nobody is ever asked, and such a file is an error.
    ///
    /// - Every file goes the ordinary way first. The user is asked only for those that were refused
    ///   there for want of rights, once for all of them.
    /// - Nothing is deleted for good. What is too large for the Recycle Bin, or lies where there is
    ///   none, is an error with the rights as well.
    /// - If the user says no, the error is [`Error::Os`] with the code `0x800704C7`
    ///   (`ERROR_CANCELLED`), and the files stay.
    /// - It has to be an account with administrator rights of its own. With the password of another
    ///   one the file would go into the bin of that account, so this is refused before anybody is
    ///   asked.
    /// - Only files on drives of this computer: the second start does not see the network drives of
    ///   the first.
    /// - [`TrashContext::delete_with_info`] gives the item as ever, and it is listed. But the file
    ///   keeps its own rights: to restore it, the program needs those of an administrator, and nobody
    ///   is asked for them there. To delete it for good it needs none, as the bin belongs to the
    ///   user; only a folder with something in it that needs them is refused.
    /// - A program that an administrator starts from Git Bash has the rights to save and restore files
    ///   switched on, and with them Windows lets it past every access list, here and in the ordinary
    ///   way.
    /// - What is [protected](TrashContext::protect_paths) is looked at before the user is asked,
    ///   and not again after the answer.
    pub const fn ask_for_elevation(mut self, _elevation: Elevation) -> Self {
        self.platform_specific.elevation = true;
        self
    }
}

/// The first argument of the second start. What follows: the pipe, the process of the first start,
/// the account, and for each file a [`Task`].
const MARK: &str = "--trash2-second-start-as-administrator";

/// The command line of a process ends at 32,767 characters.
const LONGEST_COMMAND_LINE: usize = 30_000;

/// How the second start ends if it could not begin. Nothing was moved then.
const NOT_UNDERSTOOD: i32 = 20;
const OTHER_ACCOUNT: i32 = 21;
const NO_WAY_TO_ANSWER: i32 = 22;

/// Which file it is, whatever its path: the volume and its number there.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct FileKey {
    volume: u64,
    file: u128,
}

impl FileKey {
    fn of(file: &File) -> Result<Self> {
        let info: FILE_ID_INFO = information(file, FileIdInfo)?;
        Ok(Self { volume: info.VolumeSerialNumber, file: u128::from_le_bytes(info.FileId.Identifier) })
    }

    /// Of what is at `path` itself, and not of what that leads to.
    fn at(path: &Path) -> Result<Self> {
        Self::of(&open(path, FILE_READ_ATTRIBUTES.0, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)?)
    }
}

/// Opens a file or folder itself, also a link.
fn open(path: &Path, access: u32, share: FILE_SHARE_MODE) -> io::Result<File> {
    let flags = FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT;
    File::options().access_mode(access).share_mode(share.0).custom_flags(flags.0).open(verbatim(path))
}

/// Of any length.
fn verbatim(path: &Path) -> OsString {
    let mut verbatim = OsString::from(r"\\?\");
    verbatim.push(path);
    verbatim
}

fn information<T: Default>(file: &File, class: FILE_INFO_BY_HANDLE_CLASS) -> Result<T> {
    let mut info = T::default();
    // SAFETY: `info` is plain data of the size that is said.
    unsafe {
        let handle = HANDLE(file.as_raw_handle());
        GetFileInformationByHandleEx(handle, class, (&raw mut info).cast(), size_of::<T>() as u32)?;
    }
    Ok(info)
}

/// Whether it is a folder, and no link to one. Folders of a cloud drive are marked too, but lead
/// nowhere else.
fn is_real_folder(file: &File) -> Result<bool> {
    const LEADS_ELSEWHERE: u32 = 0x2000_0000;

    let info: FILE_ATTRIBUTE_TAG_INFO = information(file, FileAttributeTagInfo)?;
    let is = |attribute: FILE_FLAGS_AND_ATTRIBUTES| info.FileAttributes & attribute.0 != 0;
    let is_link = is(FILE_ATTRIBUTE_REPARSE_POINT) && info.ReparseTag & LEADS_ELSEWHERE != 0;
    Ok(is(FILE_ATTRIBUTE_DIRECTORY) && !is_link)
}

fn final_path(file: &File) -> Result<PathBuf> {
    let mut path = vec![0; 32_768];
    let handle = HANDLE(file.as_raw_handle());
    // SAFETY: The handle is open.
    let length = unsafe { GetFinalPathNameByHandleW(handle, &mut path, FILE_NAME_NORMALIZED) } as usize;
    if length == 0 || length > path.len() {
        return Err(windows::core::Error::from_thread());
    }
    Ok(OsString::from_wide(&path[..length]).into())
}

/// One file that the second start is to move.
#[derive(Clone, PartialEq, Debug)]
struct Task {
    key: FileKey,
    /// Whole, on a drive of this computer, in its ordinary form and without a link in it.
    path: PathBuf,
}

impl Task {
    /// For a canonical path. If it cannot be one, the answer is why.
    fn new(canonical: &Path) -> std::result::Result<Self, &'static str> {
        let path = to_shell_parsing_name(canonical).map(PathBuf::from).map_err(|_| "its path cannot be passed on")?;
        let has_no_link = |path: &Path| {
            path.ancestors().skip(1).all(|folder| {
                let look = open(folder, FILE_READ_ATTRIBUTES.0, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE);
                look.is_ok_and(|folder| is_real_folder(&folder).unwrap_or(false))
            })
        };
        if !is_local(&path) {
            return Err("it is not on a drive of this computer");
        }
        if !has_no_link(&path) {
            return Err("a folder on its way cannot be looked at, or leads elsewhere");
        }
        let key = FileKey::at(&path).map_err(|_| "it cannot be looked at")?;
        Ok(Self { key, path })
    }

    fn to_argument(&self) -> OsString {
        let mut argument = OsString::from(format!("{:016x}{:032x}:", self.key.volume, self.key.file));
        argument.push(&self.path);
        argument
    }

    /// Nothing but what `to_argument` makes.
    fn from_argument(argument: &OsStr) -> Option<Self> {
        const KEY: usize = 48;

        let units: Vec<u16> = argument.encode_wide().collect();
        let key = String::from_utf16(units.get(..KEY)?).ok()?;
        if !key.bytes().all(|digit| matches!(digit, b'0'..=b'9' | b'a'..=b'f'))
            || units.get(KEY) != Some(&(b':' as u16))
        {
            return None;
        }
        let key = FileKey {
            volume: u64::from_str_radix(&key[..16], 16).ok()?,
            file: u128::from_str_radix(&key[16..], 16).ok()?,
        };
        let path = PathBuf::from(OsString::from_wide(&units[KEY + 1..]));
        let is_ordinary = to_shell_parsing_name(&path).is_ok_and(|ordinary| ordinary == path.as_os_str());
        (is_ordinary && is_local(&path)).then_some(Self { key, path })
    }
}

/// `C:\` and something in it, on a drive that every start of a program sees alike.
fn is_local(path: &Path) -> bool {
    let mut components = path.components();
    let Some(Component::Prefix(prefix)) = components.next() else { return false };
    let Prefix::Disk(drive) = prefix.kind() else { return false };
    let root = to_wide_path(format!("{}:\\", char::from(drive)));
    // SAFETY: The path ends with a zero.
    let is_fixed = unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) } == DRIVE_FIXED;
    is_fixed && components.next() == Some(Component::RootDir) && components.next().is_some()
}
const DRIVE_FIXED: u32 = 3;

/// Whether administrator rights may help. Whether they do is seen then: what denies something to
/// everybody denies it to them too.
fn is_want_of_rights(code: HRESULT) -> bool {
    matches!(code, COPYENGINE_E_REQUIRES_ELEVATION | COPYENGINE_E_ACCESS_DENIED_SRC | E_ACCESSDENIED)
}

/// Tries those again that were refused for want of rights, and puts what became of them into their
/// answers.
pub fn retry(full_paths: &[PathBuf], answers: &mut [Trashed]) {
    let refused = |answer: &Trashed| matches!(answer, Err(Error::Os { code, .. }) if is_want_of_rights(HRESULT(*code)));
    if !answers.iter().any(refused) {
        return;
    }
    let has_rights = has_rights();
    // With the rights already, a second start could do no more.
    if matches!(has_rights, Ok(true)) {
        return;
    }
    let mut tasks = Vec::new();
    for (path, answer) in full_paths.iter().zip(answers.iter_mut()).filter(|(_, answer)| refused(answer)) {
        // Not known is no reason to ask: the question may be for nothing.
        let task = match has_rights {
            Ok(_) => Task::new(path),
            Err(_) => Err("Windows does not say whether this program has them"),
        };
        match task {
            Ok(task) => tasks.push((task, answer)),
            Err(why) => amend(answer, &format!("administrator rights cannot be asked for: {why}")),
        }
    }
    if tasks.is_empty() {
        return;
    }
    let (tasks, mut answers): (Vec<_>, Vec<_>) = tasks.into_iter().unzip();
    let done = can_ask().and_then(|()| {
        let program =
            std::env::current_exe().map_err(|error| Unasked::new(error.into(), "the program is not found"))?;
        ask(&program, &tasks, launch_with_rights)
    });
    match done {
        Ok(done) => done.into_iter().zip(&mut answers).for_each(|(done, answer)| match done {
            Done::Moved(item) => **answer = Ok(item),
            Done::Refused(error) => **answer = Err(error),
            Done::StillThere(why) => amend(answer, why),
        }),
        Err(unasked) => {
            for (task, answer) in tasks.iter().zip(&mut answers) {
                match unasked.code {
                    Some(code) => {
                        let description = format!("{}; {}", describe_item_failure(&task.path, code), unasked.why);
                        **answer = Err(Error::Os { code: code.0, description });
                    }
                    None => amend(answer, unasked.why),
                }
            }
        }
    }
}

/// Adds to what the ordinary way said.
fn amend(answer: &mut Trashed, note: &str) {
    if let Err(Error::Os { description, .. }) = answer {
        description.push_str("; ");
        description.push_str(note);
    }
}

/// Why there was no second start, or none that could do anything. Nothing was moved.
#[derive(Debug)]
struct Unasked {
    /// If it says more than the refusal without the rights.
    code: Option<HRESULT>,
    why: &'static str,
}

impl Unasked {
    fn new(error: windows::core::Error, why: &'static str) -> Self {
        Self { code: Some(error.code()), why }
    }
}

const ANOTHER_ACCOUNT: &str = "administrator rights are not asked for, as they would be those of another account, \
                               and the file would go into the Recycle Bin of that";

/// What became of a file.
#[derive(Debug)]
enum Done {
    Moved(Option<crate::TrashItem>),
    Refused(Error),
    StillThere(&'static str),
}

fn token(kind: TOKEN_INFORMATION_CLASS) -> Result<Vec<u64>> {
    let mut token = HANDLE::default();
    // SAFETY: The first call says the length. A `u64` is aligned as every structure asks for it.
    unsafe {
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token)?;
        let token = OwnedHandle::from_raw_handle(token.0);
        let handle = HANDLE(token.as_raw_handle());
        let mut length = 0;
        let _ = GetTokenInformation(handle, kind, None, 0, &mut length);
        // There may be more room than that, but the length has to be the one it said: some
        // questions are refused with any other.
        let mut information = vec![0u64; (length as usize).div_ceil(8).max(1)];
        GetTokenInformation(handle, kind, Some(information.as_mut_ptr().cast()), length, &mut length)?;
        Ok(information)
    }
}

/// Whether this process has the rights of an administrator. An error is not a no.
fn has_rights() -> Result<bool> {
    // SAFETY: That is what the system gives for this question.
    token(TokenElevation).map(|token| unsafe { *token.as_ptr().cast::<TOKEN_ELEVATION>() }.TokenIsElevated != 0)
}

/// The account of this process, as `S-1-5-21-...`.
fn account() -> Result<String> {
    let token = token(TokenUser)?;
    let mut text = PWSTR::null();
    // SAFETY: The account lies in `token`, and the text is freed after it was copied.
    unsafe {
        let user = &*token.as_ptr().cast::<TOKEN_USER>();
        ConvertSidToStringSidW(user.User.Sid, &mut text)?;
        let account = wstr_to_os_string(text);
        LocalFree(Some(HLOCAL(text.0.cast())));
        Ok(account.to_string_lossy().into_owned())
    }
}

/// Whether there is somebody to ask, and an answer that would be of use.
fn can_ask() -> std::result::Result<(), Unasked> {
    // SAFETY: The structures are plain data of the sizes that are said.
    unsafe {
        let mut flags = USEROBJECTFLAGS::default();
        let station = GetProcessWindowStation().map(|station| HANDLE(station.0));
        let size = size_of::<USEROBJECTFLAGS>() as u32;
        let known = station.and_then(|station| {
            GetUserObjectInformationW(station, UOI_FLAGS, Some((&raw mut flags).cast()), size, None)
        });
        const VISIBLE: u32 = 1;
        if known.is_err() || flags.dwFlags & VISIBLE == 0 {
            let why = "administrator rights cannot be asked for, as this program runs where nobody sees a question";
            return Err(Unasked { code: None, why });
        }
        let kind = token(TokenElevationType).map(|token| *token.as_ptr().cast::<TOKEN_ELEVATION_TYPE>());
        match kind {
            // An administrator who works without the rights. Everybody else would give another account.
            Ok(kind) if kind == TokenElevationTypeLimited => {}
            Ok(_) => return Err(Unasked { code: None, why: ANOTHER_ACCOUNT }),
            Err(_) => {
                let why = "administrator rights are not asked for, as Windows does not say of which account they \
                           would be";
                return Err(Unasked { code: None, why });
            }
        }
    }
    Ok(())
}

/// Starts a program with these arguments, and gives its process.
type Launch = fn(&Path, &OsStr) -> Result<OwnedHandle>;

/// No test may bring up a question, whatever goes wrong in it.
#[cfg(test)]
fn launch_with_rights(_program: &Path, _arguments: &OsStr) -> Result<OwnedHandle> {
    panic!("somebody would be asked");
}

/// With the question of Windows.
#[cfg(not(test))]
fn launch_with_rights(program: &Path, arguments: &OsStr) -> Result<OwnedHandle> {
    let (program, arguments) = (to_wide_path(program), to_wide_path(arguments));
    let verb = to_wide_path("runas");
    let mut folder = vec![0; MAX_PATH as usize];
    // SAFETY: All texts end with a zero and outlive the call, and the process handle is ours.
    unsafe {
        // Not the current one, from which a program can load what does not belong to it.
        windows::Win32::System::SystemInformation::GetSystemDirectoryW(Some(&mut folder));
        let mut info = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
            lpVerb: PCWSTR(verb.as_ptr()),
            lpFile: PCWSTR(program.as_ptr()),
            lpParameters: PCWSTR(arguments.as_ptr()),
            lpDirectory: PCWSTR(folder.as_ptr()),
            // A console program would open a window.
            nShow: 0,
            ..Default::default()
        };
        ShellExecuteExW(&mut info)?;
        if info.hProcess.is_invalid() {
            return Err(E_HANDLE.into());
        }
        Ok(OwnedHandle::from_raw_handle(info.hProcess.0))
    }
}

/// Has the second start of `program` move the files, and looks what became of each.
fn ask(program: &Path, tasks: &[Task], launch: Launch) -> std::result::Result<Vec<Done>, Unasked> {
    let cannot = |error| Unasked::new(error, "administrator rights cannot be asked for");
    let account = account().map_err(cannot)?;
    let pipe = Pipe::new(&account).map_err(cannot)?;

    let mut arguments = OsString::from(format!("{MARK} {} {} {account}", pipe.name, std::process::id()));
    for task in tasks {
        // Neither a quotation mark nor a backslash at the end can be in there.
        arguments.push(" \"");
        arguments.push(task.to_argument());
        arguments.push("\"");
    }
    if arguments.len() + program.as_os_str().len() > LONGEST_COMMAND_LINE {
        return Err(Unasked { code: None, why: "administrator rights cannot be asked for so many files at once" });
    }

    let process = launch(program, &arguments).map_err(|error| {
        let refused = error.code() == HRESULT::from_win32(ERROR_CANCELLED.0);
        Unasked::new(error, if refused { "administrator rights were refused" } else { "the question failed" })
    })?;
    let said = pipe.read_from(&process);
    let mut end = 0;
    // SAFETY: The process handle is open.
    unsafe {
        WaitForSingleObject(HANDLE(process.as_raw_handle()), INFINITE);
        let _ = GetExitCodeProcess(HANDLE(process.as_raw_handle()), &mut end);
    }
    if end as i32 == OTHER_ACCOUNT {
        return Err(Unasked { code: None, why: ANOTHER_ACCOUNT });
    }
    let answers = read_answers(&said, tasks.len());
    Ok(tasks.iter().zip(answers).map(|(task, answer)| look(task, answer)).collect())
}

/// What became of a file, by where it is. The answer of the second start only says where to look.
fn look(task: &Task, answer: Option<Answer>) -> Done {
    let is_at = |path: &Path| FileKey::at(path).is_ok_and(|key| key == task.key);
    if is_at(&task.path) {
        return match answer {
            Some(Answer { code, .. }) if code.is_err() => {
                let description = describe_item_failure(&task.path, code) + " (with administrator rights)";
                Done::Refused(Error::Os { code: code.0, description })
            }
            _ => Done::StillThere("it is still there after a start with administrator rights that did not say why"),
        };
    }
    match answer {
        Some(Answer { code, id }) if code.is_ok() && is_at(Path::new(&id)) => {
            let item = shell_item(&id).and_then(|item| Ok((item, recycle_bin()?)));
            Done::Moved(item.ok().and_then(|(item, bin)| recycled_item(&item, &bin, &task.path)))
        }
        _ => Done::Refused(Error::Unknown {
            description: format!(
                "it is not known what became of {:?}: it is not there any more, and the start with administrator \
                 rights did not say where it is",
                task.path
            ),
        }),
    }
}

/// What the second start says of one file: how it went, and its id in the bin.
#[derive(Clone, PartialEq, Debug)]
struct Answer {
    code: HRESULT,
    id: OsString,
}

impl Answer {
    /// The number of the file, the code, the length of the id, and the id.
    fn to_bytes(&self, number: usize) -> Vec<u8> {
        let id: Vec<u16> = self.id.encode_wide().collect();
        let mut bytes = Vec::with_capacity(12 + 2 * id.len());
        bytes.extend((number as u32).to_le_bytes());
        bytes.extend(self.code.0.to_le_bytes());
        bytes.extend((id.len() as u32).to_le_bytes());
        bytes.extend(id.iter().flat_map(|unit| unit.to_le_bytes()));
        bytes
    }
}

/// The answers for `count` files. Where they stop making sense, all that follows is dropped.
fn read_answers(mut said: &[u8], count: usize) -> Vec<Option<Answer>> {
    fn number(said: &mut &[u8]) -> Option<u32> {
        let (number, rest) = said.split_first_chunk()?;
        *said = rest;
        Some(u32::from_le_bytes(*number))
    }
    let mut answers = vec![None; count];
    while let Some(index) = number(&mut said) {
        let (Some(code), Some(length)) = (number(&mut said), number(&mut said)) else { break };
        let Some((id, rest)) = (length as usize).checked_mul(2).and_then(|length| said.split_at_checked(length)) else {
            break;
        };
        said = rest;
        let Some(answer @ None) = answers.get_mut(index as usize) else { break };
        let units: Vec<u16> = id.chunks_exact(2).map(|unit| u16::from_le_bytes([unit[0], unit[1]])).collect();
        *answer = Some(Answer { code: HRESULT(code as i32), id: OsString::from_wide(&units) });
    }
    answers
}

fn random_name() -> Result<String> {
    // SAFETY: It only asks the system for a number.
    let (one, other) = unsafe { (CoCreateGuid()?, CoCreateGuid()?) };
    Ok(format!("{:032x}{:032x}", one.to_u128(), other.to_u128()))
}

/// Where the first start hears the second.
struct Pipe {
    name: String,
    handle: OwnedHandle,
}

const PIPES: &str = r"\\.\pipe\trash2-";

impl Pipe {
    fn new(account: &str) -> Result<Self> {
        let name = random_name()?;
        let path = to_wide_path(format!("{PIPES}{name}"));
        // This account and nobody else.
        let rights = to_wide_path(format!("D:P(A;;GA;;;{account})"));
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        // SAFETY: The texts end with a zero, and the descriptor is freed after its only use.
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                PCWSTR(rights.as_ptr()),
                SDDL_REVISION_1,
                &mut descriptor,
                None,
            )?;
            let attributes = SECURITY_ATTRIBUTES {
                nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: descriptor.0,
                bInheritHandle: false.into(),
            };
            let handle = CreateNamedPipeW(
                PCWSTR(path.as_ptr()),
                PIPE_ACCESS_INBOUND | FILE_FLAG_FIRST_PIPE_INSTANCE | FILE_FLAG_OVERLAPPED,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                0,
                1 << 16,
                0,
                Some(&attributes),
            );
            let error = windows::core::Error::from_thread();
            LocalFree(Some(HLOCAL(descriptor.0)));
            if handle.is_invalid() {
                return Err(error);
            }
            Ok(Self { name, handle: OwnedHandle::from_raw_handle(handle.0) })
        }
    }

    /// All that `process` writes until it closes its end, or ends itself. From another process,
    /// nothing.
    fn read_from(&self, process: &OwnedHandle) -> Vec<u8> {
        const MOST: usize = 1 << 24;

        let (pipe, process) = (HANDLE(self.handle.as_raw_handle()), HANDLE(process.as_raw_handle()));
        let mut said = Vec::new();
        // SAFETY: All handles are open. What a call writes to later is still there: it is waited for.
        unsafe {
            let Ok(event) = CreateEventW(None, true, false, None) else { return said };
            let event = OwnedHandle::from_raw_handle(event.0);
            let new = || OVERLAPPED { hEvent: HANDLE(event.as_raw_handle()), ..Default::default() };

            let mut call = new();
            match ConnectNamedPipe(pipe, Some(&mut call)) {
                Err(error) if error.code() == HRESULT::from_win32(ERROR_IO_PENDING.0) => {
                    let first = WaitForMultipleObjects(&[call.hEvent, process], false, INFINITE);
                    let mut length = 0;
                    if first != WAIT_OBJECT_0 {
                        // It ended without a word.
                        let _ = CancelIoEx(pipe, Some(&call));
                        let _ = GetOverlappedResult(pipe, &call, &mut length, true);
                        return said;
                    }
                }
                Err(error) if error.code() != HRESULT::from_win32(ERROR_PIPE_CONNECTED.0) => return said,
                _ => {}
            }
            let mut client = 0;
            if GetNamedPipeClientProcessId(pipe, &mut client).is_err() || client != GetProcessId(process) {
                let _ = DisconnectNamedPipe(pipe);
                return said;
            }
            let mut part = vec![0; 1 << 16];
            while said.len() < MOST {
                let (mut call, mut length) = (new(), 0);
                let read = match ReadFile(pipe, Some(&mut part), None, Some(&mut call)) {
                    Err(error) if error.code() != HRESULT::from_win32(ERROR_IO_PENDING.0) => Err(error),
                    _ => GetOverlappedResult(pipe, &call, &mut length, true),
                };
                if read.is_err() || length == 0 {
                    break;
                }
                said.extend(&part[..length as usize]);
            }
        }
        said
    }
}

/// The whole of the second start. Gives the code to end with.
fn second_start(arguments: &[OsString]) -> i32 {
    let [pipe, first, account, files @ ..] = arguments else { return NOT_UNDERSTOOD };
    let (Some(pipe), Some(first), Some(account)) = (pipe.to_str(), first.to_str(), account.to_str()) else {
        return NOT_UNDERSTOOD;
    };
    if pipe.len() != 64 || !pipe.bytes().all(|digit| digit.is_ascii_hexdigit()) {
        return NOT_UNDERSTOOD;
    }
    let Ok(first) = first.parse::<u32>() else { return NOT_UNDERSTOOD };
    let Some(tasks) = files.iter().map(|file| Task::from_argument(file)).collect::<Option<Vec<_>>>() else {
        return NOT_UNDERSTOOD;
    };
    if tasks.is_empty() {
        return NOT_UNDERSTOOD;
    }
    if self::account().ok().as_deref() != Some(account) {
        return OTHER_ACCOUNT;
    }
    // Before anything is moved: nobody would learn of it.
    let Some(mut pipe) = connect(pipe, first) else { return NO_WAY_TO_ANSWER };
    for (number, task) in tasks.iter().enumerate() {
        let answer = match move_into_the_bin(task) {
            Ok(id) => Answer { code: S_OK, id },
            Err(error) => {
                // A failure that calls itself a success must not pass for one.
                let code = if error.code().is_err() { error.code() } else { E_FAIL };
                Answer { code, id: OsString::new() }
            }
        };
        if pipe.write_all(&answer.to_bytes(number)).is_err() {
            return NO_WAY_TO_ANSWER;
        }
    }
    0
}

/// The end of the pipe for the second start, if it is the first start that holds the other.
fn connect(name: &str, first: u32) -> Option<File> {
    // The first start may ask who is there, but not act as us.
    let pipe =
        File::options().write(true).security_qos_flags(SECURITY_ANONYMOUS.0).open(format!("{PIPES}{name}")).ok()?;
    let mut server = 0;
    // SAFETY: The handle is open.
    unsafe { GetNamedPipeServerProcessId(HANDLE(pipe.as_raw_handle()), &mut server) }.ok()?;
    (server == first).then_some(pipe)
}

/// The folders on the way to a file. As long as this is there, none of them can be renamed,
/// removed or made to lead elsewhere.
struct Way {
    _folders: Vec<File>,
    /// A file of our own beside the item. It goes when it is closed. An empty folder could be made a
    /// link, so the last one must not become empty.
    _stay: File,
}

impl Way {
    fn hold(path: &Path) -> Result<Self> {
        let refused = || windows::core::Error::from(HRESULT::from_win32(ERROR_CANT_ACCESS_FILE.0));
        let mut ancestors: Vec<_> = path.ancestors().skip(1).collect();
        ancestors.reverse();
        let mut folders = Vec::with_capacity(ancestors.len());
        for folder in &ancestors {
            // To go through is enough. Not to share the right to delete is what holds it.
            let access = FILE_TRAVERSE | FILE_READ_ATTRIBUTES;
            let folder = open(folder, access.0, FILE_SHARE_READ | FILE_SHARE_WRITE)?;
            if !is_real_folder(&folder)? {
                return Err(refused());
            }
            folders.push(folder);
        }
        let (Some(folder), Some(path)) = (folders.last(), ancestors.last()) else { return Err(refused()) };
        let name = format!(".trash2-{}", random_name()?);
        let stay = File::options()
            .access_mode(GENERIC_WRITE.0 | DELETE.0)
            .write(true)
            .create_new(true)
            .share_mode(0)
            .attributes(FILE_ATTRIBUTE_HIDDEN.0 | FILE_ATTRIBUTE_TEMPORARY.0)
            .custom_flags(FILE_FLAG_DELETE_ON_CLOSE.0)
            .open(verbatim(&path.join(&name)))?;
        // It could have been made a link between the two calls. From here on it cannot.
        if !is_real_folder(folder)? || final_path(&stay)? != final_path(folder)?.join(&name) {
            return Err(refused());
        }
        Ok(Self { _folders: folders, _stay: stay })
    }
}

/// Moves a file into the bin and gives its id there, if it is still the one that was meant.
fn move_into_the_bin(task: &Task) -> Result<OsString> {
    let another = || windows::core::Error::from(HRESULT::from_win32(ERROR_FILE_INVALID.0));
    ensure_com_initialized().map_err(|_| windows::core::Error::from(RPC_E_CHANGED_MODE))?;
    let bin = recycle_bin()?;
    let way = Way::hold(&task.path)?;
    if FileKey::at(&task.path)? != task.key {
        return Err(another());
    }
    let item = shell_item(&task.path)?;
    #[cfg(test)]
    if let Some(action) = BEFORE_THE_MOVE.take() {
        action();
    }
    let recycled = recycle(&item, &bin)?.ok_or_else(another)?;
    drop(way);
    // SAFETY: It is an item that the Shell gave us.
    let id = unsafe { get_display_name(&recycled, SIGDN_DESKTOPABSOLUTEPARSING) }.map_err(|_| another())?;
    // Who may write to the folder of the item can still have put another file in its place.
    if FileKey::at(Path::new(&id))? != task.key {
        put_back(&recycled, &task.path)?;
        return Err(another());
    }
    Ok(id)
}

fn put_back(recycled: &windows::Win32::UI::Shell::IShellItem, path: &Path) -> Result<()> {
    let folder = shell_item(path.parent().unwrap_or(path))?;
    let name = to_wide_path(path.file_name().unwrap_or_default());
    // SAFETY: The name ends with a zero.
    unsafe {
        let source: ITransferSource = recycled.GetParent()?.BindToHandler(None, &BHID_Transfer)?;
        source.MoveItem(recycled, &folder, PCWSTR(name.as_ptr()), TSF_FAIL_EXIST.0 as u32).map(|_back| ())
    }
}

#[cfg(test)]
thread_local! {
    /// Done once, when a file was found to be the right one and is not moved yet.
    static BEFORE_THE_MOVE: std::cell::Cell<Option<Box<dyn FnOnce()>>> = const { std::cell::Cell::new(None) };
}

/// No test here can bring up a question: the second start is started like any other program, so it
/// has the rights that the tests have.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        os_limited::restore_all,
        tests::{init_logging, Place},
    };
    use serial_test::serial;
    use std::{fs, os::windows::process::CommandExt, process::Command};

    /// The example, which begins as every program has to that asks for the rights.
    fn program() -> PathBuf {
        let test = std::env::current_exe().unwrap();
        let program = test.ancestors().map(|dir| dir.join("examples/elevation.exe")).find(|path| path.is_file());
        program.expect("cargo build --example elevation --features elevation")
    }

    fn launch(program: &Path, arguments: &OsStr) -> Result<OwnedHandle> {
        Ok(Command::new(program).raw_arg(arguments).spawn()?.into())
    }

    fn task(path: &Path) -> Task {
        Task::new(&path.canonicalize().unwrap()).unwrap()
    }

    fn assert_refused(done: &Done, part: &str) {
        match done {
            Done::Refused(Error::Os { description, .. } | Error::Unknown { description }) => {
                assert!(description.contains(part), "{description}")
            }
            Done::StillThere(why) => assert!(why.contains(part), "{why}"),
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    #[test]
    #[serial]
    fn a_second_start_moves_the_files_and_says_where_they_are() {
        init_logging();
        let place = Place::new();
        let folder = place.folder("a folder");
        fs::write(folder.join("inside"), "in the folder").unwrap();
        // The last name is no text: half of a pair.
        let odd = OsString::from_wide(&[0x61, 0xd800, 0x62]);
        let paths = [place.file("ü 日本 %PATH% 'a' ^&.txt"), folder, place.join(odd)];
        fs::write(&paths[2], "odd").unwrap();
        let tasks = paths.each_ref().map(|path| task(path));

        let done = ask(&program(), &tasks, launch).unwrap();

        let items: Vec<_> = done
            .into_iter()
            .map(|done| match done {
                Done::Moved(Some(item)) => item,
                other => panic!("{other:?}"),
            })
            .collect();
        for (item, path) in items.iter().zip(&paths) {
            assert!(path.symlink_metadata().is_err());
            assert_eq!(item.original_path(), *path);
        }
        assert_eq!(fs::read_dir(place.path()).unwrap().count(), 0, "something was left there");
        // `list` leaves out what is no text.
        let listed = crate::os_limited::list();
        if let Ok(listed) = listed {
            assert!(listed.contains(&items[0]) && listed.contains(&items[1]));
        }
        restore_all(items).unwrap();
        assert_eq!(fs::read_to_string(paths[1].join("inside")).unwrap(), "in the folder");
        assert_eq!(fs::read_to_string(&paths[2]).unwrap(), "odd");
        fs::remove_file(&paths[2]).unwrap();
    }

    #[test]
    #[serial]
    fn another_file_of_that_name_stays() {
        let place = Place::new();
        let (path, other) = (place.file("file"), place.file("other"));
        let changed = task(&path);
        fs::rename(&path, place.join("moved")).unwrap();
        fs::write(&path, "another").unwrap();

        let done = ask(&program(), &[changed, task(&other)], launch).unwrap();

        // The one that was meant is not where it was, and not in the bin.
        assert_refused(&done[0], "not known");
        assert!(matches!(done[1], Done::Moved(Some(_))), "one that fails does not keep the next: {:?}", done[1]);
        assert_eq!(fs::read_to_string(&path).unwrap(), "another");
        assert!(place.join("moved").exists());
        assert_eq!(place.trashed().len(), 1);
    }

    /// A folder on the way became a link to one that holds a file of the same name.
    #[test]
    #[serial]
    fn a_folder_that_leads_elsewhere_is_not_followed() {
        let place = Place::new();
        let elsewhere = place.folder("elsewhere");
        for name in ["way", "elsewhere"] {
            fs::create_dir_all(place.join(name).join("deeper")).unwrap();
            fs::write(place.join(name).join("deeper/file"), name).unwrap();
        }
        let path = place.join(r"way\deeper\file");
        let mut meant = task(&path);
        fs::rename(place.join("way"), place.join("was the way")).unwrap();
        let made = Command::new("cmd").args(["/c", "mklink", "/J"]).arg(place.join("way")).arg(&elsewhere).output();
        assert!(made.unwrap().status.success());
        let kept = elsewhere.join(r"deeper\file");
        // Though it is given as the very file that lies there.
        meant.key = FileKey::at(&kept).unwrap();

        let error = move_into_the_bin(&meant).unwrap_err();
        assert_eq!(error.code(), HRESULT::from_win32(ERROR_CANT_ACCESS_FILE.0));
        assert_refused(&ask(&program(), &[meant], launch).unwrap()[0], "administrator rights");
        assert_eq!(fs::read_to_string(&kept).unwrap(), "elsewhere");
        assert_eq!(fs::read_dir(kept.parent().unwrap()).unwrap().count(), 1, "something was left there");
        assert!(place.trashed().is_empty());
        assert!(Task::new(&path).is_err(), "nobody is asked for such a path");
        fs::remove_dir(place.join("way")).unwrap();
    }

    #[test]
    #[serial]
    fn the_folders_on_the_way_are_held() {
        let place = Place::new();
        let (outer, inner) = (place.join("outer"), place.join(r"outer\inner"));
        fs::create_dir_all(&inner).unwrap();
        let path = inner.join("file");
        fs::write(&path, "").unwrap();
        let meant = task(&path);

        let (from, to) = ([outer.clone(), inner.clone()], [place.join("a"), outer.join("b")]);
        let junction_to = place.folder("elsewhere");
        BEFORE_THE_MOVE.set(Some(Box::new(move || {
            for (from, to) in from.iter().zip(&to) {
                fs::rename(from, to).unwrap_err();
            }
            // Emptied it could be made a link; it cannot be emptied.
            let away = junction_to.join("away");
            fs::rename(inner.join("file"), &away).unwrap();
            fs::remove_dir(&inner).unwrap_err();
            fs::remove_dir_all(&inner).unwrap_err();
            let link = Command::new("cmd").args(["/c", "mklink", "/J"]).arg(&inner).arg(&junction_to).output().unwrap();
            assert!(!link.status.success());
            fs::rename(&away, inner.join("file")).unwrap();
        })));
        let id = move_into_the_bin(&meant).unwrap();
        assert_eq!(FileKey::at(Path::new(&id)).unwrap(), meant.key);
        assert!(!path.exists());
        assert_eq!(fs::read_dir(outer.join("inner")).unwrap().count(), 0, "the file that kept it is gone");
        fs::rename(&outer, place.join("a")).unwrap();
    }

    /// Whoever may write to the folder of the file can do that until the last moment.
    #[test]
    #[serial]
    fn a_file_swapped_at_the_last_moment_comes_back() {
        let place = Place::new();
        let path = place.file("file");
        let meant = task(&path);
        let (from, away) = (path.clone(), place.join("away"));
        BEFORE_THE_MOVE.set(Some(Box::new(move || {
            fs::rename(&from, away).unwrap();
            fs::write(&from, "another").unwrap();
        })));
        let error = move_into_the_bin(&meant).unwrap_err();
        assert_eq!(error.code(), HRESULT::from_win32(ERROR_FILE_INVALID.0));
        assert_eq!(fs::read_to_string(&path).unwrap(), "another");
        assert!(place.join("away").exists());
        assert!(place.trashed().is_empty());
    }

    /// Each question that is asked is answered, and in agreement with the others.
    #[test]
    fn windows_says_what_this_process_is() {
        let has_rights = has_rights().unwrap();
        // SAFETY: That is what the system gives for this question.
        let kind = token(TokenElevationType).map(|token| unsafe { *token.as_ptr().cast::<TOKEN_ELEVATION_TYPE>() });
        let kind = kind.unwrap();
        assert!(!(has_rights && kind == TokenElevationTypeLimited), "with the rights and without them");
        assert!(has_rights || kind != TokenElevationTypeFull, "without the rights and with them");
        // What a program of Windows says: the high level or that of the system goes with the rights.
        let output = Command::new("whoami.exe").args(["/groups", "/fo", "csv"]).output().unwrap();
        let groups = String::from_utf8_lossy(&output.stdout);
        let is_high = ["S-1-16-12288", "S-1-16-16384"].iter().any(|level| groups.contains(level));
        assert!(groups.contains("S-1-16-"), "{output:?}");
        assert_eq!(is_high, has_rights, "{groups}");
        assert!(account().unwrap().starts_with("S-1-"));
    }

    fn icacls(path: &Path, arguments: &[&str]) {
        let output = Command::new("icacls").arg(path).args(arguments).output().unwrap();
        assert!(output.status.success(), "{arguments:?}: {output:?}");
    }

    /// What all of this is for. It needs tests that run as administrator, as those on GitHub do.
    #[test]
    #[serial]
    fn with_the_rights_a_file_of_an_administrator_is_moved() {
        if !has_rights().unwrap() {
            eprintln!("skipped: the tests do not run as administrator");
            return;
        }
        let place = Place::new();
        let folder = place.folder("of an administrator");
        let path = folder.join("file.txt");
        fs::write(&path, "content").unwrap();
        // Everybody may read it, and nobody else may move it.
        icacls(&folder, &["/setowner", "*S-1-5-32-544", "/T"]);
        icacls(&folder, &["/inheritance:r", "/grant:r", "*S-1-5-32-544:(OI)(CI)F", "*S-1-1-0:(OI)(CI)RX"]);

        let done = ask(&program(), &[task(&path)], launch).unwrap();
        let Done::Moved(Some(item)) = &done[0] else { panic!("{:?}", done[0]) };
        assert!(!path.exists());
        assert_eq!(item.original_path(), path);
        assert!(place.trashed().contains(item));
        println!("moved with the rights, listed as {:?}", item.id);

        restore_all([item.clone()]).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "content");
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 1, "something was left there");
    }

    /// With the rights to save and to bring back files a program passes over every access list. Git
    /// Bash switches them on for all that an administrator starts there.
    fn switch_off_the_right_to_pass_over_access_lists() {
        // SAFETY: The structures are plain data, and the token is ours.
        unsafe {
            let mut token = HANDLE::default();
            OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES, &mut token).unwrap();
            let token = OwnedHandle::from_raw_handle(token.0);
            for name in [SE_BACKUP_NAME, SE_RESTORE_NAME] {
                let mut luid = LUID::default();
                LookupPrivilegeValueW(None, name, &mut luid).unwrap();
                let off = LUID_AND_ATTRIBUTES { Luid: luid, Attributes: TOKEN_PRIVILEGES_ATTRIBUTES(0) };
                let privileges = TOKEN_PRIVILEGES { PrivilegeCount: 1, Privileges: [off] };
                let token = HANDLE(token.as_raw_handle());
                AdjustTokenPrivileges(token, false, Some(&privileges), 0, None, None).unwrap();
            }
        }
    }

    /// The refusal that leads to the question, had without a weaker program: the file is closed to
    /// everybody, so it is to this one, and to a second start with any rights as well.
    #[test]
    #[serial]
    fn a_file_that_is_closed_to_everybody_is_refused_for_want_of_rights_and_stays() {
        const EVERYBODY: &str = "*S-1-1-0";

        switch_off_the_right_to_pass_over_access_lists();
        let place = Place::new();
        let folder = place.folder("closed");
        let path = folder.join("file.txt");
        fs::write(&path, "content").unwrap();
        icacls(&path, &["/deny", &format!("{EVERYBODY}:(DE)")]);
        icacls(&folder, &["/deny", &format!("{EVERYBODY}:(DC)")]);

        let ordinary = crate::delete(&path);
        let second = ask(&program(), &[task(&path)], launch);
        let is_there = path.exists();
        icacls(&folder, &["/remove:d", EVERYBODY]);
        if is_there {
            icacls(&path, &["/remove:d", EVERYBODY]);
        }

        assert!(is_there, "{ordinary:?}, {second:?}");
        match ordinary {
            Err(Error::Os { code, description }) => assert!(is_want_of_rights(HRESULT(code)), "{description}"),
            other => panic!("expected a refusal, got {other:?}"),
        }
        match &second.unwrap()[0] {
            Done::Refused(Error::Os { code, description }) => {
                assert!(is_want_of_rights(HRESULT(*code)), "{description}");
                assert!(description.contains("with administrator rights"), "{description}");
            }
            other => panic!("expected a refusal, got {other:?}"),
        }
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 1, "something was left there");
    }

    /// The point of not leaving it to the Shell: it is in the bin, or it is where it was.
    #[test]
    #[serial]
    fn what_is_too_large_for_the_bin_is_not_deleted() {
        let place = Place::new();
        let path = place.file("large");
        assert!(Command::new("fsutil").args(["sparse", "setflag"]).arg(&path).output().unwrap().status.success());
        File::options().write(true).open(&path).unwrap().set_len(1 << 40).unwrap();
        let done = ask(&program(), &[task(&path)], launch).unwrap();
        match &done[0] {
            Done::Refused(Error::Os { code, .. }) => {
                assert_eq!(HRESULT(*code), COPYENGINE_E_RECYCLE_SIZE_TOO_BIG);
                assert!(path.exists() && place.trashed().is_empty());
            }
            // The bin of this drive takes a terabyte.
            Done::Moved(Some(item)) => assert_eq!(place.trashed(), std::slice::from_ref(item)),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    #[serial]
    fn what_is_in_use_stays() {
        let place = Place::new();
        let path = place.file("file");
        let meant = task(&path);
        let in_use = File::options().read(true).share_mode(FILE_SHARE_READ.0).open(&path).unwrap();
        let done = ask(&program(), &[meant], launch).unwrap();
        drop(in_use);
        assert_refused(&done[0], "in use");
        assert!(path.exists());
    }

    #[test]
    #[serial]
    fn a_second_start_that_says_nothing_has_moved_nothing() {
        let place = Place::new();
        let path = place.file("file");
        // They end at once: one that knows nothing of it, and one that is told something else.
        let other: Launch =
            |_, _| Ok(Command::new("where.exe").arg("where").stdout(std::process::Stdio::null()).spawn()?.into());
        let garbled: Launch = |program, arguments| {
            let mut arguments = arguments.to_owned();
            arguments.push(" C:\\folder\\file");
            launch(program, &arguments)
        };
        // Another process is the first at the pipe: this one.
        let taken: Launch = |program, arguments| {
            let name = arguments.to_str().unwrap().split(' ').nth(1).unwrap().to_owned();
            let _first = File::options().write(true).open(format!("{PIPES}{name}")).unwrap();
            launch(program, arguments)
        };
        for launch in [other, garbled, taken] {
            let done = ask(&program(), &[task(&path)], launch).unwrap();
            assert_refused(&done[0], "still there");
            assert!(path.exists() && place.trashed().is_empty());
        }
    }

    #[test]
    #[serial]
    fn a_second_start_of_another_account_moves_nothing() {
        let place = Place::new();
        let path = place.file("file");
        let other: Launch = |program, arguments| {
            let mine = account().unwrap();
            let arguments = arguments.to_str().unwrap().replace(&mine, "S-1-5-21-1-2-3-500");
            launch(program, OsStr::new(&arguments))
        };
        let unasked = ask(&program(), &[task(&path)], other).unwrap_err();
        assert_eq!(unasked.why, ANOTHER_ACCOUNT);
        assert!(path.exists() && place.trashed().is_empty());
    }

    #[test]
    #[serial]
    fn a_no_is_an_error_of_its_own_and_too_many_are_not_asked_for() {
        let place = Place::new();
        let path = place.file("file");
        let no: Launch = |_, _| Err(HRESULT::from_win32(ERROR_CANCELLED.0).into());
        let unasked = ask(&program(), &[task(&path)], no).unwrap_err();
        assert_eq!(unasked.code.unwrap().0 as u32, 0x8007_04c7);
        assert!(unasked.why.contains("refused"));

        let never: Launch = |_, _| panic!("nobody may be asked");
        let unasked = ask(&program(), &vec![task(&path); 500], never).unwrap_err();
        assert!(unasked.why.contains("so many"));
        assert!(path.exists());
    }

    #[test]
    fn the_command_line_is_read_strictly() {
        let place = Place::new();
        let good = task(&place.file("a b"));
        assert_eq!(Task::from_argument(&good.to_argument()).unwrap(), good);
        let path = good.path.to_str().unwrap();
        let (drive, rest) = path.split_at(2);
        let key = "0".repeat(48);
        for bad in [
            String::new(),
            key.clone(),
            format!("{key}:"),
            path.to_owned(),
            format!("{}:{path}", &key[1..]),
            format!("{}g:{path}", &key[1..]),
            format!("{}A:{path}", &key[1..]),
            format!("+{}:{path}", &key[1..]),
            format!("{key}: {path}"),
            format!("{key}:{drive}"),
            format!("{key}:{drive}\\"),
            format!("{key}:{rest}"),
            format!("{key}:{}", &rest[1..]),
            format!("{key}:{drive}file"),
            format!(r"{key}:\\?\{path}"),
            format!(r"{key}:\\.\{path}"),
            format!(r"{key}:\\localhost\{}${rest}", &drive[..1]),
            format!("{key}:{path}\\"),
            format!("{key}:{path}\\..\\other"),
            format!("{key}:{path}\\.\\other"),
            format!("{key}:{path}:stream"),
            format!("{key}:{path}."),
            format!("{key}:{path}\\NUL"),
            format!("{key}:{}", path.replace('\\', "/")),
            format!("{key}:{path}\\*"),
        ] {
            assert_eq!(Task::from_argument(OsStr::new(&bad)), None, "{bad}");
        }
        let name = "0".repeat(64);
        let good = good.to_argument().into_string().unwrap();
        for (bad, code) in [
            (vec![], NOT_UNDERSTOOD),
            (vec![name.as_str(), "1", "S-1-1-0"], NOT_UNDERSTOOD),
            (vec!["name", "1", "S-1-1-0", &good], NOT_UNDERSTOOD),
            (vec![&name, "x", "S-1-1-0", &good], NOT_UNDERSTOOD),
            (vec![&name, "1", "S-1-1-0", &good, path], NOT_UNDERSTOOD),
            (vec![&name, "1", "S-1-1-0", &good], OTHER_ACCOUNT),
            (vec![&name, "1", &account().unwrap(), &good], NO_WAY_TO_ANSWER),
        ] {
            let arguments: Vec<_> = bad.iter().map(OsString::from).collect();
            assert_eq!(second_start(&arguments), code, "{bad:?}");
        }
        assert!(place.join("a b").exists());
    }

    #[test]
    fn answers_are_not_believed_beyond_their_sense() {
        let answer = |code: i32, id: &str| Answer { code: HRESULT(code), id: id.into() };
        let (one, two) = (answer(0, r"C:\$Recycle.Bin\ü"), answer(-5, ""));
        let said = [two.to_bytes(1), one.to_bytes(0)].concat();
        assert_eq!(read_answers(&said, 2), [Some(one.clone()), Some(two.clone())]);
        for cut in 0..said.len() {
            let answers = read_answers(&said[..cut], 2);
            assert_eq!(answers[0], None);
            assert_eq!(answers[1].is_some(), cut >= 12);
        }
        // A number that was not asked for, one twice, and a length beyond the end.
        assert_eq!(read_answers(&[one.to_bytes(2), two.to_bytes(1)].concat(), 2), [None, None]);
        let twice = [one.to_bytes(0), two.to_bytes(0), two.to_bytes(1)].concat();
        assert_eq!(read_answers(&twice, 2), [Some(one), None]);
        let mut long = two.to_bytes(0);
        long[8..12].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(read_answers(&long, 1), [None]);
        assert_eq!(read_answers(&[7; 1000], 3), [None, None, None]);
    }

    /// An answer that lies does not make a file one that is in the bin.
    #[test]
    #[serial]
    fn the_first_start_looks_for_itself() {
        let place = Place::new();
        let (path, other) = (place.file("file"), place.file("other"));
        let meant = task(&path);
        let lie = |id: &Path| Some(Answer { code: S_OK, id: id.into() });
        assert_refused(&look(&meant, lie(&other)), "still there");
        assert_refused(&look(&meant, None), "still there");
        fs::remove_file(&path).unwrap();
        for answer in [None, lie(&other), lie(Path::new("")), Some(Answer { code: E_FAIL, id: OsString::new() })] {
            assert_refused(&look(&meant, answer), "not known");
        }
    }

    /// The whole way of the caller, up to where somebody would be asked.
    #[test]
    #[serial]
    fn only_a_want_of_rights_leads_to_a_question() {
        let place = Place::new();
        let trash = TrashContext::new().ask_for_elevation(Elevation { _by_at_start_alone: () });
        let (good, in_use) = (place.file("good"), place.file("in use"));
        let holds = File::options().read(true).share_mode(0).open(&in_use).unwrap();
        let answers = trash.delete_all_with_info([&good, &in_use, &place.join("missing")]).unwrap();
        assert!(matches!(answers[..], [Ok(Some(_)), Err(_), Err(_)]), "{answers:?}");
        for answer in &answers[1..] {
            let Err(Error::Os { code, .. }) = answer else { panic!("{answer:?}") };
            assert!(!is_want_of_rights(HRESULT(*code)), "{answer:?}");
        }
        drop(holds);
        trash.delete_all([&in_use, &place.join("missing")]).unwrap_err();
        assert!(in_use.exists(), "`delete_all` moves nothing if one is not there");
        trash.delete(&in_use).unwrap();
        trash.delete(&in_use).unwrap_err();
        for (code, wanted) in [
            (COPYENGINE_E_REQUIRES_ELEVATION, true),
            (COPYENGINE_E_ACCESS_DENIED_SRC, true),
            (E_ACCESSDENIED, true),
            (COPYENGINE_E_RECYCLE_SIZE_TOO_BIG, false),
            (COPYENGINE_E_RECYCLE_BIN_NOT_FOUND, false),
            (COPYENGINE_E_SHARING_VIOLATION_SRC, false),
            (COPYENGINE_E_CANCELLED, false),
            (COPYENGINE_E_ACCESS_DENIED_DEST, false),
        ] {
            assert_eq!(is_want_of_rights(code), wanted);
        }
    }
}
