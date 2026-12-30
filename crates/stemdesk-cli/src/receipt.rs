//! Minimal take provenance (`take.json`) and compact session receipts (`desk receipt <DIR>`).
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::Result;
use serde_json::{Map, Value, json};
use stemdesk_schema::{RenderMode, RenderReport};

use crate::diagnostic::failure;
use crate::mutate;
use crate::query;

pub struct TakeReceiptInput<'a> {
    pub command: &'a str,
    pub project: &'a Path,
    pub base_rev: &'a str,
    pub current_rev: &'a str,
    pub report: &'a RenderReport,
    pub edits: Option<&'a Value>,
    pub from_batch: Option<&'a Value>,
    pub extra_warnings: &'a [Value],
}

fn render_mode_label(report: &RenderReport) -> &'static str {
    match report.coverage.as_ref().map(|c| c.render_mode) {
        Some(RenderMode::Full) => "full",
        Some(RenderMode::MixOnly) => "mix_only",
        Some(RenderMode::Preview) => "preview",
        None if report.preview => "preview",
        None => "full",
    }
}

fn discover_sibling_view(project: &Path) -> Option<String> {
    let stem = project.file_stem()?.to_str()?;
    let parent = project.parent().unwrap_or_else(|| Path::new("."));
    let bundle_index = parent.join(format!("{stem}-view")).join("index.html");
    if bundle_index.is_file() {
        return Some(bundle_index.display().to_string());
    }
    let single_html = parent.join(format!("{stem}.html"));
    if single_html.is_file() {
        return Some(single_html.display().to_string());
    }
    None
}

fn verify_playable_take(dir: &Path, project: Option<&Path>) -> Value {
    let mut playable = Map::new();
    let mix = dir.join("mix.wav");
    if mix.is_file() {
        playable.insert("mix".into(), json!(mix.display().to_string()));
    }
    let tracks_dir = dir.join("tracks");
    if tracks_dir.is_dir() {
        playable.insert("tracks_dir".into(), json!(tracks_dir.display().to_string()));
    }
    let buses_dir = dir.join("buses");
    if buses_dir.is_dir() {
        playable.insert("buses_dir".into(), json!(buses_dir.display().to_string()));
    }
    if let Some(proj) = project
        && let Some(view) = discover_sibling_view(proj)
    {
        playable.insert("view".into(), json!(view));
    }
    Value::Object(playable)
}

/// Write a tiny `take.json` provenance receipt alongside `report.json` in `dir`.
pub fn write_take_receipt(dir: &Path, input: TakeReceiptInput<'_>) -> Result<()> {
    let abs_dir = fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    let bar_range = input
        .report
        .coverage
        .as_ref()
        .and_then(|c| c.bar_range)
        .map(|(s, e)| json!([s, e]))
        .unwrap_or_else(|| {
            json!([
                input.report.render_range.start_bar,
                input.report.render_range.end_bar
            ])
        });

    let mut warnings: Vec<Value> = input.report.warnings.iter().map(|w| json!(w)).collect();
    for w in input.extra_warnings {
        if !warnings.contains(w) {
            warnings.push(w.clone());
        }
    }

    let mut doc = json!({
        "version": 1,
        "kind": "take",
        "command": input.command,
        "project": input.project.display().to_string(),
        "base_rev": input.base_rev,
        "current_rev": input.current_rev,
        "bar_range": bar_range,
        "render_mode": render_mode_label(input.report),
        "warnings": warnings,
        "playable": verify_playable_take(&abs_dir, Some(input.project)),
    });
    if let Some(edits) = input.edits {
        doc["edits"] = edits.clone();
    }
    if let Some(fb) = input.from_batch {
        doc["from_batch"] = fb.clone();
    }

    let mut text = serde_json::to_string_pretty(&doc)?;
    text.push('\n');
    fs::write(dir.join("take.json"), text)?;
    Ok(())
}

fn attach_disk_staleness(
    out: &mut Map<String, Value>,
    project_str: Option<&str>,
    expected_rev: Option<&str>,
) {
    let Some(p_str) = project_str else {
        return;
    };
    let path = Path::new(p_str);
    let Ok(text) = fs::read_to_string(path) else {
        return;
    };
    let disk_rev = mutate::revision(&text);
    out.insert("disk_rev".into(), json!(disk_rev));
    if let Some(exp) = expected_rev {
        out.insert("stale".into(), json!(disk_rev != exp));
    }
}

fn parse_bar_range_str(spec: &str) -> Option<Value> {
    let (a, b) = spec.split_once("..")?;
    let start: u32 = a.trim().parse().ok()?;
    let end: u32 = b.trim().parse().ok()?;
    Some(json!([start, end]))
}

