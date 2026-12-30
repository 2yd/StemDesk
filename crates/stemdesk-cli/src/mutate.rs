use crate::diagnostic::{EditPath, failure};
use crate::history::{lock_project, replace_project, save_snapshot, unified_diff_docs};
use crate::transform::{self, DirectiveKind};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json, value::RawValue};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};
use stemdesk_engine::DefaultAssetValidator;
use stemdesk_schema::{
    ProjectDocument, TrackMacroEntry, compile_project, parse_project, resolve_macro_ownership,
};

/// Emit structured `OVERRIDDEN_BY_MACRO` warnings for any edited dot-paths whose compiled audio
/// value is owned by a native macro (authored writes stay legal and never mutate shared macros).
pub fn macro_override_warnings(doc: &ProjectDocument, edited_paths: &[String]) -> Vec<Value> {
    let ProjectDocument::V2(p) = doc else {
        return Vec::new();
    };
    let has_native_macros = !p.macros.is_empty()
        || p.buses.values().any(|b| !b.macros.is_empty())
        || p.tracks.values().any(|t| {
            t.macros
                .values()
                .any(|m| matches!(m, TrackMacroEntry::Native(_)))
        });
    if !has_native_macros || edited_paths.is_empty() {
        return Vec::new();
    }
    let Ok(map) = resolve_macro_ownership(p) else {
        return Vec::new();
    };
    let mut warnings = Vec::new();
    let mut seen = BTreeSet::new();
    for raw_path in edited_paths {
        for entry in map.lookup_all(raw_path) {
            let dedup_key = (
                raw_path.clone(),
                entry.target.clone(),
                entry.controlled_by.clone(),
            );
            if !seen.insert(dedup_key) {
                continue;
            }
            let target_note = if raw_path == &entry.target {
                "audio".to_string()
            } else {
                format!("owning parameter '{}'", entry.target)
            };
            let hint = if entry.other_targets == 0 {
                format!(
                    "Authored value saved, but {target_note} uses macro '{}'. Edit '{}.value' or unbind it.",
                    entry.controlled_by, entry.controlled_by
                )
            } else {
                format!(
                    "Authored value saved, but {target_note} uses macro '{}' (shared with {} other target{}). Edit '{}.value' or unbind it.",
                    entry.controlled_by,
                    entry.other_targets,
                    if entry.other_targets == 1 { "" } else { "s" },
                    entry.controlled_by
                )
            };
            warnings.push(json!({
                "code": "OVERRIDDEN_BY_MACRO",
                "path": raw_path,
                "target": entry.target,
                "controlled_by": entry.controlled_by,
                "other_targets": entry.other_targets,
                "hint": hint,
            }));
        }
    }
    warnings
}

pub fn revision(text: &str) -> String {
    blake3::hash(text.as_bytes()).to_hex()[..24].to_owned()
}

