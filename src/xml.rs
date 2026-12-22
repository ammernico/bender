use std::fs;
use std::io::Cursor;
use std::path::Path;

use anyhow::Context;
use chrono::{DateTime, SecondsFormat, Utc};
use quick_xml::events::{BytesEnd, BytesStart, BytesText, Event};
use quick_xml::{Reader, Writer, XmlVersion};
use serde::{Deserialize, Deserializer};

pub const BENDER_XML_COMMENT: &str = "bender was here";

/// Identifies the `<abteilung>/<konto>/<unterkonto>` entry to update.
#[derive(Debug, Clone, Copy)]
pub struct EntryTarget<'a> {
    pub abteilung: &'a str,
    pub konto: &'a str,
    pub unterkonto: &'a str,
    pub nummer: Option<u32>,
    pub kommentar: Option<&'a str>,
}

/// Parsed contents of an `sctime` daily XML file (`zeit-YYYY-MM-DD.xml`).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename = "sctime")]
pub struct SctimeFile {
    #[serde(
        rename = "@date",
        default,
        deserialize_with = "deserialize_opt_rfc3339"
    )]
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
    let parsed = parse_xml(&contents)
        .with_context(|| format!("failed to parse XML file '{}'", path.display()))?;
    tracing::debug!(
        path = %path.display(),
        active_entries = parsed.active_entries().len(),
        total_seconds = parsed.total_seconds(),
        "parsed XML file"
    );
    Ok(parsed)
}

/// Add `delta_seconds` to the target account entry in `path`, adding a bender
/// XML comment, stripping empty personal-account placeholders from `sctime`,
/// and omitting `persoenlich` attributes (tracked only in `config.toml`).
pub fn add_entry_seconds(
    path: &Path,
    target: &EntryTarget<'_>,
    delta_seconds: i64,
    saved_at: DateTime<Utc>,
) -> anyhow::Result<()> {
    write_entry_update_impl(
        path,
        target,
        EntryUpdate::AddSeconds {
            delta_seconds,
            clamp_zero: false,
        },
        saved_at,
    )
}

/// Add or subtract `delta_seconds` on an existing target entry in `path`.
/// When subtracting, `sekunden` and `abzurechnende_sekunden` are clamped at `0`.
pub fn adjust_entry_seconds(
    path: &Path,
    target: &EntryTarget<'_>,
    delta_seconds: i64,
    saved_at: DateTime<Utc>,
) -> anyhow::Result<()> {
    write_entry_update_impl(
        path,
        target,
        EntryUpdate::AddSeconds {
            delta_seconds,
            clamp_zero: true,
        },
        saved_at,
    )
}

/// Update the `kommentar` attribute on an existing target entry in `path`.
/// An empty/whitespace-only comment removes the attribute.
pub fn update_entry_comment(
    path: &Path,
    target: &EntryTarget<'_>,
    comment: &str,
    saved_at: DateTime<Utc>,
) -> anyhow::Result<()> {
    write_entry_update_impl(path, target, EntryUpdate::SetComment { comment }, saved_at)
}

/// Delete an existing target entry from `path`.
pub fn delete_entry(
    path: &Path,
    target: &EntryTarget<'_>,
    saved_at: DateTime<Utc>,
) -> anyhow::Result<()> {
    write_entry_update_impl(path, target, EntryUpdate::Delete, saved_at)
}

#[derive(Debug, Clone, Copy)]
enum EntryUpdate<'a> {
    AddSeconds {
        delta_seconds: i64,
        clamp_zero: bool,
    },
    SetComment {
        comment: &'a str,
    },
    Delete,
}

