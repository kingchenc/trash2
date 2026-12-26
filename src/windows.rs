use crate::{Error, TrashContext, TrashItem, TrashItemMetadata, TrashItemSize, Trashed};
use std::{
    borrow::Borrow,
    cell::OnceCell,
    ffi::{c_void, OsStr, OsString},
    io::ErrorKind,
    os::windows::{ffi::OsStrExt, prelude::*},
    path::{Component, Path, PathBuf, Prefix},
    time::SystemTime,
};

use log::warn;

use windows::Win32::{
    Foundation::*, Storage::EnhancedStorage::*, System::Com::*, System::SystemServices::*, UI::Shell::*,
};
use windows::{
    core::{Interface, BOOL, HRESULT, PCWSTR, PWSTR},
    Win32::System::Com::StructuredStorage::PropVariantToBSTR,
};

#[path = "copy_windows.rs"]
mod copy;
#[cfg(feature = "elevation")]
#[path = "elevation.rs"]
pub mod elevation;

const SCID_ORIGINAL_LOCATION: PROPERTYKEY = PROPERTYKEY { fmtid: PSGUID_DISPLACED, pid: PID_DISPLACED_FROM };
const SCID_DATE_DELETED: PROPERTYKEY = PROPERTYKEY { fmtid: PSGUID_DISPLACED, pid: PID_DISPLACED_DATE };

impl From<windows::core::Error> for Error {
    fn from(err: windows::core::Error) -> Error {
        let code = err.code();
        let description = match copy_engine_reason(code) {
            Some(reason) => format!("windows error: {reason} ({:#010x})", code.0 as u32),
            None => format!("windows error: {err}"),
        };
        Error::Os { code: code.0, description }
    }
}

/// `FACILITY_SHELL`: the codes of the shell's copy engine (`sherrors.h`).
const FACILITY_SHELL: u32 = 0x27;

/// What a copy engine failure (`COPYENGINE_E_*`, `0x8027xxxx`) means, in the
/// words of `sherrors.h`.
///
/// These are the reasons `IFileOperation` and `ITransferSource` report per
/// item. The system has no message text for them: `FormatMessage` either
/// finds none or one from another facility (`0x80270002` comes out as a
/// Network Access Protection message), so they are spelled out here. `None`
/// for anything that is not a copy engine failure, which the system can
/// describe itself.
fn copy_engine_reason(code: HRESULT) -> Option<&'static str> {
    if code.is_ok() || (code.0 as u32 >> 16) & 0x1FFF != FACILITY_SHELL {
        return None;
    }
    Some(match code {
        COPYENGINE_E_USER_CANCELLED | COPYENGINE_E_CANCELLED => "the operation was cancelled",
        COPYENGINE_E_REQUIRES_ELEVATION => "the operation requires elevation",
        COPYENGINE_E_INVALID_FILES_SRC => "invalid source path",
        COPYENGINE_E_INVALID_FILES_DEST => "invalid destination path",
        COPYENGINE_E_PATH_TOO_DEEP_SRC => "the source path is too long",
        COPYENGINE_E_PATH_TOO_DEEP_DEST => "the destination path would be too long",
        COPYENGINE_E_ROOT_DIR_SRC => "the source is a root directory",
        COPYENGINE_E_ACCESS_DENIED_SRC => "access denied to the source",
        COPYENGINE_E_ACCESS_DENIED_DEST => "access denied to the destination",
        COPYENGINE_E_PATH_NOT_FOUND_SRC => "the source does not exist or is unavailable",
        COPYENGINE_E_PATH_NOT_FOUND_DEST => "the destination does not exist or is unavailable",
        COPYENGINE_E_NET_DISCONNECT_SRC => "the source is on a disconnected network location",
        COPYENGINE_E_NET_DISCONNECT_DEST => "the destination is on a disconnected network location",
        COPYENGINE_E_SHARING_VIOLATION_SRC => "the source is in use by another process",
        COPYENGINE_E_SHARING_VIOLATION_DEST => "the destination is in use by another process",
        COPYENGINE_E_ALREADY_EXISTS_NORMAL
        | COPYENGINE_E_ALREADY_EXISTS_READONLY
        | COPYENGINE_E_ALREADY_EXISTS_SYSTEM
        | COPYENGINE_E_ALREADY_EXISTS_FOLDER
        | COPYENGINE_E_FLD_IS_FILE_DEST
        | COPYENGINE_E_FILE_IS_FLD_DEST => "the destination already exists",
        COPYENGINE_E_DISK_FULL | COPYENGINE_E_DISK_FULL_CLEAN => "the destination is full",
        COPYENGINE_E_CANT_REACH_SOURCE => "the source cannot be reached",
        COPYENGINE_E_RECYCLE_FORCE_NUKE => "the Recycle Bin is not available on this drive",
        COPYENGINE_E_RECYCLE_SIZE_TOO_BIG => "the item is too large for the Recycle Bin",
        COPYENGINE_E_RECYCLE_PATH_TOO_LONG => "the item is too deep for the Recycle Bin",
        COPYENGINE_E_RECYCLE_BIN_NOT_FOUND => "the Recycle Bin could not be found or is unavailable",
        COPYENGINE_E_DIR_NOT_EMPTY => "the directory is not empty",
        COPYENGINE_E_ACCESSDENIED_READONLY => "the item is read-only",
        COPYENGINE_E_CANNOT_MOVE_FROM_RECYCLE_BIN => "the item cannot be moved out of the Recycle Bin",
        COPYENGINE_E_INTERNET_ITEM_STORAGE_PROVIDER_ERROR | COPYENGINE_E_INTERNET_ITEM_STORAGE_PROVIDER_PAUSED => {
            "the storage provider of the item is unavailable"
        }
        COPYENGINE_E_BLOCKED_BY_EDP_POLICY => "blocked by policy",
        _ => "the shell's file operation failed",
    })
}

