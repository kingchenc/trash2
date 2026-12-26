use trash2::delete_with_info;
use trash2::os_limited::restore_all;

fn main() -> Result<(), trash2::Error> {
    // Into the bin:
    let file = "thesis.txt";
    let item = delete_with_info(file)?;

    // Oops. Back to where it was:
    restore_all(item)
}
