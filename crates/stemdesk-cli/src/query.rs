use std::{collections::BTreeMap, fs, path::Path};

use crate::diagnostic::failure;
use crate::mutate::{get, revision};
use anyhow::Result;
use serde_json::{Value, json};
use stemdesk_schema::{RenderReport, json_schema};

pub fn read(file: &Path, keys: &[String]) -> Result<Value> {
    let text = fs::read_to_string(file)?;
    let root: Value = serde_json::from_str(&text)?;
    let mut fields = BTreeMap::new();
    for key in keys {
        fields.insert(key, get(&root, key)?);
    }
    Ok(json!({"rev":revision(&text),"values":fields}))
}

/// Slice a type out of the published schema, including exactly its transitive definitions.
pub fn schema(kind: Option<&str>) -> Result<Value> {
    let full = serde_json::to_value(json_schema())?;
    let Some(kind) = kind else { return Ok(full) };
    let defs = &full["$defs"];
    let mut result = defs
        .get(kind)
        .or_else(|| {
            defs["FxSpec"]["oneOf"]
                .as_array()?
                .iter()
                .find(|s| s["properties"]["type"]["const"] == kind)
        })
        .ok_or_else(|| {
            failure(
                "UNKNOWN_TYPE",
                json!({"type":kind}),
                "Unknown definition or FX type",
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

pub fn report(path: &Path, owner: Option<&str>, fx: Option<&str>, timing: bool) -> Result<Value> {
    let report = load_report(path)?;
    if timing {
        return Ok(
            json!({"timing_ms":report.timing_ms,"range":report.render_range,"cache":report.cache}),
        );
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
    let analysis = if name == "master" {
        Some(&report.mix)
    } else {
        report.tracks.get(name).or_else(|| report.buses.get(name))
    }
    .ok_or_else(|| {
        failure(
            "TRACK_NOT_FOUND",
            json!({"track":name}),
            "Unknown track or bus",
        )
    })?;
    Ok(json!({"analysis":analysis,"fx_telemetry":report.fx_telemetry.get(name)}))
}
