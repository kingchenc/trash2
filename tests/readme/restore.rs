use trash2::os_limited::{list, restore_all};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let file = std::env::current_dir()?.join("still-needed.txt");
    std::fs::write(&file, "important")?;
    trash2::delete(&file)?;

    // Of all that was deleted from this place, the last.
    let from_here = list()?.into_iter().filter(|item| item.original_path() == file);
    restore_all(from_here.max_by_key(|item| item.time_deleted))?;

    assert_eq!(std::fs::read_to_string(&file)?, "important");
    std::fs::remove_file(&file)?;
    Ok(())
}
