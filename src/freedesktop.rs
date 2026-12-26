//! This implementation will manage the trash according to the Freedesktop Trash specification,
//! version 1.0 found at <https://specifications.freedesktop.org/trash/1.0/>
//!
//! Most -if not all- Linux based desktop operating systems implement the Trash according to this specification.
//! In other words: I looked, but I could not find any Linux based desktop OS that used anything else than the
//! Freedesktop Trash specification.
//!

use std::{
    borrow::{Borrow, Cow},
    collections::{HashMap, HashSet},
    ffi::{OsStr, OsString},
    fs::{self, File, OpenOptions},
    io::{BufRead, BufReader, ErrorKind, Write},
    os::unix::{
        ffi::{OsStrExt, OsStringExt},
        fs::PermissionsExt,
    },
    path::{Component, Path, PathBuf},
};

use log::{debug, warn};

use crate::{Error, TrashContext, TrashItem, TrashItemMetadata, TrashItemSize, Trashed};

#[cfg(target_os = "linux")]
#[path = "common_mount.rs"]
pub mod common_mount;
#[path = "copy.rs"]
mod copy;

use copy::{move_by_copy, CopyError};

type FsError = (PathBuf, std::io::Error);

#[derive(Clone, Default, Debug)]
pub struct PlatformTrashContext {
    home_trash_only: bool,
}
impl PlatformTrashContext {
    pub const fn new() -> Self {
        Self { home_trash_only: false }
    }
}
impl TrashContext {
    /// Linux, BSD: whether everything goes into the home trash, from other drives too.
    ///
    /// Without it, which is how it begins, what lies on another drive goes into the trash of that
    /// drive, as the specification has it: a folder `.Trash-$UID` at its top. That is a rename, and
    /// done at once.
    ///
    /// With it, there is one trash for all. But what comes from another drive has to be **copied**:
    /// it takes as long as a copy does, and room in the home folder until it is purged. The copy is
    /// made whole and written to the disk before the original is removed. If the home trash cannot
    /// take it, for want of room or of the right to write there, that is an error, and the file
    /// stays where it is. It does not go into the trash of its drive then.
    ///
    /// The copy has the content, the rights and the times of the original, and links stay links.
    /// Extended attributes and access control lists are not copied.
    ///
    /// # Example
    ///
    /// ```
    /// use trash2::TrashContext;
    /// # #[allow(dead_code)] mod place { include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/place/mod.rs")); }
    /// # let place = place::Place::enter();
    /// # std::fs::write("delete_me", "").unwrap();
    ///
    /// let trash = TrashContext::new().home_trash_only(true);
    /// trash.delete("delete_me").unwrap();
    /// ```
    pub const fn home_trash_only(mut self, only: bool) -> Self {
        self.platform_specific.home_trash_only = only;
        self
    }

    pub(crate) fn delete_all_canonicalized(&self, full_paths: Vec<PathBuf>) -> Result<(), Error> {
        let mut trasher = Trasher::new(self)?;
        full_paths.into_iter().try_for_each(|path| trasher.trash(&path).map(|_item| ()))
    }

    pub(crate) fn delete_all_canonicalized_with_info(&self, full_paths: Vec<PathBuf>) -> Result<Vec<Trashed>, Error> {
        let mut trasher = Trasher::new(self)?;
        Ok(full_paths.into_iter().map(|path| trasher.trash(&path).map(Some)).collect())
    }
}

/// Finds the right trash for each file.
struct Trasher {
    home_trash_only: bool,
    home_trash: PathBuf,
    /// The same as `list` calls it, which can lead over a link.
    home_trash_as_listed: PathBuf,
    sorted_mount_points: Vec<PathBuf>,
    #[cfg(target_os = "linux")]
    mounts: Option<common_mount::Mounts>,
}

impl Trasher {
    fn new(context: &TrashContext) -> Result<Self, Error> {
        let home_trash_as_listed = home_trash()?;
        Ok(Self {
            home_trash_only: context.platform_specific.home_trash_only,
            home_trash: canonicalize_path_or_parents(&home_trash_as_listed)?,
            home_trash_as_listed,
            sorted_mount_points: get_sorted_mount_points()?,
            #[cfg(target_os = "linux")]
            mounts: None,
        })
    }

    fn trash(&mut self, path: &Path) -> Result<TrashItem, Error> {
        let item = |trash: &Path, receipt: Receipt| TrashItem {
            id: trash.join("info").join(receipt.file_name).into(),
            name: path.file_name().unwrap_or_default().to_owned(),
            original_parent: path.parent().unwrap_or(Path::new("/")).to_owned(),
            time_deleted: receipt.time_deleted,
        };
        let to_home_trash = || {
            let receipt = move_to_trash(path, &self.home_trash, None).map_err(|(p, e)| fs_error(p, e))?;
            Ok(item(&self.home_trash_as_listed, receipt))
        };

        debug!("Deleting {:?}", path);
        let home_trash_topdir = get_first_topdir_containing_path(&self.home_trash, &self.sorted_mount_points);
        debug!("The 'home trash' topdir is {:?}", home_trash_topdir);
        let topdir = get_first_topdir_containing_path(path, &self.sorted_mount_points);
        debug!("The topdir of this file is {:?}", topdir);
        if topdir == home_trash_topdir {
            debug!("The topdir was identical to the 'home trash' topdir, so moving to the home trash.");
            // Note that the following function creates the trash folder
            // and its required subfolders in case they don't exist.
            return to_home_trash();
        }
        // A bind mount shows a filesystem that may be that of the home trash as well. The
        // file then belongs there, and gets there if a rename can bring it there.
        #[cfg(target_os = "linux")]
        {
            let mounts = self.mounts.get_or_insert_with(common_mount::Mounts::read);
            if let Some(receipt) = move_to_home_trash_of_same_filesystem(path, &self.home_trash, mounts) {
                return Ok(item(&self.home_trash_as_listed, receipt));
            }
        }
        if self.home_trash_only {
            // By copy. What fails is said, and nothing goes elsewhere instead.
            return to_home_trash();
        }
        // Try the per-volume trash first ($topdir/.Trash/$uid or
        // $topdir/.Trash-$uid).  When that fails because the
        // mount-point root is not writable, fall back to the home
        // trash - the spec says an implementation "MUST either
        // trash the file into the user's home trash or refuse to
        // trash it" when per-volume trash is unavailable.
        let uid = unsafe { libc::getuid() };
        let mut trashed = None;
        let result = execute_on_mounted_trash_folders(uid, topdir, true, true, |trash_path| {
            let receipt = move_to_trash(path, &trash_path, Some(topdir))?;
            trashed = Some(item(&trash_path, receipt));
            Ok(())
        });
        match (result, trashed) {
            (_, Some(item)) => Ok(item),
            (Err((_, e)), None) if e.kind() == ErrorKind::PermissionDenied => {
                debug!("Per-volume trash on {:?} failed ({}), falling back to home trash.", topdir, e);
                to_home_trash()
            }
            (Err((p, e)), None) => Err(fs_error(p, e)),
            (Ok(()), None) => Err(Error::Unknown { description: format!("No trash was found for {path:?}") }),
        }
    }
}

/// What was written down for an item in the `info` folder of its trash.
struct Receipt {
    file_name: OsString,
    /// As `list` reads it from there.
    time_deleted: i64,
}

pub fn list() -> Result<Vec<TrashItem>, Error> {
    Ok(list_trash_folders(eval_trash_folders()?))
}

fn list_trash_folders(EvaluatedTrashFolders { trash_folders, home_error }: EvaluatedTrashFolders) -> Vec<TrashItem> {
    if trash_folders.is_empty() {
        warn!("No trash folder was found. The error when looking for the 'home trash' was: {:?}", home_error);
    }
    let mut result = Vec::new();
    for (folder, base) in trash_folders {
        let info_folder = folder.join("info");
        if !info_folder.is_dir() {
            warn!("The path {:?} did not point to a directory, skipping this trash folder.", info_folder);
            continue;
        }
        let read_dir = match std::fs::read_dir(&info_folder) {
            Ok(d) => d,
            Err(e) => {
                // After all the earlier checks, it's still possible that the directory does not exist at this point (or is not readable)
                // because another process may have deleted it or modified its access rights in the meantime.
                // So let's just pring a warning and continue to the rest of the folders
                warn!("The trash info folder {:?} could not be read. Error was {:?}", info_folder, e);
                continue;
            }
        };
        'trash_item: for entry in read_dir {
            let info_entry = match entry {
                Ok(entry) => entry,
                Err(e) => {
                    // Another thread or process may have removed that entry by now
                    debug!("Tried resolving the trash info `DirEntry` but it failed with: '{}'", e);
                    continue;
                }
            };
            // Entrty should really be an info file but better safe than sorry
            let file_type = match info_entry.file_type() {
                Ok(f_type) => f_type,
                Err(e) => {
                    // Another thread or process may have removed that entry by now
                    debug!("Tried getting the file type of the trash info `DirEntry` but failed with: {}", e);
                    continue;
                }
            };
            let info_path = info_entry.path();
            if !file_type.is_file() {
                warn!("Found an item that's not a file, among the trash info files. This is unexpected. The path to the item is: '{:?}'", info_path);
                continue;
            }
            let info_file = match File::open(&info_path) {
                Ok(file) => file,
                Err(e) => {
                    // Another thread or process may have removed that entry by now
                    debug!("Tried opening the trash info '{:?}' but failed with: {}", info_path, e);
                    continue;
                }
            };
            let id = info_path.clone().into();
            let mut name = None;
            let mut original_parent: Option<PathBuf> = None;
            #[cfg_attr(not(feature = "jiff"), allow(unused_mut))]
            let mut time_deleted = None;
            let mut path_seen = false;
            let mut date_seen = false;

            let info_reader = BufReader::new(info_file);
            // The first line must be "[Trash Info]".
            let mut lines = info_reader.lines();
            if !matches!(lines.next(), Some(Ok(header)) if header.trim() == "[Trash Info]") {
                warn!("Invalid trash info header: {:?}", info_path);
                continue;
            }
            for line_result in lines {
                let line = match line_result {
                    Ok(line) => line,
                    Err(error) => {
                        warn!("Cannot read trash info {:?}: {}", info_path, error);
                        continue 'trash_item;
                    }
                };
                // Trash specification §6: extra lines are ignored and the first
                // occurrence of each key wins. Split once: '=' is valid in paths.
                let Some((key, value)) = line.split_once('=') else { continue };
                let key = key.trim();
                if key == "Path" && !path_seen {
                    path_seen = true;
                    // Ignore surrounding whitespace before decoding filename bytes.
                    let value = value.trim();
                    let path = decode_uri_path(Path::new(value));
                    if path.file_name().is_none()
                        || path.as_os_str().as_bytes().contains(&0)
                        || (path.is_relative() && path.components().any(|c| c == Component::ParentDir))
                    {
                        warn!("Invalid original path in {:?}", info_path);
                        continue 'trash_item;
                    }
                    let path = if path.is_relative() { base.join(path) } else { path };
                    name = path.file_name().map(OsStr::to_owned);
                    original_parent = path.parent().map(Path::to_owned);
                } else if key == "DeletionDate" && !date_seen {
                    date_seen = true;
                    #[cfg(feature = "jiff")]
                    {
                        use jiff::civil::DateTime;
                        let value = value.trim();
                        let parsed_time = DateTime::strptime("%Y-%m-%dT%H:%M:%S", value);
                        let naive_local = match parsed_time {
                            Ok(t) => t,
                            Err(e) => {
                                log::error!("Failed to parse the deletion date of the trash item {:?}. The deletion date was '{}'. Parse error was: {:?}", name, value, e);
                                continue 'trash_item;
                            }
                        };
                        match deletion_timestamp(naive_local, &local_timezone()) {
                            Some(time) => time_deleted = Some(time),
                            None => {
                                log::error!(
                                    "Failed to convert the local time to a UTC time. Local time was {:?}",
                                    naive_local
                                );
                                continue 'trash_item;
                            }
                        }
                    }
                }
            }
            if let Some(name) = name {
                if let Some(original_parent) = original_parent {
                    if time_deleted.is_none() {
                        warn!("Could not determine the deletion time of the trash item. (The `DeletionDate` field is probably missing from the info file.) The info file path is: '{:?}'", info_path);
                    }
                    result.push(TrashItem { id, name, original_parent, time_deleted: time_deleted.unwrap_or(-1) });
                } else {
                    warn!("Could not determine the original parent folder of the trash item. (The `Path` field is probably missing from the info file.) The info file path is: '{:?}'", info_path);
                }
            } else {
                warn!("Could not determine the name of the trash item. (The `Path` field is probably missing from the info file.) The info file path is: '{:?}'", info_path);
            }
        }
    }
    result
}