/// `windows error: <reason> (0x…)` for an item the shell did not process.
fn describe_item_failure(path: &Path, code: HRESULT) -> String {
    let reason = match copy_engine_reason(code) {
        Some(reason) => reason.to_string(),
        None => windows::core::Error::from(code).message(),
    };
    format!("windows error: {}: {reason} ({:#010x})", path.display(), code.0 as u32)
}

fn to_wide_path(path: impl AsRef<OsStr>) -> Vec<u16> {
    path.as_ref().encode_wide().chain(std::iter::once(0)).collect()
}

/// Converts an absolute filesystem path to the ordinary form the Shell accepts.
/// The parent was canonicalized, so it usually has a `\\?\` or `\\?\UNC\` prefix.
/// Do not strip that prefix if the ordinary name could refer to a different item.
fn to_shell_parsing_name(path: &Path) -> Result<OsString, Error> {
    let invalid_path = || Error::Os {
        code: HRESULT::from_win32(ERROR_INVALID_NAME.0).0,
        description: format!("windows error: cannot safely pass {path:?} to the Shell as an ordinary filesystem path"),
    };
    let mut components = path.components();
    let mut out = OsString::new();
    let Some(Component::Prefix(prefix)) = components.next() else { return Err(invalid_path()) };
    match prefix.kind() {
        Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => {
            // `C:` without the root separator would address the current directory on C:.
            if !matches!(components.next(), Some(Component::RootDir)) {
                return Err(invalid_path());
            }
            out.push(format!(r"{}:\", letter as char));
        }
        Prefix::UNC(host, share) | Prefix::VerbatimUNC(host, share) => {
            let share_name = share.as_encoded_bytes();
            if !is_ordinary_path_component(host)
                || !is_ordinary_path_component(share)
                || share_name.eq_ignore_ascii_case(b"pipe")
                || share_name.eq_ignore_ascii_case(b"mailslot")
            {
                return Err(invalid_path());
            }
            out.push(r"\\");
            out.push(host);
            out.push(r"\");
            out.push(share);
        }
        _ => return Err(invalid_path()),
    }
    let mut needs_separator = false;
    for component in components {
        match component {
            Component::RootDir => out.push(r"\"),
            Component::Normal(name) if is_ordinary_path_component(name) && !is_dos_device_name(name) => {
                if needs_separator {
                    out.push(r"\");
                }
                out.push(name);
                needs_separator = true;
            }
            _ => return Err(invalid_path()),
        }
    }
    Ok(out)
}

/// A canonical path without its `\\?\`, if it means the same then.
pub fn ordinary_path(path: &Path) -> Option<PathBuf> {
    to_shell_parsing_name(path).ok().map(PathBuf::from)
}

fn is_ordinary_path_component(name: &OsStr) -> bool {
    let name = name.as_encoded_bytes();
    // Ordinary parsing can trim a final dot/space or interpret `:` as a stream separator.
    !name.is_empty()
        && !matches!(name.last(), Some(b'.' | b' '))
        && !name.iter().any(|&b| matches!(b, 0..=31 | b'<' | b'>' | b':' | b'"' | b'/' | b'\\' | b'|' | b'?' | b'*'))
}

fn is_dos_device_name(name: &OsStr) -> bool {
    // DOS devices remain reserved with an extension or spaces before the first dot.
    let stem = name.as_encoded_bytes().split(|&b| b == b'.').next().unwrap().trim_ascii_end();
    ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"].iter().any(|device| stem.eq_ignore_ascii_case(device.as_bytes()))
        || (stem.len() > 3
            && (stem[..3].eq_ignore_ascii_case(b"COM") || stem[..3].eq_ignore_ascii_case(b"LPT"))
            // Windows also recognizes the ISO-8859-1 superscript digits ¹, ², and ³.
            && matches!(&stem[3..], [b'1'..=b'9'] | b"\xc2\xb9" | b"\xc2\xb2" | b"\xc2\xb3"))
}

#[derive(Clone, Default, Debug)]
pub struct PlatformTrashContext {
    #[cfg(feature = "elevation")]
    elevation: bool,
}
impl PlatformTrashContext {
    pub const fn new() -> Self {
        Self {
            #[cfg(feature = "elevation")]
            elevation: false,
        }
    }
}
impl TrashContext {
    /// Moves each item into the Recycle Bin with `ITransferSource::RecycleItem`, which only
    /// recycles.
    ///
    /// Not `IFileOperation::DeleteItem`: it deletes an item permanently when it cannot recycle
    /// it. On a network share, which has no Recycle Bin, it does so without asking. For an item
    /// larger than the Recycle Bin may hold, `FOF_WANTNUKEWARNING` makes it ask first, in a modal
    /// dialog that `FOF_NO_UI` does not suppress, so the call blocks until someone answers it,
    /// forever where nobody can see the dialog; without that flag it does not ask either. No
    /// operation flag makes it fail instead. `RecycleItem` leaves such an item where it is and
    /// says why.
    pub(crate) fn delete_specified_canonicalized(&self, full_paths: Vec<PathBuf>) -> Result<(), Error> {
        ensure_com_initialized()?;
        let recycle_bin = recycle_bin()?;
        // Every path is checked and looked up before anything is recycled, so an ambiguous
        // path or one the Shell cannot parse fails the call with nothing recycled.
        let items = parsing_names(&full_paths)?
            .iter()
            .map(|parsing_name| shell_item(parsing_name).map_err(Error::from))
            .collect::<Result<Vec<IShellItem>, Error>>()?;
        // An item that cannot be recycled does not keep the others from being recycled.
        let failures: Vec<_> =
            items.iter().filter_map(|item| recycle(item, &recycle_bin).err().map(|err| (item, err.code()))).collect();

        let Some((item, code)) = failures.first() else {
            return Ok(());
        };
        let path = unsafe { get_display_name(item, SIGDN_FILESYSPATH) }.map(PathBuf::from).unwrap_or_default();
        let mut description = describe_item_failure(&path, *code);
        if failures.len() > 1 {
            description.push_str(&format!(" (and {} more item(s))", failures.len() - 1));
        }
        Err(Error::Os { code: code.0, description })
    }

    /// Removes all files and folder paths recursively.
    pub(crate) fn delete_all_canonicalized(&self, full_paths: Vec<PathBuf>) -> Result<(), Error> {
        #[cfg(feature = "elevation")]
        if self.platform_specific.elevation {
            ensure_com_initialized()?;
            // As without the choice: one path that is not there keeps all where they are.
            for parsing_name in parsing_names(&full_paths)? {
                shell_item(parsing_name)?;
            }
            let mut errors = self.delete_all_canonicalized_with_info(full_paths)?.into_iter().filter_map(Result::err);
            let Some(mut first) = errors.next() else { return Ok(()) };
            if let (Error::Os { description, .. } | Error::Unknown { description }, more @ 1..) =
                (&mut first, errors.count())
            {
                description.push_str(&format!(" (and {more} more item(s))"));
            }
            return Err(first);
        }
        self.delete_specified_canonicalized(full_paths)
    }

    pub(crate) fn delete_all_canonicalized_with_info(&self, full_paths: Vec<PathBuf>) -> Result<Vec<Trashed>, Error> {
        ensure_com_initialized()?;
        let recycle_bin = recycle_bin()?;
        let trash = |path: &OsString| {
            let recycled = shell_item(path).and_then(|item| recycle(&item, &recycle_bin));
            let path = Path::new(path);
            match recycled {
                Ok(recycled) => Ok(recycled.and_then(|recycled| recycled_item(&recycled, &recycle_bin, path))),
                Err(err) => Err(Error::Os { code: err.code().0, description: describe_item_failure(path, err.code()) }),
            }
        };
        #[cfg_attr(not(feature = "elevation"), allow(unused_mut))]
        let mut answers: Vec<_> = parsing_names(&full_paths)?.iter().map(trash).collect();
        #[cfg(feature = "elevation")]
        if self.platform_specific.elevation {
            elevation::retry(&full_paths, &mut answers);
        }
        Ok(answers)
    }
}

fn recycle_bin() -> windows::core::Result<IShellItem> {
    unsafe { SHGetKnownFolderItem(&FOLDERID_RecycleBinFolder, KF_FLAG_DEFAULT, None) }
}

/// The paths as the Shell takes them, or an error if one of them could name another item to it.
fn parsing_names(full_paths: &[PathBuf]) -> Result<Vec<OsString>, Error> {
    full_paths.iter().map(|full_path| to_shell_parsing_name(full_path)).collect()
}

/// Moves `item` into `recycle_bin` through the transfer source of the folder that holds it.
/// Answers the new item there, if the Shell names it.
fn recycle(item: &IShellItem, recycle_bin: &IShellItem) -> windows::core::Result<Option<IShellItem>> {
    let folder = unsafe { item.GetParent() }?;
    let source: ITransferSource = unsafe { folder.BindToHandler(None, &BHID_Transfer) }?;
    match unsafe { source.RecycleItem(item, recycle_bin, TSF_NORMAL.0 as u32) } {
        Ok(recycled) => Ok(Some(recycled)),
        // The call went well and gave no item back, which the binding takes for an error.
        Err(err) if err.code().is_ok() => Ok(None),
        Err(err) => Err(err),
    }
}

/// An item by its id, as the Recycle Bin shows it. Only there it has a time of deletion: by its
/// path alone it is a file like any other.
fn item_in_bin(recycle_bin: &IShellItem, id: &OsStr) -> windows::core::Result<IShellItem2> {
    let id = to_wide_path(id);
    unsafe { SHCreateItemFromRelativeName(recycle_bin, PCWSTR(id.as_ptr()), None) }
}

/// The item as `list` gives it, from what the Shell itself made of `path`. If the bin does not
/// tell its time, that of now stands in; without an id there is no item.
fn recycled_item(recycled: &IShellItem, recycle_bin: &IShellItem, path: &Path) -> Option<TrashItem> {
    let id = unsafe { get_display_name(recycled, SIGDN_DESKTOPABSOLUTEPARSING) };
    let id = id.inspect_err(|err| warn!("The Shell does not name what it made of {path:?}: {err}")).ok()?;
    let time_deleted = item_in_bin(recycle_bin, &id).map_err(Error::from);
    let time_deleted = time_deleted.and_then(|item| unsafe { get_date_deleted_unix(&item) });
    if let Err(err) = &time_deleted {
        warn!("The Recycle Bin does not tell when it got {id:?}: {err}");
    }
    let now = || SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(-1, |since| since.as_secs() as i64);
    Some(TrashItem {
        id,
        name: path.file_name().unwrap_or_default().to_owned(),
        original_parent: path.parent().unwrap_or(Path::new("")).to_owned(),
        time_deleted: time_deleted.unwrap_or_else(|_| now()),
    })
}

pub fn list() -> Result<Vec<TrashItem>, Error> {
    ensure_com_initialized()?;
    unsafe {
        let mut item_vec = Vec::new();

        let recycle_bin = recycle_bin()?;

        let pesi: IEnumShellItems = recycle_bin.BindToHandler(None, &BHID_EnumItems)?;

        loop {
            let mut fetched_count: u32 = 0;
            let mut arr = [None];
            pesi.Next(&mut arr, Some(&mut fetched_count as *mut u32))?;

            if fetched_count == 0 {
                break;
            }

            match &arr[0] {
                Some(item) => {
                    let id = get_display_name(item, SIGDN_DESKTOPABSOLUTEPARSING)?;
                    let item2: IShellItem2 = item.cast()?;
                    let name = get_file_name(&item2)?;
                    let original_location_variant = item2.GetProperty(&SCID_ORIGINAL_LOCATION)?;
                    let original_location_bstr = PropVariantToBSTR(&original_location_variant)?;
                    let original_location = OsString::from_wide(&original_location_bstr);
                    let date_deleted = get_date_deleted_unix(&item2)?;

                    // NTFS paths are valid Unicode according to this chart:
                    // https://en.wikipedia.org/wiki/Filename#Comparison_of_filename_limitations
                    // Converting a String back to OsString doesn't do extra work
                    item_vec.push(TrashItem {
                        id,
                        name: name.into_string().map_err(|original| Error::ConvertOsString { original })?.into(),
                        original_parent: PathBuf::from(original_location),
                        time_deleted: date_deleted,
                    });
                }
                None => {
                    break;
                }
            }
        }

        Ok(item_vec)
    }
}

pub fn is_empty() -> Result<bool, Error> {
    ensure_com_initialized()?;
    unsafe {
        let recycle_bin = recycle_bin()?;
        let pesi: IEnumShellItems = recycle_bin.BindToHandler(None, &BHID_EnumItems)?;

        let mut count = 0u32;
        let mut items = [None];
        pesi.Next(&mut items, Some(&mut count as *mut u32))?;

        Ok(count == 0)
    }
}

pub fn metadata(item: &TrashItem) -> Result<TrashItemMetadata, Error> {
    ensure_com_initialized()?;
    let item = shell_item(&item.id)?;
    let is_dir = unsafe { item.GetAttributes(SFGAO_FOLDER)? } == SFGAO_FOLDER;
    let size = if is_dir {
        let pesi: IEnumShellItems = unsafe { item.BindToHandler(None, &BHID_EnumItems)? };
        let mut size = 0;
        loop {
            let mut fetched_count: u32 = 0;
            let mut arr = [None];
            unsafe { pesi.Next(&mut arr, Some(&mut fetched_count as *mut u32))? };

            if fetched_count == 0 {
                break;
            }

            match &arr[0] {
                Some(_item) => {
                    size += 1;
                }
                None => {
                    break;
                }
            }
        }
        TrashItemSize::Entries(size)
    } else {
        let item2: IShellItem2 = item.cast()?;
        TrashItemSize::Bytes(unsafe { item2.GetUInt64(&PKEY_Size)? })
    };
    Ok(TrashItemMetadata { size })
}

pub fn purge_all<I>(items: I) -> Result<(), Error>
where
    I: IntoIterator,
    <I as IntoIterator>::Item: Borrow<TrashItem>,
{
    ensure_com_initialized()?;
    let mut payloads = Vec::new();
    let result = unsafe {
        let pfo: IFileOperation = CoCreateInstance(&FileOperation as *const _, None, CLSCTX_ALL)?;
        pfo.SetOperationFlags(FOF_NO_UI)?;
        for item in items {
            let id = &item.borrow().id;
            pfo.DeleteItem(&shell_item(id)?, None)?;
            payloads.push(PathBuf::from(id));
        }
        if payloads.is_empty() {
            return Ok(());
        }
        perform_operations(&pfo, "purge")
    };
    // Those that are gone, also if others could not be purged.
    payloads.iter().for_each(|payload| remove_record_of_purged(payload));
    result
}

/// Removes what the Recycle Bin noted of an item, once the item is gone. Explorer does so when it
/// deletes one there. No function of the Shell does.
fn remove_record_of_purged(payload: &Path) {
    let Some(record) = record_of(payload) else { return };
    let gone = payload.symlink_metadata().is_err_and(|error| error.kind() == ErrorKind::NotFound);
    if !gone {
        return;
    }
    match std::fs::remove_file(&record) {
        Err(error) if error.kind() != ErrorKind::NotFound => warn!("Cannot remove the record {record:?}: {error}"),
        _ => {}
    }
}

/// The bin of a user is the folder `$Recycle.Bin\<SID>` of a drive. What was `a.txt` lies there as
/// `$R` and six more characters and `.txt`, and its record beside it has the same name with `$I`.
fn record_of(payload: &Path) -> Option<PathBuf> {
    let name: Vec<u16> = payload.file_name()?.encode_wide().collect();
    let rest = name.strip_prefix(&['$' as u16, 'R' as u16])?;
    let bin = payload.parent()?.parent()?.file_name()?;
    if !bin.eq_ignore_ascii_case("$Recycle.Bin") {
        return None;
    }
    let mut record = OsString::from("$I");
    record.push(OsString::from_wide(rest));
    Some(payload.with_file_name(record))
}

pub fn restore_all<T: Borrow<TrashItem>>(items: Vec<T>, own: fn(T) -> TrashItem) -> Result<(), Error> {
    // If a place is taken already, nothing is restored at all. A link that leads nowhere takes it too.
    for item in items.iter() {
        let path = item.borrow().original_path();
        if path.symlink_metadata().is_ok() {
            return Err(Error::RestoreCollision { path, remaining_items: items.into_iter().map(own).collect() });
        }
    }
    ensure_com_initialized()?;
    // All are looked up before the first is moved: one that has left the bin fails the call with nothing restored.
    let shell_items = items.iter().map(|item| shell_item(&item.borrow().id)).collect::<Result<Vec<_>, _>>()?;
    let mut rest = items.into_iter().zip(shell_items);
    while let Some((item, shell_item)) = rest.next() {
        match restore(item.borrow(), &shell_item) {
            Ok(()) => {}
            // The place was free a moment ago. Another program can have taken it, or an item before
            // this one whose name differs only in case.
            Err(RestoreError::PlaceTaken) => {
                let path = item.borrow().original_path();
                let remaining_items = std::iter::once(item).chain(rest.map(|(item, _)| item)).map(own).collect();
                return Err(Error::RestoreCollision { path, remaining_items });
            }
            Err(RestoreError::Failed { code, note }) => {
                let description = describe_item_failure(&item.borrow().original_path(), code) + note;
                return Err(Error::Os { code: code.0, description });
            }
        }
    }
    Ok(())
}

fn shell_item(path: impl AsRef<OsStr>) -> windows::core::Result<IShellItem> {
    let wide_path = to_wide_path(path);
    unsafe { SHCreateItemFromParsingName(PCWSTR(wide_path.as_ptr()), None) }
}

enum RestoreError {
    /// Something is where the item was. The item is in the bin.
    PlaceTaken,
    Failed {
        code: HRESULT,
        /// What the code does not say.
        note: &'static str,
    },
}

impl RestoreError {
    /// What a move to the place of the item says.
    fn of_move(error: windows::core::Error) -> Self {
        if is_collision(error.code()) {
            Self::PlaceTaken
        } else {
            Self::from(error)
        }
    }
}

impl From<windows::core::Error> for RestoreError {
    fn from(error: windows::core::Error) -> Self {
        Self::Failed { code: error.code(), note: "" }
    }
}

/// Moves an item out of the Recycle Bin to where it was, with `ITransferSource::MoveItem`. It fails
/// if something is there, and the item stays in the bin.
///
/// Not `IFileOperation::MoveItem`: with `FOF_NO_UI` it replaces what is there without asking, and
/// that is lost for good.
fn restore(item: &TrashItem, shell_item: &IShellItem) -> Result<(), RestoreError> {
    // As Explorer does. If it fails, the lookup of the folder says why.
    let _ = std::fs::create_dir_all(&item.original_parent);
    let folder = self::shell_item(&item.original_parent)?;
    let name = to_wide_path(&item.name);
    unsafe {
        let source: ITransferSource = shell_item.GetParent()?.BindToHandler(None, &BHID_Transfer)?;
        match source.MoveItem(shell_item, &folder, PCWSTR(name.as_ptr()), TSF_FAIL_EXIST.0 as u32) {
            Ok(_restored) => Ok(()),
            // The folder can lead to another drive by now.
            Err(error) if error.code() == HRESULT::from_win32(ERROR_NOT_SAME_DEVICE.0) => restore_by_copy(item),
            Err(error) => Err(RestoreError::of_move(error)),
        }
    }
}

/// Like `restore`, to another drive. The item leaves the bin once all of it is back.
fn restore_by_copy(item: &TrashItem) -> Result<(), RestoreError> {
    let in_bin = Path::new(&item.id);
    let copy = copy::Copy::new(in_bin, &item.original_parent, &item.name)?;
    let restored = copy.take_place().map_err(RestoreError::of_move)?;
    // Not by the Shell, which does not say why something stays.
    let removed = copy::remove(in_bin);
    // Should another program have emptied the bin by now, the copy is all there is.
    let Err(error) = removed.or_else(|error| if in_bin.symlink_metadata().is_ok() { Err(error) } else { Ok(()) })
    else {
        let id = to_wide_path(&item.id);
        unsafe { SHChangeNotify(SHCNE_DELETE, SHCNF_PATHW, Some(id.as_ptr().cast()), None) };
        return Ok(());
    };
    let code = windows::core::Error::from(error).code();
    // A file is still whole in the bin. Of a folder a part may be gone from there.
    if restored.symlink_metadata().is_ok_and(|metadata| metadata.is_dir()) {
        let note = "; all of it is back where it was, and what could not be removed is still in the Recycle Bin";
        return Err(RestoreError::Failed { code, note });
    }
    if let Err(error) = copy::remove(&restored) {
        warn!("Cannot remove the copy {restored:?}: {error}");
    }
    Err(RestoreError::Failed { code, note: "" })
}

fn is_collision(code: HRESULT) -> bool {
    code == HRESULT::from_win32(ERROR_ALREADY_EXISTS.0)
        || code == HRESULT::from_win32(ERROR_FILE_EXISTS.0)
        || matches!(
            code,
            COPYENGINE_E_ALREADY_EXISTS_NORMAL
                | COPYENGINE_E_ALREADY_EXISTS_READONLY
                | COPYENGINE_E_ALREADY_EXISTS_SYSTEM
                | COPYENGINE_E_ALREADY_EXISTS_FOLDER
                | COPYENGINE_E_FLD_IS_FILE_DEST
                | COPYENGINE_E_FILE_IS_FLD_DEST
        )
}

fn perform_operations(pfo: &IFileOperation, action: &str) -> Result<(), Error> {
    unsafe {
        pfo.PerformOperations()?;
        // The Shell can return success even if it skipped or aborted some operations.
        check_operations_aborted(pfo.GetAnyOperationsAborted(), action)
    }
}

fn check_operations_aborted(aborted: windows::core::Result<BOOL>, action: &str) -> Result<(), Error> {
    if aborted?.as_bool() {
        return Err(Error::Unknown {
            description: format!(
                "Windows Shell aborted one or more {action} operations; some items may already have been processed"
            ),
        });
    }
    Ok(())
}

/// The file name of a Recycle Bin item as it was before deletion, extension
/// included.
///
/// Not a display name: inside the Recycle Bin folder every `SIGDN_*` name
/// (and `PKEY_ItemNameDisplay`) follows Explorer's "Hide extensions for known
/// file types" setting, which is on by default, so `report.txt` would be
/// listed — and restored — as `report`, and `a.txt` and `a.png` as twins.
/// `PKEY_FileName` is the name itself.
unsafe fn get_file_name(psi: &IShellItem2) -> Result<OsString, Error> {
    let name = psi.GetString(&PKEY_FileName)?;
    let result = wstr_to_os_string(name);
    CoTaskMemFree(Some(name.0 as *const c_void));
    Ok(result)
}

unsafe fn get_display_name(psi: &IShellItem, sigdnname: SIGDN) -> Result<OsString, Error> {
    let name = psi.GetDisplayName(sigdnname)?;
    let result = wstr_to_os_string(name);
    CoTaskMemFree(Some(name.0 as *const c_void));
    Ok(result)
}

unsafe fn wstr_to_os_string(wstr: PWSTR) -> OsString {
    let mut len = 0;
    while *(wstr.0.offset(len)) != 0 {
        len += 1;
    }
    let wstr_slice = std::slice::from_raw_parts(wstr.0, len as usize);
    OsString::from_wide(wstr_slice)
}

unsafe fn get_date_deleted_unix(item: &IShellItem2) -> Result<i64, Error> {
    /// January 1, 1970 as Windows file time
    const EPOCH_AS_FILETIME: u64 = 116444736000000000;
    const HUNDREDS_OF_NANOSECONDS: u64 = 10000000;

    let rel_to_linux_epoch = get_date_deleted(item)? - EPOCH_AS_FILETIME;
    let seconds_since_unix_epoch = rel_to_linux_epoch / HUNDREDS_OF_NANOSECONDS;

    Ok(seconds_since_unix_epoch as i64)
}

unsafe fn get_date_deleted(item: &IShellItem2) -> Result<u64, Error> {
    let time = item.GetFileTime(&SCID_DATE_DELETED)?;
    Ok(((time.dwHighDateTime as u64) << 32) | (time.dwLowDateTime as u64))
}

pub fn deletion_filetime(item: &TrashItem) -> Result<u64, Error> {
    ensure_com_initialized()?;
    // The record of the bin outlives an item that was restored. The item itself does not.
    shell_item(&item.id)?;
    let item = item_in_bin(&recycle_bin()?, &item.id)?;
    unsafe { get_date_deleted(&item) }
}

struct CoInitializer {}
impl CoInitializer {
    fn new() -> Result<Self, Error> {
        #[cfg(not(any(feature = "coinit_multithreaded", feature = "coinit_apartmentthreaded")))]
        compile_error!("Either the `coinit_multithreaded` or the `coinit_apartmentthreaded` feature must be specified");
        let mut init_mode =
            if cfg!(feature = "coinit_apartmentthreaded") { COINIT_APARTMENTTHREADED } else { COINIT_MULTITHREADED };

        // These flags can be combined with either of coinit_multithreaded or coinit_apartmentthreaded.
        if cfg!(feature = "coinit_disable_ole1dde") {
            init_mode |= COINIT_DISABLE_OLE1DDE;
        }
        if cfg!(feature = "coinit_speed_over_memory") {
            init_mode |= COINIT_SPEED_OVER_MEMORY;
        }
        unsafe { CoInitializeEx(None, init_mode) }.ok().map_err(|err| Error::Os {
            code: err.code().0,
            description: format!("windows error: CoInitializeEx failed: {err}"),
        })?;
        Ok(Self {})
    }
}
impl Drop for CoInitializer {
    fn drop(&mut self) {
        // Balance every successful CoInitializeEx (including S_FALSE) on the calling thread.
        unsafe {
            CoUninitialize();
        }
    }
}
thread_local! {
    static CO_INITIALIZER: OnceCell<CoInitializer> = const { OnceCell::new() };
}
fn ensure_com_initialized() -> Result<(), Error> {
    CO_INITIALIZER.with(|initializer| {
        if initializer.get().is_none() {
            // Cache only success: a caller can release an incompatible apartment and retry.
            let _ = initializer.set(CoInitializer::new()?);
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::{
        check_operations_aborted, copy_engine_reason, ensure_com_initialized, record_of, to_shell_parsing_name, Error,
    };
    use std::path::Path;
    use windows::{
        core::{BOOL, HRESULT},
        Win32::{
            Foundation::{ERROR_INVALID_NAME, E_ACCESSDENIED, RPC_E_CHANGED_MODE},
            System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_MULTITHREADED},
            UI::Shell::{
                COPYENGINE_E_ACCESS_DENIED_SRC, COPYENGINE_E_REQUIRES_ELEVATION, COPYENGINE_S_DONT_PROCESS_CHILDREN,
            },
        },
    };

    #[test]
    fn copy_engine_failures_get_their_own_words() {
        assert_eq!(copy_engine_reason(COPYENGINE_E_REQUIRES_ELEVATION), Some("the operation requires elevation"));
        assert_eq!(copy_engine_reason(COPYENGINE_E_ACCESS_DENIED_SRC), Some("access denied to the source"));
        // Unlisted copy engine failures still are not handed to FormatMessage.
        assert_eq!(copy_engine_reason(HRESULT(0x8027_00FF_u32 as i32)), Some("the shell's file operation failed"));
        // A success code of the copy engine is no failure.
        assert_eq!(copy_engine_reason(COPYENGINE_S_DONT_PROCESS_CHILDREN), None);
        // Other facilities: the system's own message is right.
        assert_eq!(copy_engine_reason(E_ACCESSDENIED), None);
    }

    #[test]
    fn successful_file_operations_can_still_be_aborted() {
        for action in ["restore", "purge"] {
            assert!(check_operations_aborted(Ok(BOOL(0)), action).is_ok());
            assert!(matches!(
                check_operations_aborted(Ok(BOOL(1)), action),
                Err(Error::Unknown { description }) if description.contains(action) && description.contains("aborted")
            ));
        }
        assert!(matches!(
            check_operations_aborted(Err(E_ACCESSDENIED.into()), "restore"),
            Err(Error::Os { code, .. }) if code == E_ACCESSDENIED.0
        ));
    }

    #[test]
    fn incompatible_com_apartment_returns_an_error_without_preventing_retry() {
        std::thread::spawn(|| {
            let other_mode = if cfg!(feature = "coinit_apartmentthreaded") {
                COINIT_MULTITHREADED
            } else {
                COINIT_APARTMENTTHREADED
            };
            {
                unsafe { CoInitializeEx(None, other_mode) }.ok().unwrap();
                scopeguard::defer!(unsafe { CoUninitialize() });
                for _ in 0..2 {
                    assert!(
                        matches!(ensure_com_initialized(), Err(Error::Os { code, .. }) if code == RPC_E_CHANGED_MODE.0)
                    );
                }
            }
            ensure_com_initialized().unwrap();
            ensure_com_initialized().unwrap();
        })
        .join()
        .unwrap();
    }

    #[test]
    fn only_an_item_of_the_bin_has_a_record() {
        let record = |path: &str| record_of(Path::new(path)).map(|path| path.into_os_string().into_string().unwrap());
        let of = |path: &str, expected: &str| assert_eq!(record(path).as_deref(), Some(expected));
        of(r"D:\$RECYCLE.BIN\S-1-5-21-1\$RABCDEF.txt", r"D:\$RECYCLE.BIN\S-1-5-21-1\$IABCDEF.txt");
        of(r"C:\$Recycle.Bin\S-1-5-21-1\$RRRRRRR", r"C:\$Recycle.Bin\S-1-5-21-1\$IRRRRRR");
        for path in [
            r"D:\folder\S-1-5-21-1\$RABCDEF.txt",
            r"D:\$RECYCLE.BIN\S-1-5-21-1\$RABCDEF\$RABCDEF",
            r"D:\$RECYCLE.BIN\S-1-5-21-1\$IABCDEF.txt",
            r"D:\$RECYCLE.BIN\S-1-5-21-1\other.txt",
            r"D:\$RABCDEF.txt",
            r"D:\",
            "",
        ] {
            assert_eq!(record(path), None, "{path}");
        }
    }

    fn convert(path: &str) -> String {
        to_shell_parsing_name(Path::new(path)).unwrap().into_string().unwrap()
    }

    fn assert_rejected(path: &str) {
        let result = to_shell_parsing_name(Path::new(path));
        assert!(
            matches!(result, Err(Error::Os { code, .. }) if code == HRESULT::from_win32(ERROR_INVALID_NAME.0).0),
            "{path:?}: {result:?}"
        );
    }

    #[test]
    fn verbatim_disk_becomes_plain_disk() {
        assert_eq!(convert(r"\\?\C:\dir\file.txt"), r"C:\dir\file.txt");
    }

    #[test]
    fn verbatim_unc_becomes_plain_unc() {
        // What `canonicalize` returns for a mapped drive or a UNC path.
        // Before the fix this came out as `UNC\host\share\dir\file.txt`,
        // which the shell reads as a relative path (issue #55).
        assert_eq!(convert(r"\\?\UNC\host\share\dir\file.txt"), r"\\host\share\dir\file.txt");
    }

    #[test]
    fn ordinary_absolute_paths_are_unchanged() {
        assert_eq!(convert(r"C:\dir\file.txt"), r"C:\dir\file.txt");
        assert_eq!(convert(r"\\host\share\dir\file.txt"), r"\\host\share\dir\file.txt");
    }

    #[test]
    fn drive_root_keeps_its_backslash() {
        // `C:` alone would mean the current directory on C:, not the root.
        assert_eq!(convert(r"\\?\C:\"), r"C:\");
        assert_eq!(convert(r"C:\"), r"C:\");
    }

    #[test]
    fn share_root_with_and_without_trailing_backslash() {
        assert_eq!(convert(r"\\?\UNC\host\share"), r"\\host\share");
        assert_eq!(convert(r"\\?\UNC\host\share\"), r"\\host\share\");
    }

    #[test]
    fn relative_and_device_paths_are_rejected() {
        for path in [
            "",
            r"dir\file.txt",
            r"\dir\file.txt",
            r"C:stream",
            r"\\?\C:",
            r"\\?\pictures\file.txt",
            r"\\.\pipe\name",
            r"\\?\UNC\host\PiPe\name",
            r"\\?\UNC\host\mailslot\name",
        ] {
            assert_rejected(path);
        }
    }

    #[test]
    fn ambiguous_names_are_rejected_before_shell_lookup() {
        for path in [
            r"\\?\C:\dir\file.txt.",
            r"\\?\C:\dir\file.txt ",
            r"\\?\C:\dir.\file.txt",
            r"\\?\C:\dir \file.txt",
            r"\\?\C:\dir\..\file.txt",
            r"\\?\C:\dir\file.txt:stream",
            r"\\?\C:\dir\file.txt::$DATA",
            r"\\?\C:\dir/subdir\file.txt",
            "\\\\?\\C:\\dir\\file.txt\0suffix",
            r"\\?\UNC\host\share\file.txt ",
            r"\\?\UNC\host\share.\file.txt",
            r"\\?\UNC\.\share\file.txt",
        ] {
            assert_rejected(path);
        }
    }

    #[test]
    fn dos_device_names_are_rejected_but_similar_filenames_are_not() {
        for name in [
            "CoN.txt",
            "PRN",
            "AUX .txt",
            "NUL.tar.gz",
            "CONIN$",
            "CONOUT$.txt",
            "com1.txt",
            "LPT9",
            "COM².txt",
            "lpt¹",
        ] {
            assert_rejected(&format!(r"\\?\C:\dir\{name}"));
        }
        for name in ["COM10.txt", "AUXiliary.txt", "LPT²extra", ".nul", "space .txt"] {
            assert_eq!(convert(&format!(r"\\?\C:\dir\{name}")), format!(r"C:\dir\{name}"));
        }
    }

    #[test]
    fn spaces_dots_and_non_ascii_names_survive() {
        assert_eq!(
            convert(r"\\?\UNC\nas-01\My Photos\2026.09 trip\日本語 ファイル.jpg"),
            r"\\nas-01\My Photos\2026.09 trip\日本語 ファイル.jpg"
        );
        assert_eq!(convert(r"\\?\C:\a.b\c..d\file.tar.gz"), r"C:\a.b\c..d\file.tar.gz");
    }

    #[test]
    fn trailing_and_doubled_separators_are_dropped() {
        // `components()` normalizes these; the shell accepts either form.
        assert_eq!(convert(r"\\?\C:\dir\"), r"C:\dir");
        assert_eq!(convert(r"\\?\C:\dir\\file.txt"), r"C:\dir\file.txt");
        assert_eq!(convert(r"\\?\UNC\host\share\dir\\file.txt"), r"\\host\share\dir\file.txt");
    }

    #[test]
    fn long_paths_are_not_truncated() {
        let deep = (0..40).map(|i| format!("folder{i:02}")).collect::<Vec<_>>().join(r"\");
        let input = format!(r"\\?\UNC\host\share\{deep}\file.txt");
        let expected = format!(r"\\host\share\{deep}\file.txt");
        assert!(input.len() > 260);
        assert_eq!(convert(&input), expected);
    }
}
