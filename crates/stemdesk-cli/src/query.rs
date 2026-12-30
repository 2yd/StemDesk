use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};

use crate::diagnostic::failure;
use crate::mutate::{get, revision};
use crate::transform::midi_clip_loop_beats;
use anyhow::{Result, bail};
use serde_json::{Map, Value, json};
use stemdesk_schema::{
    AudioAnalysis, AutomationCurve, Breakpoint, CurveKind, MaskingStatus, MidiClipSpec, NoteInput,
    Param, ProjectDocument, RenderMode, RenderReport, TempoMap, TimeSig, TrackClipSpec,
    compile_inline_midi_clip_note_timings, eval_param_at_beat, json_schema, parse_bar_range,
    parse_project, resolve_macro_ownership, tempo_map_from_project_v2,
};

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

pub fn read_effective(file: &Path, keys: &[String], beat: Option<f64>) -> Result<Value> {
    if let Some(b) = beat
        && (!b.is_finite() || b < 0.0)
    {
        bail!("--beat must be a finite non-negative beat number, got {b}");
    }
    let text = fs::read_to_string(file)?;
    let rev = revision(&text);
    let root: Value = serde_json::from_str(&text)?;
    let doc = parse_project(&text)?;
    let ProjectDocument::V2(ref p) = doc else {
        return Err(failure(
            "UNSUPPORTED_FEATURE",
            json!({"format": doc.format_version()}),
            "--effective requires a Format 2 project (convert with `desk migrate`)",
        ));
    };
    let map = resolve_macro_ownership(p)?;
    let tempo = tempo_map_from_project_v2(p)?;
    let mut values = Map::new();
    for key in keys {
        match map.resolve_effective(&root, key, Some(&tempo), beat) {
            Ok(target) => {
                let mut entry = json!({
                    "canonical_path": target.canonical_path,
                    "source": target.source,
                    "authored": target.authored.unwrap_or(Value::Null),
                    "effective": target.effective,
                });
                if let Some(mo) = target.macro_ownership {
                    entry["controlled_by"] = json!(mo.controlled_by);
                    entry["other_targets"] = json!(mo.other_targets);
                    if mo.direct_macro != mo.controlled_by {
                        entry["direct_macro"] = json!(mo.direct_macro);
                    }
                }
                if beat.is_some()
                    && let Some(v) = target.value_at_beat
                {
                    entry["value_at_beat"] = json!(v);
                }
                values.insert(key.clone(), entry);
            }
            Err(e) => {
                let msg = e.to_string();
                if msg.contains("UNKNOWN_PATH:") {
                    return Err(failure("UNKNOWN_PATH", json!({"path": key}), msg));
                }
                return Err(e.into());
            }
        }
    }
    Ok(json!({"rev": rev, "values": values}))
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

fn curve_kind_str(kind: CurveKind) -> &'static str {
    match kind {
        CurveKind::Linear => "linear",
        CurveKind::Exp => "exp",
        CurveKind::Log => "log",
        CurveKind::SCurve => "s_curve",
        CurveKind::Step => "step",
    }
}

fn format_breakpoint(index: usize, bp: &Breakpoint) -> Value {
    let mut obj = json!({
        "index": index,
        "beat": bp.beat,
        "value": bp.value,
        "curve": curve_kind_str(bp.curve),
    });
    if let Some(t) = bp.tension {
        obj["tension"] = json!(t);
    }
    obj
}

fn is_notes_array(key: &str, val: &Value) -> bool {
    if key == "notes" || key.ends_with(".notes") {
        return val.is_array();
    }
    let Some(arr) = val.as_array() else {
        return false;
    };
    let Some(first) = arr.first() else {
        return false;
    };
    if let Some(tuple) = first.as_array() {
        return tuple.len() == 4 && tuple.iter().all(Value::is_number);
    }
    if let Some(obj) = first.as_object() {
        return obj.contains_key("beat") && obj.contains_key("dur") && obj.contains_key("key");
    }
    false
}

#[inline]
fn round6(v: f64) -> f64 {
    (v * 1_000_000.0).round() / 1_000_000.0
}

