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
use std::path::{Path, PathBuf};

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

    pub fn year_number(&self) -> Option<i32> {
        self.year_path
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(|s| s.parse::<i32>().ok())
    }

    pub fn load_months(&mut self) -> io::Result<()> {
        for slot in &mut self.months {
            if slot.is_none() {
                *slot = Some(Month::new());
            }
        }

        let mut loaded = 0usize;
        for entry in fs::read_dir(&self.year_path)? {
            let entry = entry?;
            let path = entry.path();

            if path.extension().and_then(|ext| ext.to_str()) != Some("xml") {
                continue;
            }

            if let Some(file_name) = path.file_name().and_then(|n| n.to_str())
                && let Ok(date) = NaiveDate::parse_from_str(file_name, "zeit-%Y-%m-%d.xml")
            {
                let month_idx = (date.month() - 1) as usize;
                let day_idx = (date.day() - 1) as usize;
                if let Some(month_data) = self.months[month_idx].as_mut()
                    && day_idx < 31
                {
                    month_data.days[day_idx] = Some(path);
                    loaded += 1;
                }
            }
        }

        tracing::debug!(
            year_dir = %self.year_path.display(),
            files = loaded,
            "loaded archive year"
        );
        Ok(())
    }

    /// Iterate over all loaded `(date, path)` entries in chronological order.
    pub fn iter_days(&self) -> Vec<(NaiveDate, PathBuf)> {
        let Some(year_num) = self.year_number() else {
            return Vec::new();
        };

        let mut days = Vec::new();
        for (month_idx, month_opt) in self.months.iter().enumerate() {
            let Some(month) = month_opt else {
                continue;
            };
            let month_num = (month_idx + 1) as u32;
            for (day_idx, path_opt) in month.days.iter().enumerate() {
                let Some(path) = path_opt else {
                    continue;
                };
                let day_num = (day_idx + 1) as u32;
                if let Some(date) = NaiveDate::from_ymd_opt(year_num, month_num, day_num) {
                    days.push((date, path.clone()));
                }
            }
        }
        days
    }

    /// Lazy load and parse a specific day's XML file (month: 1..=12, day: 1..=31).
    #[allow(dead_code)]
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

    /// Return the path for a loaded day, if present.
    #[allow(dead_code)]
    pub fn day_path(&self, month_num: u32, day_num: u32) -> Option<&Path> {
        if !(1..=12).contains(&month_num) || !(1..=31).contains(&day_num) {
            return None;
        }
        self.months[(month_num - 1) as usize].as_ref()?.days[(day_num - 1) as usize].as_deref()
    }

    /// Lazy load a specific month (1-indexed: 1 = Jan, 12 = Dec)
    #[allow(dead_code)]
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
