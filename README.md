<p align="center">
  <img src="https://raw.githubusercontent.com/kingchenc/trash2/main/assets/banner.png" alt="trash2: the maintained successor of trash. A Rust library for the recycle bin." width="100%">
</p>

<h1 align="center">trash2</h1>

<h2 align="center">The maintained successor of <a href="https://crates.io/crates/trash"><code>trash</code></a></h2>

<p align="center">
  <a href="https://crates.io/crates/trash2"><img src="https://img.shields.io/crates/v/trash2?logo=rust&color=ff5cab" alt="Version on crates.io"></a>
  <a href="https://crates.io/crates/trash2"><img src="https://img.shields.io/crates/d/trash2?color=a06bff" alt="Downloads"></a>
  <a href="https://docs.rs/trash2"><img src="https://img.shields.io/docsrs/trash2" alt="Documentation on docs.rs"></a>
  <a href="https://github.com/kingchenc/trash2/actions/workflows/ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/kingchenc/trash2/ci.yml?branch=main&label=CI" alt="CI"></a>
  <a href="https://github.com/kingchenc/trash2/blob/main/LICENSE.txt"><img src="https://img.shields.io/crates/l/trash2?color=2fb8c5" alt="MIT license"></a>
  <a href="https://github.com/kingchenc/trash2/blob/main/Cargo.toml"><img src="https://img.shields.io/crates/msrv/trash2?label=Rust&color=5b95ff" alt="Lowest Rust"></a>
</p>

A Rust library that moves files and folders to the recycle bin on Windows, Linux and macOS. On Windows and Linux it also lists what lies there, restores it and deletes it for good. On macOS it does the last two with what it moved there itself.

What cannot go into the trash is refused with an error. It is not deleted instead.

## Quick start

```console
cargo add trash2
```

```rust,no_run
fn main() -> Result<(), trash2::Error> {
    trash2::delete("old-report.txt")?;
    trash2::delete_all(["draft.txt", "a-whole-folder"])
}
```

And back again:

```rust,no_run
use trash2::os_limited::restore_all;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let file = std::env::current_dir()?.join("still-needed.txt");
    std::fs::write(&file, "important")?;

    let item = trash2::delete_with_info(&file)?;
    restore_all(item)?;

    assert_eq!(std::fs::read_to_string(&file)?, "important");
    std::fs::remove_file(&file)?;
    Ok(())
}
```

`delete_with_info` answers the very item that the system made of the file. On Windows and Linux, `os_limited::list` gives all that lie in the trash.

## Changing over from `trash`

`trash` is no longer maintained. trash2 goes on from its last version, 5.4.2, with the same names and signatures.

**One line in `Cargo.toml`**, and nothing in your code:

```toml
[dependencies]
trash = { package = "trash2", version = "5.5" }
```

**Or with the new name**: take `trash2 = "5.5"` and write `trash2::` where `trash::` stood.

Features of `trash` that you have switched on or off stay as they are.

## What it does where

| | Windows | Linux, BSD | macOS |
|---|:---:|:---:|:---:|
| Move to the trash | ✅ | ✅ | ✅ |
| List what is in it | ✅ | ✅ | ❌ |
| Restore | ✅ | ✅ | ✅ ¹ |
| Delete for good | ✅ | ✅ | ✅ ¹ |

¹ What `delete_with_info` moved there. Anything else in the trash of macOS cannot be restored by a program.

- **Windows**: the recycle bin, through the Shell.
- **Linux, BSD**: the [FreeDesktop trash](https://specifications.freedesktop.org/trash-spec/trashspec-1.0.html) that GNOME, KDE and Xfce use too. In a Flatpak, take the feature `portal`: it can only move things to the trash.
- **macOS**: through Finder, or through `NSFileManager`, which is faster and needs no permission. Apple gives programs no way to ask what is in the trash and where it was, so there is no list. An item of `delete_with_info` is restored within its volume.

## Protected paths

You say what must never go into the trash, by its path or by a check of your own. A folder that holds it is refused too, before anything is moved. Nothing is protected by default.

```rust,no_run
use trash2::TrashContext;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let trash = TrashContext::new()
        .protect_paths(["accounts/2026"])?
        .protect_by(|path| path.extension().is_some_and(|extension| extension == "key"));
    trash.delete("accounts")?; // Err(GuardedError::Protected { .. })
    Ok(())
}
```

## Features

| Feature | On by default | What it is for |
|---|:---:|---|
| `freedesktop` | ✅ | Linux, BSD: the FreeDesktop trash |
| `jiff` | ✅ | Linux, BSD: the time of deletion |
| `portal` | | Linux, FreeBSD: the desktop portal, for Flatpaks. Without the default features |
| `coinit_apartmentthreaded` | ✅ | Windows: how COM is started |
| `coinit_multithreaded`, `coinit_disable_ole1dde`, `coinit_speed_over_memory` | | Windows: the other ways to start COM |
| `chrono` | | The old name of `jiff` |

## Better than `trash` 5.4.2

- Linux: files in bind-mounted folders go into the home trash when that is on the same filesystem, and come back from there. Before, each such folder got a `.Trash-1000` of its own.
- Linux: a restore that fails leaves no empty file where the real one should be.
- `delete_with_info` says as what a file lies in the trash, and on macOS too it can be restored from there.
- Windows: a restore never replaces a file.
- Linux: what came into the trash from another filesystem can be restored.

Everything else is in the [changelog](https://github.com/kingchenc/trash2/blob/main/CHANGELOG.md).

## Something wrong?

[Open an issue](https://github.com/kingchenc/trash2/issues/new) and say which system it is, and on Linux which filesystem. If someone could do harm with it, please [report it privately](https://github.com/kingchenc/trash2/security/advisories/new).

## Thanks

trash2 goes on from `trash` 5.4.2 by Artúr Barnabás Kovács, Sebastian Thiel and its contributors. MIT, see [LICENSE.txt](https://github.com/kingchenc/trash2/blob/main/LICENSE.txt).
