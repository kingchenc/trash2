//! Trashes the paths given, and has Windows ask for administrator rights where a file needs them:
//!
//!   cargo run --example elevation --features elevation -- C:\Users\Public\of-an-administrator.txt

#[cfg(not(windows))]
fn main() {
    println!("This example is only available on Windows");
}

#[cfg(windows)]
fn main() {
    // Before anything else: in the second start, with the rights, nothing after it runs.
    let elevation = trash2::Elevation::at_start();

    let trash = trash2::TrashContext::new().ask_for_elevation(elevation);
    let paths: Vec<_> = std::env::args_os().skip(1).collect();
    for (path, answer) in paths.iter().zip(trash.delete_all_with_info(&paths).unwrap()) {
        println!("{path:?}: {answer:?}");
    }
}
