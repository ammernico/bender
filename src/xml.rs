use std::fs;
use std::io::Cursor;
use std::path::Path;

use anyhow::Context;
use chrono::{DateTime, SecondsFormat, Utc};
use quick_xml::events::{BytesEnd, BytesStart, Event};
use quick_xml::{Reader, Writer};
use serde::{Deserialize, Deserializer};

/// Identifies the `<abteilung>/<konto>/<unterkonto>` entry to update.
#[derive(Debug, Clone, Copy)]
pub struct EntryTarget<'a> {
    pub abteilung: &'a str,
    pub konto: &'a str,
    pub unterkonto: &'a str,
    pub nummer: Option<u32>,
    pub kommentar: Option<&'a str>,
    pub persoenlich: bool,
}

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

/// Add `delta_seconds` to the target account entry in `path`, preserving all
/// existing XML elements and attributes. Creates the file if it does not exist.
pub fn add_entry_seconds(
    path: &Path,
    target: &EntryTarget<'_>,
    delta_seconds: i64,
    saved_at: DateTime<Utc>,
) -> anyhow::Result<()> {
    write_entry_seconds_impl(path, target, delta_seconds, saved_at, false)
}

/// Add or subtract `delta_seconds` on an existing target entry in `path`.
/// When subtracting, `sekunden` and `abzurechnende_sekunden` are clamped at `0`.
pub fn adjust_entry_seconds(
    path: &Path,
    target: &EntryTarget<'_>,
    delta_seconds: i64,
    saved_at: DateTime<Utc>,
) -> anyhow::Result<()> {
    write_entry_seconds_impl(path, target, delta_seconds, saved_at, true)
}

fn write_entry_seconds_impl(
    path: &Path,
    target: &EntryTarget<'_>,
    delta_seconds: i64,
    saved_at: DateTime<Utc>,
    clamp_zero: bool,
) -> anyhow::Result<()> {
    let saved_at_str = saved_at.to_rfc3339_opts(SecondsFormat::Secs, true);
    let existing = if path.exists() {
        fs::read_to_string(path)
            .with_context(|| format!("failed to read XML file '{}'", path.display()))?
    } else {
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE settings>\n<sctime date=\"{saved_at_str}\">\n <general>\n  <aktives_konto abteilung=\"\" index=\"0\" konto=\"\" unterkonto=\"\"/>\n </general>\n <punchclock/>\n</sctime>\n"
        )
    };

    let updated = update_xml_seconds_impl(&existing, target, delta_seconds, &saved_at_str, clamp_zero)
        .with_context(|| format!("failed to update XML file '{}'", path.display()))?;

    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create directory '{}'", parent.display()))?;
    }

    let tmp_name = format!(
        ".{}.tmp",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("sctime.xml")
    );
    let tmp_path = path.with_file_name(tmp_name);
    fs::write(&tmp_path, updated)
        .with_context(|| format!("failed to write temp XML file '{}'", tmp_path.display()))?;
    fs::rename(&tmp_path, path)
        .with_context(|| format!("failed to replace XML file '{}'", path.display()))?;
    Ok(())
}

/// Pure XML rewrite that adds `delta_seconds` to `target`'s matching `<eintrag>`,
/// creating any missing hierarchy elements while leaving everything else intact.
#[cfg_attr(not(test), allow(dead_code))]
pub fn update_xml_add_seconds(
    xml: &str,
    target: &EntryTarget<'_>,
    delta_seconds: i64,
    saved_at_rfc3339: &str,
) -> anyhow::Result<String> {
    update_xml_seconds_impl(xml, target, delta_seconds, saved_at_rfc3339, false)
}

/// Pure XML rewrite that adds/subtracts `delta_seconds`, clamping at `0` when
/// subtracting so entries do not accidentally turn negative during edits.
#[cfg_attr(not(test), allow(dead_code))]
pub fn update_xml_adjust_seconds(
    xml: &str,
    target: &EntryTarget<'_>,
    delta_seconds: i64,
    saved_at_rfc3339: &str,
) -> anyhow::Result<String> {
    update_xml_seconds_impl(xml, target, delta_seconds, saved_at_rfc3339, true)
}