pub fn is_empty() -> Result<bool, Error> {
    let trash_folders = trash_folders()?;

    if trash_folders.is_empty() {
        return Ok(true);
    }

    for folder in trash_folders {
        // We're only concerned if the trash contains any files
        // Therefore, we only need to check if the bin itself is empty
        let bin = folder.join("files");
        match bin.read_dir() {
            Ok(mut entries) => {
                if let Some(Ok(_)) = entries.next() {
                    return Ok(false);
                }
            }
            Err(e) => {
                warn!("The trash files folder {:?} could not be read. Error was {:?}", bin, e);
            }
        }
    }

    Ok(true)
}

pub fn trash_folders() -> Result<HashSet<PathBuf>, Error> {
    let EvaluatedTrashFolders { trash_folders, home_error } = eval_trash_folders()?;

    if trash_folders.is_empty() {
        return match home_error {
            Some(e) => Err(e),
            None => Err(Error::Unknown {
                description: "Could not find a valid 'home trash' nor valid trashes on other mount points".into(),
            }),
        };
    }

    Ok(trash_folders.into_keys().collect())
}

struct EvaluatedTrashFolders {
    // Trash directory -> base for relative paths in its receipts.
    trash_folders: HashMap<PathBuf, PathBuf>,
    home_error: Option<Error>,
}

fn eval_trash_folders() -> Result<EvaluatedTrashFolders, Error> {
    let uid = unsafe { libc::getuid() };
    discover_trash_folders(home_trash(), &get_sorted_mount_points()?, uid)
}

fn discover_trash_folders(
    home: Result<PathBuf, Error>,
    mount_points: &[PathBuf],
    uid: u32,
) -> Result<EvaluatedTrashFolders, Error> {
    let mut trash_folders = HashMap::new();
    // The home trash may not exist as long as there are other trash folders.
    let home_error;
    match home {
        Ok(home_trash) => {
            if !home_trash.is_dir() {
                home_error = Some(Error::Unknown {
                    description:
                        "The 'home trash' either does not exist or is not a directory (or a link pointing to a dir)"
                            .into(),
                });
            } else {
                let data_dir = home_trash.parent().expect("home trash has a data directory").to_owned();
                trash_folders.insert(home_trash, data_dir);
                home_error = None;
            }
        }
        Err(e) => {
            home_error = Some(e);
        }
    }

    // Keep the source volume as the base, even when the trash directory is itself a mount point.
    for mount in mount_points {
        execute_on_mounted_trash_folders(uid, mount, false, false, |trash_path| {
            trash_folders.entry(trash_path).or_insert_with(|| mount.clone());
            Ok(())
        })
        .map_err(|(p, e)| fs_error(p, e))?;
    }

    Ok(EvaluatedTrashFolders { trash_folders, home_error })
}
pub fn metadata(item: &TrashItem) -> Result<TrashItemMetadata, Error> {
    // When purging an item the "in-trash" filename must be parsed from the trashinfo filename
    // which is the filename in the `id` field.
    let info_file = &item.id;

    let file = restorable_file_in_trash_from_info_file(info_file);
    let metadata = trash_file_metadata(&file)?;
    let is_dir = metadata.is_dir();
    let size = if is_dir {
        TrashItemSize::Entries(fs::read_dir(&file).map_err(|e| fs_error(&file, e))?.count())
    } else {
        TrashItemSize::Bytes(metadata.len())
    };
    Ok(TrashItemMetadata { size })
}

fn trash_file_metadata(path: &Path) -> Result<fs::Metadata, Error> {
    fs::symlink_metadata(path).map_err(|error| {
        let error = if error.kind() == ErrorKind::NotFound {
            std::io::Error::new(ErrorKind::NotFound, "trash item referenced by .trashinfo is missing from trash/files")
        } else {
            error
        };
        fs_error(path, error)
    })
}

pub fn purge_all<I>(items: I) -> Result<(), Error>
where
    I: IntoIterator,
    <I as IntoIterator>::Item: Borrow<TrashItem>,
{
    for item in items.into_iter() {
        // When purging an item the "in-trash" filename must be parsed from the trashinfo filename
        // which is the filename in the `id` field.
        let info_file = &item.borrow().id;

        // A bunch of unwraps here. This is fine because if any of these fail that means
        // that either there's a bug in this code or the target system didn't follow
        // the specification.
        let file = restorable_file_in_trash_from_info_file(info_file);
        if file.is_dir() {
            std::fs::remove_dir_all(&file).map_err(|e| fs_error(&file, e))?;
        // TODO Update directory size cache if there's one.
        } else {
            // Ignore the error if the file is already missing.
            match std::fs::remove_file(&file) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(fs_error(&file, e)),
            }
        }
        std::fs::remove_file(info_file).map_err(|e| fs_error(info_file, e))?;
    }

    Ok(())
}

fn restorable_file_in_trash_from_info_file(info_file: impl AsRef<std::ffi::OsStr>) -> PathBuf {
    let info_file = info_file.as_ref();
    let trash_folder = Path::new(info_file).parent().unwrap().parent().unwrap();
    let name_in_trash = Path::new(info_file).file_stem().unwrap();
    trash_folder.join("files").join(name_in_trash)
}

pub fn restore_all<T: Borrow<TrashItem>>(items: Vec<T>, own: fn(T) -> TrashItem) -> Result<(), Error> {
    // Simply read the items' original location from the infofile and attemp to move the items there
    // and delete the infofile if the move operation was sucessful.

    let mut iter = items.into_iter();
    while let Some(owned_or_not) = iter.next() {
        let item: &TrashItem = owned_or_not.borrow();
        // The "in-trash" filename must be parsed from the trashinfo filename
        // which is the filename in the `id` field.
        let info_file = &item.id;

        // A bunch of unwraps here. This is fine because if any of these fail that means
        // that either there's a bug in this code or the target system didn't follow
        // the specification.
        let file = restorable_file_in_trash_from_info_file(info_file);
        let metadata = trash_file_metadata(&file)?;
        // TODO add option to forcefully replace any target at the restore location
        // if it already exists.
        let original_path = item.original_path();
        // Make sure the parent exists so that `create_dir` doesn't faile due to that.
        std::fs::create_dir_all(&item.original_parent).map_err(|e| fs_error(&item.original_parent, e))?;
        let mut collision = false;
        if metadata.is_dir() {
            // NOTE create_dir_all succeeds when the path already exist but create_dir
            // fails with `std::io::ErrorKind::AlreadyExists`.
            if let Err(e) = std::fs::create_dir(&original_path) {
                if e.kind() == std::io::ErrorKind::AlreadyExists {
                    collision = true;
                } else {
                    return Err(fs_error(&original_path, e));
                }
            }
        } else {
            // File or symlink
            if let Err(e) = OpenOptions::new().create_new(true).write(true).open(&original_path) {
                if e.kind() == std::io::ErrorKind::AlreadyExists {
                    collision = true;
                } else {
                    return Err(fs_error(&original_path, e));
                }
            }
        }
        let restored = if collision {
            Err(CopyError::PlaceTaken)
        } else {
            rename_across_mounts(&file, &original_path).or_else(|e| {
                // What was made above to keep the place must not pass for the restored item.
                remove_placeholder(&original_path);
                if e.kind() == ErrorKind::CrossesDevices {
                    move_by_copy(&file, &original_path)
                } else {
                    Err(CopyError::NotMoved((file.clone(), e)))
                }
            })
        };
        match restored {
            Ok(()) => {}
            Err(CopyError::PlaceTaken) => {
                let remaining: Vec<_> = std::iter::once(owned_or_not).chain(iter).map(own).collect();
                return Err(Error::RestoreCollision { path: original_path, remaining_items: remaining });
            }
            Err(CopyError::NotMoved((path, e))) => return Err(fs_error(path, e)),
            // The item is back. What is left of it in the trash stays listed, to be purged.
            Err(CopyError::SourceLeft((path, e))) => return Err(fs_error(path, e)),
        }
        std::fs::remove_file(info_file).map_err(|e| fs_error(info_file, e))?;
    }
    Ok(())
}

/// Like `std::fs::rename`, and also from one mount to another where both show the same filesystem
/// and a third mount shows both places.
fn rename_across_mounts(from: &Path, to: &Path) -> std::io::Result<()> {
    let result = std::fs::rename(from, to);
    #[cfg(target_os = "linux")]
    if let Err(error) = &result {
        if error.kind() == ErrorKind::CrossesDevices {
            let one_mount = || {
                let (from_folder, to_folder) = (from.parent()?.canonicalize().ok()?, to.parent()?.canonicalize().ok()?);
                common_mount::Mounts::read().open_through_one(&from_folder, &to_folder)
            };
            if let (Some(one_mount), Some(from), Some(to)) = (one_mount(), from.file_name(), to.file_name()) {
                return one_mount.rename(from, to);
            }
        }
    }
    result
}

/// Removes the empty file or folder that kept the place for an item that did not come after all.
/// Never anything with content.
fn remove_placeholder(path: &Path) {
    let removed = match path.symlink_metadata() {
        Ok(metadata) if metadata.is_dir() => fs::remove_dir(path),
        Ok(metadata) if metadata.is_file() && metadata.len() == 0 => fs::remove_file(path),
        Ok(_) => return,
        Err(error) if error.kind() == ErrorKind::NotFound => return,
        Err(error) => Err(error),
    };
    if let Err(error) = removed {
        warn!("Cannot remove the placeholder {:?}: {}", path, error);
    }
}

