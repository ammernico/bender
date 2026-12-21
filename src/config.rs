use std::fs;
use std::path::{Path, PathBuf};

use anyhow::Context;
use serde::Deserialize;

const CONFIG_FILE_NAME: &str = "config.toml";
const DEFAULT_SCTIME_DIR_REL: &str = ".sctime";

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Config {
    #[serde(default)]
    pub sctime_dir: Option<PathBuf>,
    #[serde(default)]
    pub accounts: Vec<AccountConfig>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct AccountConfig {
    #[serde(default)]
    pub name: Option<String>,
    pub abteilung: String,
    pub konto: String,
    pub unterkonto: String,
    #[serde(default)]
    pub kommentar: Option<String>,
    #[serde(default = "default_true")]
    pub persoenlich: bool,
}

fn default_true() -> bool {
    true
}

impl AccountConfig {
    pub fn display_name(&self) -> &str {
        self.name
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.unterkonto)
    }
}

impl Config {
    /// Load `config.toml` from `./config.toml` or `~/.config/bender/config.toml`.
    /// Returns an empty default config if neither file exists.
    pub fn load() -> anyhow::Result<(Self, Option<PathBuf>)> {
        for candidate in candidate_paths() {
            if candidate.is_file() {
                let cfg = Self::load_from(&candidate)?;
                return Ok((cfg, Some(candidate)));
            }
        }
        Ok((Self::default(), None))
    }

    pub fn load_from(path: &Path) -> anyhow::Result<Self> {
        let contents = fs::read_to_string(path)
            .with_context(|| format!("failed to read config file '{}'", path.display()))?;
        toml::from_str(&contents)
            .with_context(|| format!("failed to parse config file '{}'", path.display()))
    }

    pub fn resolve_sctime_dir(&self) -> PathBuf {
        if let Some(dir) = &self.sctime_dir {
            return dir.clone();
        }
        let mut home = dirs::home_dir().expect("Failed to find the home directory");
        home.push(DEFAULT_SCTIME_DIR_REL);
        home
    }
}

fn candidate_paths() -> Vec<PathBuf> {
    let mut paths = vec![PathBuf::from(CONFIG_FILE_NAME)];
    if let Some(mut config_dir) = dirs::config_dir() {
        config_dir.push("bender");
        config_dir.push(CONFIG_FILE_NAME);
        paths.push(config_dir);
    }
    paths
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_config_toml() {
        let raw = r#"
sctime_dir = "/tmp/sctime"

[[accounts]]
name = "Bending"
abteilung = "Planet Express"
konto = "robot-bending"
unterkonto = "Girder_Bending_3026"
kommentar = "bend girders"

[[accounts]]
abteilung = "Planet Express"
konto = "crew-meetings"
unterkonto = "good-news"
persoenlich = false
"#;

        let cfg: Config = toml::from_str(raw).expect("config should parse");
        assert_eq!(cfg.sctime_dir, Some(PathBuf::from("/tmp/sctime")));
        assert_eq!(cfg.accounts.len(), 2);

        assert_eq!(cfg.accounts[0].display_name(), "Bending");
        assert!(cfg.accounts[0].persoenlich);
        assert_eq!(cfg.accounts[0].kommentar.as_deref(), Some("bend girders"));

        assert_eq!(cfg.accounts[1].display_name(), "good-news");
        assert!(!cfg.accounts[1].persoenlich);
        assert!(cfg.accounts[1].kommentar.is_none());
    }

    #[test]
    fn parses_empty_config() {
        let cfg: Config = toml::from_str("").expect("empty config should parse");
        assert!(cfg.sctime_dir.is_none());
        assert!(cfg.accounts.is_empty());
    }
}