fn missing(path: &str, segment: &str) -> anyhow::Error {
    failure(
        "PATH_NOT_FOUND",
        json!({"path":path,"segment":segment}),
        format!("No such segment {segment:?} in {path:?}"),
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ArrayKind {
    Plain,
    Fx,
    Branches,
    Pads,
}

// Both reads and writes use the same resolver. Synthesized FX names follow the IR's
// type_index convention, parallel branches follow branch_index, and drum pads match by name.
fn index(arr: &[Value], seg: &str, kind: ArrayKind, path: &str) -> Result<usize> {
    if let Ok(i) = seg.parse::<usize>() {
        return (i < arr.len())
            .then_some(i)
            .ok_or_else(|| missing(path, seg));
    }
    let mut hits = arr.iter().enumerate().filter(|(i, el)| match kind {
        ArrayKind::Pads => el.get("name").and_then(Value::as_str) == Some(seg),
        ArrayKind::Fx => {
            if let Some(id) = el.get("id").and_then(Value::as_str) {
                id == seg
            } else {
                el.get("type")
                    .and_then(Value::as_str)
                    .is_some_and(|t| format!("{t}_{i}") == seg)
            }
        }
        ArrayKind::Branches => {
            if let Some(id) = el.get("id").and_then(Value::as_str) {
                id == seg
            } else {
                format!("branch_{i}") == seg
            }
        }
        ArrayKind::Plain => el.get("id").and_then(Value::as_str) == Some(seg),
    });
    let (idx, _) = hits.next().ok_or_else(|| missing(path, seg))?;
    if hits.next().is_some() {
        bail!(failure(
            "AMBIGUOUS_PATH",
            json!({"path":path}),
            "Duplicate object ID"
        ))
    }
    Ok(idx)
}

// Resolve assignments before changing anything so aliases, renames and batches
// are interpreted against the same revision. A final object key may be new.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Segment {
    Field(String),
    Index(usize),
}
#[derive(Default)]
struct Target {
    parts: Vec<Segment>,
    pins: Vec<(usize, String)>,
}

fn resolve(mut cur: &Value, path: &str, write: bool) -> Result<Target> {
    let v2 = cur.get("format").and_then(Value::as_u64) == Some(2);
    let mut target = Target::default();
    let mut parts = path.split('.').peekable();
    while let Some(seg) = parts.next() {
        if seg.is_empty() {
            return Err(missing(path, seg));
        }
        let last = parts.peek().is_none();
        match cur {
            Value::Array(arr) => {
                let kind = match target.parts.last() {
                    Some(Segment::Field(s)) if s == "fx" => ArrayKind::Fx,
                    Some(Segment::Field(s)) if s == "branches" => ArrayKind::Branches,
                    Some(Segment::Field(s)) if s == "pads" => ArrayKind::Pads,
                    _ => ArrayKind::Plain,
                };
                let i = index(arr, seg, kind, path)?;
                cur = &arr[i];
                target.parts.push(Segment::Index(i));
                if write
                    && v2
                    && matches!(kind, ArrayKind::Fx | ArrayKind::Branches)
                    && !last
                    && seg.parse::<usize>().is_err()
                    && cur["id"].is_null()
                {
                    target.pins.push((target.parts.len(), seg.to_owned()));
                }
            }
            Value::Object(map) => {
                target.parts.push(Segment::Field(seg.to_owned()));
                if !(write && last) {
                    cur = map.get(seg).ok_or_else(|| missing(path, seg))?;
                }
            }
            _ => return Err(missing(path, seg)),
        }
    }
    Ok(target)
}

pub fn get<'a>(root: &'a Value, path: &str) -> Result<&'a Value> {
    let target = resolve(root, path, false)?;
    Ok(target.parts.iter().fold(root, |v, seg| match seg {
        Segment::Index(i) => &v[*i],
        Segment::Field(k) => &v[k],
    }))
}

impl Target {
    fn assign(self, mut cur: &mut Value, value: Value) {
        for (i, seg) in self.parts.iter().enumerate() {
            cur = match seg {
                Segment::Index(index) => &mut cur[*index],
                Segment::Field(key) => &mut cur[key],
            };
            if let Some((_, id)) = self.pins.iter().find(|(depth, _)| *depth == i + 1)
                && cur["id"].is_null()
            {
                cur["id"] = json!(id);
            }
        }
        *cur = value;
    }

    fn delete(self, mut cur: &mut Value, path: &str) -> Result<()> {
        let Some((last, prefix)) = self.parts.split_last() else {
            return Err(missing(path, ""));
        };
        for seg in prefix {
            cur = match seg {
                Segment::Index(index) => &mut cur[*index],
                Segment::Field(key) => &mut cur[key],
            };
        }
        match (cur, last) {
            (Value::Object(map), Segment::Field(key)) => map
                .remove(key)
                .ok_or_else(|| missing(path, key))
                .map(|_| ()),
            (Value::Array(arr), Segment::Index(index)) if *index < arr.len() => {
                arr.remove(*index);
                Ok(())
            }
            _ => Err(missing(path, path)),
        }
    }
}

pub fn apply_dot_set(root: &mut Value, path: &str, new_val: Value) -> Result<()> {
    resolve(root, path, true)?.assign(root, new_val);
    Ok(())
}