/// Moves `src`, which lies on another mount than the home trash, into the home trash if both are
/// on the same filesystem and a rename can do it. Otherwise nothing is moved and the answer is
/// `None`: the trash of the mount is the right one then.
#[cfg(target_os = "linux")]
fn move_to_home_trash_of_same_filesystem(
    src: &Path,
    home_trash: &Path,
    mounts: &common_mount::Mounts,
) -> Option<Receipt> {
    // Something mounted at the source would stay there, and something mounted below it would be
    // carried out of reach.
    if mounts.any_within(src) {
        return None;
    }
    let src_folder = src.parent()?;
    // The trash may not exist yet, and is not to be made for a file that does not go there.
    let existing = home_trash.ancestors().find(|path| path.is_dir())?;
    mounts.open_through_one(src_folder, existing)?;
    let files_folder = home_trash.join("files");
    let moved = std::fs::create_dir_all(&files_folder).map_err(|e| (files_folder.clone(), e)).and_then(|()| {
        let one_mount = mounts
            .open_through_one(src_folder, &files_folder)
            .ok_or_else(|| (files_folder.clone(), std::io::Error::from(ErrorKind::CrossesDevices)))?;
        move_to_trash_by(src, home_trash, None, |src, dst| {
            create_placeholder(src, dst)?;
            let (Some(from), Some(to)) = (src.file_name(), dst.file_name()) else {
                return Err(MoveError::Failed((src.to_owned(), ErrorKind::InvalidInput.into())));
            };
            one_mount.rename(from, to).map_err(|e| {
                remove_placeholder(dst);
                MoveError::Failed((src.to_owned(), e))
            })
        })
    });
    match moved {
        Ok(receipt) => Some(receipt),
        Err((path, error)) => {
            debug!("The home trash cannot take {:?}: {:?}: {}", src, path, error);
            None
        }
    }
}

/// According to the specification (see at the top of the file) there are two kinds of
/// trash-folders for a mounted drive or partition.
/// 1, .Trash/uid
/// 2, .Trash-uid
///
/// This function executes `op` providing it with a
/// trash-folder path that's associated with the partition mounted at `topdir`.
///
fn execute_on_mounted_trash_folders<F: FnMut(PathBuf) -> Result<(), FsError>>(
    uid: u32,
    topdir: impl AsRef<Path>,
    first_only: bool,
    create_folder: bool,
    mut op: F,
) -> Result<(), FsError> {
    // See if there's a ".Trash" directory at the mounted location
    let topdir = topdir.as_ref();
    let trash_path = topdir.join(".Trash");
    if trash_path.is_dir() {
        let validity = folder_validity(&trash_path)?;
        if validity == TrashValidity::Valid {
            let users_trash_path = trash_path.join(uid.to_string());
            if users_trash_path.exists() && users_trash_path.is_dir() {
                op(users_trash_path)?;
                if first_only {
                    return Ok(());
                }
            }
        } else {
            warn!("A Trash folder was found at '{:?}', but it's invalid because it's {:?}", trash_path, validity);
        }
    }
    // See if there's a ".Trash-$UID" directory at the mounted location
    let trash_path = topdir.join(format!(".Trash-{uid}"));
    let should_execute;
    if !trash_path.exists() || !trash_path.is_dir() {
        if create_folder {
            std::fs::create_dir(&trash_path).map_err(|e| (trash_path.to_owned(), e))?;
            should_execute = true;
        } else {
            should_execute = false;
        }
    } else {
        should_execute = true;
    }
    if should_execute {
        op(trash_path)?;
    }
    Ok(())
}

fn move_to_trash(
    src: impl AsRef<Path>,
    trash_folder: impl AsRef<Path>,
    relative_to: Option<&Path>,
) -> Result<Receipt, FsError> {
    move_to_trash_by(src, trash_folder, relative_to, move_item_no_replace)
}

/// What an info file says of an item, and the time of deletion as `list` reads it from there.
fn trash_info(original_path: &Path) -> (String, i64) {
    let record = format!("[Trash Info]\nPath={}\n", encode_uri_path(original_path));
    #[cfg(feature = "jiff")]
    {
        let timezone = local_timezone();
        let now = jiff::Timestamp::now().to_zoned_datetime(timezone.clone());
        let time_deleted = deletion_timestamp(now.datetime(), &timezone).unwrap_or(-1);
        (format!("{record}DeletionDate={}\n", now.strftime("%Y-%m-%dT%H:%M:%S")), time_deleted)
    }
    #[cfg(not(feature = "jiff"))]
    {
        (record, -1)
    }
}

enum MoveError {
    /// The place is taken; another one may be free.
    NameTaken,
    /// The source is as it was, and nothing is left at the place in the trash.
    Failed(FsError),
    /// The trash has the whole item, and a part of the source is still there.
    SourceLeft(FsError),
}

/// `move_item` moves the source to a place in the trash.
fn move_to_trash_by(
    src: impl AsRef<Path>,
    trash_folder: impl AsRef<Path>,
    relative_to: Option<&Path>,
    move_item: impl Fn(&Path, &Path) -> Result<(), MoveError>,
) -> Result<Receipt, FsError> {
    let src = src.as_ref();
    let original_path = match relative_to {
        Some(topdir) => src.strip_prefix(topdir).ok().filter(|path| !path.as_os_str().is_empty()).ok_or_else(|| {
            (src.to_owned(), std::io::Error::new(ErrorKind::InvalidInput, "source must be below its mount point"))
        })?,
        None => src,
    };
    let (record, time_deleted) = trash_info(original_path);
    let trash_folder = trash_folder.as_ref();
    let files_folder = trash_folder.join("files");
    let info_folder = trash_folder.join("info");

    // Ensure the `files` and `info` folders exist
    std::fs::create_dir_all(&files_folder).map_err(|e| (files_folder.to_owned(), e))?;
    std::fs::create_dir_all(&info_folder).map_err(|e| (info_folder.to_owned(), e))?;

    // This kind of validity must only apply ot administrator style trash folders
    // See Trash directories, (1) at https://specifications.freedesktop.org/trash/1.0/
    //assert_eq!(folder_validity(trash_folder)?, TrashValidity::Valid);

    // When trashing a file one must make sure that every trashed item is uniquely named.
    // However the `rename` function -that is used in *nix systems to move files- by default
    // overwrites the destination. Therefore when multiple threads are removing items with identical
    // names, an implementation might accidently overwrite an item that was just put into the trash
    // if it's not careful enough.
    //
    // The strategy here is to use the `create_new` parameter of `OpenOptions` to
    // try creating a placeholder file in the trash but don't do so if one with an identical name
    // already exist. This newly created empty file can then be safely overwritten by the src file
    // using the `rename` function.
    let filename = src.file_name().unwrap();
    let mut appendage = 0usize;
    loop {
        appendage += 1;
        let in_trash_name: Cow<'_, OsStr> = if appendage > 1 {
            let mut trash_name = filename.to_owned();
            trash_name.push(format!(".{appendage}"));
            trash_name.into()
        } else {
            filename.into()
        };
        // Length of name + length of '.trashinfo'
        let mut info_name = OsString::with_capacity(in_trash_name.len() + 10);
        info_name.push(&in_trash_name);
        info_name.push(".trashinfo");
        let info_file_path = info_folder.join(&info_name);
        let info_result = OpenOptions::new().create_new(true).write(true).open(&info_file_path);
        match info_result {
            Err(error) => {
                if error.kind() == std::io::ErrorKind::AlreadyExists {
                    continue;
                } else {
                    debug!("Failed to create the new file {:?}", info_file_path);
                    return Err((info_file_path, error));
                }
            }
            Ok(mut file) => {
                debug!("Successfully created {:?}", info_file_path);
                // Write the info file before actually moving anything
                if let Err(error) = file.write_all(record.as_bytes()) {
                    let _ = std::fs::remove_file(&info_file_path);
                    return Err((info_file_path, error));
                }
            }
        }
        let path = files_folder.join(&in_trash_name);
        match move_item(src, &path) {
            // The trash has the only whole copy now: it stays listed, and can be restored.
            Err(MoveError::SourceLeft(error)) => return Err(error),
            Err(error @ (MoveError::NameTaken | MoveError::Failed(_))) => {
                // Try to delete the info file
                if let Err(info_err) = std::fs::remove_file(info_file_path) {
                    warn!("Created the trash info file, then failed to move the item to the trash. So far it's OK, but then failed remove the initial info file. There's either a bug in this program or another faulty program is manupulating the Trash. The error was: {:?}", info_err);
                }
                match error {
                    MoveError::Failed(error) => {
                        debug!("Failed moving item to the trash (this is usually OK). {:?}", error);
                        return Err(error);
                    }
                    _ => continue,
                }
            }
            Ok(_) => {
                // We did it!
                return Ok(Receipt { file_name: info_name, time_deleted });
            }
        }
    }
}

fn move_item_no_replace(src: &Path, dst: &Path) -> Result<(), MoveError> {
    create_placeholder(src, dst)?;
    // Try to rename first (fastest option for same filesystem)
    let Err(e) = std::fs::rename(src, dst) else { return Ok(()) };
    remove_placeholder(dst);
    let result = if e.kind() == ErrorKind::CrossesDevices {
        debug!("Cross-device move detected, falling back to copy+delete for {:?}", src);
        move_by_copy(src, dst)
    } else {
        Err(CopyError::NotMoved((src.to_owned(), e)))
    };
    result.map_err(|error| match error {
        CopyError::NotMoved(error) => MoveError::Failed(error),
        CopyError::PlaceTaken => MoveError::NameTaken,
        CopyError::SourceLeft(error) => MoveError::SourceLeft(error),
    })
}

/// Keeps the place `dst` for `src` by an empty file or, for a folder, an empty folder. A rename
/// replaces it.
fn create_placeholder(src: &Path, dst: &Path) -> Result<(), MoveError> {
    let metadata = src.symlink_metadata().map_err(|e| MoveError::Failed((src.to_owned(), e)))?;
    let created = if metadata.is_dir() {
        // NOTE create_dir fails if the directory already exists
        std::fs::create_dir(dst)
    } else {
        // Symlink or file
        OpenOptions::new().create_new(true).write(true).open(dst).map(|_| ())
    };
    created.map_err(|e| match e.kind() {
        ErrorKind::AlreadyExists => MoveError::NameTaken,
        _ => MoveError::Failed((dst.to_owned(), e)),
    })
}

fn decode_uri_path(path: impl AsRef<Path>) -> PathBuf {
    // Decode all bytes together: pushing a component beginning with an encoded
    // slash onto a PathBuf would discard the preceding path. Keep non-UTF-8 bytes.
    OsString::from_vec(urlencoding::decode_binary(path.as_ref().as_os_str().as_bytes()).into_owned()).into()
}

fn encode_uri_path(path: impl AsRef<Path>) -> String {
    // `iter()` cannot be used here because it yields '/' in certain situations, such as
    // for root directories.
    // Slashes would be encoded and thus mess up the path
    let path: PathBuf = path
        .as_ref()
        .components()
        .map(|component| {
            // Only encode names and not '/', 'C:\', et cetera
            if let Component::Normal(part) = component {
                urlencoding::encode_binary(part.as_bytes()).to_string()
            } else {
                component.as_os_str().to_str().expect("Path components such as '/' are valid Unicode").to_owned()
            }
        })
        .collect();

    path.to_str().expect("URL encoded bytes is valid Unicode").to_owned()
}

#[derive(Eq, PartialEq, Debug)]
enum TrashValidity {
    Valid,
    InvalidSymlink,
    InvalidNotSticky,
}

fn folder_validity(path: impl AsRef<Path>) -> Result<TrashValidity, FsError> {
    /// Mask for the sticky bit
    /// Taken from: http://man7.org/linux/man-pages/man7/inode.7.html
    const S_ISVTX: u32 = 0o1000;

    let path = path.as_ref();
    let metadata = path.symlink_metadata().map_err(|e| (path.to_owned(), e))?;
    if metadata.file_type().is_symlink() {
        return Ok(TrashValidity::InvalidSymlink);
    }
    let mode = metadata.permissions().mode();
    let no_sticky_bit = (mode & S_ISVTX) == 0;
    if no_sticky_bit {
        return Ok(TrashValidity::InvalidNotSticky);
    }
    Ok(TrashValidity::Valid)
}

