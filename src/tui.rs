use std::collections::HashMap;
use std::io;
use std::path::PathBuf;
use std::time::Duration as StdDuration;

use chrono::{Datelike, Duration, IsoWeek, Local, NaiveDate, Utc, Weekday};
use ratatui::crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyEventKind,
    KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::crossterm::execute;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, Borders, Cell, Clear, Paragraph, Row, Table, TableState, Tabs, Wrap,
};
use ratatui::{DefaultTerminal, Frame};

use crate::config::{Config, CsvAccountRecord};
use crate::tracker::{self, FlushReport, Tracker};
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

struct DeletePrompt {
    date: NaiveDate,
    path: PathBuf,
    abteilung: String,
    konto: String,
    unterkonto: String,
    nummer: u32,
    sekunden: i64,
    kommentar: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AddEntryField {
    Date,
    Duration,
    Comment,
}

enum AddEntryStep {
    PickDate {
        input: String,
        error: Option<String>,
    },
    PickAccount {
        filter: String,
        selected: usize,
    },
    EnterDetails {
        record: Box<CsvAccountRecord>,
        date_input: String,
        duration: String,
        comment: String,
        active_field: AddEntryField,
        error: Option<String>,
    },
}

struct AddEntryPrompt {
    temp_account: bool,
    date: NaiveDate,
    path: PathBuf,
    step: AddEntryStep,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SessionCommentKind {
    SaveActive,
    Account { account_index: usize },
}

struct SessionCommentPrompt {
    kind: SessionCommentKind,
    account_label: String,
    input: String,
}

pub struct App {
    days: Vec<(NaiveDate, PathBuf)>,
    cache: HashMap<NaiveDate, Result<SctimeFile, String>>,
    config: Config,
    configured_account_count: usize,
    config_path: Option<PathBuf>,
    catalog: Vec<CsvAccountRecord>,
    sctime_dir: PathBuf,
    tracker: Tracker,
    mode: ViewMode,
    anchor: NaiveDate,
    focus: Focus,
    days_state: TableState,
    entries_state: TableState,
    accounts_state: TableState,
    days_area: Rect,
    entries_area: Rect,
    accounts_area: Rect,
    edit_prompt: Option<EditPrompt>,
    delete_prompt: Option<DeletePrompt>,
    add_prompt: Option<AddEntryPrompt>,
    session_comment_prompt: Option<SessionCommentPrompt>,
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

        let catalog = config.catalog_records().unwrap_or_default();
        let configured_account_count = config.accounts.len();

        let mut app = Self {
            days,
            cache: HashMap::new(),
            config,
            configured_account_count,
            config_path,
            catalog,
            sctime_dir: sctime_dir.clone(),
            tracker: Tracker::new(sctime_dir),
            mode: ViewMode::Month,
            anchor,
            focus: Focus::Days,
            days_state: TableState::default(),
            entries_state: TableState::default(),
            accounts_state,
            days_area: Rect::default(),
            entries_area: Rect::default(),
            accounts_area: Rect::default(),
            edit_prompt: None,
            delete_prompt: None,
            add_prompt: None,
            session_comment_prompt: None,
            status_message: None,
            should_quit: false,
        };
        app.select_last_day_in_period();
        app
    }

    pub fn run(&mut self, terminal: &mut DefaultTerminal) -> io::Result<()> {
        let _mouse = MouseCaptureGuard::enable()?;
        while !self.should_quit {
            terminal.draw(|frame| self.draw(frame))?;
            if event::poll(StdDuration::from_secs(1))? {
                match event::read()? {
                    Event::Key(key) if key.kind == KeyEventKind::Press => self.handle_key(key),
                    Event::Mouse(mouse) => self.handle_mouse(mouse),
                    _ => {}
                }
            }
        }
        Ok(())
    }