fn write_entry_update_impl(
    path: &Path,
    target: &EntryTarget<'_>,
    update: EntryUpdate<'_>,
    saved_at: DateTime<Utc>,
) -> anyhow::Result<()> {
    let saved_at_str = saved_at.to_rfc3339_opts(SecondsFormat::Secs, true);
    let existing = if path.exists() {
        fs::read_to_string(path)
            .with_context(|| format!("failed to read XML file '{}'", path.display()))?
    } else if matches!(update, EntryUpdate::SetComment { .. }) {
        anyhow::bail!(
            "cannot edit comment: XML file '{}' does not exist",
            path.display()
        );
    } else if matches!(update, EntryUpdate::Delete) {
        anyhow::bail!(
            "cannot delete entry: XML file '{}' does not exist",
            path.display()
        );
    } else {
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE settings>\n<!--{BENDER_XML_COMMENT}-->\n<sctime date=\"{saved_at_str}\">\n <general>\n  <aktives_konto abteilung=\"\" index=\"0\" konto=\"\" unterkonto=\"\"/>\n </general>\n <punchclock/>\n</sctime>\n"
        )
    };

    let updated = update_xml_impl(&existing, target, update, &saved_at_str)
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
    tracing::debug!(
        path = %path.display(),
        abteilung = target.abteilung,
        konto = target.konto,
        unterkonto = target.unterkonto,
        nummer = ?target.nummer,
        op = match update {
            EntryUpdate::AddSeconds { clamp_zero: false, .. } => "add_seconds",
            EntryUpdate::AddSeconds { clamp_zero: true, .. } => "adjust_seconds",
            EntryUpdate::SetComment { .. } => "set_comment",
            EntryUpdate::Delete => "delete",
        },
        "updated XML file"
    );
    Ok(())
}

/// Pure XML rewrite that adds `delta_seconds` to `target`'s matching `<eintrag>`,
/// tags the file with a bender XML comment, drops empty placeholder entries and
/// `persoenlich` attributes, and preserves all other real entries and metadata.
#[cfg_attr(not(test), allow(dead_code))]
pub fn update_xml_add_seconds(
    xml: &str,
    target: &EntryTarget<'_>,
    delta_seconds: i64,
    saved_at_rfc3339: &str,
) -> anyhow::Result<String> {
    update_xml_impl(
        xml,
        target,
        EntryUpdate::AddSeconds {
            delta_seconds,
            clamp_zero: false,
        },
        saved_at_rfc3339,
    )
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
    update_xml_impl(
        xml,
        target,
        EntryUpdate::AddSeconds {
            delta_seconds,
            clamp_zero: true,
        },
        saved_at_rfc3339,
    )
}

/// Pure XML rewrite that updates (or clears if blank) `kommentar` on an existing
/// `<eintrag>` identified by `target`.
#[cfg_attr(not(test), allow(dead_code))]
pub fn update_xml_comment(
    xml: &str,
    target: &EntryTarget<'_>,
    comment: &str,
    saved_at_rfc3339: &str,
) -> anyhow::Result<String> {
    update_xml_impl(
        xml,
        target,
        EntryUpdate::SetComment { comment },
        saved_at_rfc3339,
    )
}

/// Pure XML rewrite that deletes an existing `<eintrag>` identified by `target`.
#[cfg_attr(not(test), allow(dead_code))]
pub fn update_xml_delete_entry(
    xml: &str,
    target: &EntryTarget<'_>,
    saved_at_rfc3339: &str,
) -> anyhow::Result<String> {
    update_xml_impl(xml, target, EntryUpdate::Delete, saved_at_rfc3339)
}

struct RawAbteilung {
    attrs: Vec<(String, String)>,
    konten: Vec<RawKonto>,
}

struct RawKonto {
    attrs: Vec<(String, String)>,
    unterkonten: Vec<RawUnterkonto>,
}

struct RawUnterkonto {
    attrs: Vec<(String, String)>,
    eintraege: Vec<RawEintrag>,
}

struct RawEintrag {
    attrs: Vec<(String, String)>,
}

impl RawAbteilung {
    fn name(&self) -> Option<&str> {
        attr_value(&self.attrs, "name")
    }
}

impl RawKonto {
    fn name(&self) -> Option<&str> {
        attr_value(&self.attrs, "name")
    }
}

impl RawUnterkonto {
    fn name(&self) -> Option<&str> {
        attr_value(&self.attrs, "name")
    }
}

impl RawEintrag {
    fn nummer(&self) -> u32 {
        attr_value(&self.attrs, "nummer")
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(0)
    }

    fn sekunden(&self) -> i64 {
        attr_value(&self.attrs, "sekunden")
            .and_then(|s| s.parse::<i64>().ok())
            .unwrap_or(0)
    }

    fn abzurechnende_sekunden(&self) -> i64 {
        attr_value(&self.attrs, "abzurechnende_sekunden")
            .and_then(|s| s.parse::<i64>().ok())
            .unwrap_or(0)
    }

