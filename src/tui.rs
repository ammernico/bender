use std::collections::HashMap;
use std::io;
use std::path::PathBuf;
use std::time::Duration as StdDuration;

use chrono::{Datelike, Duration, IsoWeek, Local, NaiveDate, Utc, Weekday};
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Cell, Clear, Paragraph, Row, Table, TableState, Tabs, Wrap};
use ratatui::{DefaultTerminal, Frame};

use crate::config::Config;
use crate::tracker::{FlushReport, Tracker};
use crate::xml::{self, EntryTarget, SctimeFile};

const QUICK_NUDGE_SECONDS: i64 = 15 * 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewMode {
    Year,
    Month,
    Week,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Focus {
    Days,
    Entries,
    Accounts,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EditMode {
    Time,
    Comment,
}

struct EditPrompt {
    mode: EditMode,
    date: NaiveDate,
    path: PathBuf,
    abteilung: String,
    konto: String,
    unterkonto: String,
    nummer: u32,
    kommentar: Option<String>,
    input: String,
    error: Option<String>,
}

pub struct App {
    days: Vec<(NaiveDate, PathBuf)>,
    cache: HashMap<NaiveDate, Result<SctimeFile, String>>,
    config: Config,
    config_path: Option<PathBuf>,
    tracker: Tracker,
    mode: ViewMode,
    anchor: NaiveDate,
    focus: Focus,
    days_state: TableState,
    entries_state: TableState,
    accounts_state: TableState,
    edit_prompt: Option<EditPrompt>,
    status_message: Option<(String, bool)>,
    should_quit: bool,
}

impl App {
    pub fn new(
        mut days: Vec<(NaiveDate, PathBuf)>,
        config: Config,
        config_path: Option<PathBuf>,
        sctime_dir: PathBuf,
    ) -> Self {
        days.sort_by_key(|(date, _)| *date);
        let anchor = days
            .last()
            .map(|(date, _)| *date)
            .unwrap_or_else(|| Local::now().date_naive());

        let mut accounts_state = TableState::default();
        if !config.accounts.is_empty() {
            accounts_state.select(Some(0));
        }

        let mut app = Self {
            days,
            cache: HashMap::new(),
            config,
            config_path,
            tracker: Tracker::new(sctime_dir),
            mode: ViewMode::Month,
            anchor,
            focus: Focus::Days,
            days_state: TableState::default(),
            entries_state: TableState::default(),
            accounts_state,
            edit_prompt: None,
            status_message: None,
            should_quit: false,
        };
        app.select_last_day_in_period();
        app
    }

    pub fn run(&mut self, terminal: &mut DefaultTerminal) -> io::Result<()> {
        while !self.should_quit {
            terminal.draw(|frame| self.draw(frame))?;
            if event::poll(StdDuration::from_secs(1))?
                && let Event::Key(key) = event::read()?
                && key.kind == KeyEventKind::Press
            {
                self.handle_key(key);
            }
        }
        Ok(())
    }

    pub fn flush_on_exit(&mut self) -> anyhow::Result<()> {
        if let Some(report) = self.tracker.stop(Utc::now())? {
            self.apply_flush_report(report);
        }
        Ok(())
    }

    fn handle_key(&mut self, key: KeyEvent) {
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            self.request_quit();
            return;
        }

        if self.edit_prompt.is_some() {
            self.handle_edit_prompt_key(key);
            return;
        }

        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => self.request_quit(),
            KeyCode::Char('1') => self.set_mode(ViewMode::Year),
            KeyCode::Char('2') => self.set_mode(ViewMode::Month),
            KeyCode::Char('3') => self.set_mode(ViewMode::Week),
            KeyCode::Char('h') | KeyCode::Left => self.prev_period(),
            KeyCode::Char('l') | KeyCode::Right => self.next_period(),
            KeyCode::Char('a') => self.focus = Focus::Accounts,
            KeyCode::Char('s') => self.save_tracking(),
            KeyCode::Char('e') => self.open_edit_prompt(EditMode::Time),
            KeyCode::Char('c') => self.open_edit_prompt(EditMode::Comment),
            KeyCode::Char('+') | KeyCode::Char('=') if self.focus == Focus::Entries => {
                self.nudge_selected_entry(QUICK_NUDGE_SECONDS);
            }
            KeyCode::Char('-') | KeyCode::Char('_') if self.focus == Focus::Entries => {
                self.nudge_selected_entry(-QUICK_NUDGE_SECONDS);
            }
            KeyCode::Tab => {
                self.focus = match self.focus {
                    Focus::Days => Focus::Entries,
                    Focus::Entries => Focus::Accounts,
                    Focus::Accounts => Focus::Days,
                };
            }
            KeyCode::BackTab => {
                self.focus = match self.focus {
                    Focus::Days => Focus::Accounts,
                    Focus::Entries => Focus::Days,
                    Focus::Accounts => Focus::Entries,
                };
            }
            KeyCode::Char('j') | KeyCode::Down => self.move_selection(1),
            KeyCode::Char('k') | KeyCode::Up => self.move_selection(-1),
            KeyCode::Char('g') | KeyCode::Home => self.select_edge(true),
            KeyCode::Char('G') | KeyCode::End => self.select_edge(false),
            KeyCode::Enter | KeyCode::Char(' ') => match self.focus {
                Focus::Accounts => self.toggle_selected_account(),
                Focus::Days | Focus::Entries => self.parse_selected(false),
            },
            KeyCode::Char('r') => self.parse_selected(true),
            _ => {}
        }
    }

    fn handle_edit_prompt_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc => {
                self.edit_prompt = None;
            }
            KeyCode::Enter => {
                self.submit_edit_prompt();
            }
            KeyCode::Backspace => {
                if let Some(prompt) = &mut self.edit_prompt {
                    prompt.input.pop();
                    prompt.error = None;
                }
            }
            KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                if let Some(prompt) = &mut self.edit_prompt {
                    prompt.input.push(c);
                    prompt.error = None;
                }
            }
            _ => {}
        }
    }

    fn selected_entry_prompt(&self) -> Option<EditPrompt> {
        let (date, path) = self.selected_day().map(|(d, p)| (d, p.clone()))?;
        let row_idx = self.entries_state.selected()?;
        let Some(Ok(file)) = self.cache.get(&date) else {
            return None;
        };
        let active = file.active_entries();
        let entry = active.get(row_idx)?;
        Some(EditPrompt {
            mode: EditMode::Time,
            date,
            path,
            abteilung: entry.abteilung.to_string(),
            konto: entry.konto.to_string(),
            unterkonto: entry.unterkonto.to_string(),
            nummer: entry.nummer,
            kommentar: entry.kommentar.map(str::to_string),
            input: String::new(),
            error: None,
        })
    }

    fn open_edit_prompt(&mut self, mode: EditMode) {
        let Some(mut prompt) = self.selected_entry_prompt() else {
            self.status_message = Some((
                "Select a parsed day with an entry to edit".to_string(),
                false,
            ));
            return;
        };
        prompt.mode = mode;
        if mode == EditMode::Comment {
            prompt.input = prompt.kommentar.clone().unwrap_or_default();
        }
        self.focus = Focus::Entries;
        self.edit_prompt = Some(prompt);
    }

    fn submit_edit_prompt(&mut self) {
        let Some(prompt) = &self.edit_prompt else {
            return;
        };
        match prompt.mode {
            EditMode::Time => {
                let delta = match parse_duration_delta(&prompt.input) {
                    Ok(secs) => secs,
                    Err(msg) => {
                        if let Some(p) = &mut self.edit_prompt {
                            p.error = Some(msg);
                        }
                        return;
                    }
                };
                let target = prompt_to_owned_data(prompt);
                self.edit_prompt = None;
                self.apply_entry_delta(target, delta);
            }
            EditMode::Comment => {
                let comment = prompt.input.clone();
                let target = prompt_to_owned_data(prompt);
                self.edit_prompt = None;
                self.apply_entry_comment(target, &comment);
            }
        }
    }

    fn apply_entry_comment(&mut self, data: EditPrompt, comment: &str) {
        let target = EntryTarget {
            abteilung: &data.abteilung,
            konto: &data.konto,
            unterkonto: &data.unterkonto,
            nummer: Some(data.nummer),
            kommentar: data.kommentar.as_deref(),
        };
        match xml::update_entry_comment(&data.path, &target, comment, Utc::now()) {
            Ok(()) => {
                let prev_row = self.entries_state.selected().unwrap_or(0);
                let parsed = xml::parse_file(&data.path).map_err(|e| format!("{e:#}"));
                let new_len = match &parsed {
                    Ok(file) => file.active_entries().len(),
                    Err(_) => 0,
                };
                self.cache.insert(data.date, parsed);
                self.entries_state.select(if new_len == 0 {
                    None
                } else {
                    Some(prev_row.min(new_len - 1))
                });

                let file_name = data
                    .path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("XML");
                let action = if comment.trim().is_empty() {
                    "Cleared comment"
                } else {
                    "Updated comment"
                };
                self.status_message = Some((
                    format!(
                        "{action} for '{} #{}' in {file_name}",
                        data.unterkonto, data.nummer,
                    ),
                    false,
                ));
            }
            Err(err) => {
                self.status_message = Some((format!("Failed to edit comment: {err:#}"), true));
            }
        }
    }

    fn nudge_selected_entry(&mut self, delta_seconds: i64) {
        let Some(prompt) = self.selected_entry_prompt() else {
            return;
        };
        let target = prompt_to_owned_data(&prompt);
        self.apply_entry_delta(target, delta_seconds);
    }

    fn apply_entry_delta(&mut self, data: EditPrompt, delta_seconds: i64) {
        let target = EntryTarget {
            abteilung: &data.abteilung,
            konto: &data.konto,
            unterkonto: &data.unterkonto,
            nummer: Some(data.nummer),
            kommentar: data.kommentar.as_deref(),
        };
        match xml::adjust_entry_seconds(&data.path, &target, delta_seconds, Utc::now()) {
            Ok(()) => {
                let prev_row = self.entries_state.selected().unwrap_or(0);
                let parsed = xml::parse_file(&data.path).map_err(|e| format!("{e:#}"));
                let new_len = match &parsed {
                    Ok(file) => file.active_entries().len(),
                    Err(_) => 0,
                };
                self.cache.insert(data.date, parsed);
                self.entries_state.select(if new_len == 0 {
                    None
                } else {
                    Some(prev_row.min(new_len - 1))
                });

                let sign = if delta_seconds >= 0 { "+" } else { "" };
                let file_name = data
                    .path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("XML");
                self.status_message = Some((
                    format!(
                        "Updated '{}' ({sign}{}) in {file_name}",
                        data.unterkonto,
                        format_duration(delta_seconds),
                    ),
                    false,
                ));
            }
            Err(err) => {
                self.status_message = Some((format!("Failed to edit XML: {err:#}"), true));
            }
        }
    }

    fn request_quit(&mut self) {
        if let Err(err) = self.flush_on_exit() {
            self.status_message = Some((format!("Failed to save on exit: {err:#}"), true));
        }
        self.should_quit = true;
    }

    fn toggle_selected_account(&mut self) {
        let Some(idx) = self.accounts_state.selected() else {
            return;
        };
        let Some(account) = self.config.accounts.get(idx).cloned() else {
            return;
        };
        match self.tracker.toggle_or_switch(idx, account, Utc::now()) {
            Ok(Some(report)) => self.apply_flush_report(report),
            Ok(None) => {
                if let Some(active) = self.tracker.active() {
                    self.status_message = Some((
                        format!("Tracking '{}'", active.account.display_name()),
                        false,
                    ));
                } else {
                    self.status_message = Some(("Stopped tracking (<1s, nothing written)".to_string(), false));
                }
            }
            Err(err) => {
                self.status_message = Some((format!("Failed to write XML: {err:#}"), true));
            }
        }
    }

    fn save_tracking(&mut self) {
        if self.tracker.active().is_none() {
            self.status_message = Some(("No active session to save".to_string(), false));
            return;
        }
        match self.tracker.save(Utc::now()) {
            Ok(Some(report)) => self.apply_flush_report(report),
            Ok(None) => {
                self.status_message =
                    Some(("Nothing new to save (<1s elapsed)".to_string(), false));
            }
            Err(err) => {
                self.status_message = Some((format!("Failed to save XML: {err:#}"), true));
            }
        }
    }

    fn apply_flush_report(&mut self, report: FlushReport) {
        let files: Vec<String> = report
            .updated_days
            .iter()
            .map(|(date, path)| {
                self.upsert_day(*date, path.clone());
                if self.cache.contains_key(date) {
                    let parsed = xml::parse_file(path).map_err(|e| format!("{e:#}"));
                    self.cache.insert(*date, parsed);
                }
                path.file_name()
                    .and_then(|n| n.to_str())
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("zeit-{}.xml", date.format("%Y-%m-%d")))
            })
            .collect();

        let msg = format!(
            "Saved +{} for '{}' → {}",
            format_duration(report.total_seconds),
            report.account_name,
            files.join(", "),
        );
        self.status_message = Some((msg, false));
    }

    fn upsert_day(&mut self, date: NaiveDate, path: PathBuf) {
        if let Some((_, existing_path)) = self.days.iter_mut().find(|(d, _)| *d == date) {
            *existing_path = path;
        } else {
            self.days.push((date, path));
            self.days.sort_by_key(|(d, _)| *d);
        }
    }

    fn visible_indices(&self) -> Vec<usize> {
        let anchor_week = self.anchor.iso_week();
        self.days
            .iter()
            .enumerate()
            .filter(|(_, (date, _))| match self.mode {
                ViewMode::Year => date.year() == self.anchor.year(),
                ViewMode::Month => {
                    date.year() == self.anchor.year() && date.month() == self.anchor.month()
                }
                ViewMode::Week => date.iso_week() == anchor_week,
            })
            .map(|(idx, _)| idx)
            .collect()
    }

    fn selected_day(&self) -> Option<(NaiveDate, &PathBuf)> {
        let visible = self.visible_indices();
        let row_idx = self.days_state.selected()?;
        let &day_idx = visible.get(row_idx)?;
        let (date, path) = &self.days[day_idx];
        Some((*date, path))
    }

    fn set_mode(&mut self, mode: ViewMode) {
        if let Some((date, _)) = self.selected_day() {
            self.anchor = date;
        }
        self.mode = mode;
        self.focus = Focus::Days;
        self.select_anchor_or_first();
    }

    fn prev_period(&mut self) {
        self.anchor = match self.mode {
            ViewMode::Year => NaiveDate::from_ymd_opt(self.anchor.year() - 1, 1, 1)
                .unwrap_or(self.anchor),
            ViewMode::Month => shift_month(self.anchor, -1),
            ViewMode::Week => self.anchor - Duration::days(7),
        };
        self.focus = Focus::Days;
        self.select_first_day_in_period();
    }

    fn next_period(&mut self) {
        self.anchor = match self.mode {
            ViewMode::Year => NaiveDate::from_ymd_opt(self.anchor.year() + 1, 1, 1)
                .unwrap_or(self.anchor),
            ViewMode::Month => shift_month(self.anchor, 1),
            ViewMode::Week => self.anchor + Duration::days(7),
        };
        self.focus = Focus::Days;
        self.select_first_day_in_period();
    }

    fn select_first_day_in_period(&mut self) {
        let visible = self.visible_indices();
        self.days_state.select(if visible.is_empty() {
            None
        } else {
            Some(0)
        });
        self.reset_entries_selection();
    }

    fn select_last_day_in_period(&mut self) {
        let visible = self.visible_indices();
        self.days_state.select(visible.len().checked_sub(1));
        self.reset_entries_selection();
    }

    fn select_anchor_or_first(&mut self) {
        let visible = self.visible_indices();
        if visible.is_empty() {
            self.days_state.select(None);
        } else if let Some(pos) = visible
            .iter()
            .position(|&idx| self.days[idx].0 == self.anchor)
        {
            self.days_state.select(Some(pos));
        } else {
            self.days_state.select(Some(0));
        }
        self.reset_entries_selection();
    }

    fn reset_entries_selection(&mut self) {
        let count = self.selected_active_entry_count();
        self.entries_state.select(if count > 0 { Some(0) } else { None });
    }

    fn selected_active_entry_count(&self) -> usize {
        let Some((date, _)) = self.selected_day() else {
            return 0;
        };
        match self.cache.get(&date) {
            Some(Ok(file)) => file.active_entries().len(),
            _ => 0,
        }
    }

    fn move_selection(&mut self, delta: isize) {
        match self.focus {
            Focus::Days => {
                let len = self.visible_indices().len();
                move_table_state(&mut self.days_state, len, delta);
                self.reset_entries_selection();
            }
            Focus::Entries => {
                let len = self.selected_active_entry_count();
                move_table_state(&mut self.entries_state, len, delta);
            }
            Focus::Accounts => {
                let len = self.config.accounts.len();
                move_table_state(&mut self.accounts_state, len, delta);
            }
        }
    }

    fn select_edge(&mut self, first: bool) {
        match self.focus {
            Focus::Days => {
                let len = self.visible_indices().len();
                self.days_state.select(if len == 0 {
                    None
                } else if first {
                    Some(0)
                } else {
                    Some(len - 1)
                });
                self.reset_entries_selection();
            }
            Focus::Entries => {
                let len = self.selected_active_entry_count();
                self.entries_state.select(if len == 0 {
                    None
                } else if first {
                    Some(0)
                } else {
                    Some(len - 1)
                });
            }
            Focus::Accounts => {
                let len = self.config.accounts.len();
                self.accounts_state.select(if len == 0 {
                    None
                } else if first {
                    Some(0)
                } else {
                    Some(len - 1)
                });
            }
        }
    }

    fn parse_selected(&mut self, force_reload: bool) {
        let Some((date, path)) = self.selected_day().map(|(d, p)| (d, p.clone())) else {
            return;
        };
        if !force_reload && self.cache.contains_key(&date) {
            return;
        }
        let parsed = xml::parse_file(&path).map_err(|e| format!("{e:#}"));
        self.cache.insert(date, parsed);
        self.reset_entries_selection();
    }

    fn period_label(&self) -> String {
        match self.mode {
            ViewMode::Year => format!("{}", self.anchor.year()),
            ViewMode::Month => format!("{} ({})", self.anchor.format("%Y-%m"), month_name(self.anchor.month())),
            ViewMode::Week => {
                let week: IsoWeek = self.anchor.iso_week();
                let start = NaiveDate::from_isoywd_opt(week.year(), week.week(), Weekday::Mon);
                let end = NaiveDate::from_isoywd_opt(week.year(), week.week(), Weekday::Sun);
                match (start, end) {
                    (Some(s), Some(e)) => format!(
                        "{}-W{:02} ({} – {})",
                        week.year(),
                        week.week(),
                        s.format("%Y-%m-%d"),
                        e.format("%Y-%m-%d")
                    ),
                    _ => format!("{}-W{:02}", week.year(), week.week()),
                }
            }
        }
    }

    fn draw(&mut self, frame: &mut Frame) {
        let [header_area, tracker_area, days_area, detail_area, accounts_area, footer_area] =
            Layout::vertical([
                Constraint::Length(3),
                Constraint::Length(3),
                Constraint::Percentage(38),
                Constraint::Percentage(36),
                Constraint::Percentage(26),
                Constraint::Length(1),
            ])
            .areas(frame.area());

        self.draw_header(frame, header_area);
        self.draw_tracker_bar(frame, tracker_area);
        self.draw_days_table(frame, days_area);
        self.draw_detail_pane(frame, detail_area);
        self.draw_accounts_table(frame, accounts_area);
        self.draw_footer(frame, footer_area);
        if self.edit_prompt.is_some() {
            self.draw_edit_prompt(frame);
        }
    }

    fn draw_edit_prompt(&self, frame: &mut Frame) {
        let Some(prompt) = &self.edit_prompt else {
            return;
        };

        let area = frame.area();
        let width = area.width.min(60);
        let height = area.height.min(if prompt.error.is_some() { 8 } else { 7 });
        let popup = Rect {
            x: area.x + (area.width.saturating_sub(width)) / 2,
            y: area.y + (area.height.saturating_sub(height)) / 2,
            width,
            height,
        };

        frame.render_widget(Clear, popup);

        let (label, hint, title) = match prompt.mode {
            EditMode::Time => (
                "Delta: ",
                "Examples: +15m, -30m, +1h 20m, -1:00, +45s, 15 (min)",
                format!(" Edit Time — {} ", prompt.date.format("%Y-%m-%d")),
            ),
            EditMode::Comment => (
                "Comment: ",
                "Leave empty and press Enter to clear the comment",
                format!(" Edit Comment — {} ", prompt.date.format("%Y-%m-%d")),
            ),
        };

        let mut lines = vec![
            Line::from(vec![
                Span::styled("Entry: ", Style::default().fg(Color::DarkGray)),
                Span::styled(
                    format!(
                        "{} / {} / {} (#{})",
                        prompt.abteilung, prompt.konto, prompt.unterkonto, prompt.nummer
                    ),
                    Style::default().fg(Color::White).add_modifier(Modifier::BOLD),
                ),
            ]),
            Line::from(vec![
                Span::styled(label, Style::default().fg(Color::Yellow)),
                Span::raw(&prompt.input),
                Span::styled("_", Style::default().fg(Color::Yellow)),
            ]),
            Line::from(Span::styled(hint, Style::default().fg(Color::DarkGray))),
            Line::from(vec![
                Span::styled("Enter", Style::default().fg(Color::Green)),
                Span::raw(": Apply   "),
                Span::styled("Esc", Style::default().fg(Color::Yellow)),
                Span::raw(": Cancel"),
            ]),
        ];

        if let Some(err) = &prompt.error {
            lines.push(Line::from(Span::styled(
                err.clone(),
                Style::default().fg(Color::Red),
            )));
        }

        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(Color::Yellow))
            .title(title);
        frame.render_widget(Paragraph::new(lines).block(block), popup);
    }

    fn draw_tracker_bar(&self, frame: &mut Frame, area: Rect) {
        let now = Utc::now();
        let mut spans = Vec::new();
        if let Some(session) = self.tracker.active() {
            let started_local = session.started_at.with_timezone(&Local);
            let elapsed = self.tracker.elapsed_seconds(now);
            spans.push(Span::styled(
                " ● TRACKING ",
                Style::default()
                    .fg(Color::Green)
                    .add_modifier(Modifier::BOLD),
            ));
            spans.push(Span::styled(
                session.account.display_name().to_string(),
                Style::default()
                    .fg(Color::White)
                    .add_modifier(Modifier::BOLD),
            ));
            spans.push(Span::raw(format!(
                "  |  started {}  |  elapsed {}",
                started_local.format("%H:%M:%S"),
                format_hms(elapsed),
            )));
        } else {
            spans.push(Span::styled(" ○ Idle", Style::default().fg(Color::DarkGray)));
            spans.push(Span::raw(
                "  |  Press 'a' then Enter on an account to start tracking",
            ));
        }

        if let Some((msg, is_err)) = &self.status_message {
            spans.push(Span::raw("  |  "));
            spans.push(Span::styled(
                msg.clone(),
                Style::default().fg(if *is_err { Color::Red } else { Color::Cyan }),
            ));
        }

        let block = Block::default()
            .borders(Borders::ALL)
            .title(" Time Tracker (writes on switch / save / quit) ");
        frame.render_widget(Paragraph::new(Line::from(spans)).block(block), area);
    }

    fn draw_accounts_table(&mut self, frame: &mut Frame, area: Rect) {
        let border_style = if self.focus == Focus::Accounts {
            Style::default().fg(Color::Cyan)
        } else {
            Style::default()
        };
        let title = match &self.config_path {
            Some(path) => format!(" Accounts ({}) ", path.display()),
            None => " Accounts (no config.toml found) ".to_string(),
        };
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(border_style)
            .title(title);

        if self.config.accounts.is_empty() {
            let msg = Paragraph::new(
                "No accounts configured. Add [[accounts]] entries to ./config.toml or ~/.config/bender/config.toml.",
            )
            .block(block)
            .style(Style::default().fg(Color::DarkGray));
            frame.render_widget(msg, area);
            return;
        }

        let header = Row::new(vec!["#", "Account", "Abteilung", "Konto", "Unterkonto", "Status"])
            .style(
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
            );

        let now = Utc::now();
        let active_idx = self.tracker.active().map(|s| s.account_index);
        let active_elapsed = self.tracker.elapsed_seconds(now);

        let rows: Vec<Row> = self
            .config
            .accounts
            .iter()
            .enumerate()
            .map(|(idx, acc)| {
                let (status, status_style) = if active_idx == Some(idx) {
                    (
                        format!("ACTIVE {}", format_hms(active_elapsed)),
                        Style::default()
                            .fg(Color::Green)
                            .add_modifier(Modifier::BOLD),
                    )
                } else {
                    ("idle".to_string(), Style::default().fg(Color::DarkGray))
                };

                Row::new(vec![
                    Cell::from((idx + 1).to_string()),
                    Cell::from(acc.display_name().to_string()),
                    Cell::from(acc.abteilung.clone()),
                    Cell::from(acc.konto.clone()),
                    Cell::from(acc.unterkonto.clone()),
                    Cell::from(status).style(status_style),
                ])
            })
            .collect();

        let widths = [
            Constraint::Length(3),
            Constraint::Percentage(18),
            Constraint::Percentage(18),
            Constraint::Percentage(18),
            Constraint::Percentage(24),
            Constraint::Min(16),
        ];

        let table = Table::new(rows, widths)
            .header(header)
            .block(block)
            .row_highlight_style(
                Style::default()
                    .bg(Color::DarkGray)
                    .add_modifier(Modifier::BOLD),
            )
            .highlight_symbol("> ");

        frame.render_stateful_widget(table, area, &mut self.accounts_state);
    }

    fn draw_header(&self, frame: &mut Frame, area: Rect) {
        let [tabs_area, period_area] =
            Layout::horizontal([Constraint::Length(36), Constraint::Min(20)]).areas(area);

        let selected_tab = match self.mode {
            ViewMode::Year => 0,
            ViewMode::Month => 1,
            ViewMode::Week => 2,
        };
        let tabs = Tabs::new(vec!["[1] Year", "[2] Month", "[3] Week"])
            .block(Block::default().borders(Borders::ALL).title(" bender "))
            .select(selected_tab)
            .highlight_style(
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
            );
        frame.render_widget(tabs, tabs_area);

        let visible = self.visible_indices();
        let parsed_count = visible
            .iter()
            .filter(|&&idx| self.cache.contains_key(&self.days[idx].0))
            .count();
        let (total_s, billable_s) = visible.iter().fold((0i64, 0i64), |(t, b), &idx| {
            match self.cache.get(&self.days[idx].0) {
                Some(Ok(file)) => (t + file.total_seconds(), b + file.total_billable_seconds()),
                _ => (t, b),
            }
        });

        let period_text = if parsed_count > 0 {
            format!(
                " < {} >   |   {} days ({} parsed)   |   {} total ({} billable)",
                self.period_label(),
                visible.len(),
                parsed_count,
                format_duration(total_s),
                format_duration(billable_s),
            )
        } else {
            format!(
                " < {} >   |   {} days ({} parsed)",
                self.period_label(),
                visible.len(),
                parsed_count,
            )
        };
        let period = Paragraph::new(period_text)
            .block(Block::default().borders(Borders::ALL).title(" Period "));
        frame.render_widget(period, period_area);
    }

    fn draw_days_table(&mut self, frame: &mut Frame, area: Rect) {
        let visible = self.visible_indices();
        let border_style = if self.focus == Focus::Days {
            Style::default().fg(Color::Cyan)
        } else {
            Style::default()
        };
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(border_style)
            .title(format!(" Days — {} ", self.period_label()));

        if visible.is_empty() {
            let empty = Paragraph::new(format!("No XML files found for {}.", self.period_label()))
                .block(block)
                .style(Style::default().fg(Color::DarkGray));
            frame.render_widget(empty, area);
            return;
        }

        let header = Row::new(vec!["Date", "Day", "Status", "Entries", "Total", "Billable", "File"])
            .style(
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
            );

        let rows: Vec<Row> = visible
            .iter()
            .map(|&idx| {
                let (date, path) = &self.days[idx];
                let file_name = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or_default();

                let (status, status_style, entries, total, billable) = match self.cache.get(date) {
                    None => (
                        "not parsed",
                        Style::default().fg(Color::DarkGray),
                        "-".to_string(),
                        "-".to_string(),
                        "-".to_string(),
                    ),
                    Some(Ok(file)) => (
                        "parsed",
                        Style::default().fg(Color::Green),
                        file.active_entries().len().to_string(),
                        format_duration(file.total_seconds()),
                        format_duration(file.total_billable_seconds()),
                    ),
                    Some(Err(_)) => (
                        "error",
                        Style::default().fg(Color::Red),
                        "-".to_string(),
                        "-".to_string(),
                        "-".to_string(),
                    ),
                };

                Row::new(vec![
                    Cell::from(date.format("%Y-%m-%d").to_string()),
                    Cell::from(date.format("%a").to_string()),
                    Cell::from(status).style(status_style),
                    Cell::from(entries),
                    Cell::from(total),
                    Cell::from(billable),
                    Cell::from(file_name.to_string()),
                ])
            })
            .collect();

        let widths = [
            Constraint::Length(12),
            Constraint::Length(5),
            Constraint::Length(12),
            Constraint::Length(8),
            Constraint::Length(10),
            Constraint::Length(10),
            Constraint::Min(20),
        ];

        let table = Table::new(rows, widths)
            .header(header)
            .block(block)
            .row_highlight_style(
                Style::default()
                    .bg(Color::DarkGray)
                    .add_modifier(Modifier::BOLD),
            )
            .highlight_symbol("> ");

        frame.render_stateful_widget(table, area, &mut self.days_state);
    }

    fn draw_detail_pane(&mut self, frame: &mut Frame, area: Rect) {
        let border_style = if self.focus == Focus::Entries {
            Style::default().fg(Color::Cyan)
        } else {
            Style::default()
        };

        let Some((date, path)) = self.selected_day().map(|(d, p)| (d, p.clone())) else {
            let msg = Paragraph::new("Select a day to inspect its XML entries.").block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(border_style)
                    .title(" Entries "),
            );
            frame.render_widget(msg, area);
            return;
        };

        match self.cache.get(&date) {
            None => {
                let file_name = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("XML file");
                let msg = Paragraph::new(format!(
                    "Press Enter to parse {file_name}."
                ))
                .block(
                    Block::default()
                        .borders(Borders::ALL)
                        .border_style(border_style)
                        .title(format!(" Entries — {} ", date.format("%Y-%m-%d"))),
                )
                .style(Style::default().fg(Color::DarkGray));
                frame.render_widget(msg, area);
            }
            Some(Err(err)) => {
                let msg = Paragraph::new(err.clone())
                    .wrap(Wrap { trim: false })
                    .block(
                        Block::default()
                            .borders(Borders::ALL)
                            .border_style(border_style)
                            .title(format!(" Parse error — {} ", date.format("%Y-%m-%d"))),
                    )
                    .style(Style::default().fg(Color::Red));
                frame.render_widget(msg, area);
            }
            Some(Ok(file)) => {
                let active = file.active_entries();
                let title = format!(
                    " Entries — {} | {} active | {} total ({} billable) ",
                    date.format("%Y-%m-%d"),
                    active.len(),
                    format_duration(file.total_seconds()),
                    format_duration(file.total_billable_seconds()),
                );
                let block = Block::default()
                    .borders(Borders::ALL)
                    .border_style(border_style)
                    .title(title);

                if active.is_empty() {
                    let msg = Paragraph::new("Parsed OK — no booked time or comments for this day.")
                        .block(block)
                        .style(Style::default().fg(Color::DarkGray));
                    frame.render_widget(msg, area);
                    return;
                }

                let header = Row::new(vec![
                    "#",
                    "Abteilung",
                    "Konto",
                    "Unterkonto",
                    "Time",
                    "Billable",
                    "Kommentar",
                ])
                .style(
                    Style::default()
                        .fg(Color::Yellow)
                        .add_modifier(Modifier::BOLD),
                );

                let rows: Vec<Row> = active
                    .iter()
                    .map(|entry| {
                        Row::new(vec![
                            Cell::from(entry.nummer.to_string()),
                            Cell::from(entry.abteilung.to_string()),
                            Cell::from(entry.konto.to_string()),
                            Cell::from(entry.unterkonto.to_string()),
                            Cell::from(format_duration(entry.sekunden)),
                            Cell::from(format_duration(entry.abzurechnende_sekunden)),
                            Cell::from(entry.kommentar.unwrap_or_default().to_string()),
                        ])
                    })
                    .collect();

                let widths = [
                    Constraint::Length(3),
                    Constraint::Percentage(17),
                    Constraint::Percentage(17),
                    Constraint::Percentage(19),
                    Constraint::Length(10),
                    Constraint::Length(10),
                    Constraint::Min(20),
                ];

                let table = Table::new(rows, widths)
                    .header(header)
                    .block(block)
                    .row_highlight_style(
                        Style::default()
                            .bg(Color::DarkGray)
                            .add_modifier(Modifier::BOLD),
                    )
                    .highlight_symbol("> ");

                frame.render_stateful_widget(table, area, &mut self.entries_state);
            }
        }
    }

    fn draw_footer(&self, frame: &mut Frame, area: Rect) {
        let help = Line::from(vec![
            Span::styled(" 1/2/3", Style::default().fg(Color::Yellow)),
            Span::raw(": Y/M/W  "),
            Span::styled("h/l ←/→", Style::default().fg(Color::Yellow)),
            Span::raw(": Period  "),
            Span::styled("j/k ↑/↓", Style::default().fg(Color::Yellow)),
            Span::raw(": Move  "),
            Span::styled("Enter", Style::default().fg(Color::Yellow)),
            Span::raw(": Parse/Switch  "),
            Span::styled("e/c/+/-", Style::default().fg(Color::Yellow)),
            Span::raw(": Time/Note  "),
            Span::styled("a", Style::default().fg(Color::Yellow)),
            Span::raw(": Accounts  "),
            Span::styled("s", Style::default().fg(Color::Yellow)),
            Span::raw(": Save  "),
            Span::styled("Tab", Style::default().fg(Color::Yellow)),
            Span::raw(": Focus  "),
            Span::styled("q", Style::default().fg(Color::Yellow)),
            Span::raw(": Quit"),
        ]);
        frame.render_widget(Paragraph::new(help), area);
    }
}

