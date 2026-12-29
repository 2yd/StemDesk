use std::{collections::BTreeMap, fs, path::Path};

use crate::diagnostic::failure;
use crate::mutate::{get, revision};
use anyhow::Result;
use serde_json::{Value, json};
use stemdesk_schema::{AudioAnalysis, RenderReport, json_schema};

const INSTRUMENT_TYPES: &[(&str, &str)] = &[
    ("file", "AudioClipSpec"),
    ("stack", "StackSpec"),
    ("sampler", "SamplerSpec"),
    ("modular", "ModularSpec"),
    ("drum_rack", "DrumRackSpec"),
    ("clap", "ClapInstrumentSpec"),
];

pub fn read(file: &Path, keys: &[String]) -> Result<Value> {
    let text = fs::read_to_string(file)?;
    let root: Value = serde_json::from_str(&text)?;
    let mut fields = BTreeMap::new();
    for key in keys {
        fields.insert(key, get(&root, key)?);
    }
    Ok(json!({"rev":revision(&text),"values":fields}))
}

fn find_oneof<'a>(defs: &'a Value, group: &str, name: &str) -> Option<&'a Value> {
    defs[group]["oneOf"]
        .as_array()?
        .iter()
        .find(|s| s["properties"]["type"]["const"] == name)
}

/// Slice a type out of the published schema, including exactly its transitive definitions.
/// Supports `$defs` names, FX types, modular node types, instrument names, and
/// `fx.` / `node.` / `instrument.` disambiguation prefixes.
pub fn schema(kind: Option<&str>) -> Result<Value> {
    let full = serde_json::to_value(json_schema())?;
    let Some(kind) = kind else { return Ok(full) };
    let defs = &full["$defs"];
    let (prefix, raw_name) = kind.split_once('.').unwrap_or(("", kind));
    let name = match raw_name {
        "compressor" => "compress",
        "oscillator" => "osc",
        "limiter" => "limit",
        "reverb" => "room",
        other => other,
    };

    let found = match prefix {
        "fx" => find_oneof(defs, "FxSpec", name),
        "node" => find_oneof(defs, "ModularNodeSpec", name),
        "instrument" => INSTRUMENT_TYPES
            .iter()
            .find(|(k, _)| *k == name)
            .and_then(|(_, ty)| defs.get(*ty)),
        "" => defs
            .get(kind)
            .or_else(|| find_oneof(defs, "FxSpec", name))
            .or_else(|| find_oneof(defs, "ModularNodeSpec", name))
            .or_else(|| {
                INSTRUMENT_TYPES
                    .iter()
                    .find(|(k, _)| *k == name)
                    .and_then(|(_, ty)| defs.get(*ty))
            }),
        _ => None,
    };

    let mut result = found
        .ok_or_else(|| {
            failure(
                "UNKNOWN_TYPE",
                json!({"type": kind}),
                "Unknown definition, FX, node, or instrument type",
            )
        })?
        .clone();

    let mut needed = BTreeMap::new();
    fn collect<'a>(v: &Value, defs: &'a Value, needed: &mut BTreeMap<String, &'a Value>) {
        match v {
            Value::Object(map) => {
                if let Some(name) = v["$ref"].as_str().and_then(|r| r.strip_prefix("#/$defs/"))
                    && !needed.contains_key(name)
                {
                    needed.insert(name.to_owned(), &defs[name]);
                    collect(&defs[name], defs, needed);
                }
                for val in map.values() {
                    collect(val, defs, needed);
                }
            }
            Value::Array(items) => {
                for val in items {
                    collect(val, defs, needed);
                }
            }
            _ => {}
        }
    }
    collect(&result, defs, &mut needed);
    result["$schema"] = full["$schema"].clone();
    if !needed.is_empty() {
        result["$defs"] = json!(needed);
    }
    Ok(result)
}

pub fn summary(report: &RenderReport, focus: Option<&str>) -> Value {
    let mut result = json!({
        "path":report.path,"report":report.report,"preview":report.preview,
        "mix":{"lufs_i":report.mix.lufs_i,"true_peak_dbtp":report.mix.true_peak_dbtp,
               "sub_mono_safe":report.mix.sub_mono_safe},
        "safety_gain_db":report.safety_gain_db,"warnings":report.warnings,"cache":report.cache
    });
    if let Some(owner) = focus {
        result["fx_telemetry"] = json!(report.fx_telemetry.get(owner));
    }
    result
}

