use std::path::{Path, PathBuf};

use chrono::{DateTime, Datelike, Local, NaiveDate, TimeZone, Utc};

use crate::config::AccountConfig;
use crate::xml::{self, EntryTarget};

#[derive(Debug, Clone)]
pub struct ActiveSession {
    pub account_index: usize,
    pub account: AccountConfig,
    pub started_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct FlushReport {
    pub account_name: String,
    pub total_seconds: i64,
    pub updated_days: Vec<(NaiveDate, PathBuf)>,
}

/// Timestamp-based time tracker.
///
/// Elapsed time is always derived from `(now - started_at)`. Nothing is written
/// to disk until switching to another account or explicitly stopping / exiting.
#[derive(Debug)]
pub struct Tracker {
    sctime_dir: PathBuf,
    active: Option<ActiveSession>,
}

impl Tracker {
    pub fn new(sctime_dir: PathBuf) -> Self {
        Self {
            sctime_dir,
            active: None,
        }
    }

    pub fn active(&self) -> Option<&ActiveSession> {
        self.active.as_ref()
    }

    pub fn set_active_comment(&mut self, comment: Option<String>) {
        if let Some(session) = self.active.as_mut() {
            session.account.kommentar = comment;
        }
    }

    pub fn elapsed_seconds(&self, now: DateTime<Utc>) -> i64 {
        self.active
            .as_ref()
            .map(|s| (now - s.started_at).num_seconds().max(0))
            .unwrap_or(0)
    }

    /// Start tracking `account`, or switch away from the currently active one
    /// (flushing its elapsed seconds to XML first). If the same account is
    /// already active, stops and flushes it instead.
    pub fn toggle_or_switch(
        &mut self,
        account_index: usize,
        account: AccountConfig,
        now: DateTime<Utc>,
    ) -> anyhow::Result<Option<FlushReport>> {
        if let Some(current) = &self.active {
            if current.account_index == account_index {
                return self.stop(now);
            }
            let report = self.stop(now)?;
            self.active = Some(ActiveSession {
                account_index,
                account,
                started_at: now,
            });
            return Ok(report);
        }

        self.active = Some(ActiveSession {
            account_index,
            account,
            started_at: now,
        });
        if let Some(active) = &self.active {
            tracing::info!(
                account = active.account.display_name(),
                account_index,
                "started tracking session"
            );
        }
        Ok(None)
    }

    /// Flush the active session's elapsed seconds up to `now` to XML while
    /// keeping the session running from `now`.
    pub fn save(&mut self, now: DateTime<Utc>) -> anyhow::Result<Option<FlushReport>> {
        let Some(session) = self.active.as_ref() else {
            return Ok(None);
        };
        let report = self.flush_session(session, now)?;
        if report.is_some()
            && let Some(active) = self.active.as_mut()
        {
            active.started_at = now;
        }
        Ok(report)
    }

    /// Stop the active session and flush its elapsed seconds (split by local date)
    /// to the corresponding `zeit-YYYY-MM-DD.xml` file(s).
    pub fn stop(&mut self, ended_at: DateTime<Utc>) -> anyhow::Result<Option<FlushReport>> {
        let Some(session) = self.active.take() else {
            return Ok(None);
        };
        self.flush_session(&session, ended_at)
    }

