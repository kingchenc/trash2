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
