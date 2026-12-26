//! The restore example of the README, run in a place of its own. The README is tested with the
//! documentation too, but only built there: an example cannot clean up after itself when it
//! fails without showing how, and this one is to be short.

#![cfg(any(
    target_os = "windows",
    target_os = "macos",
    all(unix, not(target_os = "ios"), not(target_os = "android"), feature = "freedesktop")
))]

#[allow(dead_code, clippy::new_without_default)]
mod place;

mod restore {
    include!("readme/restore.rs");

    /// The only test here: it changes the current folder of the whole program.
    #[test]
    fn the_restore_example_works_as_the_readme_shows_it() {
        let shown = include_str!("readme/restore.rs").replace("\r\n", "\n");
        let readme = include_str!("../README.md").replace("\r\n", "\n");
        assert!(
            readme.contains(&format!("```rust,no_run\n{shown}```\n")),
            "tests/readme/restore.rs is not what the README shows"
        );

        let place = super::place::Place::enter();
        std::fs::write("thesis.txt", "important").unwrap();
        main().unwrap();
        assert_eq!(std::fs::read_to_string("thesis.txt").unwrap(), "important");
        std::fs::remove_file("thesis.txt").unwrap();
        #[cfg(not(target_os = "macos"))]
        assert!(place.trashed().is_empty());
        assert_eq!(std::fs::read_dir(place.path()).unwrap().count(), 0);
    }
}
