<h1 align="center">
  <img src="https://raw.githubusercontent.com/kingchenc/trash2/main/assets/banner.png" alt="trash2: the maintained successor of trash. Into the recycle bin, and back again." width="100%">
</h1>

<p align="center">
  <a href="https://crates.io/crates/trash2"><img src="https://img.shields.io/crates/v/trash2?logo=rust&color=ff5cab" alt="Version on crates.io"></a>
  <a href="https://crates.io/crates/trash2"><img src="https://img.shields.io/crates/d/trash2?color=a06bff" alt="Downloads"></a>
  <a href="https://docs.rs/trash2"><img src="https://img.shields.io/docsrs/trash2" alt="Documentation on docs.rs"></a>
  <a href="https://github.com/kingchenc/trash2/actions/workflows/ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/kingchenc/trash2/ci.yml?branch=main&label=tests" alt="Tests"></a>
  <a href="https://github.com/kingchenc/trash2/blob/main/Cargo.toml"><img src="https://img.shields.io/crates/msrv/trash2?label=Rust&color=5b95ff" alt="Lowest Rust"></a>
  <a href="https://github.com/kingchenc/trash2/blob/main/LICENSE.txt"><img src="https://img.shields.io/github/license/kingchenc/trash2?color=2fb8c5" alt="MIT license"></a>
</p>

<p align="center">
  <b>trash2 moves files and folders to the recycle bin, and brings them back.</b><br>
  One Rust library for Windows, macOS, Linux and BSD. The maintained successor of <a href="https://crates.io/crates/trash"><code>trash</code></a>.
</p>

<p align="center">
  <a href="#install">Install</a> · <a href="#what-it-does">What it does</a> · <a href="#using-it">Using it</a> · <a href="#why-not-just-trash">Why not just trash?</a> · <a href="#on-each-system">On each system</a> · <a href="#how-it-works">How it works</a> · <a href="https://docs.rs/trash2">Docs</a>
</p>

---

## Install

**🆕 New project:**

```bash
cargo add trash2
```

**🔁 You use `trash` today:** your code stays as it is.

```bash
cargo remove trash
cargo add trash2 --rename trash
```

By hand it is one line in `Cargo.toml`: `trash = { package = "trash2", version = "5.7" }`

**⌨️ On the command line**, a program of its own: `trash2 old.txt`

```bash
cargo install trash2-cli
```

With Homebrew, on macOS and Linux:

```bash
brew tap kingchenc/trash2 \
  https://github.com/kingchenc/trash2
brew install kingchenc/trash2/trash2
```

