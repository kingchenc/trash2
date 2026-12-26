//! Uses every public name of `trash` 5.4.2, each with its whole signature. It builds with
//! trash2 only as long as nothing of that is missing or changed.

#![deny(warnings)]

use std::{
    error,
    ffi::OsString,
    fmt::{Debug, Display},
    hash::Hash,
    path::{Path, PathBuf},
};

use trash::{Error, TrashContext, TrashItem, TrashItemMetadata, TrashItemSize};

pub const CONTEXT: TrashContext = TrashContext::new();
pub const DEFAULT: TrashContext = trash::DEFAULT_TRASH_CTX;

type Done = Result<(), Error>;

/// Takes what has exactly the type said.
fn is<T>(_: T) {}

pub fn functions() {
    let _: fn(PathBuf) -> Done = trash::delete::<PathBuf>;
    let _: fn(Vec<PathBuf>) -> Done = trash::delete_all::<Vec<PathBuf>, PathBuf>;
    let _: fn(&TrashContext, &'static str) -> Done = TrashContext::delete::<&str>;
    let _: fn(&TrashContext, [&'static Path; 2]) -> Done = TrashContext::delete_all::<[&Path; 2], &Path>;
    let _: fn(String) -> Error = trash::into_unknown::<String>;
    let _: fn(&TrashItem) -> PathBuf = TrashItem::original_path;
    let _: fn(&TrashItemSize) -> Option<u64> = TrashItemSize::size;
    let _: fn(&TrashItemSize) -> Option<usize> = TrashItemSize::entries;
}

pub fn traits() {
    fn context<T: Clone + Default + Debug + Send + Sync + Unpin + 'static>() {}
    fn error<T: error::Error + Display + Debug + Send + Sync + 'static>() {}
    fn item<T: Debug + Clone + Eq + Hash + Send + Sync + Unpin + 'static>() {}
    fn value<T: Debug + Copy + Ord + Hash + Send + Sync + Unpin + 'static>() {}
    context::<TrashContext>();
    error::<Error>();
    item::<TrashItem>();
    value::<TrashItemSize>();
    value::<TrashItemMetadata>();
}

/// Without a last arm for the rest: a new variant would break programs that do this.
pub fn every_error(error: Error) {
    match error {
        Error::Unknown { description } => is::<String>(description),
        Error::Os { code, description } => is::<(i32, String)>((code, description)),
        #[cfg(all(unix, not(target_os = "macos"), feature = "freedesktop"))]
        Error::FileSystem { path, source } => is::<(PathBuf, std::io::Error)>((path, source)),
        #[cfg(all(unix, not(target_os = "macos"), feature = "portal", not(feature = "freedesktop")))]
        Error::Portal { status_code, source } => {
            is::<Option<u32>>(status_code);
            let _: Option<Box<dyn error::Error>> = source.map(|source| source.into());
        }
        Error::TargetedRoot => {}
        Error::CouldNotAccess { target } => is::<String>(target),
        Error::CanonicalizePath { original } => is::<PathBuf>(original),
        Error::ConvertOsString { original } => is::<OsString>(original),
        Error::RestoreCollision { path, remaining_items } => is::<(PathBuf, Vec<TrashItem>)>((path, remaining_items)),
        Error::RestoreTwins { path, items } => is::<(PathBuf, Vec<TrashItem>)>((path, items)),
    }
}

/// Made and taken apart with every field named: a new field would break this too.
pub fn every_field(id: OsString, name: OsString, original_parent: PathBuf, time_deleted: i64) -> TrashItemMetadata {
    let item = TrashItem { id, name, original_parent, time_deleted };
    let TrashItem { id: _, name: _, original_parent: _, time_deleted: _ } = item;
    let TrashItemMetadata { size } = TrashItemMetadata { size: TrashItemSize::Bytes(1) };
    match size {
        TrashItemSize::Bytes(bytes) => is::<u64>(bytes),
        TrashItemSize::Entries(entries) => is::<usize>(entries),
    }
    TrashItemMetadata { size }
}

#[cfg(any(windows, all(unix, not(target_os = "macos"), feature = "freedesktop")))]
pub fn os_limited() {
    use trash::os_limited;

    let _: fn() -> Result<Vec<TrashItem>, Error> = os_limited::list;
    let _: fn() -> Result<bool, Error> = os_limited::is_empty;
    let _: fn(&TrashItem) -> Result<TrashItemMetadata, Error> = os_limited::metadata;
    let _: fn(Vec<TrashItem>) -> Done = os_limited::purge_all::<Vec<TrashItem>>;
    let _: fn(&'static [TrashItem]) -> Done = os_limited::purge_all::<&[TrashItem]>;
    let _: fn(Vec<TrashItem>) -> Done = os_limited::restore_all::<Vec<TrashItem>>;
    #[cfg(unix)]
    let _: fn() -> Result<std::collections::HashSet<PathBuf>, Error> = os_limited::trash_folders;
}

/// Calls that leave it to the function to say what the items are: a wider signature would not
/// do that any more.
#[cfg(any(windows, all(unix, not(target_os = "macos"), feature = "freedesktop")))]
pub fn inferred(items: Vec<TrashItem>) -> Done {
    use trash::os_limited::{purge_all, restore_all};

    restore_all(vec![])?;
    restore_all([])?;
    restore_all(Vec::new())?;
    restore_all(None)?;
    restore_all(std::iter::empty())?;
    restore_all(items.iter().take(1).cloned())?;
    restore_all(items.iter().map(|item| item.to_owned()).collect::<Vec<_>>())?;
    purge_all(&items)?;
    purge_all(items.iter().filter(|item| item.name == "name"))?;
    purge_all(items)
}

#[cfg(target_os = "macos")]
pub fn macos() {
    use trash::macos::{DeleteMethod, PlatformTrashContext, TrashContextExtMacos};

    const _: PlatformTrashContext = PlatformTrashContext::new();
    const _: DeleteMethod = DeleteMethod::new();
    fn value<T: Copy + Debug + Default>(_: T) {}
    match DeleteMethod::default() {
        method @ (DeleteMethod::Finder | DeleteMethod::NsFileManager) => value(method),
    }
    fn method_of<T: TrashContextExtMacos>() {
        let _: fn(&mut T, DeleteMethod) = T::set_delete_method;
        let _: fn(&T) -> DeleteMethod = T::delete_method;
    }
    method_of::<TrashContext>();
}