fn summarize_edits_value(edits: &Value, full_edits: bool) -> Value {
    if full_edits {
        return edits.clone();
    }
    match edits {
        Value::Object(map) => {
            let mut out = Map::with_capacity(map.len());
            for (k, v) in map {
                out.insert(k.clone(), mutate::summarize_value_compact(v));
            }
            Value::Object(out)
        }
        other => mutate::summarize_value_compact(other),
    }
}

fn inspect_batch_receipt(dir: &Path, manifest_path: &Path, full_edits: bool) -> Result<Value> {
    let manifest: Value = serde_json::from_slice(&fs::read(manifest_path)?)?;
    let project_str = manifest.get("project").and_then(Value::as_str);
    let base_rev = manifest
        .get("base_rev")
        .and_then(Value::as_str)
        .or_else(|| manifest.pointer("/summary/rev").and_then(Value::as_str));

    let mut playable = Map::new();
    let base_mix = dir.join("base/mix.wav");
    if base_mix.is_file() {
        playable.insert("base_mix".into(), json!(base_mix.display().to_string()));
    }
    if let Some(p_str) = project_str
        && let Some(view) = discover_sibling_view(Path::new(p_str))
    {
        playable.insert("view".into(), json!(view));
    }

    let pairs_summary = manifest
        .pointer("/summary/pairs")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let variants_arr = manifest
        .get("variants")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let mut ab_files = Vec::new();
    let mut variant_rows = Vec::new();
    let mut all_warnings: Vec<Value> = manifest
        .pointer("/summary/base/warnings")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    for (idx, edits) in variants_arr.iter().enumerate() {
        let name = format!("v{}", idx + 1);
        let ab_path = dir.join(format!("{name}.wav"));
        let mix_path = dir.join(&name).join("mix.wav");
        let ab_exists = ab_path.is_file();
        let mix_exists = mix_path.is_file();
        if ab_exists {
            ab_files.push(ab_path.display().to_string());
        }
        let mut row = json!({
            "variant": name,
            "edits": summarize_edits_value(edits, full_edits),
        });
        if ab_exists {
            row["ab"] = json!(ab_path.display().to_string());
        }
        if mix_exists {
            row["mix"] = json!(mix_path.display().to_string());
        }
        if let Some(pair) = pairs_summary.get(idx) {
            if let Some(delta) = pair.get("delta") {
                row["delta"] = delta.clone();
            }
            if let Some(ws) = pair.get("warnings").and_then(Value::as_array)
                && !ws.is_empty()
            {
                row["warnings"] = Value::Array(ws.clone());
                for w in ws {
                    if !all_warnings.contains(w) {
                        all_warnings.push(w.clone());
                    }
                }
            }
        }
        variant_rows.push(row);
    }
    if !ab_files.is_empty() {
        playable.insert("ab_pairs".into(), json!(ab_files));
    }

    let bar_range = query::load_report(&dir.join("base"))
        .ok()
        .map(|base_rep| {
            base_rep
                .coverage
                .as_ref()
                .and_then(|c| c.bar_range)
                .map(|(s, e)| json!([s, e]))
                .unwrap_or_else(|| {
                    json!([
                        base_rep.render_range.start_bar,
                        base_rep.render_range.end_bar
                    ])
                })
        })
        .or_else(|| {
            manifest
                .pointer("/selection/bars")
                .and_then(Value::as_str)
                .and_then(parse_bar_range_str)
        });

    let proj_display = project_str.unwrap_or("<project.json>");
    let promote_hint = format!(
        "desk iterate {proj_display} --from-batch {} --variant v1 -o <out>",
        dir.display()
    );

    let mut out = Map::new();
    out.insert("kind".into(), json!("batch"));
    out.insert("dir".into(), json!(dir.display().to_string()));
    out.insert(
        "manifest_path".into(),
        json!(manifest_path.display().to_string()),
    );
    if let Some(p) = project_str {
        out.insert("project".into(), json!(p));
    }
    if let Some(rev) = base_rev {
        out.insert("base_rev".into(), json!(rev));
        out.insert("current_rev".into(), json!(rev));
    }
    attach_disk_staleness(&mut out, project_str, base_rev);
    if let Some(br) = bar_range {
        out.insert("bar_range".into(), br);
    }
    if let Some(sec) = manifest
        .pointer("/selection/section")
        .and_then(Value::as_str)
    {
        out.insert("section".into(), json!(sec));
    }
    out.insert("render_mode".into(), json!("preview"));
    if let Some(base_info) = manifest.pointer("/summary/base") {
        out.insert("base".into(), base_info.clone());
    }
    out.insert("variants".into(), Value::Array(variant_rows));
    out.insert("warnings".into(), Value::Array(all_warnings));
    out.insert("playable".into(), Value::Object(playable));
    out.insert("promote_hint".into(), json!(promote_hint));
    Ok(Value::Object(out))
}

