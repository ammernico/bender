use std::fs;
use std::path::Path;

use anyhow::Context;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Deserializer};

/// Parsed contents of an `sctime` daily XML file (`zeit-YYYY-MM-DD.xml`).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename = "sctime")]
pub struct SctimeFile {
    #[serde(rename = "@date", default, deserialize_with = "deserialize_opt_rfc3339")]
    pub date: Option<DateTime<Utc>>,
    #[serde(rename = "@identifier", default)]
    pub identifier: Option<String>,
    #[serde(rename = "@system", default)]
    pub system: Option<String>,
    #[serde(rename = "@version", default)]
    pub version: Option<String>,
    #[serde(rename = "abteilung", default)]
    pub abteilungen: Vec<Abteilung>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Abteilung {
    #[serde(rename = "@name")]
    pub name: String,
    #[serde(rename = "@open", default, deserialize_with = "deserialize_opt_yes_no")]
    pub open: Option<bool>,
    #[serde(rename = "konto", default)]
    pub konten: Vec<Konto>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Konto {
    #[serde(rename = "@name")]
    pub name: String,
    #[serde(rename = "unterkonto", default)]
    pub unterkonten: Vec<Unterkonto>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Unterkonto {
    #[serde(rename = "@name")]
    pub name: String,
    #[serde(
        rename = "@persoenlich",
        default,
        deserialize_with = "deserialize_opt_yes_no"
    )]
    pub persoenlich: Option<bool>,
    #[serde(rename = "eintrag", default)]
    pub eintraege: Vec<Eintrag>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Eintrag {
    #[serde(rename = "@nummer", default)]
    pub nummer: u32,
    #[serde(
        rename = "@persoenlich",
        default,
        deserialize_with = "deserialize_opt_yes_no"
    )]
    pub persoenlich: Option<bool>,
    #[serde(rename = "@sekunden", default)]
    pub sekunden: i64,
    #[serde(rename = "@abzurechnende_sekunden", default)]
    pub abzurechnende_sekunden: i64,
    #[serde(rename = "@kommentar", default)]
    pub kommentar: Option<String>,
}

/// Flattened representation of a non-empty `<eintrag>` with its account hierarchy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimeEntry<'a> {
    pub abteilung: &'a str,
    pub konto: &'a str,
    pub unterkonto: &'a str,
    pub nummer: u32,
    pub sekunden: i64,
    pub abzurechnende_sekunden: i64,
    pub kommentar: Option<&'a str>,
    pub persoenlich: Option<bool>,
}

impl Eintrag {
    pub fn is_empty(&self) -> bool {
        self.sekunden == 0 && self.abzurechnende_sekunden == 0 && self.kommentar.is_none()
    }
}

impl SctimeFile {
    /// Returns all entries that contain booked time or a comment.
    pub fn active_entries(&self) -> Vec<TimeEntry<'_>> {
        let mut entries = Vec::new();
        for abt in &self.abteilungen {
            for konto in &abt.konten {
                for unter in &konto.unterkonten {
                    for eintrag in &unter.eintraege {
                        if !eintrag.is_empty() {
                            entries.push(TimeEntry {
                                abteilung: &abt.name,
                                konto: &konto.name,
                                unterkonto: &unter.name,
                                nummer: eintrag.nummer,
                                sekunden: eintrag.sekunden,
                                abzurechnende_sekunden: eintrag.abzurechnende_sekunden,
                                kommentar: eintrag.kommentar.as_deref(),
                                persoenlich: eintrag.persoenlich.or(unter.persoenlich),
                            });
                        }
                    }
                }
            }
        }
        entries
    }

    pub fn total_seconds(&self) -> i64 {
        self.abteilungen
            .iter()
            .flat_map(|a| &a.konten)
            .flat_map(|k| &k.unterkonten)
            .flat_map(|u| &u.eintraege)
            .map(|e| e.sekunden)
            .sum()
    }

    pub fn total_billable_seconds(&self) -> i64 {
        self.abteilungen
            .iter()
            .flat_map(|a| &a.konten)
            .flat_map(|k| &k.unterkonten)
            .flat_map(|u| &u.eintraege)
            .map(|e| e.abzurechnende_sekunden)
            .sum()
    }
}

pub fn parse_xml(xml: &str) -> Result<SctimeFile, quick_xml::DeError> {
    quick_xml::de::from_str(xml)
}

pub fn parse_file(path: &Path) -> anyhow::Result<SctimeFile> {
    let contents = fs::read_to_string(path)
        .with_context(|| format!("failed to read XML file '{}'", path.display()))?;
    parse_xml(&contents).with_context(|| format!("failed to parse XML file '{}'", path.display()))
}

fn deserialize_opt_yes_no<'de, D>(deserializer: D) -> Result<Option<bool>, D::Error>
where
    D: Deserializer<'de>,
{
    let opt = Option::<String>::deserialize(deserializer)?;
    match opt.as_deref() {
        None | Some("") => Ok(None),
        Some("yes" | "true") => Ok(Some(true)),
        Some("no" | "false") => Ok(Some(false)),
        Some(other) => Err(serde::de::Error::custom(format!(
            "expected 'yes'/'no' or 'true'/'false', got '{other}'"
        ))),
    }
}

