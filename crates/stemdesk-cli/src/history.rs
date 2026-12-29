use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use chrono::Utc;
use serde::Serialize;
use serde_json::json;
use similar::TextDiff;
use stemdesk_engine::DefaultAssetValidator;
use stemdesk_schema::{ProjectDocument, compile_project};
use tempfile::NamedTempFile;

use crate::diagnostic::failure;

#[derive(Debug, Clone, Serialize)]
pub struct SnapshotEntry {
    pub id: String,
    pub timestamp: String,
    pub tag: String,
}

pub fn pretty_json<T: Serialize>(value: &T) -> Result<String> {
    let mut s = serde_json::to_string_pretty(value)?;
    s.push('\n');
    Ok(s)
}

pub fn history_dir(project_path: &Path) -> Result<PathBuf> {
    let parent = project_path
        .parent()
        .ok_or_else(|| anyhow::anyhow!("Project path has no parent directory"))?;
    let fname = project_path
        .file_name()
        .ok_or_else(|| anyhow::anyhow!("Project path has no filename"))?;
    Ok(parent.join(".history").join(fname))
}

fn validate_tag(tag: &str) -> Result<()> {
    let ok = !tag.is_empty()
        && tag.len() <= 50
        && tag
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    if !ok {
        bail!("Expected ASCII tag matching [a-zA-Z0-9_-]{{1,50}}, got {tag:?}");
    }
    Ok(())
}

/// Validates `doc` against schema + assets and atomically replaces `project_path` (UTF-8, LF).
pub fn commit_project(project_path: &Path, doc: &ProjectDocument) -> Result<()> {
    let base_dir = project_path.parent().unwrap_or_else(|| Path::new("."));
    compile_project(doc, base_dir, Some(&DefaultAssetValidator))?;

    replace_project(project_path, &pretty_json(doc)?)
}

/// Lock a stable sibling file, since the project inode changes on atomic replacement.
pub fn lock_project(project_path: &Path) -> Result<fs::File> {
    let dir = history_dir(project_path)?;
    fs::create_dir_all(&dir)?;
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join("edit.lock"))?;
    lock.lock()?;
    Ok(lock)
}

pub fn replace_project(project_path: &Path, payload: &str) -> Result<()> {
    if let Some(parent) = project_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let parent = project_path.parent().unwrap_or_else(|| Path::new("."));
    let mut tmp = NamedTempFile::new_in(parent)?;
    tmp.write_all(payload.as_bytes())?;
    tmp.flush()?;
    tmp.persist(project_path).map_err(|e| {
        anyhow::anyhow!(
            "Failed to atomically commit {}: {}",
            project_path.display(),
            e.error
        )
    })?;
    Ok(())
}

/// Creates an immutable UTC-timestamped snapshot `<YYYYMMDDTHHMMSS.ffffffZ>-<tag>.json`.
pub fn save_snapshot(project_path: &Path, payload: &str, tag: &str) -> Result<String> {
    validate_tag(tag)?;
    let dir = history_dir(project_path)?;
    fs::create_dir_all(&dir)?;

    // Ensure unique timestamp even under rapid consecutive calls within the same microsecond,
    // and publish via atomic persist_noclobber so interrupted writes never leave corrupt JSON.
    let mut attempts = 0u32;
    loop {
        let stamp = Utc::now().format("%Y%m%dT%H%M%S.%6fZ").to_string();
        let stem = format!("{stamp}-{tag}");
        let dest = dir.join(format!("{stem}.json"));
        let mut tmp = NamedTempFile::new_in(&dir)?;
        tmp.write_all(payload.as_bytes())?;
        tmp.flush()?;
        match tmp.persist_noclobber(&dest) {
            Ok(_) => return Ok(stem),
            Err(e) if e.error.kind() == std::io::ErrorKind::AlreadyExists && attempts < 10 => {
                attempts += 1;
                std::thread::sleep(std::time::Duration::from_micros(50));
            }
            Err(e) => return Err(e.error.into()),
        }
    }
}

