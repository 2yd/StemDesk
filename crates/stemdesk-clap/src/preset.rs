//! Surge XT `.fxp` XML macro inspection/patching and generic CLAP state loading.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use quick_xml::events::{BytesStart, Event};
use quick_xml::{Reader, Writer, XmlVersion};
use serde::{Deserialize, Serialize};

use crate::ClapError;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SurgePatchInfo {
    pub name: Option<String>,
    pub macros: BTreeMap<String, f64>,
    pub bipolar_macros: BTreeMap<String, bool>,
}

#[derive(Debug, Clone)]
pub enum PresetSource {
    Default,
    SurgeFxp {
        path: PathBuf,
        macros: BTreeMap<String, f64>,
    },
    ClapStateFile(PathBuf),
    ClapStateBytes(Vec<u8>),
}

/// Inspects a Surge XT `.fxp` file without loading any plugin binary (powers `desk patch`).
pub fn inspect_surge_fxp(path: &Path) -> Result<SurgePatchInfo, ClapError> {
    let bytes = std::fs::read(path)?;
    let (_, info) = patch_surge_fxp(&bytes, &BTreeMap::new(), true)?;
    Ok(info)
}

/// Validates a Surge XT `.fxp` file and any requested macro overrides without loading the plugin.
pub fn validate_surge_fxp(
    path: &Path,
    macros: &BTreeMap<String, f64>,
    allow_bipolar: bool,
) -> Result<SurgePatchInfo, ClapError> {
    let bytes = std::fs::read(path)?;
    let (_, info) = patch_surge_fxp(&bytes, macros, allow_bipolar)?;
    Ok(info)
}