    fn kommentar(&self) -> Option<&str> {
        attr_value(&self.attrs, "kommentar")
    }

    fn is_empty(&self) -> bool {
        self.sekunden() == 0
            && self.abzurechnende_sekunden() == 0
            && self.kommentar().is_none_or(str::is_empty)
    }

    fn apply_delta(&mut self, delta_seconds: i64, kommentar: Option<&str>, clamp_zero: bool) {
        let apply = |existing: i64| {
            if clamp_zero && delta_seconds < 0 {
                (existing + delta_seconds).max(0)
            } else {
                existing + delta_seconds
            }
        };
        let new_sek = apply(self.sekunden()).to_string();
        let new_abz = apply(self.abzurechnende_sekunden()).to_string();
        set_attr(&mut self.attrs, "sekunden", &new_sek);
        set_attr(&mut self.attrs, "abzurechnende_sekunden", &new_abz);
        if self.kommentar().is_none_or(str::is_empty)
            && let Some(k) = kommentar
            && !k.is_empty()
        {
            set_attr(&mut self.attrs, "kommentar", k);
        }
    }

    fn set_comment(&mut self, comment: &str) {
        let trimmed = comment.trim();
        if trimmed.is_empty() {
            self.attrs.retain(|(k, _)| k != "kommentar");
        } else {
            set_attr(&mut self.attrs, "kommentar", trimmed);
        }
    }
}

fn attr_value<'a>(attrs: &'a [(String, String)], key: &str) -> Option<&'a str> {
    attrs
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
}

fn set_attr(attrs: &mut Vec<(String, String)>, key: &str, value: &str) {
    if let Some((_, existing)) = attrs.iter_mut().find(|(k, _)| k == key) {
        *existing = value.to_string();
    } else {
        attrs.push((key.to_string(), value.to_string()));
    }
}

fn collect_attrs(e: &BytesStart<'_>, drop_keys: &[&str]) -> anyhow::Result<Vec<(String, String)>> {
    let mut attrs = Vec::new();
    for attr in e.attributes() {
        let attr = attr?;
        let key = attr.key.as_ref();
        if drop_keys.contains(&key) {
            continue;
        }
        let val = attr.normalized_value(XmlVersion::Explicit1_0)?.into_owned();
        attrs.push((key.to_string(), val));
    }
    Ok(attrs)
}