    fn handle_mouse(&mut self, mouse: MouseEvent) {
        if self.edit_prompt.is_some()
            || self.delete_prompt.is_some()
            || self.add_prompt.is_some()
            || self.session_comment_prompt.is_some()
        {
            return;
        }

        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                if rect_contains(self.days_area, mouse.column, mouse.row) {
                    self.focus = Focus::Days;
                    let len = self.visible_indices().len();
                    if let Some(row) =
                        clicked_table_row(self.days_area, mouse.row, self.days_state.offset(), len)
                    {
                        self.days_state.select(Some(row));
                        self.reset_entries_selection();
                    }
                } else if rect_contains(self.entries_area, mouse.column, mouse.row) {
                    self.focus = Focus::Entries;
                    let len = self.selected_active_entry_count();
                    if let Some(row) = clicked_table_row(
                        self.entries_area,
                        mouse.row,
                        self.entries_state.offset(),
                        len,
                    ) {
                        self.entries_state.select(Some(row));
                    }
                } else if rect_contains(self.accounts_area, mouse.column, mouse.row) {
                    self.focus = Focus::Accounts;
                    let len = self.config.accounts.len();
                    if let Some(row) = clicked_table_row(
                        self.accounts_area,
                        mouse.row,
                        self.accounts_state.offset(),
                        len,
                    ) {
                        self.accounts_state.select(Some(row));
                    }
                }
            }
            MouseEventKind::ScrollUp => {
                if self.focus_area_at(mouse.column, mouse.row) {
                    self.move_selection(-1);
                }
            }
            MouseEventKind::ScrollDown => {
                if self.focus_area_at(mouse.column, mouse.row) {
                    self.move_selection(1);
                }
            }
            _ => {}
        }
    }

    fn focus_area_at(&mut self, column: u16, row: u16) -> bool {
        if rect_contains(self.days_area, column, row) {
            self.focus = Focus::Days;
            true
        } else if rect_contains(self.entries_area, column, row) {
            self.focus = Focus::Entries;
            true
        } else if rect_contains(self.accounts_area, column, row) {
            self.focus = Focus::Accounts;
            true
        } else {
            false
        }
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
        if self.delete_prompt.is_some() {
            self.handle_delete_prompt_key(key);
            return;
        }
        if self.add_prompt.is_some() {
            self.handle_add_prompt_key(key);
            return;
        }
        if self.session_comment_prompt.is_some() {
            self.handle_session_comment_key(key);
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
            KeyCode::Char('s') => self.open_save_prompt(),
            KeyCode::Char('n') => self.open_add_prompt(self.focus == Focus::Accounts),
            KeyCode::Char('N') if self.focus != Focus::Accounts => {
                self.open_add_for_date_prompt();
            }
            KeyCode::Char('e') => self.open_edit_prompt(EditMode::Time),
            KeyCode::Char('d') | KeyCode::Delete if self.focus == Focus::Entries => {
                self.open_delete_prompt();
            }
            KeyCode::Char('c') => {
                if self.focus == Focus::Accounts {
                    self.open_account_comment_prompt();
                } else {
                    self.open_edit_prompt(EditMode::Comment);
                }
            }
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

    fn open_add_prompt(&mut self, temp_account: bool) {
        if self.catalog.is_empty() {
            self.status_message = Some((
                "No catalog entries in config.toml ([catalog].csv is empty)".to_string(),
                false,
            ));
            return;
        }
        let (date, path) = self
            .selected_day()
            .map(|(d, p)| (d, p.clone()))
            .unwrap_or_else(|| {
                let d = self.anchor;
                (d, self.resolve_day_path(d))
            });
        self.add_prompt = Some(AddEntryPrompt {
            temp_account,
            date,
            path,
            step: AddEntryStep::PickAccount {
                filter: String::new(),
                selected: 0,
            },
        });
    }

    fn open_add_for_date_prompt(&mut self) {
        if self.catalog.is_empty() {
            self.status_message = Some((
                "No catalog entries in config.toml ([catalog].csv is empty)".to_string(),
                false,
            ));
            return;
        }
        let yesterday = Local::now().date_naive() - Duration::days(1);
        let path = self.resolve_day_path(yesterday);
        self.add_prompt = Some(AddEntryPrompt {
            temp_account: false,
            date: yesterday,
            path,
            step: AddEntryStep::PickDate {
                input: yesterday.format("%Y-%m-%d").to_string(),
                error: None,
            },
        });
    }

    fn resolve_day_path(&self, date: NaiveDate) -> PathBuf {
        self.days
            .iter()
            .find(|(d, _)| *d == date)
            .map(|(_, p)| p.clone())
            .unwrap_or_else(|| tracker::resolve_day_xml_path(&self.sctime_dir, date))
    }

    fn filtered_catalog_indices(&self, filter: &str) -> Vec<usize> {
        let needle = filter.trim().to_lowercase();
        self.catalog
            .iter()
            .enumerate()
            .filter(|(_, rec)| {
                if needle.is_empty() {
                    return true;
                }
                rec.bereich.to_lowercase().contains(&needle)
                    || rec.kostenstelle.to_lowercase().contains(&needle)
                    || rec.kontenname.to_lowercase().contains(&needle)
                    || rec.unterkonto.to_lowercase().contains(&needle)
                    || rec.beschreibung.to_lowercase().contains(&needle)
            })
            .map(|(idx, _)| idx)
            .collect()
    }

    fn handle_add_prompt_key(&mut self, key: KeyEvent) {
        let Some(prompt) = &self.add_prompt else {
            return;
        };
        let step_kind = match prompt.step {
            AddEntryStep::PickDate { .. } => 0,
            AddEntryStep::PickAccount { .. } => 1,
            AddEntryStep::EnterDetails { .. } => 2,
        };
        if step_kind == 0 {
            match key.code {
                KeyCode::Esc => {
                    self.add_prompt = None;
                }
                KeyCode::Left => {
                    let today = Local::now().date_naive();
                    if let Some(AddEntryPrompt {
                        date,
                        step: AddEntryStep::PickDate { input, error },
                        ..
                    }) = &mut self.add_prompt
                    {
                        let base = parse_date_input(input, today).unwrap_or(*date);
                        let next = base - Duration::days(1);
                        *date = next;
                        *input = next.format("%Y-%m-%d").to_string();
                        *error = None;
                    }
                }
                KeyCode::Right => {
                    let today = Local::now().date_naive();
                    if let Some(AddEntryPrompt {
                        date,
                        step: AddEntryStep::PickDate { input, error },
                        ..
                    }) = &mut self.add_prompt
                    {
                        let base = parse_date_input(input, today).unwrap_or(*date);
                        let next = base + Duration::days(1);
                        *date = next;
                        *input = next.format("%Y-%m-%d").to_string();
                        *error = None;
                    }
                }
                KeyCode::Backspace => {
                    if let Some(AddEntryPrompt {
                        step: AddEntryStep::PickDate { input, error },
                        ..
                    }) = &mut self.add_prompt
                    {
                        input.pop();
                        *error = None;
                    }
                }
                KeyCode::Enter => {
                    let input = match &self.add_prompt.as_ref().unwrap().step {
                        AddEntryStep::PickDate { input, .. } => input.clone(),
                        _ => unreachable!(),
                    };
                    let today = Local::now().date_naive();
                    match parse_date_input(&input, today) {
                        Ok(parsed_date) => {
                            let path = self.resolve_day_path(parsed_date);
                            if let Some(p) = &mut self.add_prompt {
                                p.date = parsed_date;
                                p.path = path;
                                p.step = AddEntryStep::PickAccount {
                                    filter: String::new(),
                                    selected: 0,
                                };
                            }
                        }
                        Err(msg) => {
                            if let Some(AddEntryPrompt {
                                step: AddEntryStep::PickDate { error, .. },
                                ..
                            }) = &mut self.add_prompt
                            {
                                *error = Some(msg);
                            }
                        }
                    }
                }
                KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                    if let Some(AddEntryPrompt {
                        step: AddEntryStep::PickDate { input, error },
                        ..
                    }) = &mut self.add_prompt
                    {
                        input.push(c);
                        *error = None;
                    }
                }
                _ => {}
            }
        } else if step_kind == 1 {
            match key.code {
                KeyCode::Esc => {
                    self.add_prompt = None;
                }
                KeyCode::Down => {
                    let filter = match &self.add_prompt.as_ref().unwrap().step {
                        AddEntryStep::PickAccount { filter, .. } => filter.clone(),
                        _ => unreachable!(),
                    };
                    let len = self.filtered_catalog_indices(&filter).len();
                    if let Some(AddEntryPrompt {
                        step: AddEntryStep::PickAccount { selected, .. },
                        ..
                    }) = &mut self.add_prompt
                        && len > 0
                    {
                        *selected = (*selected + 1).min(len - 1);
                    }
                }
                KeyCode::Up => {
                    if let Some(AddEntryPrompt {
                        step: AddEntryStep::PickAccount { selected, .. },
                        ..
                    }) = &mut self.add_prompt
                    {
                        *selected = selected.saturating_sub(1);
                    }
                }
                KeyCode::Char('j') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    let filter = match &self.add_prompt.as_ref().unwrap().step {
                        AddEntryStep::PickAccount { filter, .. } => filter.clone(),
                        _ => unreachable!(),
                    };
                    let len = self.filtered_catalog_indices(&filter).len();
                    if let Some(AddEntryPrompt {
                        step: AddEntryStep::PickAccount { selected, .. },
                        ..
                    }) = &mut self.add_prompt
                        && len > 0
                    {
                        *selected = (*selected + 1).min(len - 1);
                    }
                }
                KeyCode::Char('k') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    if let Some(AddEntryPrompt {
                        step: AddEntryStep::PickAccount { selected, .. },
                        ..
                    }) = &mut self.add_prompt
                    {
                        *selected = selected.saturating_sub(1);
                    }
                }
                KeyCode::Enter => {
                    let (temp_account, filter, selected) = {
                        let p = self.add_prompt.as_ref().unwrap();
                        match &p.step {
                            AddEntryStep::PickAccount { filter, selected } => {
                                (p.temp_account, filter.clone(), *selected)
                            }
                            _ => unreachable!(),
                        }
                    };
                    let matches = self.filtered_catalog_indices(&filter);
                    if let Some(&cat_idx) = matches.get(selected) {
                        let record = self.catalog[cat_idx].clone();
                        if temp_account {
                            let acc = record.to_account_config();
                            let name = acc.display_name().to_string();
                            self.config.accounts.push(acc);
                            let new_idx = self.config.accounts.len() - 1;
                            self.accounts_state.select(Some(new_idx));
                            self.focus = Focus::Accounts;
                            self.add_prompt = None;
                            self.status_message = Some((
                                format!("Added temporary account '* {name}' (in memory only)"),
                                false,
                            ));
                            tracing::info!(account = %name, "added temporary account");
                        } else if let Some(p) = &mut self.add_prompt {
                            let date_input = p.date.format("%Y-%m-%d").to_string();
                            p.step = AddEntryStep::EnterDetails {
                                record: Box::new(record),
                                date_input,
                                duration: String::new(),
                                comment: String::new(),
                                active_field: AddEntryField::Duration,
                                error: None,
                            };
                        }
                    }
                }
                KeyCode::Backspace => {
                    if let Some(AddEntryPrompt {
                        step: AddEntryStep::PickAccount { filter, selected },
                        ..
                    }) = &mut self.add_prompt
                    {
                        filter.pop();
                        *selected = 0;
                    }
                }
                KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                    if let Some(AddEntryPrompt {
                        step: AddEntryStep::PickAccount { filter, selected },
                        ..
                    }) = &mut self.add_prompt
                    {
                        filter.push(c);
                        *selected = 0;
                    }
                }
                _ => {}
            }
        } else {
            match key.code {
                KeyCode::Esc => {
                    if let Some(p) = &mut self.add_prompt {
                        p.step = AddEntryStep::PickAccount {
                            filter: String::new(),
                            selected: 0,
                        };
                    }
                }
                KeyCode::Tab | KeyCode::Down => {
                    if let Some(AddEntryPrompt {
                        step:
                            AddEntryStep::EnterDetails {
                                active_field,
                                error,
                                ..
                            },
                        ..
                    }) = &mut self.add_prompt
                    {
                        *active_field = match *active_field {
                            AddEntryField::Date => AddEntryField::Duration,
                            AddEntryField::Duration => AddEntryField::Comment,
                            AddEntryField::Comment => AddEntryField::Date,
                        };
                        *error = None;
                    }
                }
                KeyCode::BackTab | KeyCode::Up => {
                    if let Some(AddEntryPrompt {
                        step:
                            AddEntryStep::EnterDetails {
                                active_field,
                                error,
                                ..
                            },
                        ..
                    }) = &mut self.add_prompt
                    {
                        *active_field = match *active_field {
                            AddEntryField::Date => AddEntryField::Comment,
                            AddEntryField::Duration => AddEntryField::Date,
                            AddEntryField::Comment => AddEntryField::Duration,
                        };
                        *error = None;
                    }
                }
                KeyCode::Backspace => {
                    if let Some(AddEntryPrompt {
                        step:
                            AddEntryStep::EnterDetails {
                                date_input,
                                duration,
                                comment,
                                active_field,
                                error,
                                ..
                            },
                        ..
                    }) = &mut self.add_prompt
                    {
                        match active_field {
                            AddEntryField::Date => {
                                date_input.pop();
                            }
                            AddEntryField::Duration => {
                                duration.pop();
                            }
                            AddEntryField::Comment => {
                                comment.pop();
                            }
                        }
                        *error = None;
                    }
                }
                KeyCode::Enter => {
                    let active_field = match &self.add_prompt.as_ref().unwrap().step {
                        AddEntryStep::EnterDetails { active_field, .. } => *active_field,
                        _ => unreachable!(),
                    };
                    match active_field {
                        AddEntryField::Date => {
                            let date_input = match &self.add_prompt.as_ref().unwrap().step {
                                AddEntryStep::EnterDetails { date_input, .. } => date_input.clone(),
                                _ => unreachable!(),
                            };
                            let today = Local::now().date_naive();
                            match parse_date_input(&date_input, today) {
                                Ok(parsed_date) => {
                                    let path = self.resolve_day_path(parsed_date);
                                    if let Some(AddEntryPrompt {
                                        date,
                                        path: prompt_path,
                                        step:
                                            AddEntryStep::EnterDetails {
                                                date_input,
                                                active_field,
                                                error,
                                                ..
                                            },
                                        ..
                                    }) = &mut self.add_prompt
                                    {
                                        *date = parsed_date;
                                        *prompt_path = path;
                                        *date_input = parsed_date.format("%Y-%m-%d").to_string();
                                        *active_field = AddEntryField::Duration;
                                        *error = None;
                                    }
                                }
                                Err(msg) => {
                                    if let Some(AddEntryPrompt {
                                        step: AddEntryStep::EnterDetails { error, .. },
                                        ..
                                    }) = &mut self.add_prompt
                                    {
                                        *error = Some(msg);
                                    }
                                }
                            }
                        }
                        AddEntryField::Duration => {
                            if let Some(AddEntryPrompt {
                                step:
                                    AddEntryStep::EnterDetails {
                                        duration,
                                        active_field,
                                        error,
                                        ..
                                    },
                                ..
                            }) = &mut self.add_prompt
                            {
                                match parse_duration_delta(duration) {
                                    Ok(secs) if secs > 0 => {
                                        *active_field = AddEntryField::Comment;
                                        *error = None;
                                    }
                                    Ok(_) => {
                                        *error = Some("Duration must be positive".to_string());
                                    }
                                    Err(msg) => {
                                        *error = Some(msg);
                                    }
                                }
                            }
                        }
                        AddEntryField::Comment => {
                            self.submit_add_prompt();
                        }
                    }
                }
                KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                    if let Some(AddEntryPrompt {
                        step:
                            AddEntryStep::EnterDetails {
                                date_input,
                                duration,
                                comment,
                                active_field,
                                error,
                                ..
                            },
                        ..
                    }) = &mut self.add_prompt
                    {
                        match active_field {
                            AddEntryField::Date => date_input.push(c),
                            AddEntryField::Duration => duration.push(c),
                            AddEntryField::Comment => comment.push(c),
                        }
                        *error = None;
                    }
                }
                _ => {}
            }
        }
    }

    fn submit_add_prompt(&mut self) {
        let Some(AddEntryPrompt {
            step:
                AddEntryStep::EnterDetails {
                    record,
                    date_input,
                    duration,
                    comment,
                    ..
                },
            ..
        }) = &self.add_prompt
        else {
            return;
        };

        let today = Local::now().date_naive();
        let date = match parse_date_input(date_input, today) {
            Ok(d) => d,
            Err(msg) => {
                if let Some(AddEntryPrompt {
                    step: AddEntryStep::EnterDetails { error, .. },
                    ..
                }) = &mut self.add_prompt
                {
                    *error = Some(msg);
                }
                return;
            }
        };

        let seconds = match parse_duration_delta(duration) {
            Ok(secs) if secs > 0 => secs,
            Ok(_) => {
                if let Some(AddEntryPrompt {
                    step: AddEntryStep::EnterDetails { error, .. },
                    ..
                }) = &mut self.add_prompt
                {
                    *error = Some("Duration must be positive".to_string());
                }
                return;
            }
            Err(msg) => {
                if let Some(AddEntryPrompt {
                    step: AddEntryStep::EnterDetails { error, .. },
                    ..
                }) = &mut self.add_prompt
                {
                    *error = Some(msg);
                }
                return;
            }
        };

        let path = self.resolve_day_path(date);
        let record = record.clone();
        let comment_trimmed = comment.trim().to_string();
        let comment_opt = (!comment_trimmed.is_empty()).then_some(comment_trimmed.as_str());

        let target = EntryTarget {
            abteilung: &record.bereich,
            konto: &record.kontenname,
            unterkonto: &record.unterkonto,
            nummer: None,
            kommentar: comment_opt,
        };

        match xml::add_entry_seconds(&path, &target, seconds, Utc::now()) {
            Ok(()) => {
                self.add_prompt = None;
                self.upsert_day(date, path.clone());
                let parsed = xml::parse_file(&path).map_err(|e| format!("{e:#}"));
                let new_len = match &parsed {
                    Ok(file) => file.active_entries().len(),
                    Err(_) => 0,
                };
                self.cache.insert(date, parsed);
                self.anchor = date;
                self.select_anchor_or_first();
                self.entries_state.select(new_len.checked_sub(1));
                self.focus = Focus::Entries;

                let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("XML");
                self.status_message = Some((
                    format!(
                        "Added '{}' (+{}) to {file_name}",
                        record.unterkonto,
                        format_duration(seconds),
                    ),
                    false,
                ));
            }
            Err(err) => {
                tracing::error!(
                    path = %path.display(),
                    error = %format!("{err:#}"),
                    "failed to add entry to XML"
                );
                if let Some(AddEntryPrompt {
                    step: AddEntryStep::EnterDetails { error, .. },
                    ..
                }) = &mut self.add_prompt
                {
                    *error = Some(format!("Failed to write XML: {err:#}"));
                }
            }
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

    fn open_delete_prompt(&mut self) {
        let Some((date, path)) = self.selected_day().map(|(d, p)| (d, p.clone())) else {
            self.status_message = Some((
                "Select a parsed day with an entry to delete".to_string(),
                false,
            ));
            return;
        };
        let Some(row_idx) = self.entries_state.selected() else {
            self.status_message = Some(("Select an entry to delete".to_string(), false));
            return;
        };
        let Some(Ok(file)) = self.cache.get(&date) else {
            self.status_message = Some((
                "Select a parsed day with an entry to delete".to_string(),
                false,
            ));
            return;
        };
        let active = file.active_entries();
        let Some(entry) = active.get(row_idx) else {
            self.status_message = Some(("Select an entry to delete".to_string(), false));
            return;
        };
        self.focus = Focus::Entries;
        self.delete_prompt = Some(DeletePrompt {
            date,
            path,
            abteilung: entry.abteilung.to_string(),
            konto: entry.konto.to_string(),
            unterkonto: entry.unterkonto.to_string(),
            nummer: entry.nummer,
            sekunden: entry.sekunden,
            kommentar: entry.kommentar.map(str::to_string),
        });
    }

    fn handle_delete_prompt_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('N') => {
                self.delete_prompt = None;
            }
            KeyCode::Enter | KeyCode::Char('y') | KeyCode::Char('Y') => {
                self.confirm_delete_prompt();
            }
            _ => {}
        }
    }

    fn confirm_delete_prompt(&mut self) {
        let Some(prompt) = self.delete_prompt.take() else {
            return;
        };
        let target = EntryTarget {
            abteilung: &prompt.abteilung,
            konto: &prompt.konto,
            unterkonto: &prompt.unterkonto,
            nummer: Some(prompt.nummer),
            kommentar: prompt.kommentar.as_deref(),
        };
        match xml::delete_entry(&prompt.path, &target, Utc::now()) {
            Ok(()) => {
                let prev_row = self.entries_state.selected().unwrap_or(0);
                let parsed = xml::parse_file(&prompt.path).map_err(|e| format!("{e:#}"));
                let new_len = match &parsed {
                    Ok(file) => file.active_entries().len(),
                    Err(_) => 0,
                };
                self.cache.insert(prompt.date, parsed);
                self.entries_state.select(if new_len == 0 {
                    None
                } else {
                    Some(prev_row.min(new_len - 1))
                });

                let file_name = prompt
                    .path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("XML");
                self.status_message = Some((
                    format!(
                        "Deleted '{} #{}' ({}) from {file_name}",
                        prompt.unterkonto,
                        prompt.nummer,
                        format_duration(prompt.sekunden),
                    ),
                    false,
                ));
            }
            Err(err) => {
                tracing::error!(
                    path = %prompt.path.display(),
                    nummer = prompt.nummer,
                    error = %format!("{err:#}"),
                    "failed to delete entry"
                );
                self.status_message = Some((format!("Failed to delete entry: {err:#}"), true));
            }
        }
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
                tracing::error!(
                    path = %data.path.display(),
                    nummer = data.nummer,
                    error = %format!("{err:#}"),
                    "failed to edit entry comment"
                );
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
                tracing::error!(
                    path = %data.path.display(),
                    nummer = data.nummer,
                    delta_seconds,
                    error = %format!("{err:#}"),
                    "failed to adjust entry duration"
                );
                self.status_message = Some((format!("Failed to edit XML: {err:#}"), true));
            }
        }
    }

    fn request_quit(&mut self) {
        if let Err(err) = self.flush_on_exit() {
            tracing::error!(error = %format!("{err:#}"), "failed to save active session on exit");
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
                    self.status_message =
                        Some(("Stopped tracking (<1s, nothing written)".to_string(), false));
                }
            }
            Err(err) => {
                tracing::error!(error = %format!("{err:#}"), "failed to toggle account session");
                self.status_message = Some((format!("Failed to write XML: {err:#}"), true));
            }
        }
    }

    fn open_save_prompt(&mut self) {
        let Some(active) = self.tracker.active() else {
            self.status_message = Some(("No active session to save".to_string(), false));
            return;
        };
        let label = format!(
            "{} ({} / {} / {})",
            active.account.display_name(),
            active.account.abteilung,
            active.account.konto,
            active.account.unterkonto
        );
        let input = active.account.kommentar.clone().unwrap_or_default();
        self.session_comment_prompt = Some(SessionCommentPrompt {
            kind: SessionCommentKind::SaveActive,
            account_label: label,
            input,
        });
    }

    fn open_account_comment_prompt(&mut self) {
        let Some(idx) = self.accounts_state.selected() else {
            self.status_message =
                Some(("Select an account to edit its comment".to_string(), false));
            return;
        };
        let Some(acc) = self.config.accounts.get(idx) else {
            return;
        };
        let label = format!(
            "{} ({} / {} / {})",
            acc.display_name(),
            acc.abteilung,
            acc.konto,
            acc.unterkonto
        );
        let input = self
            .tracker
            .active()
            .filter(|s| s.account_index == idx)
            .and_then(|s| s.account.kommentar.clone())
            .or_else(|| acc.kommentar.clone())
            .unwrap_or_default();
        self.session_comment_prompt = Some(SessionCommentPrompt {
            kind: SessionCommentKind::Account { account_index: idx },
            account_label: label,
            input,
        });
    }

    fn handle_session_comment_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc => {
                self.session_comment_prompt = None;
            }
            KeyCode::Enter => {
                self.submit_session_comment_prompt(Utc::now());
            }
            KeyCode::Backspace => {
                if let Some(prompt) = &mut self.session_comment_prompt {
                    prompt.input.pop();
                }
            }
            KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                if let Some(prompt) = &mut self.session_comment_prompt {
                    prompt.input.push(c);
                }
            }
            _ => {}
        }
    }

    fn submit_session_comment_prompt(&mut self, now: chrono::DateTime<Utc>) {
        let Some(prompt) = self.session_comment_prompt.take() else {
            return;
        };
        let trimmed = prompt.input.trim().to_string();
        let comment = (!trimmed.is_empty()).then_some(trimmed);

        match prompt.kind {
            SessionCommentKind::SaveActive => {
                if let Some(active) = self.tracker.active() {
                    let idx = active.account_index;
                    if let Some(acc) = self.config.accounts.get_mut(idx) {
                        acc.kommentar = comment.clone();
                    }
                }
                self.tracker.set_active_comment(comment);
                match self.tracker.save(now) {
                    Ok(Some(report)) => self.apply_flush_report(report),
                    Ok(None) => {
                        self.status_message = Some((
                            "Updated session comment (<1s elapsed, nothing written)".to_string(),
                            false,
                        ));
                    }
                    Err(err) => {
                        tracing::error!(error = %format!("{err:#}"), "failed to save active session");
                        self.status_message = Some((format!("Failed to save XML: {err:#}"), true));
                    }
                }
            }
            SessionCommentKind::Account { account_index } => {
                if let Some(acc) = self.config.accounts.get_mut(account_index) {
                    acc.kommentar = comment.clone();
                    let name = acc.display_name().to_string();
                    if self
                        .tracker
                        .active()
                        .is_some_and(|s| s.account_index == account_index)
                    {
                        self.tracker.set_active_comment(comment);
                    }
                    self.status_message = Some((format!("Updated comment for '{name}'"), false));
                }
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
            ViewMode::Year => {
                NaiveDate::from_ymd_opt(self.anchor.year() - 1, 1, 1).unwrap_or(self.anchor)
            }
            ViewMode::Month => shift_month(self.anchor, -1),
            ViewMode::Week => self.anchor - Duration::days(7),
        };
        self.focus = Focus::Days;
        self.select_first_day_in_period();
    }

    fn next_period(&mut self) {
        self.anchor = match self.mode {
            ViewMode::Year => {
                NaiveDate::from_ymd_opt(self.anchor.year() + 1, 1, 1).unwrap_or(self.anchor)
            }
            ViewMode::Month => shift_month(self.anchor, 1),
            ViewMode::Week => self.anchor + Duration::days(7),
        };
        self.focus = Focus::Days;
        self.select_first_day_in_period();
    }

    fn select_first_day_in_period(&mut self) {
        let visible = self.visible_indices();
        self.days_state
            .select(if visible.is_empty() { None } else { Some(0) });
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
        self.entries_state
            .select(if count > 0 { Some(0) } else { None });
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
        let parsed = xml::parse_file(&path).map_err(|e| {
            let msg = format!("{e:#}");
            tracing::error!(path = %path.display(), error = %msg, "failed to parse selected day XML");
            msg
        });
        self.cache.insert(date, parsed);
        self.reset_entries_selection();
    }

    fn period_label(&self) -> String {
        match self.mode {
            ViewMode::Year => format!("{}", self.anchor.year()),
            ViewMode::Month => format!(
                "{} ({})",
                self.anchor.format("%Y-%m"),
                month_name(self.anchor.month())
            ),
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
        let [
            header_area,
            tracker_area,
            days_area,
            detail_area,
            accounts_area,
            footer_area,
        ] = Layout::vertical([
            Constraint::Length(3),
            Constraint::Length(3),
            Constraint::Percentage(38),
            Constraint::Percentage(36),
            Constraint::Percentage(26),
            Constraint::Length(1),
        ])
        .areas(frame.area());

        self.days_area = days_area;
        self.entries_area = detail_area;
        self.accounts_area = accounts_area;

        self.draw_header(frame, header_area);
        self.draw_tracker_bar(frame, tracker_area);
        self.draw_days_table(frame, days_area);
        self.draw_detail_pane(frame, detail_area);
        self.draw_accounts_table(frame, accounts_area);
        self.draw_footer(frame, footer_area);
        if self.edit_prompt.is_some() {
            self.draw_edit_prompt(frame);
        } else if self.delete_prompt.is_some() {
            self.draw_delete_prompt(frame);
        } else if self.add_prompt.is_some() {
            self.draw_add_prompt(frame);
        } else if self.session_comment_prompt.is_some() {
            self.draw_session_comment_prompt(frame);
        }
    }

    fn draw_session_comment_prompt(&self, frame: &mut Frame) {
        let Some(prompt) = &self.session_comment_prompt else {
            return;
        };

        let area = frame.area();
        let width = area.width.min(68);
        let height = area.height.min(7);
        let popup = Rect {
            x: area.x + (area.width.saturating_sub(width)) / 2,
            y: area.y + (area.height.saturating_sub(height)) / 2,
            width,
            height,
        };
        frame.render_widget(Clear, popup);

        let (title, hint, confirm_label) = match prompt.kind {
            SessionCommentKind::SaveActive => (
                " Save Active Session ",
                "Edit the comment before saving (or leave blank to clear)",
                "Save",
            ),
            SessionCommentKind::Account { .. } => (
                " Set Account Comment ",
                "Used when saving, switching, or exiting (not saved to config.toml)",
                "Apply",
            ),
        };

        let lines = vec![
            Line::from(vec![
                Span::styled("Account: ", Style::default().fg(Color::DarkGray)),
                Span::styled(
                    prompt.account_label.as_str(),
                    Style::default()
                        .fg(Color::White)
                        .add_modifier(Modifier::BOLD),
                ),
            ]),
            Line::from(vec![
                Span::styled("Comment: ", Style::default().fg(Color::Yellow)),
                Span::raw(&prompt.input),
                Span::styled("_", Style::default().fg(Color::Yellow)),
            ]),
            Line::from(Span::styled(hint, Style::default().fg(Color::DarkGray))),
            Line::from(vec![
                Span::styled("Enter", Style::default().fg(Color::Green)),
                Span::raw(format!(": {confirm_label}   ")),
                Span::styled("Esc", Style::default().fg(Color::Yellow)),
                Span::raw(": Cancel"),
            ]),
        ];

        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(Color::Yellow))
            .title(title);
        frame.render_widget(Paragraph::new(lines).block(block), popup);
    }

    fn draw_add_prompt(&self, frame: &mut Frame) {
        let Some(prompt) = &self.add_prompt else {
            return;
        };

        let area = frame.area();
        match &prompt.step {
            AddEntryStep::PickDate { input, error } => {
                let width = area.width.min(68);
                let height = area.height.min(if error.is_some() { 7 } else { 6 });
                let popup = Rect {
                    x: area.x + (area.width.saturating_sub(width)) / 2,
                    y: area.y + (area.height.saturating_sub(height)) / 2,
                    width,
                    height,
                };
                frame.render_widget(Clear, popup);

                let mut lines = vec![
                    Line::from(vec![
                        Span::styled(
                            "Date: ",
                            Style::default()
                                .fg(Color::Yellow)
                                .add_modifier(Modifier::BOLD),
                        ),
                        Span::raw(input),
                        Span::styled("_", Style::default().fg(Color::Yellow)),
                    ]),
                    Line::from(Span::styled(
                        "Examples: YYYY-MM-DD, DD.MM.YYYY, yesterday, today, -2d (←/→ ±1d)",
                        Style::default().fg(Color::DarkGray),
                    )),
                    Line::from(vec![
                        Span::styled("←/→", Style::default().fg(Color::Yellow)),
                        Span::raw(": ±1 day   "),
                        Span::styled("Enter", Style::default().fg(Color::Green)),
                        Span::raw(": Next   "),
                        Span::styled("Esc", Style::default().fg(Color::Yellow)),
                        Span::raw(": Cancel"),
                    ]),
                ];

                if let Some(err) = error {
                    lines.push(Line::from(Span::styled(
                        err.clone(),
                        Style::default().fg(Color::Red),
                    )));
                }

                let block = Block::default()
                    .borders(Borders::ALL)
                    .border_style(Style::default().fg(Color::Yellow))
                    .title(" Add Entry for Date ");
                frame.render_widget(Paragraph::new(lines).block(block), popup);
            }
            AddEntryStep::PickAccount { filter, selected } => {
                let width = area.width.min(92);
                let height = area.height.min(18);
                let popup = Rect {
                    x: area.x + (area.width.saturating_sub(width)) / 2,
                    y: area.y + (area.height.saturating_sub(height)) / 2,
                    width,
                    height,
                };
                frame.render_widget(Clear, popup);

                let matches = self.filtered_catalog_indices(filter);
                let title = if prompt.temp_account {
                    format!(
                        " Add Temporary Account from Catalog ({}/{} matches) ",
                        matches.len(),
                        self.catalog.len()
                    )
                } else {
                    format!(
                        " Add Entry from Catalog — {} ({}/{} matches) ",
                        prompt.date.format("%Y-%m-%d"),
                        matches.len(),
                        self.catalog.len()
                    )
                };
                let outer = Block::default()
                    .borders(Borders::ALL)
                    .border_style(Style::default().fg(Color::Yellow))
                    .title(title);
                let inner = outer.inner(popup);
                frame.render_widget(outer, popup);

                let [filter_area, list_area, hint_area] = Layout::vertical([
                    Constraint::Length(1),
                    Constraint::Min(3),
                    Constraint::Length(1),
                ])
                .areas(inner);

                let filter_line = Line::from(vec![
                    Span::styled("Filter: ", Style::default().fg(Color::Yellow)),
                    Span::raw(filter),
                    Span::styled("_", Style::default().fg(Color::Yellow)),
                ]);
                frame.render_widget(Paragraph::new(filter_line), filter_area);

                if matches.is_empty() {
                    frame.render_widget(
                        Paragraph::new("No matching catalog accounts.")
                            .style(Style::default().fg(Color::DarkGray)),
                        list_area,
                    );
                } else {
                    let header = Row::new(vec![
                        "Bereich",
                        "KSt",
                        "Konto",
                        "Unterkonto",
                        "Beschreibung",
                    ])
                    .style(
                        Style::default()
                            .fg(Color::Yellow)
                            .add_modifier(Modifier::BOLD),
                    );
                    let rows: Vec<Row> = matches
                        .iter()
                        .map(|&idx| {
                            let rec = &self.catalog[idx];
                            Row::new(vec![
                                Cell::from(rec.bereich.as_str()),
                                Cell::from(rec.kostenstelle.as_str()),
                                Cell::from(rec.kontenname.as_str()),
                                Cell::from(rec.unterkonto.as_str()),
                                Cell::from(rec.beschreibung.as_str()),
                            ])
                        })
                        .collect();
                    let widths = [
                        Constraint::Percentage(18),
                        Constraint::Length(10),
                        Constraint::Percentage(20),
                        Constraint::Percentage(24),
                        Constraint::Min(15),
                    ];
                    let table = Table::new(rows, widths)
                        .header(header)
                        .row_highlight_style(
                            Style::default()
                                .bg(Color::DarkGray)
                                .add_modifier(Modifier::BOLD),
                        )
                        .highlight_symbol("> ");
                    let mut state = TableState::default();
                    state.select(Some((*selected).min(matches.len() - 1)));
                    frame.render_stateful_widget(table, list_area, &mut state);
                }

                let hint = Line::from(vec![
                    Span::styled("Type", Style::default().fg(Color::Yellow)),
                    Span::raw(": Filter  "),
                    Span::styled("↑/↓", Style::default().fg(Color::Yellow)),
                    Span::raw(": Select  "),
                    Span::styled("Enter", Style::default().fg(Color::Green)),
                    Span::raw(": Choose  "),
                    Span::styled("Esc", Style::default().fg(Color::Yellow)),
                    Span::raw(": Cancel"),
                ]);
                frame.render_widget(Paragraph::new(hint), hint_area);
            }
            AddEntryStep::EnterDetails {
                record,
                date_input,
                duration,
                comment,
                active_field,
                error,
            } => {
                let width = area.width.min(68);
                let height = area.height.min(if error.is_some() { 10 } else { 9 });
                let popup = Rect {
                    x: area.x + (area.width.saturating_sub(width)) / 2,
                    y: area.y + (area.height.saturating_sub(height)) / 2,
                    width,
                    height,
                };
                frame.render_widget(Clear, popup);

                let active_style = Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD);
                let inactive_style = Style::default().fg(Color::DarkGray);

                let date_cursor = if *active_field == AddEntryField::Date { "_" } else { "" };
                let dur_cursor = if *active_field == AddEntryField::Duration { "_" } else { "" };
                let com_cursor = if *active_field == AddEntryField::Comment { "_" } else { "" };
                let date_style = if *active_field == AddEntryField::Date {
                    active_style
                } else {
                    inactive_style
                };
                let dur_style = if *active_field == AddEntryField::Duration {
                    active_style
                } else {
                    inactive_style
                };
                let com_style = if *active_field == AddEntryField::Comment {
                    active_style
                } else {
                    inactive_style
                };

                let mut lines = vec![
                    Line::from(vec![
                        Span::styled("Account:  ", Style::default().fg(Color::DarkGray)),
                        Span::styled(
                            format!(
                                "{} / {} / {} (KSt {})",
                                record.bereich,
                                record.kontenname,
                                record.unterkonto,
                                record.kostenstelle
                            ),
                            Style::default()
                                .fg(Color::White)
                                .add_modifier(Modifier::BOLD),
                        ),
                    ]),
                    Line::from(vec![
                        Span::styled("Date:     ", date_style),
                        Span::raw(date_input),
                        Span::styled(date_cursor, Style::default().fg(Color::Yellow)),
                    ]),
                    Line::from(vec![
                        Span::styled("Duration: ", dur_style),
                        Span::raw(duration),
                        Span::styled(dur_cursor, Style::default().fg(Color::Yellow)),
                    ]),
                    Line::from(vec![
                        Span::styled("Comment:  ", com_style),
                        Span::raw(comment),
                        Span::styled(com_cursor, Style::default().fg(Color::Yellow)),
                    ]),
                    Line::from(Span::styled(
                        "Date: YYYY-MM-DD, yesterday, -2d  |  Duration: 30m, 1h 15m, 1:30",
                        Style::default().fg(Color::DarkGray),
                    )),
                    Line::from(vec![
                        Span::styled("Tab", Style::default().fg(Color::Yellow)),
                        Span::raw(": Switch field  "),
                        Span::styled("Enter", Style::default().fg(Color::Green)),
                        Span::raw(": Next/Save  "),
                        Span::styled("Esc", Style::default().fg(Color::Yellow)),
                        Span::raw(": Back"),
                    ]),
                ];

                if let Some(err) = error {
                    lines.push(Line::from(Span::styled(
                        err.clone(),
                        Style::default().fg(Color::Red),
                    )));
                }

                let block = Block::default()
                    .borders(Borders::ALL)
                    .border_style(Style::default().fg(Color::Yellow))
                    .title(format!(" New Entry — {} ", prompt.date.format("%Y-%m-%d")));
                frame.render_widget(Paragraph::new(lines).block(block), popup);
            }
        }
    }

    fn draw_delete_prompt(&self, frame: &mut Frame) {
        let Some(prompt) = &self.delete_prompt else {
            return;
        };

        let area = frame.area();
        let width = area.width.min(64);
        let height = area
            .height
            .min(if prompt.kommentar.is_some() { 8 } else { 7 });
        let popup = Rect {
            x: area.x + (area.width.saturating_sub(width)) / 2,
            y: area.y + (area.height.saturating_sub(height)) / 2,
            width,
            height,
        };

        frame.render_widget(Clear, popup);

        let mut lines = vec![
            Line::from(Span::styled(
                "Delete this entry from XML?",
                Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
            )),
            Line::from(vec![
                Span::styled("Entry: ", Style::default().fg(Color::DarkGray)),
                Span::styled(
                    format!(
                        "{} / {} / {} (#{})",
                        prompt.abteilung, prompt.konto, prompt.unterkonto, prompt.nummer
                    ),
                    Style::default()
                        .fg(Color::White)
                        .add_modifier(Modifier::BOLD),
                ),
            ]),
            Line::from(vec![
                Span::styled("Time:  ", Style::default().fg(Color::DarkGray)),
                Span::raw(format_duration(prompt.sekunden)),
            ]),
        ];

        if let Some(comment) = &prompt.kommentar {
            lines.push(Line::from(vec![
                Span::styled("Note:  ", Style::default().fg(Color::DarkGray)),
                Span::raw(comment.as_str()),
            ]));
        }

        lines.push(Line::from(vec![
            Span::styled("Enter/y", Style::default().fg(Color::Red)),
            Span::raw(": Delete   "),
            Span::styled("Esc/n", Style::default().fg(Color::Yellow)),
            Span::raw(": Cancel"),
        ]));

        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(Color::Red))
            .title(format!(
                " Delete Entry — {} ",
                prompt.date.format("%Y-%m-%d")
            ));
        frame.render_widget(Paragraph::new(lines).block(block), popup);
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
                    Style::default()
                        .fg(Color::White)
                        .add_modifier(Modifier::BOLD),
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
            if let Some(comment) = session
                .account
                .kommentar
                .as_deref()
                .filter(|c| !c.is_empty())
            {
                spans.push(Span::styled(
                    format!(" [{comment}]"),
                    Style::default().fg(Color::Yellow),
                ));
            }
            spans.push(Span::raw(format!(
                "  |  started {}  |  elapsed {}",
                started_local.format("%H:%M:%S"),
                format_hms(elapsed),
            )));
        } else {
            spans.push(Span::styled(
                " ○ Idle",
                Style::default().fg(Color::DarkGray),
            ));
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

        let header = Row::new(vec![
            "#",
            "Account",
            "Abteilung",
            "Konto",
            "Unterkonto",
            "Kommentar",
            "Status",
        ])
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

                let comment = if active_idx == Some(idx) {
                    self.tracker
                        .active()
                        .and_then(|s| s.account.kommentar.as_deref())
                        .unwrap_or_default()
                } else {
                    acc.kommentar.as_deref().unwrap_or_default()
                };

                let account_label = if idx >= self.configured_account_count {
                    format!("* {}", acc.display_name())
                } else {
                    acc.display_name().to_string()
                };

                Row::new(vec![
                    Cell::from((idx + 1).to_string()),
                    Cell::from(account_label),
                    Cell::from(acc.abteilung.clone()),
                    Cell::from(acc.konto.clone()),
                    Cell::from(acc.unterkonto.clone()),
                    Cell::from(comment.to_string()),
                    Cell::from(status).style(status_style),
                ])
            })
            .collect();

        let widths = [
            Constraint::Length(3),
            Constraint::Percentage(14),
            Constraint::Percentage(15),
            Constraint::Percentage(15),
            Constraint::Percentage(20),
            Constraint::Percentage(20),
            Constraint::Min(15),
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

        let header = Row::new(vec![
            "Date", "Day", "Status", "Entries", "Total", "Billable", "File",
        ])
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
                let msg = Paragraph::new(format!("Press Enter to parse {file_name}."))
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
                    let msg =
                        Paragraph::new("Parsed OK — no booked time or comments for this day.")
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

    fn footer_line(&self) -> Line<'static> {
        let key = |s: &'static str| Span::styled(s, Style::default().fg(Color::Yellow));
        let lbl = |s: &'static str| Span::raw(s);
        let focus_tag = |s: &'static str| {
            Span::styled(
                s,
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            )
        };

        let mut spans = match self.focus {
            Focus::Days => vec![
                focus_tag(" [Days] "),
                key("1/2/3"),
                lbl(": Y/M/W  "),
                key("h/l ←/→"),
                lbl(": Period  "),
                key("j/k ↑/↓"),
                lbl(": Move  "),
                key("Enter"),
                lbl(": Parse  "),
                key("r"),
                lbl(": Reload  "),
                key("n"),
                lbl(": New  "),
                key("N"),
                lbl(": Date  "),
                key("a"),
                lbl(": Accounts  "),
                key("s"),
                lbl(": Save  "),
            ],
            Focus::Entries => vec![
                focus_tag(" [Entries] "),
                key("j/k ↑/↓"),
                lbl(": Move  "),
                key("e"),
                lbl(": Time  "),
                key("c"),
                lbl(": Note  "),
                key("d"),
                lbl(": Del  "),
                key("+/-"),
                lbl(": ±15m  "),
                key("n"),
                lbl(": New  "),
                key("N"),
                lbl(": Date  "),
                key("r"),
                lbl(": Reload  "),
                key("a"),
                lbl(": Accounts  "),
                key("s"),
                lbl(": Save  "),
            ],
            Focus::Accounts => vec![
                focus_tag(" [Accounts] "),
                key("j/k ↑/↓"),
                lbl(": Move  "),
                key("Enter"),
                lbl(": Start/Stop  "),
                key("c"),
                lbl(": Note  "),
                key("n"),
                lbl(": Temp acc  "),
                key("s"),
                lbl(": Save  "),
                key("1/2/3"),
                lbl(": Y/M/W  "),
            ],
        };

        spans.push(key("Tab"));
        spans.push(lbl(": Focus  "));
        spans.push(key("q"));
        spans.push(lbl(": Quit"));

        Line::from(spans)
    }

    fn draw_footer(&self, frame: &mut Frame, area: Rect) {
        frame.render_widget(Paragraph::new(self.footer_line()), area);
    }
}