fn move_table_state(state: &mut TableState, len: usize, delta: isize) {
    if len == 0 {
        state.select(None);
        return;
    }
    let current = state.selected().unwrap_or(0) as isize;
    let next = (current + delta).clamp(0, (len - 1) as isize) as usize;
    state.select(Some(next));
}

fn shift_month(date: NaiveDate, delta: i32) -> NaiveDate {
    let total_months = date.year() * 12 + (date.month() as i32 - 1) + delta;
    let year = total_months.div_euclid(12);
    let month = (total_months.rem_euclid(12) + 1) as u32;
    NaiveDate::from_ymd_opt(year, month, 1).unwrap_or(date)
}

fn month_name(month: u32) -> &'static str {
    match month {
        1 => "January",
        2 => "February",
        3 => "March",
        4 => "April",
        5 => "May",
        6 => "June",
        7 => "July",
        8 => "August",
        9 => "September",
        10 => "October",
        11 => "November",
        12 => "December",
        _ => "",
    }
}

pub fn format_duration(seconds: i64) -> String {
    let sign = if seconds < 0 { "-" } else { "" };
    let abs = seconds.unsigned_abs();
    let hours = abs / 3600;
    let minutes = (abs % 3600) / 60;
    let secs = abs % 60;
    if secs == 0 {
        format!("{sign}{hours}h {minutes:02}m")
    } else {
        format!("{sign}{hours}h {minutes:02}m {secs:02}s")
    }
}