struct NotesTimingContext {
    track_start: f64,
    clip_start_beat: Option<f64>,
    compiled_timings: Option<Vec<(f64, f64)>>,
    stochastic_timing: bool,
}

fn notes_timing_context(
    doc: &ProjectDocument,
    root: &Value,
    key: &str,
) -> Result<NotesTimingContext> {
    if let Some(tid) = key
        .strip_prefix("tracks.")
        .and_then(|r| r.strip_suffix(".notes"))
        .filter(|tid| !tid.contains('.'))
    {
        let start = match doc {
            ProjectDocument::V2(p) => p.tracks.get(tid).map_or(0.0, |t| t.start),
            ProjectDocument::V1(p) => p.tracks.get(tid).map_or(0.0, |t| t.start),
        };
        if !start.is_finite() || start < 0.0 {
            bail!("Track {tid:?} has invalid start offset {start}");
        }
        return Ok(NotesTimingContext {
            track_start: start,
            clip_start_beat: None,
            compiled_timings: None,
            stochastic_timing: false,
        });
    }
    if let Some(rest) = key.strip_prefix("tracks.")
        && let Some((tid, tail)) = rest.split_once(".clips.")
        && let Some((idx_str, field)) = tail.split_once('.')
        && field == "notes"
        && let Ok(clip_idx) = idx_str.parse::<usize>()
    {
        let clip_val = get(root, &format!("tracks.{tid}.clips.{clip_idx}"))?;
        let has_pattern = clip_val.get("pattern").is_some_and(|v| !v.is_null());
        if has_pattern {
            return Err(failure(
                "PATTERN_SHARED_SOURCE",
                json!({
                    "path": key,
                    "hint": format!("Query `tracks.{tid}.clips --bars` to inspect repeat occurrences and `$detach` first"),
                }),
                format!(
                    "Clip {clip_idx} references a shared pattern; query `tracks.{tid}.clips --bars` instead"
                ),
            ));
        }
        let repeat = clip_val.get("repeat").and_then(Value::as_u64).unwrap_or(1);
        if repeat != 1 {
            return Err(failure(
                "UNSUPPORTED_SCOPED_TARGET",
                json!({
                    "path": key,
                    "hint": format!("Query `tracks.{tid}.clips --bars` to inspect repeat occurrences and `$detach` first"),
                }),
                format!(
                    "Clip {clip_idx} repeats {repeat} times; query `tracks.{tid}.clips --bars` instead"
                ),
            ));
        }
        let mc: MidiClipSpec = serde_json::from_value(clip_val.clone())?;
        let compiled = compile_inline_midi_clip_note_timings(tid, &mc)?;
        let timings: Vec<(f64, f64)> = compiled
            .notes
            .iter()
            .map(|n| (n.compiled_beat, n.compiled_end_beat))
            .collect();
        return Ok(NotesTimingContext {
            track_start: 0.0,
            clip_start_beat: Some(compiled.start_beat),
            compiled_timings: Some(timings),
            stochastic_timing: compiled.has_stochastic_timing,
        });
    }
    Ok(NotesTimingContext {
        track_start: 0.0,
        clip_start_beat: None,
        compiled_timings: None,
        stochastic_timing: false,
    })
}

