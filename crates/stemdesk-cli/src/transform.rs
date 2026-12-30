//! Scoped declarative transforms (`$transform` on notes / automation params, `$detach` on clips).
use std::collections::BTreeMap;

use anyhow::{Result, bail};
use serde_json::{Map, Value, json};
use stemdesk_schema::{
    MidiClipSpec, NoteInput, NoteKey, Param, PatternSpec, ProjectDocument, TempoMap, TimeSig,
    TrackClipSpec, TrackMacroEntry, TrackSpec, apply_linear_local_ramp,
    compile_inline_midi_clip_note_timings, parse_bar_range, parse_note_key,
    realize_clip_repeat_for_detach, resolve_macro_ownership, tempo_map_from_project_v2,
};

use crate::diagnostic::failure;
use crate::mutate;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirectiveKind {
    Transform,
    Detach,
}

/// Returns `Some(DirectiveKind)` if `value` is a `$transform` or `$detach` directive object.
/// Rejects malformed multi-key objects that mix `$transform`/`$detach` with other keys.
pub fn detect_directive(path: &str, value: &Value) -> Result<Option<DirectiveKind>> {
    let Some(map) = value.as_object() else {
        return Ok(None);
    };
    let has_t = map.contains_key("$transform");
    let has_d = map.contains_key("$detach");
    if !has_t && !has_d {
        return Ok(None);
    }
    if map.len() != 1 {
        return Err(failure(
            "INVALID_TRANSFORM",
            json!({"path": path}),
            "Directive object must contain only `$transform` or `$detach`",
        ));
    }
    if has_t {
        Ok(Some(DirectiveKind::Transform))
    } else {
        Ok(Some(DirectiveKind::Detach))
    }
}

pub struct TransformResult {
    pub summary: Value,
    pub warnings: Vec<Value>,
}

fn project_tempo_and_bars(doc: &ProjectDocument) -> Result<(TempoMap, u32)> {
    match doc {
        ProjectDocument::V2(p) => {
            let tm = tempo_map_from_project_v2(p)?;
            let bars = p
                .bars
                .or_else(|| {
                    p.sections
                        .as_ref()
                        .map(|s| s.iter().map(|sec| sec.bars).sum())
                })
                .unwrap_or(4096)
                .max(1);
            Ok((tm, bars))
        }
        ProjectDocument::V1(p) => {
            let tm = TempoMap::constant(p.bpm, TimeSig::default())?;
            Ok((tm, p.bars.max(1)))
        }
    }
}

fn parse_bars_value(
    val: &Value,
    tempo: &TempoMap,
    max_bars: u32,
    path: &str,
) -> Result<(String, f64, f64)> {
    let spec = if let Some(s) = val.as_str() {
        s.to_owned()
    } else if let Some(arr) = val.as_array() {
        if arr.len() != 2 {
            return Err(failure(
                "INVALID_TRANSFORM",
                json!({"path": path, "bars": val}),
                "Expected `bars` as `[start_bar, end_bar]` or `\"start..end\"`",
            ));
        }
        let s = arr[0].as_u64().ok_or_else(|| {
            failure(
                "INVALID_TRANSFORM",
                json!({"path": path, "bars": val}),
                "`bars[0]` must be a positive integer bar number",
            )
        })?;
        let e = arr[1].as_u64().ok_or_else(|| {
            failure(
                "INVALID_TRANSFORM",
                json!({"path": path, "bars": val}),
                "`bars[1]` must be a positive integer bar number",
            )
        })?;
        format!("{s}..{e}")
    } else {
        return Err(failure(
            "INVALID_TRANSFORM",
            json!({"path": path, "bars": val}),
            "Expected `bars` as `[start_bar, end_bar]` or `\"start..end\"`",
        ));
    };

    let br = parse_bar_range(&spec, max_bars).map_err(|e| {
        failure(
            "INVALID_TRANSFORM",
            json!({"path": path, "bars": val}),
            format!("Invalid `bars` range: {e}"),
        )
    })?;
    let bpb = tempo.beats_per_bar();
    let start_beat = (br.start_bar - 1) as f64 * bpb;
    let end_beat = (br.end_bar - 1) as f64 * bpb;
    Ok((
        format!("{}..{}", br.start_bar, br.end_bar),
        start_beat,
        end_beat,
    ))
}

fn midi_to_note_name(midi: u8) -> String {
    const NAMES: [&str; 12] = [
        "C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B",
    ];
    let pc = (midi % 12) as usize;
    let oct = (midi as i32 / 12) - 1;
    format!("{}{oct}", NAMES[pc])
}

#[inline]
fn round6(v: f64) -> f64 {
    (v * 1_000_000.0).round() / 1_000_000.0
}

fn parse_clip_notes_path(path: &str) -> Option<(&str, usize)> {
    let rest = path.strip_prefix("tracks.")?;
    let (tid, tail) = rest.split_once(".clips.")?;
    let (idx_str, field) = tail.split_once('.')?;
    if field != "notes" {
        return None;
    }
    let idx = idx_str.parse::<usize>().ok()?;
    Some((tid, idx))
}