fn update_xml_impl(
    xml: &str,
    target: &EntryTarget<'_>,
    update: EntryUpdate<'_>,
    saved_at_rfc3339: &str,
) -> anyhow::Result<String> {
    let mut reader = Reader::from_str(xml);
    let mut buf = Vec::new();

    let mut prologue: Vec<Event<'static>> = Vec::new();
    let mut has_bender_comment = false;
    let mut sctime_attrs: Vec<(String, String)> = Vec::new();
    let mut other_before: Vec<Vec<Event<'static>>> = Vec::new();
    let mut other_after: Vec<Vec<Event<'static>>> = Vec::new();
    let mut abteilungen: Vec<RawAbteilung> = Vec::new();

    let mut in_sctime = false;
    let mut saw_abteilung = false;
    let mut raw_element_depth = 0usize;
    let mut current_raw_element: Vec<Event<'static>> = Vec::new();
    let mut cur_abt: Option<RawAbteilung> = None;
    let mut cur_konto: Option<RawKonto> = None;
    let mut cur_unter: Option<RawUnterkonto> = None;

    loop {
        let event = reader.read_event_into(&mut buf)?;
        match event {
            Event::Eof => break,
            ev if !in_sctime => match ev {
                Event::Start(e) if e.name().as_ref() == "sctime" => {
                    sctime_attrs = collect_attrs(&e, &[])?;
                    in_sctime = true;
                }
                Event::Empty(e) if e.name().as_ref() == "sctime" => {
                    sctime_attrs = collect_attrs(&e, &[])?;
                    break;
                }
                Event::Comment(c) => {
                    if c.as_ref().contains("bender") {
                        has_bender_comment = true;
                    }
                    prologue.push(Event::Comment(c.into_owned()));
                }
                Event::Text(t) if t.as_ref().trim().is_empty() => {}
                other => {
                    prologue.push(other.into_owned());
                }
            },
            ev if raw_element_depth > 0 => {
                match &ev {
                    Event::Start(_) => raw_element_depth += 1,
                    Event::End(_) => raw_element_depth -= 1,
                    _ => {}
                }
                current_raw_element.push(ev.into_owned());
                if raw_element_depth == 0 {
                    if saw_abteilung {
                        other_after.push(std::mem::take(&mut current_raw_element));
                    } else {
                        other_before.push(std::mem::take(&mut current_raw_element));
                    }
                }
            }
            Event::Start(e) => match e.name().as_ref() {
                "abteilung" => {
                    saw_abteilung = true;
                    cur_abt = Some(RawAbteilung {
                        attrs: collect_attrs(&e, &[])?,
                        konten: Vec::new(),
                    });
                }
                "konto" => {
                    cur_konto = Some(RawKonto {
                        attrs: collect_attrs(&e, &[])?,
                        unterkonten: Vec::new(),
                    });
                }
                "unterkonto" => {
                    cur_unter = Some(RawUnterkonto {
                        attrs: collect_attrs(&e, &["persoenlich"])?,
                        eintraege: Vec::new(),
                    });
                }
                "eintrag" => {
                    if let Some(unter) = &mut cur_unter {
                        unter.eintraege.push(RawEintrag {
                            attrs: collect_attrs(&e, &["persoenlich"])?,
                        });
                    }
                }
                _ => {
                    raw_element_depth = 1;
                    current_raw_element.push(Event::Start(e.into_owned()));
                }
            },
            Event::Empty(e) => match e.name().as_ref() {
                "abteilung" => {
                    saw_abteilung = true;
                    abteilungen.push(RawAbteilung {
                        attrs: collect_attrs(&e, &[])?,
                        konten: Vec::new(),
                    });
                }
                "konto" => {
                    if let Some(abt) = &mut cur_abt {
                        abt.konten.push(RawKonto {
                            attrs: collect_attrs(&e, &[])?,
                            unterkonten: Vec::new(),
                        });
                    }
                }
                "unterkonto" => {
                    if let Some(konto) = &mut cur_konto {
                        konto.unterkonten.push(RawUnterkonto {
                            attrs: collect_attrs(&e, &["persoenlich"])?,
                            eintraege: Vec::new(),
                        });
                    }
                }
                "eintrag" => {
                    if let Some(unter) = &mut cur_unter {
                        unter.eintraege.push(RawEintrag {
                            attrs: collect_attrs(&e, &["persoenlich"])?,
                        });
                    }
                }
                _ => {
                    let node = vec![Event::Empty(e.into_owned())];
                    if saw_abteilung {
                        other_after.push(node);
                    } else {
                        other_before.push(node);
                    }
                }
            },
            Event::End(e) => match e.name().as_ref() {
                "unterkonto" => {
                    if let (Some(konto), Some(unter)) = (&mut cur_konto, cur_unter.take()) {
                        konto.unterkonten.push(unter);
                    }
                }
                "konto" => {
                    if let (Some(abt), Some(konto)) = (&mut cur_abt, cur_konto.take()) {
                        abt.konten.push(konto);
                    }
                }
                "abteilung" => {
                    if let Some(abt) = cur_abt.take() {
                        abteilungen.push(abt);
                    }
                }
                "sctime" => break,
                _ => {}
            },
            Event::Comment(c) if c.as_ref().contains("bender") => {
                has_bender_comment = true;
            }
            _ => {}
        }
        buf.clear();
    }

    set_attr(&mut sctime_attrs, "date", saved_at_rfc3339);

    // Apply update to matching entry; create missing hierarchy only when adding time.
    match update {
        EntryUpdate::Delete => {
            let abt = abteilungen
                .iter_mut()
                .find(|a| a.name() == Some(target.abteilung))
                .with_context(|| format!("abteilung '{}' not found", target.abteilung))?;
            let konto = abt
                .konten
                .iter_mut()
                .find(|k| k.name() == Some(target.konto))
                .with_context(|| format!("konto '{}' not found", target.konto))?;
            let unter = konto
                .unterkonten
                .iter_mut()
                .find(|u| u.name() == Some(target.unterkonto))
                .with_context(|| format!("unterkonto '{}' not found", target.unterkonto))?;
            let expected_nummer = target.nummer;
            let idx = unter
                .eintraege
                .iter()
                .position(|e| match expected_nummer {
                    Some(n) => e.nummer() == n,
                    None => true,
                })
                .with_context(|| {
                    format!(
                        "entry #{} not found in '{} / {} / {}'",
                        expected_nummer.unwrap_or(0),
                        target.abteilung,
                        target.konto,
                        target.unterkonto
                    )
                })?;
            unter.eintraege.remove(idx);
        }
        EntryUpdate::SetComment { comment } => {
            let abt = abteilungen
                .iter_mut()
                .find(|a| a.name() == Some(target.abteilung))
                .with_context(|| format!("abteilung '{}' not found", target.abteilung))?;
            let konto = abt
                .konten
                .iter_mut()
                .find(|k| k.name() == Some(target.konto))
                .with_context(|| format!("konto '{}' not found", target.konto))?;
            let unter = konto
                .unterkonten
                .iter_mut()
                .find(|u| u.name() == Some(target.unterkonto))
                .with_context(|| format!("unterkonto '{}' not found", target.unterkonto))?;
            let expected_nummer = target.nummer;
            let eintrag = unter
                .eintraege
                .iter_mut()
                .find(|e| match expected_nummer {
                    Some(n) => e.nummer() == n,
                    None => true,
                })
                .with_context(|| {
                    format!(
                        "entry #{} not found in '{} / {} / {}'",
                        expected_nummer.unwrap_or(0),
                        target.abteilung,
                        target.konto,
                        target.unterkonto
                    )
                })?;
            eintrag.set_comment(comment);
        }
        EntryUpdate::AddSeconds {
            delta_seconds,
            clamp_zero,
        } => {
            let abt = if let Some(existing) = abteilungen
                .iter_mut()
                .find(|a| a.name() == Some(target.abteilung))
            {
                existing
            } else {
                abteilungen.push(RawAbteilung {
                    attrs: vec![("name".to_string(), target.abteilung.to_string())],
                    konten: Vec::new(),
                });
                abteilungen.last_mut().unwrap()
            };

            let konto = if let Some(existing) = abt
                .konten
                .iter_mut()
                .find(|k| k.name() == Some(target.konto))
            {
                existing
            } else {
                abt.konten.push(RawKonto {
                    attrs: vec![("name".to_string(), target.konto.to_string())],
                    unterkonten: Vec::new(),
                });
                abt.konten.last_mut().unwrap()
            };

            let unter = if let Some(existing) = konto
                .unterkonten
                .iter_mut()
                .find(|u| u.name() == Some(target.unterkonto))
            {
                existing
            } else {
                konto.unterkonten.push(RawUnterkonto {
                    attrs: vec![("name".to_string(), target.unterkonto.to_string())],
                    eintraege: Vec::new(),
                });
                konto.unterkonten.last_mut().unwrap()
            };

            let eintrag = if let Some(expected_nummer) = target.nummer {
                if let Some(existing) = unter
                    .eintraege
                    .iter_mut()
                    .find(|e| e.nummer() == expected_nummer)
                {
                    existing
                } else {
                    unter.eintraege.push(RawEintrag {
                        attrs: vec![("nummer".to_string(), expected_nummer.to_string())],
                    });
                    unter.eintraege.last_mut().unwrap()
                }
            } else {
                // When tracking by account without an explicit `nummer`, keep entries
                // with different comments separate by matching on comment text.
                let wanted_comment = target.kommentar.map(str::trim).unwrap_or("");
                let matched_idx = unter
                    .eintraege
                    .iter()
                    .position(|e| e.kommentar().map(str::trim).unwrap_or("") == wanted_comment);
                if let Some(idx) = matched_idx {
                    &mut unter.eintraege[idx]
                } else {
                    let next_nummer = unter
                        .eintraege
                        .iter()
                        .map(RawEintrag::nummer)
                        .max()
                        .map(|n| n + 1)
                        .unwrap_or(0);
                    unter.eintraege.push(RawEintrag {
                        attrs: vec![("nummer".to_string(), next_nummer.to_string())],
                    });
                    unter.eintraege.last_mut().unwrap()
                }
            };
            eintrag.apply_delta(delta_seconds, target.kommentar, clamp_zero);
        }
    }

    // Strip empty placeholder entries (e.g. personal accounts carried over by sctime).
    for abt in &mut abteilungen {
        for konto in &mut abt.konten {
            for unter in &mut konto.unterkonten {
                unter.eintraege.retain(|e| !e.is_empty());
            }
            konto.unterkonten.retain(|u| !u.eintraege.is_empty());
        }
        abt.konten.retain(|k| !k.unterkonten.is_empty());
    }
    abteilungen.retain(|a| !a.konten.is_empty());

    // Emit clean XML with the bender comment once.
    let mut writer = Writer::new(Cursor::new(Vec::new()));
    let mut wrote_comment = has_bender_comment;
    for ev in prologue {
        let needs_newline = matches!(ev, Event::Decl(_) | Event::DocType(_) | Event::Comment(_));
        writer.write_event(ev)?;
        if needs_newline {
            writer.write_event(Event::Text(BytesText::new("\n")))?;
        }
    }
    if !wrote_comment {
        writer.write_event(Event::Comment(BytesText::new(BENDER_XML_COMMENT)))?;
        writer.write_event(Event::Text(BytesText::new("\n")))?;
        wrote_comment = true;
    }
    let _ = wrote_comment;

    let mut root = BytesStart::new("sctime");
    for (k, v) in &sctime_attrs {
        root.push_attribute((k.as_str(), v.as_str()));
    }
    writer.write_event(Event::Start(root))?;
    writer.write_event(Event::Text(BytesText::new("\n")))?;

    for node in other_before {
        write_raw_node(&mut writer, node)?;
    }

    for abt in &abteilungen {
        writer.write_event(Event::Text(BytesText::new(" ")))?;
        let mut el = BytesStart::new("abteilung");
        for (k, v) in &abt.attrs {
            el.push_attribute((k.as_str(), v.as_str()));
        }
        writer.write_event(Event::Start(el))?;
        writer.write_event(Event::Text(BytesText::new("\n")))?;

        for konto in &abt.konten {
            writer.write_event(Event::Text(BytesText::new("  ")))?;
            let mut el = BytesStart::new("konto");
            for (k, v) in &konto.attrs {
                el.push_attribute((k.as_str(), v.as_str()));
            }
            writer.write_event(Event::Start(el))?;
            writer.write_event(Event::Text(BytesText::new("\n")))?;

            for unter in &konto.unterkonten {
                writer.write_event(Event::Text(BytesText::new("   ")))?;
                let mut el = BytesStart::new("unterkonto");
                for (k, v) in &unter.attrs {
                    el.push_attribute((k.as_str(), v.as_str()));
                }
                writer.write_event(Event::Start(el))?;
                writer.write_event(Event::Text(BytesText::new("\n")))?;

                for eintrag in &unter.eintraege {
                    writer.write_event(Event::Text(BytesText::new("    ")))?;
                    let mut el = BytesStart::new("eintrag");
                    for (k, v) in &eintrag.attrs {
                        el.push_attribute((k.as_str(), v.as_str()));
                    }
                    writer.write_event(Event::Empty(el))?;
                    writer.write_event(Event::Text(BytesText::new("\n")))?;
                }

                writer.write_event(Event::Text(BytesText::new("   ")))?;
                writer.write_event(Event::End(BytesEnd::new("unterkonto")))?;
                writer.write_event(Event::Text(BytesText::new("\n")))?;
            }

            writer.write_event(Event::Text(BytesText::new("  ")))?;
            writer.write_event(Event::End(BytesEnd::new("konto")))?;
            writer.write_event(Event::Text(BytesText::new("\n")))?;
        }

        writer.write_event(Event::Text(BytesText::new(" ")))?;
        writer.write_event(Event::End(BytesEnd::new("abteilung")))?;
        writer.write_event(Event::Text(BytesText::new("\n")))?;
    }

    for node in other_after {
        write_raw_node(&mut writer, node)?;
    }

    writer.write_event(Event::End(BytesEnd::new("sctime")))?;
    writer.write_event(Event::Text(BytesText::new("\n")))?;

    let bytes = writer.into_inner().into_inner();
    String::from_utf8(bytes).context("updated XML is not valid UTF-8")
}