fn slice_clips_value(
    doc: &ProjectDocument,
    key: &str,
    bars_label: &str,
    start_beat: f64,
    end_beat: f64,
    tempo: &TempoMap,
) -> Result<Value> {
    let tid = key
        .strip_prefix("tracks.")
        .and_then(|r| r.strip_suffix(".clips"))
        .filter(|tid| !tid.contains('.'))
        .ok_or_else(|| {
            failure(
                "UNSUPPORTED_SCOPED_TARGET",
                json!({"path": key}),
                "Scoped `--bars` clip attribution targets `tracks.<id>.clips`",
            )
        })?;
    let ProjectDocument::V2(p) = doc else {
        return Err(failure(
            "UNSUPPORTED_SCOPED_TARGET",
            json!({"path": key}),
            "`clips` requires a Format 2 project",
        ));
    };
    let track = p.tracks.get(tid).ok_or_else(|| {
        failure(
            "PATH_NOT_FOUND",
            json!({"path": key, "segment": tid}),
            format!("Unknown track {tid:?}"),
        )
    })?;
    let clips = track.clips.as_ref().ok_or_else(|| {
        failure(
            "PATH_NOT_FOUND",
            json!({"path": key, "segment": "clips"}),
            format!("Track {tid:?} has no `clips` array"),
        )
    })?;

    // Precompute cross-project pattern sharing counts (affected_clips, affected_uses).
    let mut pattern_sharing: BTreeMap<&str, (usize, u64)> = BTreeMap::new();
    for tr in p.tracks.values() {
        if let Some(tr_clips) = &tr.clips {
            for tc in tr_clips {
                if let TrackClipSpec::Midi(mc) = tc
                    && let Some(pat) = mc.pattern.as_deref()
                {
                    let entry = pattern_sharing.entry(pat).or_insert((0, 0));
                    entry.0 += 1;
                    entry.1 += u64::from(mc.repeat);
                }
            }
        }
    }

    let mut occurrences = Vec::new();
    for (clip_idx, tc) in clips.iter().enumerate() {
        match tc {
            TrackClipSpec::Midi(mc) => {
                let lb = midi_clip_loop_beats(mc, &p.patterns)?;
                let (affected_clips, affected_uses) = match mc.pattern.as_deref() {
                    Some(pat) => pattern_sharing
                        .get(pat)
                        .copied()
                        .unwrap_or((1, u64::from(mc.repeat))),
                    None => (1usize, u64::from(mc.repeat)),
                };
                for r in 0..(mc.repeat as usize) {
                    let occ_s = mc.start_beat + (r as f64) * lb;
                    let occ_e = occ_s + lb;
                    if occ_s < end_beat && occ_e > start_beat {
                        let detach_hint = if mc.pattern.is_none() && mc.repeat == 1 {
                            format!(
                                "Already isolated; edit `tracks.{tid}.clips.{clip_idx}.notes` directly"
                            )
                        } else {
                            format!(
                                "desk edit <file> --ops '{{\"{key}\":{{\"$detach\":{{\"clip\":{clip_idx},\"repeat\":{r}}}}}}}'"
                            )
                        };
                        occurrences.push(json!({
                            "clip_index": clip_idx,
                            "clip_kind": "midi",
                            "pattern": mc.pattern,
                            "repeat_index": r,
                            "total_repeats": mc.repeat,
                            "loop_beats": lb,
                            "occurrence_beat_range": [occ_s, occ_e],
                            "affected_uses": affected_uses,
                            "affected_clips": affected_clips,
                            "detach_hint": detach_hint,
                        }));
                    }
                }
            }
            TrackClipSpec::Audio(ac) => {
                let occ_s = ac.start_beat;
                let occ_e = ac.length_beats.map(|lb| occ_s + lb).or_else(|| {
                    ac.length_sec.map(|ls| {
                        let s0 = tempo.beat_to_seconds(occ_s);
                        tempo.seconds_to_beat(s0 + ls)
                    })
                });
                let intersects = match occ_e {
                    Some(e) => occ_s < end_beat && e > start_beat,
                    None => occ_s < end_beat,
                };
                if intersects {
                    occurrences.push(json!({
                        "clip_index": clip_idx,
                        "clip_kind": "audio",
                        "file": ac.file,
                        "pattern": Value::Null,
                        "repeat_index": 0,
                        "total_repeats": 1,
                        "loop_beats": occ_e.map(|e| e - occ_s),
                        "occurrence_beat_range": [occ_s, occ_e],
                        "affected_uses": 1,
                        "affected_clips": 1,
                        "detach_hint": Value::Null,
                    }));
                }
            }
        }
    }

    Ok(json!({
        "kind": "clips",
        "bars": bars_label,
        "beat_range": [start_beat, end_beat],
        "total_clips": clips.len(),
        "occurrences": occurrences,
    }))
}