fn update_xml_seconds_impl(
    xml: &str,
    target: &EntryTarget<'_>,
    delta_seconds: i64,
    saved_at_rfc3339: &str,
    clamp_zero: bool,
) -> anyhow::Result<String> {
    let mut reader = Reader::from_str(xml);
    let mut writer = Writer::new(Cursor::new(Vec::new()));
    let mut buf = Vec::new();

    let mut cur_abt: Option<String> = None;
    let mut cur_konto: Option<String> = None;
    let mut cur_unter: Option<String> = None;

    let mut found_abt = false;
    let mut found_konto = false;
    let mut found_unter = false;
    let mut updated_eintrag = false;

    loop {
        match reader.read_event_into(&mut buf)? {
            Event::Eof => break,
            Event::Start(e) => match e.name().as_ref() {
                "sctime" => {
                    let updated = with_updated_attr(&e, "date", saved_at_rfc3339)?;
                    writer.write_event(Event::Start(updated))?;
                }
                "abteilung" => {
                    let name = get_attr_string(&e, "name")?;
                    if name.as_deref() == Some(target.abteilung) {
                        found_abt = true;
                        found_konto = false;
                        found_unter = false;
                    }
                    cur_abt = name;
                    writer.write_event(Event::Start(e.into_owned()))?;
                }
                "konto" => {
                    let name = get_attr_string(&e, "name")?;
                    if cur_abt.as_deref() == Some(target.abteilung)
                        && name.as_deref() == Some(target.konto)
                    {
                        found_konto = true;
                        found_unter = false;
                    }
                    cur_konto = name;
                    writer.write_event(Event::Start(e.into_owned()))?;
                }
                "unterkonto" => {
                    let name = get_attr_string(&e, "name")?;
                    if cur_abt.as_deref() == Some(target.abteilung)
                        && cur_konto.as_deref() == Some(target.konto)
                        && name.as_deref() == Some(target.unterkonto)
                    {
                        found_unter = true;
                    }
                    cur_unter = name;
                    writer.write_event(Event::Start(e.into_owned()))?;
                }
                "eintrag" => {
                    if !updated_eintrag
                        && is_target_unterkonto(&cur_abt, &cur_konto, &cur_unter, target)
                        && matches_entry_nummer(&e, target)?
                    {
                        let updated = with_added_seconds(&e, target, delta_seconds, clamp_zero)?;
                        updated_eintrag = true;
                        writer.write_event(Event::Start(updated))?;
                    } else {
                        writer.write_event(Event::Start(e.into_owned()))?;
                    }
                }
                "punchclock" => {
                    if !found_abt {
                        write_missing_abteilung(&mut writer, target, delta_seconds)?;
                        found_abt = true;
                        updated_eintrag = true;
                    }
                    writer.write_event(Event::Start(e.into_owned()))?;
                }
                _ => {
                    writer.write_event(Event::Start(e.into_owned()))?;
                }
            },
            Event::Empty(e) => match e.name().as_ref() {
                "sctime" => {
                    let updated = with_updated_attr(&e, "date", saved_at_rfc3339)?;
                    writer.write_event(Event::Start(updated))?;
                    write_missing_abteilung(&mut writer, target, delta_seconds)?;
                    writer.write_event(Event::End(BytesEnd::new("sctime")))?;
                    found_abt = true;
                    updated_eintrag = true;
                }
                "abteilung" => {
                    let name = get_attr_string(&e, "name")?;
                    if name.as_deref() == Some(target.abteilung) {
                        found_abt = true;
                        found_konto = true;
                        found_unter = true;
                        updated_eintrag = true;
                        writer.write_event(Event::Start(e.into_owned()))?;
                        write_missing_konto(&mut writer, target, delta_seconds)?;
                        writer.write_event(Event::End(BytesEnd::new("abteilung")))?;
                    } else {
                        writer.write_event(Event::Empty(e.into_owned()))?;
                    }
                }
                "konto" => {
                    let name = get_attr_string(&e, "name")?;
                    if cur_abt.as_deref() == Some(target.abteilung)
                        && name.as_deref() == Some(target.konto)
                    {
                        found_konto = true;
                        found_unter = true;
                        updated_eintrag = true;
                        writer.write_event(Event::Start(e.into_owned()))?;
                        write_missing_unterkonto(&mut writer, target, delta_seconds)?;
                        writer.write_event(Event::End(BytesEnd::new("konto")))?;
                    } else {
                        writer.write_event(Event::Empty(e.into_owned()))?;
                    }
                }
                "unterkonto" => {
                    let name = get_attr_string(&e, "name")?;
                    if cur_abt.as_deref() == Some(target.abteilung)
                        && cur_konto.as_deref() == Some(target.konto)
                        && name.as_deref() == Some(target.unterkonto)
                    {
                        found_unter = true;
                        updated_eintrag = true;
                        writer.write_event(Event::Start(e.into_owned()))?;
                        write_eintrag(&mut writer, target, delta_seconds)?;
                        writer.write_event(Event::End(BytesEnd::new("unterkonto")))?;
                    } else {
                        writer.write_event(Event::Empty(e.into_owned()))?;
                    }
                }
                "eintrag" => {
                    if !updated_eintrag
                        && is_target_unterkonto(&cur_abt, &cur_konto, &cur_unter, target)
                        && matches_entry_nummer(&e, target)?
                    {
                        let updated = with_added_seconds(&e, target, delta_seconds, clamp_zero)?;
                        updated_eintrag = true;
                        writer.write_event(Event::Empty(updated))?;
                    } else {
                        writer.write_event(Event::Empty(e.into_owned()))?;
                    }
                }
                "punchclock" => {
                    if !found_abt {
                        write_missing_abteilung(&mut writer, target, delta_seconds)?;
                        found_abt = true;
                        updated_eintrag = true;
                    }
                    writer.write_event(Event::Empty(e.into_owned()))?;
                }
                _ => {
                    writer.write_event(Event::Empty(e.into_owned()))?;
                }
            },
            Event::End(e) => match e.name().as_ref() {
                "unterkonto" => {
                    if !updated_eintrag && is_target_unterkonto(&cur_abt, &cur_konto, &cur_unter, target) {
                        write_eintrag(&mut writer, target, delta_seconds)?;
                        updated_eintrag = true;
                    }
                    cur_unter = None;
                    writer.write_event(Event::End(e.into_owned()))?;
                }
                "konto" => {
                    if cur_abt.as_deref() == Some(target.abteilung)
                        && cur_konto.as_deref() == Some(target.konto)
                        && !found_unter
                    {
                        write_missing_unterkonto(&mut writer, target, delta_seconds)?;
                        found_unter = true;
                        updated_eintrag = true;
                    }
                    cur_konto = None;
                    writer.write_event(Event::End(e.into_owned()))?;
                }
                "abteilung" => {
                    if cur_abt.as_deref() == Some(target.abteilung) && !found_konto {
                        write_missing_konto(&mut writer, target, delta_seconds)?;
                        found_konto = true;
                        updated_eintrag = true;
                    }
                    cur_abt = None;
                    writer.write_event(Event::End(e.into_owned()))?;
                }
                "sctime" => {
                    if !found_abt {
                        write_missing_abteilung(&mut writer, target, delta_seconds)?;
                    }
                    writer.write_event(Event::End(e.into_owned()))?;
                }
                _ => {
                    writer.write_event(Event::End(e.into_owned()))?;
                }
            },
            other => {
                writer.write_event(other.into_owned())?;
            }
        }
        buf.clear();
    }

    let bytes = writer.into_inner().into_inner();
    String::from_utf8(bytes).context("updated XML is not valid UTF-8")
}

