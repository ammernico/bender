use std::path::PathBuf;

use tracing::{Level, debug};
use tracing_subscriber::FmtSubscriber;

mod helpers;

const TIME_ENTRIES_DIR_REL: &str = ".sctime";

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let subscriber = FmtSubscriber::builder()
        .with_max_level(Level::TRACE)
        .finish();

    tracing::subscriber::set_global_default(subscriber).expect("setting default subscriber failed");

    let time_entries_dir = {
        let mut home = dirs::home_dir().expect("Failed to find the home directory");
        home.push(TIME_ENTRIES_DIR_REL);
        home
    };
    debug!("time_entries_dir: {:?}", time_entries_dir);

    let entries = helpers::fs::get_dir_entries(&time_entries_dir)?;
    debug!("Found the following entries in the time dir: {:?}", entries);

    let dir_entries: Vec<&PathBuf> = entries.iter().filter(|e| e.is_dir()).collect();
    let year_entries: Vec<&&PathBuf> = dir_entries
        .iter()
        .filter(|d| helpers::time::is_year_dir(d))
        .collect();
    debug!(
        "Found the following checked in year directories: {:?}",
        year_entries,
    );

    Ok(())
}
