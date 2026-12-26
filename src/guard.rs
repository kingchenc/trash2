//! Paths that the caller protects from being trashed.

use std::{
    error, fmt, fs, io,
    path::{Path, PathBuf},
    sync::Arc,
};

use crate::{canonicalize_paths, Error, TrashContext, TrashItem};

/// A [`TrashContext`] that refuses to trash what its caller protects.
///
/// It is made by [`TrashContext::protect_paths`] or [`TrashContext::protect_by`]. Nothing is
/// protected but what the caller says.
///
/// Refused is a protected file or folder, and every folder that holds one, at any depth. That is
/// seen before anything is moved: if one path of a call is refused, none of them goes. What lies
/// *in* a protected folder can be trashed, unless it is protected too.
///
/// It is the file that counts, not how its path is written: links on the way to it, `..`, another
/// case where the system does not tell them apart and the short names of Windows lead to the same
/// one. So another hard link to a protected file is refused as well.
///
/// # Example
///
/// ```
/// use std::fs;
/// use trash2::{GuardedError, TrashContext};
/// # #[allow(dead_code)] mod place { include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/place/mod.rs")); }
/// # let place = place::Place::enter();
///
/// fs::create_dir_all("work/letters").unwrap();
/// fs::write("work/draft.txt", "").unwrap();
/// # place.note("work/draft.txt");
///
/// let trash = TrashContext::new().protect_paths(["work/letters"]).unwrap();
/// trash.delete("work/draft.txt").unwrap();
/// match trash.delete("work") {
///     Err(GuardedError::Protected { protected, .. }) => assert!(protected.ends_with("letters")),
///     other => panic!("{other:?}"),
/// }
/// ```
#[derive(Clone, Default)]
pub struct GuardedContext {
    context: TrashContext,
    /// Absolute, and otherwise as they were given: what they lead to can change until a deletion.
    paths: Vec<PathBuf>,
    checks: Vec<Arc<Check>>,
}

type Check = dyn Fn(&Path) -> bool + Send + Sync;

impl TrashContext {
    /// Makes a context that refuses to trash the given files and folders, and every folder that
    /// holds one of them. See [`GuardedContext`].
    ///
    /// A path that does not exist protects what is there when something is trashed. A relative one
    /// is resolved now. If a path is a link, both the link and what it leads to are protected.
    ///
    /// # Errors
    ///
    /// If a path is empty or cannot be made absolute.
    pub fn protect_paths<I, T>(self, paths: I) -> Result<GuardedContext, Error>
    where
        I: IntoIterator<Item = T>,
        T: AsRef<Path>,
    {
        GuardedContext { context: self, ..Default::default() }.protect_paths(paths)
    }

    /// Makes a context that refuses to trash every path for which `is_protected` answers `true`,
    /// and every folder that holds one. See [`GuardedContext`].
    ///
    /// The check is asked for each path that is to be trashed and, if that is a folder, for all
    /// that is in it, which takes its time in a large one. It is given whole paths, with links on
    /// the way resolved and names as they are on the disk. Links in the folder are not followed.
    ///
    /// # Example
    ///
    /// ```
    /// use std::fs;
    /// use trash2::TrashContext;
    /// # #[allow(dead_code)] mod place { include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/place/mod.rs")); }
    /// # let place = place::Place::enter();
    ///
    /// fs::create_dir_all("work/signed").unwrap();
    /// fs::write("work/signed/contract.txt", "").unwrap();
    ///
    /// let trash = TrashContext::new().protect_by(|path| path.ends_with("contract.txt"));
    /// assert!(trash.delete("work").is_err());
    /// ```
    pub fn protect_by<F>(self, is_protected: F) -> GuardedContext
    where
        F: Fn(&Path) -> bool + Send + Sync + 'static,
    {
        GuardedContext { context: self, ..Default::default() }.protect_by(is_protected)
    }
}

impl GuardedContext {
    /// Protects more paths, see [`TrashContext::protect_paths`].
    pub fn protect_paths<I, T>(mut self, paths: I) -> Result<Self, Error>
    where
        I: IntoIterator<Item = T>,
        T: AsRef<Path>,
    {
        for path in paths {
            let path = path.as_ref();
            let absolute = std::path::absolute(path);
            self.paths.push(absolute.map_err(|_| Error::CanonicalizePath { original: path.to_owned() })?);
        }
        Ok(self)
    }

    /// Adds a check, see [`TrashContext::protect_by`]. One of all that says `true` is enough.
    pub fn protect_by<F>(mut self, is_protected: F) -> Self
    where
        F: Fn(&Path) -> bool + Send + Sync + 'static,
    {
        self.checks.push(Arc::new(is_protected));
        self
    }

    /// Like [`TrashContext::delete`], unless the path is protected.
    pub fn delete<T: AsRef<Path>>(&self, path: T) -> Result<(), GuardedError> {
        self.delete_all(&[path])
    }