fn write_raw_node(
    writer: &mut Writer<Cursor<Vec<u8>>>,
    events: Vec<Event<'static>>,
) -> anyhow::Result<()> {
    writer.write_event(Event::Text(BytesText::new(" ")))?;
    for ev in events {
        writer.write_event(ev)?;
    }
    writer.write_event(Event::Text(BytesText::new("\n")))?;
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
    fn updates_entry_adds_bender_comment_and_strips_personal_placeholders() {
        let target = EntryTarget {
            abteilung: "Planet Express",
            konto: "robot-bending",
            unterkonto: "Girder_Bending_3026",
            nummer: None,
            kommentar: Some("bend girders"),
        };

        let updated = update_xml_add_seconds(SAMPLE_XML, &target, 600, "2026-12-21T10:00:00Z")
            .expect("update should succeed");
        assert!(updated.contains("<!DOCTYPE settings>"));
        assert!(updated.contains(&format!("<!--{BENDER_XML_COMMENT}-->")));
        assert!(updated.contains("<general>"));
        assert!(updated.contains("<punchclock/>"));
        assert!(!updated.contains("persoenlich="));
        assert!(!updated.contains("MomCorp"));
        assert!(!updated.contains("Central Bureaucracy"));

        // Updating a second time must not duplicate the bender comment.
        let updated_twice = update_xml_add_seconds(&updated, &target, 60, "2026-12-21T10:01:00Z")
            .expect("second update should succeed");
        assert_eq!(
            updated_twice
                .matches(&format!("<!--{BENDER_XML_COMMENT}-->"))
                .count(),
            1
        );

        let parsed = parse_xml(&updated_twice).expect("updated XML should parse");
        assert_eq!(
            parsed.date.unwrap().to_rfc3339(),
            "2026-12-21T10:01:00+00:00"
        );
        assert_eq!(parsed.abteilungen.len(), 1);
        assert_eq!(parsed.total_seconds(), 26880 + 660);
        let bending = parsed
            .active_entries()
            .into_iter()
            .find(|e| e.unterkonto == "Girder_Bending_3026")
            .unwrap();
        assert_eq!(bending.sekunden, 21660);
        assert_eq!(bending.abzurechnende_sekunden, 21660);
        assert_eq!(bending.kommentar, Some("bend girders"));
        assert_eq!(bending.persoenlich, None);
    }

    #[test]
    fn creates_missing_hierarchy_without_personal_placeholders() {
        let target = EntryTarget {
            abteilung: "New Dept",
            konto: "New Konto",
            unterkonto: "New Sub",
            nummer: None,
            kommentar: Some("initial work"),
        };

        let updated = update_xml_add_seconds(SAMPLE_XML, &target, 1200, "2026-12-21T10:00:00Z")
            .expect("update should succeed");
        assert!(updated.contains(&format!("<!--{BENDER_XML_COMMENT}-->")));
        assert!(!updated.contains("persoenlich="));
        assert!(!updated.contains("MomCorp"));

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
        assert_eq!(added.persoenlich, None);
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

    #[test]
    fn updates_comment_for_specific_entry_among_same_account_entries() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE settings>
<sctime>
 <abteilung name="A">
  <konto name="K">
   <unterkonto name="U">
    <eintrag nummer="0" sekunden="3600" abzurechnende_sekunden="3600" kommentar="first"/>
    <eintrag nummer="1" sekunden="1800" abzurechnende_sekunden="1800" kommentar="second"/>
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
        };

        let updated = update_xml_comment(xml, &target, "renamed task", "2026-12-22T09:00:00Z")
            .expect("comment update should succeed");
        let parsed = parse_xml(&updated).expect("updated XML should parse");
        let entries = parsed.active_entries();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].nummer, 0);
        assert_eq!(entries[0].sekunden, 3600);
        assert_eq!(entries[0].kommentar, Some("first"));
        assert_eq!(entries[1].nummer, 1);
        assert_eq!(entries[1].sekunden, 1800);
        assert_eq!(entries[1].kommentar, Some("renamed task"));

        // Clearing a comment removes the attribute while keeping booked seconds.
        let cleared = update_xml_comment(&updated, &target, "   ", "2026-12-22T09:01:00Z")
            .expect("comment clear should succeed");
        let parsed2 = parse_xml(&cleared).expect("cleared XML should parse");
        let entries2 = parsed2.active_entries();
        assert_eq!(entries2[1].sekunden, 1800);
        assert_eq!(entries2[1].kommentar, None);
    }

    #[test]
    fn separates_entries_with_different_comments_for_same_account() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<sctime>
 <abteilung name="A">
  <konto name="K">
   <unterkonto name="U">
    <eintrag nummer="0" sekunden="3600" abzurechnende_sekunden="3600" kommentar="bugfix"/>
   </unterkonto>
  </konto>
 </abteilung>