/// Corresponds to the definition of "home_trash" from
/// https://specifications.freedesktop.org/trash/1.0/
fn home_trash() -> Result<PathBuf, Error> {
    if let Some(data_home) = std::env::var_os("XDG_DATA_HOME") {
        if !data_home.is_empty() {
            let data_home_path = AsRef::<Path>::as_ref(data_home.as_os_str());
            return Ok(data_home_path.join("Trash"));
        }
    }
    if let Some(home) = std::env::var_os("HOME") {
        if !home.is_empty() {
            let home_path = AsRef::<Path>::as_ref(home.as_os_str());
            return Ok(home_path.join(".local/share/Trash"));
        }
    }
    Err(Error::Unknown { description: "Neither the XDG_DATA_HOME nor the HOME environment variable was found".into() })
}

fn get_first_topdir_containing_path<'a>(path: &Path, mnt_points: &'a [PathBuf]) -> &'a Path {
    mnt_points.iter().map(PathBuf::as_path).find(|mount_path| path.starts_with(mount_path)).unwrap_or(Path::new("/"))
}

/// Canonicalize a path. If the path doesn't exist, the canonical form of the
/// path is determined by looking at its parent directories.
fn canonicalize_path_or_parents(mut path: &Path) -> Result<PathBuf, Error> {
    let mut popped_path_components = vec![];

    loop {
        match path.canonicalize() {
            Ok(canonical) => {
                return Ok(popped_path_components.iter().rev().fold(canonical, |acc, component| acc.join(component)));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let file_name = path.file_name().ok_or(Error::CanonicalizePath { original: path.to_owned() })?;
                popped_path_components.push(file_name.to_owned());
                path = path.parent().ok_or(Error::CanonicalizePath { original: path.to_owned() })?;
            }
            Err(e) => return Err(Error::FileSystem { path: path.to_owned(), source: e }),
        }
    }
}

/// Sorted by longest path first
fn get_sorted_mount_points() -> Result<Vec<PathBuf>, Error> {
    let mut mount_points = get_mount_points()?;
    mount_points.sort_unstable_by_key(|path| std::cmp::Reverse(path.as_os_str().len()));
    Ok(mount_points)
}

#[cfg(target_os = "linux")]
fn get_mount_points() -> Result<Vec<PathBuf>, Error> {
    let (path, file) = File::open("/proc/mounts")
        .map(|file| ("/proc/mounts", file))
        .or_else(|_| File::open("/etc/mtab").map(|file| ("/etc/mtab", file)))
        .map_err(|_| Error::Unknown {
            description: "Neither '/proc/mounts' nor '/etc/mtab' could be opened.".into(),
        })?;
    let mount_points = read_mount_points(BufReader::new(file)).map_err(|e| fs_error(path, e))?;
    if mount_points.is_empty() {
        return Err(Error::Unknown { description: format!("No mount points were found in {path:?}.") });
    }
    Ok(mount_points)
}

#[cfg(target_os = "linux")]
fn read_mount_points(reader: impl BufRead) -> std::io::Result<Vec<PathBuf>> {
    let mut mount_points = Vec::new();
    for line in reader.split(b'\n') {
        let line = line?;
        // Newlines delimit records; only space and tab delimit fields.
        let mut fields = line.split(|b| matches!(b, b' ' | b'\t')).filter(|field| !field.is_empty());
        if fields.next().is_none_or(|source| source.starts_with(b"#")) {
            continue;
        }
        let Some(dir) = fields.next().filter(|dir| dir.starts_with(b"/") && !dir.contains(&0)) else {
            continue;
        };
        mount_points.push(unescape_mount_field(dir));
    }
    Ok(mount_points)
}

/// A path as the mount tables write it, with its spaces and the like escaped.
#[cfg(target_os = "linux")]
fn unescape_mount_field(mut field: &[u8]) -> PathBuf {
    let mut bytes = Vec::with_capacity(field.len());
    // Decode in one pass so an escaped backslash cannot start another escape.
    loop {
        let (byte, rest) = match field {
            [b'\\', b'0', b'4', b'0', rest @ ..] => (b' ', rest),
            [b'\\', b'0', b'1', b'1', rest @ ..] => (b'\t', rest),
            [b'\\', b'0', b'1', b'2', rest @ ..] => (b'\n', rest),
            [b'\\', b'1', b'3', b'4', rest @ ..] | [b'\\', b'\\', rest @ ..] => (b'\\', rest),
            [byte, rest @ ..] => (*byte, rest),
            [] => break,
        };
        bytes.push(byte);
        field = rest;
    }
    OsString::from_vec(bytes).into()
}

#[cfg(any(target_os = "dragonfly", target_os = "freebsd", target_os = "openbsd", target_os = "netbsd"))]
fn get_mount_points() -> Result<Vec<PathBuf>, Error> {
    #[cfg(any(target_os = "freebsd", target_os = "openbsd"))]
    use libc::getfsstat;
    // libc::statvfs matches the NetBSD 9 ABI of getvfsstat, not the newer __getvfsstat90.
    #[cfg(target_os = "netbsd")]
    use libc::getvfsstat as getfsstat;
    #[cfg(not(target_os = "netbsd"))]
    use libc::statfs as Stat;
    #[cfg(target_os = "netbsd")]
    use libc::statvfs as Stat;
    #[cfg(not(target_os = "dragonfly"))]
    use libc::MNT_NOWAIT;

    // DragonFly exports getfsstat, but the Rust libc crate doesn't bind it.
    // Both this signature and the flag value are from DragonFly's <sys/mount.h>.
    #[cfg(target_os = "dragonfly")]
    unsafe extern "C" {
        fn getfsstat(buf: *mut Stat, bufsize: libc::c_long, flags: libc::c_int) -> libc::c_int;
    }
    #[cfg(target_os = "dragonfly")]
    const MNT_NOWAIT: libc::c_int = 2;

    let read_error =
        |_| Error::Unknown { description: format!("Cannot read the mount table: {}", std::io::Error::last_os_error()) };
    // SAFETY: A null buffer and zero size ask for just the count. Mount names don't need a stats refresh.
    let count = unsafe { getfsstat(std::ptr::null_mut(), 0, MNT_NOWAIT) };
    let mut len = usize::try_from(count).map_err(read_error)? + 1;
    let mut buffer: Vec<Stat> = Vec::new();
    loop {
        buffer
            .try_reserve_exact(len - buffer.len())
            .map_err(|e| Error::Unknown { description: format!("Cannot allocate a mount table buffer: {e}") })?;
        // SAFETY: All fields of these C structs allow zero initialization.
        buffer.resize_with(len, || unsafe { std::mem::zeroed() });
        let size = std::mem::size_of_val(buffer.as_slice());
        // SAFETY: The buffer is writable for `size` bytes. Vec limits it to isize::MAX,
        // which fits both the size_t (OpenBSD/NetBSD) and c_long (FreeBSD/DragonFly) ABIs.
        let count = unsafe { getfsstat(buffer.as_mut_ptr(), size as _, MNT_NOWAIT) };
        let count = usize::try_from(count).map_err(read_error)?;
        if count < len {
            return Ok(buffer[..count]
                .iter()
                .map(|stat| &stat.f_mntonname)
                .filter(|name| name[0] != 0)
                .map(|name| OsString::from_vec(name.iter().take_while(|&&c| c != 0).map(|&c| c as u8).collect()).into())
                .collect());
        }
        // A full buffer may mean mounts were added after the count query. Retry with more room.
        len = count.max(len * 2);
    }
}

#[cfg(not(any(
    target_os = "linux",
    target_os = "dragonfly",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd"
)))]
fn get_mount_points() -> Result<Vec<PathBuf>, Error> {
    // On platforms that don't have support yet, return an error
    Err(Error::Unknown { description: "Mount points cannot be determined on this operating system".into() })
}

#[cfg(feature = "jiff")]
fn local_timezone() -> jiff::tz::TimeZone {
    jiff::tz::TimeZone::try_system().unwrap_or_else(|error| {
        // Chrono also consulted /etc/timezone when /etc/localtime could not be read.
        #[cfg(target_os = "linux")]
        if let Some(tz) = timezone_from_file(Path::new("/etc/timezone")) {
            return tz;
        }
        warn!("Cannot determine the local time zone; using UTC: {error}");
        jiff::tz::TimeZone::unknown()
    })
}

#[cfg(all(feature = "jiff", target_os = "linux"))]
fn timezone_from_file(path: &Path) -> Option<jiff::tz::TimeZone> {
    let name = fs::read_to_string(path).ok()?;
    jiff::tz::TimeZone::get(name.trim()).ok()
}

#[cfg(feature = "jiff")]
fn deletion_timestamp(local: jiff::civil::DateTime, tz: &jiff::tz::TimeZone) -> Option<i64> {
    let ambiguous = tz.to_ambiguous_timestamp(local);
    match ambiguous.offset() {
        jiff::tz::AmbiguousOffset::Gap { .. } => None,
        _ => ambiguous.earlier().ok().map(jiff::Timestamp::as_second),
    }
}

fn fs_error(path: impl Into<PathBuf>, source: std::io::Error) -> Error {
    Error::FileSystem { path: path.into(), source }
}

#[cfg(test)]
mod tests {
    use serial_test::serial;
    use std::{
        collections::{hash_map::Entry, HashMap},
        env,
        ffi::{OsStr, OsString},
        fmt,
        fs::File,
        io::ErrorKind,
        os::unix::{self, ffi::OsStringExt, fs::MetadataExt, fs::PermissionsExt},
        path::{Path, PathBuf},
        process::Command,
    };

    use log::warn;

    use crate::{
        canonicalize_paths, delete, delete_all,
        os_limited::{list, purge_all, restore_all},
        platform::encode_uri_path,
        tests::{get_unique_name, Place},
        Error,
    };

    use super::{canonicalize_path_or_parents, decode_uri_path};

    #[cfg(all(feature = "jiff", target_os = "linux"))]
    #[test]
    fn timezone_file_preserves_local_deletion_dates() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("timezone");
        std::fs::write(&path, "Europe/Berlin\n").unwrap();
        let tz = super::timezone_from_file(&path).unwrap();

        for (utc, local) in
            [("2026-01-02T02:04:05Z", "2026-01-02T03:04:05"), ("2026-07-02T01:04:05Z", "2026-07-02T03:04:05")]
        {
            let timestamp: jiff::Timestamp = utc.parse().unwrap();
            let zoned = timestamp.to_zoned_datetime(tz.clone());
            assert_eq!(zoned.strftime("%Y-%m-%dT%H:%M:%S").to_string(), local);
            assert_eq!(super::deletion_timestamp(zoned.datetime(), &tz), Some(timestamp.as_second()));
        }