/// Parses a Surge XT `.fxp` binary, optionally overrides macro values in `<customcontroller>`,
/// preserves any binary wavetable payload after `bytes[92 + xml_size..]`, and returns
/// `(clap_state_payload_from_offset_60, SurgePatchInfo)`.
pub fn patch_surge_fxp(
    bytes: &[u8],
    macros: &BTreeMap<String, f64>,
    allow_bipolar: bool,
) -> Result<(Vec<u8>, SurgePatchInfo), ClapError> {
    if bytes.len() < 92 || &bytes[0..4] != b"CcnK" || &bytes[60..64] != b"sub3" {
        return Err(ClapError::Message(
            "Expected Surge XT FXP binary (missing CcnK/sub3 header)".into(),
        ));
    }

    let xml_size = u32::from_le_bytes(
        bytes[64..68]
            .try_into()
            .expect("fixed 4-byte slice for XML size"),
    ) as usize;
    let xml_end = 92usize
        .checked_add(xml_size)
        .ok_or_else(|| ClapError::Message("Surge XT FXP XML size overflow".into()))?;
    if xml_end > bytes.len() {
        return Err(ClapError::Message(format!(
            "Truncated Surge XT FXP XML chunk (declared {xml_size} bytes, file len {})",
            bytes.len()
        )));
    }

    let xml_raw = &bytes[92..xml_end];
    let xml_trimmed = xml_raw
        .iter()
        .rposition(|&b| b != 0)
        .map(|i| &xml_raw[..=i])
        .unwrap_or(&[]);
    let tail_extra = &bytes[xml_end..];

    let mut reader = Reader::from_reader(xml_trimmed);
    let mut writer = Writer::new(Vec::with_capacity(xml_trimmed.len() + 128));

    let mut in_customcontroller = false;
    let mut patch_name: Option<String> = None;
    let mut found_macros: BTreeMap<String, f64> = BTreeMap::new();
    let mut bipolar_macros: BTreeMap<String, bool> = BTreeMap::new();
    let mut matched_keys: BTreeMap<String, bool> =
        macros.keys().map(|k| (k.clone(), false)).collect();

    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => match e.name().as_ref() {
                "customcontroller" => {
                    in_customcontroller = true;
                    writer
                        .write_event(Event::Start(e))
                        .map_err(|err| ClapError::Message(format!("XML write error: {err}")))?;
                }
                "meta" => {
                    extract_meta_name(&e, &mut patch_name)?;
                    writer
                        .write_event(Event::Start(e))
                        .map_err(|err| ClapError::Message(format!("XML write error: {err}")))?;
                }
                "entry" if in_customcontroller => {
                    let rewritten = process_macro_entry(
                        &e,
                        macros,
                        allow_bipolar,
                        &mut found_macros,
                        &mut bipolar_macros,
                        &mut matched_keys,
                    )?;
                    match rewritten {
                        Some(new_elem) => writer
                            .write_event(Event::Start(new_elem))
                            .map_err(|err| ClapError::Message(format!("XML write error: {err}")))?,
                        None => writer
                            .write_event(Event::Start(e))
                            .map_err(|err| ClapError::Message(format!("XML write error: {err}")))?,
                    }
                }
                _ => {
                    writer
                        .write_event(Event::Start(e))
                        .map_err(|err| ClapError::Message(format!("XML write error: {err}")))?;
                }
            },
            Ok(Event::End(e)) => {
                if e.name().as_ref() == "customcontroller" {
                    in_customcontroller = false;
                }
                writer
                    .write_event(Event::End(e))
                    .map_err(|err| ClapError::Message(format!("XML write error: {err}")))?;
            }
            Ok(Event::Empty(e)) => match e.name().as_ref() {
                "meta" => {
                    extract_meta_name(&e, &mut patch_name)?;
                    writer
                        .write_event(Event::Empty(e))
                        .map_err(|err| ClapError::Message(format!("XML write error: {err}")))?;
                }
                "entry" if in_customcontroller => {
                    let rewritten = process_macro_entry(
                        &e,
                        macros,
                        allow_bipolar,
                        &mut found_macros,
                        &mut bipolar_macros,
                        &mut matched_keys,
                    )?;
                    match rewritten {
                        Some(new_elem) => writer
                            .write_event(Event::Empty(new_elem))
                            .map_err(|err| ClapError::Message(format!("XML write error: {err}")))?,
                        None => writer
                            .write_event(Event::Empty(e))
                            .map_err(|err| ClapError::Message(format!("XML write error: {err}")))?,
                    }
                }
                _ => {
                    writer
                        .write_event(Event::Empty(e))
                        .map_err(|err| ClapError::Message(format!("XML write error: {err}")))?;
                }
            },
            Ok(Event::Eof) => break,
            Ok(other) => {
                writer
                    .write_event(other)
                    .map_err(|err| ClapError::Message(format!("XML write error: {err}")))?;
            }
            Err(err) => {
                return Err(ClapError::Message(format!(
                    "Malformed Surge XT FXP XML: {err}"
                )));
            }
        }
    }

    for (name, matched) in &matched_keys {
        if !*matched {
            let available: Vec<&str> = found_macros.keys().map(String::as_str).collect();
            return Err(ClapError::Message(format!(
                "No macro '{name}' in Surge XT preset (available: {available:?})"
            )));
        }
    }

    let new_xml = writer.into_inner();
    let new_xml_len = u32::try_from(new_xml.len())
        .map_err(|_| ClapError::Message("Patched Surge XT XML exceeds u32 length".into()))?;

    let mut clap_state = Vec::with_capacity(32 + new_xml.len() + tail_extra.len());
    clap_state.extend_from_slice(&bytes[60..64]);
    clap_state.extend_from_slice(&new_xml_len.to_le_bytes());
    clap_state.extend_from_slice(&bytes[68..92]);
    clap_state.extend_from_slice(&new_xml);
    clap_state.extend_from_slice(tail_extra);

    Ok((
        clap_state,
        SurgePatchInfo {
            name: patch_name,
            macros: found_macros,
            bipolar_macros,
        },
    ))
}

fn extract_meta_name(
    elem: &BytesStart<'_>,
    patch_name: &mut Option<String>,
) -> Result<(), ClapError> {
    for attr in elem.attributes() {
        let attr = attr.map_err(|e| ClapError::Message(format!("XML attr error: {e}")))?;
        if attr.key.as_ref() == "name" {
            let val = attr
                .normalized_value(XmlVersion::Implicit1_0)
                .map_err(|e| ClapError::Message(format!("XML attr decode error: {e}")))?;
            let trimmed = val.trim().to_owned();
            if !trimmed.is_empty() {
                *patch_name = Some(trimmed);
            }
        }
    }
    Ok(())
}

