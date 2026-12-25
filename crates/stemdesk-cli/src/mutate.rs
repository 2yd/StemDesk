use std::fs;
use std::path::Path;

use anyhow::{Context, Result, bail};
use serde_json::Value;
use stemdesk_engine::DefaultAssetValidator;
use stemdesk_schema::{ProjectDocument, compile_project};

use crate::history::{commit_project, save_snapshot};

/// Navigates and mutates a `serde_json::Value` along a dot-separated path.
/// Supports both numeric array indices (`tracks.Bass.fx.0.hz`) and named object IDs
/// inside arrays (`tracks.Bass.fx.sub_hp.hz`).
pub fn apply_dot_set(root: &mut Value, dot_path: &str, new_val: Value) -> Result<()> {
    let parts: Vec<&str> = dot_path.split('.').collect();
    if parts.is_empty() || parts.iter().any(|p| p.is_empty()) {
        bail!("Invalid dot path: {dot_path:?}");
    }

    let mut cur = root;
    for &seg in &parts[..parts.len() - 1] {
        cur = step_mut(cur, seg, dot_path)?;
    }

    let last = *parts.last().unwrap();
    match cur {
        Value::Object(map) => {
            map.insert(last.to_string(), new_val);
            Ok(())
        }
        Value::Array(arr) => {
            let idx = resolve_array_segment(arr, last, dot_path)?;
            arr[idx] = new_val;
            Ok(())
        }
        _ => bail!("Cannot assign {last:?} inside non-container in path {dot_path:?}"),
    }
}

fn step_mut<'a>(node: &'a mut Value, seg: &str, full_path: &str) -> Result<&'a mut Value> {
    match node {
        Value::Object(map) => map
            .get_mut(seg)
            .ok_or_else(|| anyhow::anyhow!("Missing field {seg:?} while traversing {full_path:?}")),
        Value::Array(arr) => {
            let idx = resolve_array_segment(arr, seg, full_path)?;
            Ok(&mut arr[idx])
        }
        _ => bail!("Cannot traverse {seg:?} through scalar in {full_path:?}"),
    }
}

fn resolve_array_segment(arr: &[Value], seg: &str, full_path: &str) -> Result<usize> {
    if let Ok(idx) = seg.parse::<usize>() {
        if idx < arr.len() {
            return Ok(idx);
        }
        bail!(
            "Array index {idx} out of bounds (len {}) in {full_path:?}",
            arr.len()
        );
    }
    if let Some(pos) = arr.iter().position(|el| {
        el.as_object()
            .and_then(|o| o.get("id"))
            .and_then(|v| v.as_str())
            == Some(seg)
    }) {
        return Ok(pos);
    }
    bail!("No array element with index or id {seg:?} in {full_path:?}")
}

/// Executes `desk set`: mutates JSON value, validates schema + assets, saves `before_edit`
/// snapshot, and atomically commits.
pub fn run_set(project_path: &Path, key: &str, raw_value: &str) -> Result<(String, Value)> {
    let text = fs::read_to_string(project_path)
        .with_context(|| format!("Failed to read {}", project_path.display()))?;
    let old_doc = stemdesk_schema::parse_project(&text)?;
    let mut root: Value = serde_json::from_str(&text)?;
    let parsed_val: Value = serde_json::from_str(raw_value)
        .with_context(|| format!("Invalid JSON value: {raw_value}"))?;

    apply_dot_set(&mut root, key, parsed_val.clone())?;

    let new_doc: ProjectDocument = serde_json::from_value(root)?;
    let base_dir = project_path.parent().unwrap_or_else(|| Path::new("."));
    compile_project(&new_doc, base_dir, Some(&DefaultAssetValidator))?;

    let backup = save_snapshot(project_path, &old_doc, "before_edit")?;
    commit_project(project_path, &new_doc)?;
    Ok((backup, parsed_val))
}

/// Executes `desk patch`: applies RFC 6902 JSON Patch (default) or RFC 7396 Merge Patch (`merge=true`),
/// validates schema + assets before touching disk, saves `before_patch` snapshot, and atomically commits.
pub fn run_patch(project_path: &Path, patch_json: &str, merge: bool) -> Result<(String, usize)> {
    let text = fs::read_to_string(project_path)
        .with_context(|| format!("Failed to read {}", project_path.display()))?;
    let old_doc = stemdesk_schema::parse_project(&text)?;
    let mut root: Value = serde_json::from_str(&text)?;

    let ops_count = if merge {
        let merge_doc: Value = serde_json::from_str(patch_json)
            .with_context(|| "Invalid RFC 7396 merge patch JSON")?;
        json_patch::merge(&mut root, &merge_doc);
        1
    } else {
        let patch: json_patch::Patch = serde_json::from_str(patch_json)
            .with_context(|| "Invalid RFC 6902 JSON Patch array")?;
        let n = patch.0.len();
        json_patch::patch(&mut root, &patch)
            .map_err(|e| anyhow::anyhow!("JSON Patch failed: {e}"))?;
        n
    };

    let new_doc: ProjectDocument = serde_json::from_value(root)?;
    let base_dir = project_path.parent().unwrap_or_else(|| Path::new("."));
    compile_project(&new_doc, base_dir, Some(&DefaultAssetValidator))?;

    let backup = save_snapshot(project_path, &old_doc, "before_patch")?;
    commit_project(project_path, &new_doc)?;
    Ok((backup, ops_count))
}