// Rewrite only changed subtrees. RawValue slices borrow the original string, so
// untouched whitespace, number spellings and field order survive round trips.
fn splice(
    raw: &RawValue,
    before: &Value,
    after: &Value,
    text: &str,
    edits: &mut Vec<(usize, usize, String)>,
) -> Result<()> {
    if before == after {
        return Ok(());
    }
    match (before, after) {
        (Value::Object(a), Value::Object(b)) if a.keys().all(|k| b.contains_key(k)) => {
            let fields: BTreeMap<String, &RawValue> = serde_json::from_str(raw.get())?;
            // Insert new fields without reformatting existing clips or parameter curves.
            if b.len() > a.len() {
                let added: BTreeMap<_, _> = b.iter().filter(|(k, _)| !a.contains_key(*k)).collect();
                let json = serde_json::to_string(&added)?;
                let offset = raw.get().as_ptr() as usize - text.as_ptr() as usize + 1;
                let comma = if a.is_empty() { "" } else { "," };
                edits.push((
                    offset,
                    offset,
                    format!("{}{comma}", &json[1..json.len() - 1]),
                ));
            }
            for (k, v) in a {
                if v != &b[k] {
                    splice(fields[k], v, &b[k], text, edits)?;
                }
            }
        }
        (Value::Array(a), Value::Array(b)) if a.len() == b.len() => {
            let values: Vec<&RawValue> = serde_json::from_str(raw.get())?;
            for (i, v) in a.iter().enumerate() {
                if v != &b[i] {
                    splice(values[i], v, &b[i], text, edits)?;
                }
            }
        }
        _ => {
            let start = raw.get().as_ptr() as usize - text.as_ptr() as usize;
            edits.push((
                start,
                start + raw.get().len(),
                serde_json::to_string(after)?,
            ));
        }
    }
    Ok(())
}

fn rewrite(text: &str, before: &Value, after: &Value) -> Result<String> {
    let mut edits = Vec::new();
    splice(serde_json::from_str(text)?, before, after, text, &mut edits)?;
    edits.sort_unstable_by_key(|e| e.0);
    let mut result = String::with_capacity(text.len());
    let mut offset = 0;
    for (start, end, replacement) in edits {
        result.push_str(&text[offset..start]);
        result.push_str(&replacement);
        offset = end;
    }
    result.push_str(&text[offset..]);
    Ok(result)
}

pub fn transact(
    path: &Path,
    expected: Option<&str>,
    tag: &str,
    change: impl FnOnce(&str) -> Result<(String, Value)>,
) -> Result<Value> {
    transact_checked(path, expected, tag, change, |_, _, _, _| Ok(()))
}

pub fn transact_checked(
    path: &Path,
    expected: Option<&str>,
    tag: &str,
    change: impl FnOnce(&str) -> Result<(String, Value)>,
    before_commit: impl FnOnce(
        &str,
        &stemdesk_schema::ProjectDocument,
        &stemdesk_schema::CanonicalProject,
        &mut Value,
    ) -> Result<()>,
) -> Result<Value> {
    let _lock = lock_project(path)?;
    let old = fs::read_to_string(path)?;
    let rev = revision(&old);
    if let Some(want) = expected
        && want != rev
    {
        bail!(failure(
            "REV_CONFLICT",
            json!({"expected":want,"actual":rev}),
            "Project changed; read it again"
        ))
    }
    let (next, mut result) = change(&old)?;
    let doc = parse_project(&next)?;
    let ir = compile_project(
        &doc,
        path.parent().unwrap_or(Path::new(".")),
        Some(&DefaultAssetValidator),
    )?;
    before_commit(&old, &doc, &ir, &mut result)?;
    if next != old {
        if fs::read_to_string(path)? != old {
            bail!(failure(
                "REV_CONFLICT",
                json!({"expected":rev}),
                "Project changed during the operation"
            ))
        }
        let backup = save_snapshot(path, &old, tag)?;
        replace_project(path, &next)?;
        result["backup"] = json!(backup);
    }
    result["rev"] = json!(revision(&next));
    Ok(result)
}

fn edit(
    path: &Path,
    expected: Option<&str>,
    tag: &str,
    mutate: impl FnOnce(&mut Value) -> Result<Value>,
) -> Result<Value> {
    transact(path, expected, tag, |text| {
        let original: Value = serde_json::from_str(text)?;
        let mut root = original.clone();
        let result = mutate(&mut root)?;
        Ok((rewrite(text, &original, &root)?, result))
    })
}

pub fn run_set(path: &Path, key: &str, value: &str, expected: Option<&str>) -> Result<Value> {
    let edited = vec![key.to_owned()];
    transact_checked(
        path,
        expected,
        "before_edit",
        |text| {
            let original: Value = serde_json::from_str(text)?;
            let mut root = original.clone();
            let parsed: Value = serde_json::from_str(value)?;
            apply_dot_set(&mut root, key, parsed.clone())?;
            Ok((
                rewrite(text, &original, &root)?,
                json!({"updated":key,"value":parsed}),
            ))
        },
        |_, doc, _, result| {
            let warns = macro_override_warnings(doc, &edited);
            if !warns.is_empty() {
                result["warnings"] = json!(warns);
            }
            Ok(())
        },
    )
    .context(EditPath(key.to_owned()))
}