        std::fs::write(&path, "not-a-time-zone\n").unwrap();
        assert!(super::timezone_from_file(&path).is_none());
        assert!(super::timezone_from_file(&root.path().join("missing")).is_none());
    }

    #[cfg(feature = "jiff")]
    #[test]
    fn deletion_timestamp_skips_a_local_time_in_a_dst_gap() {
        let berlin = jiff::tz::TimeZone::posix("CET-1CEST,M3.5.0,M10.5.0/3").unwrap();
        let skipped_hour = jiff::civil::date(2026, 3, 29).at(2, 30, 0, 0);

        let time = super::deletion_timestamp(skipped_hour, &berlin);

        assert_eq!(time, None);
    }

    #[cfg(feature = "jiff")]
    #[test]
    fn deletion_timestamp_takes_the_earlier_instant_in_a_dst_fold() {
        let berlin = jiff::tz::TimeZone::posix("CET-1CEST,M3.5.0,M10.5.0/3").unwrap();
        let repeated_hour = jiff::civil::date(2026, 10, 25).at(2, 30, 0, 0);
        let earlier: jiff::Timestamp = "2026-10-25T00:30:00Z".parse().unwrap();

        let time = super::deletion_timestamp(repeated_hour, &berlin);

        assert_eq!(time, Some(earlier.as_second()));
    }

    #[test]
    fn per_volume_trashinfo_records_an_encoded_path_relative_to_the_mount() {
        let volume = tempfile::tempdir().unwrap();
        let topdir = volume.path().canonicalize().unwrap();
        let docs = topdir.join("docs");
        std::fs::create_dir(&docs).unwrap();
        let name = OsString::from_vec(b"a b%\xff.txt".to_vec());
        let source = docs.join(&name);
        std::fs::write(&source, b"payload").unwrap();
        let trash = topdir.join(".Trash/1000");

        super::move_to_trash(&source, &trash, Some(&topdir)).unwrap();

        let mut info_name = name.clone();
        info_name.push(".trashinfo");
        let info = std::fs::read_to_string(trash.join("info").join(info_name)).unwrap();
        assert_eq!(info.lines().nth(1), Some("Path=docs/a%20b%25%FF.txt"));
        assert_eq!(std::fs::read(trash.join("files").join(name)).unwrap(), b"payload");
        assert!(!source.exists());
    }

    #[test]
    fn per_volume_trashinfo_uses_the_source_volume_when_the_trash_is_a_mount() {
        let volume = tempfile::tempdir().unwrap();
        let topdir = volume.path();
        let shared_trash = topdir.join(".Trash");
        std::fs::create_dir(&shared_trash).unwrap();
        std::fs::set_permissions(&shared_trash, std::fs::Permissions::from_mode(0o1777)).unwrap();

        for trash in [shared_trash.join("1000"), topdir.join(".Trash-1000")] {
            let receipt = trash.join("info/report.txt.trashinfo");
            let payload = trash.join("files/report.txt");
            std::fs::create_dir_all(receipt.parent().unwrap()).unwrap();
            std::fs::create_dir_all(payload.parent().unwrap()).unwrap();
            std::fs::write(&receipt, b"[Trash Info]\nPath=docs/report.txt\n").unwrap();
            std::fs::write(&payload, b"payload").unwrap();

            // Model a nested mount at the trash directory without mounting anything.
            let mount_points = [trash.clone(), topdir.to_owned()];
            let folders = super::discover_trash_folders(Ok(topdir.join("home/Trash")), &mount_points, 1000).unwrap();
            let items = super::list_trash_folders(folders);
            assert_eq!(items.len(), 1);
            let original = topdir.join("docs/report.txt");
            assert_eq!(items[0].original_path(), original);
            restore_all(items).unwrap();
            assert_eq!(std::fs::read(&original).unwrap(), b"payload");
            assert!(!receipt.exists());
            assert!(!payload.exists());
            std::fs::remove_file(original).unwrap();
            std::fs::remove_dir_all(trash).unwrap();
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn mount_table_preserves_escapes_and_non_utf8_paths() {
        let table = b"\n\t # comment\nmissing_mount_dir\nnone relative\nnone /nul\0byte\n\
                      none / tmpfs rw 0 0\n\
                      \t/dev/\xff\t /mnt/has\\040space\\011tab\\012newline\\134040 tmpfs rw 0 0\n\
                      none /mnt/raw\r\x0c\xff tmpfs rw 0 0\n\
                      none /mnt/mtab\\\\\\x tmpfs rw 0 0";
        let paths = super::read_mount_points(&table[..]).unwrap();
        let expected =
            [b"/".as_slice(), b"/mnt/has space\ttab\nnewline\\040", b"/mnt/raw\r\x0c\xff", b"/mnt/mtab\\\\x"];
        assert_eq!(paths, expected.map(|bytes| PathBuf::from(OsString::from_vec(bytes.to_vec()))));
    }

    #[test]
    fn list_trashinfo_records_preserves_paths_and_ignores_invalid_records() {
        let root = tempfile::tempdir().unwrap();
        let data_home = root.path().join("data%20literal");
        let info = data_home.join("Trash/info");
        let files = data_home.join("Trash/files");
        let original = data_home.join("original");
        for directory in [&info, &files, &original] {
            std::fs::create_dir_all(directory).unwrap();
        }

        let equals = original.join("a=b.txt");
        let first = original.join("first.txt");
        let second = original.join("second.txt");
        let non_unicode = original.join(OsString::from_vec(b"non-unicode-\xff.txt".to_vec()));
        let date = "DeletionDate=2026-01-02T03:04:05\n";
        #[cfg(feature = "jiff")]
        let expected_time = {
            let deleted_at = jiff::civil::date(2026, 1, 2).at(3, 4, 5, 0);
            super::local_timezone().to_ambiguous_timestamp(deleted_at).earlier().unwrap().as_second()
        };
        #[cfg(not(feature = "jiff"))]
        let expected_time = -1;
        let cases = [
            (
                "extensions",
                format!(
                    "[Trash Info]\n\n# comment\nExtensionWithoutEquals\nX-Extension=value=more\nPath={}\n{date}",
                    encode_uri_path(&equals).replace("%3D", "=")
                ),
                Some(equals),
            ),
            (
                "duplicates",
                format!(
                    "[Trash Info]\nPath={}\nPath={}\n{date}DeletionDate=invalid\n",
                    encode_uri_path(&first),
                    encode_uri_path(&second)
                ),
                Some(first.clone()),
            ),
            (
                "duplicate-valid-dates",
                format!("[Trash Info]\nPath={}\n{date}DeletionDate=2026-02-03T04:05:06\n", encode_uri_path(&first)),
                Some(first.clone()),
            ),
            (
                "invalid-first-date",
                format!("[Trash Info]\nPath={}\nDeletionDate=invalid\n{date}", encode_uri_path(&first)),
                if cfg!(feature = "jiff") { None } else { Some(first.clone()) },
            ),
            (
                "path-whitespace",
                format!("[Trash Info]\nPath = \t{} \t\n{date}", encode_uri_path(&first)),
                Some(first.clone()),
            ),
            (
                "date-whitespace",
                format!("[Trash Info]\nPath={}\nDeletionDate = \t2026-01-02T03:04:05 \t\n", encode_uri_path(&first)),
                Some(first.clone()),
            ),
            (
                "encoded-spaces",
                format!("[Trash Info]\nPath={}\n{date}", encode_uri_path(original.join(" leading and trailing "))),
                Some(original.join(" leading and trailing ")),
            ),
            ("invalid-first-path", format!("[Trash Info]\nPath=/\nPath={}\n{date}", encode_uri_path(&first)), None),
            (
                "relative",
                format!("[Trash Info]\nPath=original/relative.txt\n{date}"),
                Some(original.join("relative.txt")),
            ),
            (
                "non-unicode",
                format!("[Trash Info]\nPath=original/non-unicode-%FF.txt\n{date}"),
                Some(non_unicode.clone()),
            ),
            (
                "encoded-separator",
                format!("[Trash Info]\nPath=original/%2Fseparator.txt\n{date}"),
                Some(original.join("separator.txt")),
            ),
            (
                "absolute-encoded-separator",
                format!("[Trash Info]\nPath={}/%2Fseparator.txt\n{date}", encode_uri_path(&original)),
                Some(original.join("separator.txt")),
            ),
            ("encoded-parent-traversal", format!("[Trash Info]\nPath=original/../%2Foutside\n{date}"), None),
            ("parent-traversal", format!("[Trash Info]\nPath=../outside\n{date}"), None),
            ("empty-path", format!("[Trash Info]\nPath=\n{date}"), None),
            ("root-path", format!("[Trash Info]\nPath=/\n{date}"), None),
            ("dot-path", format!("[Trash Info]\nPath=.\n{date}"), None),
            ("dot-slash-path", format!("[Trash Info]\nPath=./\n{date}"), None),
            ("encoded-dot-path", format!("[Trash Info]\nPath=%2E\n{date}"), None),
            ("relative-parent-path", format!("[Trash Info]\nPath=original/..\n{date}"), None),
            ("absolute-parent-path", format!("[Trash Info]\nPath=/tmp/..\n{date}"), None),
            ("encoded-parent-path", format!("[Trash Info]\nPath=/tmp/%2E%2E\n{date}"), None),
            ("nul-path", format!("[Trash Info]\nPath=original/%00.txt\n{date}"), None),
            ("invalid-header", format!("[Other]\nPath=original/other.txt\n{date}"), None),
        ];
        for (id, record, _) in &cases {
            std::fs::write(info.join(format!("{id}.trashinfo")), record).unwrap();
            std::fs::write(files.join(id), b"payload").unwrap();
        }

        let folders = super::discover_trash_folders(Ok(data_home.join("Trash")), &[], 1000).unwrap();
        let items: HashMap<_, _> =
            super::list_trash_folders(folders).into_iter().map(|item| (item.id.clone(), item)).collect();
        for (id, _, expected) in &cases {
            let receipt = info.join(format!("{id}.trashinfo"));
            match expected {
                Some(expected) => {
                    let item = items.get(receipt.as_os_str()).unwrap_or_else(|| panic!("missing record {id}"));
                    assert_eq!(&item.original_path(), expected, "record {id}");
                    assert_eq!(item.time_deleted, expected_time, "first deletion date must be retained for {id}");
                }
                None => assert!(!items.contains_key(receipt.as_os_str()), "invalid record {id} must be skipped"),
            }
        }

        for (id, expected) in [("non-unicode", non_unicode), ("encoded-separator", original.join("separator.txt"))] {
            let receipt = info.join(format!("{id}.trashinfo"));
            restore_all([items[receipt.as_os_str()].clone()]).unwrap();
            assert_eq!(std::fs::read(expected).unwrap(), b"payload");
            assert!(!receipt.exists());
            assert!(!files.join(id).exists());
        }
    }

    #[test]
    #[serial]
    fn test_list() {
        crate::tests::init_logging();
        let place = Place::new();

        let file_name_prefix = get_unique_name();
        let batches: usize = 2;
        let files_per_batch: usize = 3;
        let names: Vec<OsString> = (0..files_per_batch).map(|i| format!("{}#{}", file_name_prefix, i).into()).collect();
        for _ in 0..batches {
            let paths: Vec<_> = names.iter().map(|name| place.file(name)).collect();
            // eprintln!("Deleting {:?}", names);
            let result = delete_all_using_system_program(&paths);
            if let Err(SystemTrashError::NoTrashProgram) = &result {
                // For example may be the case on build systems that don't have a destop environment
                warn!("No system default trashing utility was found, using this crate's implementation");
                delete_all(&paths).unwrap();
            } else {
                result.unwrap();
            }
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
                Some(items) => assert_eq!(items.len(), batches),
                None => panic!("ERROR Could not find '{:?}' in {:#?}", name, items),
            }
        }

        purge_all(items.into_values().flatten()).unwrap();
    }

    #[test]
    fn restore_symlink_to_existing_directory() {
        let root = tempfile::tempdir().unwrap();
        let target = root.path().join("target");
        let receipt = root.path().join("Trash/info/link.trashinfo");
        let payload = root.path().join("Trash/files/link");
        std::fs::create_dir(&target).unwrap();
        std::fs::create_dir_all(receipt.parent().unwrap()).unwrap();
        std::fs::create_dir_all(payload.parent().unwrap()).unwrap();
        std::fs::write(&receipt, b"[Trash Info]\nPath=link\n").unwrap();
        unix::fs::symlink(&target, &payload).unwrap();

        restore_all([crate::TrashItem {
            id: receipt.clone().into_os_string(),
            name: "link".into(),
            original_parent: root.path().to_owned(),
            time_deleted: -1,
        }])
        .unwrap();

        assert_eq!(std::fs::read_link(root.path().join("link")).unwrap(), target);
        assert!(target.is_dir());
        assert!(!payload.is_symlink());
        assert!(!receipt.exists());
    }

    /// Two folders on different filesystems: a source and a trash, or the other way round.
    #[cfg(target_os = "linux")]
    fn two_filesystems() -> Option<(tempfile::TempDir, tempfile::TempDir)> {
        let (one, other) = (tempfile::tempdir_in("/dev/shm").ok()?, tempfile::tempdir_in(".").unwrap());
        let device = |dir: &tempfile::TempDir| dir.path().metadata().unwrap().dev();
        if device(&one) == device(&other) {
            eprintln!("skipped: /dev/shm is not a filesystem of its own");
            return None;
        }
        Some((one, other))
    }

    #[cfg(target_os = "linux")]
    fn names_in(dir: &Path) -> Vec<OsString> {
        let mut names: Vec<_> = std::fs::read_dir(dir).unwrap().map(|entry| entry.unwrap().file_name()).collect();
        names.sort();
        names
    }

    /// With a deadline: some of what is tried here waited for ever.
    #[cfg(target_os = "linux")]
    fn in_time<T: Send + 'static>(action: impl FnOnce() -> T + Send + 'static) -> T {
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || sender.send(action()));
        receiver.recv_timeout(std::time::Duration::from_secs(10)).expect("it ends")
    }

    #[cfg(target_os = "linux")]
    fn trash_in_time(source: &Path, trash: &Path) -> Result<(), super::FsError> {
        let (source, trash) = (source.to_owned(), trash.to_owned());
        in_time(move || super::move_to_trash(source, trash, None).map(|_receipt| ()))
    }

    /// An item in a trash, as another program could have put it there, and where it came from.
    #[cfg(target_os = "linux")]
    fn item_in(trash: &Path, name: &str, original: &Path) -> crate::TrashItem {
        let info = trash.join("info").join(format!("{name}.trashinfo"));
        std::fs::create_dir_all(info.parent().unwrap()).unwrap();
        std::fs::write(&info, format!("[Trash Info]\nPath={}\n", encode_uri_path(original))).unwrap();
        crate::TrashItem {
            id: info.into(),
            name: original.file_name().unwrap().to_owned(),
            original_parent: original.parent().unwrap().to_owned(),
            time_deleted: -1,
        }
    }

    #[cfg(target_os = "linux")]
    fn chmod(path: &Path, mode: u32) {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    #[cfg(target_os = "linux")]
    fn fifo(path: &Path) {
        assert!(Command::new("mkfifo").arg(path).status().unwrap().success());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_link_crosses_filesystems_as_a_link() {
        let Some((source, trash)) = two_filesystems() else { return };
        std::fs::create_dir(source.path().join("folder")).unwrap();
        std::fs::write(source.path().join("folder/kept"), b"kept").unwrap();
        for (name, target) in [("to-folder", "folder"), ("to-file", "folder/kept"), ("to-nothing", "missing")] {
            let link = source.path().join(name);
            unix::fs::symlink(target, &link).unwrap();

            trash_in_time(&link, trash.path()).unwrap();

            assert!(!link.is_symlink(), "{name} is still there");
            assert_eq!(std::fs::read_link(trash.path().join("files").join(name)).unwrap(), Path::new(target));
        }
        assert_eq!(names_in(&trash.path().join("files")), ["to-file", "to-folder", "to-nothing"]);
        assert_eq!(names_in(&trash.path().join("info")).len(), 3);
        assert_eq!(std::fs::read(source.path().join("folder/kept")).unwrap(), b"kept");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn what_cannot_be_copied_whole_leaves_nothing_in_the_trash() {
        let Some((source, trash)) = two_filesystems() else { return };
        let folder = source.path().join("folder");
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join("a"), b"content").unwrap();
        fifo(&folder.join("b-pipe"));

        trash_in_time(&folder, trash.path()).unwrap_err();
        assert_eq!(names_in(&folder), ["a", "b-pipe"]);
        assert_eq!(std::fs::read(folder.join("a")).unwrap(), b"content");
        assert!(names_in(&trash.path().join("files")).is_empty());
        assert!(names_in(&trash.path().join("info")).is_empty());

        trash_in_time(&folder.join("b-pipe"), trash.path()).unwrap_err();
        assert_eq!(names_in(&folder), ["a", "b-pipe"]);
        assert!(names_in(&trash.path().join("files")).is_empty());
    }

    /// The file is still whole where it was, so a copy in the trash would be one too many.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_file_that_cannot_be_removed_leaves_nothing_in_the_trash() {
        let Some((source, trash)) = two_filesystems() else { return };
        let locked = source.path().join("locked");
        std::fs::create_dir(&locked).unwrap();
        std::fs::write(locked.join("file"), b"content").unwrap();
        chmod(&locked, 0o555);

        let result = trash_in_time(&locked.join("file"), trash.path());
        chmod(&locked, 0o755);

        result.unwrap_err();
        assert_eq!(std::fs::read(locked.join("file")).unwrap(), b"content");
        assert!(names_in(&trash.path().join("files")).is_empty());
        assert!(names_in(&trash.path().join("info")).is_empty());
    }

    /// A part of the folder is gone from its place: the trash has the only whole copy, so it has
    /// to stay listed there.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_folder_removed_in_part_stays_listed_in_the_trash() {
        let Some((source, trash)) = two_filesystems() else { return };
        let folder = source.path().join("folder");
        let locked = folder.join("locked");
        std::fs::create_dir_all(&locked).unwrap();
        std::fs::write(locked.join("file"), b"content").unwrap();
        chmod(&locked, 0o555);

        let result = trash_in_time(&folder, trash.path());
        chmod(&locked, 0o755);
        let copy = trash.path().join("files/folder/locked");
        let mode = copy.metadata().unwrap().permissions().mode() & 0o777;
        chmod(&copy, 0o755);

        result.unwrap_err();
        assert_eq!(mode, 0o555);
        assert_eq!(std::fs::read(copy.join("file")).unwrap(), b"content");
        assert_eq!(names_in(&trash.path().join("info")), ["folder.trashinfo"]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn an_item_is_restored_to_another_filesystem_as_it_was() {
        let Some((trash, home)) = two_filesystems() else { return };
        let original = home.path().canonicalize().unwrap().join("folder");
        let payload = trash.path().join("files/folder");
        std::fs::create_dir_all(payload.join("inner")).unwrap();
        std::fs::write(payload.join("inner/program"), b"content").unwrap();
        unix::fs::symlink("inner/program", payload.join("link")).unwrap();
        let time = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
        let old = std::fs::FileTimes::new().set_modified(time);
        File::options().write(true).open(payload.join("inner/program")).unwrap().set_times(old).unwrap();
        chmod(&payload.join("inner/program"), 0o741);
        File::open(payload.join("inner")).unwrap().set_times(old).unwrap();
        let item = item_in(trash.path(), "folder", &original);

        in_time(move || restore_all([item])).unwrap();

        let program = original.join("inner/program");
        assert_eq!(std::fs::read(&program).unwrap(), b"content");
        assert_eq!(program.metadata().unwrap().permissions().mode() & 0o777, 0o741);
        assert_eq!(program.metadata().unwrap().modified().unwrap(), time);
        assert_eq!(original.join("inner").metadata().unwrap().modified().unwrap(), time);
        assert_eq!(std::fs::read_link(original.join("link")).unwrap(), Path::new("inner/program"));
        assert_eq!(names_in(home.path()), ["folder"]);
        assert!(names_in(&trash.path().join("files")).is_empty());
        assert!(names_in(&trash.path().join("info")).is_empty());

        // And a file alone.
        std::fs::write(trash.path().join("files/file"), b"alone").unwrap();
        let item = item_in(trash.path(), "file", &original.join("file"));
        in_time(move || restore_all([item])).unwrap();
        assert_eq!(std::fs::read(original.join("file")).unwrap(), b"alone");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_restore_to_another_filesystem_is_whole_or_not_at_all() {
        let Some((trash, home)) = two_filesystems() else { return };
        let original = home.path().canonicalize().unwrap().join("folder");
        let payload = trash.path().join("files/folder");
        std::fs::create_dir_all(&payload).unwrap();
        std::fs::write(payload.join("a"), b"content").unwrap();
        fifo(&payload.join("b-pipe"));
        let item = item_in(trash.path(), "folder", &original);

        in_time(move || restore_all([item])).unwrap_err();

        assert!(names_in(home.path()).is_empty());
        assert_eq!(names_in(&payload), ["a", "b-pipe"]);
        assert_eq!(names_in(&trash.path().join("info")), ["folder.trashinfo"]);
    }

    /// The copy of something large takes minutes, and what comes to the place meanwhile stays.
    #[cfg(target_os = "linux")]
    #[test]
    fn what_takes_the_place_during_the_copy_is_not_replaced() {
        let folder = |path: &Path| std::fs::create_dir(path).unwrap();
        // It has to be a new file: with an empty one there, the other program would write into that.
        let file = |path: &Path| std::io::Write::write_all(&mut File::create_new(path).unwrap(), b"content").unwrap();
        for make in [folder as fn(&Path), file] {
            for theirs in [folder as fn(&Path), file] {
                let Some((trash, home)) = two_filesystems() else { return };
                let original = home.path().canonicalize().unwrap().join("item");
                let payload = trash.path().join("files/item");
                std::fs::create_dir(payload.parent().unwrap()).unwrap();
                make(&payload);
                let items = [
                    item_in(trash.path(), "item", &original),
                    item_in(trash.path(), "next", &original.with_file_name("next")),
                ];

                let (taken, given) = (original.clone(), items.clone());
                let result = in_time(move || {
                    super::copy::BEFORE_ITS_PLACE.set(Some(Box::new(move || theirs(&taken))));
                    restore_all(given)
                });

                match result {
                    Err(crate::Error::RestoreCollision { path, remaining_items }) => {
                        assert_eq!(path, original);
                        assert_eq!(remaining_items, items);
                    }
                    other => panic!("expected a collision, got {other:?}"),
                }
                assert_eq!(names_in(home.path()), ["item"]);
                if original.is_dir() {
                    assert!(names_in(&original).is_empty());
                } else {
                    assert_eq!(std::fs::read(&original).unwrap(), b"content");
                }
                assert!(payload.exists());
                assert_eq!(names_in(&trash.path().join("files")), ["item"]);
                assert_eq!(names_in(&trash.path().join("info")), ["item.trashinfo", "next.trashinfo"]);
            }
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn what_takes_the_place_in_the_trash_during_the_copy_is_not_replaced() {
        let Some((source, trash)) = two_filesystems() else { return };
        let file = source.path().join("file");
        std::fs::write(&file, b"ours").unwrap();
        let taken = trash.path().join("files/file");
        let (from, to) = (file.clone(), trash.path().to_owned());
        in_time(move || {
            super::copy::BEFORE_ITS_PLACE.set(Some(Box::new(move || std::fs::write(taken, b"theirs").unwrap())));
            super::move_to_trash(from, to, None).map(|_receipt| ())
        })
        .unwrap();

        assert!(!file.exists());
        assert_eq!(std::fs::read(trash.path().join("files/file")).unwrap(), b"theirs");
        assert_eq!(std::fs::read(trash.path().join("files/file.2")).unwrap(), b"ours");
        assert_eq!(names_in(&trash.path().join("files")), ["file", "file.2"]);
        assert_eq!(names_in(&trash.path().join("info")), ["file.2.trashinfo"]);
    }

    /// Another program empties the trash while an item is copied out of it.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_copy_stays_if_its_source_is_removed_meanwhile() {
        let Some((trash, home)) = two_filesystems() else { return };
        let home = home.path().canonicalize().unwrap();
        for name in ["file", "folder"] {
            let (from, to) = (trash.path().join(name), home.join(name));
            if name == "folder" {
                std::fs::create_dir(&from).unwrap();
            } else {
                std::fs::write(&from, b"content").unwrap();
            }
            let gone = from.clone();
            in_time(move || {
                let empty = move || if gone.is_dir() { std::fs::remove_dir(gone) } else { std::fs::remove_file(gone) };
                super::copy::BEFORE_ITS_PLACE.set(Some(Box::new(move || empty().unwrap())));
                super::copy::move_by_copy(&from, &to)
            })
            .unwrap();
        }
        assert_eq!(names_in(&home), ["file", "folder"]);
        assert_eq!(std::fs::read(home.join("file")).unwrap(), b"content");
    }

    #[test]
    #[serial]
    fn test_broken_symlinks() {
        crate::tests::init_logging();
        let place = Place::new();

        let file_name_prefix = get_unique_name();
        // Test file symbolic link and directory symbolic link
        let names = [place.file(format!("{file_name_prefix}#0")), place.folder(format!("{file_name_prefix}#1"))];
        let symlink_names: Vec<_> =
            (0..names.len()).map(|i| place.join(format!("{file_name_prefix}#{i}-symlink"))).collect();

        for (i, (name, symlink)) in names.iter().zip(&symlink_names).enumerate() {
            // Create symbolic link
            unix::fs::symlink(name, symlink).unwrap();

            // Break the symbolic link
            if i == 0 {
                std::fs::remove_file(name).unwrap();
            } else {
                std::fs::remove_dir(name).unwrap();
            }

            // Delete and Restore it without errors
            delete(symlink).unwrap();
            let items = list().unwrap();
            let item = items.into_iter().find(|it| it.original_path() == *symlink).unwrap();
            restore_all([item.clone()]).expect("The broken symbolic link should be restored successfully.");

            // Delete and Purge it without errors
            delete(symlink).unwrap();
            purge_all([item]).expect("The broken symbolic link should be purged successfully.");
        }
    }

    #[test]
    fn uri_enc_dec_roundtrip() {
        let fake = format!("/tmp/{}", get_unique_name());
        let path = decode_uri_path(&fake);

        assert_eq!(path.to_str().expect("Path is valid Unicode"), fake, "Decoded path shouldn't be different");

        let encoded = encode_uri_path(&path);
        assert_eq!(encoded, fake, "URL encoded alphanumeric String shouldn't change");
    }

    #[test]
    fn uri_enc_dec_roundtrip_invalid_unicode() {
        let base = OsStr::new(&format!("/tmp/{}/", get_unique_name())).to_os_string();

        // Add invalid UTF-8 byte
        let mut bytes = base.into_encoded_bytes();
        bytes.push(168);
        let fake = OsString::from_vec(bytes);
        assert!(fake.to_str().is_none(), "Invalid Unicode cannot be a Rust String");

        let path = decode_uri_path(&fake);
        assert_eq!(path.as_os_str().as_encoded_bytes(), fake.as_encoded_bytes());

        // Shouldn't panic
        encode_uri_path(&path);
    }

    #[test]
    fn test_canonicalize_path_or_parents() {
        enum CanonicalizeFixture<'a> {
            Dir(&'a str),
            File(&'a str),
            Symlink { path: &'a str, target: &'a str },
            Chmod { path: &'a str, mode: u32 },
        }

        enum CanonicalizeExpectation<'a> {
            Canonical(&'a str),
            PermissionDenied,
        }

        struct CanonicalizeCase<'a> {
            name: &'a str,
            setup: &'a [CanonicalizeFixture<'a>],
            input: &'a str,
            expected: CanonicalizeExpectation<'a>,
            teardown: &'a [CanonicalizeFixture<'a>],
        }

        fn resolve(case_root: &Path, relative_path: &str) -> PathBuf {
            case_root.join(relative_path)
        }

        fn apply_fixtures(case_root: &Path, fixtures: &[CanonicalizeFixture<'_>]) {
            for fixture in fixtures {
                match fixture {
                    CanonicalizeFixture::Dir(path) => {
                        std::fs::create_dir_all(resolve(case_root, path)).unwrap();
                    }
                    CanonicalizeFixture::File(path) => {
                        let path = resolve(case_root, path);
                        if let Some(parent) = path.parent() {
                            std::fs::create_dir_all(parent).unwrap();
                        }
                        File::create_new(path).unwrap();
                    }
                    CanonicalizeFixture::Symlink { path, target } => {
                        let path = resolve(case_root, path);
                        if let Some(parent) = path.parent() {
                            std::fs::create_dir_all(parent).unwrap();
                        }
                        unix::fs::symlink(resolve(case_root, target), path).unwrap();
                    }
                    CanonicalizeFixture::Chmod { path, mode } => {
                        std::fs::set_permissions(resolve(case_root, path), std::fs::Permissions::from_mode(*mode))
                            .unwrap();
                    }
                }
            }
        }

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let cases = [
            CanonicalizeCase {
                name: "path exists",
                setup: &[
                    CanonicalizeFixture::Dir("existing-parent"),
                    CanonicalizeFixture::File("existing-parent/existing-file"),
                ],
                input: "existing-parent/existing-file",
                expected: CanonicalizeExpectation::Canonical("existing-parent/existing-file"),
                teardown: &[],
            },
            CanonicalizeCase {
                name: "path doesn't exist",
                setup: &[CanonicalizeFixture::Dir("existing-parent")],
                input: "existing-parent/missing-file",
                expected: CanonicalizeExpectation::Canonical("existing-parent/missing-file"),
                teardown: &[],
            },
            CanonicalizeCase {
                name: "path is symlink",
                setup: &[
                    CanonicalizeFixture::Dir("existing-parent"),
                    CanonicalizeFixture::File("existing-parent/path-symlink-target"),
                    CanonicalizeFixture::Symlink {
                        path: "existing-parent/path-symlink",
                        target: "existing-parent/path-symlink-target",
                    },
                ],
                input: "existing-parent/path-symlink",
                expected: CanonicalizeExpectation::Canonical("existing-parent/path-symlink-target"),
                teardown: &[],
            },
            CanonicalizeCase {
                name: "no perms to path",
                setup: &[
                    CanonicalizeFixture::Dir("no-perms-path-parent/locked-path"),
                    CanonicalizeFixture::Chmod { path: "no-perms-path-parent/locked-path", mode: 0o000 },
                ],
                input: "no-perms-path-parent/locked-path/child",
                expected: CanonicalizeExpectation::PermissionDenied,
                teardown: &[CanonicalizeFixture::Chmod { path: "no-perms-path-parent/locked-path", mode: 0o700 }],
            },
            CanonicalizeCase {
                name: "parent doesn't exist",
                setup: &[CanonicalizeFixture::Dir("parent-missing-grandparent")],
                input: "parent-missing-grandparent/missing-parent/leaf",
                expected: CanonicalizeExpectation::Canonical("parent-missing-grandparent/missing-parent/leaf"),
                teardown: &[],
            },
            CanonicalizeCase {
                name: "parent is symlink",
                setup: &[
                    CanonicalizeFixture::Dir("parent-symlink-target"),
                    CanonicalizeFixture::File("parent-symlink-target/leaf"),
                    CanonicalizeFixture::Dir("parent-symlink-grandparent"),
                    CanonicalizeFixture::Symlink {
                        path: "parent-symlink-grandparent/parent-link",
                        target: "parent-symlink-target",
                    },
                ],
                input: "parent-symlink-grandparent/parent-link/leaf",
                expected: CanonicalizeExpectation::Canonical("parent-symlink-target/leaf"),
                teardown: &[],
            },
            CanonicalizeCase {
                name: "parent is symlink but path doesn't exist",
                setup: &[
                    CanonicalizeFixture::Dir("parent-symlink-target"),
                    CanonicalizeFixture::Dir("parent-symlink-grandparent"),
                    CanonicalizeFixture::Symlink {
                        path: "parent-symlink-grandparent/parent-link",
                        target: "parent-symlink-target",
                    },
                ],
                input: "parent-symlink-grandparent/parent-link/missing-leaf",
                expected: CanonicalizeExpectation::Canonical("parent-symlink-target/missing-leaf"),
                teardown: &[],
            },
            CanonicalizeCase {
                name: "no perms to parent",
                setup: &[
                    CanonicalizeFixture::Dir("no-perms-parent-grandparent/locked-parent"),
                    CanonicalizeFixture::Chmod { path: "no-perms-parent-grandparent/locked-parent", mode: 0o000 },
                ],
                input: "no-perms-parent-grandparent/locked-parent/leaf/child",
                expected: CanonicalizeExpectation::PermissionDenied,
                teardown: &[CanonicalizeFixture::Chmod {
                    path: "no-perms-parent-grandparent/locked-parent",
                    mode: 0o700,
                }],
            },
            CanonicalizeCase {
                name: "grandparent doesn't exist",
                setup: &[],
                input: "missing-grandparent/parent/leaf",
                expected: CanonicalizeExpectation::Canonical("missing-grandparent/parent/leaf"),
                teardown: &[],
            },
            CanonicalizeCase {
                name: "grandparent is symlink",
                setup: &[
                    CanonicalizeFixture::Dir("grandparent-symlink-target/parent"),
                    CanonicalizeFixture::File("grandparent-symlink-target/parent/leaf"),
                    CanonicalizeFixture::Symlink { path: "grandparent-link", target: "grandparent-symlink-target" },
                ],
                input: "grandparent-link/parent/leaf",
                expected: CanonicalizeExpectation::Canonical("grandparent-symlink-target/parent/leaf"),
                teardown: &[],
            },
            CanonicalizeCase {
                name: "grandparent is symlink but path doesn't exist",
                setup: &[
                    CanonicalizeFixture::Dir("grandparent-symlink-target/parent"),
                    CanonicalizeFixture::Symlink { path: "grandparent-link", target: "grandparent-symlink-target" },
                ],
                input: "grandparent-link/parent/missing-leaf",
                expected: CanonicalizeExpectation::Canonical("grandparent-symlink-target/parent/missing-leaf"),
                teardown: &[],
            },
            CanonicalizeCase {
                name: "grandparent is symlink but parent doesn't exist",
                setup: &[
                    CanonicalizeFixture::Dir("grandparent-symlink-target"),
                    CanonicalizeFixture::Symlink { path: "grandparent-link", target: "grandparent-symlink-target" },
                ],
                input: "grandparent-link/missing-parent/leaf",
                expected: CanonicalizeExpectation::Canonical("grandparent-symlink-target/missing-parent/leaf"),
                teardown: &[],
            },
            CanonicalizeCase {
                name: "grandparent is symlink + parent is symlink",
                setup: &[
                    CanonicalizeFixture::Dir("grandparent-symlink-target"),
                    CanonicalizeFixture::Dir("gp-parent-symlink-target"),
                    CanonicalizeFixture::File("gp-parent-symlink-target/leaf"),
                    CanonicalizeFixture::Symlink {
                        path: "grandparent-symlink-target/parent-link",
                        target: "gp-parent-symlink-target",
                    },
                    CanonicalizeFixture::Symlink { path: "grandparent-link", target: "grandparent-symlink-target" },
                ],
                input: "grandparent-link/parent-link/leaf",
                expected: CanonicalizeExpectation::Canonical("gp-parent-symlink-target/leaf"),
                teardown: &[],
            },
            CanonicalizeCase {
                name: "grandparent is symlink + path is symlink",
                setup: &[
                    CanonicalizeFixture::Dir("grandparent-symlink-target/parent"),
                    CanonicalizeFixture::File("gp-path-symlink-target"),
                    CanonicalizeFixture::Symlink {
                        path: "grandparent-symlink-target/parent/path-link",
                        target: "gp-path-symlink-target",
                    },
                    CanonicalizeFixture::Symlink { path: "grandparent-link", target: "grandparent-symlink-target" },
                ],
                input: "grandparent-link/parent/path-link",
                expected: CanonicalizeExpectation::Canonical("gp-path-symlink-target"),
                teardown: &[],
            },
            CanonicalizeCase {
                name: "grandparent is symlink + parent is symlink + path is symlink",
                setup: &[
                    CanonicalizeFixture::Dir("grandparent-symlink-target"),
                    CanonicalizeFixture::Dir("gp-parent-path-parent-target"),
                    CanonicalizeFixture::Dir("gp-parent-path-symlink-target-parent"),
                    CanonicalizeFixture::File("gp-parent-path-symlink-target-parent/leaf-target"),
                    CanonicalizeFixture::Symlink {
                        path: "gp-parent-path-parent-target/path-link",
                        target: "gp-parent-path-symlink-target-parent/leaf-target",
                    },
                    CanonicalizeFixture::Symlink {
                        path: "grandparent-symlink-target/path-parent-link",
                        target: "gp-parent-path-parent-target",
                    },
                    CanonicalizeFixture::Symlink { path: "grandparent-link", target: "grandparent-symlink-target" },
                ],
                input: "grandparent-link/path-parent-link/path-link",
                expected: CanonicalizeExpectation::Canonical("gp-parent-path-symlink-target-parent/leaf-target"),
                teardown: &[],
            },
            CanonicalizeCase {
                name: "no perms to grandparent",
                setup: &[
                    CanonicalizeFixture::Dir("locked-grandparent/parent"),
                    CanonicalizeFixture::Chmod { path: "locked-grandparent", mode: 0o000 },
                ],
                input: "locked-grandparent/parent/leaf/child",
                expected: CanonicalizeExpectation::PermissionDenied,
                teardown: &[CanonicalizeFixture::Chmod { path: "locked-grandparent", mode: 0o700 }],
            },
        ];

        for (index, case) in cases.iter().enumerate() {
            let case_root = root.join(format!("case-{index}"));
            std::fs::create_dir(&case_root).unwrap();
            apply_fixtures(&case_root, case.setup);

            let input = resolve(&case_root, case.input);
            match case.expected {
                CanonicalizeExpectation::Canonical(expected) => {
                    let expected = resolve(&case_root, expected);
                    let canonical = canonicalize_path_or_parents(&input).unwrap_or_else(|err| {
                        panic!("case `{}` unexpectedly failed for {:?}: {:?}", case.name, input, err);
                    });
                    assert_eq!(canonical, expected, "case `{}` produced an unexpected canonical path", case.name);
                }
                CanonicalizeExpectation::PermissionDenied => match canonicalize_path_or_parents(&input).unwrap_err() {
                    Error::FileSystem { path, source } => {
                        assert_eq!(path, input, "case `{}` returned an unexpected failing path", case.name);
                        assert_eq!(
                            source.kind(),
                            ErrorKind::PermissionDenied,
                            "case `{}` returned an unexpected error",
                            case.name
                        );
                    }
                    err => panic!("case `{}` returned an unexpected error for {:?}: {:?}", case.name, input, err),
                },
            }

            apply_fixtures(&case_root, case.teardown);
        }
    }

    //////////////////////////////////////////////////////////////////////////////////////
    /// System
    //////////////////////////////////////////////////////////////////////////////////////

    #[derive(Debug)]
    pub enum SystemTrashError {
        NoTrashProgram,
        // Read by nothing but Debug, when a test fails.
        #[allow(dead_code)]
        Other(Error),
    }
    impl fmt::Display for SystemTrashError {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(f, "SystemTrashError during a `trash` operation: {:?}", self)
        }
    }
    impl std::error::Error for SystemTrashError {}

    fn is_program_in_path(program: &str) -> bool {
        if let Some(path_vars) = std::env::var_os("PATH") {
            for path in std::env::split_paths(&path_vars) {
                let full_path = path.join(program);
                if full_path.is_file() {
                    return true;
                }
            }
        }
        false
    }

    /// This is based on the electron library's implementation.
    /// See: https://github.com/electron/electron/blob/34c4c8d5088fa183f56baea28809de6f2a427e02/shell/common/platform_util_linux.cc#L96
    pub fn delete_all_canonicalized_using_system_program(full_paths: Vec<PathBuf>) -> Result<(), SystemTrashError> {
        static DEFAULT_TRASH: &str = "gio";
        let trash = {
            // Determine desktop environment and set accordingly.
            let desktop_env = get_desktop_environment();
            if desktop_env == DesktopEnvironment::Kde4 || desktop_env == DesktopEnvironment::Kde5 {
                "kioclient5"
            } else if desktop_env == DesktopEnvironment::Kde3 {
                "kioclient"
            } else {
                DEFAULT_TRASH
            }
        };

        let mut argv = Vec::<OsString>::with_capacity(full_paths.len() + 2);

        if trash == "kioclient5" || trash == "kioclient" {
            //argv.push(trash.into());
            argv.push("move".into());
            for full_path in &full_paths {
                argv.push(full_path.into());
            }
            argv.push("trash:/".into());
        } else {
            //argv.push_back(ELECTRON_DEFAULT_TRASH);
            argv.push("trash".into());
            for full_path in &full_paths {
                argv.push(full_path.into());
            }
        }
        if !is_program_in_path(trash) {
            return Err(SystemTrashError::NoTrashProgram);
        }
        // Execute command
        let mut command = Command::new(trash);
        command.args(argv);
        let result = command.output().map_err(|e| {
            SystemTrashError::Other(Error::Unknown {
                description: format!("Tried executing: {:?} - Error was: {}", command, e),
            })
        })?;
        if !result.status.success() {
            let stderr = String::from_utf8_lossy(&result.stderr);
            return Err(SystemTrashError::Other(Error::Unknown {
                description: format!("Used '{}', stderr: {}", trash, stderr),
            }));
        }
        Ok(())
    }

    pub fn delete_all_using_system_program<I, T>(paths: I) -> Result<(), SystemTrashError>
    where
        I: IntoIterator<Item = T>,
        T: AsRef<Path>,
    {
        let full_paths = canonicalize_paths(paths).map_err(SystemTrashError::Other)?;
        delete_all_canonicalized_using_system_program(full_paths)
    }

    #[derive(PartialEq)]
    enum DesktopEnvironment {
        Other,
        Cinnamon,
        Gnome,
        // KDE3, KDE4 and KDE5 are sufficiently different that we count
        // them as different desktop environments here.
        Kde3,
        Kde4,
        Kde5,
        Pantheon,
        Unity,
        Xfce,
    }

    fn env_has_var(name: &str) -> bool {
        env::var_os(name).is_some()
    }

    /// See: https://chromium.googlesource.com/chromium/src/+/dd407d416fa941c04e33d81f2b1d8cab8196b633/base/nix/xdg_util.cc#57
    fn get_desktop_environment() -> DesktopEnvironment {
        static KDE_SESSION_ENV_VAR: &str = "KDE_SESSION_VERSION";
        // XDG_CURRENT_DESKTOP is the newest standard circa 2012.
        if let Ok(xdg_current_desktop) = env::var("XDG_CURRENT_DESKTOP") {
            // It could have multiple values separated by colon in priority order.
            for value in xdg_current_desktop.split(':') {
                let value = value.trim();
                if value.is_empty() {
                    continue;
                }
                match value {
                    "Unity" => {
                        // gnome-fallback sessions set XDG_CURRENT_DESKTOP to Unity
                        // DESKTOP_SESSION can be gnome-fallback or gnome-fallback-compiz
                        if let Ok(desktop_session) = env::var("DESKTOP_SESSION") {
                            if desktop_session.contains("gnome-fallback") {
                                return DesktopEnvironment::Gnome;
                            }
                        }
                        return DesktopEnvironment::Unity;
                    }
                    "GNOME" => {
                        return DesktopEnvironment::Gnome;
                    }
                    "X-Cinnamon" => {
                        return DesktopEnvironment::Cinnamon;
                    }
                    "KDE" => {
                        if let Ok(kde_session) = env::var(KDE_SESSION_ENV_VAR) {
                            if kde_session == "5" {
                                return DesktopEnvironment::Kde5;
                            }
                        }
                        return DesktopEnvironment::Kde4;
                    }
                    "Pantheon" => {
                        return DesktopEnvironment::Pantheon;
                    }
                    "XFCE" => {
                        return DesktopEnvironment::Xfce;
                    }
                    _ => {}
                }
            }
        }

        // DESKTOP_SESSION was what everyone  used in 2010.
        if let Ok(desktop_session) = env::var("DESKTOP_SESSION") {
            match desktop_session.as_str() {
                "gnome" | "mate" => {
                    return DesktopEnvironment::Gnome;
                }
                "kde4" | "kde-plasma" => {
                    return DesktopEnvironment::Kde4;
                }
                "kde" => {
                    // This may mean KDE4 on newer systems, so we have to check.
                    if env_has_var(KDE_SESSION_ENV_VAR) {
                        return DesktopEnvironment::Kde4;
                    }
                    return DesktopEnvironment::Kde3;
                }
                "xubuntu" => {
                    return DesktopEnvironment::Xfce;
                }
                _ => {}
            }
            if desktop_session.contains("xfce") {
                return DesktopEnvironment::Xfce;
            }
        }

        // Fall back on some older environment variables.
        // Useful particularly in the DESKTOP_SESSION=default case.
        if env_has_var("GNOME_DESKTOP_SESSION_ID") {
            return DesktopEnvironment::Gnome;
        } else if env_has_var("KDE_FULL_SESSION") {
            if env_has_var(KDE_SESSION_ENV_VAR) {
                return DesktopEnvironment::Kde4;
            }
            return DesktopEnvironment::Kde3;
        }

        DesktopEnvironment::Other
    }
}