pub fn load_report(path: &Path) -> Result<RenderReport> {
    let file = if path.is_dir() {
        path.join("report.json")
    } else {
        path.to_owned()
    };
    Ok(serde_json::from_slice(&fs::read(file)?)?)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReportView {
    Default,
    Timing,
    Masking,
    Peaks,
    Bars,
    TracksSummary,
}

fn channel_analysis<'a>(report: &'a RenderReport, name: &str) -> Result<&'a AudioAnalysis> {
    if name == "master" {
        Ok(&report.mix)
    } else {
        report
            .tracks
            .get(name)
            .or_else(|| report.buses.get(name))
            .ok_or_else(|| {
                failure(
                    "TRACK_NOT_FOUND",
                    json!({"track": name}),
                    "Unknown track or bus",
                )
            })
    }
}

fn compact_channel_vitals(a: &AudioAnalysis) -> Value {
    json!({
        "lufs_i": a.lufs_i,
        "rms_dbfs": a.rms_dbfs,
        "peak_dbfs": a.peak_dbfs,
        "true_peak_dbtp": a.true_peak_dbtp,
        "correlation": a.correlation,
        "sub_mono_safe": a.sub_mono_safe,
        "warnings": a.warnings.len(),
    })
}

pub fn report(
    path: &Path,
    owner: Option<&str>,
    fx: Option<&str>,
    view: ReportView,
) -> Result<Value> {
    let report = load_report(path)?;
    match view {
        ReportView::Timing => {
            return Ok(json!({
                "timing_ms": report.timing_ms,
                "range": report.render_range,
                "cache": report.cache,
            }));
        }
        ReportView::Masking => {
            return Ok(json!({
                "preview": report.preview,
                "masking_clashes": report.masking_clashes,
            }));
        }
        ReportView::Peaks => {
            if let Some(name) = owner {
                let a = channel_analysis(&report, name)?;
                return Ok(json!({
                    "channel": name,
                    "peak_dbfs": a.peak_dbfs,
                    "true_peak_dbtp": a.true_peak_dbtp,
                    "peak_location": a.peak_location,
                }));
            }
            let mut channels = BTreeMap::new();
            for (id, a) in report.tracks.iter().chain(report.buses.iter()) {
                channels.insert(
                    id.clone(),
                    json!({
                        "peak_dbfs": a.peak_dbfs,
                        "true_peak_dbtp": a.true_peak_dbtp,
                        "bar": a.peak_location.bar,
                        "beat": a.peak_location.beat,
                        "seconds": a.peak_location.seconds,
                    }),
                );
            }
            return Ok(json!({
                "preview": report.preview,
                "safety_gain_db": report.safety_gain_db,
                "true_peak_dbtp": report.mix.true_peak_dbtp,
                "peak_location": report.mix.peak_location,
                "channels": channels,
            }));
        }
        ReportView::Bars => {
            let name = owner.unwrap_or("master");
            let a = channel_analysis(&report, name)?;
            return Ok(json!({
                "channel": name,
                "preview": report.preview,
                "per_bar": a.per_bar,
            }));
        }
        ReportView::TracksSummary => {
            let tracks: BTreeMap<_, _> = report
                .tracks
                .iter()
                .map(|(k, a)| (k.clone(), compact_channel_vitals(a)))
                .collect();
            let buses: BTreeMap<_, _> = report
                .buses
                .iter()
                .map(|(k, a)| (k.clone(), compact_channel_vitals(a)))
                .collect();
            return Ok(json!({
                "preview": report.preview,
                "master": compact_channel_vitals(&report.mix),
                "tracks": tracks,
                "buses": buses,
            }));
        }
        ReportView::Default => {}
    }

    let Some(name) = owner else {
        return Ok(summary(&report, None));
    };
    if let Some(id) = fx {
        let data = report
            .fx_telemetry
            .get(name)
            .and_then(|list| list.iter().find(|e| e.fx_id == id))
            .ok_or_else(|| {
                failure(
                    "FX_NOT_FOUND",
                    json!({"track":name,"fx":id}),
                    "No matching FX telemetry",
                )
            })?;
        return Ok(json!(data));
    }
    let analysis = channel_analysis(&report, name)?;
    Ok(json!({"analysis":analysis,"fx_telemetry":report.fx_telemetry.get(name)}))
}
