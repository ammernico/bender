use chrono::NaiveDate;

mod archive;
mod config;
mod helpers;
mod tracker;
mod tui;
mod xml;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::ERROR)
        .init();

    let (cfg, config_path) = config::Config::load()?;
    let sctime_dir = cfg.resolve_sctime_dir();

    tracing::info!(
        sctime_dir = %sctime_dir.display(),
        config_path = ?config_path,
        accounts = cfg.accounts.len(),
        "starting bender"
    );

    let entries = helpers::fs::get_dir_entries(&sctime_dir)?;

    let mut all_days = Vec::new();
    for entry in &entries {
        if entry.is_file()
            && entry.extension().and_then(|ext| ext.to_str()) == Some("xml")
            && let Some(file_name) = entry.file_name().and_then(|n| n.to_str())
            && let Ok(date) = NaiveDate::parse_from_str(file_name, "zeit-%Y-%m-%d.xml")
        {
            all_days.push((date, entry.clone()));
        } else if entry.is_dir() && helpers::time::is_year_dir(entry) {
            let mut year = archive::Year::new(entry.clone());
            year.load_months()?;
            all_days.extend(year.iter_days());
        }
    }

    tracing::debug!(days = all_days.len(), "loaded day XML entries");

    let mut app = tui::App::new(all_days, cfg, config_path, sctime_dir);
    let run_result = ratatui::run(|terminal| app.run(terminal));
    let flush_result = app.flush_on_exit();

    if let Err(err) = &run_result {
        tracing::error!(error = %format!("{err:#}"), "TUI exited with error");
    }
    if let Err(err) = &flush_result {
        tracing::error!(error = %format!("{err:#}"), "failed to flush active session on exit");
    }

    run_result?;
    flush_result?;

    Ok(())
}