</sctime>"#;

        let review = EntryTarget {
            abteilung: "A",
            konto: "K",
            unterkonto: "U",
            nummer: None,
            kommentar: Some("code review"),
        };
        let after_review = update_xml_add_seconds(xml, &review, 1200, "2026-12-22T09:00:00Z")
            .expect("adding different comment entry should succeed");
        let after_more_bugfix = update_xml_add_seconds(
            &after_review,
            &EntryTarget {
                abteilung: "A",
                konto: "K",
                unterkonto: "U",
                nummer: None,
                kommentar: Some("bugfix"),
            },
            600,
            "2026-12-22T09:10:00Z",
        )
        .expect("adding to matching comment entry should succeed");

        let parsed = parse_xml(&after_more_bugfix).expect("updated XML should parse");
        let entries = parsed.active_entries();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].nummer, 0);
        assert_eq!(entries[0].sekunden, 4200);
        assert_eq!(entries[0].kommentar, Some("bugfix"));
        assert_eq!(entries[1].nummer, 1);
        assert_eq!(entries[1].sekunden, 1200);
        assert_eq!(entries[1].kommentar, Some("code review"));
    }

    #[test]
    fn errors_when_editing_comment_for_missing_entry() {
        let target = EntryTarget {
            abteilung: "Missing",
            konto: "K",
            unterkonto: "U",
            nummer: Some(0),
            kommentar: None,
        };
        assert!(update_xml_comment(SAMPLE_XML, &target, "note", "2026-12-22T09:00:00Z").is_err());
    }

    #[test]
    fn deletes_specific_entry_and_prunes_empty_hierarchy() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE settings>
