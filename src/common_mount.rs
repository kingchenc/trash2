//! Moves between two folders that lie on one filesystem but are seen through different mounts.
//!
//! `rename` refuses to go from one mount to another, even where both show the same filesystem,
//! as bind mounts do. The two folders can often be reached through a third mount as well, one
//! that shows a part of the filesystem that holds both. Under their paths there, a rename works:
//! nothing is copied, and either all of it has happened or nothing.
//!
//! Mounts can change at any time and can hide each other, so nothing the mount table says is
//! believed: both folders are opened through the third mount, are compared with the folders
//! that were asked for, and the rename goes from the one open folder to the other.

use std::{
    ffi::{CString, OsStr},
    fs::{self, File, OpenOptions},
    io::{self, BufRead, BufReader},
    os::{
        fd::AsRawFd,
        unix::{
            ffi::OsStrExt,
            fs::{MetadataExt, OpenOptionsExt},
        },
    },
    path::{Path, PathBuf},
};

use log::debug;

use super::unescape_mount_field;

/// A line of `/proc/self/mountinfo`, see `proc_pid_mountinfo(5)`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Mount {
    id: u64,
    /// `major:minor` of the filesystem. On btrfs all subvolumes have the same here.
    filesystem: Vec<u8>,
    /// The folder of the filesystem that is seen at the mount point.
    root: PathBuf,
    mount_point: PathBuf,
    read_only: bool,
}

/// The mounts of this process.
pub struct Mounts(Vec<Mount>);

impl Mounts {
    /// None where the system does not tell, or tells nothing that can be used.
    pub fn read() -> Self {
        let mounts = File::open("/proc/self/mountinfo").and_then(|file| parse(BufReader::new(file)));
        Self(mounts.unwrap_or_else(|error| {
            debug!("Cannot read /proc/self/mountinfo: {error}");
            Vec::new()
        }))
    }

    /// Whether something is mounted at `path` or below it.
    pub fn any_within(&self, path: &Path) -> bool {
        self.0.iter().any(|mount| mount.mount_point.starts_with(path))
    }

    /// Whether `place` lies below `folder` on their filesystem. By their paths it need not look
    /// like that, if a mount shows only a part of the folder elsewhere. The paths have to be canonical.
    pub fn is_seen_below(&self, place: &Path, folder: &Path) -> bool {
        let within = |path: &Path| self.within_filesystem(path, Folder::open(path).ok()?.mount);
        match (within(place), within(folder)) {
            (Some((filesystem, place)), Some((other_filesystem, folder))) => {
                filesystem == other_filesystem && place != folder && place.starts_with(folder)
            }
            _ => false,
        }
    }

    /// Opens both folders through one mount, if there is one that shows them both.
    /// The paths have to be canonical.
    pub fn open_through_one(&self, from: &Path, to: &Path) -> Option<OneMount> {
        let (wanted_from, wanted_to) = (Folder::open(from).ok()?, Folder::open(to).ok()?);
        // Subvolumes of btrfs have device numbers of their own, and no rename goes from one to another.
        if wanted_from.device != wanted_to.device {
            return None;
        }
        let (filesystem, from) = self.within_filesystem(from, wanted_from.mount)?;
        let (other_filesystem, to) = self.within_filesystem(to, wanted_to.mount)?;
        if filesystem != other_filesystem {
            return None;
        }
        // What was mounted read-only stays as it is, though another mount would let us write there.
        if [wanted_from.mount, wanted_to.mount].iter().any(|&id| self.is_read_only(id)) {
            return None;
        }
        self.0.iter().filter(|mount| mount.filesystem == filesystem && !mount.read_only).find_map(|mount| {
            let from = Folder::open(&mount.mount_point.join(from.strip_prefix(&mount.root).ok()?)).ok()?;
            let to = Folder::open(&mount.mount_point.join(to.strip_prefix(&mount.root).ok()?)).ok()?;
            // Another mount may lie over this one and show something else at the same path.
            let as_wanted =
                from.is(&wanted_from) && to.is(&wanted_to) && from.mount == mount.id && to.mount == mount.id;
            as_wanted.then(|| {
                debug!("The mount at {:?} shows both folders.", mount.mount_point);
                OneMount { from: from.file, to: to.file }
            })
        })
    }

    fn is_read_only(&self, id: u64) -> bool {
        self.0.iter().any(|mount| mount.id == id && mount.read_only)
    }

    /// The filesystem that `path` is on, and its path from the root of that.
    fn within_filesystem(&self, path: &Path, mount: u64) -> Option<(&[u8], PathBuf)> {
        let mount = self.0.iter().find(|candidate| candidate.id == mount)?;
        Some((&mount.filesystem, mount.root.join(path.strip_prefix(&mount.mount_point).ok()?)))
    }
}

/// Two open folders between which a rename works.
pub struct OneMount {
    from: File,
    to: File,
}