fn deserialize_opt_rfc3339<'de, D>(deserializer: D) -> Result<Option<DateTime<Utc>>, D::Error>
where
    D: Deserializer<'de>,
{
    let opt = Option::<String>::deserialize(deserializer)?;
    match opt.as_deref() {
        None | Some("") => Ok(None),
        Some(s) => DateTime::parse_from_rfc3339(s)
            .map(|dt| Some(dt.with_timezone(&Utc)))
            .map_err(|e| serde::de::Error::custom(format!("invalid RFC3339 date '{s}': {e}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_XML: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE settings>
<sctime date="2026-11-23T09:30:31Z" identifier="fry" system="windows" version="v1.8.2">
 <general>
  <aktives_konto abteilung="" index="0" konto="" unterkonto=""/>
 </general>
 <abteilung name="MomCorp">
  <konto name="slurm-corp">
   <unterkonto name="Slurm_Factory_3026" persoenlich="yes">
    <eintrag nummer="0" persoenlich="yes"/>
   </unterkonto>
  </konto>
 </abteilung>
 <abteilung name="Planet Express">
  <konto name="deliveries">
   <unterkonto name="Space_Route_3026" persoenlich="yes">
    <eintrag abzurechnende_sekunden="4800" kommentar="Deliver crate to Omicron Persei 8" nummer="0" persoenlich="yes" sekunden="4800"/>
   </unterkonto>
  </konto>
  <konto name="robot-bending">
   <unterkonto name="Girder_Bending_3026" persoenlich="yes">
    <eintrag abzurechnende_sekunden="21000" kommentar="bend girders" nummer="0" persoenlich="yes" sekunden="21000"/>
   </unterkonto>
  </konto>
  <konto name="crew-meetings">
   <unterkonto name="good-news" persoenlich="yes">
    <eintrag abzurechnende_sekunden="1080" kommentar="Good news everyone briefing" nummer="0" persoenlich="yes" sekunden="1080"/>
   </unterkonto>
  </konto>
 </abteilung>
 <abteilung name="Central Bureaucracy" open="no">
  <konto name="Requisition">
   <unterkonto name="stamp-forms" persoenlich="yes">
    <eintrag nummer="0" persoenlich="yes"/>
   </unterkonto>
  </konto>
 </abteilung>
 <punchclock/>
</sctime>"#;

    #[test]
    fn parses_sample_xml() {
        let parsed = parse_xml(SAMPLE_XML).expect("sample XML should parse");

        assert_eq!(
            parsed.date.unwrap().to_rfc3339(),
            "2026-11-23T09:30:31+00:00"
        );
        assert_eq!(parsed.identifier.as_deref(), Some("fry"));
        assert_eq!(parsed.system.as_deref(), Some("windows"));
        assert_eq!(parsed.version.as_deref(), Some("v1.8.2"));
        assert_eq!(parsed.abteilungen.len(), 3);
        assert_eq!(parsed.abteilungen[2].open, Some(false));

        let active = parsed.active_entries();
        assert_eq!(active.len(), 3);
        assert_eq!(
            active[0],
            TimeEntry {
                abteilung: "Planet Express",
                konto: "deliveries",
                unterkonto: "Space_Route_3026",
                nummer: 0,
                sekunden: 4800,
                abzurechnende_sekunden: 4800,
                kommentar: Some("Deliver crate to Omicron Persei 8"),
                persoenlich: Some(true),
            }
        );
        assert_eq!(active[1].sekunden, 21000);
        assert_eq!(active[1].kommentar, Some("bend girders"));
        assert_eq!(active[2].sekunden, 1080);
        assert_eq!(active[2].kommentar, Some("Good news everyone briefing"));

        assert_eq!(parsed.total_seconds(), 26880);
        assert_eq!(parsed.total_billable_seconds(), 26880);
    }

    #[test]
    fn handles_multiple_entries_and_negative_seconds() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<sctime>
 <abteilung name="A">
  <konto name="K">
   <unterkonto name="U">
    <eintrag nummer="0" sekunden="3600" abzurechnende_sekunden="1800" kommentar="first"/>
    <eintrag nummer="1" sekunden="-600" abzurechnende_sekunden="0" kommentar="correction"/>
   </unterkonto>
  </konto>
 </abteilung>
</sctime>"#;

        let parsed = parse_xml(xml).expect("XML should parse");
        assert!(parsed.date.is_none());
        assert_eq!(parsed.active_entries().len(), 2);
        assert_eq!(parsed.total_seconds(), 3000);
        assert_eq!(parsed.total_billable_seconds(), 1800);
    }

    #[test]
    fn rejects_invalid_xml() {
        assert!(parse_xml("<sctime><unclosed>").is_err());
    }
}
