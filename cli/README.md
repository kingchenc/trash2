# trash2 on the command line

`trash2` puts files and folders into the recycle bin instead of deleting them, on Windows, Linux, BSD and macOS.

```bash
cargo install trash2-cli
```

With Homebrew, on macOS and Linux:

```bash
brew tap kingchenc/trash2 \
  https://github.com/kingchenc/trash2
brew install kingchenc/trash2/trash2
```

Or take it finished from [the newest release](https://github.com/kingchenc/trash2/releases/latest): one file, for Windows, Linux and macOS.

## Using it

```bash
trash2 draft.txt old-photos
```

| | |
|---|---|
| `trash2 <path>...` | put them into the bin |
| `trash2 --list [<word>...]` | what is in the bin, the newest first |
| `trash2 --restore <path>...` | bring back what was last put there from that path |
| `trash2 --purge <path>...` | delete that for good; asks before each, unless you add `--yes` |

- **Coming from `rm`?** `-r` and `-f` are taken. A folder goes whole without `-r`. With `-f`, what is not there is no error, and that is all it does: nothing is deleted for good instead. Any other option of `rm` is refused, and then nothing is done.
- **What fails is named**, the rest goes on. The exit code is 0 if all went well, 1 if something did not, and 2 if the command was not understood.
- **One bin for all drives**, on Linux and BSD: `--home-trash`. What lies on another drive is copied into the home folder then, which takes its time and room there. Without it, each drive has its own bin.
- **Files of an administrator**, on Windows: with `--elevate` Windows asks whether `trash2` may have the rights, once and only if a file needs them. Then the program starts a second time, moves those files into the bin, and ends. Without it such a file is an error.
- **For scripts** there is `--json`. What is in the bin comes with `path` and `deleted`, the seconds since 1970. Everything else comes with `path`, `done` and, where it failed, `error`. A path that is no text has its bytes in `raw`.
- **Names are safe to look at**: control characters in them are written out and never reach your terminal.
- Nothing here empties the whole bin with one command.

## On macOS

`--list`, `--restore` and `--purge` are not there: Apple has no function that tells a program what is in the bin. Finder shows it, and you can drag things out of it there. Files go into the bin without the help of Finder, so there is no question for a permission, and it works over SSH. But on some versions of macOS *Put Back* is missing for them then.

## The library

The program is made with [trash2](https://crates.io/crates/trash2), for programs of your own in Rust. MIT, see [LICENSE.txt](https://github.com/kingchenc/trash2/blob/main/LICENSE.txt).
