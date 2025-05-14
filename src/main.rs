use std::fs::exists;
use std::process::exit;

use anyhow::Result;
use crossterm::event::{self, Event};
use directories::UserDirs;
use ratatui::{Frame, text::Text};
use serde::Deserialize;
use tracing::{Level, debug, error};
use tracing_subscriber::FmtSubscriber;

const DEBUG_MODE: bool = true;

#[derive(Debug, Deserialize, Clone)]
struct BenderConfig {
    pinned_accounts: Vec<String>,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let subscriber = FmtSubscriber::builder()
        .with_max_level(Level::TRACE)
        .finish();

    tracing::subscriber::set_global_default(subscriber).expect("setting default subscriber failed");
    debug!("Created the tracing subscriber");

    let bender_config: BenderConfig = {
        let config_path = UserDirs::new()
            .expect("Couldn't find the user home")
            .home_dir()
            .join(".config")
            .join("bender")
            .join("config.toml");
        debug!("User home config path {}", config_path.display());

        if !exists(&config_path)? {
            error!("TODO: Create a config file");
            exit(2)
        }
        let toml_str = std::fs::read_to_string(config_path)?;
        toml::from_str(&toml_str)?
    };

    if DEBUG_MODE {
        debug!("bender_config: {:#?}", bender_config);
        return Ok(());
    }

    let mut terminal = ratatui::init();
    loop {
        terminal.draw(draw).expect("failed to draw frame");
        if matches!(event::read().expect("failed to read event"), Event::Key(_)) {
            break;
        }
    }
    ratatui::restore();
    Ok(())
}

fn draw(frame: &mut Frame) {
    let text = Text::raw("Hello World!");
    frame.render_widget(text, frame.area());
}