    fn flush_session(
        &self,
        session: &ActiveSession,
        ended_at: DateTime<Utc>,
    ) -> anyhow::Result<Option<FlushReport>> {
        let segments = split_by_local_day(session.started_at, ended_at);
        let total_seconds: i64 = segments.iter().map(|(_, secs)| *secs).sum();
        if total_seconds <= 0 {
            tracing::debug!(
                account = session.account.display_name(),
                "skipping zero-second session flush"
            );
            return Ok(None);
        }

        let target = EntryTarget {
            abteilung: &session.account.abteilung,
            konto: &session.account.konto,
            unterkonto: &session.account.unterkonto,
            nummer: None,
            kommentar: session.account.kommentar.as_deref(),
        };

        let mut updated_days = Vec::new();
        for (date, seconds) in segments {
            if seconds <= 0 {
                continue;
            }
            let path = resolve_day_xml_path(&self.sctime_dir, date);
            xml::add_entry_seconds(&path, &target, seconds, ended_at)?;
            updated_days.push((date, path));
        }

        tracing::info!(
            account = session.account.display_name(),
            total_seconds,
            days = updated_days.len(),
            "flushed tracking session"
        );
        Ok(Some(FlushReport {
            account_name: session.account.display_name().to_string(),
            total_seconds,
            updated_days,
        }))
    }
}

/// Prefer an existing root file (`~/.sctime/zeit-YYYY-MM-DD.xml`), then an
/// archived year file (`~/.sctime/YYYY/zeit-YYYY-MM-DD.xml`), and otherwise
/// create a new unchecked-in file in the root directory.
pub fn resolve_day_xml_path(sctime_dir: &Path, date: NaiveDate) -> PathBuf {
    let filename = format!("zeit-{}.xml", date.format("%Y-%m-%d"));
    let root_path = sctime_dir.join(&filename);
    if root_path.exists() {
        return root_path;
    }

    let archived_path = sctime_dir
        .join(format!("{:04}", date.year()))
        .join(&filename);
    if archived_path.exists() {
        return archived_path;
    }

    root_path
}

/// Split a UTC timestamp interval into `(local_date, seconds)` segments so
/// sessions crossing midnight credit each day's XML file accurately.
pub fn split_by_local_day(
    started_at: DateTime<Utc>,
    ended_at: DateTime<Utc>,
) -> Vec<(NaiveDate, i64)> {
    if ended_at <= started_at {
        return Vec::new();
    }

    let mut result = Vec::new();
    let mut cursor = started_at;
    let end_local_date = ended_at.with_timezone(&Local).date_naive();

    while cursor < ended_at {
        let local_date = cursor.with_timezone(&Local).date_naive();
        if local_date >= end_local_date {
            let secs = (ended_at - cursor).num_seconds();
            if secs > 0 {
                result.push((local_date, secs));
            }
            break;
        }

        let Some(next_day) = local_date.succ_opt() else {
            let secs = (ended_at - cursor).num_seconds();
            if secs > 0 {
                result.push((local_date, secs));
            }
            break;
        };

        let next_midnight_utc = next_day
            .and_hms_opt(0, 0, 0)
            .and_then(|naive| Local.from_local_datetime(&naive).earliest())
            .map(|dt| dt.with_timezone(&Utc));

        let Some(boundary) = next_midnight_utc else {
            let secs = (ended_at - cursor).num_seconds();
            if secs > 0 {
                result.push((local_date, secs));
            }
            break;
        };

        let segment_end = boundary.min(ended_at);
        let secs = (segment_end - cursor).num_seconds();
        if secs > 0 {
            result.push((local_date, secs));
        }
        if segment_end <= cursor {
            break;
        }
        cursor = segment_end;
    }

    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;

    fn sample_account(name: &str, unterkonto: &str) -> AccountConfig {
        AccountConfig {
            name: Some(name.to_string()),
            abteilung: "Planet Express".to_string(),
            konto: "robot-bending".to_string(),
            unterkonto: unterkonto.to_string(),
            kommentar: Some("tracking".to_string()),
            persoenlich: true,
        }
    }

    #[test]
    fn writes_only_on_switch_or_stop() {
        let dir = std::env::temp_dir().join("bender_tracker_test_switch");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let mut tracker = Tracker::new(dir.clone());
        let t0 = DateTime::parse_from_rfc3339("2026-12-21T09:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let t1 = t0 + Duration::seconds(1800);
        let t2 = t1 + Duration::seconds(900);

        let a1 = sample_account("A1", "Sub1");
        let a2 = sample_account("A2", "Sub2");

        // Starting does not write any file.
        let r = tracker.toggle_or_switch(0, a1, t0).unwrap();
        assert!(r.is_none());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);

        // Elapsed time is derived strictly from timestamps.
        assert_eq!(tracker.elapsed_seconds(t0 + Duration::seconds(125)), 125);

        // Switching flushes A1 (1800s) and starts A2.
        let report = tracker.toggle_or_switch(1, a2, t1).unwrap().unwrap();
        assert_eq!(report.account_name, "A1");
        assert_eq!(report.total_seconds, 1800);
        assert_eq!(report.updated_days.len(), 1);

        let path = &report.updated_days[0].1;
        let parsed = xml::parse_file(path).unwrap();
        assert_eq!(parsed.total_seconds(), 1800);

        // Stopping flushes A2 (900s).
        let report2 = tracker.stop(t2).unwrap().unwrap();
        assert_eq!(report2.account_name, "A2");
        assert_eq!(report2.total_seconds, 900);

        let parsed2 = xml::parse_file(path).unwrap();
        assert_eq!(parsed2.total_seconds(), 2700);
        assert_eq!(parsed2.active_entries().len(), 2);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn skips_zero_second_flush() {
        let dir = std::env::temp_dir().join("bender_tracker_test_zero");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let mut tracker = Tracker::new(dir.clone());
        let t0 = Utc::now();
        tracker
            .toggle_or_switch(0, sample_account("A1", "Sub1"), t0)
            .unwrap();
        let report = tracker.stop(t0).unwrap();
        assert!(report.is_none());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_flushes_and_keeps_tracking_without_double_counting() {
        let dir = std::env::temp_dir().join("bender_tracker_test_save");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let mut tracker = Tracker::new(dir.clone());
        let t0 = DateTime::parse_from_rfc3339("2026-12-22T09:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let t1 = t0 + Duration::seconds(600);
        let t2 = t1 + Duration::seconds(300);

        tracker
            .toggle_or_switch(0, sample_account("A1", "Sub1"), t0)
            .unwrap();

        let saved = tracker.save(t1).unwrap().unwrap();
        assert_eq!(saved.total_seconds, 600);
        assert!(tracker.active().is_some());
        assert_eq!(tracker.active().unwrap().started_at, t1);
        assert_eq!(tracker.elapsed_seconds(t1), 0);

        let path = &saved.updated_days[0].1;
        assert_eq!(xml::parse_file(path).unwrap().total_seconds(), 600);

        let stopped = tracker.stop(t2).unwrap().unwrap();
        assert_eq!(stopped.total_seconds, 300);
        assert!(tracker.active().is_none());
        assert_eq!(xml::parse_file(path).unwrap().total_seconds(), 900);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