fn parse_track_notes_path(path: &str) -> Option<&str> {
    let tid = path.strip_prefix("tracks.")?.strip_suffix(".notes")?;
    (!tid.contains('.')).then_some(tid)
}

fn parse_track_clips_path(path: &str) -> Option<&str> {
    let tid = path.strip_prefix("tracks.")?.strip_suffix(".clips")?;
    (!tid.contains('.')).then_some(tid)
}

/// Apply a `$transform` directive on `root` at `path` (either scoped note transform or local
/// linear automation ramp).
pub fn apply_transform(
    root: &mut Value,
    doc: &ProjectDocument,
    path: &str,
    directive: &Value,
) -> Result<TransformResult> {
    let spec = directive
        .get("$transform")
        .and_then(Value::as_object)
        .ok_or_else(|| {
            failure(
                "INVALID_TRANSFORM",
                json!({"path": path}),
                "`$transform` value must be a JSON object",
            )
        })?;

    let has_ramp = spec.contains_key("ramp");
    let has_note_ops = spec.contains_key("scale_vel") || spec.contains_key("transpose");
    if has_ramp && has_note_ops {
        return Err(failure(
            "INVALID_TRANSFORM",
            json!({"path": path}),
            "Cannot combine `ramp` with note operations (`scale_vel` / `transpose`)",
        ));
    }
    if !has_ramp && !has_note_ops {
        return Err(failure(
            "INVALID_TRANSFORM",
            json!({"path": path}),
            "`$transform` must specify `scale_vel`/`transpose` (notes) or `ramp` (automation)",
        ));
    }

    let (tempo, max_bars) = project_tempo_and_bars(doc)?;
    let bars_val = spec.get("bars").ok_or_else(|| {
        failure(
            "INVALID_TRANSFORM",
            json!({"path": path}),
            "`$transform` requires a `bars` field (`[start, end]` or `\"start..end\"`)",
        )
    })?;
    let (bars_label, start_beat, end_beat) = parse_bars_value(bars_val, &tempo, max_bars, path)?;

    if has_ramp {
        for k in spec.keys() {
            if k != "bars" && k != "ramp" {
                return Err(failure(
                    "INVALID_TRANSFORM",
                    json!({"path": path, "field": k}),
                    format!("Unknown `$transform` key {k:?} for automation ramp"),
                ));
            }
        }
        apply_automation_ramp(
            root,
            doc,
            path,
            &bars_label,
            start_beat,
            end_beat,
            &spec["ramp"],
        )
    } else {
        for k in spec.keys() {
            if !matches!(k.as_str(), "bars" | "scale_vel" | "transpose") {
                return Err(failure(
                    "INVALID_TRANSFORM",
                    json!({"path": path, "field": k}),
                    format!("Unknown `$transform` key {k:?} for note transform"),
                ));
            }
        }
        let scale_vel = match spec.get("scale_vel") {
            None => None,
            Some(v) => {
                let s = v.as_f64().ok_or_else(|| {
                    failure(
                        "INVALID_TRANSFORM",
                        json!({"path": path, "scale_vel": v}),
                        "`scale_vel` must be a finite positive number",
                    )
                })?;
                if !s.is_finite() || s <= 0.0 {
                    return Err(failure(
                        "INVALID_TRANSFORM",
                        json!({"path": path, "scale_vel": v}),
                        "`scale_vel` must be a finite positive number",
                    ));
                }
                Some(s)
            }
        };
        let transpose = match spec.get("transpose") {
            None => None,
            Some(v) => {
                let t = v.as_i64().ok_or_else(|| {
                    failure(
                        "INVALID_TRANSFORM",
                        json!({"path": path, "transpose": v}),
                        "`transpose` must be an integer number of semitones",
                    )
                })?;
                if !(-127..=127).contains(&t) {
                    return Err(failure(
                        "INVALID_TRANSFORM",
                        json!({"path": path, "transpose": v}),
                        "`transpose` must be in -127..=127 semitones",
                    ));
                }
                Some(t)
            }
        };
        apply_note_transform(
            root,
            doc,
            path,
            &bars_label,
            start_beat,
            end_beat,
            scale_vel,
            transpose,
        )
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_note_transform(
    root: &mut Value,
    doc: &ProjectDocument,
    path: &str,
    bars_label: &str,
    start_beat: f64,
    end_beat: f64,
    scale_vel: Option<f64>,
    transpose: Option<i64>,
) -> Result<TransformResult> {
    if parse_track_clips_path(path).is_some() {
        return Err(failure(
            "UNSUPPORTED_SCOPED_TARGET",
            json!({
                "path": path,
                "hint": format!("Inspect clip occurrences with `desk get <file> {path} --bars {bars_label}` and isolate a repeat with `\"$detach\"` first"),
            }),
            "Cannot apply note `$transform` directly to a `clips` array; `$detach` the target repeat first",
        ));
    }
    if path.starts_with("patterns.") {
        return Err(failure(
            "PATTERN_SHARED_SOURCE",
            json!({
                "path": path,
                "hint": "Pattern notes may be shared across clips; inspect `desk get <file> tracks.<id>.clips --bars A..B` and `$detach` a specific repeat first",
            }),
            "Refusing scoped `$transform` on shared pattern notes; `$detach` the target clip repeat first",
        ));
    }

    let (origin_beat, compiled_beats): (f64, Option<Vec<f64>>) = if let Some(tid) =
        parse_track_notes_path(path)
    {
        let start = match doc {
            ProjectDocument::V2(p) => p.tracks.get(tid).map_or(0.0, |t| t.start),
            ProjectDocument::V1(p) => p.tracks.get(tid).map_or(0.0, |t| t.start),
        };
        if !start.is_finite() || start < 0.0 {
            bail!("Track {tid:?} has invalid start offset {start}");
        }
        (start, None)
    } else if let Some((tid, clip_idx)) = parse_clip_notes_path(path) {
        let clip_val = mutate::get(root, &format!("tracks.{tid}.clips.{clip_idx}"))?;
        let has_pattern = clip_val.get("pattern").is_some_and(|v| !v.is_null());
        if has_pattern {
            return Err(failure(
                "PATTERN_SHARED_SOURCE",
                json!({
                    "path": path,
                    "hint": format!("Inspect with `desk get <file> tracks.{tid}.clips --bars {bars_label}` and isolate with `{{\"$detach\":{{\"clip\":{clip_idx},\"repeat\":0}}}}` first"),
                }),
                "Clip references a shared pattern; `$detach` it before applying `$transform`",
            ));
        }
        let repeat = clip_val.get("repeat").and_then(Value::as_u64).unwrap_or(1);
        if repeat != 1 {
            return Err(failure(
                "UNSUPPORTED_SCOPED_TARGET",
                json!({
                    "path": path,
                    "repeat": repeat,
                    "hint": format!("Clip repeats {repeat} times; inspect with `desk get <file> tracks.{tid}.clips --bars {bars_label}` and `$detach` the target repeat first"),
                }),
                format!(
                    "Refusing `$transform` on repeating inline clip (repeat={repeat}); `$detach` a single repeat first"
                ),
            ));
        }
        let mc: MidiClipSpec = serde_json::from_value(clip_val.clone())?;
        let compiled = compile_inline_midi_clip_note_timings(tid, &mc)?;
        if compiled.has_stochastic_timing {
            return Err(failure(
                "UNSUPPORTED_SCOPED_TIMING",
                json!({
                    "path": path,
                    "hint": format!(
                        "Clip {clip_idx} has active `humanize.timing_ms > 0` which can shift note onsets across bar boundaries; materialize via `{{\"tracks.{tid}.clips\":{{\"$detach\":{{\"clip\":{clip_idx},\"repeat\":0}}}}}}` first"
                    ),
                }),
                "Refusing bar-scoped `$transform` on inline clip with stochastic timing (`humanize.timing_ms > 0`)",
            ));
        }
        let beats: Vec<f64> = compiled.notes.iter().map(|n| n.compiled_beat).collect();
        (compiled.start_beat, Some(beats))
    } else {
        return Err(failure(
            "UNSUPPORTED_SCOPED_TARGET",
            json!({"path": path}),
            "Note `$transform` targets explicit `tracks.<id>.notes` or a detached inline clip's `tracks.<id>.clips.<idx>.notes`",
        ));
    };

    let current = mutate::get(root, path)?.clone();
    let mut arr = current.as_array().cloned().ok_or_else(|| {
        failure(
            "UNSUPPORTED_SCOPED_TARGET",
            json!({"path": path}),
            "Target path is not a notes array",
        )
    })?;

    let mut matched = 0usize;
    let mut changed = 0usize;
    let mut clamped = 0usize;
    let mut vel_b_min = f64::INFINITY;
    let mut vel_b_max = f64::NEG_INFINITY;
    let mut vel_a_min = f64::INFINITY;
    let mut vel_a_max = f64::NEG_INFINITY;
    let mut key_b_min = u8::MAX;
    let mut key_b_max = u8::MIN;
    let mut key_a_min = u8::MAX;
    let mut key_a_max = u8::MIN;

    for (idx, item) in arr.iter_mut().enumerate() {
        let parsed: NoteInput = serde_json::from_value(item.clone())?;
        let local_beat = match &parsed {
            NoteInput::Tuple(t) => t[0],
            NoteInput::Rich(r) => r.beat,
        };
        let project_beat = compiled_beats
            .as_ref()
            .and_then(|v| v.get(idx).copied())
            .unwrap_or(local_beat + origin_beat);
        // Strictly match note onsets in [start_beat, end_beat); never mutate sustained notes from earlier.
        if !(project_beat >= start_beat && project_beat < end_beat) {
            continue;
        }
        matched += 1;
        let before_item = item.clone();

        match parsed {
            NoteInput::Tuple([_b, _d, midi_f, vel]) => {
                let midi_orig = midi_f.round() as i64;
                if !(0..=127).contains(&midi_orig) || (midi_f - (midi_orig as f64)).abs() > 1e-6 {
                    bail!("Invalid MIDI key {midi_f} in tuple note");
                }
                let orig_u8 = midi_orig as u8;
                key_b_min = key_b_min.min(orig_u8);
                key_b_max = key_b_max.max(orig_u8);
                vel_b_min = vel_b_min.min(vel);
                vel_b_max = vel_b_max.max(vel);

                let mut new_midi = orig_u8;
                if let Some(semi) = transpose {
                    let raw = midi_orig + semi;
                    let clamped_m = raw.clamp(0, 127);
                    if clamped_m != raw {
                        clamped += 1;
                    }
                    new_midi = clamped_m as u8;
                    item[2] = json!(new_midi);
                }

                let mut new_vel = vel;
                if let Some(scale) = scale_vel {
                    let raw = vel * scale;
                    if !(1e-5..=1.0).contains(&raw) {
                        clamped += 1;
                    }
                    new_vel = round6(raw.clamp(1e-5, 1.0)).clamp(1e-5, 1.0);
                    item[3] = json!(new_vel);
                }

                key_a_min = key_a_min.min(new_midi);
                key_a_max = key_a_max.max(new_midi);
                vel_a_min = vel_a_min.min(new_vel);
                vel_a_max = vel_a_max.max(new_vel);
            }
            NoteInput::Rich(r) => {
                let orig_u8 = parse_note_key(&r.key)?;
                let vel = r.vel;
                key_b_min = key_b_min.min(orig_u8);
                key_b_max = key_b_max.max(orig_u8);
                vel_b_min = vel_b_min.min(vel);
                vel_b_max = vel_b_max.max(vel);

                let obj = item.as_object_mut().expect("rich note object");
                let mut new_midi = orig_u8;
                if let Some(semi) = transpose {
                    let raw = (orig_u8 as i64) + semi;
                    let clamped_m = raw.clamp(0, 127);
                    if clamped_m != raw {
                        clamped += 1;
                    }
                    new_midi = clamped_m as u8;
                    match &r.key {
                        NoteKey::Midi(_) => {
                            obj.insert("key".into(), json!(new_midi));
                        }
                        NoteKey::Name(_) => {
                            obj.insert("key".into(), json!(midi_to_note_name(new_midi)));
                        }
                    }
                }

                let mut new_vel = vel;
                if let Some(scale) = scale_vel {
                    let raw = vel * scale;
                    if !(1e-5..=1.0).contains(&raw) {
                        clamped += 1;
                    }
                    new_vel = round6(raw.clamp(1e-5, 1.0)).clamp(1e-5, 1.0);
                    obj.insert("vel".into(), json!(new_vel));
                }

                key_a_min = key_a_min.min(new_midi);
                key_a_max = key_a_max.max(new_midi);
                vel_a_min = vel_a_min.min(new_vel);
                vel_a_max = vel_a_max.max(new_vel);
            }
        }

        if *item != before_item {
            changed += 1;
        }
    }

    mutate::apply_dot_set(root, path, Value::Array(arr))?;

    let mut summary = json!({
        "path": path,
        "kind": "notes",
        "bars": bars_label,
        "beat_range": [start_beat, end_beat],
        "matched": matched,
        "changed": changed,
        "clamped": clamped,
    });
    if matched > 0 {
        summary["vel_range_before"] = json!([round6(vel_b_min), round6(vel_b_max)]);
        summary["vel_range_after"] = json!([round6(vel_a_min), round6(vel_a_max)]);
        summary["key_range_before"] = json!([key_b_min, key_b_max]);
        summary["key_range_after"] = json!([key_a_min, key_a_max]);
    }
    Ok(TransformResult {
        summary,
        warnings: Vec::new(),
    })
}

fn apply_automation_ramp(
    root: &mut Value,
    doc: &ProjectDocument,
    path: &str,
    bars_label: &str,
    start_beat: f64,
    end_beat: f64,
    ramp_val: &Value,
) -> Result<TransformResult> {
    let ramp = ramp_val.as_object().ok_or_else(|| {
        failure(
            "INVALID_TRANSFORM",
            json!({"path": path}),
            "`ramp` must be a JSON object `{from?, to}`",
        )
    })?;
    for k in ramp.keys() {
        if k != "from" && k != "to" {
            return Err(failure(
                "INVALID_TRANSFORM",
                json!({"path": path, "field": k}),
                format!("Unknown key {k:?} inside `ramp` (expected `from` and/or `to`)"),
            ));
        }
    }
    let from = match ramp.get("from") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let f = v.as_f64().ok_or_else(|| {
                failure(
                    "INVALID_TRANSFORM",
                    json!({"path": path, "from": v}),
                    "`ramp.from` must be a finite number",
                )
            })?;
            if !f.is_finite() {
                return Err(failure(
                    "INVALID_TRANSFORM",
                    json!({"path": path, "from": v}),
                    "`ramp.from` must be finite",
                ));
            }
            Some(f)
        }
    };
    let to_val = ramp.get("to").ok_or_else(|| {
        failure(
            "INVALID_TRANSFORM",
            json!({"path": path}),
            "`ramp` requires a `to` target value",
        )
    })?;
    let to = to_val.as_f64().ok_or_else(|| {
        failure(
            "INVALID_TRANSFORM",
            json!({"path": path, "to": to_val}),
            "`ramp.to` must be a finite number",
        )
    })?;
    if !to.is_finite() {
        return Err(failure(
            "INVALID_TRANSFORM",
            json!({"path": path, "to": to_val}),
            "`ramp.to` must be finite",
        ));
    }

    // Resolve authored Param (or schema default when an optional Param field was omitted).
    let param: Param = match mutate::get(root, path) {
        Ok(val) => serde_json::from_value(val.clone()).map_err(|_| {
            failure(
                "UNSUPPORTED_AUTOMATION_TRANSFORM",
                json!({"path": path}),
                format!("Path {path:?} is not an automatable Param"),
            )
        })?,
        Err(get_err) => {
            let ProjectDocument::V2(p) = doc else {
                return Err(get_err);
            };
            // Resolve omitted-field schema defaults against a macro-cleared clone so
            // macro-bound omitted params never leak the macro's value/LFO into the
            // authored baseline (OVERRIDDEN_BY_MACRO warning still runs against `doc`).
            let mut unmacroed = p.clone();
            unmacroed.macros.clear();
            for bus in unmacroed.buses.values_mut() {
                bus.macros.clear();
            }
            for track in unmacroed.tracks.values_mut() {
                track
                    .macros
                    .retain(|_, m| !matches!(m, TrackMacroEntry::Native(_)));
            }
            let map = resolve_macro_ownership(&unmacroed)?;
            let eff = map
                .resolve_effective(root, path, None, None)
                .map_err(|_| get_err)?;
            eff.effective_param.ok_or_else(|| {
                failure(
                    "UNSUPPORTED_AUTOMATION_TRANSFORM",
                    json!({"path": path}),
                    format!("Path {path:?} is not an automatable Param"),
                )
            })?
        }
    };

    let outcome = apply_linear_local_ramp(&param, start_beat, end_beat, from, to).map_err(|e| {
        let msg = e.to_string();
        if msg.contains("UNSUPPORTED_AUTOMATION_TRANSFORM:") {
            failure(
                "UNSUPPORTED_AUTOMATION_TRANSFORM",
                json!({"path": path}),
                msg,
            )
        } else {
            e.into()
        }
    })?;

    mutate::apply_dot_set(root, path, serde_json::to_value(&outcome.param)?)?;

    let summary = json!({
        "path": path,
        "kind": "automation_ramp",
        "bars": bars_label,
        "beat_range": [outcome.start_beat, outcome.end_beat],
        "from": outcome.from,
        "to": outcome.to,
        "points_before": outcome.points_before,
        "points_after": outcome.points_after,
        "value_at_start_before": outcome.value_at_start_before,
        "value_at_start_after": outcome.value_at_start_after,
        "value_at_end_before": outcome.value_at_end_before,
        "value_at_end_after": outcome.value_at_end_after,
        "discontinuous_start": outcome.discontinuous_start,
        "discontinuous_end": outcome.discontinuous_end,
    });
    Ok(TransformResult {
        summary,
        warnings: Vec::new(),
    })
}

