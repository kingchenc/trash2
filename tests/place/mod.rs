// A place for one test: a folder of its own that goes when the test ends, passed or failed,
// together with everything from it that lies in the trash. Nothing else in the trash is
// touched: what goes is known by the whole path it was deleted from, on macOS, which does not
// tell that, by the file itself.
//
// The tests of the library, those in tests/ and the examples in the documentation share this
// file. The last take it in with `include!`, so there are no `//!` comments here.

use std::{
    fs::{self, File},
    path::{Path, PathBuf},
};

pub struct Place {
    dir: Option<tempfile::TempDir>,
    /// Its path as the trash knows it.
    root: PathBuf,
    /// Where the program was before it went in.
    before: Option<PathBuf>,
    #[cfg(target_os = "macos")]
    noted: std::sync::Mutex<Vec<(u64, u64)>>,
}

impl Place {
    /// It lies in the current folder, not in that for temporary files: that one can be on a
    /// filesystem of its own, which has another trash or none.
    pub fn new() -> Self {
        let dir = tempfile::Builder::new().prefix("trash-test-").tempdir_in(".").unwrap();
        let root = dir.path().canonicalize().unwrap();
        #[cfg(windows)]
        let root = PathBuf::from(root.to_str().unwrap().trim_start_matches(r"\\?\"));
        Self {
            dir: Some(dir),
            root,
            before: None,
            #[cfg(target_os = "macos")]
            noted: Default::default(),
        }
    }

    /// Makes it the current folder too. Only for a program that runs one test.
    pub fn enter() -> Self {
        let mut place = Self::new();
        place.before = Some(std::env::current_dir().unwrap());
        std::env::set_current_dir(&place.root).unwrap();
        place
    }

    pub fn path(&self) -> &Path {
        &self.root
    }

    pub fn join(&self, name: impl AsRef<Path>) -> PathBuf {
        self.root.join(name)
    }

    /// The path from the current folder to something in here.
    pub fn relative(&self, name: impl AsRef<Path>) -> PathBuf {
        Path::new(self.root.file_name().unwrap()).join(name)
    }

    /// An empty file in here.
    pub fn file(&self, name: impl AsRef<Path>) -> PathBuf {
        let path = self.join(name);
        File::create_new(&path).unwrap();
        self.note(&path);
        path
    }

    /// An empty folder in here.
    pub fn folder(&self, name: impl AsRef<Path>) -> PathBuf {
        let path = self.join(name);
        fs::create_dir(&path).unwrap();
        self.note(&path);
        path
    }

    /// To be called before something is deleted that was made by other means than the above:
    /// it stays the same file in the trash of macOS and is found there by that.
    pub fn note(&self, path: impl AsRef<Path>) {
        #[cfg(target_os = "macos")]
        {
            use std::os::unix::fs::MetadataExt;
            let metadata = path.as_ref().symlink_metadata().unwrap();
            self.noted.lock().unwrap().push((metadata.dev(), metadata.ino()));
        }
        #[cfg(not(target_os = "macos"))]
        let _ = path;
    }

    fn is_from_here(&self, original: &Path) -> bool {
        original != self.root && original.starts_with(&self.root)
    }

    /// What of this place lies in the trash.
    #[cfg(any(windows, all(unix, not(target_os = "macos"), feature = "freedesktop")))]
    pub fn trashed(&self) -> Vec<trash2::TrashItem> {
        let mut items = trash2::os_limited::list().unwrap();
        items.retain(|item| self.is_from_here(&item.original_path()));
        items
    }

    #[cfg(any(windows, all(unix, not(target_os = "macos"), feature = "freedesktop")))]
    fn take_out_of_the_trash(&self) -> Result<(), String> {
        let mut items = trash2::os_limited::list().map_err(|error| error.to_string())?;
        items.retain(|item| self.is_from_here(&item.original_path()));
        trash2::os_limited::purge_all(items).map_err(|error| error.to_string())
    }

    /// The portal puts things into the trash and can do nothing else, so this looks into the
    /// home trash itself.
    #[cfg(all(unix, not(target_os = "macos"), not(feature = "freedesktop")))]
    fn take_out_of_the_trash(&self) -> Result<(), String> {
        use std::{
            ffi::OsStr,
            os::unix::ffi::{OsStrExt, OsStringExt},
        };

        let data = std::env::var_os("XDG_DATA_HOME").filter(|path| !path.is_empty()).map(PathBuf::from);
        let data = data.unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap()).join(".local/share"));
        let trash = data.join("Trash");
        let Ok(infos) = fs::read_dir(trash.join("info")) else { return Ok(()) };
        for info in infos {
            let info = info.map_err(|error| error.to_string())?.path();
            let Ok(text) = fs::read(&info) else { continue };
            let Some(encoded) = text.split(|&byte| byte == b'\n').find_map(|line| line.strip_prefix(b"Path=")) else {
                continue;
            };
            let mut original = Vec::new();
            let mut rest = encoded;
            while let [first, after @ ..] = rest {
                let hex = after.get(..2).and_then(|two| u8::from_str_radix(std::str::from_utf8(two).ok()?, 16).ok());
                (original, rest) = match (first, hex) {
                    (b'%', Some(byte)) => ([original, vec![byte]].concat(), &after[2..]),
                    _ => ([original, vec![*first]].concat(), after),
                };
            }
            if self.is_from_here(Path::new(&std::ffi::OsString::from_vec(original))) {
                let name = OsStr::from_bytes(info.file_name().unwrap().as_bytes().strip_suffix(b".trashinfo").unwrap());
                remove(&trash.join("files").join(name)).map_err(|error| error.to_string())?;
                fs::remove_file(&info).map_err(|error| error.to_string())?;
            }
        }
        Ok(())
    }

