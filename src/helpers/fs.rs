use std::fs;
use std::io;
use std::path::PathBuf;

pub fn get_dir_entries(dir_path: &PathBuf) -> io::Result<Vec<PathBuf>> {
    let entries = fs::read_dir(dir_path)?
        .filter_map(|res| res.ok())
        .map(|entry| entry.path())
        .collect();

    Ok(entries)
}