fn is_target_unterkonto(
    cur_abt: &Option<String>,
    cur_konto: &Option<String>,
    cur_unter: &Option<String>,
    target: &EntryTarget<'_>,
) -> bool {
    cur_abt.as_deref() == Some(target.abteilung)
        && cur_konto.as_deref() == Some(target.konto)
        && cur_unter.as_deref() == Some(target.unterkonto)
}

fn get_attr_string(e: &BytesStart<'_>, key: &str) -> anyhow::Result<Option<String>> {
    match e.try_get_attribute(key)? {
        Some(attr) => Ok(Some(
            attr.normalized_value(quick_xml::XmlVersion::Explicit1_0)?
                .into_owned(),
        )),
        None => Ok(None),
    }
}

fn with_updated_attr(
    e: &BytesStart<'_>,
    key: &str,
    new_value: &str,
) -> anyhow::Result<BytesStart<'static>> {
    let mut updated = BytesStart::new(e.name().as_ref().to_owned());
    let mut replaced = false;
    for attr in e.attributes() {
        let attr = attr?;
        if attr.key.as_ref() == key {
            updated.push_attribute((key, new_value));
            replaced = true;
        } else {
            updated.push_attribute(attr);
        }
    }
    if !replaced {
        updated.push_attribute((key, new_value));
    }
    Ok(updated)
}