    /// Like [`TrashContext::delete_all`], unless one of the paths is protected.
    pub fn delete_all<I, T>(&self, paths: I) -> Result<(), GuardedError>
    where
        I: IntoIterator<Item = T>,
        T: AsRef<Path>,
    {
        Ok(self.context.delete_all_canonicalized(self.allowed(paths)?)?)
    }

    /// Like [`TrashContext::delete_with_info`], unless the path is protected.
    pub fn delete_with_info<T: AsRef<Path>>(&self, path: T) -> Result<Option<TrashItem>, GuardedError> {
        Ok(self.delete_all_with_info(&[path])?.pop().expect("there is an answer for each path")?)
    }

    /// Like [`TrashContext::delete_all_with_info`], unless one of the paths is protected.
    pub fn delete_all_with_info<I, T>(&self, paths: I) -> Result<Vec<Result<Option<TrashItem>, Error>>, GuardedError>
    where
        I: IntoIterator<Item = T>,
        T: AsRef<Path>,
    {
        Ok(self.context.delete_all_canonicalized_with_info(self.allowed(paths)?)?)
    }

    /// The canonical paths, if all of them may go.
    fn allowed<I, T>(&self, paths: I) -> Result<Vec<PathBuf>, GuardedError>
    where
        I: IntoIterator<Item = T>,
        T: AsRef<Path>,
    {
        let full_paths = canonicalize_paths(paths)?;
        let kept = self.paths.iter().map(|path| Kept::new(path)).collect::<Result<Vec<_>, _>>()?;
        let kept: Vec<_> = kept.into_iter().flatten().collect();
        let mounts = Mounts::read();
        for path in &full_paths {
            let file = match FileId::of(path) {
                Ok(file) => file,
                // There is nothing to protect, and the deletion says that it is not there.
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(_) => return Err(cannot_look_at(path)),
            };
            if let Some(kept) = kept.iter().find(|kept| kept.goes_with(path, &file, &mounts)) {
                return Err(GuardedError::Protected { path: path.clone(), protected: kept.path.clone() });
            }
            if !self.checks.is_empty() {
                let real_path = real_path(path).map_err(|_| cannot_look_at(path))?;
                if let Some(protected) = self.find_protected(real_path)? {
                    return Err(GuardedError::Protected { path: path.clone(), protected });
                }
            }
        }
        Ok(full_paths)
    }

    /// The first path that a check protects, of this one and all below it.
    fn find_protected(&self, path: PathBuf) -> Result<Option<PathBuf>, GuardedError> {
        let mut paths = vec![path];
        while let Some(path) = paths.pop() {
            if self.checks.iter().any(|is_protected| is_protected(&path)) {
                return Ok(Some(path));
            }
            // What cannot be looked at could be protected.
            let gone = |error: &io::Error| error.kind() == io::ErrorKind::NotFound;
            match path.symlink_metadata() {
                Ok(metadata) if metadata.is_dir() => {}
                Ok(_) => continue,
                Err(error) if gone(&error) => continue,
                Err(_) => return Err(cannot_look_at(&path)),
            }
            match fs::read_dir(&path) {
                Ok(entries) => {
                    for entry in entries {
                        paths.push(entry.map_err(|_| cannot_look_at(&path))?.path());
                    }
                }
                Err(error) if gone(&error) => {}
                Err(_) => return Err(cannot_look_at(&path)),
            }
        }
        Ok(None)
    }
}

impl fmt::Debug for GuardedContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GuardedContext")
            .field("context", &self.context)
            .field("paths", &self.paths)
            .field("checks", &self.checks.len())
            .finish()
    }
}

/// Why a [`GuardedContext`] did not trash something.
#[derive(Debug)]
#[non_exhaustive]
pub enum GuardedError {
    /// A path is protected, or a folder that holds what is. Nothing was moved.
    Protected {
        /// The path that was to be trashed.
        path: PathBuf,
        /// What is protected: the path as the caller gave it, made absolute, or the one for which
        /// the check said so.
        protected: PathBuf,
    },
    /// The error that a [`TrashContext`] gives. Also if it could not be told whether something is
    /// protected; then nothing was moved.
    Trash(Error),
}

impl fmt::Display for GuardedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Protected { path, protected } if path == protected => write!(f, "{path:?} is protected"),
            Self::Protected { path, protected } => {
                write!(f, "{path:?} would take {protected:?} along, which is protected")
            }
            Self::Trash(error) => error.fmt(f),
        }
    }
}

impl error::Error for GuardedError {
    fn source(&self) -> Option<&(dyn error::Error + 'static)> {
        match self {
            Self::Protected { .. } => None,
            Self::Trash(error) => error.source(),
        }
    }
}

impl From<Error> for GuardedError {
    fn from(error: Error) -> Self {
        Self::Trash(error)
    }
}

fn cannot_look_at(path: &Path) -> GuardedError {
    GuardedError::Trash(Error::CouldNotAccess { target: path.display().to_string() })
}