fn slice_notes_value(
    val: &Value,
    bars_label: &str,
    start_beat: f64,
    end_beat: f64,
    ctx: &NotesTimingContext,
    include_overlapping: bool,
) -> Result<Value> {
    let arr = val
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("Expected notes array"))?;
    let mut matched = Vec::new();
    let mut overlapping_count = 0usize;

    for (idx, item) in arr.iter().enumerate() {
        let parsed: NoteInput = serde_json::from_value(item.clone())?;
        let (local_beat, dur, mut note_obj) = match parsed {
            NoteInput::Tuple([b, d, midi, vel]) => (
                b,
                d,
                json!({
                    "index": idx,
                    "beat": b,
                    "dur": d,
                    "key": midi,
                    "vel": vel,
                }),
            ),
            NoteInput::Rich(r) => {
                let mut map = item.as_object().cloned().unwrap_or_default();
                map.insert("index".into(), json!(idx));
                (r.beat, r.dur, Value::Object(map))
            }
        };
        let (project_beat, project_end) =
            match ctx.compiled_timings.as_ref().and_then(|t| t.get(idx)) {
                Some(&(cb, ce)) => (cb, ce),
                None => {
                    let pb = local_beat + ctx.track_start;
                    (pb, pb + dur)
                }
            };
        let in_window = project_beat >= start_beat && project_beat < end_beat;
        let overlaps_start = project_beat < start_beat && project_end > start_beat;
        if overlaps_start {
            overlapping_count += 1;
        }
        if in_window || (include_overlapping && overlaps_start) {
            if ctx.track_start > 0.0
                || ctx.clip_start_beat.is_some()
                || (project_beat - local_beat).abs() > 1e-9
            {
                note_obj["project_beat"] = json!(round6(project_beat));
            }
            if overlaps_start && !in_window {
                note_obj["overlapping"] = json!(true);
            }
            matched.push(note_obj);
        }
    }

    let mut out = json!({
        "kind": "notes",
        "bars": bars_label,
        "beat_range": [start_beat, end_beat],
        "total_notes": arr.len(),
        "matched": matched.len(),
        "overlapping_count": overlapping_count,
        "include_overlapping": include_overlapping,
        "notes": matched,
    });
    if ctx.track_start > 0.0 {
        out["track_start"] = json!(ctx.track_start);
    }
    if let Some(cs) = ctx.clip_start_beat {
        out["clip_start_beat"] = json!(cs);
    }
    if ctx.stochastic_timing {
        out["stochastic_timing"] = json!(true);
    }
    Ok(out)
}