pub fn list_snapshots(project_path: &Path) -> Result<Vec<SnapshotEntry>> {
    let dir = history_dir(project_path)?;
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut entries = Vec::new();
    for item in fs::read_dir(&dir)? {
        let item = item?;
        let path = item.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
            let (timestamp, tag) = split_revision_stem(stem);
            entries.push(SnapshotEntry {
                id: stem.to_string(),
                timestamp,
                tag,
            });
        }
    }
    entries.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(entries)
}

fn split_revision_stem(stem: &str) -> (String, String) {
    if let Some((ts, tag)) = stem.split_once('-') {
        (ts.to_string(), tag.to_string())
    } else {
        (stem.to_string(), String::new())
    }
}

/// Resolves a snapshot query matching:
/// 1. Exact full revision ID (`<timestamp>-<tag>`)
/// 2. Exact `<tag>` -> latest snapshot with that tag (fixes v0.2 Bug #1!)
/// 3. Unambiguous revision ID prefix
pub fn load_revision(project_path: &Path, query: &str) -> Result<(String, String)> {
    if query.is_empty() || query.contains('/') || query.contains('\\') || query.contains("..") {
        bail!("Bad revision id or tag: {query:?}");
    }
    let dir = history_dir(project_path)?;
    let all = list_snapshots(project_path)?;

    // 1. Exact full ID match
    if let Some(found) = all.iter().find(|e| e.id == query) {
        let doc = read_snapshot_doc(&dir.join(format!("{}.json", found.id)))?;
        return Ok((found.id.clone(), doc));
    }

    // 2. Latest matching tag
    if let Some(found) = all.iter().rev().find(|e| e.tag == query) {
        let doc = read_snapshot_doc(&dir.join(format!("{}.json", found.id)))?;
        return Ok((found.id.clone(), doc));
    }

    // 3. Unambiguous prefix match
    let prefix_matches: Vec<&SnapshotEntry> =
        all.iter().filter(|e| e.id.starts_with(query)).collect();
    match prefix_matches.len() {
        1 => {
            let id = prefix_matches[0].id.clone();
            let doc = read_snapshot_doc(&dir.join(format!("{id}.json")))?;
            Ok((id, doc))
        }
        0 => Err(failure(
            "REVISION_NOT_FOUND",
            json!({"revision": query}),
            format!("Revision or tag not found: {query:?}"),
        )),
        n => Err(failure(
            "AMBIGUOUS_REVISION",
            json!({
                "revision": query,
                "matches": prefix_matches.iter().map(|e| &e.id).collect::<Vec<_>>(),
            }),
            format!(
                "Ambiguous revision prefix {query:?} matched {n} snapshots: {:?}",
                prefix_matches.iter().map(|e| &e.id).collect::<Vec<_>>()
            ),
        )),
    }
}

/// Loads the most recent automatic pre-mutation snapshot (`before_*`) for `desk undo`.
pub fn latest_undo_snapshot(project_path: &Path) -> Result<(String, String)> {
    let dir = history_dir(project_path)?;
    let all = list_snapshots(project_path)?;
    let found = all
        .iter()
        .rev()
        .find(|e| e.tag.starts_with("before_"))
        .ok_or_else(|| {
            failure(
                "NO_SNAPSHOT",
                json!({}),
                "No automatic backup snapshot found to undo",
            )
        })?;
    let doc = read_snapshot_doc(&dir.join(format!("{}.json", found.id)))?;
    Ok((found.id.clone(), doc))
}

fn read_snapshot_doc(path: &Path) -> Result<String> {
    let text = fs::read_to_string(path)
        .with_context(|| format!("Failed to read snapshot {}", path.display()))?;
    Ok(text)
}

pub fn unified_diff_docs(
    old_doc: &str,
    old_label: &str,
    new_doc: &str,
    new_label: &str,
) -> Result<Vec<String>> {
    let old_text = pretty_json(&serde_json::from_str::<serde_json::Value>(old_doc)?)?;
    let new_text = pretty_json(&serde_json::from_str::<serde_json::Value>(new_doc)?)?;
    let diff = TextDiff::from_lines(&old_text, &new_text);
    let rendered = diff
        .unified_diff()
        .context_radius(3)
        .header(old_label, new_label)
        .to_string();
    Ok(rendered.lines().map(String::from).collect())
}