/// A protected path as it is now, with every folder that holds it.
struct Kept {
    /// As it was given.
    path: PathBuf,
    /// The file, what it leads to if it is a link, and the folders above both.
    places: Vec<PathBuf>,
    files: Vec<FileId>,
}

impl Kept {
    /// `None` if nothing is there.
    fn new(path: &Path) -> Result<Option<Self>, GuardedError> {
        let or_none = |result: io::Result<PathBuf>| match result {
            Ok(path) => Ok(Some(path)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(_) => Err(cannot_look_at(path)),
        };
        // The entry itself, of which only the last part can be a link, and where it leads.
        let entry = match (path.parent(), path.file_name()) {
            (Some(parent), Some(name)) => or_none(parent.canonicalize())?.map(|parent| parent.join(name)),
            _ => None,
        };
        let target = or_none(path.canonicalize())?;

        let mut kept = Self { path: path.to_owned(), places: Vec::new(), files: Vec::new() };
        for start in entry.iter().chain(&target) {
            match FileId::of(start) {
                Ok(_) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(_) => return Err(cannot_look_at(path)),
            }
            for place in start.ancestors() {
                // A folder above that we may not look at still counts by its path.
                kept.files.extend(FileId::of(place));
                kept.places.push(place.to_owned());
            }
        }
        Ok(Some(kept).filter(|kept| !kept.places.is_empty()))
    }

    /// Whether this would go if `path` went.
    fn goes_with(&self, path: &Path, file: &FileId, mounts: &Mounts) -> bool {
        self.files.contains(file)
            || self.places.iter().any(|place| place == path)
            || self.places.iter().any(|place| mounts.is_seen_below(place, path))
    }
}

#[cfg(all(target_os = "linux", feature = "freedesktop"))]
use crate::platform::common_mount::Mounts;

/// Elsewhere the mounts are not looked at.
#[cfg(not(all(target_os = "linux", feature = "freedesktop")))]
struct Mounts;

#[cfg(not(all(target_os = "linux", feature = "freedesktop")))]
impl Mounts {
    fn read() -> Self {
        Self
    }

    fn is_seen_below(&self, _place: &Path, _folder: &Path) -> bool {
        false
    }
}

/// The path with every name as it is on the disk. A link at its end is not followed.
fn real_path(path: &Path) -> io::Result<PathBuf> {
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else { return path.canonicalize() };
    let real = if path.symlink_metadata()?.is_symlink() {
        let parent = parent.canonicalize()?;
        let file = FileId::of(path)?;
        let entries = || Ok::<_, io::Error>(fs::read_dir(&parent)?.flatten().map(|entry| entry.file_name()));
        let is_there = entries()?.any(|entry| entry == name);
        let other_case = |entry: &std::ffi::OsString| FileId::of(&parent.join(entry)).is_ok_and(|id| id == file);
        let entry = if is_there { None } else { entries()?.find(other_case) };
        parent.join(entry.as_deref().unwrap_or(name))
    } else {
        path.canonicalize()?
    };
    #[cfg(windows)]
    let real = crate::platform::ordinary_path(&real).unwrap_or(real);
    Ok(real)
}

/// What makes a file or folder the same under every path that leads to it. Links are not followed.
#[derive(Debug, PartialEq, Eq)]
struct FileId {
    volume: u64,
    file: u128,
}

impl FileId {
    #[cfg(unix)]
    fn of(path: &Path) -> io::Result<Self> {
        use std::os::unix::fs::MetadataExt;
        let metadata = path.symlink_metadata()?;
        Ok(Self { volume: metadata.dev(), file: metadata.ino().into() })
    }

    #[cfg(windows)]
    fn of(path: &Path) -> io::Result<Self> {
        use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
        use windows::Win32::{Foundation::HANDLE, Storage::FileSystem::*};

        // Without any access asked for, it can be opened also where it may not be read.
        let flags = FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT;
        let file = fs::OpenOptions::new().access_mode(0).custom_flags(flags.0).open(path)?;
        let handle = HANDLE(file.as_raw_handle());
        let mut id = FILE_ID_INFO::default();
        let size = std::mem::size_of_val(&id) as u32;
        // SAFETY: The handle is open, and `id` has the size that is said.
        if unsafe { GetFileInformationByHandleEx(handle, FileIdInfo, (&raw mut id).cast(), size) }.is_ok() {
            return Ok(Self { volume: id.VolumeSerialNumber, file: u128::from_le_bytes(id.FileId.Identifier) });
        }
        // Not every filesystem has the longer kind.
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: The handle is open.
        unsafe { GetFileInformationByHandle(handle, &mut info) }?;
        let file = u128::from(info.nFileIndexHigh) << 32 | u128::from(info.nFileIndexLow);
        Ok(Self { volume: info.dwVolumeSerialNumber.into(), file })
    }
}