fn slice_automation_value(
    val: &Value,
    bars_label: &str,
    start_beat: f64,
    end_beat: f64,
    tempo: &TempoMap,
) -> Result<Option<Value>> {
    let param_opt: Option<(Param, Vec<(usize, Breakpoint)>)> =
        if let Ok(param) = serde_json::from_value::<Param>(val.clone()) {
            let indexed = match &param {
                Param::Scalar(_) | Param::LfoOnly(_) => Vec::new(),
                Param::LegacyPoints(pts) => pts
                    .iter()
                    .enumerate()
                    .map(|(i, &[beat, value])| {
                        (
                            i,
                            Breakpoint {
                                beat,
                                value,
                                curve: CurveKind::Linear,
                                tension: None,
                            },
                        )
                    })
                    .collect(),
                Param::Curve(c) => c.points.iter().cloned().enumerate().collect(),
            };
            Some((param, indexed))
        } else if let Ok(bps) = serde_json::from_value::<Vec<Breakpoint>>(val.clone()) {
            let indexed = bps.iter().cloned().enumerate().collect();
            let param = Param::Curve(AutomationCurve {
                points: bps,
                lfo: None,
            });
            Some((param, indexed))
        } else {
            None
        };

    let Some((param, indexed)) = param_opt else {
        return Ok(None);
    };

    let total_points = indexed.len();
    let mut prev_anchor: Option<(usize, &Breakpoint)> = None;
    let mut next_anchor: Option<(usize, &Breakpoint)> = None;
    let mut in_window: Vec<(usize, &Breakpoint)> = Vec::new();

    for (idx, bp) in &indexed {
        if bp.beat < start_beat {
            if prev_anchor.is_none_or(|(_, p)| bp.beat >= p.beat) {
                prev_anchor = Some((*idx, bp));
            }
        } else if bp.beat >= end_beat {
            if next_anchor.is_none_or(|(_, n)| bp.beat < n.beat) {
                next_anchor = Some((*idx, bp));
            }
        } else {
            in_window.push((*idx, bp));
        }
    }

    let val_start = eval_param_at_beat(&param, start_beat, Some(tempo));
    let val_end = eval_param_at_beat(&param, end_beat, Some(tempo));

    let interpolation = match &param {
        Param::Scalar(_) => "scalar".to_string(),
        Param::LfoOnly(_) => "lfo".to_string(),
        Param::LegacyPoints(_) => "linear".to_string(),
        Param::Curve(c) => {
            let mut active_kinds: BTreeSet<&'static str> = BTreeSet::new();
            if let Some((_, p)) = prev_anchor {
                active_kinds.insert(curve_kind_str(p.curve));
            }
            for (_, bp) in &in_window {
                active_kinds.insert(curve_kind_str(bp.curve));
            }
            let base = if active_kinds.is_empty() {
                "constant"
            } else if active_kinds.len() == 1 {
                *active_kinds.iter().next().unwrap()
            } else {
                "mixed"
            };
            if c.lfo.is_some() {
                format!("{base}+lfo")
            } else {
                base.to_string()
            }
        }
    };

    let points: Vec<Value> = in_window
        .iter()
        .map(|(idx, bp)| format_breakpoint(*idx, bp))
        .collect();

    Ok(Some(json!({
        "kind": "automation",
        "bars": bars_label,
        "beat_range": [start_beat, end_beat],
        "total_points": total_points,
        "prev_anchor": prev_anchor.map(|(idx, bp)| format_breakpoint(idx, bp)),
        "next_anchor": next_anchor.map(|(idx, bp)| format_breakpoint(idx, bp)),
        "boundary_values": [val_start, val_end],
        "interpolation": interpolation,
        "points": points,
    })))
}

pub fn read_bars(
    file: &Path,
    keys: &[String],
    bars_spec: &str,
    include_overlapping: bool,
) -> Result<Value> {
    let text = fs::read_to_string(file)?;
    let rev = revision(&text);
    let root: Value = serde_json::from_str(&text)?;
    let doc = parse_project(&text)?;
    let (tempo, max_bars) = project_tempo_and_bars(&doc)?;
    let br = parse_bar_range(bars_spec, max_bars)?;
    let bpb = tempo.beats_per_bar();
    let start_beat = (br.start_bar - 1) as f64 * bpb;
    let end_beat = (br.end_bar - 1) as f64 * bpb;
    let bars_label = format!("{}..{}", br.start_bar, br.end_bar);

    let mut fields = Map::new();
    for key in keys {
        if key.starts_with("tracks.") && key.ends_with(".clips") {
            fields.insert(
                key.clone(),
                slice_clips_value(&doc, key, &bars_label, start_beat, end_beat, &tempo)?,
            );
            continue;
        }
        let val = get(&root, key)?;
        if is_notes_array(key, val) {
            let ctx = notes_timing_context(&doc, &root, key)?;
            fields.insert(
                key.clone(),
                slice_notes_value(
                    val,
                    &bars_label,
                    start_beat,
                    end_beat,
                    &ctx,
                    include_overlapping,
                )?,
            );
        } else if let Some(auto_val) =
            slice_automation_value(val, &bars_label, start_beat, end_beat, &tempo)?
        {
            fields.insert(key.clone(), auto_val);
        } else {
            return Err(failure(
                "UNSUPPORTED_SCOPED_TARGET",
                json!({"path": key}),
                "Scoped --bars reads apply to explicit notes arrays, tracks.<id>.clips, or automatable parameters/curves",
            ));
        }
    }

    Ok(json!({"rev": rev, "values": fields}))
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

fn rerender_hint(report: &RenderReport, verbose_bars: bool) -> String {
    let mut cmd = String::from("desk render <project.json>");
    if let Some(cov) = &report.coverage {
        if let Some((s, e)) = cov.bar_range {
            cmd.push_str(&format!(" --bars {s}..{e}"));
        }
        if let Some(solo) = &cov.solo
            && !solo.is_empty()
        {
            cmd.push_str(&format!(" --solo {}", solo.join(",")));
        }
    } else if report.render_range.start_bar != 1
        || report.render_range.end_bar != report.bars.saturating_add(1)
    {
        cmd.push_str(&format!(
            " --bars {}..{}",
            report.render_range.start_bar, report.render_range.end_bar
        ));
    }
    cmd.push_str(" --mix-only");
    if verbose_bars {
        cmd.push_str(" --verbose-report");
    }
    cmd.push_str(" -o <dir>");
    cmd
}

fn render_mode_str(report: &RenderReport) -> &'static str {
    match report.coverage.as_ref().map(|c| c.render_mode) {
        Some(RenderMode::Full) => "full",
        Some(RenderMode::MixOnly) => "mix_only",
        Some(RenderMode::Preview) => "preview",
        None if report.preview => "preview",
        None => "full",
    }
}

