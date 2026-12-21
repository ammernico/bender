use std::path::PathBuf;

mod archive;
mod helpers;
mod tui;
mod xml;

const TIME_ENTRIES_DIR_REL: &str = ".sctime";

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let time_entries_dir = {
        let mut home = dirs::home_dir().expect("Failed to find the home directory");
        home.push(TIME_ENTRIES_DIR_REL);
        home
    };

    let entries = helpers::fs::get_dir_entries(&time_entries_dir)?;

    let dir_entries: Vec<&PathBuf> = entries.iter().filter(|e| e.is_dir()).collect();
    let year_entries: Vec<&&PathBuf> = dir_entries
        .iter()
        .filter(|d| helpers::time::is_year_dir(d))
        .collect();

    let mut all_days = Vec::new();
    for year in year_entries {
        let mut year = archive::Year::new(year.to_path_buf());
        year.load_months()?;
        all_days.extend(year.iter_days());
    }

    let mut app = tui::App::new(all_days);
    ratatui::run(|terminal| app.run(terminal))?;

    Ok(())
}