fn build_track_zone_map(track: &TrackSpec) -> Result<Option<BTreeMap<String, u8>>> {
    if let Some(sampler) = &track.sampler {
        let mut map = BTreeMap::new();
        for z in &sampler.zones {
            let key_lo = match (&z.key, &z.key_range) {
                (Some(k), None) => Some(parse_note_key(k)?),
                (None, Some([lo, _])) => Some(parse_note_key(lo)?),
                _ => None,
            };
            if let (Some(name), Some(m)) = (&z.name, key_lo) {
                map.insert(name.clone(), m);
            }
        }
        return Ok(Some(map));
    }
    if let Some(rack) = &track.drum_rack {
        let mut map = BTreeMap::new();
        for pad in &rack.pads {
            let key_lo = match (&pad.key, &pad.key_range) {
                (Some(k), None) => Some(parse_note_key(k)?),
                (None, Some([lo, _])) => Some(parse_note_key(lo)?),
                _ => None,
            };
            if let (Some(name), Some(m)) = (&pad.name, key_lo) {
                map.insert(name.clone(), m);
            }
        }
        return Ok(Some(map));
    }
    Ok(None)
}

fn expand_step_grid_to_notes(
    pat_name: &str,
    pat: &PatternSpec,
    zone_map: Option<&BTreeMap<String, u8>>,
) -> Result<Vec<NoteInput>> {
    let steps = pat.steps.as_ref().expect("steps present");
    let mut out: Vec<[f64; 4]> = Vec::new();
    for (lane, seq) in &steps.lanes {
        let key = if let Some(zm) = zone_map {
            if let Some(&k) = zm.get(lane) {
                k
            } else {
                parse_note_key(&NoteKey::Name(lane.clone()))?
            }
        } else {
            parse_note_key(&NoteKey::Name(lane.clone()))?
        };
        let chars: Vec<char> = seq
            .chars()
            .filter(|c| !c.is_ascii_whitespace() && *c != '|')
            .collect();
        let mut last_idx: Option<usize> = None;
        for (idx, ch) in chars.into_iter().enumerate() {
            match ch {
                '.' | '-' => last_idx = None,
                '~' => {
                    let prev_i = last_idx.ok_or_else(|| {
                        anyhow::anyhow!(
                            "Pattern {pat_name:?} lane {lane:?} has tie `~` with no preceding hit"
                        )
                    })?;
                    out[prev_i][1] += steps.step_beats;
                }
                'X' | 'x' | 'o' | 'g' => {
                    let vel = match ch {
                        'X' => 1.0,
                        'x' => 0.85,
                        'o' => 0.55,
                        'g' => 0.30,
                        _ => unreachable!(),
                    };
                    let pos = out.len();
                    out.push([
                        (idx as f64) * steps.step_beats,
                        steps.step_beats,
                        key as f64,
                        vel,
                    ]);
                    last_idx = Some(pos);
                }
                other => bail!("Pattern {pat_name:?}: invalid step char {other:?}"),
            }
        }
    }
    Ok(out.into_iter().map(NoteInput::Tuple).collect())
}