fn inspect_take_receipt(dir: &Path, full_edits: bool) -> Result<Value> {
    let report = query::load_report(dir)?;
    let take_path = dir.join("take.json");
    let take_meta: Option<Value> = if take_path.is_file() {
        Some(serde_json::from_slice(&fs::read(&take_path)?)?)
    } else {
        None
    };

    let project_str = take_meta
        .as_ref()
        .and_then(|t| t.get("project"))
        .and_then(Value::as_str);
    let base_rev = take_meta
        .as_ref()
        .and_then(|t| t.get("base_rev"))
        .and_then(Value::as_str)
        .map(String::from);
    let current_rev = take_meta
        .as_ref()
        .and_then(|t| t.get("current_rev"))
        .and_then(Value::as_str)
        .map(String::from)
        .or_else(|| {
            let settings = dir.join("settings.json");
            fs::read_to_string(settings)
                .ok()
                .map(|s| mutate::revision(&s))
        });

    let bar_range = report
        .coverage
        .as_ref()
        .and_then(|c| c.bar_range)
        .map(|(s, e)| json!([s, e]))
        .unwrap_or_else(|| json!([report.render_range.start_bar, report.render_range.end_bar]));

    let mut warnings: Vec<Value> = report.warnings.iter().map(|w| json!(w)).collect();
    if let Some(ws) = take_meta
        .as_ref()
        .and_then(|t| t.get("warnings"))
        .and_then(Value::as_array)
    {
        for w in ws {
            if !warnings.contains(w) {
                warnings.push(w.clone());
            }
        }
    }

    let playable = verify_playable_take(dir, project_str.map(Path::new));

    let mut out = Map::new();
    out.insert("kind".into(), json!("take"));
    out.insert("dir".into(), json!(dir.display().to_string()));
    let manifest_path = if take_path.is_file() {
        take_path
    } else {
        dir.join("report.json")
    };
    out.insert(
        "manifest_path".into(),
        json!(manifest_path.display().to_string()),
    );
    if let Some(cmd) = take_meta
        .as_ref()
        .and_then(|t| t.get("command"))
        .and_then(Value::as_str)
    {
        out.insert("command".into(), json!(cmd));
    }
    if let Some(p) = project_str {
        out.insert("project".into(), json!(p));
    }
    if let Some(ref rev) = base_rev {
        out.insert("base_rev".into(), json!(rev));
    }
    if let Some(ref rev) = current_rev {
        out.insert("current_rev".into(), json!(rev));
    }
    attach_disk_staleness(&mut out, project_str, current_rev.as_deref());
    out.insert("bar_range".into(), bar_range);
    out.insert("render_mode".into(), json!(render_mode_label(&report)));
    if let Some(edits) = take_meta.as_ref().and_then(|t| t.get("edits"))
        && !edits.is_null()
    {
        out.insert("edits".into(), summarize_edits_value(edits, full_edits));
    }
    if let Some(fb) = take_meta.as_ref().and_then(|t| t.get("from_batch"))
        && !fb.is_null()
    {
        out.insert("from_batch".into(), fb.clone());
    }
    out.insert(
        "mix".into(),
        json!({
            "lufs_i": report.mix.lufs_i,
            "true_peak_dbtp": report.mix.true_peak_dbtp,
            "sub_mono_safe": report.mix.sub_mono_safe,
            "safety_gain_db": report.safety_gain_db,
        }),
    );
    out.insert("warnings".into(), Value::Array(warnings));
    out.insert("playable".into(), playable);
    Ok(Value::Object(out))
}

/// Inspect a take directory (`report.json` + optional `take.json`) or a batch directory (`batch.json`).
pub fn inspect(path: &Path, full_edits: bool) -> Result<Value> {
    let dir: PathBuf = if path.is_dir() {
        path.to_path_buf()
    } else if path.is_file() {
        let fname = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
        if matches!(fname, "batch.json" | "report.json" | "take.json") {
            path.parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."))
                .to_path_buf()
        } else {
            return Err(failure(
                "RECEIPT_NOT_FOUND",
                json!({"path": path.display().to_string()}),
                "Expected a take directory (report.json/take.json) or batch directory (batch.json)",
            ));
        }
    } else {
        return Err(failure(
            "RECEIPT_NOT_FOUND",
            json!({"path": path.display().to_string()}),
            format!("Receipt directory not found: {}", path.display()),
        ));
    };

    let dir = fs::canonicalize(&dir).unwrap_or(dir);
    let batch_manifest = dir.join("batch.json");
    if batch_manifest.is_file() {
        return inspect_batch_receipt(&dir, &batch_manifest, full_edits);
    }
    let report_json = dir.join("report.json");
    if report_json.is_file() {
        return inspect_take_receipt(&dir, full_edits);
    }

    Err(failure(
        "RECEIPT_NOT_FOUND",
        json!({"path": dir.display().to_string()}),
        format!("No batch.json or report.json found in {}", dir.display()),
    ))
}