fn matches_entry_nummer(e: &BytesStart<'_>, target: &EntryTarget<'_>) -> anyhow::Result<bool> {
    let Some(expected) = target.nummer else {
        return Ok(true);
    };
    let actual = get_attr_string(e, "nummer")?
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(0);
    Ok(actual == expected)
}

fn with_added_seconds(
    e: &BytesStart<'_>,
    target: &EntryTarget<'_>,
    delta_seconds: i64,
    clamp_zero: bool,
) -> anyhow::Result<BytesStart<'static>> {
    let existing_sek = get_attr_string(e, "sekunden")?
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(0);
    let existing_abz = get_attr_string(e, "abzurechnende_sekunden")?
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(0);
    let existing_kommentar = get_attr_string(e, "kommentar")?;

    let apply = |existing: i64| {
        if clamp_zero && delta_seconds < 0 {
            (existing + delta_seconds).max(0)
        } else {
            existing + delta_seconds
        }
    };
    let new_sek = apply(existing_sek).to_string();
    let new_abz = apply(existing_abz).to_string();

    let mut updated = BytesStart::new("eintrag");
    let mut has_sek = false;
    let mut has_abz = false;
    let mut has_kommentar = false;

    for attr in e.attributes() {
        let attr = attr?;
        match attr.key.as_ref() {
            "sekunden" => {
                updated.push_attribute(("sekunden", new_sek.as_str()));
                has_sek = true;
            }
            "abzurechnende_sekunden" => {
                updated.push_attribute(("abzurechnende_sekunden", new_abz.as_str()));
                has_abz = true;
            }
            "kommentar" => {
                if existing_kommentar.as_deref().unwrap_or("").is_empty()
                    && let Some(k) = target.kommentar
                {
                    updated.push_attribute(("kommentar", k));
                } else {
                    updated.push_attribute(attr);
                }
                has_kommentar = true;
            }
            _ => {
                updated.push_attribute(attr);
            }
        }
    }

    if !has_sek {
        updated.push_attribute(("sekunden", new_sek.as_str()));
    }
    if !has_abz {
        updated.push_attribute(("abzurechnende_sekunden", new_abz.as_str()));
    }
    if !has_kommentar
        && let Some(k) = target.kommentar
        && !k.is_empty()
    {
        updated.push_attribute(("kommentar", k));
    }

    Ok(updated)
}

fn write_missing_abteilung(
    writer: &mut Writer<Cursor<Vec<u8>>>,
    target: &EntryTarget<'_>,
    delta_seconds: i64,
) -> anyhow::Result<()> {
    let mut abt = BytesStart::new("abteilung");
    abt.push_attribute(("name", target.abteilung));
    writer.write_event(Event::Start(abt))?;
    write_missing_konto(writer, target, delta_seconds)?;
    writer.write_event(Event::End(BytesEnd::new("abteilung")))?;
    Ok(())
}

fn write_missing_konto(
    writer: &mut Writer<Cursor<Vec<u8>>>,
    target: &EntryTarget<'_>,
    delta_seconds: i64,
) -> anyhow::Result<()> {
    let mut konto = BytesStart::new("konto");
    konto.push_attribute(("name", target.konto));
    writer.write_event(Event::Start(konto))?;
    write_missing_unterkonto(writer, target, delta_seconds)?;
    writer.write_event(Event::End(BytesEnd::new("konto")))?;
    Ok(())
}

fn write_missing_unterkonto(
    writer: &mut Writer<Cursor<Vec<u8>>>,
    target: &EntryTarget<'_>,
    delta_seconds: i64,
) -> anyhow::Result<()> {
    let mut unter = BytesStart::new("unterkonto");
    unter.push_attribute(("name", target.unterkonto));
    unter.push_attribute(("persoenlich", if target.persoenlich { "yes" } else { "no" }));
    writer.write_event(Event::Start(unter))?;
    write_eintrag(writer, target, delta_seconds)?;
    writer.write_event(Event::End(BytesEnd::new("unterkonto")))?;
    Ok(())
}