pub fn format_hms(seconds: i64) -> String {
    let sign = if seconds < 0 { "-" } else { "" };
    let abs = seconds.unsigned_abs();
    let hours = abs / 3600;
    let minutes = (abs % 3600) / 60;
    let secs = abs % 60;
    format!("{sign}{hours:02}:{minutes:02}:{secs:02}")
}

fn prompt_to_owned_data(prompt: &EditPrompt) -> EditPrompt {
    EditPrompt {
        mode: prompt.mode,
        date: prompt.date,
        path: prompt.path.clone(),
        abteilung: prompt.abteilung.clone(),
        konto: prompt.konto.clone(),
        unterkonto: prompt.unterkonto.clone(),
        nummer: prompt.nummer,
        kommentar: prompt.kommentar.clone(),
        input: prompt.input.clone(),
        error: None,
    }
}

/// Parse a signed duration delta such as `+15m`, `-30m`, `+1h 20m`, `-1:00`,
/// `+45s`, or a plain integer number of minutes (`15`, `-10`).
pub fn parse_duration_delta(input: &str) -> Result<i64, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err("Enter a duration like +15m or -30m".to_string());
    }

    let (sign, rest) = if let Some(s) = trimmed.strip_prefix('+') {
        (1i64, s.trim())
    } else if let Some(s) = trimmed.strip_prefix('-') {
        (-1i64, s.trim())
    } else {
        (1i64, trimmed)
    };

    if rest.is_empty() {
        return Err("Missing duration value".to_string());
    }

    // Handle H:MM or H:MM:SS
    if rest.contains(':') {
        let parts: Vec<&str> = rest.split(':').collect();
        if parts.len() != 2 && parts.len() != 3 {
            return Err("Invalid clock format (use H:MM or H:MM:SS)".to_string());
        }
        let nums: Vec<i64> = parts
            .iter()
            .map(|p| p.parse::<i64>().map_err(|_| format!("Invalid number '{p}'")))
            .collect::<Result<_, _>>()?;
        let total = match nums.as_slice() {
            [h, m] => h * 3600 + m * 60,
            [h, m, s] => h * 3600 + m * 60 + s,
            _ => unreachable!(),
        };
        if total == 0 {
            return Err("Duration must not be zero".to_string());
        }
        return Ok(sign * total);
    }

    // Handle plain number as minutes
    if rest.chars().all(|c| c.is_ascii_digit()) {
        let mins = rest
            .parse::<i64>()
            .map_err(|_| format!("Invalid number '{rest}'"))?;
        if mins == 0 {
            return Err("Duration must not be zero".to_string());
        }
        return Ok(sign * mins * 60);
    }

    // Handle unit tokens like `1h 20m`, `1h20m`, `30m`, `45s`
    let mut total = 0i64;
    let mut num_buf = String::new();
    let mut saw_unit = false;

    for ch in rest.chars() {
        if ch.is_ascii_whitespace() {
            continue;
        }
        if ch.is_ascii_digit() {
            num_buf.push(ch);
            continue;
        }
        if num_buf.is_empty() {
            return Err(format!("Unexpected character '{ch}'"));
        }
        let val = num_buf
            .parse::<i64>()
            .map_err(|_| format!("Invalid number '{num_buf}'"))?;
        num_buf.clear();
        let mult = match ch.to_ascii_lowercase() {
            'h' => 3600,
            'm' => 60,
            's' => 1,
            _ => return Err(format!("Unknown unit '{ch}' (use h, m, or s)")),
        };
        total += val * mult;
        saw_unit = true;
    }

    if !num_buf.is_empty() {
        return Err("Missing unit after number (use h, m, or s)".to_string());
    }
    if !saw_unit || total == 0 {
        return Err("Duration must not be zero".to_string());
    }
    Ok(sign * total)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_app(days: Vec<(NaiveDate, PathBuf)>) -> App {
        App::new(days, Config::default(), None, PathBuf::from("/tmp/bender_unused"))
    }

    fn sample_days() -> Vec<(NaiveDate, PathBuf)> {
        vec![
            (
                NaiveDate::from_ymd_opt(2025, 12, 31).unwrap(),
                PathBuf::from("/tmp/zeit-2025-12-31.xml"),
            ),
            (
                NaiveDate::from_ymd_opt(2026, 1, 2).unwrap(),
                PathBuf::from("/tmp/zeit-2026-01-02.xml"),
            ),
            (
                NaiveDate::from_ymd_opt(2026, 11, 18).unwrap(),
                PathBuf::from("/tmp/zeit-2026-11-18.xml"),
            ),
            (
                NaiveDate::from_ymd_opt(2026, 11, 20).unwrap(),
                PathBuf::from("/tmp/zeit-2026-11-20.xml"),
            ),
        ]
    }

    #[test]
    fn formats_durations() {
        assert_eq!(format_duration(0), "0h 00m");
        assert_eq!(format_duration(1080), "0h 18m");
        assert_eq!(format_duration(4800), "1h 20m");
        assert_eq!(format_duration(26880), "7h 28m");
        assert_eq!(format_duration(-600), "-0h 10m");
        assert_eq!(format_duration(65), "0h 01m 05s");
    }

    #[test]
    fn filters_year_month_and_iso_week() {
        let mut app = test_app(sample_days());
        // Starts in Month mode anchored on the latest date (2026-11-20)
        assert_eq!(app.visible_indices(), vec![2, 3]);
        assert_eq!(app.selected_day().unwrap().0, NaiveDate::from_ymd_opt(2026, 11, 20).unwrap());

        app.set_mode(ViewMode::Year);
        assert_eq!(app.visible_indices(), vec![1, 2, 3]);
        assert_eq!(app.selected_day().unwrap().0, NaiveDate::from_ymd_opt(2026, 11, 20).unwrap());

        // Week containing 2025-12-31 also contains 2026-01-02 (ISO week 2026-W01)
        app.anchor = NaiveDate::from_ymd_opt(2025, 12, 31).unwrap();
        app.days_state.select(None);
        app.set_mode(ViewMode::Week);
        assert_eq!(app.visible_indices(), vec![0, 1]);
    }

    #[test]
    fn renders_without_panicking() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        let mut app = test_app(sample_days());
        let backend = TestBackend::new(100, 30);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|frame| app.draw(frame)).unwrap();

        app.set_mode(ViewMode::Year);
        terminal.draw(|frame| app.draw(frame)).unwrap();

        app.set_mode(ViewMode::Week);
        terminal.draw(|frame| app.draw(frame)).unwrap();
    }

    #[test]
    fn shifts_months_across_year_boundary() {
        let dec = NaiveDate::from_ymd_opt(2025, 12, 15).unwrap();
        assert_eq!(shift_month(dec, 1), NaiveDate::from_ymd_opt(2026, 1, 1).unwrap());
        let jan = NaiveDate::from_ymd_opt(2026, 1, 15).unwrap();
        assert_eq!(shift_month(jan, -1), NaiveDate::from_ymd_opt(2025, 12, 1).unwrap());
    }

    #[test]
    fn parses_lazily_on_select() {
        let dir = std::env::temp_dir().join("bender_tui_lazy_test");
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("zeit-2026-11-18.xml");
        std::fs::write(
            &file,
            r#"<?xml version="1.0" encoding="UTF-8"?>
<sctime>
 <abteilung name="A">
  <konto name="K">
   <unterkonto name="U">
    <eintrag nummer="0" sekunden="3600" abzurechnende_sekunden="3600" kommentar="work"/>
   </unterkonto>
  </konto>
 </abteilung>
</sctime>"#,
        )
        .unwrap();

        let date = NaiveDate::from_ymd_opt(2026, 11, 18).unwrap();
        let mut app = test_app(vec![(date, file.clone())]);
        assert!(app.cache.is_empty());

        app.parse_selected(false);
        assert!(app.cache.contains_key(&date));
        assert_eq!(app.selected_active_entry_count(), 1);

        let _ = std::fs::remove_file(&file);
        let _ = std::fs::remove_dir(&dir);
    }

    #[test]
    fn parses_duration_deltas() {
        assert_eq!(parse_duration_delta("+15m").unwrap(), 900);
        assert_eq!(parse_duration_delta("-30m").unwrap(), -1800);
        assert_eq!(parse_duration_delta("15").unwrap(), 900);
        assert_eq!(parse_duration_delta("-10").unwrap(), -600);
        assert_eq!(parse_duration_delta("+1h 20m").unwrap(), 4800);
        assert_eq!(parse_duration_delta("+1h20m").unwrap(), 4800);
        assert_eq!(parse_duration_delta("-1:15").unwrap(), -4500);
        assert_eq!(parse_duration_delta("+0:05:30").unwrap(), 330);
        assert_eq!(parse_duration_delta("+45s").unwrap(), 45);
        assert!(parse_duration_delta("").is_err());
        assert!(parse_duration_delta("0m").is_err());
        assert!(parse_duration_delta("abc").is_err());
    }

    #[test]
    fn edits_selected_entry_and_refreshes_cache() {
        let dir = std::env::temp_dir().join("bender_tui_edit_test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("zeit-2026-11-18.xml");
        std::fs::write(
            &file,
            r#"<?xml version="1.0" encoding="UTF-8"?>
<sctime>
 <abteilung name="A">
  <konto name="K">
   <unterkonto name="U">
    <eintrag nummer="0" sekunden="3600" abzurechnende_sekunden="3600" kommentar="work"/>
   </unterkonto>
  </konto>
 </abteilung>
</sctime>"#,
        )
        .unwrap();

        let date = NaiveDate::from_ymd_opt(2026, 11, 18).unwrap();
        let mut app = test_app(vec![(date, file.clone())]);
        app.parse_selected(false);

        app.nudge_selected_entry(900);
        let parsed = xml::parse_file(&file).unwrap();
        assert_eq!(parsed.total_seconds(), 4500);
        assert_eq!(app.cache.get(&date).unwrap().as_ref().unwrap().total_seconds(), 4500);

        app.open_edit_prompt(EditMode::Time);
        assert!(app.edit_prompt.is_some());
        if let Some(p) = &mut app.edit_prompt {
            p.input = "-1h".to_string();
        }
        app.submit_edit_prompt();
        assert!(app.edit_prompt.is_none());
        let parsed2 = xml::parse_file(&file).unwrap();
        assert_eq!(parsed2.total_seconds(), 900);
        assert_eq!(app.cache.get(&date).unwrap().as_ref().unwrap().total_seconds(), 900);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn edits_comment_of_second_entry_for_same_account() {
        let dir = std::env::temp_dir().join("bender_tui_comment_edit_test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("zeit-2026-12-22.xml");
        std::fs::write(
            &file,
            r#"<?xml version="1.0" encoding="UTF-8"?>
<sctime>
 <abteilung name="A">
  <konto name="K">
   <unterkonto name="U">
    <eintrag nummer="0" sekunden="3600" abzurechnende_sekunden="3600" kommentar="morning"/>
    <eintrag nummer="1" sekunden="1800" abzurechnende_sekunden="1800" kommentar="afternoon"/>
   </unterkonto>
  </konto>
 </abteilung>
</sctime>"#,
        )
        .unwrap();

        let date = NaiveDate::from_ymd_opt(2026, 12, 22).unwrap();
        let mut app = test_app(vec![(date, file.clone())]);
        app.parse_selected(false);
        app.entries_state.select(Some(1));

        app.open_edit_prompt(EditMode::Comment);
        assert_eq!(
            app.edit_prompt.as_ref().unwrap().input,
            "afternoon"
        );
        if let Some(p) = &mut app.edit_prompt {
            p.input = "pair programming".to_string();
        }
        app.submit_edit_prompt();

        let parsed = xml::parse_file(&file).unwrap();
        let entries = parsed.active_entries();
        assert_eq!(entries[0].kommentar, Some("morning"));
        assert_eq!(entries[1].kommentar, Some("pair programming"));
        assert_eq!(
            app.cache.get(&date).unwrap().as_ref().unwrap().active_entries()[1].kommentar,
            Some("pair programming")
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn renders_edit_prompt_without_panicking() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        let mut app = test_app(sample_days());
        app.edit_prompt = Some(EditPrompt {
            mode: EditMode::Comment,
            date: NaiveDate::from_ymd_opt(2026, 11, 18).unwrap(),
            path: PathBuf::from("/tmp/zeit-2026-11-18.xml"),
            abteilung: "Planet Express".to_string(),
            konto: "deliveries".to_string(),
            unterkonto: "Space_Route_3026".to_string(),
            nummer: 1,
            kommentar: Some("work".to_string()),
            input: "updated note".to_string(),
            error: Some("sample error".to_string()),
        });
        let backend = TestBackend::new(100, 30);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|frame| app.draw(frame)).unwrap();
    }
}