/// Summarize a JSON edit value into a compact bounded representation so receipts and mixed
/// `--dry-run` previews never dump huge note arrays or objects into agent context.
pub fn summarize_value_compact(v: &Value) -> Value {
    const MAX_INLINE_CHARS: usize = 160;
    const MAX_INLINE_ARRAY: usize = 4;
    const MAX_INLINE_OBJECT_KEYS: usize = 6;

    match v {
        Value::Null | Value::Bool(_) | Value::Number(_) => v.clone(),
        Value::String(s) => {
            let chars = s.chars().count();
            if chars <= MAX_INLINE_CHARS
                && serde_json::to_string(v).is_ok_and(|j| j.len() <= MAX_INLINE_CHARS)
            {
                v.clone()
            } else {
                json!({"type": "string", "chars": chars, "truncated": true})
            }
        }
        Value::Array(arr) => {
            if arr.len() <= MAX_INLINE_ARRAY
                && serde_json::to_string(v).is_ok_and(|j| j.len() <= MAX_INLINE_CHARS)
            {
                v.clone()
            } else {
                json!({"type": "array", "count": arr.len(), "truncated": true})
            }
        }
        Value::Object(map) => {
            if map.len() <= MAX_INLINE_OBJECT_KEYS
                && serde_json::to_string(v).is_ok_and(|j| j.len() <= MAX_INLINE_CHARS)
            {
                v.clone()
            } else {
                json!({"type": "object", "keys": map.len(), "truncated": true})
            }
        }
    }
}

pub fn run_edit(
    path: &Path,
    ops: Option<&str>,
    deletes: &[String],
    expected: Option<&str>,
    dry_run: bool,
) -> Result<Value> {
    let values: Assignments = match ops {
        Some(text) => serde_json::from_str(text)?,
        None => Assignments::new(),
    };
    let op_count = values.len() + deletes.len();
    let edited_paths: Vec<String> = values.keys().cloned().collect();
    if dry_run {
        let old = fs::read_to_string(path)?;
        let rev = revision(&old);
        if let Some(want) = expected
            && want != rev
        {
            bail!(failure(
                "REV_CONFLICT",
                json!({"expected":want,"actual":rev}),
                "Project changed; read it again"
            ))
        }
        let outcome = apply_edits_with_meta(&old, &values, deletes)?;
        let next = outcome.text;
        let doc = parse_project(&next)?;
        compile_project(
            &doc,
            path.parent().unwrap_or(Path::new(".")),
            Some(&DefaultAssetValidator),
        )?;
        let candidate_rev = revision(&next);
        let mut out = json!({
            "dry_run": true,
            "valid": true,
            "operations": op_count,
            "rev": rev,
            "candidate_rev": candidate_rev,
            "next_rev": candidate_rev,
        });
        if outcome.transforms.is_empty() {
            out["changes"] = json!(unified_diff_docs(&old, "current", &next, "candidate")?);
        } else {
            out["transforms"] = Value::Array(outcome.transforms);
            let plain_assignments: Vec<Value> = values
                .iter()
                .filter(|(k, v)| transform::detect_directive(k, v).ok().flatten().is_none())
                .map(|(k, v)| json!({"path": k, "value": summarize_value_compact(v)}))
                .collect();
            if !plain_assignments.is_empty() {
                out["assignments"] = Value::Array(plain_assignments);
            }
            if !deletes.is_empty() {
                out["deletes"] = json!(deletes);
            }
        }
        let mut warns = outcome.warnings;
        warns.extend(macro_override_warnings(&doc, &edited_paths));
        if !warns.is_empty() {
            out["warnings"] = json!(warns);
        }
        return Ok(out);
    }
    transact_checked(
        path,
        expected,
        "before_edit",
        |text| {
            let outcome = apply_edits_with_meta(text, &values, deletes)?;
            let mut out = json!({"operations": op_count});
            if !deletes.is_empty() {
                out["deleted"] = json!(deletes.len());
            }
            if !outcome.transforms.is_empty() {
                out["transforms"] = Value::Array(outcome.transforms);
            }
            if !outcome.warnings.is_empty() {
                out["warnings"] = Value::Array(outcome.warnings);
            }
            Ok((outcome.text, out))
        },
        |_, doc, _, result| {
            let macro_warns = macro_override_warnings(doc, &edited_paths);
            if !macro_warns.is_empty() {
                if let Some(arr) = result.get_mut("warnings").and_then(Value::as_array_mut) {
                    arr.extend(macro_warns);
                } else {
                    result["warnings"] = Value::Array(macro_warns);
                }
            }
            Ok(())
        },
    )
}