fn write_eintrag(
    writer: &mut Writer<Cursor<Vec<u8>>>,
    target: &EntryTarget<'_>,
    delta_seconds: i64,
) -> anyhow::Result<()> {
    let secs = delta_seconds.to_string();
    let mut eintrag = BytesStart::new("eintrag");
    eintrag.push_attribute(("abzurechnende_sekunden", secs.as_str()));
    if let Some(k) = target.kommentar
        && !k.is_empty()
    {
        eintrag.push_attribute(("kommentar", k));
    }
    let nummer_str = target.nummer.unwrap_or(0).to_string();
    eintrag.push_attribute(("nummer", nummer_str.as_str()));
    eintrag.push_attribute(("persoenlich", if target.persoenlich { "yes" } else { "no" }));
    eintrag.push_attribute(("sekunden", secs.as_str()));
    writer.write_event(Event::Empty(eintrag))?;
    Ok(())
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

    #[test]
    fn updates_existing_entry_and_preserves_other_elements() {
        let target = EntryTarget {
            abteilung: "Planet Express",
            konto: "robot-bending",
            unterkonto: "Girder_Bending_3026",
            nummer: None,
            kommentar: Some("ignored since existing comment wins"),
            persoenlich: true,
        };

        let updated = update_xml_add_seconds(SAMPLE_XML, &target, 600, "2026-12-21T10:00:00Z")
            .expect("update should succeed");
        assert!(updated.contains("<!DOCTYPE settings>"));
        assert!(updated.contains("<general>"));
        assert!(updated.contains("<punchclock/>"));

        let parsed = parse_xml(&updated).expect("updated XML should parse");
        assert_eq!(
            parsed.date.unwrap().to_rfc3339(),
            "2026-12-21T10:00:00+00:00"
        );
        assert_eq!(parsed.abteilungen.len(), 1);
        assert_eq!(parsed.total_seconds(), 26880 + 660);
        let bending = parsed
            .active_entries()
            .into_iter()
            .find(|e| e.unterkonto == "Kostensammler_OpenSW_2026")
            .unwrap();
        assert_eq!(open_sw.sekunden, 21600);
        assert_eq!(open_sw.abzurechnende_sekunden, 21600);
        assert_eq!(open_sw.kommentar, Some("butido"));
    }

    #[test]
    fn creates_missing_hierarchy_when_updating() {
        let target = EntryTarget {
            abteilung: "New Dept",
            konto: "New Konto",
            unterkonto: "New Sub",
            nummer: None,
            kommentar: Some("initial work"),
            persoenlich: false,
        };

        let updated = update_xml_add_seconds(SAMPLE_XML, &target, 1200, "2026-12-21T10:00:00Z")
            .expect("update should succeed");
        let parsed = parse_xml(&updated).expect("updated XML should parse");
        assert_eq!(parsed.total_seconds(), 26880 + 1200);
        let added = parsed
            .active_entries()
            .into_iter()
            .find(|e| e.abteilung == "New Dept")
            .unwrap();
        assert_eq!(added.konto, "New Konto");
        assert_eq!(added.unterkonto, "New Sub");
        assert_eq!(added.sekunden, 1200);
        assert_eq!(added.abzurechnende_sekunden, 1200);
        assert_eq!(added.kommentar, Some("initial work"));
        assert_eq!(added.persoenlich, Some(false));
    }

    #[test]
    fn adjusts_specific_entry_by_nummer_and_clamps_at_zero() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<sctime>
 <abteilung name="A">
  <konto name="K">
   <unterkonto name="U">
    <eintrag nummer="0" sekunden="3600" abzurechnende_sekunden="3600" kommentar="first"/>
    <eintrag nummer="1" sekunden="600" abzurechnende_sekunden="300" kommentar="second"/>
   </unterkonto>
  </konto>
 </abteilung>
</sctime>"#;

        let target = EntryTarget {
            abteilung: "A",
            konto: "K",
            unterkonto: "U",
            nummer: Some(1),
            kommentar: Some("second"),
            persoenlich: true,
        };

        let updated = update_xml_adjust_seconds(xml, &target, -900, "2026-12-21T10:00:00Z")
            .expect("adjust should succeed");
        let parsed = parse_xml(&updated).expect("updated XML should parse");
        let entries = parsed.active_entries();
        assert_eq!(entries[0].sekunden, 3600);
        assert_eq!(entries[0].abzurechnende_sekunden, 3600);
        assert_eq!(entries[1].sekunden, 0);
        assert_eq!(entries[1].abzurechnende_sekunden, 0);
        assert_eq!(entries[1].kommentar, Some("second"));
    }
}