    #[cfg(target_os = "macos")]
    fn take_out_of_the_trash(&self) -> Result<(), String> {
        use std::os::unix::fs::MetadataExt;

        let noted = self.noted.lock().unwrap();
        if noted.is_empty() {
            return Ok(());
        }
        let trash = PathBuf::from(std::env::var_os("HOME").unwrap()).join(".Trash");
        let entries = match fs::read_dir(&trash) {
            Ok(entries) => entries,
            // Only programs with full access to the disk may look into it.
            Err(error) => {
                eprintln!("what this test deleted stays in the trash: {trash:?} cannot be read: {error}");
                return Ok(());
            }
        };
        for entry in entries {
            let path = entry.map_err(|error| error.to_string())?.path();
            let Ok(metadata) = path.symlink_metadata() else { continue };
            if noted.contains(&(metadata.dev(), metadata.ino())) {
                remove(&path).map_err(|error| error.to_string())?;
            }
        }
        Ok(())
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let taken = self.take_out_of_the_trash();
        if let Some(before) = &self.before {
            std::env::set_current_dir(before).unwrap();
        }
        let removed = self.dir.take().unwrap().close();
        // A test that fails already says why; a second panic would hide that.
        if !std::thread::panicking() {
            taken.expect("what this test deleted must leave the trash");
            removed.expect("the folder of this test must go");
        }
    }
}

#[cfg(any(target_os = "macos", all(unix, not(feature = "freedesktop"))))]
fn remove(path: &Path) -> std::io::Result<()> {
    if path.symlink_metadata()?.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    }
}

/// A name that nothing else has: it holds the number of the process.
pub fn get_unique_name() -> String {
    use std::sync::atomic::{AtomicU32, Ordering};

    static COUNT: AtomicU32 = AtomicU32::new(0);
    format!("trash-test-{}-{}", std::process::id(), COUNT.fetch_add(1, Ordering::Relaxed))
}

pub fn init_logging() {
    let _ = env_logger::builder().is_test(true).try_init();
}