fn channel_analysis<'a>(
    report: &'a RenderReport,
    name: &str,
    needs_verbose_bars: bool,
) -> Result<&'a AudioAnalysis> {
    if name == "master" {
        return Ok(&report.mix);
    }
    if let Some(a) = report.tracks.get(name).or_else(|| report.buses.get(name)) {
        return Ok(a);
    }
    let preview_reason = if needs_verbose_bars {
        "Per-channel per-bar analysis was skipped in --preview mode (and requires --verbose-report)"
    } else {
        "Per-channel audio analysis was skipped in --preview mode"
    };
    if let Some(cov) = &report.coverage {
        let inv = &cov.channel_inventory;
        if inv.skipped_tracks.iter().any(|t| t == name)
            || inv.skipped_buses.iter().any(|b| b == name)
        {
            let hint = rerender_hint(report, needs_verbose_bars);
            return Err(failure(
                "MEASUREMENT_UNAVAILABLE",
                json!({
                    "track": name,
                    "render_mode": render_mode_str(report),
                    "reason": preview_reason,
                    "hint": hint,
                }),
                format!("Channel {name:?} exists, but {preview_reason}"),
            ));
        }
        if inv.muted_tracks.iter().any(|t| t == name) || inv.muted_buses.iter().any(|b| b == name) {
            let reason = if cov.solo.is_some() {
                format!("Channel {name:?} was muted or excluded by --solo in this render")
            } else {
                format!("Channel {name:?} was muted in this render")
            };
            let hint = if needs_verbose_bars {
                "Unmute the channel (or remove --solo) and re-render without --preview using --verbose-report"
            } else {
                "Unmute the channel (or remove --solo) and re-render without --preview"
            };
            return Err(failure(
                "MEASUREMENT_UNAVAILABLE",
                json!({
                    "track": name,
                    "render_mode": render_mode_str(report),
                    "reason": reason,
                    "hint": hint,
                }),
                format!("Channel {name:?} has no audio analysis in this render"),
            ));
        }
    } else if report.preview && report.fx_telemetry.contains_key(name) {
        let hint = rerender_hint(report, needs_verbose_bars);
        return Err(failure(
            "MEASUREMENT_UNAVAILABLE",
            json!({
                "track": name,
                "render_mode": "preview",
                "reason": preview_reason,
                "hint": hint,
            }),
            format!("Channel {name:?} exists, but {preview_reason}"),
        ));
    }
    Err(failure(
        "TRACK_NOT_FOUND",
        json!({"track": name}),
        "Unknown track or bus",
    ))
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
            let status_kind = report
                .coverage
                .as_ref()
                .map(|c| c.masking_status)
                .unwrap_or(if report.preview {
                    MaskingStatus::SkippedInPreview
                } else {
                    MaskingStatus::Measured
                });
            return match status_kind {
                MaskingStatus::SkippedInPreview => Ok(json!({
                    "preview": report.preview,
                    "status": "skipped_in_preview",
                    "masking_clashes": report.masking_clashes,
                    "reason": "Masking analysis is skipped in --preview mode",
                    "hint": rerender_hint(&report, false),
                })),
                MaskingStatus::SkippedMixOnly => Ok(json!({
                    "preview": report.preview,
                    "status": "skipped_mix_only",
                    "masking_clashes": report.masking_clashes,
                    "reason": "Masking analysis was skipped in --mix-only mode",
                    "hint": rerender_hint(&report, false),
                })),
                MaskingStatus::Measured => {
                    let status = if report.masking_clashes.is_empty() {
                        "measured_empty"
                    } else {
                        "measured"
                    };
                    Ok(json!({
                        "preview": report.preview,
                        "status": status,
                        "masking_clashes": report.masking_clashes,
                    }))
                }
            };
        }
        ReportView::Peaks => {
            if let Some(name) = owner {
                let a = channel_analysis(&report, name, false)?;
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
            let peak_attr_measured = report
                .coverage
                .as_ref()
                .map_or(!report.preview, |c| c.peak_attribution);
            let mut out = json!({
                "preview": report.preview,
                "status": if peak_attr_measured { "measured" } else { "skipped_in_preview" },
                "safety_gain_db": report.safety_gain_db,
                "true_peak_dbtp": report.mix.true_peak_dbtp,
                "peak_location": report.mix.peak_location,
                "channels": channels,
            });
            if !peak_attr_measured {
                out["reason"] = json!(
                    "Per-channel peaks and stem peak attribution are skipped in --preview mode (master peak shown)"
                );
                out["hint"] = json!(rerender_hint(&report, false));
            }
            return Ok(out);
        }
        ReportView::Bars => {
            let name = owner.unwrap_or("master");
            if name == "master" {
                let mix_bars_measured = report
                    .coverage
                    .as_ref()
                    .map_or(!report.preview, |c| c.mix_per_bar);
                if !mix_bars_measured {
                    return Ok(json!({
                        "channel": "master",
                        "preview": report.preview,
                        "status": "skipped_in_preview",
                        "per_bar": [],
                        "reason": "Per-bar metrics are skipped in --preview mode",
                        "hint": rerender_hint(&report, false),
                    }));
                }
                let status = if report.mix.per_bar.is_empty() {
                    "measured_empty"
                } else {
                    "measured"
                };
                return Ok(json!({
                    "channel": "master",
                    "preview": report.preview,
                    "status": status,
                    "per_bar": report.mix.per_bar,
                }));
            }
            let a = channel_analysis(&report, name, true)?;
            let ch_bars_measured = report
                .coverage
                .as_ref()
                .map_or(!a.per_bar.is_empty(), |c| c.channel_per_bar);
            if !ch_bars_measured && a.per_bar.is_empty() {
                return Ok(json!({
                    "channel": name,
                    "preview": report.preview,
                    "status": "skipped_non_verbose",
                    "per_bar": [],
                    "reason": "Per-channel per-bar metrics require --verbose-report",
                    "hint": rerender_hint(&report, true),
                }));
            }
            let status = if a.per_bar.is_empty() {
                "measured_empty"
            } else {
                "measured"
            };
            return Ok(json!({
                "channel": name,
                "preview": report.preview,
                "status": status,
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
            let skipped = report.preview
                || report.coverage.as_ref().is_some_and(|c| {
                    !c.channel_inventory.skipped_tracks.is_empty()
                        || !c.channel_inventory.skipped_buses.is_empty()
                });
            let mut out = json!({
                "preview": report.preview,
                "status": if skipped { "skipped_in_preview" } else { "measured" },
                "master": compact_channel_vitals(&report.mix),
                "tracks": tracks,
                "buses": buses,
            });
            if skipped {
                if let Some(cov) = &report.coverage {
                    out["skipped_tracks"] = json!(cov.channel_inventory.skipped_tracks);
                    out["skipped_buses"] = json!(cov.channel_inventory.skipped_buses);
                }
                out["reason"] = json!(
                    "Per-track/bus analysis is skipped in --preview mode (master summary shown)"
                );
                out["hint"] = json!(rerender_hint(&report, false));
            }
            return Ok(out);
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
    let analysis = channel_analysis(&report, name, false)?;
    Ok(json!({"analysis":analysis,"fx_telemetry":report.fx_telemetry.get(name)}))
}
