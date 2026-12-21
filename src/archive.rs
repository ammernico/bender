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

use chrono::{Datelike, NaiveDate};
use std::fs;
use std::io;
use std::path::PathBuf;

use crate::xml::{self, SctimeFile};

#[derive(Debug)]
pub struct Month {
    pub days: [Option<PathBuf>; 31],
}

impl Month {
    pub const NONE: Option<Self> = None;

    pub fn new() -> Self {
        Self {
            days: [const { None }; 31],
        }
    }
}

#[derive(Debug)]
pub struct Year {
    pub year_path: PathBuf,
    pub months: [Option<Month>; 12],
}

impl Year {
    pub fn new(year_path: PathBuf) -> Self {
        Self {
            year_path,
            months: [Month::NONE; 12],
        }
    }

    pub fn load_months(&mut self) -> io::Result<()> {
        for m in 1..=12 {
            self.load_month(m)?;
        }
        Ok(())
    }

    /// Lazy load and parse a specific day's XML file (month: 1..=12, day: 1..=31).
    pub fn parse_day(&self, month_num: u32, day_num: u32) -> anyhow::Result<Option<SctimeFile>> {
        if !(1..=12).contains(&month_num) || !(1..=31).contains(&day_num) {
            anyhow::bail!("Date out of range: month={month_num}, day={day_num}");
        }

        let Some(month) = &self.months[(month_num - 1) as usize] else {
            return Ok(None);
        };
        let Some(path) = &month.days[(day_num - 1) as usize] else {
            return Ok(None);
        };

        xml::parse_file(path).map(Some)
    }

    /// Lazy load a specific month (1-indexed: 1 = Jan, 12 = Dec)
    pub fn load_month(&mut self, month_num: u32) -> io::Result<()> {
        if !(1..=12).contains(&month_num) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Month must be between 1 and 12",
            ));
        }

        let month_idx = (month_num - 1) as usize;

        // Skip loading if already loaded
        if self.months[month_idx].is_some() {
            return Ok(());
        }

        let mut month_data = Month::new();

        for entry in fs::read_dir(&self.year_path)? {
            let entry = entry?;
            let path = entry.path();

            // 1. Filter out non-XML files immediately
            if path.extension().and_then(|ext| ext.to_str()) != Some("xml") {
                continue;
            }

            // 2. Extract and parse filename matching "zeit-YYYY-MM-DD.xml"
            if let Some(file_name) = path.file_name().and_then(|n| n.to_str())
                && let Ok(date) = NaiveDate::parse_from_str(file_name, "zeit-%Y-%m-%d.xml")
            {
                // 3. Match the month and insert into the target slot
                if date.month() == month_num {
                    let day_idx = (date.day() - 1) as usize;
                    if day_idx < 31 {
                        month_data.days[day_idx] = Some(path);
                    }
                }
            }
        }

        self.months[month_idx] = Some(month_data);
        Ok(())
    }
}