struct MouseCaptureGuard;

impl MouseCaptureGuard {
    fn enable() -> io::Result<Self> {
        execute!(io::stdout(), EnableMouseCapture)?;
        Ok(Self)
    }
}

impl Drop for MouseCaptureGuard {
    fn drop(&mut self) {
        let _ = execute!(io::stdout(), DisableMouseCapture);
    }
}

fn rect_contains(rect: Rect, col: u16, row: u16) -> bool {
    col >= rect.x
        && col < rect.x.saturating_add(rect.width)
        && row >= rect.y
        && row < rect.y.saturating_add(rect.height)
}

fn clicked_table_row(area: Rect, row: u16, offset: usize, len: usize) -> Option<usize> {
    let data_start = area.y.saturating_add(2);
    let data_end = area.y.saturating_add(area.height.saturating_sub(1));
    if row < data_start || row >= data_end {
        return None;
    }
    let idx = offset + (row - data_start) as usize;
    (idx < len).then_some(idx)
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

/// Parse a user-entered date string: `YYYY-MM-DD`, `DD.MM.YYYY`, `today`,
/// `yesterday`, or a day offset relative to `today` like `-1d`, `-3d`, `-1`, `+1d`.
pub fn parse_date_input(input: &str, today: NaiveDate) -> Result<NaiveDate, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err("Enter a date (YYYY-MM-DD, yesterday, or -Nd)".to_string());
    }

    let lower = trimmed.to_ascii_lowercase();
    if lower == "today" {
        return Ok(today);
    }
    if lower == "yesterday" {
        return Ok(today - Duration::days(1));
    }

    if let Some(rest) = lower
        .strip_prefix('-')
        .or_else(|| lower.strip_prefix('+'))
    {
        let sign = if lower.starts_with('-') { -1i64 } else { 1i64 };
        let num_str = rest.strip_suffix('d').unwrap_or(rest).trim();
        if !num_str.is_empty() && num_str.chars().all(|c| c.is_ascii_digit()) {
            let days = num_str
                .parse::<i64>()
                .map_err(|_| format!("Invalid day offset '{trimmed}'"))?;
            return Ok(today + Duration::days(sign * days));
        }
    }

    if let Ok(date) = NaiveDate::parse_from_str(trimmed, "%Y-%m-%d") {
        return Ok(date);
    }
    if let Ok(date) = NaiveDate::parse_from_str(trimmed, "%d.%m.%Y") {
        return Ok(date);
    }

    Err("Use YYYY-MM-DD, DD.MM.YYYY, yesterday, or -Nd (e.g. -2d)".to_string())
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
            .map(|p| {
                p.parse::<i64>()
                    .map_err(|_| format!("Invalid number '{p}'"))
            })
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
        App::new(
            days,
            Config::default(),
            None,
            PathBuf::from("/tmp/bender_unused"),
        )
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
        assert_eq!(
            app.selected_day().unwrap().0,
            NaiveDate::from_ymd_opt(2026, 11, 20).unwrap()
        );

        app.set_mode(ViewMode::Year);
        assert_eq!(app.visible_indices(), vec![1, 2, 3]);
        assert_eq!(
            app.selected_day().unwrap().0,
            NaiveDate::from_ymd_opt(2026, 11, 20).unwrap()
        );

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
        assert_eq!(
            shift_month(dec, 1),
            NaiveDate::from_ymd_opt(2026, 1, 1).unwrap()
        );
        let jan = NaiveDate::from_ymd_opt(2026, 1, 15).unwrap();
        assert_eq!(
            shift_month(jan, -1),
            NaiveDate::from_ymd_opt(2025, 12, 1).unwrap()
        );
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
        assert_eq!(
            app.cache
                .get(&date)
                .unwrap()
                .as_ref()
                .unwrap()
                .total_seconds(),
            4500
        );

        app.open_edit_prompt(EditMode::Time);
        assert!(app.edit_prompt.is_some());
        if let Some(p) = &mut app.edit_prompt {
            p.input = "-1h".to_string();
        }
        app.submit_edit_prompt();
        assert!(app.edit_prompt.is_none());
        let parsed2 = xml::parse_file(&file).unwrap();
        assert_eq!(parsed2.total_seconds(), 900);
        assert_eq!(
            app.cache
                .get(&date)
                .unwrap()
                .as_ref()
                .unwrap()
                .total_seconds(),
            900
        );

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
        assert_eq!(app.edit_prompt.as_ref().unwrap().input, "afternoon");
        if let Some(p) = &mut app.edit_prompt {
            p.input = "pair programming".to_string();
        }
        app.submit_edit_prompt();

        let parsed = xml::parse_file(&file).unwrap();
        let entries = parsed.active_entries();
        assert_eq!(entries[0].kommentar, Some("morning"));
        assert_eq!(entries[1].kommentar, Some("pair programming"));
        assert_eq!(
            app.cache
                .get(&date)
                .unwrap()
                .as_ref()
                .unwrap()
                .active_entries()[1]
                .kommentar,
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

    #[test]
    fn adds_entry_from_catalog_to_old_day() {
        let dir = std::env::temp_dir().join("bender_tui_catalog_add_test");
        let _ = std::fs::remove_dir_all(&dir);
        let year_dir = dir.join("2025");
        std::fs::create_dir_all(&year_dir).unwrap();
        let file = year_dir.join("zeit-2025-05-10.xml");
        std::fs::write(
            &file,
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE settings>
<sctime>
 <abteilung name="Planet Express">
  <konto name="deliveries">
   <unterkonto name="Space_Route_3026">
    <eintrag nummer="0" sekunden="3600" abzurechnende_sekunden="3600" kommentar="old work"/>
   </unterkonto>
  </konto>
 </abteilung>
 <punchclock/>
</sctime>"#,
        )
        .unwrap();

        let cfg: Config = toml::from_str(
            r#"
[catalog]
csv = '''
Bereich;Kostenstelle;Kontenname;Verantwortlicher fuers Konto;stellvertretender Verantwortlicher fuers Konto;abgerechnet bis;keine Eintraege vor;Name des Unterkontos;Verantwortlicher fuers Unterkonto;stellvertretender Verantwortlicher fuers Unterkonto;TAV-Kategorie;Beschreibung
Planet Express;4711;robot-bending;Fry;Leela;;;Girder_Bending_3026;Fry;;Intern;Girder bending work
MomCorp;4712;slurm-corp;Farnsworth;Hermes;;;Slurm_Factory;Farnsworth;;Projekt;Slurm plant
'''
"#,
        )
        .unwrap();

        let date = NaiveDate::from_ymd_opt(2025, 5, 10).unwrap();
        let mut app = App::new(vec![(date, file.clone())], cfg, None, dir.clone());
        assert_eq!(app.filtered_catalog_indices("4712").len(), 1);
        assert_eq!(app.filtered_catalog_indices("girder").len(), 1);

        app.open_add_prompt(false);
        assert!(matches!(
            app.add_prompt.as_ref().unwrap().step,
            AddEntryStep::PickAccount { .. }
        ));

        // Filter to "4712" (MomCorp / slurm-corp / Slurm_Factory), choose it, enter 1h 30m + comment
        for c in "4712".chars() {
            app.handle_add_prompt_key(KeyEvent::from(KeyCode::Char(c)));
        }
        app.handle_add_prompt_key(KeyEvent::from(KeyCode::Enter));
        for c in "1h 30m".chars() {
            app.handle_add_prompt_key(KeyEvent::from(KeyCode::Char(c)));
        }
        app.handle_add_prompt_key(KeyEvent::from(KeyCode::Enter));
        for c in "cluster setup".chars() {
            app.handle_add_prompt_key(KeyEvent::from(KeyCode::Char(c)));
        }
        app.handle_add_prompt_key(KeyEvent::from(KeyCode::Enter));

        assert!(app.add_prompt.is_none());
        let parsed = xml::parse_file(&file).unwrap();
        assert_eq!(parsed.active_entries().len(), 2);
        assert_eq!(parsed.total_seconds(), 3600 + 5400);
        let added = parsed
            .active_entries()
            .into_iter()
            .find(|e| e.unterkonto == "Slurm_Factory")
            .unwrap();
        assert_eq!(added.abteilung, "MomCorp");
        assert_eq!(added.konto, "slurm-corp");
        assert_eq!(added.sekunden, 5400);
        assert_eq!(added.kommentar, Some("cluster setup"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn renders_add_prompt_steps_without_panicking() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        let cfg: Config = toml::from_str(
            r#"
[catalog]
csv = '''
Bereich;Kostenstelle;Kontenname;Verantwortlicher fuers Konto;stellvertretender Verantwortlicher fuers Konto;abgerechnet bis;keine Eintraege vor;Name des Unterkontos;Verantwortlicher fuers Unterkonto;stellvertretender Verantwortlicher fuers Unterkonto;TAV-Kategorie;Beschreibung
Planet Express;4711;robot-bending;Fry;Leela;;;Girder_Bending_3026;Fry;;Intern;Girder bending
'''
"#,
        )
        .unwrap();

        let mut app = App::new(
            sample_days(),
            cfg,
            None,
            PathBuf::from("/tmp/bender_unused"),
        );
        let backend = TestBackend::new(100, 30);
        let mut terminal = Terminal::new(backend).unwrap();

        app.open_add_prompt(false);
        terminal.draw(|frame| app.draw(frame)).unwrap();

        app.handle_add_prompt_key(KeyEvent::from(KeyCode::Enter));
        terminal.draw(|frame| app.draw(frame)).unwrap();
    }

    #[test]
    fn edits_comment_before_saving_active_session() {
        use chrono::DateTime;

        let dir = std::env::temp_dir().join("bender_tui_save_comment_test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let cfg: Config = toml::from_str(
            r#"
[[accounts]]
name = "Bending"
abteilung = "Planet Express"
konto = "robot-bending"
unterkonto = "Girder_Bending_3026"
kommentar = "default note"
"#,
        )
        .unwrap();

        let mut app = App::new(Vec::new(), cfg, None, dir.clone());
        let t0 = DateTime::parse_from_rfc3339("2026-12-22T09:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let t1 = t0 + Duration::seconds(1200);

        let acc = app.config.accounts[0].clone();
        app.tracker.toggle_or_switch(0, acc, t0).unwrap();

        app.open_save_prompt();
        assert_eq!(
            app.session_comment_prompt.as_ref().unwrap().input,
            "default note"
        );
        if let Some(p) = &mut app.session_comment_prompt {
            p.input = "implemented comment prompt".to_string();
        }
        app.submit_session_comment_prompt(t1);

        assert!(app.session_comment_prompt.is_none());
        assert!(app.tracker.active().is_some());
        assert_eq!(
            app.tracker.active().unwrap().account.kommentar.as_deref(),
            Some("implemented comment prompt")
        );
        assert_eq!(
            app.config.accounts[0].kommentar.as_deref(),
            Some("implemented comment prompt")
        );

        let local_date = t0.with_timezone(&Local).date_naive();
        let path = tracker::resolve_day_xml_path(&dir, local_date);
        let parsed = xml::parse_file(&path).unwrap();
        assert_eq!(parsed.total_seconds(), 1200);
        assert_eq!(
            parsed.active_entries()[0].kommentar,
            Some("implemented comment prompt")
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn renders_session_comment_prompt_without_panicking() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        let mut app = test_app(sample_days());
        app.session_comment_prompt = Some(SessionCommentPrompt {
            kind: SessionCommentKind::SaveActive,
            account_label: "Bending (Planet Express / robot-bending / Girder_Bending_3026)"
                .to_string(),
            input: "working on tests".to_string(),
        });
        let backend = TestBackend::new(100, 30);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|frame| app.draw(frame)).unwrap();
    }

    #[test]
    fn adds_temporary_account_from_catalog_in_memory_and_tracks_it() {
        let cfg: Config = toml::from_str(
            r#"
[[accounts]]
name = "Bending"
abteilung = "Planet Express"
konto = "robot-bending"
unterkonto = "Girder_Bending_3026"

[catalog]
csv = '''
Bereich;Kostenstelle;Kontenname;Verantwortlicher fuers Konto;stellvertretender Verantwortlicher fuers Konto;abgerechnet bis;keine Eintraege vor;Name des Unterkontos;Verantwortlicher fuers Unterkonto;stellvertretender Verantwortlicher fuers Unterkonto;TAV-Kategorie;Beschreibung
MomCorp;4712;slurm-corp;Farnsworth;Hermes;;;Slurm_Factory;Farnsworth;;Projekt;Slurm plant
'''
"#,
        )
        .unwrap();

        let mut app = App::new(Vec::new(), cfg, None, PathBuf::from("/tmp/bender_unused"));
        assert_eq!(app.configured_account_count, 1);
        assert_eq!(app.config.accounts.len(), 1);

        app.focus = Focus::Accounts;
        app.open_add_prompt(true);
        app.handle_add_prompt_key(KeyEvent::from(KeyCode::Enter));

        assert!(app.add_prompt.is_none());
        assert_eq!(app.configured_account_count, 1);
        assert_eq!(app.config.accounts.len(), 2);
        assert_eq!(app.accounts_state.selected(), Some(1));
        assert_eq!(app.config.accounts[1].unterkonto, "Slurm_Factory");

        app.toggle_selected_account();
        assert_eq!(app.tracker.active().unwrap().account_index, 1);
        assert_eq!(
            app.tracker.active().unwrap().account.unterkonto,
            "Slurm_Factory"
        );
    }

    #[test]
    fn deletes_selected_entry_and_refreshes_cache() {
        let dir = std::env::temp_dir().join("bender_tui_delete_test");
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
    <eintrag nummer="0" sekunden="3600" abzurechnende_sekunden="3600" kommentar="first"/>
    <eintrag nummer="1" sekunden="1800" abzurechnende_sekunden="1800" kommentar="second"/>
   </unterkonto>
  </konto>
 </abteilung>
</sctime>"#,
        )
        .unwrap();

        let date = NaiveDate::from_ymd_opt(2026, 12, 22).unwrap();
        let mut app = test_app(vec![(date, file.clone())]);
        app.parse_selected(false);
        app.focus = Focus::Entries;
        app.entries_state.select(Some(1));

        // Cancel first with 'n'
        app.handle_key(KeyEvent::from(KeyCode::Char('d')));
        assert!(app.delete_prompt.is_some());
        app.handle_key(KeyEvent::from(KeyCode::Char('n')));
        assert!(app.delete_prompt.is_none());
        assert_eq!(xml::parse_file(&file).unwrap().active_entries().len(), 2);

        // Confirm delete with Enter
        app.handle_key(KeyEvent::from(KeyCode::Char('d')));
        assert!(app.delete_prompt.is_some());
        app.handle_key(KeyEvent::from(KeyCode::Enter));
        assert!(app.delete_prompt.is_none());

        let parsed = xml::parse_file(&file).unwrap();
        assert_eq!(parsed.active_entries().len(), 1);
        assert_eq!(parsed.active_entries()[0].nummer, 0);
        assert_eq!(
            app.cache
                .get(&date)
                .unwrap()
                .as_ref()
                .unwrap()
                .active_entries()
                .len(),
            1
        );
        assert_eq!(app.entries_state.selected(), Some(0));

        // Delete remaining entry
        app.handle_key(KeyEvent::from(KeyCode::Char('d')));
        app.handle_key(KeyEvent::from(KeyCode::Char('y')));
        assert!(xml::parse_file(&file).unwrap().active_entries().is_empty());
        assert_eq!(app.entries_state.selected(), None);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn renders_delete_prompt_without_panicking() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        let mut app = test_app(sample_days());
        app.delete_prompt = Some(DeletePrompt {
            date: NaiveDate::from_ymd_opt(2026, 12, 22).unwrap(),
            path: PathBuf::from("/tmp/zeit-2026-12-22.xml"),
            abteilung: "Planet Express".to_string(),
            konto: "deliveries".to_string(),
            unterkonto: "Space_Route_3026".to_string(),
            nummer: 1,
            sekunden: 1800,
            kommentar: Some("work to delete".to_string()),
        });
        let backend = TestBackend::new(100, 30);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|frame| app.draw(frame)).unwrap();
    }

    #[test]
    fn shows_context_relevant_footer_for_each_focus() {
        let mut app = test_app(sample_days());

        app.focus = Focus::Days;
        let days_footer: String = app
            .footer_line()
            .spans
            .iter()
            .map(|s| s.content.as_ref())
            .collect();
        assert!(days_footer.contains("[Days]"));
        assert!(days_footer.contains("Enter: Parse"));
        assert!(!days_footer.contains("Del"));
        assert!(!days_footer.contains("+/-"));

        app.focus = Focus::Entries;
        let entries_footer: String = app
            .footer_line()
            .spans
            .iter()
            .map(|s| s.content.as_ref())
            .collect();
        assert!(entries_footer.contains("[Entries]"));
        assert!(entries_footer.contains("d: Del"));
        assert!(entries_footer.contains("+/-"));

        app.focus = Focus::Accounts;
        let accounts_footer: String = app
            .footer_line()
            .spans
            .iter()
            .map(|s| s.content.as_ref())
            .collect();
        assert!(accounts_footer.contains("[Accounts]"));
        assert!(accounts_footer.contains("Start/Stop"));
        assert!(!accounts_footer.contains("Del"));
        assert!(!accounts_footer.contains("+/-"));
    }

    #[test]
    fn mouse_clicks_switch_focus_and_select_rows() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        let mut app = test_app(sample_days());
        let backend = TestBackend::new(100, 30);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|frame| app.draw(frame)).unwrap();

        let click = |column: u16, row: u16| MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        };

        // Click inside Entries pane
        let entries_area = app.entries_area;
        app.handle_mouse(click(entries_area.x + 1, entries_area.y + 1));
        assert_eq!(app.focus, Focus::Entries);

        // Click inside Accounts pane
        let accounts_area = app.accounts_area;
        app.handle_mouse(click(accounts_area.x + 1, accounts_area.y + 1));
        assert_eq!(app.focus, Focus::Accounts);

        // Click first data row in Days pane (selects index 0)
        let days_area = app.days_area;
        app.handle_mouse(click(days_area.x + 2, days_area.y + 2));
        assert_eq!(app.focus, Focus::Days);
        assert_eq!(app.days_state.selected(), Some(0));

        // Clicking second data row in Days pane selects index 1
        app.handle_mouse(click(days_area.x + 2, days_area.y + 3));
        assert_eq!(app.focus, Focus::Days);
        assert_eq!(app.days_state.selected(), Some(1));

        // Click ignored while a prompt is open
        app.delete_prompt = Some(DeletePrompt {
            date: NaiveDate::from_ymd_opt(2026, 11, 20).unwrap(),
            path: PathBuf::from("/tmp/zeit-2026-11-20.xml"),
            abteilung: "Planet Express".to_string(),
            konto: "deliveries".to_string(),
            unterkonto: "Space_Route_3026".to_string(),
            nummer: 0,
            sekunden: 600,
            kommentar: None,
        });
        app.handle_mouse(click(accounts_area.x + 1, accounts_area.y + 1));
        assert_eq!(app.focus, Focus::Days);
    }

    #[test]
    fn parses_date_inputs() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 25).unwrap();
        assert_eq!(parse_date_input("today", today).unwrap(), today);
        assert_eq!(
            parse_date_input("yesterday", today).unwrap(),
            NaiveDate::from_ymd_opt(2026, 12, 24).unwrap()
        );
        assert_eq!(
            parse_date_input("-1d", today).unwrap(),
            NaiveDate::from_ymd_opt(2026, 12, 24).unwrap()
        );
        assert_eq!(
            parse_date_input("-3", today).unwrap(),
            NaiveDate::from_ymd_opt(2026, 12, 22).unwrap()
        );
        assert_eq!(
            parse_date_input("2026-12-20", today).unwrap(),
            NaiveDate::from_ymd_opt(2026, 12, 20).unwrap()
        );
        assert_eq!(
            parse_date_input("20.12.2026", today).unwrap(),
            NaiveDate::from_ymd_opt(2026, 12, 20).unwrap()
        );
        assert!(parse_date_input("", today).is_err());
        assert!(parse_date_input("not-a-date", today).is_err());
    }

    #[test]
    fn adds_entry_for_new_older_day_via_date_prompt() {
        let dir = std::env::temp_dir().join("bender_tui_older_day_prompt_test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let cfg: Config = toml::from_str(
            r#"
[catalog]
csv = '''
Bereich;Kostenstelle;Kontenname;Verantwortlicher fuers Konto;stellvertretender Verantwortlicher fuers Konto;abgerechnet bis;keine Eintraege vor;Name des Unterkontos;Verantwortlicher fuers Unterkonto;stellvertretender Verantwortlicher fuers Unterkonto;TAV-Kategorie;Beschreibung
Planet Express;4711;robot-bending;Fry;Leela;;;Girder_Bending_3026;Fry;;Intern;Girder bending
'''
"#,
        )
        .unwrap();

        let mut app = App::new(Vec::new(), cfg, None, dir.clone());
        app.handle_key(KeyEvent::from(KeyCode::Char('N')));
        assert!(matches!(
            app.add_prompt.as_ref().unwrap().step,
            AddEntryStep::PickDate { .. }
        ));

        // Clear pre-filled date and type an explicit older date
        if let Some(AddEntryPrompt {
            step: AddEntryStep::PickDate { input, .. },
            ..
        }) = &mut app.add_prompt
        {
            *input = "2026-12-20".to_string();
        }
        app.handle_add_prompt_key(KeyEvent::from(KeyCode::Enter));
        assert!(matches!(
            app.add_prompt.as_ref().unwrap().step,
            AddEntryStep::PickAccount { .. }
        ));

        // Pick the account, enter 45m + comment
        app.handle_add_prompt_key(KeyEvent::from(KeyCode::Enter));
        for c in "45m".chars() {
            app.handle_add_prompt_key(KeyEvent::from(KeyCode::Char(c)));
        }
        app.handle_add_prompt_key(KeyEvent::from(KeyCode::Enter));
        for c in "missed yesterday".chars() {
            app.handle_add_prompt_key(KeyEvent::from(KeyCode::Char(c)));
        }
        app.handle_add_prompt_key(KeyEvent::from(KeyCode::Enter));

        assert!(app.add_prompt.is_none());
        let expected_date = NaiveDate::from_ymd_opt(2026, 12, 20).unwrap();
        let expected_file = dir.join("zeit-2026-12-20.xml");
        assert!(expected_file.exists());
        assert_eq!(app.selected_day().unwrap().0, expected_date);

        let parsed = xml::parse_file(&expected_file).unwrap();
        assert_eq!(parsed.total_seconds(), 2700);
        assert_eq!(
            parsed.active_entries()[0].kommentar,
            Some("missed yesterday")
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn renders_pick_date_prompt_without_panicking() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        let cfg: Config = toml::from_str(
            r#"
[catalog]
csv = '''
Bereich;Kostenstelle;Kontenname;Verantwortlicher fuers Konto;stellvertretender Verantwortlicher fuers Konto;abgerechnet bis;keine Eintraege vor;Name des Unterkontos;Verantwortlicher fuers Unterkonto;stellvertretender Verantwortlicher fuers Unterkonto;TAV-Kategorie;Beschreibung
Planet Express;4711;robot-bending;Fry;Leela;;;Girder_Bending_3026;Fry;;Intern;Girder bending
'''
"#,
        )
        .unwrap();

        let mut app = App::new(sample_days(), cfg, None, PathBuf::from("/tmp/bender_unused"));
        let backend = TestBackend::new(100, 30);
        let mut terminal = Terminal::new(backend).unwrap();

        app.open_add_for_date_prompt();
        terminal.draw(|frame| app.draw(frame)).unwrap();
    }
}
