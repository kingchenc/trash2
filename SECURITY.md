# Security

## Reporting a hole

Please report it privately, not in an issue: on GitHub, under
[Security → Report a vulnerability](https://github.com/kingchenc/trash2/security/advisories/new).
Only the maintainer sees it there, and the talk about it stays in that report until
a mended version is out.

What helps: the version of the crate, the system and, on Linux, the filesystems and
mounts, what an attacker can do, and the steps that show it.

This crate moves people's files. Of special weight here is anything by which

- a file other than the one named is moved, deleted or overwritten, when it is put into
  the trash, restored or purged,
- a file is deleted for good that was meant for the trash,
- another user of the same system leads the crate astray, by symbolic links in shared trash
  folders (`.Trash` at the top of a mount) or by a `.trashinfo` file with a made-up path,
- on Windows, the second start of a program with administrator rights (feature `elevation`)
  does anything but move the very files into the recycle bin that the user was asked for.

## Versions

Only the newest release is mended. Fixes are not carried back to older ones, nor to the
crate `trash`, which is no longer maintained; updating is the way to get them.