<sctime>
 <abteilung name="A">
  <konto name="K">
   <unterkonto name="U">
    <eintrag nummer="0" sekunden="3600" abzurechnende_sekunden="3600" kommentar="first"/>
    <eintrag nummer="1" sekunden="1800" abzurechnende_sekunden="1800" kommentar="second"/>
   </unterkonto>
  </konto>
 </abteilung>
</sctime>"#;

        let target_first = EntryTarget {
            abteilung: "A",
            konto: "K",
            unterkonto: "U",
            nummer: Some(0),
            kommentar: Some("first"),
        };
        let after_first = update_xml_delete_entry(xml, &target_first, "2026-12-22T17:00:00Z")
            .expect("delete should succeed");
        let parsed = parse_xml(&after_first).expect("updated XML should parse");
        let entries = parsed.active_entries();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].nummer, 1);
        assert_eq!(entries[0].kommentar, Some("second"));
        assert_eq!(parsed.total_seconds(), 1800);

        let target_second = EntryTarget {
            abteilung: "A",
            konto: "K",
            unterkonto: "U",
            nummer: Some(1),
            kommentar: Some("second"),
        };
        let after_second =
            update_xml_delete_entry(&after_first, &target_second, "2026-12-22T17:01:00Z")
                .expect("delete second should succeed");
        let parsed2 = parse_xml(&after_second).expect("updated XML should parse");
        assert!(parsed2.active_entries().is_empty());
        assert!(parsed2.abteilungen.is_empty());
        assert!(!after_second.contains("<abteilung"));
    }

    #[test]
    fn errors_when_deleting_missing_entry() {
        let target = EntryTarget {
            abteilung: "Planet Express",
            konto: "deliveries",
            unterkonto: "Space_Route_3026",
            nummer: Some(99),
            kommentar: None,
        };
        assert!(update_xml_delete_entry(SAMPLE_XML, &target, "2026-12-22T17:00:00Z").is_err());
    }
}