fn process_macro_entry(
    elem: &BytesStart<'_>,
    overrides: &BTreeMap<String, f64>,
    allow_bipolar: bool,
    found_macros: &mut BTreeMap<String, f64>,
    bipolar_macros: &mut BTreeMap<String, bool>,
    matched_keys: &mut BTreeMap<String, bool>,
) -> Result<Option<BytesStart<'static>>, ClapError> {
    let mut label = String::new();
    let mut val_str = String::new();
    let mut bipolar = false;

    for attr in elem.attributes() {
        let attr = attr.map_err(|e| ClapError::Message(format!("XML attr error: {e}")))?;
        match attr.key.as_ref() {
            "label" => {
                label = attr
                    .normalized_value(XmlVersion::Implicit1_0)
                    .map_err(|e| ClapError::Message(format!("XML attr decode error: {e}")))?
                    .into_owned();
            }
            "v" => {
                val_str = attr
                    .normalized_value(XmlVersion::Implicit1_0)
                    .map_err(|e| ClapError::Message(format!("XML attr decode error: {e}")))?
                    .into_owned();
            }
            "bipolar" => {
                let b = attr
                    .normalized_value(XmlVersion::Implicit1_0)
                    .map_err(|e| ClapError::Message(format!("XML attr decode error: {e}")))?;
                bipolar = b.trim() == "1" || b.trim().eq_ignore_ascii_case("true");
            }
            _ => {}
        }
    }

    if label.is_empty() || label == "-" {
        return Ok(None);
    }

    let current_val = val_str.parse::<f64>().unwrap_or(0.0);
    bipolar_macros.insert(label.clone(), bipolar);

    if let Some(&override_val) = overrides.get(&label) {
        if !override_val.is_finite() {
            return Err(ClapError::Message(format!(
                "Macro '{label}' value must be finite"
            )));
        }
        let min_v = if allow_bipolar && bipolar { -1.0 } else { 0.0 };
        if !(min_v..=1.0).contains(&override_val) {
            return Err(ClapError::Message(format!(
                "Macro '{label}' value {override_val} out of range [{min_v}, 1.0]"
            )));
        }
        if let Some(m) = matched_keys.get_mut(&label) {
            *m = true;
        }
        found_macros.insert(label, override_val);

        let mut new_elem = BytesStart::new("entry");
        let mut wrote_v = false;
        let formatted = format!("{override_val:.14}");
        for attr in elem.attributes() {
            let attr = attr.map_err(|e| ClapError::Message(format!("XML attr error: {e}")))?;
            if attr.key.as_ref() == "v" {
                new_elem.push_attribute(("v", formatted.as_str()));
                wrote_v = true;
            } else {
                let k = attr.key.as_ref().to_owned();
                let v = attr
                    .normalized_value(XmlVersion::Implicit1_0)
                    .map_err(|e| ClapError::Message(format!("XML attr decode error: {e}")))?
                    .into_owned();
                new_elem.push_attribute((k.as_str(), v.as_str()));
            }
        }
        if !wrote_v {
            new_elem.push_attribute(("v", formatted.as_str()));
        }
        Ok(Some(new_elem.into_owned()))
    } else {
        found_macros.insert(label, current_val);
        Ok(None)
    }
}

pub(crate) fn resolve_state_bytes(
    preset: &PresetSource,
    allow_bipolar: bool,
) -> Result<Option<Vec<u8>>, ClapError> {
    match preset {
        PresetSource::Default => Ok(None),
        PresetSource::SurgeFxp { path, macros } => {
            let raw = std::fs::read(path)?;
            let (state, _) = patch_surge_fxp(&raw, macros, allow_bipolar)?;
            Ok(Some(state))
        }
        PresetSource::ClapStateFile(path) => Ok(Some(std::fs::read(path)?)),
        PresetSource::ClapStateBytes(bytes) => Ok(Some(bytes.clone())),
    }
}
