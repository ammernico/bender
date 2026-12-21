use std::collections::HashMap;
use std::io;
use std::path::PathBuf;

use chrono::{Datelike, Duration, IsoWeek, Local, NaiveDate, Weekday};
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Cell, Paragraph, Row, Table, TableState, Tabs, Wrap};
use ratatui::{DefaultTerminal, Frame};

use crate::xml::{self, SctimeFile};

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
}

pub struct App {
    days: Vec<(NaiveDate, PathBuf)>,
    cache: HashMap<NaiveDate, Result<SctimeFile, String>>,
    mode: ViewMode,
    anchor: NaiveDate,
    focus: Focus,
    days_state: TableState,
    entries_state: TableState,
    should_quit: bool,
}

impl App {
    pub fn new(mut days: Vec<(NaiveDate, PathBuf)>) -> Self {
        days.sort_by_key(|(date, _)| *date);
        let anchor = days
            .last()
            .map(|(date, _)| *date)
            .unwrap_or_else(|| Local::now().date_naive());

        let mut app = Self {
            days,
            cache: HashMap::new(),
            mode: ViewMode::Month,
            anchor,
            focus: Focus::Days,
            days_state: TableState::default(),
            entries_state: TableState::default(),
            should_quit: false,
        };
        app.select_last_day_in_period();
        app
    }

    pub fn run(&mut self, terminal: &mut DefaultTerminal) -> io::Result<()> {
        while !self.should_quit {
            terminal.draw(|frame| self.draw(frame))?;
            if let Event::Key(key) = event::read()?
                && key.kind == KeyEventKind::Press
            {
                self.handle_key(key);
            }
        }
        Ok(())
    }

    fn handle_key(&mut self, key: KeyEvent) {
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            self.should_quit = true;
            return;
        }

        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => self.should_quit = true,
            KeyCode::Char('1') => self.set_mode(ViewMode::Year),
            KeyCode::Char('2') => self.set_mode(ViewMode::Month),
            KeyCode::Char('3') => self.set_mode(ViewMode::Week),
            KeyCode::Char('h') | KeyCode::Left => self.prev_period(),
            KeyCode::Char('l') | KeyCode::Right => self.next_period(),
            KeyCode::Tab => {
                self.focus = match self.focus {
                    Focus::Days => Focus::Entries,
                    Focus::Entries => Focus::Days,
                };
            }
            KeyCode::Char('j') | KeyCode::Down => self.move_selection(1),
            KeyCode::Char('k') | KeyCode::Up => self.move_selection(-1),
            KeyCode::Char('g') | KeyCode::Home => self.select_edge(true),
            KeyCode::Char('G') | KeyCode::End => self.select_edge(false),
            KeyCode::Enter | KeyCode::Char(' ') => self.parse_selected(false),
            KeyCode::Char('r') => self.parse_selected(true),
            _ => {}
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
        let [header_area, days_area, detail_area, footer_area] = Layout::vertical([
            Constraint::Length(3),
            Constraint::Percentage(48),
            Constraint::Percentage(52),
            Constraint::Length(1),
        ])
        .areas(frame.area());

        self.draw_header(frame, header_area);
        self.draw_days_table(frame, days_area);
        self.draw_detail_pane(frame, detail_area);
        self.draw_footer(frame, footer_area);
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
                    Constraint::Percentage(18),
                    Constraint::Percentage(18),
                    Constraint::Percentage(20),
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
            Span::raw(": Year/Month/Week  "),
            Span::styled("h/l ←/→", Style::default().fg(Color::Yellow)),
            Span::raw(": Period  "),
            Span::styled("j/k ↑/↓", Style::default().fg(Color::Yellow)),
            Span::raw(": Move  "),
            Span::styled("Enter", Style::default().fg(Color::Yellow)),
            Span::raw(": Parse day  "),
            Span::styled("r", Style::default().fg(Color::Yellow)),
            Span::raw(": Reload  "),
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

#[cfg(test)]
mod tests {
    use super::*;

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
        let mut app = App::new(sample_days());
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

        let mut app = App::new(sample_days());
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
        let mut app = App::new(vec![(date, file.clone())]);
        assert!(app.cache.is_empty());

        app.parse_selected(false);
        assert!(app.cache.contains_key(&date));
        assert_eq!(app.selected_active_entry_count(), 1);

        let _ = std::fs::remove_file(&file);
        let _ = std::fs::remove_dir(&dir);
    }
}
