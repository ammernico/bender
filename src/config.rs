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
    #[serde(default)]
    pub catalog: CatalogConfig,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct CatalogConfig {
    #[serde(default)]
    pub csv: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code)]
pub struct CsvAccountRecord {
    pub bereich: String,
    pub kostenstelle: String,
    pub kontenname: String,
    pub konto_verantwortlicher: String,
    pub konto_stellvertreter: String,
    pub abgerechnet_bis: String,
    pub keine_eintraege_vor: String,
    pub unterkonto: String,
    pub unterkonto_verantwortlicher: String,
    pub unterkonto_stellvertreter: String,
    pub tav_kategorie: String,
    pub beschreibung: String,
}

#[allow(dead_code)]
impl CsvAccountRecord {
    pub fn to_account_config(&self) -> AccountConfig {
        AccountConfig {
            name: None,
            abteilung: self.bereich.clone(),
            konto: self.kontenname.clone(),
            unterkonto: self.unterkonto.clone(),
            kommentar: None,
            persoenlich: false,
        }
    }
}

impl CatalogConfig {
    /// Parse pasted semicolon-delimited CSV rows into structured cost-center/account records.
    /// Accepts input with or without the header row and supports quoted fields.
    pub fn parse_records(&self) -> anyhow::Result<Vec<CsvAccountRecord>> {
        let mut records = Vec::new();
        let mut checked_header = false;

        for (idx, raw_line) in self.csv.lines().enumerate() {
            let line = raw_line.trim_end_matches('\r').trim();
            if line.is_empty() {
                continue;
            }

            let fields = split_semicolon_csv_line(line)
                .with_context(|| format!("invalid CSV in [catalog].csv at line {}", idx + 1))?;

            if !checked_header {
                checked_header = true;
                if is_header_row(&fields) {
                    continue;
                }
            }

            if fields.len() < 8 {
                anyhow::bail!(
                    "expected at least 8 semicolon-separated columns in [catalog].csv at line {}, got {}",
                    idx + 1,
                    fields.len()
                );
            }

            let get = |i: usize| {
                fields
                    .get(i)
                    .map(|s| s.trim().to_string())
                    .unwrap_or_default()
            };
            let beschreibung = if fields.len() > 12 {
                fields[11..]
                    .iter()
                    .map(|s| s.trim())
                    .collect::<Vec<_>>()
                    .join(";")
            } else {
                get(11)
            };

            records.push(CsvAccountRecord {
                bereich: get(0),
                kostenstelle: get(1),
                kontenname: get(2),
                konto_verantwortlicher: get(3),
                konto_stellvertreter: get(4),
                abgerechnet_bis: get(5),
                keine_eintraege_vor: get(6),
                unterkonto: get(7),
                unterkonto_verantwortlicher: get(8),
                unterkonto_stellvertreter: get(9),
                tav_kategorie: get(10),
                beschreibung,
            });
        }

        Ok(records)
    }
}

fn is_header_row(fields: &[String]) -> bool {
    fields.len() >= 3
        && fields[0].trim().eq_ignore_ascii_case("Bereich")
        && fields[1].trim().eq_ignore_ascii_case("Kostenstelle")
        && fields[2].trim().eq_ignore_ascii_case("Kontenname")
}

fn split_semicolon_csv_line(line: &str) -> anyhow::Result<Vec<String>> {
    let mut fields = Vec::new();
    let mut current = String::new();
    let mut chars = line.chars().peekable();
    let mut in_quotes = false;

    while let Some(ch) = chars.next() {
        if in_quotes {
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    current.push('"');
                } else {
                    in_quotes = false;
                }
            } else {
                current.push(ch);
            }
        } else {
            match ch {
                ';' => {
                    fields.push(std::mem::take(&mut current));
                }
                '"' if current.trim().is_empty() => {
                    current.clear();
                    in_quotes = true;
                }
                _ => current.push(ch),
            }
        }
    }

    if in_quotes {
        anyhow::bail!("unterminated quoted field");
    }

    fields.push(current);
    Ok(fields)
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
                tracing::info!(path = %candidate.display(), "loading config");
                let cfg = Self::load_from(&candidate)?;
                return Ok((cfg, Some(candidate)));
            }
        }
        tracing::debug!("no config.toml found, using defaults");
        Ok((Self::default(), None))
    }

    pub fn load_from(path: &Path) -> anyhow::Result<Self> {
        let contents = fs::read_to_string(path)
            .with_context(|| format!("failed to read config file '{}'", path.display()))?;
        let cfg: Self = toml::from_str(&contents)
            .with_context(|| format!("failed to parse config file '{}'", path.display()))?;
        let catalog_count = cfg
            .catalog
            .parse_records()
            .with_context(|| format!("failed to parse [catalog].csv in '{}'", path.display()))?
            .len();
        tracing::debug!(
            path = %path.display(),
            accounts = cfg.accounts.len(),
            catalog_records = catalog_count,
            "parsed config"
        );
        Ok(cfg)
    }

    #[allow(dead_code)]
    pub fn catalog_records(&self) -> anyhow::Result<Vec<CsvAccountRecord>> {
        self.catalog.parse_records()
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
        assert!(cfg.catalog_records().unwrap().is_empty());
    }

    #[test]
    fn parses_catalog_csv_with_header_and_quotes() {
        let raw = r#"
[catalog]
csv = '''
Bereich;Kostenstelle;Kontenname;Verantwortlicher fuers Konto;stellvertretender Verantwortlicher fuers Konto;abgerechnet bis;keine Eintraege vor;Name des Unterkontos;Verantwortlicher fuers Unterkonto;stellvertretender Verantwortlicher fuers Unterkonto;TAV-Kategorie;Beschreibung
Planet Express;4711;robot-bending;Fry;Leela;2026-10-31;2026-01-01;Girder_Bending_3026;Fry;Bender;Intern;"Bending; shiny metal & ""bite"" support"
Planet Express;4712;deliveries;Farnsworth;Hermes;;;Space_Route_3026;Farnsworth;;Projekt;Delivery
'''
"#;

        let cfg: Config = toml::from_str(raw).expect("config with catalog should parse");
        let records = cfg.catalog_records().expect("CSV should parse");
        assert_eq!(records.len(), 2);

        assert_eq!(records[0].bereich, "Planet Express");
        assert_eq!(records[0].kostenstelle, "4711");
        assert_eq!(records[0].kontenname, "robot-bending");
        assert_eq!(records[0].konto_verantwortlicher, "Fry");
        assert_eq!(records[0].konto_stellvertreter, "Leela");
        assert_eq!(records[0].abgerechnet_bis, "2026-10-31");
        assert_eq!(records[0].keine_eintraege_vor, "2026-01-01");
        assert_eq!(records[0].unterkonto, "Girder_Bending_3026");
        assert_eq!(records[0].unterkonto_verantwortlicher, "Fry");
        assert_eq!(records[0].unterkonto_stellvertreter, "Bender");
        assert_eq!(records[0].tav_kategorie, "Intern");
        assert_eq!(
            records[0].beschreibung,
            "Bending; shiny metal & \"bite\" support"
        );

        let as_acc = records[1].to_account_config();
        assert_eq!(as_acc.abteilung, "Planet Express");
        assert_eq!(as_acc.konto, "deliveries");
        assert_eq!(as_acc.unterkonto, "Space_Route_3026");
    }

    #[test]
    fn parses_repo_config_toml() {
        let cfg =
            Config::load_from(Path::new("config.toml")).expect("repo config.toml should load");
        assert!(!cfg.accounts.is_empty());
        assert!(cfg.catalog_records().is_ok());
    }
}