pub fn midi_clip_loop_beats(
    mc: &MidiClipSpec,
    patterns: &BTreeMap<String, PatternSpec>,
) -> Result<f64> {
    if let Some(lb) = mc.loop_beats {
        return Ok(lb);
    }
    if let Some(pat_name) = &mc.pattern {
        let pat = patterns
            .get(pat_name)
            .ok_or_else(|| anyhow::anyhow!("Unknown pattern {pat_name:?}"))?;
        return Ok(pat.length_beats);
    }
    let notes = mc
        .notes
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("MIDI clip missing both `pattern` and `notes`"))?;
    let mut max_end = 0.0_f64;
    for n in notes {
        let (b, d) = match n {
            NoteInput::Tuple(t) => (t[0], t[1]),
            NoteInput::Rich(r) => (r.beat, r.dur),
        };
        max_end = max_end.max(b + d);
    }
    Ok(max_end.max(1.0))
}

/// Apply a `$detach` directive on `tracks.<id>.clips`, preserving compiled IR when stochastic
/// timing/velocity/probability is active.
pub fn apply_detach(
    root: &mut Value,
    doc: &ProjectDocument,
    path: &str,
    directive: &Value,
) -> Result<TransformResult> {
    let tid = parse_track_clips_path(path).ok_or_else(|| {
        failure(
            "UNSUPPORTED_SCOPED_TARGET",
            json!({"path": path}),
            "`$detach` targets `tracks.<id>.clips` on a Format 2 project",
        )
    })?;
    let ProjectDocument::V2(p) = doc else {
        return Err(failure(
            "UNSUPPORTED_SCOPED_TARGET",
            json!({"path": path}),
            "`$detach` requires a Format 2 project",
        ));
    };
    let track = p.tracks.get(tid).ok_or_else(|| {
        failure(
            "PATH_NOT_FOUND",
            json!({"path": path, "segment": tid}),
            format!("Unknown track {tid:?}"),
        )
    })?;
    let typed_clips = track.clips.as_ref().ok_or_else(|| {
        failure(
            "PATH_NOT_FOUND",
            json!({"path": path, "segment": "clips"}),
            format!("Track {tid:?} has no `clips` array"),
        )
    })?;

    let spec = directive
        .get("$detach")
        .and_then(Value::as_object)
        .ok_or_else(|| {
            failure(
                "INVALID_TRANSFORM",
                json!({"path": path}),
                "`$detach` value must be a JSON object",
            )
        })?;
    for k in spec.keys() {
        if !matches!(k.as_str(), "clip" | "repeat" | "bars" | "allow_reroll") {
            return Err(failure(
                "INVALID_TRANSFORM",
                json!({"path": path, "field": k}),
                format!(
                    "Unknown `$detach` key {k:?} (expected `clip`, `repeat`, `bars`, or `allow_reroll`)"
                ),
            ));
        }
    }
    let allow_reroll = match spec.get("allow_reroll") {
        None => false,
        Some(v) => v.as_bool().ok_or_else(|| {
            failure(
                "INVALID_TRANSFORM",
                json!({"path": path, "allow_reroll": v}),
                "`allow_reroll` must be a boolean",
            )
        })?,
    };

    let clip_opt = match spec.get("clip") {
        None => None,
        Some(v) => Some(v.as_u64().ok_or_else(|| {
            failure(
                "INVALID_TRANSFORM",
                json!({"path": path, "clip": v}),
                "`clip` must be a non-negative integer index",
            )
        })? as usize),
    };
    let repeat_opt = match spec.get("repeat") {
        None => None,
        Some(v) => Some(v.as_u64().ok_or_else(|| {
            failure(
                "INVALID_TRANSFORM",
                json!({"path": path, "repeat": v}),
                "`repeat` must be a non-negative integer repeat index",
            )
        })? as usize),
    };

    let (clip_idx, repeat_idx) = if let Some(bars_val) = spec.get("bars") {
        if repeat_opt.is_some() {
            return Err(failure(
                "INVALID_TRANSFORM",
                json!({"path": path}),
                "Specify either `bars` or `repeat` inside `$detach`, not both",
            ));
        }
        let (tempo, max_bars) = project_tempo_and_bars(doc)?;
        let (_bars_label, start_beat, end_beat) =
            parse_bars_value(bars_val, &tempo, max_bars, path)?;
        let mut matches: Vec<(usize, usize, Option<String>, [f64; 2])> = Vec::new();
        for (ci, tc) in typed_clips.iter().enumerate() {
            if clip_opt.is_some_and(|want| want != ci) {
                continue;
            }
            let TrackClipSpec::Midi(mc) = tc else {
                continue;
            };
            let lb = midi_clip_loop_beats(mc, &p.patterns)?;
            for r in 0..(mc.repeat as usize) {
                let occ_s = mc.start_beat + (r as f64) * lb;
                let occ_e = occ_s + lb;
                if occ_s < end_beat && occ_e > start_beat {
                    matches.push((ci, r, mc.pattern.clone(), [occ_s, occ_e]));
                }
            }
        }
        match matches.len() {
            0 => {
                return Err(failure(
                    "DETACH_NO_MATCH",
                    json!({"path": path, "bars": bars_val}),
                    "No MIDI clip occurrence intersects the requested `bars` window",
                ));
            }
            1 => (matches[0].0, matches[0].1),
            _ => {
                let candidates: Vec<Value> = matches
                    .iter()
                    .map(|(ci, r, pat, rng)| {
                        json!({
                            "clip": ci,
                            "repeat": r,
                            "pattern": pat,
                            "occurrence_beat_range": rng,
                        })
                    })
                    .collect();
                return Err(failure(
                    "AMBIGUOUS_DETACH",
                    json!({"path": path, "bars": bars_val, "matches": candidates}),
                    "Multiple clip occurrences intersect `bars`; specify explicit `clip` and `repeat`",
                ));
            }
        }
    } else {
        let ci = clip_opt.ok_or_else(|| {
            failure(
                "INVALID_TRANSFORM",
                json!({"path": path}),
                "`$detach` requires `{clip, repeat}` or `{bars}`",
            )
        })?;
        let tc = typed_clips.get(ci).ok_or_else(|| {
            failure(
                "PATH_NOT_FOUND",
                json!({"path": path, "clip": ci}),
                format!("Clip index {ci} out of bounds (len={})", typed_clips.len()),
            )
        })?;
        let TrackClipSpec::Midi(mc) = tc else {
            return Err(failure(
                "UNSUPPORTED_SCOPED_TARGET",
                json!({"path": path, "clip": ci}),
                "Audio clips cannot be detached with `$detach`",
            ));
        };
        let r = match repeat_opt {
            Some(r) => r,
            None if mc.repeat == 1 => 0,
            None => {
                return Err(failure(
                    "INVALID_TRANSFORM",
                    json!({"path": path, "clip": ci, "total_repeats": mc.repeat}),
                    "Specify `repeat` index (0-based) for repeating clip",
                ));
            }
        };
        (ci, r)
    };

    let TrackClipSpec::Midi(mc) = typed_clips.get(clip_idx).ok_or_else(|| {
        failure(
            "PATH_NOT_FOUND",
            json!({"path": path, "clip": clip_idx}),
            format!("Clip index {clip_idx} out of bounds"),
        )
    })?
    else {
        return Err(failure(
            "UNSUPPORTED_SCOPED_TARGET",
            json!({"path": path, "clip": clip_idx}),
            "Audio clips cannot be detached with `$detach`",
        ));
    };

    let total_repeats = mc.repeat as usize;
    if repeat_idx >= total_repeats {
        return Err(failure(
            "INVALID_TRANSFORM",
            json!({"path": path, "clip": clip_idx, "repeat": repeat_idx, "total_repeats": total_repeats}),
            format!("Repeat index {repeat_idx} out of range 0..{total_repeats}"),
        ));
    }

    let realized = realize_clip_repeat_for_detach(p, tid, clip_idx, repeat_idx)?;
    let loop_beats = realized.loop_beats;
    let source_pattern = mc.pattern.clone();
    let is_stochastic = realized.is_stochastic;

    if is_stochastic && realized.has_suffix && !allow_reroll {
        return Err(failure(
            "NON_PRESERVING_DETACH",
            json!({
                "path": path,
                "clip_index": clip_idx,
                "repeat_index": repeat_idx,
                "total_repeats": total_repeats,
                "hint": format!(
                    "Detaching non-last repeat {repeat_idx} of stochastic clip {clip_idx} (humanize or probability < 1) would re-roll suffix repeats; pass `\"allow_reroll\": true` inside `$detach` to opt in"
                ),
            }),
            "Refusing `$detach` on non-last repeat of stochastic clip without `allow_reroll: true`",
        ));
    }

    let occ_start = realized.nominal_start_beat;
    let occ_end = occ_start + loop_beats;

    // For stochastic clips, materialize exact compiler-realized events so prefix + detached repeat
    // produce byte-identical compiled `CanonicalTrack.notes`. For deterministic clips, preserve
    // authored source notes and clip transforms (transpose/velocity_scale/swing) verbatim.
    let (detached_val, materialized) = if is_stochastic {
        (serde_json::to_value(&realized.realized_clip)?, true)
    } else {
        let detached_notes: Vec<NoteInput> = if let Some(pat_name) = &mc.pattern {
            let pat = p
                .patterns
                .get(pat_name)
                .ok_or_else(|| anyhow::anyhow!("Unknown pattern {pat_name:?}"))?;
            if let Some(notes) = &pat.notes {
                notes.clone()
            } else if pat.steps.is_some() {
                let zm = build_track_zone_map(track)?;
                expand_step_grid_to_notes(pat_name, pat, zm.as_ref())?
            } else {
                bail!("Pattern {pat_name:?} has neither `notes` nor `steps`");
            }
        } else {
            mc.notes.clone().unwrap_or_default()
        };
        let detached_spec = MidiClipSpec {
            pattern: None,
            notes: Some(detached_notes),
            start_beat: occ_start,
            repeat: 1,
            loop_beats: Some(loop_beats),
            transpose: mc.transpose,
            velocity_scale: mc.velocity_scale,
            swing: mc.swing,
            swing_grid_beats: mc.swing_grid_beats,
            humanize: mc.humanize.clone(),
        };
        (serde_json::to_value(&detached_spec)?, false)
    };

    let mut clips_arr = mutate::get(root, path)?
        .as_array()
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("Expected clips array"))?;
    let orig_len = clips_arr.len();
    let mut warnings = Vec::new();

    let (detached_clip_index, prefix_repeats, suffix_repeats, suffix_clip_index) = if repeat_idx
        == 0
        && total_repeats == 1
    {
        // Single-occurrence clip: materialize in place at clip_idx.
        clips_arr[clip_idx] = detached_val;
        (clip_idx, 0usize, 0usize, None)
    } else if repeat_idx == 0 {
        // First repeat of N > 1: place detached repeat in-place at clip_idx so later clips keep
        // their clip_idx, and append suffix [1..N) at the end with pinned loop_beats.
        let mut suffix_val = clips_arr[clip_idx].clone();
        if let Some(obj) = suffix_val.as_object_mut() {
            obj.insert("start_beat".into(), json!(mc.start_beat + loop_beats));
            obj.insert("repeat".into(), json!(total_repeats - 1));
            obj.insert("loop_beats".into(), json!(loop_beats));
        }
        clips_arr[clip_idx] = detached_val;
        clips_arr.push(suffix_val);
        if is_stochastic {
            warnings.push(json!({
                "code": "SUFFIX_RNG_STREAM_CHANGED",
                "path": path,
                "clip": clip_idx,
                "suffix_clip_index": orig_len,
                "hint": "Suffix repeats start a fresh RNG stream at the appended clip index because allow_reroll was enabled on a stochastic clip",
            }));
        }
        (clip_idx, 0usize, total_repeats - 1, Some(orig_len))
    } else {
        // Keep prefix [0..r) IN PLACE at clip_idx with pinned loop_beats so earlier repeats
        // consume identical RNG draws and remain 100% byte-identical!
        if let Some(obj) = clips_arr[clip_idx].as_object_mut() {
            obj.insert("repeat".into(), json!(repeat_idx));
            obj.insert("loop_beats".into(), json!(loop_beats));
        }
        // Append detached repeat at END so later unrelated clips j > clip_idx keep their clip_idx.
        let det_idx = orig_len;
        clips_arr.push(detached_val);

        let suffix_count = total_repeats - repeat_idx - 1;
        let suf_idx_opt = if suffix_count > 0 {
            let mut suffix_val = serde_json::to_value(mc)?;
            if let Some(obj) = suffix_val.as_object_mut() {
                obj.insert(
                    "start_beat".into(),
                    json!(mc.start_beat + ((repeat_idx + 1) as f64) * loop_beats),
                );
                obj.insert("repeat".into(), json!(suffix_count));
                obj.insert("loop_beats".into(), json!(loop_beats));
            }
            let suf_idx = orig_len + 1;
            clips_arr.push(suffix_val);
            if is_stochastic {
                warnings.push(json!({
                    "code": "SUFFIX_RNG_STREAM_CHANGED",
                    "path": path,
                    "clip": clip_idx,
                    "suffix_clip_index": suf_idx,
                    "hint": "Prefix and detached repeats stay IR-identical, but suffix repeats start a fresh RNG stream at the appended clip index because allow_reroll was enabled",
                }));
            }
            Some(suf_idx)
        } else {
            None
        };
        (det_idx, repeat_idx, suffix_count, suf_idx_opt)
    };

    mutate::apply_dot_set(root, path, Value::Array(clips_arr))?;

    let mut summary = Map::new();
    summary.insert("path".into(), json!(path));
    summary.insert("kind".into(), json!("detach"));
    summary.insert("clip_index".into(), json!(clip_idx));
    summary.insert("detached_clip_index".into(), json!(detached_clip_index));
    summary.insert(
        "detached_notes_path".into(),
        json!(format!("tracks.{tid}.clips.{detached_clip_index}.notes")),
    );
    summary.insert("source_pattern".into(), json!(source_pattern));
    summary.insert("repeat_index".into(), json!(repeat_idx));
    summary.insert("occurrence_beat_range".into(), json!([occ_start, occ_end]));
    summary.insert("prefix_repeats".into(), json!(prefix_repeats));
    summary.insert("suffix_repeats".into(), json!(suffix_repeats));
    if materialized {
        summary.insert("materialized".into(), json!(true));
    }
    if let Some(si) = suffix_clip_index {
        summary.insert("suffix_clip_index".into(), json!(si));
    }

    Ok(TransformResult {
        summary: Value::Object(summary),
        warnings,
    })
}