impl OneMount {
    /// Moves an entry of the first folder to an entry of the second, and replaces what is there
    /// as `std::fs::rename` does.
    pub fn rename(&self, from: &OsStr, to: &OsStr) -> io::Result<()> {
        let (from, to) = (CString::new(from.as_bytes())?, CString::new(to.as_bytes())?);
        // SAFETY: Both folders are open and both names end with a zero byte.
        let result = unsafe { libc::renameat(self.from.as_raw_fd(), from.as_ptr(), self.to.as_raw_fd(), to.as_ptr()) };
        if result == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
}

/// An open folder and what tells it from every other.
struct Folder {
    file: File,
    device: u64,
    inode: u64,
    mount: u64,
}

impl Folder {
    fn open(path: &Path) -> io::Result<Self> {
        // O_PATH asks for no right to list the folder; going through it is enough.
        let file = OpenOptions::new().read(true).custom_flags(libc::O_PATH | libc::O_DIRECTORY).open(path)?;
        let metadata = file.metadata()?;
        let info = fs::read_to_string(format!("/proc/self/fdinfo/{}", file.as_raw_fd()))?;
        let mount = info.lines().find_map(|line| line.strip_prefix("mnt_id:")?.trim().parse().ok());
        let mount = mount.ok_or_else(|| io::Error::from(io::ErrorKind::Unsupported))?;
        Ok(Self { file, device: metadata.dev(), inode: metadata.ino(), mount })
    }

    fn is(&self, other: &Self) -> bool {
        (self.device, self.inode) == (other.device, other.inode)
    }
}

/// Lines that are not understood are left out.
fn parse(reader: impl BufRead) -> io::Result<Vec<Mount>> {
    let mut mounts = Vec::new();
    for line in reader.split(b'\n') {
        let line = line?;
        let mut fields = line.split(|&byte| byte == b' ');
        let mut mount = || {
            let id = std::str::from_utf8(fields.next()?).ok()?.parse().ok()?;
            let _parent = fields.next()?;
            let filesystem = fields.next()?.to_owned();
            let root = unescape_mount_field(fields.next()?);
            let mount_point = unescape_mount_field(fields.next()?);
            let read_only = fields.next()?.split(|&byte| byte == b',').any(|option| option == b"ro");
            // The root of a mount from another namespace can be something else, `net:[4026532008]` for one.
            (root.is_absolute() && mount_point.is_absolute()).then_some(Mount {
                id,
                filesystem,
                root,
                mount_point,
                read_only,
            })
        };
        mounts.extend(mount());
    }
    Ok(mounts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{ffi::OsString, os::unix::ffi::OsStringExt};

    #[test]
    fn mountinfo_is_read_with_its_roots_escapes_and_options() {
        let table = b"36 35 98:0 /mnt1 /mnt2 rw,noatime master:1 - ext3 /dev/root rw,errors=continue\n\
                      40 36 0:42 /@home/has\\040space /home/\xff\\134040 ro,relatime shared:2 master:7 - btrfs /dev/sda rw\n\
                      41 36 0:4 net:[4026532008] /run/netns/a rw shared:3 - nsfs nsfs rw\n\
                      no number\n\
                      \n\
                      42 36 8:1 / / rw - ext4 /dev/sda1 ro";
        let mounts = parse(&table[..]).unwrap();
        let expected = [
            (36, "98:0", b"/mnt1".to_vec(), b"/mnt2".to_vec(), false),
            (40, "0:42", b"/@home/has space".to_vec(), b"/home/\xff\\040".to_vec(), true),
            // Only the options of the mount count, not those of the filesystem behind it.
            (42, "8:1", b"/".to_vec(), b"/".to_vec(), false),
        ]
        .map(|(id, filesystem, root, mount_point, read_only)| Mount {
            id,
            filesystem: filesystem.into(),
            root: OsString::from_vec(root).into(),
            mount_point: OsString::from_vec(mount_point).into(),
            read_only,
        });
        assert_eq!(mounts, expected);
    }

    /// Two folders of one mount are the simplest case: that mount shows them both.
    #[test]
    fn an_entry_moves_between_two_folders_of_one_mount() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let (from, to) = (root.join("from"), root.join("to"));
        fs::create_dir(&from).unwrap();
        fs::create_dir(&to).unwrap();
        fs::write(from.join("a"), "payload").unwrap();

        let mounts = Mounts::read();
        let one = mounts.open_through_one(&from, &to).expect("the mount of the temporary folder shows both");
        one.rename("a".as_ref(), "b".as_ref()).unwrap();
        assert!(!from.join("a").exists());
        assert_eq!(fs::read(to.join("b")).unwrap(), b"payload");

        let error = one.rename("a".as_ref(), "c".as_ref()).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
    }

    /// The table can be older than the mounts: what it says must not lead to another folder.
    #[test]
    fn a_table_that_leads_elsewhere_is_not_followed() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        for folder in ["real/from", "real/to", "other/from", "other/to"] {
            fs::create_dir_all(root.join(folder)).unwrap();
        }
        let (from, to) = (root.join("real/from"), root.join("real/to"));
        let id = Folder::open(&from).unwrap().mount;
        let mount = |id, mount_point: PathBuf| Mount {
            id,
            filesystem: b"1:1".to_vec(),
            root: "/".into(),
            mount_point,
            read_only: false,
        };
        // One mount shows other folders of the same names, one is not that of the folders.
        let mounts = Mounts(vec![mount(id, root.join("other")), mount(id + 1, root.join("real"))]);
        assert!(mounts.open_through_one(&from, &to).is_none());

        let read_only = Mount { read_only: true, ..mount(id, root.join("real")) };
        assert!(Mounts(vec![read_only]).open_through_one(&from, &to).is_none());

        assert!(Mounts(vec![mount(id, root.join("real"))]).open_through_one(&from, &to).is_some());
        assert!(Mounts(Vec::new()).open_through_one(&from, &to).is_none());
    }
}
