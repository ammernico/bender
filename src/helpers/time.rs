use std::path::Path;

use chrono::NaiveDate;

pub fn is_year_dir(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };

    if name.len() != 4 || !name.chars().all(|c| c.is_ascii_digit()) {
        return false;
    }

    if let Ok(year) = name.parse::<i32>() {
        NaiveDate::from_ymd_opt(year, 1, 1).is_some()
    } else {
        false
    }
}
