use tracing::{Level, debug};
use tracing_subscriber::FmtSubscriber;

const TIME_ENTRIES_DIR_REL: &str = ".sctime";

#[tokio::main]
async fn main() {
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
}