Or finished for Windows, Linux and macOS, at [the newest release](https://github.com/kingchenc/trash2/releases/latest). [What it can do](https://github.com/kingchenc/trash2/tree/main/cli#readme)

### Try it

```rust,no_run
use trash2::delete;

delete("old-report.txt").unwrap();
```

The file now lies in the recycle bin, where the user finds it too.

<details>
<summary><b>What is needed</b></summary>

- Rust 1.87 or newer. No system packages.
- On macOS, Finder may ask the user once whether your program may control it. [There is a way without](#on-each-system).
- In a Flatpak, take the desktop portal: `cargo add trash2 --no-default-features --features portal`
- `cargo remove` forgets the features you had chosen for `trash`. Name them again, they are called the same.

</details>

## What it does

| | |
|---|---|
| 🗑️ **Delete, but safely** | Files, folders or hundreds at once go into the system's own bin. What cannot go there gives an error. On Windows and Linux it is **never deleted for good instead**. |
| ↩️ **Undo in one line** | `delete_with_info` hands you the very item in the bin. Give it to `restore_all` and the file is back. |
| 👀 **Look inside** | Name, old place and time of deletion of everything in the bin, and how large each file is. |
| 🛡️ **Protect what matters** | Name paths that must never go, or bring a check of your own. Links, `..` and short names do not get around it. |
| 🧯 **Restore overwrites nothing** | Is there a new file at the old place? Then the old one stays in the bin, and you are told. |
| 💾 **Across drives, whole or not at all** | A copy only counts once it is complete and written to the disk. No half files. |
| 🔥 **Delete for good** | Single items or all of them, only when you say so. |
| 🧪 **Tested for real** | Real files in real bins on Windows, Linux and macOS, at every change. |

## Using it

**Throw away**, one or many:

```rust,no_run
use trash2::{delete, delete_all};

delete("draft.txt").unwrap();
delete_all(["a.log", "old-photos"])
    .unwrap();
```

**Undo it:**

```rust,no_run
use trash2::delete_with_info;
use trash2::os_limited::restore_all;

fn main() -> Result<(), trash2::Error> {
    // Into the bin:
    let file = "thesis.txt";
    let item = delete_with_info(file)?;

    // Oops. Back to where it was:
    restore_all(item)
}
```

**See what is in the bin**, the newest first:

```rust,no_run
use trash2::os_limited::list;

let mut items = list().unwrap();
items.sort_by_key(|i| -i.time_deleted);
for item in items {
    let path = item.original_path();
    println!("{}", path.display());
}
```

**Protect your folders:**

```rust,no_run
use trash2::TrashContext;

let trash = TrashContext::new()
    .protect_paths(["taxes/2026"])
    .unwrap()
    .protect_by(|path| {
        path.ends_with(".git")
    });

// Refused, and nothing is moved:
let error = trash.delete("taxes");
println!("{}", error.unwrap_err());
```

Nothing is protected until you say so: there is no hidden list.

<details>
<summary><b>All functions</b></summary>

| Function | What it does |
|---|---|
| `delete`, `delete_all` | into the bin |
| `delete_with_info`, `delete_all_with_info` | into the bin, and answer what became of each |
| `TrashContext::protect_paths`, `protect_by` | make a `GuardedContext` that refuses what is protected |
| `TrashContext::ask_for_elevation` | Windows: asks for administrator rights where a file needs them |
| `TrashContext::home_trash_only` | Linux, BSD: one bin for all drives |
| `os_limited::list`, `is_empty` | what is in the bin |
| `os_limited::metadata` | the size of an item, or how many entries a folder has |
| `os_limited::restore_all`, `restore_all_by_ref` | back to the old place |
| `os_limited::purge_all` | delete for good |
| `os_limited::trash_folders` | Linux, BSD: where the bins are |
| `os_limited::deletion_filetime` | Windows: the time of deletion as a `FILETIME` |

`os_limited` is there on Windows, Linux and BSD, and on macOS without `list` and `is_empty`. [Everything with examples on docs.rs](https://docs.rs/trash2)

</details>

<details>
<summary><b>When something goes wrong</b></summary>

- `RestoreCollision`: something else lies at the old place. `path` says where, and `remaining_items` holds those of your items that are not back yet, so you can go on with them.
- `RestoreTwins`: two of the items come from the same place. None was restored.
- `TargetedRoot`: somebody tried to delete `/` or `C:\`. Nothing was moved.
- `Os`, `FileSystem` or `CanonicalizePath`: it is not there, or you may not touch it. Which one it is depends on the system.
- `GuardedError::Protected`: you protected it. Nothing was moved.

</details>

## Why not just `trash`?

[`trash`](https://crates.io/crates/trash) was given up in December 2026: no more fixes, not even for security. trash2 goes on from its last version. **Every name and every function is still there.**

| | `trash` 5.4.2 | `trash2` |
|---|:---:|:---:|
| Maintained | ❌ | ✅ |
| Gives you the trashed item back | ❌ | ✅ |
| Protected paths | ❌ | ✅ |
| Windows: a restore never overwrites a file | ❌ | ✅ |
| Linux: files from bind mounts go into the home trash | ❌ | ✅ |
| Linux: restores what came from another drive | ❌ | ✅ |
| Linux: moves links to another drive | ❌ | ✅ |

Every single change stands in the [changelog](https://github.com/kingchenc/trash2/blob/main/CHANGELOG.md).

## On each system

| | Windows | Linux, BSD | macOS |
|---|:---:|:---:|:---:|
| Move to the bin | ✅ | ✅ | ✅ |
| Get the item back from it | ✅ | ✅ | ✅ |
| Protected paths | ✅ | ✅ | ✅ |
| Restore, delete for good | ✅ | ✅ | ✅ |
| List what is in it | ✅ | ✅ | ❌ |

Apple gives programs no official way to look into the bin. So on macOS only what `delete_with_info` gave you can be restored and deleted for good, and only from drives with APFS or HFS+.

<details>
<summary><b>🪟 Windows</b></summary>

- The recycle bin, through the Windows Shell.
- How COM is started can be chosen by the features `coinit_…`, if your program needs it another way.

</details>

<details>
<summary><b>🐧 Linux and BSD</b></summary>

- The [FreeDesktop trash](https://specifications.freedesktop.org/trash/1.0/), the one that GNOME, KDE and Xfce show.
- Files in bind-mounted folders, as on NixOS with impermanence, go into the home trash and come back from there.
- Another drive has its own bin. With `TrashContext::home_trash_only` all goes into the one in your home folder: from there it is copied.
- For Flatpaks there is the feature `portal`. It can only move things to the bin.

</details>

<details>
<summary><b>🍎 macOS</b></summary>

- **Finder** is the default: with its sound and with *Put Back* in its menu. macOS may ask the user for permission once.
- Where a drive has no bin, as some network drives, Finder may ask the user whether to delete at once. With a yes the file is gone.
- **NSFileManager** is faster and needs no permission. In some versions of macOS *Put Back* is missing then. Choose it with `TrashContextExtMacos::set_delete_method`.

</details>

<details>
<summary><b>Cargo features</b></summary>

| Feature | On by default | What it is for |
|---|:---:|---|
| `freedesktop` | ✅ | Linux, BSD: the FreeDesktop trash |
| `jiff` | ✅ | Linux, BSD: the time of deletion |
| `portal` | | Linux, FreeBSD: the desktop portal, for Flatpaks. Without the default features |
| `coinit_apartmentthreaded` | ✅ | Windows: how COM is started |
| `coinit_multithreaded`, `coinit_disable_ole1dde`, `coinit_speed_over_memory` | | Windows: the other ways to start COM |
| `elevation` | | Windows: lets your program ask for administrator rights, see `Elevation` |
| `chrono` | | The old name of `jiff` |

</details>

## How it works

- **On the same drive** a file is renamed into the bin. That happens at once, however large it is, and either whole or not at all.
- **To another drive** on Linux it is copied beside its new place, written to the disk, and only then takes that place. The original goes last. If anything fails before, it stays untouched.
- **The item you get back** is the one the system itself names, never a guess by name or time. So two files deleted from the same place are not mixed up.
- **Protected paths** are compared by the file itself, not by how its path is written.

## Build and test it yourself

```bash
cargo test
```

The tests work in folders of their own and take exactly their own files out of the bin again. Yours are never touched.

<details>
<summary><b>What runs at every change</b></summary>

- More than 70 tests on Windows and more than 100 on Linux, and those for macOS on a real Mac.
- Real mounts with ext4 and btrfs, bind mounts, read-only ones and different drives.
- In a Flatpak, through the desktop portal, a build for NetBSD, and the lowest Rust.
- The whole interface against `trash` 5.4.2, so that changing over stays one line.
- Known security holes and licenses of all dependencies.

</details>

Found a bug or have an idea? [Open an issue](https://github.com/kingchenc/trash2/issues). A security hole? [Report it privately](https://github.com/kingchenc/trash2/security/advisories/new).

## Thanks

To Artúr Barnabás Kovács, Sebastian Thiel and everyone who built `trash`, from whose version 5.4.2 trash2 goes on.

## License

[MIT](https://github.com/kingchenc/trash2/blob/main/LICENSE.txt)