pub type Assignments = BTreeMap<String, Value>;

pub struct EditOutcome {
    pub text: String,
    pub transforms: Vec<Value>,
    pub warnings: Vec<Value>,
}

pub fn apply_edits_with_meta(
    text: &str,
    values: &Assignments,
    deletes: &[String],
) -> Result<EditOutcome> {
    if values.is_empty() && deletes.is_empty() {
        bail!("Expected at least one dot-path assignment or --delete path")
    }
    let original: Value = serde_json::from_str(text)?;
    let mut root = original.clone();

    enum Op<'a> {
        Set(&'a Value),
        Directive(DirectiveKind, &'a Value),
        Delete,
    }
    let mut plan: Vec<(Target, &str, Op<'_>)> = Vec::with_capacity(values.len() + deletes.len());
    for (key, value) in values {
        let op = match transform::detect_directive(key, value)? {
            Some(kind) => Op::Directive(kind, value),
            None => Op::Set(value),
        };
        plan.push((resolve(&root, key, true)?, key.as_str(), op));
    }
    for key in deletes {
        plan.push((resolve(&root, key, false)?, key.as_str(), Op::Delete));
    }
    plan.sort_by(|a, b| a.0.parts.cmp(&b.0.parts));
    for pair in plan.windows(2) {
        if pair[1].0.parts.starts_with(&pair[0].0.parts) {
            bail!(failure(
                "OVERLAPPING_PATHS",
                json!({"path":pair[1].1,"other":pair[0].1}),
                "Conflicting assignments"
            ))
        }
    }

    let mut any_plain_set = false;
    let mut pending_directives: Vec<(DirectiveKind, &str, &Value)> = Vec::new();
    let mut pending_deletes = Vec::new();
    for (target, key, op) in plan {
        match op {
            Op::Set(value) => {
                target.assign(&mut root, value.clone());
                any_plain_set = true;
            }
            Op::Directive(kind, value) => pending_directives.push((kind, key, value)),
            Op::Delete => pending_deletes.push((target, key)),
        }
    }

    let mut transforms = Vec::new();
    let mut warnings = Vec::new();
    if !pending_directives.is_empty() {
        let doc = if any_plain_set {
            parse_project(&serde_json::to_string(&root)?)?
        } else {
            parse_project(text)?
        };
        for (kind, key, value) in pending_directives {
            let res = match kind {
                DirectiveKind::Transform => {
                    transform::apply_transform(&mut root, &doc, key, value)?
                }
                DirectiveKind::Detach => transform::apply_detach(&mut root, &doc, key, value)?,
            };
            transforms.push(res.summary);
            warnings.extend(res.warnings);
        }
    }

    // Apply deletions in reverse path order so higher array indices are removed before lower ones.
    for (target, key) in pending_deletes.into_iter().rev() {
        target.delete(&mut root, key)?;
    }
    Ok(EditOutcome {
        text: rewrite(text, &original, &root)?,
        transforms,
        warnings,
    })
}

pub fn run_patch(path: &Path, ops: &str, merge: bool, expected: Option<&str>) -> Result<Value> {
    edit(path, expected, "before_patch", |root| {
        let (count, mode) = if merge {
            json_patch::merge(root, &serde_json::from_str(ops)?);
            (1, "merge_patch")
        } else {
            let patch: json_patch::Patch = serde_json::from_str(ops)?;
            json_patch::patch(root, &patch).map_err(|e| {
                failure(
                    "PATCH_FAILED",
                    json!({"operation":e.operation,"path":e.path.to_string()}),
                    e.to_string(),
                )
            })?;
            (patch.0.len(), "json_patch")
        };
        Ok(json!({"operations":count,"mode":mode}))
    })
}
