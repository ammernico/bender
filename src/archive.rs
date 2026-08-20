/*
 * Lazy loading sorted struct for loading a year directory
 *
 * 365 -> entries in year directory
 * 12 -> sorted from entries
 * 31 -> sorted from months
 * 24 -> should not be loaded, just accessible
 * 60 -> "
 *
 * Only full minutes
 */

use std::path::PathBuf;

struct Year<'a> {
    year_path: &'a PathBuf,

    months: [Month<'a>; 12],
}

struct Month<'a> {
    days: [Option<&'a PathBuf>; 31],
}

impl Year<'_> {
    fn new(&self, year_path: &PathBuf) -> Year<'_> {
        Year {
            year_path,
            months: { todo!() },
        }
    }
}
