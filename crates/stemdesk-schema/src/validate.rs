use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Component, Path, PathBuf};

use rand::RngExt;
use rand::SeedableRng;
use rand_chacha::ChaCha8Rng;
use schemars::{JsonSchema, Schema};
use serde::{Deserialize, Serialize};

use crate::audio::{ALLOWED_SAMPLE_RATES, DEFAULT_SAMPLE_RATE};
use crate::error::SchemaError;
use crate::ir::{
    AudioEdge, AudioEdgeKind, CanonicalAudioClip, CanonicalBus, CanonicalClapInstrument,
    CanonicalDrumRack, CanonicalDrumRackPad, CanonicalFx, CanonicalFxBranch, CanonicalFxKind,
    CanonicalMacro, CanonicalMaster, CanonicalMidSideChannel, CanonicalNoteBend,
    CanonicalNoteEvent, CanonicalPreset, CanonicalProject, CanonicalSampler, CanonicalSamplerZone,
    CanonicalSection, CanonicalSend, CanonicalSidechain, CanonicalSource, CanonicalStack,
    CanonicalTrack, DagTopology, NodeId, SidechainEdge, TapKind,
};
use crate::param::{
    AutomationCurve, Breakpoint, CurveKind, LfoOnlySpec, LfoRate, LfoShape, Param, SignalOrParam,
    interpolate_segment, validate_finite_range,
};
use crate::spec::{
    AudioClipSpec, BusSpec, ClapFxSpec, ClapInstrumentSpec, DrumRackSpec, FxBranchSpec,
    FxChainSpec, FxSpec, FxV1, MacroBindingSpec, MacroCurve, MacroSpec, MasterSpec, MidiClipSpec,
    ModularNodeSpec, ModularSpec, NoteBendDetailedSpec, NoteBendInput, NoteBendPoint,
    NoteBendTimeUnit, NoteInput, NoteKey, ParamTargets, PatternSpec, PolyphonyMode, PresetRef,
    ProjectDocument, ProjectV1, ProjectV2, RichNoteSpec, RoomMode, SamplerSpec, SendSpec, SendTap,
    SidechainSpec, SidechainTap, StackSpec, StretchMode, SubgraphSpec, TrackClipSpec,
    TrackMacroEntry, TrackSpec, TrackV1,
};
use crate::tempo::{TempoMap, TimeSig};

pub const SURGE_XT_CLAP_ID: &str = "org.surge-synth-team.surge-xt";

#[derive(Debug, Clone)]
pub struct AudioFileMeta {
    pub channels: u16,
    pub frames: u64,
    pub sample_rate: u32,
    pub duration_secs: f64,
}

#[derive(Debug, Clone)]
pub struct RawMidiNote {
    pub beat: f64,
    pub duration_beats: f64,
    pub key: u8,
    pub velocity: f64,
    pub channel: u8,
}

/// Dependency-free hook for validating external audio, MIDI, and Surge FXP assets
/// without pulling I/O or CLAP crates into `stemdesk-schema`.
pub trait AssetValidator {
    fn probe_audio(&self, path: &Path) -> Result<AudioFileMeta, String>;
    fn load_midi_notes(
        &self,
        path: &Path,
        track_index: Option<usize>,
    ) -> Result<Vec<RawMidiNote>, String>;
    fn validate_surge_fxp(
        &self,
        path: &Path,
        macros: &BTreeMap<String, f64>,
        allow_bipolar: bool,
    ) -> Result<(), String>;
}

/// Emits the Draft 2020-12 JSON Schema for `ProjectDocument` directly from Rust types.
pub fn json_schema() -> Schema {
    schemars::schema_for!(ProjectDocument)
}

/// Parses a StemDesk project JSON string into a `ProjectDocument` (`format: 1` or `2`).
pub fn parse_project(json_str: &str) -> Result<ProjectDocument, SchemaError> {
    Ok(serde_json::from_str(json_str)?)
}

/// Loads a project JSON file from disk and compiles it into `CanonicalProject`.
pub fn load_and_compile(
    project_path: &Path,
    validator: Option<&dyn AssetValidator>,
) -> Result<(ProjectDocument, CanonicalProject), SchemaError> {
    let text = std::fs::read_to_string(project_path)?;
    let doc = parse_project(&text)?;
    let base_dir = project_path.parent().unwrap_or_else(|| Path::new("."));
    let ir = compile_project(&doc, base_dir, validator)?;
    Ok((doc, ir))
}

/// Validates and lowers a `ProjectDocument` into an immutable `CanonicalProject`.
pub fn compile_project(
    doc: &ProjectDocument,
    base_dir: &Path,
    validator: Option<&dyn AssetValidator>,
) -> Result<CanonicalProject, SchemaError> {
    match doc {
        ProjectDocument::V1(p) => compile_v1(p, base_dir, validator),
        ProjectDocument::V2(p) => compile_v2(p, base_dir, validator),
    }
}

/// Parses either a MIDI integer (`0..=127`) or pitch name string (e.g. `"C4"` -> 60, `"F#2"` -> 42, `"Bb3"` -> 58).
pub fn parse_note_key(key: &NoteKey) -> Result<u8, SchemaError> {
    match key {
        NoteKey::Midi(k) => {
            if *k > 127 {
                return Err(SchemaError::validation(format!(
                    "MIDI key out of range 0..=127: {k}"
                )));
            }
            Ok(*k)
        }
        NoteKey::Name(s) => parse_note_name(s),
    }
}

pub fn parse_note_name(s: &str) -> Result<u8, SchemaError> {
    let trimmed = s.trim();
    if let Ok(num) = trimmed.parse::<u8>()
        && num <= 127
    {
        return Ok(num);
    }
    let bytes = trimmed.as_bytes();
    if bytes.len() < 2 {
        return Err(SchemaError::validation(format!("Invalid note name: {s:?}")));
    }
    let base: i16 = match (bytes[0] as char).to_ascii_uppercase() {
        'C' => 0,
        'D' => 2,
        'E' => 4,
        'F' => 5,
        'G' => 7,
        'A' => 9,
        'B' => 11,
        _ => return Err(SchemaError::validation(format!("Invalid note name: {s:?}"))),
    };
    let mut idx = 1usize;
    let accidental: i16 = if idx < bytes.len() {
        match bytes[idx] as char {
            '#' | 's' | 'S' => {
                idx += 1;
                1
            }
            'b' => {
                idx += 1;
                -1
            }
            _ => 0,
        }
    } else {
        0
    };
    let octave_str = &trimmed[idx..];
    let octave: i16 = octave_str
        .parse()
        .map_err(|_| SchemaError::validation(format!("Invalid note octave in {s:?}")))?;
    let midi = (octave + 1) * 12 + base + accidental;
    if !(0..=127).contains(&midi) {
        return Err(SchemaError::validation(format!(
            "Note {s:?} maps to MIDI key {midi}, outside 0..=127"
        )));
    }
    Ok(midi as u8)
}

/// Returns `true` when `plugin` looks like a filesystem path rather than a CLAP reverse-DNS plugin ID.
pub fn is_filesystem_plugin_path(plugin: &str) -> bool {
    plugin.contains('/')
        || plugin.contains('\\')
        || plugin.to_ascii_lowercase().ends_with(".clap")
        || plugin.starts_with('.')
        || Path::new(plugin).is_absolute()
}

/// Computes a POSIX `/`-normalized relative path from `from_dir` to `target`.
pub fn posix_relative_path(target: &Path, from_dir: &Path) -> String {
    let t_norm = normalize_lexical(target);
    let f_norm = normalize_lexical(from_dir);
    let t_comps: Vec<Component<'_>> = t_norm.components().collect();
    let f_comps: Vec<Component<'_>> = f_norm.components().collect();

    // If roots/prefixes differ (e.g. different drives), return normalized absolute POSIX string.
    let same_root = match (t_comps.first(), f_comps.first()) {
        (Some(Component::Prefix(a)), Some(Component::Prefix(b))) => a == b,
        (Some(Component::RootDir), Some(Component::RootDir)) => true,
        (Some(Component::Normal(_)), Some(Component::Normal(_))) => true,
        (None, _) | (_, None) => true,
        _ => false,
    };
    if !same_root {
        return path_to_posix(&t_norm);
    }

    let mut common = 0usize;
    while common < t_comps.len() && common < f_comps.len() && t_comps[common] == f_comps[common] {
        common += 1;
    }

    let mut parts: Vec<String> = Vec::new();
    for _ in common..f_comps.len() {
        parts.push("..".to_string());
    }
    for comp in &t_comps[common..] {
        if let Component::Normal(os) = comp {
            parts.push(os.to_string_lossy().into_owned());
        }
    }
    if parts.is_empty() {
        ".".to_string()
    } else {
        parts.join("/")
    }
}

fn path_to_posix(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push(comp.as_os_str());
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn rewrite_rel(path_str: &mut String, old_base: &Path, new_base: &Path) {
    let p = Path::new(path_str.as_str());
    let abs = if p.is_absolute() {
        p.to_path_buf()
    } else {
        old_base.join(p)
    };
    let resolved = std::fs::canonicalize(&abs).unwrap_or(abs);
    let new_base_abs = std::fs::canonicalize(new_base).unwrap_or_else(|_| new_base.to_path_buf());
    *path_str = posix_relative_path(&resolved, &new_base_abs);
}

fn rewrite_preset_ref(preset: &mut PresetRef, old_base: &Path, new_base: &Path) {
    match preset {
        PresetRef::SurgeFxp(p) | PresetRef::ClapState(p) => rewrite_rel(p, old_base, new_base),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FxPathFieldKind {
    None,
    AssetPath,
    ClapPluginPath,
    PresetRefPath,
}

fn find_fx_spec_by_seg<'a>(fx_list: &'a [FxSpec], seg: &str) -> Option<&'a FxSpec> {
    if let Ok(idx) = seg.parse::<usize>()
        && let Some(item) = fx_list.get(idx)
    {
        return Some(item);
    }
    for (i, item) in fx_list.iter().enumerate() {
        if fx_spec_id(item) == Some(seg) {
            return Some(item);
        }
        if fx_spec_id(item).is_none() && format!("{}_{i}", fx_spec_type_name(item)) == seg {
            return Some(item);
        }
    }
    None
}

fn find_branch_spec_by_seg<'a>(
    branches: &'a [FxBranchSpec],
    seg: &str,
) -> Option<&'a FxBranchSpec> {
    if let Ok(idx) = seg.parse::<usize>()
        && let Some(item) = branches.get(idx)
    {
        return Some(item);
    }
    for (i, item) in branches.iter().enumerate() {
        if item.id.as_deref() == Some(seg) {
            return Some(item);
        }
        if item.id.is_none() && format!("branch_{i}") == seg {
            return Some(item);
        }
    }
    None
}

fn resolve_fx_target_path_kind(
    fx_list: &[FxSpec],
    segs: &[&str],
    fx_chains: &BTreeMap<String, FxChainSpec>,
    visited: &mut BTreeSet<String>,
) -> FxPathFieldKind {
    if segs.len() < 2 {
        return FxPathFieldKind::None;
    }
    let Some(slot) = find_fx_spec_by_seg(fx_list, segs[0]) else {
        return FxPathFieldKind::None;
    };
    let rest = &segs[1..];
    match (slot, rest) {
        (FxSpec::Room { .. }, ["ir_file"]) => FxPathFieldKind::AssetPath,
        (FxSpec::Clap(_), ["plugin"]) => FxPathFieldKind::ClapPluginPath,
        (FxSpec::Clap(_), ["preset"]) => FxPathFieldKind::PresetRefPath,
        (FxSpec::Clap(_), ["preset", "surge_fxp" | "clap_state"]) => FxPathFieldKind::AssetPath,
        (FxSpec::Parallel { branches, .. }, ["branches", branch_seg, "fx", sub @ ..])
            if !sub.is_empty() =>
        {
            let Some(branch) = find_branch_spec_by_seg(branches, branch_seg) else {
                return FxPathFieldKind::None;
            };
            resolve_fx_target_path_kind(&branch.fx, sub, fx_chains, visited)
        }
        (FxSpec::MultibandSplit { low, mid, high, .. }, [band_seg, "fx", sub @ ..])
            if !sub.is_empty() =>
        {
            let band = match *band_seg {
                "low" => low,
                "mid" => mid,
                "high" => high,
                _ => return FxPathFieldKind::None,
            };
            resolve_fx_target_path_kind(&band.fx, sub, fx_chains, visited)
        }
        (FxSpec::MidSide { mid, side, .. }, [ch_seg, "fx", sub @ ..]) if !sub.is_empty() => {
            let ch = match *ch_seg {
                "mid" => mid,
                "side" => side,
                _ => return FxPathFieldKind::None,
            };
            resolve_fx_target_path_kind(&ch.fx, sub, fx_chains, visited)
        }
        (FxSpec::FxChain { name, .. }, ["params", inner_param]) => {
            let Some(inner_chain) = fx_chains.get(name) else {
                return FxPathFieldKind::None;
            };
            let Some(inner_targets) = inner_chain.params.get(*inner_param) else {
                return FxPathFieldKind::None;
            };
            if !visited.insert(name.clone()) {
                return FxPathFieldKind::None;
            }
            let kind =
                resolve_fx_chain_targets_kind(inner_chain, inner_targets, fx_chains, visited);
            visited.remove(name);
            kind
        }
        _ => FxPathFieldKind::None,
    }
}

fn resolve_fx_chain_targets_kind(
    chain: &FxChainSpec,
    targets: &ParamTargets,
    fx_chains: &BTreeMap<String, FxChainSpec>,
    visited: &mut BTreeSet<String>,
) -> FxPathFieldKind {
    match targets {
        ParamTargets::Single(t) => {
            let segs: Vec<&str> = t.split('.').collect();
            resolve_fx_target_path_kind(&chain.fx, &segs, fx_chains, visited)
        }
        ParamTargets::Multiple(list) => {
            for t in list {
                let segs: Vec<&str> = t.split('.').collect();
                let kind = resolve_fx_target_path_kind(&chain.fx, &segs, fx_chains, visited);
                if kind != FxPathFieldKind::None {
                    return kind;
                }
            }
            FxPathFieldKind::None
        }
    }
}

fn rewrite_fx_paths(
    fx_list: &mut [FxSpec],
    fx_chains: &BTreeMap<String, FxChainSpec>,
    old_base: &Path,
    new_base: &Path,
) {
    for fx in fx_list {
        match fx {
            FxSpec::Room {
                ir_file: Some(p), ..
            } => rewrite_rel(p, old_base, new_base),
            FxSpec::Clap(c) => {
                if is_filesystem_plugin_path(&c.plugin) {
                    rewrite_rel(&mut c.plugin, old_base, new_base);
                }
                if let Some(preset) = &mut c.preset {
                    rewrite_preset_ref(preset, old_base, new_base);
                }
            }
            FxSpec::FxChain { name, params, .. } => {
                if let Some(chain) = fx_chains.get(name) {
                    for (param_name, override_val) in params.iter_mut() {
                        let Some(targets) = chain.params.get(param_name) else {
                            continue;
                        };
                        let mut visited = BTreeSet::new();
                        visited.insert(name.clone());
                        match resolve_fx_chain_targets_kind(chain, targets, fx_chains, &mut visited)
                        {
                            FxPathFieldKind::None => {}
                            FxPathFieldKind::AssetPath => {
                                if let serde_json::Value::String(s) = override_val {
                                    rewrite_rel(s, old_base, new_base);
                                }
                            }
                            FxPathFieldKind::ClapPluginPath => {
                                if let serde_json::Value::String(s) = override_val
                                    && is_filesystem_plugin_path(s)
                                {
                                    rewrite_rel(s, old_base, new_base);
                                }
                            }
                            FxPathFieldKind::PresetRefPath => {
                                if let Ok(mut preset) =
                                    serde_json::from_value::<PresetRef>(override_val.clone())
                                {
                                    rewrite_preset_ref(&mut preset, old_base, new_base);
                                    if let Ok(rewritten) = serde_json::to_value(preset) {
                                        *override_val = rewritten;
                                    }
                                }
                            }
                        }
                    }
                }
            }
            FxSpec::Parallel { branches, .. } => {
                for b in branches {
                    rewrite_fx_paths(&mut b.fx, fx_chains, old_base, new_base);
                }
            }
            FxSpec::MultibandSplit { low, mid, high, .. } => {
                rewrite_fx_paths(&mut low.fx, fx_chains, old_base, new_base);
                rewrite_fx_paths(&mut mid.fx, fx_chains, old_base, new_base);
                rewrite_fx_paths(&mut high.fx, fx_chains, old_base, new_base);
            }
            FxSpec::MidSide { mid, side, .. } => {
                rewrite_fx_paths(&mut mid.fx, fx_chains, old_base, new_base);
                rewrite_fx_paths(&mut side.fx, fx_chains, old_base, new_base);
            }
            _ => {}
        }
    }
}

/// Rewrites ALL relative asset paths across `format: 1` and `format: 2` projects to POSIX `/`
/// relative to `new_base`. Used by both `render` (`settings.json`) and `freeze` (including partial
/// `freeze --tracks` via `skip_frozen_track_sources`).
pub fn rewrite_project_paths(
    doc: &mut ProjectDocument,
    old_base: &Path,
    new_base: &Path,
    skip_frozen_track_sources: &BTreeSet<String>,
) {
    match doc {
        ProjectDocument::V1(p) => {
            for (name, t) in &mut p.tracks {
                if skip_frozen_track_sources.contains(name) {
                    continue;
                }
                if let Some(f) = &mut t.file {
                    rewrite_rel(f, old_base, new_base);
                }
                if let Some(m) = &mut t.midi {
                    rewrite_rel(m, old_base, new_base);
                }
                if let Some(pa) = &mut t.patch {
                    rewrite_rel(pa, old_base, new_base);
                }
            }
        }
        ProjectDocument::V2(p) => {
            let fx_chains_snapshot = p.fx_chains.clone();
            for (name, t) in &mut p.tracks {
                if !skip_frozen_track_sources.contains(name) {
                    if let Some(f) = &mut t.file {
                        rewrite_rel(f, old_base, new_base);
                    }
                    if let Some(clips) = &mut t.clips {
                        for clip in clips {
                            if let TrackClipSpec::Audio(ac) = clip {
                                rewrite_rel(&mut ac.file, old_base, new_base);
                            }
                        }
                    }
                    if let Some(sampler) = &mut t.sampler {
                        for z in &mut sampler.zones {
                            rewrite_rel(&mut z.file, old_base, new_base);
                        }
                    }
                    if let Some(m) = &mut t.midi {
                        rewrite_rel(m, old_base, new_base);
                    }
                    if let Some(pa) = &mut t.patch {
                        rewrite_rel(pa, old_base, new_base);
                    }
                    if let Some(clap) = &mut t.clap {
                        if is_filesystem_plugin_path(&clap.plugin) {
                            rewrite_rel(&mut clap.plugin, old_base, new_base);
                        }
                        if let Some(preset) = &mut clap.preset {
                            rewrite_preset_ref(preset, old_base, new_base);
                        }
                    }
                }
                rewrite_fx_paths(&mut t.fx, &fx_chains_snapshot, old_base, new_base);
            }
            for c in p.fx_chains.values_mut() {
                rewrite_fx_paths(&mut c.fx, &fx_chains_snapshot, old_base, new_base);
            }
            for b in p.buses.values_mut() {
                rewrite_fx_paths(&mut b.fx, &fx_chains_snapshot, old_base, new_base);
            }
            rewrite_fx_paths(&mut p.master.fx, &fx_chains_snapshot, old_base, new_base);
        }
    }
}

// ---------------------------------------------------------------------------
// ID & Asset helpers
// ---------------------------------------------------------------------------

fn validate_entity_id(id: &str, kind: &str) -> Result<(), SchemaError> {
    let bytes = id.as_bytes();
    if bytes.is_empty() || bytes.len() > 56 {
        return Err(SchemaError::validation(format!("Invalid {kind} id: {id}")));
    }
    if !bytes[0].is_ascii_alphanumeric() {
        return Err(SchemaError::validation(format!("Invalid {kind} id: {id}")));
    }
    if !bytes
        .iter()
        .all(|&b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(SchemaError::validation(format!("Invalid {kind} id: {id}")));
    }
    Ok(())
}

/// FX IDs must start with an ASCII letter so numeric indices (`tracks.Bass.fx.0`)
/// and named IDs (`tracks.Bass.fx.sub_hp`) never collide (#9).
fn validate_fx_id(id: &str) -> Result<(), SchemaError> {
    let bytes = id.as_bytes();
    if bytes.is_empty() || bytes.len() > 128 || !bytes[0].is_ascii_alphabetic() {
        return Err(SchemaError::validation(format!(
            "Invalid FX id {id:?}: must start with an ASCII letter (purely numeric FX IDs are forbidden)"
        )));
    }
    if !bytes
        .iter()
        .all(|&b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(SchemaError::validation(format!(
            "Invalid FX id {id:?}: allowed characters are A-Z, a-z, 0-9, _, -"
        )));
    }
    Ok(())
}

fn resolve_asset(base_dir: &Path, rel_or_abs: &str) -> Result<PathBuf, SchemaError> {
    let candidate = {
        let p = Path::new(rel_or_abs);
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            base_dir.join(p)
        }
    };
    if !candidate.is_file() {
        return Err(SchemaError::MissingAsset {
            path: candidate.display().to_string(),
        });
    }
    Ok(std::fs::canonicalize(&candidate).unwrap_or(candidate))
}

fn check_audio_asset(
    path: &Path,
    max_duration_secs: f64,
    validator: Option<&dyn AssetValidator>,
) -> Result<(), SchemaError> {
    if let Some(v) = validator {
        let meta = v
            .probe_audio(path)
            .map_err(|message| SchemaError::AssetError {
                path: path.display().to_string(),
                message,
            })?;
        if !(1..=2).contains(&meta.channels)
            || meta.frames == 0
            || meta.duration_secs > max_duration_secs
        {
            return Err(SchemaError::AssetError {
                path: path.display().to_string(),
                message: format!(
                    "Invalid audio format or length (channels={}, frames={}, duration={:.2}s)",
                    meta.channels, meta.frames, meta.duration_secs
                ),
            });
        }
    }
    Ok(())
}

fn validate_unique_node_ids<'a>(
    tracks: impl Iterator<Item = &'a str>,
    buses: impl Iterator<Item = &'a str>,
) -> Result<(BTreeSet<String>, BTreeSet<String>), SchemaError> {
    let mut track_set = BTreeSet::new();
    let mut bus_set = BTreeSet::new();
    let mut lower_seen = BTreeSet::new();
    lower_seen.insert("master".to_string());
    lower_seen.insert("none".to_string());

    for t in tracks {
        validate_entity_id(t, "track")?;
        if t.eq_ignore_ascii_case("master") || t.eq_ignore_ascii_case("none") {
            return Err(SchemaError::validation(format!(
                "Track id cannot be reserved name '{t}'"
            )));
        }
        let low = t.to_ascii_lowercase();
        if !lower_seen.insert(low) {
            return Err(SchemaError::validation(format!(
                "IDs must be unique regardless of case (duplicate: {t})"
            )));
        }
        track_set.insert(t.to_string());
    }
    for b in buses {
        validate_entity_id(b, "bus")?;
        if b.eq_ignore_ascii_case("master") || b.eq_ignore_ascii_case("none") {
            return Err(SchemaError::validation(format!(
                "Bus id cannot be reserved name '{b}'"
            )));
        }
        let low = b.to_ascii_lowercase();
        if !lower_seen.insert(low) {
            return Err(SchemaError::validation(format!(
                "IDs must be unique regardless of case (duplicate: {b})"
            )));
        }
        bus_set.insert(b.to_string());
    }
    Ok((track_set, bus_set))
}

// ---------------------------------------------------------------------------
// Format 1 Compiler
// ---------------------------------------------------------------------------

fn compile_v1(
    p: &ProjectV1,
    base_dir: &Path,
    validator: Option<&dyn AssetValidator>,
) -> Result<CanonicalProject, SchemaError> {
    if p.format != 1 {
        return Err(SchemaError::validation("Expected format 1"));
    }
    validate_finite_range(p.bpm, 20.0, 400.0, "bpm")?;
    if !(1..=4096).contains(&p.bars) {
        return Err(SchemaError::validation(format!(
            "bars: expected 1..=4096, got {}",
            p.bars
        )));
    }
    validate_finite_range(p.tail, 0.0, 30.0, "tail")?;
    if p.tracks.is_empty() {
        return Err(SchemaError::validation("Expected named tracks"));
    }

    let sr = DEFAULT_SAMPLE_RATE;
    let tempo_map = TempoMap::constant(p.bpm, TimeSig::default())?;
    let musical_beats = (p.bars as f64) * 4.0;
    let bar_frames = tempo_map.beat_to_frame(musical_beats, sr);
    let total_secs = tempo_map.beat_to_seconds(musical_beats) + p.tail;
    let total_frames = (total_secs * (sr as f64)).round() as u64;
    if total_frames > (sr as u64) * 600 {
        return Err(SchemaError::validation("Max 10 min per render"));
    }

    let (track_ids, bus_ids) = validate_unique_node_ids(
        p.tracks.keys().map(String::as_str),
        p.buses.keys().map(String::as_str),
    )?;

    let mut tracks = BTreeMap::new();
    for (name, t) in &p.tracks {
        t.gain.validate(-120.0, 36.0, "gain")?;
        t.pan.validate(-1.0, 1.0, "pan")?;
        validate_finite_range(t.start, 0.0, musical_beats - 1e-6, "start")?;

        let output = if t.output == "master" {
            NodeId::Master
        } else if bus_ids.contains(&t.output) {
            NodeId::Bus(t.output.clone())
        } else {
            return Err(SchemaError::validation(format!(
                "{name}: No such bus {:?}",
                t.output
            )));
        };

        let mut sends = BTreeMap::new();
        for (target, val) in &t.sends {
            if !bus_ids.contains(target) {
                return Err(SchemaError::validation(format!(
                    "{name}: Unknown send bus {target:?}"
                )));
            }
            val.validate(-120.0, 12.0, "send")?;
            sends.insert(
                target.clone(),
                CanonicalSend {
                    target: NodeId::Bus(target.clone()),
                    gain: val.clone(),
                    tap: SendTap::PostFader,
                },
            );
        }

        let fx = lower_v1_fx_list(&t.fx, &NodeId::Track(name.clone()), &track_ids)?;
        let source = lower_v1_source(
            name,
            t,
            base_dir,
            &tempo_map,
            sr,
            musical_beats,
            total_frames,
            validator,
        )?;

        tracks.insert(
            name.clone(),
            CanonicalTrack {
                id: name.clone(),
                source,
                fx,
                gain: t.gain.clone(),
                pan: t.pan.clone(),
                mute: t.mute,
                output: Some(output),
                sends,
                macros: BTreeMap::new(),
            },
        );
    }

    let mut buses = BTreeMap::new();
    for (name, b) in &p.buses {
        b.gain.validate(-120.0, 36.0, "gain")?;
        b.pan.validate(-1.0, 1.0, "pan")?;
        let fx = lower_v1_fx_list(&b.fx, &NodeId::Bus(name.clone()), &track_ids)?;
        buses.insert(
            name.clone(),
            CanonicalBus {
                id: name.clone(),
                fx,
                gain: b.gain.clone(),
                pan: b.pan.clone(),
                mute: b.mute,
                output: Some(NodeId::Master),
                sends: BTreeMap::new(),
                macros: BTreeMap::new(),
            },
        );
    }

    p.master.gain.validate(-120.0, 36.0, "gain")?;
    p.master.pan.validate(-1.0, 1.0, "pan")?;
    let master_fx = lower_v1_fx_list(&p.master.fx, &NodeId::Master, &track_ids)?;
    let master = CanonicalMaster {
        fx: master_fx,
        gain: p.master.gain.clone(),
        pan: p.master.pan.clone(),
        mute: p.master.mute,
        safety_ceiling_dbtp: Some(-1.0),
    };

    let dag = build_and_validate_dag(&tracks, &buses, &master)?;

    Ok(CanonicalProject {
        source_format: 1,
        sample_rate: sr,
        tempo_map,
        total_bars: p.bars,
        tail_secs: p.tail,
        bar_frames,
        total_frames,
        sections: Vec::new(),
        tracks,
        buses,
        master,
        macros: BTreeMap::new(),
        dag,
    })
}

#[allow(clippy::too_many_arguments)]
fn lower_v1_source(
    name: &str,
    t: &TrackV1,
    base_dir: &Path,
    tempo_map: &TempoMap,
    sr: u32,
    musical_beats: f64,
    total_frames: u64,
    validator: Option<&dyn AssetValidator>,
) -> Result<CanonicalSource, SchemaError> {
    if let Some(file) = &t.file {
        if t.stack.is_some()
            || t.patch.is_some()
            || t.midi.is_some()
            || t.notes.is_some()
            || t.midi_track.is_some()
            || !t.macros.is_empty()
        {
            return Err(SchemaError::validation(format!(
                "{name}: Mixed audio and instrument fields"
            )));
        }
        let resolved = resolve_asset(base_dir, file)?;
        check_audio_asset(&resolved, 660.0, validator)?;
        return Ok(CanonicalSource::AudioClips {
            clips: vec![CanonicalAudioClip {
                file: resolved,
                start_beat: t.start,
                offset_sec: 0.0,
                length_beats: None,
                length_sec: None,
                gain_db: 0.0,
                fade_in_ms: 0.0,
                fade_out_ms: 0.0,
                pitch_semitones: 0.0,
                reverse: false,
                stretch_mode: StretchMode::None,
            }],
        });
    }

    if t.midi.is_some() == t.notes.is_some() {
        return Err(SchemaError::validation(format!(
            "{name}: Supply either notes or midi"
        )));
    }
    if t.midi_track.is_some() && t.midi.is_none() {
        return Err(SchemaError::validation(format!(
            "{name}: midi_track requires midi"
        )));
    }

    for (k, v) in &t.macros {
        validate_finite_range(*v, 0.0, 1.0, k)?;
    }

    let raw_notes = if let Some(list) = &t.notes {
        if list.is_empty() {
            return Err(SchemaError::validation(format!("{name}: No MIDI notes")));
        }
        let mut out = Vec::with_capacity(list.len());
        for &[b, d, k_f, v] in list {
            validate_finite_range(b, 0.0, 1e6, "beat")?;
            validate_finite_range(d, 1e-5, 1e6, "duration")?;
            if !k_f.is_finite() || k_f.fract() != 0.0 || !(0.0..=127.0).contains(&k_f) {
                return Err(SchemaError::validation(format!(
                    "{name}: Expected integer MIDI key 0..=127, got {k_f}"
                )));
            }
            validate_finite_range(v, 1e-5, 1.0, "velocity")?;
            out.push(CanonicalNoteEvent {
                beat: b + t.start,
                duration_beats: d,
                key: k_f as u8,
                velocity: v,
                pitch_offset_cents: 0.0,
                pan: 0.0,
                channel: 0,
                slide: false,
                bend: None,
            });
        }
        out
    } else {
        let midi_path = resolve_asset(base_dir, t.midi.as_deref().unwrap())?;
        let loaded = if let Some(v) = validator {
            v.load_midi_notes(&midi_path, t.midi_track)
                .map_err(|message| SchemaError::AssetError {
                    path: midi_path.display().to_string(),
                    message,
                })?
        } else {
            Vec::new()
        };
        if validator.is_some() && loaded.is_empty() {
            return Err(SchemaError::validation(format!("{name}: No MIDI notes")));
        }
        loaded
            .into_iter()
            .map(|n| CanonicalNoteEvent {
                beat: n.beat + t.start,
                duration_beats: n.duration_beats,
                key: n.key,
                velocity: n.velocity,
                pitch_offset_cents: 0.0,
                pan: 0.0,
                channel: n.channel,
                slide: false,
                bend: None,
            })
            .collect()
    };

    let total_secs_limit = (total_frames as f64) / (sr as f64) + 2e-5;
    for note in &raw_notes {
        if note.beat >= musical_beats
            || tempo_map.beat_to_seconds(note.beat + note.duration_beats) > total_secs_limit
        {
            return Err(SchemaError::validation(format!(
                "{name}: note outside timeline at beat {}",
                note.beat - t.start
            )));
        }
    }
    let mut notes = raw_notes;
    sort_notes(&mut notes);

    if let Some(stack) = &t.stack {
        if t.patch.is_some() || !t.macros.is_empty() {
            return Err(SchemaError::validation(format!(
                "{name}: Stack replaces patch and macros"
            )));
        }
        let cstack = validate_and_lower_stack(stack, false)?;
        Ok(CanonicalSource::Stack {
            spec: cstack,
            notes,
        })
    } else if let Some(patch_str) = &t.patch {
        let patch_path = resolve_asset(base_dir, patch_str)?;
        if let Some(v) = validator {
            v.validate_surge_fxp(&patch_path, &t.macros, false)
                .map_err(|message| SchemaError::AssetError {
                    path: patch_path.display().to_string(),
                    message,
                })?;
        }
        Ok(CanonicalSource::Clap {
            spec: CanonicalClapInstrument {
                plugin: SURGE_XT_CLAP_ID.to_string(),
                plugin_path: None,
                preset: CanonicalPreset::SurgeFxp {
                    path: patch_path,
                    macros: t.macros.clone(),
                },
                params: BTreeMap::new(),
            },
            notes,
        })
    } else {
        Err(SchemaError::validation(format!(
            "{name}: Instrument track requires stack or patch"
        )))
    }
}

fn lower_v1_fx_list(
    fx_list: &[FxV1],
    owner: &NodeId,
    track_ids: &BTreeSet<String>,
) -> Result<Vec<CanonicalFx>, SchemaError> {
    let mut out = Vec::with_capacity(fx_list.len());
    for (idx, fx) in fx_list.iter().enumerate() {
        let (fx_type, default_wet, wet_opt, sidechain, kind) = match fx {
            FxV1::Hp { hz, wet } => {
                validate_finite_range(*hz, 10.0, 22000.0, "hz")?;
                (
                    "hp",
                    1.0,
                    wet,
                    None,
                    CanonicalFxKind::Hp {
                        hz: Param::Scalar(*hz),
                        q: Param::Scalar(std::f64::consts::FRAC_1_SQRT_2),
                        slope_db: 12,
                    },
                )
            }
            FxV1::Lp { hz, wet } => {
                validate_finite_range(*hz, 10.0, 22000.0, "hz")?;
                (
                    "lp",
                    1.0,
                    wet,
                    None,
                    CanonicalFxKind::Lp {
                        hz: Param::Scalar(*hz),
                        q: Param::Scalar(std::f64::consts::FRAC_1_SQRT_2),
                        slope_db: 12,
                    },
                )
            }
            FxV1::Bell { hz, q, db, wet } => {
                validate_finite_range(*hz, 10.0, 22000.0, "hz")?;
                validate_finite_range(*q, 0.05, 30.0, "q")?;
                validate_finite_range(*db, -96.0, 36.0, "db")?;
                (
                    "bell",
                    1.0,
                    wet,
                    None,
                    CanonicalFxKind::Bell {
                        hz: Param::Scalar(*hz),
                        q: Param::Scalar(*q),
                        db: Param::Scalar(*db),
                    },
                )
            }
            FxV1::Sweep { hz, q, wet } => {
                hz.validate(40.0, 20500.0, "hz")?;
                q.validate(0.4, 5.0, "q")?;
                (
                    "sweep",
                    1.0,
                    wet,
                    None,
                    CanonicalFxKind::Sweep {
                        hz: hz.clone(),
                        q: q.clone(),
                    },
                )
            }
            FxV1::Image { hz, low, high, wet } => {
                validate_finite_range(*hz, 10.0, 22000.0, "hz")?;
                validate_finite_range(*low, 0.0, 3.0, "low")?;
                validate_finite_range(*high, 0.0, 3.0, "high")?;
                (
                    "image",
                    1.0,
                    wet,
                    None,
                    CanonicalFxKind::Image {
                        hz: *hz,
                        low: Param::Scalar(*low),
                        high: Param::Scalar(*high),
                        phase: crate::spec::ImagePhase::Linear,
                    },
                )
            }
            FxV1::Gain { db, wet } => {
                validate_finite_range(*db, -96.0, 36.0, "db")?;
                (
                    "gain",
                    1.0,
                    wet,
                    None,
                    CanonicalFxKind::Gain {
                        db: Param::Scalar(*db),
                    },
                )
            }
            FxV1::Width { amount, wet } => {
                validate_finite_range(*amount, 0.0, 3.0, "amount")?;
                (
                    "width",
                    1.0,
                    wet,
                    None,
                    CanonicalFxKind::Width {
                        amount: Param::Scalar(*amount),
                    },
                )
            }
            FxV1::Saturate { drive, trim, wet } => {
                validate_finite_range(*drive, -24.0, 36.0, "drive")?;
                validate_finite_range(*trim, -96.0, 24.0, "trim")?;
                (
                    "saturate",
                    1.0,
                    wet,
                    None,
                    CanonicalFxKind::Saturate {
                        drive: Param::Scalar(*drive),
                        trim: Param::Scalar(*trim),
                        mode: crate::spec::SaturateMode::Tanh,
                        oversample: 2,
                    },
                )
            }
            FxV1::Compress {
                threshold,
                attack,
                release,
                ratio,
                depth,
                wet,
            } => {
                validate_finite_range(*threshold, -100.0, 12.0, "threshold")?;
                validate_finite_range(*attack, 0.1, 1000.0, "attack")?;
                validate_finite_range(*release, 0.1, 5000.0, "release")?;
                validate_finite_range(*ratio, 1.0, 100.0, "ratio")?;
                validate_finite_range(*depth, 0.0, 96.0, "depth")?;
                (
                    "compress",
                    1.0,
                    wet,
                    None,
                    CanonicalFxKind::Compress {
                        threshold: Param::Scalar(*threshold),
                        attack: Param::Scalar(*attack),
                        release: Param::Scalar(*release),
                        ratio: Param::Scalar(*ratio),
                        depth: Param::Scalar(*depth),
                        makeup_db: Param::Scalar(0.0),
                        knee: 0.0,
                        detector: crate::spec::DetectorMode::Peak,
                        sc_hp_hz: None,
                        lookahead_ms: 0.0,
                    },
                )
            }
            FxV1::Duck {
                key,
                threshold,
                attack,
                release,
                ratio,
                depth,
                wet,
            } => {
                if !track_ids.contains(key) {
                    return Err(SchemaError::validation(format!(
                        "Unknown sidechain track: {key}"
                    )));
                }
                let src = NodeId::Track(key.clone());
                if &src == owner {
                    return Err(SchemaError::validation(format!(
                        "{}: self-sidechaining is forbidden; use `compress` with `sc_hp_hz` instead",
                        owner.display_name()
                    )));
                }
                validate_finite_range(*threshold, -100.0, 12.0, "threshold")?;
                validate_finite_range(*attack, 0.1, 1000.0, "attack")?;
                validate_finite_range(*release, 0.1, 5000.0, "release")?;
                validate_finite_range(*ratio, 1.0, 100.0, "ratio")?;
                validate_finite_range(*depth, 0.0, 96.0, "depth")?;
                (
                    "duck",
                    1.0,
                    wet,
                    Some(CanonicalSidechain {
                        source: src,
                        tap: SidechainTap::Dry,
                    }),
                    CanonicalFxKind::Duck {
                        threshold: Param::Scalar(*threshold),
                        attack: Param::Scalar(*attack),
                        release: Param::Scalar(*release),
                        ratio: Param::Scalar(*ratio),
                        depth: Param::Scalar(*depth),
                        makeup_db: Param::Scalar(0.0),
                        knee: 0.0,
                        detector: crate::spec::DetectorMode::Peak,
                        sc_hp_hz: None,
                        lookahead_ms: 0.0,
                    },
                )
            }
            FxV1::Delay {
                beats,
                feedback,
                pingpong,
                wet,
            } => {
                validate_finite_range(*beats, 0.01, 64.0, "beats")?;
                validate_finite_range(*feedback, 0.0, 0.98, "feedback")?;
                (
                    "delay",
                    0.18,
                    wet,
                    None,
                    CanonicalFxKind::Delay {
                        beats: Param::Scalar(*beats),
                        ms: None,
                        feedback: Param::Scalar(*feedback),
                        pingpong: *pingpong,
                        damping_hz: Param::Scalar(12000.0),
                        hp_hz: Param::Scalar(80.0),
                        mod_rate_hz: Param::Scalar(0.0),
                        mod_depth_ms: Param::Scalar(0.0),
                        max_delay_ms: 10_000.0,
                    },
                )
            }
            FxV1::Room { seconds, wet } => {
                validate_finite_range(*seconds, 0.08, 10.0, "seconds")?;
                // format: 1 room explicitly lowers to Conv mode with deterministic seed-57 IR (#9, #10)
                (
                    "room",
                    0.18,
                    wet,
                    None,
                    CanonicalFxKind::Room {
                        mode: RoomMode::Conv,
                        seconds: *seconds,
                        pre_delay_ms: 0.0,
                        ir_file: None,
                        hp_hz: 170.0,
                        lp_hz: 9000.0,
                        damping_hz: Param::Scalar(6500.0),
                        width: Param::Scalar(1.0),
                        seed: 57,
                    },
                )
            }
        };

        let wet = wet_opt.clone().unwrap_or(Param::Scalar(default_wet));
        wet.validate(0.0, 1.0, "wet")?;
        out.push(CanonicalFx {
            id: format!("{fx_type}_{idx}"),
            fx_type: fx_type.to_string(),
            bypass: false,
            wet,
            sidechain,
            kind,
        });
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Format 2 Compiler
// ---------------------------------------------------------------------------

fn compile_v2(
    p: &ProjectV2,
    base_dir: &Path,
    validator: Option<&dyn AssetValidator>,
) -> Result<CanonicalProject, SchemaError> {
    if p.format != 2 {
        return Err(SchemaError::validation("Expected format 2"));
    }
    if !ALLOWED_SAMPLE_RATES.contains(&p.sample_rate) {
        return Err(SchemaError::validation(format!(
            "Unsupported sample_rate {}; allowed: {:?}",
            p.sample_rate, ALLOWED_SAMPLE_RATES
        )));
    }
    let time_sig = TimeSig {
        num: p.time_sig[0],
        den: p.time_sig[1],
    };
    let tempo_map = TempoMap::from_points(p.bpm, &p.tempo_map, time_sig)?;
    validate_finite_range(p.tail, 0.0, 60.0, "tail")?;
    validate_finite_range(p.max_duration_secs, 1.0, 3600.0, "max_duration_secs")?;

    // Validate sections & bars consistency (#9)
    let (total_bars, sections) = resolve_sections_and_bars(p.bars, p.sections.as_deref())?;
    if !(1..=4096).contains(&total_bars) {
        return Err(SchemaError::validation(format!(
            "total bars must be 1..=4096, got {total_bars}"
        )));
    }

    let musical_beats = (total_bars as f64) * tempo_map.beats_per_bar();
    let bar_frames = tempo_map.beat_to_frame(musical_beats, p.sample_rate);
    let total_secs = tempo_map.beat_to_seconds(musical_beats) + p.tail;
    if total_secs > p.max_duration_secs {
        return Err(SchemaError::validation(format!(
            "Render duration {total_secs:.2}s exceeds max_duration_secs ({:.2}s)",
            p.max_duration_secs
        )));
    }
    let total_frames = (total_secs * (p.sample_rate as f64)).round() as u64;

    if p.tracks.is_empty() {
        return Err(SchemaError::validation("Expected named tracks"));
    }
    for pat_id in p.patterns.keys() {
        validate_entity_id(pat_id, "pattern")?;
    }
    validate_subgraphs(&p.subgraphs)?;
    validate_fx_chains(&p.fx_chains)?;
    let (track_ids, bus_ids) = validate_unique_node_ids(
        p.tracks.keys().map(String::as_str),
        p.buses.keys().map(String::as_str),
    )?;

    let (mut work_tracks, mut work_buses, mut work_master) = expand_v2_working_specs(p)?;

    let ((project_macros, track_macros, bus_macros), _ownership) =
        resolve_v2_macros_with_ownership(
            &p.macros,
            &mut work_tracks,
            &mut work_buses,
            &mut work_master,
            &p.fx_chains,
            p,
            false,
        )?;

    let mut tracks = BTreeMap::new();
    for (name, t) in &work_tracks {
        t.gain.validate(-120.0, 36.0, "gain")?;
        t.pan.validate(-1.0, 1.0, "pan")?;
        let output = resolve_output_node(name, &t.output, &bus_ids, None)?;
        let sends = lower_v2_sends(name, &t.sends, &bus_ids, None)?;
        let fx = lower_v2_fx_list(
            &t.fx,
            &NodeId::Track(name.clone()),
            &track_ids,
            &bus_ids,
            base_dir,
            validator,
        )?;
        let source = lower_v2_source(
            name,
            t,
            &p.patterns,
            &p.subgraphs,
            base_dir,
            &tempo_map,
            p.sample_rate,
            musical_beats,
            total_frames,
            p.max_duration_secs,
            validator,
        )?;
        tracks.insert(
            name.clone(),
            CanonicalTrack {
                id: name.clone(),
                source,
                fx,
                gain: t.gain.clone(),
                pan: t.pan.clone(),
                mute: t.mute,
                output,
                sends,
                macros: track_macros.get(name).cloned().unwrap_or_default(),
            },
        );
    }

    let mut buses = BTreeMap::new();
    for (name, b) in &work_buses {
        b.gain.validate(-120.0, 36.0, "gain")?;
        b.pan.validate(-1.0, 1.0, "pan")?;
        let output = resolve_output_node(name, &b.output, &bus_ids, Some(name))?;
        let sends = lower_v2_sends(name, &b.sends, &bus_ids, Some(name))?;
        let fx = lower_v2_fx_list(
            &b.fx,
            &NodeId::Bus(name.clone()),
            &track_ids,
            &bus_ids,
            base_dir,
            validator,
        )?;
        buses.insert(
            name.clone(),
            CanonicalBus {
                id: name.clone(),
                fx,
                gain: b.gain.clone(),
                pan: b.pan.clone(),
                mute: b.mute,
                output,
                sends,
                macros: bus_macros.get(name).cloned().unwrap_or_default(),
            },
        );
    }

    work_master.gain.validate(-120.0, 36.0, "gain")?;
    work_master.pan.validate(-1.0, 1.0, "pan")?;
    if let Some(ceil) = work_master.safety_ceiling_dbtp {
        validate_finite_range(ceil, -24.0, 0.0, "master.safety_ceiling_dbtp")?;
    }
    let master_fx = lower_v2_fx_list(
        &work_master.fx,
        &NodeId::Master,
        &track_ids,
        &bus_ids,
        base_dir,
        validator,
    )?;
    let master = CanonicalMaster {
        fx: master_fx,
        gain: work_master.gain.clone(),
        pan: work_master.pan.clone(),
        mute: work_master.mute,
        safety_ceiling_dbtp: work_master.safety_ceiling_dbtp,
    };

    let dag = build_and_validate_dag(&tracks, &buses, &master)?;

    Ok(CanonicalProject {
        source_format: 2,
        sample_rate: p.sample_rate,
        tempo_map,
        total_bars,
        tail_secs: p.tail,
        bar_frames,
        total_frames,
        sections,
        tracks,
        buses,
        master,
        macros: project_macros,
        dag,
    })
}

fn resolve_sections_and_bars(
    bars: Option<u32>,
    sections: Option<&[crate::spec::SectionSpec]>,
) -> Result<(u32, Vec<CanonicalSection>), SchemaError> {
    match (bars, sections) {
        (None, None) => Err(SchemaError::validation(
            "Project must specify at least one of `bars` or `sections`",
        )),
        (Some(b), None) => Ok((b, Vec::new())),
        (opt_bars, Some(sec_list)) => {
            if sec_list.is_empty() {
                return Err(SchemaError::validation(
                    "`sections` must not be empty when provided",
                ));
            }
            let mut seen = BTreeSet::new();
            let mut cursor = 1u32;
            let mut out = Vec::with_capacity(sec_list.len());
            let mut sum = 0u32;
            for s in sec_list {
                validate_entity_id(&s.name, "section")?;
                if !seen.insert(s.name.to_ascii_lowercase()) {
                    return Err(SchemaError::validation(format!(
                        "Duplicate section name (case-insensitive): {:?}",
                        s.name
                    )));
                }
                if s.bars == 0 {
                    return Err(SchemaError::validation(format!(
                        "Section {:?} must have bars >= 1",
                        s.name
                    )));
                }
                sum = sum
                    .checked_add(s.bars)
                    .ok_or_else(|| SchemaError::validation("Section bars overflow"))?;
                let start_bar = cursor;
                let end_bar = cursor + s.bars;
                cursor = end_bar;
                out.push(CanonicalSection {
                    name: s.name.clone(),
                    start_bar,
                    end_bar,
                    comment: s.comment.clone(),
                });
            }
            if let Some(b) = opt_bars
                && b != sum
            {
                return Err(SchemaError::validation(format!(
                    "`bars` ({b}) does not match sum of `sections` ({sum})"
                )));
            }
            Ok((sum, out))
        }
    }
}

fn resolve_output_node(
    owner: &str,
    output: &str,
    bus_ids: &BTreeSet<String>,
    self_bus: Option<&str>,
) -> Result<Option<NodeId>, SchemaError> {
    if output == "none" {
        return Ok(None);
    }
    if output == "master" {
        return Ok(Some(NodeId::Master));
    }
    if self_bus == Some(output) {
        return Err(SchemaError::validation(format!(
            "Bus {owner:?} cannot route output to itself"
        )));
    }
    if bus_ids.contains(output) {
        Ok(Some(NodeId::Bus(output.to_string())))
    } else {
        Err(SchemaError::validation(format!(
            "{owner}: No such output bus {output:?}"
        )))
    }
}

fn lower_v2_sends(
    owner: &str,
    sends: &BTreeMap<String, SendSpec>,
    bus_ids: &BTreeSet<String>,
    self_bus: Option<&str>,
) -> Result<BTreeMap<String, CanonicalSend>, SchemaError> {
    let mut out = BTreeMap::new();
    for (target, spec) in sends {
        if self_bus == Some(target.as_str()) {
            return Err(SchemaError::validation(format!(
                "Bus {owner:?} cannot send to itself"
            )));
        }
        if !bus_ids.contains(target) {
            return Err(SchemaError::validation(format!(
                "{owner}: Unknown send bus {target:?}"
            )));
        }
        let (gain, tap) = match spec {
            SendSpec::Shorthand(g) => (g.clone(), SendTap::PostFader),
            SendSpec::Detailed(d) => (d.gain.clone(), d.tap),
        };
        gain.validate(-120.0, 12.0, "send")?;
        out.insert(
            target.clone(),
            CanonicalSend {
                target: NodeId::Bus(target.clone()),
                gain,
                tap,
            },
        );
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn lower_v2_source(
    name: &str,
    t: &TrackSpec,
    patterns: &BTreeMap<String, PatternSpec>,
    subgraphs: &BTreeMap<String, SubgraphSpec>,
    base_dir: &Path,
    tempo_map: &TempoMap,
    sr: u32,
    musical_beats: f64,
    total_frames: u64,
    max_duration_secs: f64,
    validator: Option<&dyn AssetValidator>,
) -> Result<CanonicalSource, SchemaError> {
    let inst_count = usize::from(t.stack.is_some())
        + usize::from(t.sampler.is_some())
        + usize::from(t.modular.is_some())
        + usize::from(t.drum_rack.is_some())
        + usize::from(t.clap.is_some() || t.patch.is_some());

    if t.clap.is_some() && t.patch.is_some() {
        return Err(SchemaError::validation(format!(
            "{name}: Specify either `clap` or legacy `patch`, not both"
        )));
    }
    if inst_count > 1 {
        return Err(SchemaError::validation(format!(
            "{name}: Track can specify at most one instrument (stack, sampler, modular, drum_rack, clap/patch)"
        )));
    }

    // Audio track path
    if inst_count == 0 {
        let has_surge_scalar = t
            .macros
            .values()
            .any(|m| matches!(m, TrackMacroEntry::SurgeScalar(_)));
        if t.midi.is_some() || t.notes.is_some() || t.midi_track.is_some() || has_surge_scalar {
            return Err(SchemaError::validation(format!(
                "{name}: Audio track cannot contain MIDI/notes/Surge scalar macros without an instrument"
            )));
        }
        let mut clips = Vec::new();
        if let Some(file) = &t.file {
            if t.clips.is_some() {
                return Err(SchemaError::validation(format!(
                    "{name}: Specify either `file` or `clips`, not both"
                )));
            }
            validate_finite_range(t.start, 0.0, musical_beats - 1e-6, "start")?;
            let resolved = resolve_asset(base_dir, file)?;
            check_audio_asset(&resolved, max_duration_secs + 60.0, validator)?;
            clips.push(CanonicalAudioClip {
                file: resolved,
                start_beat: t.start,
                offset_sec: 0.0,
                length_beats: None,
                length_sec: None,
                gain_db: 0.0,
                fade_in_ms: 0.0,
                fade_out_ms: 0.0,
                pitch_semitones: 0.0,
                reverse: false,
                stretch_mode: StretchMode::None,
            });
        } else if let Some(raw_clips) = &t.clips {
            if raw_clips.is_empty() {
                return Err(SchemaError::validation(format!(
                    "{name}: Audio track `clips` must not be empty"
                )));
            }
            for c in raw_clips {
                match c {
                    TrackClipSpec::Audio(ac) => {
                        clips.push(validate_audio_clip(
                            name,
                            ac,
                            base_dir,
                            musical_beats,
                            max_duration_secs,
                            validator,
                        )?);
                    }
                    TrackClipSpec::Midi(_) => {
                        return Err(SchemaError::validation(format!(
                            "{name}: MIDI clip requires an instrument (stack, sampler, modular, clap)"
                        )));
                    }
                }
            }
        } else {
            return Err(SchemaError::validation(format!(
                "{name}: Track requires an audio source (`file`/`clips`) or an instrument"
            )));
        }
        return Ok(CanonicalSource::AudioClips { clips });
    }

    // Instrument track path
    if t.file.is_some() {
        return Err(SchemaError::validation(format!(
            "{name}: Mixed audio `file` and instrument fields"
        )));
    }

    // Build optional sampler / drum_rack lane-name -> MIDI key lookup for step grid resolution
    let (canonical_sampler, canonical_drum_rack, zone_map) = if let Some(s) = &t.sampler {
        let (cs, zm) = validate_and_lower_sampler(name, s, base_dir, max_duration_secs, validator)?;
        (Some(cs), None, Some(zm))
    } else if let Some(dr) = &t.drum_rack {
        let (cdr, zm) = validate_and_lower_drum_rack(name, dr, subgraphs)?;
        (None, Some(cdr), Some(zm))
    } else {
        (None, None, None)
    };

    let allow_empty_notes = matches!(
        t.modular.as_ref().map(|m| m.polyphony),
        Some(PolyphonyMode::Drone)
    );

    let notes = lower_v2_performance(
        name,
        t,
        patterns,
        zone_map.as_ref(),
        base_dir,
        tempo_map,
        sr,
        musical_beats,
        total_frames,
        allow_empty_notes,
        validator,
    )?;

    if let Some(stack) = &t.stack {
        let cstack = validate_and_lower_stack(stack, true)?;
        Ok(CanonicalSource::Stack {
            spec: cstack,
            notes,
        })
    } else if let Some(cs) = canonical_sampler {
        Ok(CanonicalSource::Sampler { spec: cs, notes })
    } else if let Some(cdr) = canonical_drum_rack {
        Ok(CanonicalSource::DrumRack { spec: cdr, notes })
    } else if let Some(modular) = &t.modular {
        let expanded = expand_modular_subgraphs(name, modular, subgraphs)?;
        validate_modular(name, &expanded)?;
        Ok(CanonicalSource::Modular {
            spec: expanded,
            notes,
        })
    } else if let Some(clap) = &t.clap {
        let cclap = validate_and_lower_clap_inst(name, clap, base_dir, validator)?;
        Ok(CanonicalSource::Clap { spec: cclap, notes })
    } else if let Some(patch_str) = &t.patch {
        let patch_path = resolve_asset(base_dir, patch_str)?;
        let mut surge_macros = BTreeMap::new();
        for (k, entry) in &t.macros {
            if let TrackMacroEntry::SurgeScalar(v) = entry {
                validate_finite_range(*v, -1.0, 1.0, k)?;
                surge_macros.insert(k.clone(), *v);
            }
        }
        if let Some(v) = validator {
            v.validate_surge_fxp(&patch_path, &surge_macros, true)
                .map_err(|message| SchemaError::AssetError {
                    path: patch_path.display().to_string(),
                    message,
                })?;
        }
        Ok(CanonicalSource::Clap {
            spec: CanonicalClapInstrument {
                plugin: SURGE_XT_CLAP_ID.to_string(),
                plugin_path: None,
                preset: CanonicalPreset::SurgeFxp {
                    path: patch_path,
                    macros: surge_macros,
                },
                params: BTreeMap::new(),
            },
            notes,
        })
    } else {
        unreachable!()
    }
}

fn validate_audio_clip(
    track_name: &str,
    ac: &AudioClipSpec,
    base_dir: &Path,
    musical_beats: f64,
    max_duration_secs: f64,
    validator: Option<&dyn AssetValidator>,
) -> Result<CanonicalAudioClip, SchemaError> {
    if ac.stretch_mode == StretchMode::Keylock {
        return Err(SchemaError::UnsupportedFeature(format!(
            "{track_name}: StretchMode::Keylock is scheduled for Phase 2 (Phase 1 supports `none` and `varispeed`)"
        )));
    }
    validate_finite_range(ac.start_beat, 0.0, musical_beats - 1e-6, "clip.start_beat")?;
    validate_finite_range(ac.offset_sec, 0.0, 3600.0, "clip.offset_sec")?;
    if ac.length_beats.is_some() && ac.length_sec.is_some() {
        return Err(SchemaError::validation(format!(
            "{track_name}: clip cannot specify both `length_beats` and `length_sec`"
        )));
    }
    if let Some(lb) = ac.length_beats {
        validate_finite_range(lb, 1e-4, 1e6, "clip.length_beats")?;
    }
    if let Some(ls) = ac.length_sec {
        validate_finite_range(ls, 1e-4, 3600.0, "clip.length_sec")?;
    }
    validate_finite_range(ac.gain_db, -120.0, 36.0, "clip.gain_db")?;
    validate_finite_range(ac.fade_in_ms, 0.0, 10_000.0, "clip.fade_in_ms")?;
    validate_finite_range(ac.fade_out_ms, 0.0, 10_000.0, "clip.fade_out_ms")?;
    validate_finite_range(ac.pitch_semitones, -48.0, 48.0, "clip.pitch_semitones")?;

    let resolved = resolve_asset(base_dir, &ac.file)?;
    check_audio_asset(&resolved, max_duration_secs + 60.0, validator)?;

    Ok(CanonicalAudioClip {
        file: resolved,
        start_beat: ac.start_beat,
        offset_sec: ac.offset_sec,
        length_beats: ac.length_beats,
        length_sec: ac.length_sec,
        gain_db: ac.gain_db,
        fade_in_ms: ac.fade_in_ms,
        fade_out_ms: ac.fade_out_ms,
        pitch_semitones: ac.pitch_semitones,
        reverse: ac.reverse,
        stretch_mode: ac.stretch_mode,
    })
}

#[allow(clippy::too_many_arguments)]
fn lower_v2_performance(
    track_name: &str,
    t: &TrackSpec,
    patterns: &BTreeMap<String, PatternSpec>,
    zone_map: Option<&BTreeMap<String, u8>>,
    base_dir: &Path,
    tempo_map: &TempoMap,
    sr: u32,
    musical_beats: f64,
    total_frames: u64,
    allow_empty_notes: bool,
    validator: Option<&dyn AssetValidator>,
) -> Result<Vec<CanonicalNoteEvent>, SchemaError> {
    let perf_sources = usize::from(t.notes.is_some())
        + usize::from(t.midi.is_some())
        + usize::from(t.clips.is_some());

    if perf_sources == 0 {
        if allow_empty_notes {
            return Ok(Vec::new());
        }
        return Err(SchemaError::validation(format!(
            "{track_name}: Instrument track requires `notes`, `midi`, or `clips`"
        )));
    }
    if perf_sources > 1 {
        return Err(SchemaError::validation(format!(
            "{track_name}: Specify only one of `notes`, `midi`, or `clips`"
        )));
    }
    if t.midi_track.is_some() && t.midi.is_none() {
        return Err(SchemaError::validation(format!(
            "{track_name}: `midi_track` requires `midi`"
        )));
    }

    let mut out = Vec::new();
    if let Some(raw_notes) = &t.notes {
        validate_finite_range(t.start, 0.0, musical_beats - 1e-6, "start")?;
        let mut seed_val = 0x5052_4F42_4E4F_5445u64;
        for b in track_name.as_bytes() {
            seed_val = seed_val.wrapping_mul(0x100000001b3) ^ (*b as u64);
        }
        let mut rng = ChaCha8Rng::seed_from_u64(seed_val);
        for n in raw_notes {
            let mut ev = parse_note_input(track_name, n)?;
            if let NoteInput::Rich(r) = n
                && (r.probability <= 0.0
                    || (r.probability < 1.0 && rng.random::<f64>() >= r.probability))
            {
                continue;
            }
            ev.beat += t.start;
            out.push(ev);
        }
    } else if let Some(midi_str) = &t.midi {
        validate_finite_range(t.start, 0.0, musical_beats - 1e-6, "start")?;
        let midi_path = resolve_asset(base_dir, midi_str)?;
        if let Some(v) = validator {
            let loaded = v
                .load_midi_notes(&midi_path, t.midi_track)
                .map_err(|message| SchemaError::AssetError {
                    path: midi_path.display().to_string(),
                    message,
                })?;
            for n in loaded {
                out.push(CanonicalNoteEvent {
                    beat: n.beat + t.start,
                    duration_beats: n.duration_beats,
                    key: n.key,
                    velocity: n.velocity,
                    pitch_offset_cents: 0.0,
                    pan: 0.0,
                    channel: n.channel,
                    slide: false,
                    bend: None,
                });
            }
        }
    } else if let Some(clips) = &t.clips {
        for (clip_idx, tc) in clips.iter().enumerate() {
            match tc {
                TrackClipSpec::Midi(mc) => {
                    lower_midi_clip(
                        track_name, clip_idx, mc, patterns, zone_map, tempo_map, &mut out,
                    )?;
                }
                TrackClipSpec::Audio(_) => {
                    return Err(SchemaError::validation(format!(
                        "{track_name}: Audio clip cannot be used on an instrument track"
                    )));
                }
            }
        }
    }

    if out.is_empty() && !allow_empty_notes && !(t.midi.is_some() && validator.is_none()) {
        return Err(SchemaError::validation(format!(
            "{track_name}: No MIDI notes produced"
        )));
    }

    let total_secs_limit = (total_frames as f64) / (sr as f64) + 2e-5;
    for ev in &out {
        if ev.beat < 0.0
            || ev.beat >= musical_beats
            || tempo_map.beat_to_seconds(ev.beat + ev.duration_beats) > total_secs_limit
        {
            return Err(SchemaError::validation(format!(
                "{track_name}: note outside timeline at beat {:.4} (dur {:.4})",
                ev.beat, ev.duration_beats
            )));
        }
    }
    sort_notes(&mut out);
    Ok(out)
}

fn validate_and_lower_note_bend(
    track_name: &str,
    input: &NoteBendInput,
) -> Result<CanonicalNoteBend, SchemaError> {
    let (unit, points) = match input {
        NoteBendInput::Compact(pts) => (
            NoteBendTimeUnit::Seconds,
            pts.iter()
                .map(|&[time, cents]| NoteBendPoint {
                    time,
                    cents,
                    curve: CurveKind::Linear,
                    tension: None,
                })
                .collect::<Vec<_>>(),
        ),
        NoteBendInput::Detailed(d) => (d.unit, d.points.clone()),
    };
    if points.is_empty() || points.len() > 256 {
        return Err(SchemaError::validation(format!(
            "{track_name}: note.bend must have 1..=256 points, got {}",
            points.len()
        )));
    }
    let mut prev = f64::NEG_INFINITY;
    for pt in &points {
        validate_finite_range(pt.time, 0.0, 1e6, "note.bend.time")?;
        if pt.time <= prev {
            return Err(SchemaError::validation(format!(
                "{track_name}: note.bend times must strictly increase (got {} after {prev})",
                pt.time
            )));
        }
        validate_finite_range(pt.cents, -4800.0, 4800.0, "note.bend.cents")?;
        if let Some(k) = pt.tension {
            validate_finite_range(k, 0.25, 16.0, "note.bend.tension")?;
        }
        prev = pt.time;
    }
    Ok(CanonicalNoteBend { unit, points })
}

fn parse_note_input(
    track_name: &str,
    input: &NoteInput,
) -> Result<CanonicalNoteEvent, SchemaError> {
    match input {
        NoteInput::Tuple([b, d, k_f, v]) => {
            validate_finite_range(*b, 0.0, 1e6, "note.beat")?;
            validate_finite_range(*d, 1e-5, 1e6, "note.dur")?;
            if !k_f.is_finite() || k_f.fract() != 0.0 || !(0.0..=127.0).contains(k_f) {
                return Err(SchemaError::validation(format!(
                    "{track_name}: Expected integer MIDI key 0..=127, got {k_f}"
                )));
            }
            validate_finite_range(*v, 1e-5, 1.0, "note.vel")?;
            Ok(CanonicalNoteEvent {
                beat: *b,
                duration_beats: *d,
                key: *k_f as u8,
                velocity: *v,
                pitch_offset_cents: 0.0,
                pan: 0.0,
                channel: 0,
                slide: false,
                bend: None,
            })
        }
        NoteInput::Rich(r) => {
            validate_finite_range(r.beat, 0.0, 1e6, "note.beat")?;
            validate_finite_range(r.dur, 1e-5, 1e6, "note.dur")?;
            let key = parse_note_key(&r.key)?;
            validate_finite_range(r.vel, 1e-5, 1.0, "note.vel")?;
            validate_finite_range(r.pitch_cents, -1200.0, 1200.0, "note.pitch_cents")?;
            validate_finite_range(r.pan, -1.0, 1.0, "note.pan")?;
            validate_finite_range(r.probability, 0.0, 1.0, "note.probability")?;
            if r.channel > 15 {
                return Err(SchemaError::validation(format!(
                    "{track_name}: note.channel must be 0..=15, got {}",
                    r.channel
                )));
            }
            let bend = match &r.bend {
                Some(b) => Some(validate_and_lower_note_bend(track_name, b)?),
                None => None,
            };
            Ok(CanonicalNoteEvent {
                beat: r.beat,
                duration_beats: r.dur,
                key,
                velocity: r.vel,
                pitch_offset_cents: r.pitch_cents,
                pan: r.pan,
                channel: r.channel,
                slide: r.slide,
                bend,
            })
        }
    }
}

struct ProtoNote {
    event: CanonicalNoteEvent,
    probability: f64,
}

#[inline]
fn apply_clip_swing(local_beat: f64, swing: f64, swing_grid_beats: f64) -> f64 {
    if swing > 0.0 {
        let grid_pos = local_beat / swing_grid_beats;
        let nearest = grid_pos.round();
        if (grid_pos - nearest).abs() < 1e-3 && (nearest as i64).rem_euclid(2) == 1 {
            return local_beat + swing * swing_grid_beats;
        }
    }
    local_beat
}

fn midi_clip_rng_seed(track_name: &str, clip_idx: usize, mc: &MidiClipSpec) -> u64 {
    let mut seed_val = mc.humanize.as_ref().map_or(0u64, |h| h.seed);
    for b in track_name.as_bytes() {
        seed_val = seed_val.wrapping_mul(0x100000001b3) ^ (*b as u64);
    }
    seed_val ^ (clip_idx as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15)
}

fn prepare_midi_clip_proto(
    track_name: &str,
    clip_idx: usize,
    mc: &MidiClipSpec,
    patterns: &BTreeMap<String, PatternSpec>,
    zone_map: Option<&BTreeMap<String, u8>>,
) -> Result<(Vec<ProtoNote>, f64), SchemaError> {
    if mc.pattern.is_some() == mc.notes.is_some() {
        return Err(SchemaError::validation(format!(
            "{track_name}: clip[{clip_idx}] must specify exactly one of `pattern` or `notes`"
        )));
    }
    if mc.repeat == 0 {
        return Err(SchemaError::validation(format!(
            "{track_name}: clip[{clip_idx}].repeat must be >= 1"
        )));
    }
    validate_finite_range(mc.start_beat, 0.0, 1e6, "clip.start_beat")?;
    validate_finite_range(mc.velocity_scale, 1e-4, 16.0, "clip.velocity_scale")?;
    validate_finite_range(mc.swing, 0.0, 0.5, "clip.swing")?;
    validate_finite_range(mc.swing_grid_beats, 1e-4, 16.0, "clip.swing_grid_beats")?;

    let (base_notes, default_loop_beats) = if let Some(pat_name) = &mc.pattern {
        let pat = patterns.get(pat_name).ok_or_else(|| {
            SchemaError::validation(format!(
                "{track_name}: clip[{clip_idx}] references unknown pattern {pat_name:?}"
            ))
        })?;
        let proto = expand_pattern(track_name, pat_name, pat, zone_map)?;
        (proto, pat.length_beats)
    } else {
        let list = mc.notes.as_ref().unwrap();
        let mut proto = Vec::with_capacity(list.len());
        let mut max_end = 0.0_f64;
        for n in list {
            let prob = match n {
                NoteInput::Rich(r) => r.probability,
                NoteInput::Tuple(_) => 1.0,
            };
            let ev = parse_note_input(track_name, n)?;
            max_end = max_end.max(ev.beat + ev.duration_beats);
            proto.push(ProtoNote {
                event: ev,
                probability: prob,
            });
        }
        (proto, max_end.max(1.0))
    };

    let loop_beats = mc.loop_beats.unwrap_or(default_loop_beats);
    validate_finite_range(loop_beats, 1e-4, 1e6, "clip.loop_beats")?;

    if let Some(h) = &mc.humanize {
        validate_finite_range(h.timing_ms, 0.0, 250.0, "humanize.timing_ms")?;
        validate_finite_range(h.velocity, 0.0, 1.0, "humanize.velocity")?;
    }

    Ok((base_notes, loop_beats))
}

#[allow(clippy::too_many_arguments)]
fn lower_midi_clip_reps(
    track_name: &str,
    clip_idx: usize,
    mc: &MidiClipSpec,
    base_notes: &[ProtoNote],
    loop_beats: f64,
    tempo_map: &TempoMap,
    rep_limit: u32,
    only_rep: Option<u32>,
    out: &mut Vec<CanonicalNoteEvent>,
) -> Result<(), SchemaError> {
    let mut rng = ChaCha8Rng::seed_from_u64(midi_clip_rng_seed(track_name, clip_idx, mc));

    for rep in 0..rep_limit {
        let rep_offset = mc.start_beat + (rep as f64) * loop_beats;
        for proto in base_notes {
            // Transpose: strictly fail validation if outside 0..=127 (#9)
            let transposed = (proto.event.key as i16) + (mc.transpose as i16);
            if !(0..=127).contains(&transposed) {
                return Err(SchemaError::validation(format!(
                    "{track_name}: clip[{clip_idx}] transpose {} moves key {} outside 0..=127 ({transposed})",
                    mc.transpose, proto.event.key
                )));
            }

            // Probability filter (deterministic RNG)
            if proto.probability <= 0.0
                || (proto.probability < 1.0 && rng.random::<f64>() > proto.probability)
            {
                continue;
            }

            // Swing: shift odd grid positions
            let local_beat = apply_clip_swing(proto.event.beat, mc.swing, mc.swing_grid_beats);

            let mut abs_beat = rep_offset + local_beat;
            let mut vel = (proto.event.velocity * mc.velocity_scale).clamp(1e-4, 1.0);

            // Humanize: jittered start clamped >= 0.0 so beat-0 notes never fail (#9)
            if let Some(h) = &mc.humanize {
                if h.timing_ms > 0.0 {
                    let jitter_ms = (rng.random::<f64>() * 2.0 - 1.0) * h.timing_ms;
                    let bpm_here = tempo_map.tempo_at_beat(abs_beat);
                    let jitter_beats = (jitter_ms * 0.001) * (bpm_here / 60.0);
                    abs_beat = (abs_beat + jitter_beats).max(0.0);
                }
                if h.velocity > 0.0 {
                    let jitter_v = (rng.random::<f64>() * 2.0 - 1.0) * h.velocity;
                    vel = (vel + jitter_v).clamp(1e-3, 1.0);
                }
            }

            if only_rep.is_none_or(|target| target == rep) {
                out.push(CanonicalNoteEvent {
                    beat: abs_beat,
                    duration_beats: proto.event.duration_beats,
                    key: transposed as u8,
                    velocity: vel,
                    pitch_offset_cents: proto.event.pitch_offset_cents,
                    pan: proto.event.pan,
                    channel: proto.event.channel,
                    slide: proto.event.slide,
                    bend: proto.event.bend.clone(),
                });
            }
        }
    }
    Ok(())
}

fn lower_midi_clip(
    track_name: &str,
    clip_idx: usize,
    mc: &MidiClipSpec,
    patterns: &BTreeMap<String, PatternSpec>,
    zone_map: Option<&BTreeMap<String, u8>>,
    tempo_map: &TempoMap,
    out: &mut Vec<CanonicalNoteEvent>,
) -> Result<(), SchemaError> {
    let (base_notes, loop_beats) =
        prepare_midi_clip_proto(track_name, clip_idx, mc, patterns, zone_map)?;
    lower_midi_clip_reps(
        track_name,
        clip_idx,
        mc,
        &base_notes,
        loop_beats,
        tempo_map,
        mc.repeat,
        None,
        out,
    )
}

/// Compiled project-beat timing for one source note inside an inline single-repeat `MidiClipSpec`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CompiledClipNoteTiming {
    pub source_idx: usize,
    pub local_beat: f64,
    pub swung_local_beat: f64,
    pub compiled_beat: f64,
    pub compiled_end_beat: f64,
    pub duration_beats: f64,
    pub key: u8,
    pub velocity: f64,
    pub probability: f64,
}

/// Timing analysis for an inline single-repeat `MidiClipSpec` (`pattern.is_none()`, `repeat == 1`),
/// sharing `validate.rs`'s exact `swing`, `transpose`, and `velocity_scale` compiler rules.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CompiledInlineClipTimings {
    pub start_beat: f64,
    pub has_stochastic_timing: bool,
    pub has_stochastic_velocity: bool,
    pub has_probability: bool,
    pub notes: Vec<CompiledClipNoteTiming>,
}

/// Maps each source note of an inline `MidiClipSpec` (`pattern.is_none()`, `repeat == 1`)
/// to its exact compiled project onset & end beats using `validate.rs`'s clip-lowering math.
pub fn compile_inline_midi_clip_note_timings(
    track_name: &str,
    clip: &MidiClipSpec,
) -> Result<CompiledInlineClipTimings, SchemaError> {
    if clip.pattern.is_some() || clip.notes.is_none() {
        return Err(SchemaError::validation(format!(
            "{track_name}: compile_inline_midi_clip_note_timings requires an inline `notes` clip without `pattern`"
        )));
    }
    if clip.repeat != 1 {
        return Err(SchemaError::validation(format!(
            "{track_name}: compile_inline_midi_clip_note_timings requires `repeat == 1` (got {})",
            clip.repeat
        )));
    }
    validate_finite_range(clip.start_beat, 0.0, 1e6, "clip.start_beat")?;
    validate_finite_range(clip.velocity_scale, 1e-4, 16.0, "clip.velocity_scale")?;
    validate_finite_range(clip.swing, 0.0, 0.5, "clip.swing")?;
    validate_finite_range(clip.swing_grid_beats, 1e-4, 16.0, "clip.swing_grid_beats")?;
    if let Some(h) = &clip.humanize {
        validate_finite_range(h.timing_ms, 0.0, 250.0, "humanize.timing_ms")?;
        validate_finite_range(h.velocity, 0.0, 1.0, "humanize.velocity")?;
    }

    let raw_notes = clip.notes.as_ref().unwrap();
    let mut notes = Vec::with_capacity(raw_notes.len());
    let mut has_probability = false;
    for (source_idx, n) in raw_notes.iter().enumerate() {
        let prob = match n {
            NoteInput::Rich(r) => r.probability,
            NoteInput::Tuple(_) => 1.0,
        };
        if prob < 1.0 {
            has_probability = true;
        }
        let ev = parse_note_input(track_name, n)?;
        let transposed = (ev.key as i16) + (clip.transpose as i16);
        if !(0..=127).contains(&transposed) {
            return Err(SchemaError::validation(format!(
                "{track_name}: clip transpose {} moves key {} outside 0..=127 ({transposed})",
                clip.transpose, ev.key
            )));
        }
        let swung_local_beat = apply_clip_swing(ev.beat, clip.swing, clip.swing_grid_beats);
        let compiled_beat = clip.start_beat + swung_local_beat;
        let compiled_end_beat = compiled_beat + ev.duration_beats;
        let velocity = (ev.velocity * clip.velocity_scale).clamp(1e-4, 1.0);
        notes.push(CompiledClipNoteTiming {
            source_idx,
            local_beat: ev.beat,
            swung_local_beat,
            compiled_beat,
            compiled_end_beat,
            duration_beats: ev.duration_beats,
            key: transposed as u8,
            velocity,
            probability: prob,
        });
    }

    let has_stochastic_timing = clip.humanize.as_ref().is_some_and(|h| h.timing_ms > 0.0);
    let has_stochastic_velocity = clip.humanize.as_ref().is_some_and(|h| h.velocity > 0.0);

    Ok(CompiledInlineClipTimings {
        start_beat: clip.start_beat,
        has_stochastic_timing,
        has_stochastic_velocity,
        has_probability,
        notes,
    })
}

fn extract_track_zone_map_in_memory(
    track: &TrackSpec,
) -> Result<Option<BTreeMap<String, u8>>, SchemaError> {
    let resolve_root = |key: Option<&NoteKey>,
                        key_range: Option<&[NoteKey; 2]>,
                        root_key: Option<&NoteKey>|
     -> Result<Option<u8>, SchemaError> {
        let key_lo = match (key, key_range) {
            (Some(k), None) => Some(parse_note_key(k)?),
            (None, Some([lo, _])) => Some(parse_note_key(lo)?),
            _ => None,
        };
        match root_key {
            Some(rk) => Ok(Some(parse_note_key(rk)?)),
            None => Ok(key_lo),
        }
    };
    if let Some(s) = &track.sampler {
        let mut zm = BTreeMap::new();
        for z in &s.zones {
            if let Some(zname) = &z.name
                && let Some(root) =
                    resolve_root(z.key.as_ref(), z.key_range.as_ref(), z.root_key.as_ref())?
            {
                zm.insert(zname.clone(), root);
            }
        }
        return Ok(Some(zm));
    }
    if let Some(dr) = &track.drum_rack {
        let mut zm = BTreeMap::new();
        for pad in &dr.pads {
            if let Some(pname) = &pad.name
                && let Some(root) = resolve_root(
                    pad.key.as_ref(),
                    pad.key_range.as_ref(),
                    pad.root_key.as_ref(),
                )?
            {
                zm.insert(pname.clone(), root);
            }
        }
        return Ok(Some(zm));
    }
    Ok(None)
}

fn canonical_event_to_note_input(ev: &CanonicalNoteEvent, clip_start_beat: f64) -> NoteInput {
    let rel_beat = (ev.beat - clip_start_beat).max(0.0);
    if ev.pitch_offset_cents == 0.0
        && ev.pan == 0.0
        && ev.channel == 0
        && !ev.slide
        && ev.bend.is_none()
    {
        NoteInput::Tuple([rel_beat, ev.duration_beats, ev.key as f64, ev.velocity])
    } else {
        let bend = ev.bend.as_ref().map(|b| {
            NoteBendInput::Detailed(NoteBendDetailedSpec {
                unit: b.unit,
                points: b.points.clone(),
            })
        });
        NoteInput::Rich(RichNoteSpec {
            beat: rel_beat,
            dur: ev.duration_beats,
            key: NoteKey::Midi(ev.key),
            vel: ev.velocity,
            pitch_cents: ev.pitch_offset_cents,
            pan: ev.pan,
            probability: 1.0,
            channel: ev.channel,
            slide: ev.slide,
            bend,
        })
    }
}

/// Insert split fragments next to their source, except that later randomized
/// clips must keep their index (part of the compiler's RNG seed). Return None
/// if crossing those clips would reverse the stable ordering of tied voices.
pub fn detach_insertion_index(
    project: &ProjectV2,
    track_id: &str,
    source: usize,
    fragments: &[MidiClipSpec],
) -> Result<Option<usize>, SchemaError> {
    let track = project
        .tracks
        .get(track_id)
        .ok_or_else(|| SchemaError::validation(format!("Unknown track {track_id:?}")))?;
    let clips = track.clips.as_deref().unwrap_or_default();
    let later = clips
        .get(source.saturating_add(1)..)
        .ok_or_else(|| SchemaError::validation("Missing source clip"))?;
    let last_random = later.iter().rposition(|clip| {
        let TrackClipSpec::Midi(mc) = clip else {
            return false;
        };
        let notes = mc
            .notes
            .as_ref()
            .or_else(|| project.patterns.get(mc.pattern.as_ref()?)?.notes.as_ref());
        mc.humanize
            .as_ref()
            .is_some_and(|h| h.timing_ms > 0.0 || h.velocity > 0.0)
            || notes.is_some_and(|notes| {
                notes.iter().any(|n| {
                    matches!(n, NoteInput::Rich(r) if r.probability > 0.0 && r.probability < 1.0)
                })
            })
    });
    let Some(last) = last_random else {
        return Ok(Some(source + 1));
    };
    let insert = source + 2 + last;
    let zones = extract_track_zone_map_in_memory(track)?;
    let tempo = tempo_map_from_project_v2(project)?;
    let mut events = Vec::new();
    let lower = |idx, clip: &MidiClipSpec, out: &mut Vec<CanonicalNoteEvent>| {
        lower_midi_clip(
            track_id,
            idx,
            clip,
            &project.patterns,
            zones.as_ref(),
            &tempo,
            out,
        )
    };
    for (i, clip) in fragments.iter().enumerate() {
        lower(insert + i, clip, &mut events)?;
    }
    // Use precisely the same tie criteria as sort_notes, including f64 total order.
    events.sort_by(note_order);
    let mut crossed = Vec::new();
    for (i, clip) in later[..=last].iter().enumerate() {
        if let TrackClipSpec::Midi(mc) = clip {
            crossed.clear();
            lower(source + 1 + i, mc, &mut crossed)?;
            if crossed
                .iter()
                .any(|n| events.binary_search_by(|e| note_order(e, n)).is_ok())
            {
                return Ok(None);
            }
        }
    }
    Ok(Some(insert))
}

/// Realized single-repeat clip produced by `realize_clip_repeat_for_detach` using the compiler's
/// exact RNG, `humanize`, `probability`, `swing`, `transpose`, and `velocity_scale` pipeline.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RealizedDetachClip {
    pub clip_idx: usize,
    pub repeat_idx: usize,
    pub orig_repeat: u32,
    pub loop_beats: f64,
    pub nominal_start_beat: f64,
    pub detached_start_beat: f64,
    pub is_stochastic: bool,
    pub has_prefix: bool,
    pub has_suffix: bool,
    /// Fully realized single-repeat inline `MidiClipSpec` reproducing repetition `repeat_idx`
    /// identically (with `humanize: None`, `swing: 0.0`, `transpose: 0`, `velocity_scale: 1.0`,
    /// `repeat: 1`, and `probability: 1.0` baked into `notes`).
    pub realized_clip: MidiClipSpec,
    /// Number of surviving `CanonicalNoteEvent`s realized for `repeat_idx`.
    pub realized_event_count: usize,
}

/// Realizes repetition `repeat_idx` of `tracks[track_id].clips[clip_idx]` using the compiler's
/// exact `ChaCha8Rng` + `swing` + `humanize` + `probability` + `transpose` + `velocity_scale`
/// loop over `rep = 0..=repeat_idx`.
pub fn realize_clip_repeat_for_detach(
    project: &ProjectV2,
    track_id: &str,
    clip_idx: usize,
    repeat_idx: usize,
) -> Result<RealizedDetachClip, SchemaError> {
    let track = project
        .tracks
        .get(track_id)
        .ok_or_else(|| SchemaError::validation(format!("Unknown track {track_id:?}")))?;
    let clips = track.clips.as_ref().ok_or_else(|| {
        SchemaError::validation(format!("{track_id}: track has no `clips` array"))
    })?;
    let tc = clips.get(clip_idx).ok_or_else(|| {
        SchemaError::validation(format!(
            "{track_id}: clip index {clip_idx} out of bounds (len {})",
            clips.len()
        ))
    })?;
    let TrackClipSpec::Midi(mc) = tc else {
        return Err(SchemaError::validation(format!(
            "{track_id}: clip[{clip_idx}] is an audio clip, not a MIDI clip"
        )));
    };
    if repeat_idx >= mc.repeat as usize {
        return Err(SchemaError::validation(format!(
            "{track_id}: clip[{clip_idx}] repeat index {repeat_idx} out of bounds (repeat={})",
            mc.repeat
        )));
    }

    let tempo_map = tempo_map_from_project_v2(project)?;
    let zone_map = extract_track_zone_map_in_memory(track)?;
    let (base_notes, loop_beats) =
        prepare_midi_clip_proto(track_id, clip_idx, mc, &project.patterns, zone_map.as_ref())?;

    let has_stochastic_humanize = mc
        .humanize
        .as_ref()
        .is_some_and(|h| h.timing_ms > 0.0 || h.velocity > 0.0);
    let has_probability = base_notes.iter().any(|p| p.probability < 1.0);
    let is_stochastic = has_stochastic_humanize || has_probability;

    let mut realized_events = Vec::new();
    lower_midi_clip_reps(
        track_id,
        clip_idx,
        mc,
        &base_notes,
        loop_beats,
        &tempo_map,
        (repeat_idx as u32) + 1,
        Some(repeat_idx as u32),
        &mut realized_events,
    )?;

    let nominal_start_beat = mc.start_beat + (repeat_idx as f64) * loop_beats;
    let min_abs_beat = realized_events
        .iter()
        .map(|ev| ev.beat)
        .fold(nominal_start_beat, f64::min);
    // Shift start_beat down cleanly when negative timing humanization nudged a beat-0 note
    // earlier than nominal_start_beat so every relative beat stays >= 0.0 and compiles back
    // to the exact same absolute beat.
    let detached_start_beat = nominal_start_beat.min(min_abs_beat).max(0.0);
    let realized_notes: Vec<NoteInput> = realized_events
        .iter()
        .map(|ev| canonical_event_to_note_input(ev, detached_start_beat))
        .collect();
    let realized_clip = MidiClipSpec {
        pattern: None,
        notes: Some(realized_notes),
        start_beat: detached_start_beat,
        repeat: 1,
        loop_beats: Some(loop_beats),
        transpose: 0,
        velocity_scale: 1.0,
        swing: 0.0,
        swing_grid_beats: mc.swing_grid_beats,
        humanize: None,
    };

    Ok(RealizedDetachClip {
        clip_idx,
        repeat_idx,
        orig_repeat: mc.repeat,
        loop_beats,
        nominal_start_beat,
        detached_start_beat,
        is_stochastic,
        has_prefix: repeat_idx > 0,
        has_suffix: repeat_idx + 1 < mc.repeat as usize,
        realized_clip,
        realized_event_count: realized_events.len(),
    })
}

/// Returns the sorted compiled project-beat note onsets for `track_id` using the schema
/// compiler's exact lowering (`Track.start`, `patterns`/`steps`, `loop_beats`, `swing`,
/// `probability`, and `humanize`), without validating unrelated tracks' external audio files.
/// For tracks sourced from external `.mid` files, use `compiled_track_note_onsets_with_validator`.
pub fn compiled_track_note_onsets(
    doc: &ProjectDocument,
    track_id: &str,
) -> Result<Vec<f64>, SchemaError> {
    compiled_track_note_onsets_with_validator(doc, Path::new("."), None, track_id)
}

/// Same as `compiled_track_note_onsets`, accepting an optional `base_dir` and `AssetValidator`
/// so external `.mid` tracks can also be lowered cleanly.
pub fn compiled_track_note_onsets_with_validator(
    doc: &ProjectDocument,
    base_dir: &Path,
    validator: Option<&dyn AssetValidator>,
    track_id: &str,
) -> Result<Vec<f64>, SchemaError> {
    match doc {
        ProjectDocument::V1(p) => {
            let t = p
                .tracks
                .get(track_id)
                .ok_or_else(|| SchemaError::validation(format!("Unknown track {track_id:?}")))?;
            let tempo_map = TempoMap::constant(p.bpm, TimeSig::default())?;
            let musical_beats = (p.bars as f64) * tempo_map.beats_per_bar();
            let total_secs = tempo_map.beat_to_seconds(musical_beats) + p.tail;
            let total_frames = (total_secs * (DEFAULT_SAMPLE_RATE as f64)).round() as u64;
            if t.file.is_some() {
                return Ok(Vec::new());
            }
            validate_finite_range(t.start, 0.0, musical_beats - 1e-6, "start")?;
            let mut notes: Vec<CanonicalNoteEvent> = if let Some(list) = &t.notes {
                let mut out = Vec::with_capacity(list.len());
                for &[b, d, k_f, v] in list {
                    validate_finite_range(b, 0.0, 1e6, "beat")?;
                    validate_finite_range(d, 1e-5, 1e6, "duration")?;
                    if !k_f.is_finite() || k_f.fract() != 0.0 || !(0.0..=127.0).contains(&k_f) {
                        return Err(SchemaError::validation(format!(
                            "{track_id}: Expected integer MIDI key 0..=127, got {k_f}"
                        )));
                    }
                    validate_finite_range(v, 1e-5, 1.0, "velocity")?;
                    out.push(CanonicalNoteEvent {
                        beat: b + t.start,
                        duration_beats: d,
                        key: k_f as u8,
                        velocity: v,
                        pitch_offset_cents: 0.0,
                        pan: 0.0,
                        channel: 0,
                        slide: false,
                        bend: None,
                    });
                }
                out
            } else if let Some(midi_str) = &t.midi {
                let v = validator.ok_or_else(|| {
                    SchemaError::UnsupportedFeature(format!(
                        "{track_id}: compiling external MIDI file {midi_str:?} requires an AssetValidator"
                    ))
                })?;
                let midi_path = resolve_asset(base_dir, midi_str)?;
                let loaded = v
                    .load_midi_notes(&midi_path, t.midi_track)
                    .map_err(|message| SchemaError::AssetError {
                        path: midi_path.display().to_string(),
                        message,
                    })?;
                loaded
                    .into_iter()
                    .map(|n| CanonicalNoteEvent {
                        beat: n.beat + t.start,
                        duration_beats: n.duration_beats,
                        key: n.key,
                        velocity: n.velocity,
                        pitch_offset_cents: 0.0,
                        pan: 0.0,
                        channel: n.channel,
                        slide: false,
                        bend: None,
                    })
                    .collect()
            } else {
                Vec::new()
            };
            let total_secs_limit = (total_frames as f64) / (DEFAULT_SAMPLE_RATE as f64) + 2e-5;
            for note in &notes {
                if note.beat >= musical_beats
                    || tempo_map.beat_to_seconds(note.beat + note.duration_beats) > total_secs_limit
                {
                    return Err(SchemaError::validation(format!(
                        "{track_id}: note outside timeline at beat {}",
                        note.beat - t.start
                    )));
                }
            }
            sort_notes(&mut notes);
            Ok(notes.into_iter().map(|n| n.beat).collect())
        }
        ProjectDocument::V2(p) => {
            let t = p
                .tracks
                .get(track_id)
                .ok_or_else(|| SchemaError::validation(format!("Unknown track {track_id:?}")))?;
            if t.file.is_some()
                || t.clips
                    .as_ref()
                    .is_some_and(|c| c.iter().all(|x| matches!(x, TrackClipSpec::Audio(_))))
            {
                return Ok(Vec::new());
            }
            if t.midi.is_some() && validator.is_none() {
                return Err(SchemaError::UnsupportedFeature(format!(
                    "{track_id}: compiling external MIDI file requires an AssetValidator"
                )));
            }
            let tempo_map = tempo_map_from_project_v2(p)?;
            let (total_bars, _) = resolve_sections_and_bars(p.bars, p.sections.as_deref())?;
            let musical_beats = (total_bars as f64) * tempo_map.beats_per_bar();
            let total_secs = tempo_map.beat_to_seconds(musical_beats) + p.tail;
            let total_frames = (total_secs * (p.sample_rate as f64)).round() as u64;
            let zone_map = extract_track_zone_map_in_memory(t)?;
            let allow_empty_notes = matches!(
                t.modular.as_ref().map(|m| m.polyphony),
                Some(PolyphonyMode::Drone)
            );
            let notes = lower_v2_performance(
                track_id,
                t,
                &p.patterns,
                zone_map.as_ref(),
                base_dir,
                &tempo_map,
                p.sample_rate,
                musical_beats,
                total_frames,
                allow_empty_notes,
                validator,
            )?;
            Ok(notes.into_iter().map(|n| n.beat).collect())
        }
    }
}

fn expand_pattern(
    track_name: &str,
    pat_name: &str,
    pat: &PatternSpec,
    zone_map: Option<&BTreeMap<String, u8>>,
) -> Result<Vec<ProtoNote>, SchemaError> {
    validate_finite_range(pat.length_beats, 1e-4, 1e6, "pattern.length_beats")?;
    if pat.notes.is_some() == pat.steps.is_some() {
        return Err(SchemaError::validation(format!(
            "Pattern {pat_name:?} must specify exactly one of `notes` or `steps`"
        )));
    }
    if let Some(notes) = &pat.notes {
        let mut out = Vec::with_capacity(notes.len());
        for n in notes {
            let prob = match n {
                NoteInput::Rich(r) => r.probability,
                NoteInput::Tuple(_) => 1.0,
            };
            let ev = parse_note_input(track_name, n)?;
            out.push(ProtoNote {
                event: ev,
                probability: prob,
            });
        }
        return Ok(out);
    }

    let steps = pat.steps.as_ref().unwrap();
    validate_finite_range(steps.step_beats, 1e-4, 64.0, "steps.step_beats")?;
    let mut out: Vec<ProtoNote> = Vec::new();

    for (lane, seq) in &steps.lanes {
        // Resolve lane name: MIDI note / pitch name OR sampler zone name (#9)
        let key = if let Some(zm) = zone_map {
            if let Some(&k) = zm.get(lane) {
                k
            } else {
                parse_note_name(lane).map_err(|_| {
                    SchemaError::validation(format!(
                        "{track_name}: pattern {pat_name:?} step lane {lane:?} does not match any sampler zone / drum_rack pad name or MIDI note"
                    ))
                })?
            }
        } else {
            parse_note_name(lane).map_err(|_| {
                SchemaError::validation(format!(
                    "{track_name}: pattern {pat_name:?} step lane {lane:?} is not a valid MIDI note (named lanes require a `sampler` or `drum_rack` track)"
                ))
            })?
        };

        let chars: Vec<char> = seq
            .chars()
            .filter(|c| !c.is_ascii_whitespace() && *c != '|')
            .collect();
        let total_span = steps.step_beats * (chars.len() as f64);
        if total_span > pat.length_beats + 1e-6 {
            return Err(SchemaError::validation(format!(
                "Pattern {pat_name:?} lane {lane:?} spans {total_span} beats, exceeding length_beats {}",
                pat.length_beats
            )));
        }

        let mut last_idx_in_lane: Option<usize> = None;
        for (idx, ch) in chars.into_iter().enumerate() {
            match ch {
                '.' | '-' => {
                    last_idx_in_lane = None;
                }
                '~' => {
                    let prev_i = last_idx_in_lane.ok_or_else(|| {
                        SchemaError::validation(format!(
                            "Pattern {pat_name:?} lane {lane:?} has tie `~` at step {idx} with no preceding hit"
                        ))
                    })?;
                    out[prev_i].event.duration_beats += steps.step_beats;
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
                    out.push(ProtoNote {
                        event: CanonicalNoteEvent {
                            beat: (idx as f64) * steps.step_beats,
                            duration_beats: steps.step_beats,
                            key,
                            velocity: vel,
                            pitch_offset_cents: 0.0,
                            pan: 0.0,
                            channel: 0,
                            slide: false,
                            bend: None,
                        },
                        probability: 1.0,
                    });
                    last_idx_in_lane = Some(pos);
                }
                other => {
                    return Err(SchemaError::validation(format!(
                        "Pattern {pat_name:?} lane {lane:?}: invalid step char {other:?} (allowed: X, x, o, g, ~, ., -, |)"
                    )));
                }
            }
        }
    }

    Ok(out)
}

fn validate_and_lower_stack(
    s: &StackSpec,
    allow_filter: bool,
) -> Result<CanonicalStack, SchemaError> {
    if !allow_filter && s.filter.is_some() {
        return Err(SchemaError::validation(
            "stack.filter is only supported in format 2",
        ));
    }
    validate_finite_range(s.attack, 0.1, 5000.0, "stack.attack")?;
    validate_finite_range(s.decay, 1.0, 10_000.0, "stack.decay")?;
    validate_finite_range(s.release, 0.1, 10_000.0, "stack.release")?;
    validate_finite_range(s.sustain, 0.0, 1.0, "stack.sustain")?;
    validate_finite_range(s.glide, 0.0, 500.0, "stack.glide")?;
    validate_finite_range(s.bend, -1200.0, 1200.0, "stack.bend")?;
    validate_finite_range(s.drift, 0.0, 100.0, "stack.drift")?;
    s.spread.validate(0.0, 3.0, "stack.spread")?;
    if !(1..=32).contains(&s.voices.len()) || !(1..=128).contains(&s.harmonics.len()) {
        return Err(SchemaError::validation("Invalid stack size"));
    }
    for &[cents, gain, pan] in &s.voices {
        validate_finite_range(cents, -1200.0, 1200.0, "stack.voices.cents")?;
        validate_finite_range(gain, 0.0, 2.0, "stack.voices.gain")?;
        validate_finite_range(pan, -1.0, 1.0, "stack.voices.pan")?;
    }
    for &h in &s.harmonics {
        validate_finite_range(h, -2.0, 2.0, "stack.harmonics")?;
    }
    if let Some(f) = &s.filter {
        validate_finite_range(f.hz, 20.0, 20_000.0, "stack.filter.hz")?;
        validate_finite_range(f.q, 0.1, 20.0, "stack.filter.q")?;
        validate_finite_range(f.env_amount, -20_000.0, 20_000.0, "stack.filter.env_amount")?;
        validate_finite_range(f.decay_ms, 1.0, 10_000.0, "stack.filter.decay_ms")?;
    }
    Ok(CanonicalStack {
        voices: s.voices.clone(),
        harmonics: s.harmonics.clone(),
        seed: s.seed,
        attack: s.attack,
        decay: s.decay,
        sustain: s.sustain,
        release: s.release,
        glide: s.glide,
        bend: s.bend,
        drift: s.drift,
        spread: s.spread.clone(),
        filter: s.filter.clone(),
    })
}

fn validate_and_lower_sampler(
    track_name: &str,
    s: &SamplerSpec,
    base_dir: &Path,
    max_duration_secs: f64,
    validator: Option<&dyn AssetValidator>,
) -> Result<(CanonicalSampler, BTreeMap<String, u8>), SchemaError> {
    if s.zones.is_empty() {
        return Err(SchemaError::validation(format!(
            "{track_name}: sampler.zones must not be empty"
        )));
    }
    let mut zones = Vec::with_capacity(s.zones.len());
    let mut zone_map = BTreeMap::new();

    for (idx, z) in s.zones.iter().enumerate() {
        let (key_lo, key_hi) = match (&z.key, &z.key_range) {
            (Some(k), None) => {
                let m = parse_note_key(k)?;
                (m, m)
            }
            (None, Some([lo, hi])) => {
                let a = parse_note_key(lo)?;
                let b = parse_note_key(hi)?;
                if a > b {
                    return Err(SchemaError::validation(format!(
                        "{track_name}: sampler.zones[{idx}] key_range lo ({a}) > hi ({b})"
                    )));
                }
                (a, b)
            }
            _ => {
                return Err(SchemaError::validation(format!(
                    "{track_name}: sampler.zones[{idx}] must specify exactly one of `key` or `key_range`"
                )));
            }
        };
        let root_key = match &z.root_key {
            Some(rk) => parse_note_key(rk)?,
            None => key_lo,
        };
        validate_finite_range(z.vel_range[0], 0.0, 1.0, "zone.vel_range[0]")?;
        validate_finite_range(z.vel_range[1], 0.0, 1.0, "zone.vel_range[1]")?;
        if z.vel_range[0] > z.vel_range[1] {
            return Err(SchemaError::validation(format!(
                "{track_name}: sampler.zones[{idx}] vel_range lo > hi"
            )));
        }
        validate_finite_range(z.gain_db, -120.0, 36.0, "zone.gain_db")?;
        validate_finite_range(z.pan, -1.0, 1.0, "zone.pan")?;
        validate_finite_range(z.tune_cents, -1200.0, 1200.0, "zone.tune_cents")?;
        if let Some(ts) = z.trim_start_sec {
            validate_finite_range(ts, 0.0, 3600.0, "zone.trim_start_sec")?;
        }
        if let Some(te) = z.trim_end_sec {
            validate_finite_range(te, 0.0, 3600.0, "zone.trim_end_sec")?;
            if let Some(ts) = z.trim_start_sec
                && te <= ts
            {
                return Err(SchemaError::validation(format!(
                    "{track_name}: sampler.zones[{idx}] trim_end_sec <= trim_start_sec"
                )));
            }
        }
        if let Some(env) = &z.amp_env {
            validate_finite_range(env.attack_ms, 0.0, 10_000.0, "zone.amp_env.attack_ms")?;
            validate_finite_range(env.decay_ms, 0.1, 10_000.0, "zone.amp_env.decay_ms")?;
            validate_finite_range(env.sustain, 0.0, 1.0, "zone.amp_env.sustain")?;
            validate_finite_range(env.release_ms, 0.1, 10_000.0, "zone.amp_env.release_ms")?;
        }
        if let Some(pe) = &z.pitch_env {
            validate_finite_range(pe.semitones, -48.0, 48.0, "zone.pitch_env.semitones")?;
            validate_finite_range(pe.decay_ms, 0.5, 10_000.0, "zone.pitch_env.decay_ms")?;
        }
        if let Some(f) = &z.filter {
            validate_finite_range(f.hz, 20.0, 22_000.0, "zone.filter.hz")?;
            validate_finite_range(f.q, 0.1, 30.0, "zone.filter.q")?;
        }

        let resolved = resolve_asset(base_dir, &z.file)?;
        check_audio_asset(&resolved, max_duration_secs + 60.0, validator)?;

        if let Some(zname) = &z.name {
            zone_map.insert(zname.clone(), key_lo);
        }

        zones.push(CanonicalSamplerZone {
            name: z.name.clone(),
            file: resolved,
            key_lo,
            key_hi,
            root_key,
            vel_lo: z.vel_range[0],
            vel_hi: z.vel_range[1],
            mode: z.mode,
            choke_group: z.choke_group.clone(),
            gain_db: z.gain_db,
            pan: z.pan,
            tune_cents: z.tune_cents,
            trim_start_sec: z.trim_start_sec,
            trim_end_sec: z.trim_end_sec,
            reverse: z.reverse,
            loop_sample: z.loop_sample,
            amp_env: z.amp_env.clone(),
            pitch_env: z.pitch_env.clone(),
            filter: z.filter.clone(),
        });
    }

    Ok((CanonicalSampler { zones }, zone_map))
}

fn validate_subgraphs(subgraphs: &BTreeMap<String, SubgraphSpec>) -> Result<(), SchemaError> {
    let mut deps_map: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (sg_id, sg) in subgraphs {
        validate_entity_id(sg_id, "subgraph")?;
        if sg.nodes.is_empty() {
            return Err(SchemaError::validation(format!(
                "subgraph {sg_id:?}: nodes must not be empty"
            )));
        }
        if !sg.nodes.contains_key(&sg.output) {
            return Err(SchemaError::validation(format!(
                "subgraph {sg_id:?}: output {:?} not found in nodes",
                sg.output
            )));
        }
        let mut seen_inputs = BTreeSet::new();
        for inp in &sg.inputs {
            validate_entity_id(inp, "subgraph input")?;
            if !seen_inputs.insert(inp.as_str()) {
                return Err(SchemaError::validation(format!(
                    "subgraph {sg_id:?}: duplicate input name {inp:?}"
                )));
            }
        }
        for pname in sg.params.keys() {
            validate_entity_id(pname, "subgraph param")?;
            if seen_inputs.contains(pname.as_str()) {
                return Err(SchemaError::validation(format!(
                    "subgraph {sg_id:?}: name {pname:?} cannot be both an input and a param"
                )));
            }
        }
        let mut sg_deps = Vec::new();
        for (nid, node) in &sg.nodes {
            validate_entity_id(nid, "subgraph node")?;
            if let ModularNodeSpec::Subgraph { name, .. } = node {
                if !subgraphs.contains_key(name) {
                    return Err(SchemaError::validation(format!(
                        "subgraph {sg_id:?}: node {nid:?} references unknown subgraph {name:?}"
                    )));
                }
                sg_deps.push(name.clone());
            }
        }
        deps_map.insert(sg_id.clone(), sg_deps);
    }
    check_string_dag_acyclic(&deps_map)
}

fn rewrite_modular_node_refs(
    node: &mut ModularNodeSpec,
    map_str: &mut dyn FnMut(&str) -> Result<String, SchemaError>,
    map_sop: &mut dyn FnMut(&SignalOrParam) -> Result<SignalOrParam, SchemaError>,
) -> Result<(), SchemaError> {
    match node {
        ModularNodeSpec::Pitch { mod_in, .. } => {
            if let Some(m) = mod_in {
                *m = map_str(m)?;
            }
        }
        ModularNodeSpec::Osc {
            freq,
            pulse_width,
            sync_in,
            ..
        } => {
            *freq = map_sop(freq)?;
            *pulse_width = map_sop(pulse_width)?;
            if let Some(si) = sync_in {
                *si = map_str(si)?;
            }
        }
        ModularNodeSpec::FmOsc {
            freq,
            index,
            ratio,
            warp,
            ..
        } => {
            *freq = map_sop(freq)?;
            *index = map_sop(index)?;
            *ratio = map_sop(ratio)?;
            *warp = map_sop(warp)?;
        }
        ModularNodeSpec::Adsr { .. }
        | ModularNodeSpec::EnvCurve { .. }
        | ModularNodeSpec::Lfo { .. }
        | ModularNodeSpec::Velocity { .. }
        | ModularNodeSpec::KeyTrack { .. } => {}
        ModularNodeSpec::Math { a, b, .. } => {
            *a = map_sop(a)?;
            if let Some(bi) = b {
                *bi = map_sop(bi)?;
            }
        }
        ModularNodeSpec::Mix { inputs } => {
            for mi in inputs {
                mi.signal = map_str(&mi.signal)?;
                mi.gain = map_sop(&mi.gain)?;
            }
        }
        ModularNodeSpec::StereoPair { mid, side, width } => {
            *mid = map_sop(mid)?;
            *side = map_sop(side)?;
            *width = map_sop(width)?;
        }
        ModularNodeSpec::Svf {
            input, hz, q, db, ..
        } => {
            *input = map_str(input)?;
            *hz = map_sop(hz)?;
            *q = map_sop(q)?;
            *db = map_sop(db)?;
        }
        ModularNodeSpec::FormantSweep { input, bands, .. } => {
            *input = map_str(input)?;
            for b in bands {
                b.hz = map_sop(&b.hz)?;
                b.width_oct = map_sop(&b.width_oct)?;
                b.db = map_sop(&b.db)?;
            }
        }
        ModularNodeSpec::Comb {
            input,
            delay_ms,
            depth,
            feedback,
            damping_hz,
            ..
        } => {
            *input = map_str(input)?;
            *delay_ms = map_sop(delay_ms)?;
            *depth = map_sop(depth)?;
            *feedback = map_sop(feedback)?;
            *damping_hz = map_sop(damping_hz)?;
        }
        ModularNodeSpec::Bandshape { input, .. } => {
            *input = map_str(input)?;
        }
        ModularNodeSpec::SplitDrive {
            input, drive, gain, ..
        } => {
            *input = map_str(input)?;
            for d in drive {
                *d = map_sop(d)?;
            }
            for g in gain {
                *g = map_sop(g)?;
            }
        }
        ModularNodeSpec::Saturate {
            input,
            drive_db,
            trim_db,
            ..
        } => {
            *input = map_str(input)?;
            *drive_db = map_sop(drive_db)?;
            *trim_db = map_sop(trim_db)?;
        }
        ModularNodeSpec::Width { input, amount, .. } => {
            *input = map_str(input)?;
            *amount = map_sop(amount)?;
        }
        ModularNodeSpec::ModalBank { input, freq, .. } => {
            *input = map_str(input)?;
            *freq = map_sop(freq)?;
        }
        ModularNodeSpec::Subgraph { inputs, params, .. } => {
            for v in inputs.values_mut() {
                *v = map_sop(v)?;
            }
            for v in params.values_mut() {
                *v = map_sop(v)?;
            }
        }
    }
    Ok(())
}

fn expand_modular_subgraphs(
    owner: &str,
    m: &ModularSpec,
    subgraphs: &BTreeMap<String, SubgraphSpec>,
) -> Result<ModularSpec, SchemaError> {
    for nid in m.nodes.keys() {
        validate_entity_id(nid, "modular node")?;
    }
    if !m
        .nodes
        .values()
        .any(|n| matches!(n, ModularNodeSpec::Subgraph { .. }))
    {
        return Ok(m.clone());
    }
    let mut stack = Vec::new();
    let (nodes, output) = expand_node_map(owner, &m.nodes, &m.output, subgraphs, &mut stack)?;
    Ok(ModularSpec {
        polyphony: m.polyphony,
        max_voices: m.max_voices,
        glide_ms: m.glide_ms,
        slide_only: m.slide_only,
        nodes,
        output,
    })
}

fn expand_node_map(
    owner: &str,
    nodes: &BTreeMap<String, ModularNodeSpec>,
    output: &str,
    subgraphs: &BTreeMap<String, SubgraphSpec>,
    stack: &mut Vec<String>,
) -> Result<(BTreeMap<String, ModularNodeSpec>, String), SchemaError> {
    const MAX_SUBGRAPH_DEPTH: usize = 8;
    if stack.len() > MAX_SUBGRAPH_DEPTH {
        return Err(SchemaError::validation(format!(
            "{owner}: subgraph nesting exceeds maximum depth ({MAX_SUBGRAPH_DEPTH})"
        )));
    }

    let mut out_nodes: BTreeMap<String, ModularNodeSpec> = BTreeMap::new();
    let mut aliases: BTreeMap<String, String> = BTreeMap::new();

    for (nid, node) in nodes {
        let ModularNodeSpec::Subgraph {
            name,
            inputs,
            params,
        } = node
        else {
            out_nodes.insert(nid.clone(), node.clone());
            continue;
        };

        let sg = subgraphs.get(name).ok_or_else(|| {
            SchemaError::validation(format!(
                "{owner}: modular node {nid:?} references unknown subgraph {name:?}"
            ))
        })?;

        if let Some(pos) = stack.iter().position(|s| s == name) {
            let mut path = stack[pos..].to_vec();
            path.push(name.clone());
            return Err(SchemaError::CycleDetected { path });
        }

        // Validate bindings
        for req_in in &sg.inputs {
            if !inputs.contains_key(req_in) {
                return Err(SchemaError::validation(format!(
                    "{owner}: subgraph node {nid:?} ({name:?}) missing required input {req_in:?}"
                )));
            }
        }
        for provided_in in inputs.keys() {
            if !sg.inputs.iter().any(|x| x == provided_in) {
                return Err(SchemaError::validation(format!(
                    "{owner}: subgraph node {nid:?} ({name:?}) received unknown input {provided_in:?}"
                )));
            }
        }
        for provided_param in params.keys() {
            if !sg.params.contains_key(provided_param) {
                return Err(SchemaError::validation(format!(
                    "{owner}: subgraph node {nid:?} ({name:?}) received unknown param {provided_param:?}"
                )));
            }
        }

        let mut bound_params: BTreeMap<String, SignalOrParam> = sg
            .params
            .iter()
            .map(|(k, v)| (k.clone(), SignalOrParam::Param(v.clone())))
            .collect();
        for (k, v) in params {
            bound_params.insert(k.clone(), v.clone());
        }

        let mut instantiated: BTreeMap<String, ModularNodeSpec> = BTreeMap::new();
        for (inner_id, inner_spec) in &sg.nodes {
            let mut cloned = inner_spec.clone();
            let prefixed_id = format!("{nid}__{inner_id}");
            rewrite_modular_node_refs(
                &mut cloned,
                &mut |r| {
                    if let Some(var) = r.strip_prefix('$') {
                        match inputs.get(var) {
                            Some(SignalOrParam::NodeRef(outer_ref)) => Ok(outer_ref.clone()),
                            Some(SignalOrParam::Param(_)) => Err(SchemaError::validation(format!(
                                "{owner}: subgraph {name:?} input ${var} is wired to a signal input and must reference a node, not a scalar/param"
                            ))),
                            None => Err(SchemaError::validation(format!(
                                "{owner}: subgraph {name:?} node {inner_id:?} references unknown signal input ${var}"
                            ))),
                        }
                    } else {
                        if !sg.nodes.contains_key(r) {
                            return Err(SchemaError::validation(format!(
                                "{owner}: subgraph {name:?} node {inner_id:?} references unknown inner node {r:?}"
                            )));
                        }
                        Ok(format!("{nid}__{r}"))
                    }
                },
                &mut |sop| match sop {
                    SignalOrParam::Param(p) => Ok(SignalOrParam::Param(p.clone())),
                    SignalOrParam::NodeRef(r) => {
                        if let Some(var) = r.strip_prefix('$') {
                            if let Some(v) = inputs.get(var) {
                                Ok(v.clone())
                            } else if let Some(v) = bound_params.get(var) {
                                Ok(v.clone())
                            } else {
                                Err(SchemaError::validation(format!(
                                    "{owner}: subgraph {name:?} node {inner_id:?} references unknown placeholder ${var}"
                                )))
                            }
                        } else {
                            if !sg.nodes.contains_key(r) {
                                return Err(SchemaError::validation(format!(
                                    "{owner}: subgraph {name:?} node {inner_id:?} references unknown inner node {r:?}"
                                )));
                            }
                            Ok(SignalOrParam::NodeRef(format!("{nid}__{r}")))
                        }
                    }
                },
            )?;
            instantiated.insert(prefixed_id, cloned);
        }

        let inst_out = format!("{nid}__{}", sg.output);
        stack.push(name.clone());
        let (expanded_sub, final_sub_out) =
            expand_node_map(owner, &instantiated, &inst_out, subgraphs, stack)?;
        stack.pop();

        for (k, v) in expanded_sub {
            if out_nodes.contains_key(&k) {
                return Err(SchemaError::validation(format!(
                    "{owner}: expanded subgraph node name collision on {k:?}"
                )));
            }
            out_nodes.insert(k, v);
        }
        aliases.insert(nid.clone(), final_sub_out);
    }

    if !aliases.is_empty() {
        for node in out_nodes.values_mut() {
            rewrite_modular_node_refs(
                node,
                &mut |r| Ok(aliases.get(r).cloned().unwrap_or_else(|| r.to_string())),
                &mut |sop| match sop {
                    SignalOrParam::NodeRef(r) => Ok(SignalOrParam::NodeRef(
                        aliases.get(r).cloned().unwrap_or_else(|| r.clone()),
                    )),
                    SignalOrParam::Param(p) => Ok(SignalOrParam::Param(p.clone())),
                },
            )?;
        }
    }

    let final_output = aliases
        .get(output)
        .cloned()
        .unwrap_or_else(|| output.to_string());
    Ok((out_nodes, final_output))
}

fn validate_and_lower_drum_rack(
    track_name: &str,
    dr: &DrumRackSpec,
    subgraphs: &BTreeMap<String, SubgraphSpec>,
) -> Result<(CanonicalDrumRack, BTreeMap<String, u8>), SchemaError> {
    if dr.pads.is_empty() || dr.pads.len() > 64 {
        return Err(SchemaError::validation(format!(
            "{track_name}: drum_rack.pads must contain 1..=64 pads"
        )));
    }
    let mut pads = Vec::with_capacity(dr.pads.len());
    let mut zone_map = BTreeMap::new();

    for (idx, p) in dr.pads.iter().enumerate() {
        let (key_lo, key_hi) = match (&p.key, &p.key_range) {
            (Some(k), None) => {
                let m = parse_note_key(k)?;
                (m, m)
            }
            (None, Some([lo, hi])) => {
                let a = parse_note_key(lo)?;
                let b = parse_note_key(hi)?;
                if a > b {
                    return Err(SchemaError::validation(format!(
                        "{track_name}: drum_rack.pads[{idx}] key_range lo ({a}) > hi ({b})"
                    )));
                }
                (a, b)
            }
            _ => {
                return Err(SchemaError::validation(format!(
                    "{track_name}: drum_rack.pads[{idx}] must specify exactly one of `key` or `key_range`"
                )));
            }
        };
        let root_key = match &p.root_key {
            Some(rk) => parse_note_key(rk)?,
            None => key_lo,
        };
        validate_finite_range(p.vel_range[0], 0.0, 1.0, "drum_rack.pad.vel_range[0]")?;
        validate_finite_range(p.vel_range[1], 0.0, 1.0, "drum_rack.pad.vel_range[1]")?;
        if p.vel_range[0] > p.vel_range[1] {
            return Err(SchemaError::validation(format!(
                "{track_name}: drum_rack.pads[{idx}] vel_range lo > hi"
            )));
        }
        if let Some(cg) = &p.choke_group
            && cg.trim().is_empty()
        {
            return Err(SchemaError::validation(format!(
                "{track_name}: drum_rack.pads[{idx}] choke_group must not be empty"
            )));
        }
        validate_finite_range(p.choke_fade_ms, 0.2, 200.0, "drum_rack.pad.choke_fade_ms")?;
        validate_finite_range(p.gain_db, -120.0, 36.0, "drum_rack.pad.gain_db")?;
        validate_finite_range(p.pan, -1.0, 1.0, "drum_rack.pad.pan")?;

        let pad_label = match &p.name {
            Some(pname) => format!("{track_name}.drum_rack[{pname}]"),
            None => format!("{track_name}.drum_rack[{idx}]"),
        };
        let expanded = expand_modular_subgraphs(&pad_label, &p.modular, subgraphs)?;
        validate_modular(&pad_label, &expanded)?;

        if let Some(pname) = &p.name {
            zone_map.insert(pname.clone(), key_lo);
        }

        pads.push(CanonicalDrumRackPad {
            name: p.name.clone(),
            key_lo,
            key_hi,
            root_key,
            vel_lo: p.vel_range[0],
            vel_hi: p.vel_range[1],
            choke_group: p.choke_group.clone(),
            choke_fade_ms: p.choke_fade_ms,
            gain_db: p.gain_db,
            pan: p.pan,
            modular: expanded,
        });
    }

    Ok((CanonicalDrumRack { pads }, zone_map))
}

fn validate_modular_node_id(id: &str) -> Result<(), SchemaError> {
    if id.is_empty() || id.len() > 256 {
        return Err(SchemaError::validation(format!(
            "Invalid modular node id: {id}"
        )));
    }
    for seg in id.split("__") {
        validate_entity_id(seg, "modular node")?;
    }
    Ok(())
}

fn validate_modular(track_name: &str, m: &ModularSpec) -> Result<(), SchemaError> {
    if !(1..=32).contains(&m.max_voices) {
        return Err(SchemaError::validation(format!(
            "{track_name}: modular.max_voices must be 1..=32"
        )));
    }
    validate_finite_range(m.glide_ms, 0.0, 2000.0, "modular.glide_ms")?;
    if m.nodes.is_empty() {
        return Err(SchemaError::validation(format!(
            "{track_name}: modular.nodes must not be empty"
        )));
    }
    if !m.nodes.contains_key(&m.output) {
        return Err(SchemaError::validation(format!(
            "{track_name}: modular.output {:?} not found in nodes",
            m.output
        )));
    }

    // Collect directed dependencies (dep -> node) and validate node references + static bounds
    let mut deps_map: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (nid, node) in &m.nodes {
        validate_modular_node_id(nid)?;
        let mut refs: Vec<String> = Vec::new();
        let push_sop = |refs: &mut Vec<String>,
                        sop: &SignalOrParam,
                        lo: f64,
                        hi: f64,
                        field: &str|
         -> Result<(), SchemaError> {
            match sop {
                SignalOrParam::NodeRef(r) => {
                    if !m.nodes.contains_key(r) {
                        return Err(SchemaError::validation(format!(
                            "{track_name}: modular node {nid:?}.{field} references unknown node {r:?}"
                        )));
                    }
                    refs.push(r.clone());
                    Ok(())
                }
                SignalOrParam::Param(param) => param.validate(lo, hi, field),
            }
        };
        let push_ref = |refs: &mut Vec<String>, r: &str, field: &str| -> Result<(), SchemaError> {
            if !m.nodes.contains_key(r) {
                return Err(SchemaError::validation(format!(
                    "{track_name}: modular node {nid:?}.{field} references unknown node {r:?}"
                )));
            }
            refs.push(r.to_string());
            Ok(())
        };

        match node {
            ModularNodeSpec::Pitch {
                semitones,
                cents,
                mod_in,
                mod_semitones,
                ..
            } => {
                validate_finite_range(*semitones, -120.0, 120.0, "pitch.semitones")?;
                validate_finite_range(*cents, -1200.0, 1200.0, "pitch.cents")?;
                validate_finite_range(*mod_semitones, -120.0, 120.0, "pitch.mod_semitones")?;
                if let Some(mi) = mod_in {
                    push_ref(&mut refs, mi, "mod_in")?;
                }
            }
            ModularNodeSpec::Osc {
                freq,
                phase,
                pulse_width,
                sync_in,
                detune_cents,
                unison,
                wave,
                retrigger,
                voices,
                spread,
                ..
            } => {
                push_sop(&mut refs, freq, 0.01, 24_000.0, "osc.freq")?;
                validate_finite_range(*phase, -100.0, 100.0, "osc.phase")?;
                push_sop(&mut refs, pulse_width, 0.05, 0.95, "osc.pulse_width")?;
                if let Some(si) = sync_in {
                    push_ref(&mut refs, si, "osc.sync_in")?;
                }
                validate_finite_range(*detune_cents, 0.0, 200.0, "osc.detune_cents")?;
                if let Some(u) = unison {
                    use crate::spec::OscWave;
                    if !matches!(wave, OscWave::SuperSaw | OscWave::SuperPulse) {
                        return Err(SchemaError::validation(
                            "osc.unison requires super_saw or super_pulse",
                        ));
                    }
                    validate_finite_range(u.detune_curve, 0.25, 4.0, "osc.unison.detune_curve")?;
                    validate_finite_range(u.center_db, -36.0, 18.0, "osc.unison.center_db")?;
                    if u.center_db != 0.0 && (*voices < 3 || voices.is_multiple_of(2)) {
                        return Err(SchemaError::validation(
                            "osc.unison.center_db requires an odd voice count of at least 3",
                        ));
                    }
                    if u.free_run && *retrigger {
                        return Err(SchemaError::validation(
                            "osc.unison.free_run conflicts with retrigger",
                        ));
                    }
                }
                if !(1..=16).contains(voices) {
                    return Err(SchemaError::validation("osc.voices must be 1..=16"));
                }
                validate_finite_range(*spread, 0.0, 1.0, "osc.spread")?;
            }
            ModularNodeSpec::FmOsc {
                freq,
                index,
                ratio,
                warp,
                drive,
                phase,
                oversample,
            } => {
                push_sop(&mut refs, freq, 0.01, 24_000.0, "fm_osc.freq")?;
                push_sop(&mut refs, index, 0.0, 64.0, "fm_osc.index")?;
                push_sop(&mut refs, ratio, 0.01, 32.0, "fm_osc.ratio")?;
                push_sop(&mut refs, warp, -16.0, 16.0, "fm_osc.warp")?;
                validate_finite_range(*drive, 0.01, 24.0, "fm_osc.drive")?;
                validate_finite_range(*phase, -100.0, 100.0, "fm_osc.phase")?;
                if !matches!(oversample, 1 | 2 | 4) {
                    return Err(SchemaError::validation(
                        "fm_osc.oversample must be 1, 2, or 4",
                    ));
                }
            }
            ModularNodeSpec::Adsr {
                attack_ms,
                decay_ms,
                sustain,
                release_ms,
                curve,
            } => {
                validate_finite_range(*attack_ms, 0.0, 10_000.0, "adsr.attack_ms")?;
                validate_finite_range(*decay_ms, 0.1, 10_000.0, "adsr.decay_ms")?;
                validate_finite_range(*sustain, 0.0, 1.0, "adsr.sustain")?;
                validate_finite_range(*release_ms, 0.1, 10_000.0, "adsr.release_ms")?;
                validate_finite_range(*curve, 0.1, 10.0, "adsr.curve")?;
            }
            ModularNodeSpec::EnvCurve { points, .. } => {
                if points.is_empty() {
                    return Err(SchemaError::validation(
                        "env_curve.points must not be empty",
                    ));
                }
                let mut prev = -1.0_f64;
                for pt in points {
                    validate_finite_range(pt.beat, 0.0, 1e6, "env_curve.beat")?;
                    if pt.beat <= prev {
                        return Err(SchemaError::validation(
                            "env_curve points must strictly increase",
                        ));
                    }
                    validate_finite_range(pt.value, -1e6, 1e6, "env_curve.value")?;
                    if let Some(k) = pt.tension {
                        validate_finite_range(k, 0.25, 16.0, "env_curve.tension")?;
                    }
                    prev = pt.beat;
                }
            }
            ModularNodeSpec::Lfo {
                rate,
                center,
                depth,
                phase,
                ..
            } => {
                let tmp = crate::param::LfoSpec {
                    shape: crate::param::LfoShape::Sine,
                    rate: *rate,
                    center: *center,
                    depth: *depth,
                    phase: *phase,
                    seed: 0,
                    clamp: None,
                };
                tmp.validate("modular.lfo")?;
            }
            ModularNodeSpec::Math {
                a,
                b,
                scale,
                offset,
                min,
                max,
                ..
            } => {
                push_sop(&mut refs, a, -1e6, 1e6, "math.a")?;
                if let Some(b_in) = b {
                    push_sop(&mut refs, b_in, -1e6, 1e6, "math.b")?;
                }
                validate_finite_range(*scale, -1e6, 1e6, "math.scale")?;
                validate_finite_range(*offset, -1e6, 1e6, "math.offset")?;
                validate_finite_range(*min, -1e6, 1e6, "math.min")?;
                validate_finite_range(*max, -1e6, 1e6, "math.max")?;
                if min > max {
                    return Err(SchemaError::validation("math.min > math.max"));
                }
            }
            ModularNodeSpec::Mix { inputs } => {
                if inputs.is_empty() {
                    return Err(SchemaError::validation("mix.inputs must not be empty"));
                }
                for mi in inputs {
                    push_ref(&mut refs, &mi.signal, "mix.signal")?;
                    push_sop(&mut refs, &mi.gain, -100.0, 100.0, "mix.gain")?;
                }
            }
            ModularNodeSpec::StereoPair { mid, side, width } => {
                push_sop(&mut refs, mid, -1e6, 1e6, "stereo_pair.mid")?;
                push_sop(&mut refs, side, -1e6, 1e6, "stereo_pair.side")?;
                push_sop(&mut refs, width, 0.0, 4.0, "stereo_pair.width")?;
            }
            ModularNodeSpec::Svf {
                input,
                hz,
                q,
                db,
                slope_db,
                ..
            } => {
                push_ref(&mut refs, input, "svf.input")?;
                push_sop(&mut refs, hz, 10.0, 22_000.0, "svf.hz")?;
                push_sop(&mut refs, q, 0.05, 30.0, "svf.q")?;
                push_sop(&mut refs, db, -96.0, 36.0, "svf.db")?;
                if !matches!(slope_db, 12 | 24 | 36 | 48) {
                    return Err(SchemaError::validation(
                        "svf.slope_db must be 12, 24, 36, or 48",
                    ));
                }
            }
            ModularNodeSpec::FormantSweep {
                input,
                bands,
                fft_size,
                hop_size,
                ..
            } => {
                push_ref(&mut refs, input, "formant_sweep.input")?;
                if bands.is_empty() {
                    return Err(SchemaError::validation(
                        "formant_sweep.bands must not be empty",
                    ));
                }
                for b in bands {
                    push_sop(&mut refs, &b.hz, 20.0, 20_000.0, "formant_sweep.hz")?;
                    push_sop(
                        &mut refs,
                        &b.width_oct,
                        0.05,
                        4.0,
                        "formant_sweep.width_oct",
                    )?;
                    push_sop(&mut refs, &b.db, -48.0, 36.0, "formant_sweep.db")?;
                }
                if !fft_size.is_power_of_two() || *fft_size < 128 || *fft_size > 8192 {
                    return Err(SchemaError::validation(
                        "formant_sweep.fft_size must be power of two in 128..=8192",
                    ));
                }
                if *hop_size == 0 || *hop_size > *fft_size / 2 {
                    return Err(SchemaError::validation(
                        "formant_sweep.hop_size must be in 1..=fft_size/2",
                    ));
                }
            }
            ModularNodeSpec::Comb {
                input,
                delay_ms,
                depth,
                feedback,
                damping_hz,
                stereo_detune,
                max_delay_ms,
            } => {
                push_ref(&mut refs, input, "comb.input")?;
                validate_finite_range(*max_delay_ms, 1.0, 500.0, "comb.max_delay_ms")?;
                push_sop(&mut refs, delay_ms, 0.05, *max_delay_ms, "comb.delay_ms")?;
                push_sop(&mut refs, depth, -2.0, 2.0, "comb.depth")?;
                push_sop(&mut refs, feedback, -0.98, 0.98, "comb.feedback")?;
                push_sop(&mut refs, damping_hz, 200.0, 22_000.0, "comb.damping_hz")?;
                validate_finite_range(*stereo_detune, -0.5, 0.5, "comb.stereo_detune")?;
            }
            ModularNodeSpec::Bandshape {
                input,
                bands,
                order,
            } => {
                push_ref(&mut refs, input, "bandshape.input")?;
                if bands.is_empty() {
                    return Err(SchemaError::validation("bandshape.bands must not be empty"));
                }
                if !(1..=8).contains(order) {
                    return Err(SchemaError::validation("bandshape.order must be 1..=8"));
                }
                for b in bands {
                    if let Some(lo) = b.low_hz {
                        validate_finite_range(lo, 10.0, 22_000.0, "bandshape.low_hz")?;
                    }
                    if let Some(hi) = b.high_hz {
                        validate_finite_range(hi, 10.0, 22_000.0, "bandshape.high_hz")?;
                    }
                    if let (Some(lo), Some(hi)) = (b.low_hz, b.high_hz)
                        && lo >= hi
                    {
                        return Err(SchemaError::validation("bandshape.low_hz >= high_hz"));
                    }
                    validate_finite_range(b.amp, 0.0, 16.0, "bandshape.amp")?;
                }
            }
            ModularNodeSpec::SplitDrive {
                input,
                low_hz,
                high_hz,
                drive,
                gain,
                oversample,
                ..
            } => {
                push_ref(&mut refs, input, "split_drive.input")?;
                validate_finite_range(*low_hz, 20.0, 10_000.0, "split_drive.low_hz")?;
                validate_finite_range(*high_hz, *low_hz + 10.0, 20_000.0, "split_drive.high_hz")?;
                for d in drive {
                    push_sop(&mut refs, d, 0.05, 32.0, "split_drive.drive")?;
                }
                for g in gain {
                    push_sop(&mut refs, g, 0.0, 8.0, "split_drive.gain")?;
                }
                if !matches!(oversample, 1 | 2 | 4) {
                    return Err(SchemaError::validation(
                        "split_drive.oversample must be 1, 2, or 4",
                    ));
                }
            }
            ModularNodeSpec::Saturate {
                input,
                drive_db,
                trim_db,
                oversample,
                ..
            } => {
                push_ref(&mut refs, input, "saturate.input")?;
                push_sop(&mut refs, drive_db, -24.0, 36.0, "saturate.drive_db")?;
                push_sop(&mut refs, trim_db, -96.0, 24.0, "saturate.trim_db")?;
                if !matches!(oversample, 1 | 2 | 4) {
                    return Err(SchemaError::validation(
                        "saturate.oversample must be 1, 2, or 4",
                    ));
                }
            }
            ModularNodeSpec::Width {
                input,
                amount,
                low_hz,
                ..
            } => {
                push_ref(&mut refs, input, "width.input")?;
                push_sop(&mut refs, amount, 0.0, 4.0, "width.amount")?;
                validate_finite_range(*low_hz, 20.0, 4_000.0, "width.low_hz")?;
            }
            ModularNodeSpec::ModalBank { input, freq, modes } => {
                push_ref(&mut refs, input, "modal_bank.input")?;
                push_sop(&mut refs, freq, 20.0, 12_000.0, "modal_bank.freq")?;
                if modes.is_empty() || modes.len() > 16 {
                    return Err(SchemaError::validation(
                        "modal_bank.modes must have 1..=16 modes",
                    ));
                }
                for m in modes {
                    validate_finite_range(m.ratio, 0.1, 32.0, "modal_bank.mode.ratio")?;
                    validate_finite_range(m.decay_ms, 2.0, 4_000.0, "modal_bank.mode.decay_ms")?;
                    validate_finite_range(m.gain, 0.0, 16.0, "modal_bank.mode.gain")?;
                    validate_finite_range(m.pan, -1.0, 1.0, "modal_bank.mode.pan")?;
                }
            }
            ModularNodeSpec::Velocity { curve, min, max } => {
                validate_finite_range(*curve, 0.1, 10.0, "velocity.curve")?;
                validate_finite_range(*min, -1e6, 1e6, "velocity.min")?;
                validate_finite_range(*max, -1e6, 1e6, "velocity.max")?;
            }
            ModularNodeSpec::KeyTrack {
                root_midi,
                scale,
                offset,
            } => {
                validate_finite_range(*root_midi, 0.0, 127.0, "key_track.root_midi")?;
                validate_finite_range(*scale, -1e6, 1e6, "key_track.scale")?;
                validate_finite_range(*offset, -1e6, 1e6, "key_track.offset")?;
            }
            ModularNodeSpec::Subgraph { name, .. } => {
                return Err(SchemaError::validation(format!(
                    "{track_name}: unexpanded subgraph node {nid:?} ({name:?})"
                )));
            }
        }
        deps_map.insert(nid.clone(), refs);
    }

    // Kahn acyclicity check on internal modular DAG
    check_string_dag_acyclic(&deps_map)
}

fn check_string_dag_acyclic(deps_map: &BTreeMap<String, Vec<String>>) -> Result<(), SchemaError> {
    let mut in_deg: BTreeMap<String, usize> = deps_map.keys().map(|k| (k.clone(), 0)).collect();
    let mut adj: BTreeMap<String, Vec<String>> =
        deps_map.keys().map(|k| (k.clone(), Vec::new())).collect();

    for (node, deps) in deps_map {
        for dep in deps {
            if dep == node {
                return Err(SchemaError::CycleDetected {
                    path: vec![node.clone(), node.clone()],
                });
            }
            adj.entry(dep.clone()).or_default().push(node.clone());
            *in_deg.entry(node.clone()).or_default() += 1;
        }
    }

    let mut q: VecDeque<String> = in_deg
        .iter()
        .filter(|&(_, &d)| d == 0)
        .map(|(k, _)| k.clone())
        .collect();
    let mut visited = 0usize;

    while let Some(u) = q.pop_front() {
        visited += 1;
        if let Some(nexts) = adj.get(&u) {
            for v in nexts {
                let d = in_deg.get_mut(v).unwrap();
                *d -= 1;
                if *d == 0 {
                    q.push_back(v.clone());
                }
            }
        }
    }

    if visited == deps_map.len() {
        return Ok(());
    }

    // Extract concrete cycle path via DFS among remaining nodes
    let remaining: BTreeSet<String> = in_deg
        .into_iter()
        .filter_map(|(k, d)| (d > 0).then_some(k))
        .collect();
    let cycle = find_cycle_path(&remaining, &adj);
    Err(SchemaError::CycleDetected { path: cycle })
}

fn find_cycle_path(nodes: &BTreeSet<String>, adj: &BTreeMap<String, Vec<String>>) -> Vec<String> {
    let mut state: BTreeMap<String, u8> = BTreeMap::new(); // 0=unvisited, 1=stack, 2=done
    let mut stack: Vec<String> = Vec::new();

    fn dfs(
        u: &str,
        nodes: &BTreeSet<String>,
        adj: &BTreeMap<String, Vec<String>>,
        state: &mut BTreeMap<String, u8>,
        stack: &mut Vec<String>,
    ) -> Option<Vec<String>> {
        state.insert(u.to_string(), 1);
        stack.push(u.to_string());
        if let Some(nexts) = adj.get(u) {
            for v in nexts {
                if !nodes.contains(v) {
                    continue;
                }
                match state.get(v).copied().unwrap_or(0) {
                    1 => {
                        let start = stack.iter().position(|x| x == v).unwrap_or(0);
                        let mut cycle = stack[start..].to_vec();
                        cycle.push(v.clone());
                        return Some(cycle);
                    }
                    0 => {
                        if let Some(found) = dfs(v, nodes, adj, state, stack) {
                            return Some(found);
                        }
                    }
                    _ => {}
                }
            }
        }
        stack.pop();
        state.insert(u.to_string(), 2);
        None
    }

    for n in nodes {
        if state.get(n).copied().unwrap_or(0) == 0
            && let Some(cycle) = dfs(n, nodes, adj, &mut state, &mut stack)
        {
            return cycle;
        }
    }
    nodes.iter().cloned().collect()
}

fn validate_and_lower_clap_inst(
    track_name: &str,
    c: &ClapInstrumentSpec,
    base_dir: &Path,
    validator: Option<&dyn AssetValidator>,
) -> Result<CanonicalClapInstrument, SchemaError> {
    if c.plugin.trim().is_empty() {
        return Err(SchemaError::validation(format!(
            "{track_name}: clap.plugin must not be empty"
        )));
    }
    let plugin_path = if is_filesystem_plugin_path(&c.plugin) {
        let p = Path::new(&c.plugin);
        let abs = if p.is_absolute() {
            p.to_path_buf()
        } else {
            base_dir.join(p)
        };
        if !abs.exists() {
            return Err(SchemaError::MissingAsset {
                path: abs.display().to_string(),
            });
        }
        Some(std::fs::canonicalize(&abs).unwrap_or(abs))
    } else {
        None
    };

    for (k, v) in &c.macros {
        validate_finite_range(*v, -1.0, 1.0, k)?;
    }
    for (k, p) in &c.params {
        p.validate(-1e6, 1e6, k)?;
    }

    let preset = lower_preset(c.preset.as_ref(), &c.macros, base_dir, true, validator)?;
    Ok(CanonicalClapInstrument {
        plugin: c.plugin.clone(),
        plugin_path,
        preset,
        params: c.params.clone(),
    })
}

fn lower_preset(
    preset: Option<&PresetRef>,
    macros: &BTreeMap<String, f64>,
    base_dir: &Path,
    allow_bipolar: bool,
    validator: Option<&dyn AssetValidator>,
) -> Result<CanonicalPreset, SchemaError> {
    match preset {
        None => {
            if !macros.is_empty() {
                return Err(SchemaError::validation(
                    "`macros` requires a `surge_fxp` preset",
                ));
            }
            Ok(CanonicalPreset::Default)
        }
        Some(PresetRef::SurgeFxp(p)) => {
            let resolved = resolve_asset(base_dir, p)?;
            if let Some(v) = validator {
                v.validate_surge_fxp(&resolved, macros, allow_bipolar)
                    .map_err(|message| SchemaError::AssetError {
                        path: resolved.display().to_string(),
                        message,
                    })?;
            }
            Ok(CanonicalPreset::SurgeFxp {
                path: resolved,
                macros: macros.clone(),
            })
        }
        Some(PresetRef::ClapState(p)) => {
            if !macros.is_empty() {
                return Err(SchemaError::validation(
                    "`macros` applies only to `surge_fxp` presets, not `clap_state`",
                ));
            }
            let resolved = resolve_asset(base_dir, p)?;
            Ok(CanonicalPreset::ClapState { path: resolved })
        }
    }
}

fn resolve_v2_sidechain(
    owner: &NodeId,
    sc: &SidechainSpec,
    track_ids: &BTreeSet<String>,
    bus_ids: &BTreeSet<String>,
) -> Result<CanonicalSidechain, SchemaError> {
    let source = if track_ids.contains(&sc.source) {
        NodeId::Track(sc.source.clone())
    } else if bus_ids.contains(&sc.source) {
        NodeId::Bus(sc.source.clone())
    } else {
        return Err(SchemaError::validation(format!(
            "{}: Unknown sidechain source {:?}",
            owner.display_name(),
            sc.source
        )));
    };
    if &source == owner {
        return Err(SchemaError::validation(format!(
            "{}: self-sidechaining is forbidden; use `compress` with `sc_hp_hz` instead",
            owner.display_name()
        )));
    }
    Ok(CanonicalSidechain {
        source,
        tap: sc.tap,
    })
}

fn lower_v2_fx_list(
    fx_list: &[FxSpec],
    owner: &NodeId,
    track_ids: &BTreeSet<String>,
    bus_ids: &BTreeSet<String>,
    base_dir: &Path,
    validator: Option<&dyn AssetValidator>,
) -> Result<Vec<CanonicalFx>, SchemaError> {
    lower_v2_fx_list_inner(fx_list, owner, track_ids, bus_ids, base_dir, validator, 0)
}

const MAX_CONTAINER_DEPTH: usize = 4;

fn collect_container_sidechain(
    owner: &NodeId,
    container_id: &str,
    lists: &[&[CanonicalFx]],
) -> Result<Option<CanonicalSidechain>, SchemaError> {
    let mut found: Option<CanonicalSidechain> = None;
    for list in lists {
        for fx in *list {
            if fx.bypass {
                continue;
            }
            if let Some(sc) = &fx.sidechain {
                if let Some(existing) = &found {
                    if existing != sc {
                        return Err(SchemaError::validation(format!(
                            "{}: container {container_id:?} cannot mix multiple external sidechain sources ({:?}/{:?} vs {:?}/{:?}); split into separate FX slots or parallel buses",
                            owner.display_name(),
                            existing.source.display_name(),
                            existing.tap,
                            sc.source.display_name(),
                            sc.tap
                        )));
                    }
                } else {
                    found = Some(sc.clone());
                }
            }
        }
    }
    Ok(found)
}

fn lower_v2_fx_list_inner(
    fx_list: &[FxSpec],
    owner: &NodeId,
    track_ids: &BTreeSet<String>,
    bus_ids: &BTreeSet<String>,
    base_dir: &Path,
    validator: Option<&dyn AssetValidator>,
    container_depth: usize,
) -> Result<Vec<CanonicalFx>, SchemaError> {
    let mut out = Vec::with_capacity(fx_list.len());
    let mut seen_ids = BTreeSet::new();

    for (idx, fx) in fx_list.iter().enumerate() {
        let (fx_type, id_opt, bypass, default_wet, wet_opt, sidechain, kind) = match fx {
            FxSpec::Hp {
                id,
                hz,
                q,
                slope_db,
                wet,
                bypass,
            } => {
                hz.validate(10.0, 22_000.0, "hp.hz")?;
                q.validate(0.05, 30.0, "hp.q")?;
                validate_slope(*slope_db)?;
                (
                    "hp",
                    id,
                    *bypass,
                    1.0,
                    wet.as_ref(),
                    None,
                    CanonicalFxKind::Hp {
                        hz: hz.clone(),
                        q: q.clone(),
                        slope_db: *slope_db,
                    },
                )
            }
            FxSpec::Lp {
                id,
                hz,
                q,
                slope_db,
                wet,
                bypass,
            } => {
                hz.validate(10.0, 22_000.0, "lp.hz")?;
                q.validate(0.05, 30.0, "lp.q")?;
                validate_slope(*slope_db)?;
                (
                    "lp",
                    id,
                    *bypass,
                    1.0,
                    wet.as_ref(),
                    None,
                    CanonicalFxKind::Lp {
                        hz: hz.clone(),
                        q: q.clone(),
                        slope_db: *slope_db,
                    },
                )
            }
            FxSpec::Bp {
                id,
                hz,
                q,
                slope_db,
                wet,
                bypass,
            } => {
                hz.validate(10.0, 22_000.0, "bp.hz")?;
                q.validate(0.05, 30.0, "bp.q")?;
                validate_slope(*slope_db)?;
                (
                    "bp",
                    id,
                    *bypass,
                    1.0,
                    wet.as_ref(),
                    None,
                    CanonicalFxKind::Bp {
                        hz: hz.clone(),
                        q: q.clone(),
                        slope_db: *slope_db,
                    },
                )
            }
            FxSpec::Notch {
                id,
                hz,
                q,
                wet,
                bypass,
            } => {
                hz.validate(10.0, 22_000.0, "notch.hz")?;
                q.validate(0.05, 30.0, "notch.q")?;
                (
                    "notch",
                    id,
                    *bypass,
                    1.0,
                    wet.as_ref(),
                    None,
                    CanonicalFxKind::Notch {
                        hz: hz.clone(),
                        q: q.clone(),
                    },
                )
            }
            FxSpec::Bell {
                id,
                hz,
                q,
                db,
                wet,
                bypass,
            } => {
                hz.validate(10.0, 22_000.0, "bell.hz")?;
                q.validate(0.05, 30.0, "bell.q")?;
                db.validate(-96.0, 36.0, "bell.db")?;
                (
                    "bell",
                    id,
                    *bypass,
                    1.0,
                    wet.as_ref(),
                    None,
                    CanonicalFxKind::Bell {
                        hz: hz.clone(),
                        q: q.clone(),
                        db: db.clone(),
                    },
                )
            }
            FxSpec::LowShelf {
                id,
                hz,
                q,
                db,
                wet,
                bypass,
            } => {
                hz.validate(10.0, 22_000.0, "low_shelf.hz")?;
                q.validate(0.05, 30.0, "low_shelf.q")?;
                db.validate(-96.0, 36.0, "low_shelf.db")?;
                (
                    "low_shelf",
                    id,
                    *bypass,
                    1.0,
                    wet.as_ref(),
                    None,
                    CanonicalFxKind::LowShelf {
                        hz: hz.clone(),
                        q: q.clone(),
                        db: db.clone(),
                    },
                )
            }
            FxSpec::HighShelf {
                id,
                hz,
                q,
                db,
                wet,
                bypass,
            } => {
                hz.validate(10.0, 22_000.0, "high_shelf.hz")?;
                q.validate(0.05, 30.0, "high_shelf.q")?;
                db.validate(-96.0, 36.0, "high_shelf.db")?;
                (
                    "high_shelf",
                    id,
                    *bypass,
                    1.0,
                    wet.as_ref(),
                    None,
                    CanonicalFxKind::HighShelf {
                        hz: hz.clone(),
                        q: q.clone(),
                        db: db.clone(),
                    },
                )
            }
            FxSpec::Allpass {
                id,
                hz,
                q,
                wet,
                bypass,
            } => {
                hz.validate(10.0, 22_000.0, "allpass.hz")?;
                q.validate(0.05, 30.0, "allpass.q")?;
                (
                    "allpass",
                    id,
                    *bypass,
                    1.0,
                    wet.as_ref(),
                    None,
                    CanonicalFxKind::Allpass {
                        hz: hz.clone(),
                        q: q.clone(),
                    },
                )
            }
            FxSpec::Eq {
                id,
                bands,
                oversample,
                wet,
                bypass,
            } => {
                if bands.is_empty() {
                    return Err(SchemaError::validation("eq.bands must not be empty"));
                }
                if !matches!(oversample, 1 | 2) {
                    return Err(SchemaError::validation("eq.oversample must be 1 or 2"));
                }
                for b in bands {
                    b.hz.validate(10.0, 22_000.0, "eq.band.hz")?;
                    b.q.validate(0.05, 30.0, "eq.band.q")?;
                    b.db.validate(-96.0, 36.0, "eq.band.db")?;
                    validate_slope(b.slope_db)?;
                }
                (
                    "eq",
                    id,
                    *bypass,
                    1.0,
                    wet.as_ref(),
                    None,
                    CanonicalFxKind::Eq {
                        bands: bands.clone(),
                        oversample: *oversample,
                    },
                )
            }
            FxSpec::DynamicEq {
                id,
                bands,
                key,
                sidechain,
                detector,
                lookahead_ms,
                oversample,
                wet,
                bypass,
            } => {
                if bands.is_empty() || bands.len() > 8 {
                    return Err(SchemaError::validation(
                        "dynamic_eq.bands must contain 1..=8 bands",
                    ));
                }
                if !matches!(oversample, 1 | 2) {
                    return Err(SchemaError::validation(
                        "dynamic_eq.oversample must be 1 or 2",
                    ));
                }
                validate_finite_range(*lookahead_ms, 0.0, 20.0, "dynamic_eq.lookahead_ms")?;
                for b in bands {
                    b.hz.validate(10.0, 22_000.0, "dynamic_eq.band.hz")?;
                    b.q.validate(0.1, 20.0, "dynamic_eq.band.q")?;
                    b.gain_db.validate(-24.0, 24.0, "dynamic_eq.band.gain_db")?;
                    b.threshold_db
                        .validate(-80.0, 12.0, "dynamic_eq.band.threshold_db")?;
                    b.range_db
                        .validate(-24.0, 24.0, "dynamic_eq.band.range_db")?;
                    b.ratio.validate(1.0, 20.0, "dynamic_eq.band.ratio")?;
                    validate_finite_range(b.knee_db, 0.0, 24.0, "dynamic_eq.band.knee_db")?;
                    b.attack_ms
                        .validate(0.5, 500.0, "dynamic_eq.band.attack_ms")?;
                    b.release_ms
                        .validate(5.0, 2000.0, "dynamic_eq.band.release_ms")?;
                    if let Some(sh) = b.sc_hz {
                        validate_finite_range(sh, 10.0, 22_000.0, "dynamic_eq.band.sc_hz")?;
                    }
                    if let Some(sq) = b.sc_q {
                        validate_finite_range(sq, 0.3, 12.0, "dynamic_eq.band.sc_q")?;
                    }
                }
                let sc = match (key, sidechain) {
                    (Some(_), Some(_)) => {
                        return Err(SchemaError::validation(format!(
                            "{}: `dynamic_eq` cannot specify both `key` and `sidechain`",
                            owner.display_name()
                        )));
                    }
                    (Some(k), None) => Some(resolve_v2_sidechain(
                        owner,
                        &SidechainSpec {
                            source: k.clone(),
                            tap: SidechainTap::Dry,
                        },
                        track_ids,
                        bus_ids,
                    )?),
                    (None, Some(s)) => Some(resolve_v2_sidechain(owner, s, track_ids, bus_ids)?),
                    (None, None) => None,
                };
                (
                    "dynamic_eq",
                    id,
                    *bypass,
                    1.0,
                    wet.as_ref(),
                    sc,
                    CanonicalFxKind::DynamicEq {
                        bands: bands.clone(),
                        detector: *detector,
                        lookahead_ms: *lookahead_ms,
                        oversample: *oversample,
                    },
                )
            }
            FxSpec::Sweep {
                id,
                hz,
                q,
                wet,
                bypass,
            } => {
                hz.validate(40.0, 20_500.0, "sweep.hz")?;
                q.validate(0.4, 5.0, "sweep.q")?;
                (
                    "sweep",
                    id,
                    *bypass,
                    1.0,
                    wet.as_ref(),
                    None,
                    CanonicalFxKind::Sweep {
                        hz: hz.clone(),
                        q: q.clone(),
                    },
                )
            }
            FxSpec::Gain {
                id,
                db,
                wet,
                bypass,
            } => {
                db.validate(-120.0, 36.0, "gain.db")?;
                (
                    "gain",
                    id,
                    *bypass,
                    1.0,
                    wet.as_ref(),
                    None,
                    CanonicalFxKind::Gain { db: db.clone() },
                )
            }
            FxSpec::Width {
                id,
                amount,
                wet,
                bypass,
            } => {
                amount.validate(0.0, 3.0, "width.amount")?;
                (
                    "width",
                    id,
                    *bypass,
                    1.0,
                    wet.as_ref(),
                    None,
                    CanonicalFxKind::Width {
                        amount: amount.clone(),
                    },
                )
            }
            FxSpec::Image {
                id,
                hz,
                low,
                high,
                phase,
                wet,
                bypass,
            } => {
                validate_finite_range(*hz, 10.0, 22_000.0, "image.hz")?;
                low.validate(0.0, 3.0, "image.low")?;
                high.validate(0.0, 3.0, "image.high")?;
                (
                    "image",
                    id,
                    *bypass,
                    1.0,
                    wet.as_ref(),
                    None,
                    CanonicalFxKind::Image {
                        hz: *hz,
                        low: low.clone(),
                        high: high.clone(),
                        phase: *phase,
                    },
                )
            }
            FxSpec::DcBlock {
                id,
                hz,
                wet,
                bypass,
            } => {
                validate_finite_range(*hz, 2.0, 120.0, "dc_block.hz")?;
                (
                    "dc_block",
                    id,
                    *bypass,
                    1.0,
                    wet.as_ref(),
                    None,
                    CanonicalFxKind::DcBlock { hz: *hz },
                )
            }
            FxSpec::Saturate {
                id,
                drive,
                trim,
                mode,
                oversample,
                wet,
                bypass,
            } => {
                drive.validate(-24.0, 36.0, "saturate.drive")?;
                trim.validate(-96.0, 24.0, "saturate.trim")?;
                if !matches!(oversample, 1 | 2 | 4) {
                    return Err(SchemaError::validation(
                        "saturate.oversample must be 1, 2, or 4",
                    ));
                }
                (
                    "saturate",
                    id,
                    *bypass,
                    1.0,
                    wet.as_ref(),
                    None,
                    CanonicalFxKind::Saturate {
                        drive: drive.clone(),
                        trim: trim.clone(),
                        mode: *mode,
                        oversample: *oversample,
                    },
                )
            }
            FxSpec::Bitcrush {
                id,
                bits,
                rate_hz,
                wet,
                bypass,
            } => {
                bits.validate(1.0, 24.0, "bitcrush.bits")?;
                rate_hz.validate(200.0, 96_000.0, "bitcrush.rate_hz")?;
                (
                    "bitcrush",
                    id,
                    *bypass,
                    1.0,
                    wet.as_ref(),
                    None,
                    CanonicalFxKind::Bitcrush {
                        bits: bits.clone(),
                        rate_hz: rate_hz.clone(),
                    },
                )
            }
            FxSpec::Ott {
                id,
                low_hz,
                high_hz,
                depth,
                time,
                in_gain_db,
                out_gain_db,
                band_gains_db,
                upward_ratio,
                downward_ratio,
                max_up_db,
                bands,
                wet,
                bypass,
            } => {
                validate_finite_range(*low_hz, 30.0, 4_000.0, "ott.low_hz")?;
                validate_finite_range(*high_hz, *low_hz + 50.0, 16_000.0, "ott.high_hz")?;
                depth.validate(0.0, 1.0, "ott.depth")?;
                validate_finite_range(*time, 0.1, 8.0, "ott.time")?;
                in_gain_db.validate(-24.0, 24.0, "ott.in_gain_db")?;
                out_gain_db.validate(-24.0, 24.0, "ott.out_gain_db")?;
                for g in band_gains_db {
                    validate_finite_range(*g, -24.0, 24.0, "ott.band_gains_db")?;
                }
                validate_finite_range(*upward_ratio, 1.0, 20.0, "ott.upward_ratio")?;
                validate_finite_range(*downward_ratio, 1.0, 50.0, "ott.downward_ratio")?;
                validate_finite_range(*max_up_db, 0.0, 30.0, "ott.max_up_db")?;
                if let Some(bands) = bands {
                    use crate::spec::OttBands;
                    for (i, band) in bands.as_array().into_iter().enumerate() {
                        let name = ["low", "mid", "high"][i];
                        let up = band.up_threshold_db.unwrap_or(OttBands::UP_DB[i]);
                        let down = band.down_threshold_db.unwrap_or(OttBands::DOWN_DB[i]);
                        for (key, value, min, max) in [
                            ("up_threshold_db", Some(up), -60., 0.),
                            ("down_threshold_db", Some(down), -60., 0.),
                            ("attack_ms", band.attack_ms, 0.1, 500.),
                            ("release_ms", band.release_ms, 1., 2000.),
                            ("upward_ratio", band.upward_ratio, 1., 20.),
                            ("downward_ratio", band.downward_ratio, 1., 50.),
                            ("max_up_db", band.max_up_db, 0., 30.),
                        ] {
                            if let Some(value) = value {
                                validate_finite_range(
                                    value,
                                    min,
                                    max,
                                    &format!("ott.bands.{name}.{key}"),
                                )?;
                            }
                        }
                        if up > down {
                            return Err(SchemaError::validation(format!(
                                "ott.bands.{name}: up_threshold_db must not exceed down_threshold_db"
                            )));
                        }
                    }
                }
                (
                    "ott",
                    id,
                    *bypass,
                    1.0,
                    wet.as_ref(),
                    None,
                    CanonicalFxKind::Ott {
                        low_hz: *low_hz,
                        high_hz: *high_hz,
                        depth: depth.clone(),
                        time: *time,
                        in_gain_db: in_gain_db.clone(),
                        out_gain_db: out_gain_db.clone(),
                        band_gains_db: *band_gains_db,
                        upward_ratio: *upward_ratio,
                        downward_ratio: *downward_ratio,
                        max_up_db: *max_up_db,
                        bands: bands.clone(),
                    },
                )
            }
            FxSpec::Transient {
                id,
                attack_db,
                sustain_db,
                speed,
                wet,
                bypass,
            } => {
                attack_db.validate(-24.0, 24.0, "transient.attack_db")?;
                sustain_db.validate(-24.0, 24.0, "transient.sustain_db")?;
                validate_finite_range(*speed, 0.2, 5.0, "transient.speed")?;
                (
                    "transient",
                    id,
                    *bypass,
                    1.0,
                    wet.as_ref(),
                    None,
                    CanonicalFxKind::Transient {
                        attack_db: attack_db.clone(),
                        sustain_db: sustain_db.clone(),
                        speed: *speed,
                    },
                )
            }
            FxSpec::Clipper {
                id,
                ceiling_db,
                drive_db,
                knee_db,
                asymmetry,
                tone_hz,
                oversample,
                wet,
                bypass,
            } => {
                ceiling_db.validate(-36.0, 0.0, "clipper.ceiling_db")?;
                drive_db.validate(-12.0, 36.0, "clipper.drive_db")?;
                validate_finite_range(*knee_db, 0.0, 18.0, "clipper.knee_db")?;
                validate_finite_range(*asymmetry, -0.5, 0.5, "clipper.asymmetry")?;
                validate_finite_range(*tone_hz, 500.0, 22_000.0, "clipper.tone_hz")?;
                if !matches!(oversample, 1 | 2 | 4) {
                    return Err(SchemaError::validation(
                        "clipper.oversample must be 1, 2, or 4",
                    ));
                }
                (
                    "clipper",
                    id,
                    *bypass,
                    1.0,
                    wet.as_ref(),
                    None,
                    CanonicalFxKind::Clipper {
                        ceiling_db: ceiling_db.clone(),
                        drive_db: drive_db.clone(),
                        knee_db: *knee_db,
                        asymmetry: *asymmetry,
                        tone_hz: *tone_hz,
                        oversample: *oversample,
                    },
                )
            }
            FxSpec::Chorus {
                id,
                rate_hz,
                depth_ms,
                delay_ms,
                feedback,
                hp_hz,
                lp_hz,
                width,
                wet,
                bypass,
            } => {
                rate_hz.validate(0.05, 12.0, "chorus.rate_hz")?;
                depth_ms.validate(0.0, 20.0, "chorus.depth_ms")?;
                validate_finite_range(*delay_ms, 1.0, 40.0, "chorus.delay_ms")?;
                feedback.validate(-0.85, 0.85, "chorus.feedback")?;
                validate_finite_range(*hp_hz, 20.0, 12_000.0, "chorus.hp_hz")?;
                validate_finite_range(*lp_hz, 500.0, 22_000.0, "chorus.lp_hz")?;
                if *hp_hz >= *lp_hz {
                    return Err(SchemaError::validation(format!(
                        "chorus.hp_hz ({hp_hz}) must be < chorus.lp_hz ({lp_hz})"
                    )));
                }
                width.validate(0.0, 2.5, "chorus.width")?;
                (
                    "chorus",
                    id,
                    *bypass,
                    1.0,
                    wet.as_ref(),
                    None,
                    CanonicalFxKind::Chorus {
                        rate_hz: rate_hz.clone(),
                        depth_ms: depth_ms.clone(),
                        delay_ms: *delay_ms,
                        feedback: feedback.clone(),
                        hp_hz: *hp_hz,
                        lp_hz: *lp_hz,
                        width: width.clone(),
                    },
                )
            }
            FxSpec::Phaser {
                id,
                stages,
                rate_hz,
                min_hz,
                max_hz,
                feedback,
                stereo_phase,
                wet,
                bypass,
            } => {
                if !(2..=12).contains(stages) {
                    return Err(SchemaError::validation("phaser.stages must be 2..=12"));
                }
                rate_hz.validate(0.02, 20.0, "phaser.rate_hz")?;
                validate_finite_range(*min_hz, 40.0, 12_000.0, "phaser.min_hz")?;
                validate_finite_range(*max_hz, *min_hz + 10.0, 18_000.0, "phaser.max_hz")?;
                feedback.validate(-0.92, 0.92, "phaser.feedback")?;
                validate_finite_range(*stereo_phase, 0.0, 1.0, "phaser.stereo_phase")?;
                (
                    "phaser",
                    id,
                    *bypass,
                    1.0,
                    wet.as_ref(),
                    None,
                    CanonicalFxKind::Phaser {
                        stages: *stages,
                        rate_hz: rate_hz.clone(),
                        min_hz: *min_hz,
                        max_hz: *max_hz,
                        feedback: feedback.clone(),
                        stereo_phase: *stereo_phase,
                    },
                )
            }
            FxSpec::Diffuser {
                id,
                stages,
                low_hz,
                freq_hz,
                spread,
                haas_ms,
                wet,
                bypass,
            } => {
                if !(2..=12).contains(stages) {
                    return Err(SchemaError::validation("diffuser.stages must be 2..=12"));
                }
                validate_finite_range(*low_hz, 20.0, 4_000.0, "diffuser.low_hz")?;
                freq_hz.validate(120.0, 14_000.0, "diffuser.freq_hz")?;
                spread.validate(0.0, 1.0, "diffuser.spread")?;
                validate_finite_range(*haas_ms, 0.0, 12.0, "diffuser.haas_ms")?;
                (
                    "diffuser",
                    id,
                    *bypass,
                    1.0,
                    wet.as_ref(),
                    None,
                    CanonicalFxKind::Diffuser {
                        stages: *stages,
                        low_hz: *low_hz,
                        freq_hz: freq_hz.clone(),
                        spread: spread.clone(),
                        haas_ms: *haas_ms,
                    },
                )
            }
            FxSpec::MultibandDrive {
                id,
                low_hz,
                high_hz,
                drive,
                gain,
                mode,
                oversample,
                wet,
                bypass,
            } => {
                validate_finite_range(*low_hz, 20.0, 10_000.0, "multiband_drive.low_hz")?;
                validate_finite_range(
                    *high_hz,
                    *low_hz + 10.0,
                    20_000.0,
                    "multiband_drive.high_hz",
                )?;
                for d in drive {
                    d.validate(0.05, 32.0, "multiband_drive.drive")?;
                }
                for g in gain {
                    g.validate(0.0, 8.0, "multiband_drive.gain")?;
                }
                if !matches!(oversample, 1 | 2 | 4) {
                    return Err(SchemaError::validation(
                        "multiband_drive.oversample must be 1, 2, or 4",
                    ));
                }
                (
                    "multiband_drive",
                    id,
                    *bypass,
                    1.0,
                    wet.as_ref(),
                    None,
                    CanonicalFxKind::MultibandDrive {
                        low_hz: *low_hz,
                        high_hz: *high_hz,
                        drive: drive.clone(),
                        gain: gain.clone(),
                        mode: *mode,
                        oversample: *oversample,
                    },
                )
            }
            FxSpec::Compress {
                id,
                threshold,
                attack,
                release,
                ratio,
                depth,
                makeup_db,
                knee,
                detector,
                sc_hp_hz,
                lookahead_ms,
                sidechain,
                wet,
                bypass,
            } => {
                validate_dyn_params(
                    threshold,
                    attack,
                    release,
                    ratio,
                    depth,
                    makeup_db,
                    *knee,
                    *sc_hp_hz,
                    *lookahead_ms,
                )?;
                let sc = sidechain
                    .as_ref()
                    .map(|s| resolve_v2_sidechain(owner, s, track_ids, bus_ids))
                    .transpose()?;
                (
                    "compress",
                    id,
                    *bypass,
                    1.0,
                    wet.as_ref(),
                    sc,
                    CanonicalFxKind::Compress {
                        threshold: threshold.clone(),
                        attack: attack.clone(),
                        release: release.clone(),
                        ratio: ratio.clone(),
                        depth: depth.clone(),
                        makeup_db: makeup_db.clone(),
                        knee: *knee,
                        detector: *detector,
                        sc_hp_hz: *sc_hp_hz,
                        lookahead_ms: *lookahead_ms,
                    },
                )
            }
            FxSpec::Duck {
                id,
                key,
                sidechain,
                threshold,
                attack,
                release,
                ratio,
                depth,
                makeup_db,
                knee,
                detector,
                sc_hp_hz,
                lookahead_ms,
                wet,
                bypass,
            } => {
                validate_dyn_params(
                    threshold,
                    attack,
                    release,
                    ratio,
                    depth,
                    makeup_db,
                    *knee,
                    *sc_hp_hz,
                    *lookahead_ms,
                )?;
                let sc_spec = match (key, sidechain) {
                    (Some(k), None) => SidechainSpec {
                        source: k.clone(),
                        tap: SidechainTap::Dry,
                    },
                    (None, Some(s)) => s.clone(),
                    _ => {
                        return Err(SchemaError::validation(format!(
                            "{}: `duck` requires exactly one of `key` or `sidechain`",
                            owner.display_name()
                        )));
                    }
                };
                let sc = resolve_v2_sidechain(owner, &sc_spec, track_ids, bus_ids)?;
                (
                    "duck",
                    id,
                    *bypass,
                    1.0,
                    wet.as_ref(),
                    Some(sc),
                    CanonicalFxKind::Duck {
                        threshold: threshold.clone(),
                        attack: attack.clone(),
                        release: release.clone(),
                        ratio: ratio.clone(),
                        depth: depth.clone(),
                        makeup_db: makeup_db.clone(),
                        knee: *knee,
                        detector: *detector,
                        sc_hp_hz: *sc_hp_hz,
                        lookahead_ms: *lookahead_ms,
                    },
                )
            }
            FxSpec::Limit {
                id,
                ceiling_dbtp,
                drive_db,
                lookahead_ms,
                release_ms,
                true_peak,
                link,
                wet,
                bypass,
            } => {
                ceiling_dbtp.validate(-24.0, 0.0, "limit.ceiling_dbtp")?;
                drive_db.validate(-24.0, 36.0, "limit.drive_db")?;
                validate_finite_range(*lookahead_ms, 0.5, 20.0, "limit.lookahead_ms")?;
                validate_finite_range(*release_ms, 5.0, 2000.0, "limit.release_ms")?;
                (
                    "limit",
                    id,
                    *bypass,
                    1.0,
                    wet.as_ref(),
                    None,
                    CanonicalFxKind::Limit {
                        ceiling_dbtp: ceiling_dbtp.clone(),
                        drive_db: drive_db.clone(),
                        lookahead_ms: *lookahead_ms,
                        release_ms: *release_ms,
                        true_peak: *true_peak,
                        link: *link,
                    },
                )
            }
            FxSpec::Delay {
                id,
                beats,
                ms,
                feedback,
                pingpong,
                damping_hz,
                hp_hz,
                mod_rate_hz,
                mod_depth_ms,
                max_delay_ms,
                wet,
                bypass,
            } => {
                beats.validate(0.01, 64.0, "delay.beats")?;
                if let Some(m) = ms {
                    m.validate(0.5, *max_delay_ms, "delay.ms")?;
                }
                feedback.validate(0.0, 0.98, "delay.feedback")?;
                damping_hz.validate(200.0, 22_000.0, "delay.damping_hz")?;
                hp_hz.validate(10.0, 5000.0, "delay.hp_hz")?;
                mod_rate_hz.validate(0.0, 20.0, "delay.mod_rate_hz")?;
                mod_depth_ms.validate(0.0, 25.0, "delay.mod_depth_ms")?;
                validate_finite_range(*max_delay_ms, 10.0, 20_000.0, "delay.max_delay_ms")?;
                (
                    "delay",
                    id,
                    *bypass,
                    0.18,
                    wet.as_ref(),
                    None,
                    CanonicalFxKind::Delay {
                        beats: beats.clone(),
                        ms: ms.clone(),
                        feedback: feedback.clone(),
                        pingpong: *pingpong,
                        damping_hz: damping_hz.clone(),
                        hp_hz: hp_hz.clone(),
                        mod_rate_hz: mod_rate_hz.clone(),
                        mod_depth_ms: mod_depth_ms.clone(),
                        max_delay_ms: *max_delay_ms,
                    },
                )
            }
            FxSpec::Room {
                id,
                mode,
                seconds,
                pre_delay_ms,
                ir_file,
                hp_hz,
                lp_hz,
                damping_hz,
                width,
                seed,
                wet,
                bypass,
            } => {
                validate_finite_range(*seconds, 0.08, 15.0, "room.seconds")?;
                validate_finite_range(*pre_delay_ms, 0.0, 250.0, "room.pre_delay_ms")?;
                validate_finite_range(*hp_hz, 10.0, 5000.0, "room.hp_hz")?;
                validate_finite_range(*lp_hz, *hp_hz + 50.0, 22_000.0, "room.lp_hz")?;
                damping_hz.validate(200.0, 22_000.0, "room.damping_hz")?;
                width.validate(0.0, 2.0, "room.width")?;
                let resolved_ir = if let Some(ir) = ir_file {
                    let path = resolve_asset(base_dir, ir)?;
                    check_audio_asset(&path, 30.0, validator)?;
                    Some(path)
                } else {
                    None
                };
                (
                    "room",
                    id,
                    *bypass,
                    0.18,
                    wet.as_ref(),
                    None,
                    CanonicalFxKind::Room {
                        mode: *mode,
                        seconds: *seconds,
                        pre_delay_ms: *pre_delay_ms,
                        ir_file: resolved_ir,
                        hp_hz: *hp_hz,
                        lp_hz: *lp_hz,
                        damping_hz: damping_hz.clone(),
                        width: width.clone(),
                        seed: *seed,
                    },
                )
            }
            FxSpec::FxChain { name, .. } => {
                return Err(SchemaError::validation(format!(
                    "{}: unexpanded fx_chain {name:?}",
                    owner.display_name()
                )));
            }
            FxSpec::Parallel {
                id,
                dry_db,
                branches,
                wet,
                bypass,
            } => {
                if container_depth >= MAX_CONTAINER_DEPTH {
                    return Err(SchemaError::validation(format!(
                        "{}: FX container nesting exceeds maximum depth ({MAX_CONTAINER_DEPTH})",
                        owner.display_name()
                    )));
                }
                if branches.is_empty() || branches.len() > 16 {
                    return Err(SchemaError::validation(
                        "parallel.branches must contain 1..=16 branches",
                    ));
                }
                if let Some(d) = dry_db {
                    d.validate(-120.0, 24.0, "parallel.dry_db")?;
                }
                let mut seen_b = BTreeSet::new();
                let mut c_branches = Vec::with_capacity(branches.len());
                for (b_idx, b) in branches.iter().enumerate() {
                    let bid = match &b.id {
                        Some(explicit) => {
                            validate_fx_id(explicit)?;
                            explicit.clone()
                        }
                        None => format!("branch_{b_idx}"),
                    };
                    if !seen_b.insert(bid.to_ascii_lowercase()) {
                        return Err(SchemaError::validation(format!(
                            "{}: duplicate parallel branch id {bid:?}",
                            owner.display_name()
                        )));
                    }
                    b.gain.validate(-120.0, 24.0, "parallel.branch.gain")?;
                    b.pan.validate(-1.0, 1.0, "parallel.branch.pan")?;
                    let lowered_fx = lower_v2_fx_list_inner(
                        &b.fx,
                        owner,
                        track_ids,
                        bus_ids,
                        base_dir,
                        validator,
                        container_depth + 1,
                    )?;
                    c_branches.push(CanonicalFxBranch {
                        id: bid,
                        gain: b.gain.clone(),
                        pan: b.pan.clone(),
                        mute: b.mute,
                        phase_invert: b.phase_invert,
                        fx: lowered_fx,
                    });
                }
                let active_slices: Vec<&[CanonicalFx]> = c_branches
                    .iter()
                    .filter(|b| !b.mute)
                    .map(|b| b.fx.as_slice())
                    .collect();
                let cname = id.as_deref().unwrap_or("parallel");
                let sc = if *bypass {
                    None
                } else {
                    collect_container_sidechain(owner, cname, &active_slices)?
                };
                (
                    "parallel",
                    id,
                    *bypass,
                    1.0,
                    wet.as_ref(),
                    sc,
                    CanonicalFxKind::Parallel {
                        dry_db: dry_db.clone(),
                        branches: c_branches,
                    },
                )
            }
            FxSpec::MultibandSplit {
                id,
                low_hz,
                high_hz,
                low,
                mid,
                high,
                wet,
                bypass,
            } => {
                if container_depth >= MAX_CONTAINER_DEPTH {
                    return Err(SchemaError::validation(format!(
                        "{}: FX container nesting exceeds maximum depth ({MAX_CONTAINER_DEPTH})",
                        owner.display_name()
                    )));
                }
                validate_finite_range(*low_hz, 20.0, 10_000.0, "multiband_split.low_hz")?;
                validate_finite_range(
                    *high_hz,
                    *low_hz + 20.0,
                    20_000.0,
                    "multiband_split.high_hz",
                )?;
                let lower_band = |bname: &str,
                                  band: &crate::spec::MultibandSplitBand|
                 -> Result<CanonicalFxBranch, SchemaError> {
                    band.gain
                        .validate(-120.0, 24.0, &format!("multiband_split.{bname}.gain"))?;
                    band.pan
                        .validate(-1.0, 1.0, &format!("multiband_split.{bname}.pan"))?;
                    let lowered_fx = lower_v2_fx_list_inner(
                        &band.fx,
                        owner,
                        track_ids,
                        bus_ids,
                        base_dir,
                        validator,
                        container_depth + 1,
                    )?;
                    Ok(CanonicalFxBranch {
                        id: bname.to_string(),
                        gain: band.gain.clone(),
                        pan: band.pan.clone(),
                        mute: band.mute,
                        phase_invert: false,
                        fx: lowered_fx,
                    })
                };
                let c_low = lower_band("low", low)?;
                let c_mid = lower_band("mid", mid)?;
                let c_high = lower_band("high", high)?;
                let mut active_slices = Vec::new();
                if !c_low.mute {
                    active_slices.push(c_low.fx.as_slice());
                }
                if !c_mid.mute {
                    active_slices.push(c_mid.fx.as_slice());
                }
                if !c_high.mute {
                    active_slices.push(c_high.fx.as_slice());
                }
                let cname = id.as_deref().unwrap_or("multiband_split");
                let sc = if *bypass {
                    None
                } else {
                    collect_container_sidechain(owner, cname, &active_slices)?
                };
                let internal_wet = wet.clone().unwrap_or(Param::Scalar(1.0));
                internal_wet.validate(0.0, 1.0, "wet")?;
                // Outer CanonicalFx.wet MUST stay Param::Scalar(1.0) so MultibandSplitFx
                // performs phase-matched internal LR4 wet blending (#22 1.3).
                (
                    "multiband_split",
                    id,
                    *bypass,
                    1.0,
                    None,
                    sc,
                    CanonicalFxKind::MultibandSplit {
                        low_hz: *low_hz,
                        high_hz: *high_hz,
                        low: c_low,
                        mid: c_mid,
                        high: c_high,
                        wet: internal_wet,
                    },
                )
            }
            FxSpec::MidSide {
                id,
                mid,
                side,
                wet,
                bypass,
            } => {
                if container_depth >= MAX_CONTAINER_DEPTH {
                    return Err(SchemaError::validation(format!(
                        "{}: FX container nesting exceeds maximum depth ({MAX_CONTAINER_DEPTH})",
                        owner.display_name()
                    )));
                }
                mid.gain.validate(-120.0, 24.0, "mid_side.mid.gain")?;
                side.gain.validate(-120.0, 24.0, "mid_side.side.gain")?;
                let c_mid = CanonicalMidSideChannel {
                    gain: mid.gain.clone(),
                    mute: mid.mute,
                    fx: lower_v2_fx_list_inner(
                        &mid.fx,
                        owner,
                        track_ids,
                        bus_ids,
                        base_dir,
                        validator,
                        container_depth + 1,
                    )?,
                };
                let c_side = CanonicalMidSideChannel {
                    gain: side.gain.clone(),
                    mute: side.mute,
                    fx: lower_v2_fx_list_inner(
                        &side.fx,
                        owner,
                        track_ids,
                        bus_ids,
                        base_dir,
                        validator,
                        container_depth + 1,
                    )?,
                };
                let mut active_slices = Vec::new();
                if !c_mid.mute {
                    active_slices.push(c_mid.fx.as_slice());
                }
                if !c_side.mute {
                    active_slices.push(c_side.fx.as_slice());
                }
                let cname = id.as_deref().unwrap_or("mid_side");
                let sc = if *bypass {
                    None
                } else {
                    collect_container_sidechain(owner, cname, &active_slices)?
                };
                (
                    "mid_side",
                    id,
                    *bypass,
                    1.0,
                    wet.as_ref(),
                    sc,
                    CanonicalFxKind::MidSide {
                        mid: c_mid,
                        side: c_side,
                    },
                )
            }
            FxSpec::Clap(c) => {
                if container_depth > 0 {
                    return Err(SchemaError::validation(
                        "CLAP FX is not supported inside parallel/multiband_split/mid_side containers; use a parallel bus instead",
                    ));
                }
                let (sc, kind) = lower_clap_fx(c, owner, track_ids, bus_ids, base_dir, validator)?;
                return_or_push_clap(&mut out, &mut seen_ids, idx, c, sc, kind)?;
                continue;
            }
        };

        let resolved_id = match id_opt {
            Some(explicit) => {
                validate_fx_id(explicit)?;
                explicit.clone()
            }
            None => format!("{fx_type}_{idx}"),
        };
        if !seen_ids.insert(resolved_id.to_ascii_lowercase()) {
            return Err(SchemaError::validation(format!(
                "{}: Duplicate FX id {resolved_id:?}",
                owner.display_name()
            )));
        }

        let wet = wet_opt.cloned().unwrap_or(Param::Scalar(default_wet));
        wet.validate(0.0, 1.0, "wet")?;
        out.push(CanonicalFx {
            id: resolved_id,
            fx_type: fx_type.to_string(),
            bypass,
            wet,
            sidechain,
            kind,
        });
    }

    Ok(out)
}

fn lower_clap_fx(
    c: &ClapFxSpec,
    owner: &NodeId,
    track_ids: &BTreeSet<String>,
    bus_ids: &BTreeSet<String>,
    base_dir: &Path,
    validator: Option<&dyn AssetValidator>,
) -> Result<(Option<CanonicalSidechain>, CanonicalFxKind), SchemaError> {
    if c.plugin.trim().is_empty() {
        return Err(SchemaError::validation(format!(
            "{}: clap FX plugin must not be empty",
            owner.display_name()
        )));
    }
    let plugin_path = if is_filesystem_plugin_path(&c.plugin) {
        let p = Path::new(&c.plugin);
        let abs = if p.is_absolute() {
            p.to_path_buf()
        } else {
            base_dir.join(p)
        };
        if !abs.exists() {
            return Err(SchemaError::MissingAsset {
                path: abs.display().to_string(),
            });
        }
        Some(std::fs::canonicalize(&abs).unwrap_or(abs))
    } else {
        None
    };
    for (k, v) in &c.macros {
        validate_finite_range(*v, -1.0, 1.0, k)?;
    }
    for (k, p) in &c.params {
        p.validate(-1e6, 1e6, k)?;
    }
    c.wet.validate(0.0, 1.0, "clap.wet")?;
    let preset = lower_preset(c.preset.as_ref(), &c.macros, base_dir, true, validator)?;
    let sc = c
        .sidechain
        .as_ref()
        .map(|s| resolve_v2_sidechain(owner, s, track_ids, bus_ids))
        .transpose()?;
    Ok((
        sc,
        CanonicalFxKind::Clap {
            plugin: c.plugin.clone(),
            plugin_path,
            preset,
            params: c.params.clone(),
        },
    ))
}

fn return_or_push_clap(
    out: &mut Vec<CanonicalFx>,
    seen_ids: &mut BTreeSet<String>,
    idx: usize,
    c: &ClapFxSpec,
    sidechain: Option<CanonicalSidechain>,
    kind: CanonicalFxKind,
) -> Result<(), SchemaError> {
    let resolved_id = match &c.id {
        Some(explicit) => {
            validate_fx_id(explicit)?;
            explicit.clone()
        }
        None => format!("clap_{idx}"),
    };
    if !seen_ids.insert(resolved_id.to_ascii_lowercase()) {
        return Err(SchemaError::validation(format!(
            "Duplicate FX id {resolved_id:?}"
        )));
    }
    out.push(CanonicalFx {
        id: resolved_id,
        fx_type: "clap".to_string(),
        bypass: c.bypass,
        wet: c.wet.clone(),
        sidechain,
        kind,
    });
    Ok(())
}

fn validate_slope(slope_db: u8) -> Result<(), SchemaError> {
    if !matches!(slope_db, 12 | 24 | 36 | 48) {
        return Err(SchemaError::validation(format!(
            "slope_db must be 12, 24, 36, or 48, got {slope_db}"
        )));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn validate_dyn_params(
    threshold: &Param,
    attack: &Param,
    release: &Param,
    ratio: &Param,
    depth: &Param,
    makeup_db: &Param,
    knee: f64,
    sc_hp_hz: Option<f64>,
    lookahead_ms: f64,
) -> Result<(), SchemaError> {
    threshold.validate(-100.0, 12.0, "threshold")?;
    attack.validate(0.1, 1000.0, "attack")?;
    release.validate(0.1, 5000.0, "release")?;
    ratio.validate(1.0, 100.0, "ratio")?;
    depth.validate(0.0, 96.0, "depth")?;
    makeup_db.validate(-24.0, 36.0, "makeup_db")?;
    validate_finite_range(knee, 0.0, 24.0, "knee")?;
    if let Some(hp) = sc_hp_hz {
        validate_finite_range(hp, 10.0, 5000.0, "sc_hp_hz")?;
    }
    validate_finite_range(lookahead_ms, 0.0, 20.0, "lookahead_ms")?;
    Ok(())
}

fn note_order(a: &CanonicalNoteEvent, b: &CanonicalNoteEvent) -> std::cmp::Ordering {
    a.beat
        .total_cmp(&b.beat)
        .then_with(|| a.key.cmp(&b.key))
        .then_with(|| a.duration_beats.total_cmp(&b.duration_beats))
}

fn sort_notes(notes: &mut [CanonicalNoteEvent]) {
    notes.sort_by(note_order);
}

// ---------------------------------------------------------------------------
// Global Audio + Sidechain DAG Builder & Kahn Cycle Detector
// ---------------------------------------------------------------------------

fn build_and_validate_dag(
    tracks: &BTreeMap<String, CanonicalTrack>,
    buses: &BTreeMap<String, CanonicalBus>,
    master: &CanonicalMaster,
) -> Result<DagTopology, SchemaError> {
    let mut all_nodes: Vec<NodeId> = Vec::with_capacity(tracks.len() + buses.len() + 1);
    for id in tracks.keys() {
        all_nodes.push(NodeId::Track(id.clone()));
    }
    for id in buses.keys() {
        all_nodes.push(NodeId::Bus(id.clone()));
    }
    all_nodes.push(NodeId::Master);

    let mut audio_edges: Vec<AudioEdge> = Vec::new();
    let mut sidechain_edges: Vec<SidechainEdge> = Vec::new();

    for t in tracks.values() {
        let from = NodeId::Track(t.id.clone());
        if let Some(target) = &t.output {
            audio_edges.push(AudioEdge {
                from: from.clone(),
                from_tap: TapKind::PostFader,
                to: target.clone(),
                kind: AudioEdgeKind::MainRoute,
                send_gain: None,
            });
        }
        for send in t.sends.values() {
            audio_edges.push(AudioEdge {
                from: from.clone(),
                from_tap: send.tap_kind(),
                to: send.target.clone(),
                kind: AudioEdgeKind::Send,
                send_gain: Some(send.gain.clone()),
            });
        }
        for (fx_idx, fx) in t.fx.iter().enumerate() {
            if let Some(sc) = &fx.sidechain {
                sidechain_edges.push(SidechainEdge {
                    from: sc.source.clone(),
                    from_tap: sc.tap_kind(),
                    to: from.clone(),
                    fx_index: fx_idx,
                });
            }
        }
    }

    for b in buses.values() {
        let from = NodeId::Bus(b.id.clone());
        if let Some(target) = &b.output {
            audio_edges.push(AudioEdge {
                from: from.clone(),
                from_tap: TapKind::PostFader,
                to: target.clone(),
                kind: AudioEdgeKind::MainRoute,
                send_gain: None,
            });
        }
        for send in b.sends.values() {
            audio_edges.push(AudioEdge {
                from: from.clone(),
                from_tap: send.tap_kind(),
                to: send.target.clone(),
                kind: AudioEdgeKind::Send,
                send_gain: Some(send.gain.clone()),
            });
        }
        for (fx_idx, fx) in b.fx.iter().enumerate() {
            if let Some(sc) = &fx.sidechain {
                sidechain_edges.push(SidechainEdge {
                    from: sc.source.clone(),
                    from_tap: sc.tap_kind(),
                    to: from.clone(),
                    fx_index: fx_idx,
                });
            }
        }
    }

    for (fx_idx, fx) in master.fx.iter().enumerate() {
        if let Some(sc) = &fx.sidechain {
            sidechain_edges.push(SidechainEdge {
                from: sc.source.clone(),
                from_tap: sc.tap_kind(),
                to: NodeId::Master,
                fx_index: fx_idx,
            });
        }
    }

    // Deduplicated directed node-level edges for Kahn topological leveling
    let mut adj: BTreeMap<NodeId, BTreeSet<NodeId>> = all_nodes
        .iter()
        .map(|n| (n.clone(), BTreeSet::new()))
        .collect();
    let mut in_deg: BTreeMap<NodeId, usize> = all_nodes.iter().map(|n| (n.clone(), 0)).collect();

    let mut add_edge = |u: &NodeId, v: &NodeId| {
        if adj.entry(u.clone()).or_default().insert(v.clone()) {
            *in_deg.entry(v.clone()).or_default() += 1;
        }
    };
    for e in &audio_edges {
        add_edge(&e.from, &e.to);
    }
    for e in &sidechain_edges {
        add_edge(&e.from, &e.to);
    }

    let mut current: Vec<NodeId> = in_deg
        .iter()
        .filter(|&(_, &d)| d == 0)
        .map(|(k, _)| k.clone())
        .collect();
    current.sort();

    let mut levels: Vec<Vec<NodeId>> = Vec::new();
    let mut topo_order: Vec<NodeId> = Vec::with_capacity(all_nodes.len());

    while !current.is_empty() {
        let mut next_level = Vec::new();
        for u in &current {
            topo_order.push(u.clone());
            if let Some(nbrs) = adj.get(u) {
                for v in nbrs {
                    let d = in_deg.get_mut(v).unwrap();
                    *d -= 1;
                    if *d == 0 {
                        next_level.push(v.clone());
                    }
                }
            }
        }
        levels.push(current);
        next_level.sort();
        current = next_level;
    }

    if topo_order.len() != all_nodes.len() {
        let rem_str: BTreeSet<String> = in_deg
            .iter()
            .filter(|&(_, &d)| d > 0)
            .map(|(k, _)| k.display_name().to_string())
            .collect();
        let adj_str: BTreeMap<String, Vec<String>> = adj
            .iter()
            .map(|(k, vs)| {
                (
                    k.display_name().to_string(),
                    vs.iter().map(|v| v.display_name().to_string()).collect(),
                )
            })
            .collect();
        let path = find_cycle_path(&rem_str, &adj_str);
        return Err(SchemaError::CycleDetected { path });
    }

    Ok(DagTopology {
        topo_order,
        levels,
        audio_edges,
        sidechain_edges,
    })
}

// ---------------------------------------------------------------------------
// Composable fx_chains Expansion & Native Macros Resolution (Phase 2)
// ---------------------------------------------------------------------------

const MAX_FX_CHAIN_DEPTH: usize = 8;

fn fx_spec_type_name(fx: &FxSpec) -> &'static str {
    match fx {
        FxSpec::Hp { .. } => "hp",
        FxSpec::Lp { .. } => "lp",
        FxSpec::Bp { .. } => "bp",
        FxSpec::Notch { .. } => "notch",
        FxSpec::Bell { .. } => "bell",
        FxSpec::LowShelf { .. } => "low_shelf",
        FxSpec::HighShelf { .. } => "high_shelf",
        FxSpec::Allpass { .. } => "allpass",
        FxSpec::Eq { .. } => "eq",
        FxSpec::DynamicEq { .. } => "dynamic_eq",
        FxSpec::Sweep { .. } => "sweep",
        FxSpec::Gain { .. } => "gain",
        FxSpec::Width { .. } => "width",
        FxSpec::Image { .. } => "image",
        FxSpec::DcBlock { .. } => "dc_block",
        FxSpec::Saturate { .. } => "saturate",
        FxSpec::Bitcrush { .. } => "bitcrush",
        FxSpec::Ott { .. } => "ott",
        FxSpec::Transient { .. } => "transient",
        FxSpec::Clipper { .. } => "clipper",
        FxSpec::Chorus { .. } => "chorus",
        FxSpec::Phaser { .. } => "phaser",
        FxSpec::Diffuser { .. } => "diffuser",
        FxSpec::MultibandDrive { .. } => "multiband_drive",
        FxSpec::Compress { .. } => "compress",
        FxSpec::Duck { .. } => "duck",
        FxSpec::Limit { .. } => "limit",
        FxSpec::Delay { .. } => "delay",
        FxSpec::Room { .. } => "room",
        FxSpec::FxChain { .. } => "fx_chain",
        FxSpec::Parallel { .. } => "parallel",
        FxSpec::MultibandSplit { .. } => "multiband_split",
        FxSpec::MidSide { .. } => "mid_side",
        FxSpec::Clap(_) => "clap",
    }
}

fn fx_spec_id(fx: &FxSpec) -> Option<&str> {
    match fx {
        FxSpec::Hp { id, .. }
        | FxSpec::Lp { id, .. }
        | FxSpec::Bp { id, .. }
        | FxSpec::Notch { id, .. }
        | FxSpec::Bell { id, .. }
        | FxSpec::LowShelf { id, .. }
        | FxSpec::HighShelf { id, .. }
        | FxSpec::Allpass { id, .. }
        | FxSpec::Eq { id, .. }
        | FxSpec::DynamicEq { id, .. }
        | FxSpec::Sweep { id, .. }
        | FxSpec::Gain { id, .. }
        | FxSpec::Width { id, .. }
        | FxSpec::Image { id, .. }
        | FxSpec::DcBlock { id, .. }
        | FxSpec::Saturate { id, .. }
        | FxSpec::Bitcrush { id, .. }
        | FxSpec::Ott { id, .. }
        | FxSpec::Transient { id, .. }
        | FxSpec::Clipper { id, .. }
        | FxSpec::Chorus { id, .. }
        | FxSpec::Phaser { id, .. }
        | FxSpec::Diffuser { id, .. }
        | FxSpec::MultibandDrive { id, .. }
        | FxSpec::Compress { id, .. }
        | FxSpec::Duck { id, .. }
        | FxSpec::Limit { id, .. }
        | FxSpec::Delay { id, .. }
        | FxSpec::Room { id, .. }
        | FxSpec::FxChain { id, .. }
        | FxSpec::Parallel { id, .. }
        | FxSpec::MultibandSplit { id, .. }
        | FxSpec::MidSide { id, .. } => id.as_deref(),
        FxSpec::Clap(c) => c.id.as_deref(),
    }
}

fn fx_spec_id_mut(fx: &mut FxSpec) -> &mut Option<String> {
    match fx {
        FxSpec::Hp { id, .. }
        | FxSpec::Lp { id, .. }
        | FxSpec::Bp { id, .. }
        | FxSpec::Notch { id, .. }
        | FxSpec::Bell { id, .. }
        | FxSpec::LowShelf { id, .. }
        | FxSpec::HighShelf { id, .. }
        | FxSpec::Allpass { id, .. }
        | FxSpec::Eq { id, .. }
        | FxSpec::DynamicEq { id, .. }
        | FxSpec::Sweep { id, .. }
        | FxSpec::Gain { id, .. }
        | FxSpec::Width { id, .. }
        | FxSpec::Image { id, .. }
        | FxSpec::DcBlock { id, .. }
        | FxSpec::Saturate { id, .. }
        | FxSpec::Bitcrush { id, .. }
        | FxSpec::Ott { id, .. }
        | FxSpec::Transient { id, .. }
        | FxSpec::Clipper { id, .. }
        | FxSpec::Chorus { id, .. }
        | FxSpec::Phaser { id, .. }
        | FxSpec::Diffuser { id, .. }
        | FxSpec::MultibandDrive { id, .. }
        | FxSpec::Compress { id, .. }
        | FxSpec::Duck { id, .. }
        | FxSpec::Limit { id, .. }
        | FxSpec::Delay { id, .. }
        | FxSpec::Room { id, .. }
        | FxSpec::FxChain { id, .. }
        | FxSpec::Parallel { id, .. }
        | FxSpec::MultibandSplit { id, .. }
        | FxSpec::MidSide { id, .. } => id,
        FxSpec::Clap(c) => &mut c.id,
    }
}

fn set_fx_spec_bypass(fx: &mut FxSpec, val: bool) {
    match fx {
        FxSpec::Hp { bypass, .. }
        | FxSpec::Lp { bypass, .. }
        | FxSpec::Bp { bypass, .. }
        | FxSpec::Notch { bypass, .. }
        | FxSpec::Bell { bypass, .. }
        | FxSpec::LowShelf { bypass, .. }
        | FxSpec::HighShelf { bypass, .. }
        | FxSpec::Allpass { bypass, .. }
        | FxSpec::Eq { bypass, .. }
        | FxSpec::DynamicEq { bypass, .. }
        | FxSpec::Sweep { bypass, .. }
        | FxSpec::Gain { bypass, .. }
        | FxSpec::Width { bypass, .. }
        | FxSpec::Image { bypass, .. }
        | FxSpec::DcBlock { bypass, .. }
        | FxSpec::Saturate { bypass, .. }
        | FxSpec::Bitcrush { bypass, .. }
        | FxSpec::Ott { bypass, .. }
        | FxSpec::Transient { bypass, .. }
        | FxSpec::Clipper { bypass, .. }
        | FxSpec::Chorus { bypass, .. }
        | FxSpec::Phaser { bypass, .. }
        | FxSpec::Diffuser { bypass, .. }
        | FxSpec::MultibandDrive { bypass, .. }
        | FxSpec::Compress { bypass, .. }
        | FxSpec::Duck { bypass, .. }
        | FxSpec::Limit { bypass, .. }
        | FxSpec::Delay { bypass, .. }
        | FxSpec::Room { bypass, .. }
        | FxSpec::FxChain { bypass, .. }
        | FxSpec::Parallel { bypass, .. }
        | FxSpec::MultibandSplit { bypass, .. }
        | FxSpec::MidSide { bypass, .. } => *bypass = val,
        FxSpec::Clap(c) => c.bypass = val,
    }
}

fn collect_fx_chain_refs(fx_list: &[FxSpec], out: &mut Vec<String>) {
    for fx in fx_list {
        match fx {
            FxSpec::FxChain { name, .. } => out.push(name.clone()),
            FxSpec::Parallel { branches, .. } => {
                for b in branches {
                    collect_fx_chain_refs(&b.fx, out);
                }
            }
            FxSpec::MultibandSplit { low, mid, high, .. } => {
                collect_fx_chain_refs(&low.fx, out);
                collect_fx_chain_refs(&mid.fx, out);
                collect_fx_chain_refs(&high.fx, out);
            }
            FxSpec::MidSide { mid, side, .. } => {
                collect_fx_chain_refs(&mid.fx, out);
                collect_fx_chain_refs(&side.fx, out);
            }
            _ => {}
        }
    }
}

fn validate_fx_chains(fx_chains: &BTreeMap<String, FxChainSpec>) -> Result<(), SchemaError> {
    let mut deps_map: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (chain_id, chain) in fx_chains {
        validate_entity_id(chain_id, "fx_chain")?;
        if chain.fx.is_empty() {
            return Err(SchemaError::validation(format!(
                "fx_chain {chain_id:?}: fx list must not be empty"
            )));
        }
        for (pname, targets) in &chain.params {
            validate_entity_id(pname, "fx_chain param")?;
            match targets {
                ParamTargets::Single(t) if t.trim().is_empty() => {
                    return Err(SchemaError::validation(format!(
                        "fx_chain {chain_id:?}: param {pname:?} target path must not be empty"
                    )));
                }
                ParamTargets::Multiple(list)
                    if list.is_empty() || list.iter().any(|t| t.trim().is_empty()) =>
                {
                    return Err(SchemaError::validation(format!(
                        "fx_chain {chain_id:?}: param {pname:?} targets must be non-empty"
                    )));
                }
                _ => {}
            }
        }
        let mut refs = Vec::new();
        collect_fx_chain_refs(&chain.fx, &mut refs);
        for r in &refs {
            if !fx_chains.contains_key(r) {
                return Err(SchemaError::validation(format!(
                    "fx_chain {chain_id:?}: references unknown fx_chain {r:?}"
                )));
            }
        }
        deps_map.insert(chain_id.clone(), refs);
    }
    check_string_dag_acyclic(&deps_map)
}

fn resolve_fx_array_index(arr: &[serde_json::Value], seg: &str) -> Option<(usize, String)> {
    if let Ok(idx) = seg.parse::<usize>()
        && let Some(item) = arr.get(idx)
    {
        let resolved = item
            .get("id")
            .and_then(|v| v.as_str())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| {
                let ty = item.get("type").and_then(|v| v.as_str()).unwrap_or("fx");
                format!("{ty}_{idx}")
            });
        return Some((idx, resolved));
    }
    for (i, item) in arr.iter().enumerate() {
        let explicit = item.get("id").and_then(|v| v.as_str());
        let ty = item.get("type").and_then(|v| v.as_str()).unwrap_or("fx");
        let default_id = format!("{ty}_{i}");
        if explicit == Some(seg) || (explicit.is_none() && default_id == seg) {
            return Some((i, seg.to_owned()));
        }
    }
    None
}

fn resolve_branch_array_index(arr: &[serde_json::Value], seg: &str) -> Option<(usize, String)> {
    if let Ok(idx) = seg.parse::<usize>()
        && let Some(item) = arr.get(idx)
    {
        let resolved = item
            .get("id")
            .and_then(|v| v.as_str())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| format!("branch_{idx}"));
        return Some((idx, resolved));
    }
    for (i, item) in arr.iter().enumerate() {
        let explicit = item.get("id").and_then(|v| v.as_str());
        let default_id = format!("branch_{i}");
        if explicit == Some(seg) || (explicit.is_none() && default_id == seg) {
            return Some((i, seg.to_owned()));
        }
    }
    None
}

fn resolve_pad_array_index(arr: &[serde_json::Value], seg: &str) -> Option<(usize, String)> {
    if let Ok(idx) = seg.parse::<usize>()
        && idx < arr.len()
    {
        return Some((idx, idx.to_string()));
    }
    for (i, item) in arr.iter().enumerate() {
        if item.get("name").and_then(|v| v.as_str()) == Some(seg) {
            return Some((i, i.to_string()));
        }
    }
    None
}

/// Splices a `serde_json::Value` into a dot-separated path on either a Track/Bus/Master JSON
/// object or an FX-array root (`fx_array_root = true`), returning the canonicalized path string
/// for `MACRO_TARGET_CONFLICT` detection.
fn splice_json_path(
    root: &mut serde_json::Value,
    path: &str,
    replacement: serde_json::Value,
    fx_array_root: bool,
    context: &str,
) -> Result<String, SchemaError> {
    let segs: Vec<&str> = path.split('.').collect();
    if segs.is_empty() || segs.iter().any(|s| s.is_empty()) {
        return Err(SchemaError::validation(format!(
            "{context}: invalid target path {path:?}"
        )));
    }

    let mut cur = root;
    let mut canon_parts: Vec<String> = Vec::with_capacity(segs.len() + 1);
    let mut start_idx = 0usize;

    if fx_array_root {
        let arr = cur.as_array_mut().ok_or_else(|| {
            SchemaError::validation(format!("{context}: expected FX array for {path:?}"))
        })?;
        let (idx, resolved) = resolve_fx_array_index(arr, segs[0]).ok_or_else(|| {
            SchemaError::validation(format!(
                "{context}: target {path:?} references unknown FX slot {:?}",
                segs[0]
            ))
        })?;
        if segs.len() < 2 {
            return Err(SchemaError::validation(format!(
                "{context}: target {path:?} must specify a field inside FX slot {resolved:?}"
            )));
        }
        cur = &mut arr[idx];
        canon_parts.push(resolved);
        start_idx = 1;
    }

    let mut i = start_idx;
    while i < segs.len() {
        let seg = segs[i];
        let is_last = i + 1 == segs.len();

        // Special-case `sends.<bus>` and `sends.<bus>.gain`
        if !fx_array_root && i == 0 && seg == "sends" {
            let sends_obj = cur
                .get_mut("sends")
                .and_then(serde_json::Value::as_object_mut)
                .ok_or_else(|| {
                    SchemaError::validation(format!("{context}: target {path:?} has no `sends`"))
                })?;
            let bus_name = *segs.get(1).ok_or_else(|| {
                SchemaError::validation(format!("{context}: target {path:?} missing send bus name"))
            })?;
            let entry = sends_obj.get_mut(bus_name).ok_or_else(|| {
                SchemaError::validation(format!(
                    "{context}: target {path:?} references unknown send bus {bus_name:?}"
                ))
            })?;
            let valid_tail = segs.len() == 2 || (segs.len() == 3 && segs[2] == "gain");
            if !valid_tail {
                return Err(SchemaError::validation(format!(
                    "{context}: unsupported send target {path:?} (expected `sends.<bus>` or `sends.<bus>.gain`)"
                )));
            }
            if let Some(detail) = entry.as_object_mut()
                && detail.contains_key("gain")
            {
                detail.insert("gain".to_string(), replacement);
            } else {
                *entry = replacement;
            }
            return Ok(format!("sends.{bus_name}.gain"));
        }

        // Special-case `clap.params.<param_name>` (param names may contain spaces or dots)
        if !fx_array_root && i == 0 && seg == "clap" && segs.get(1) == Some(&"params") {
            if segs.len() < 3 {
                return Err(SchemaError::validation(format!(
                    "{context}: target {path:?} missing CLAP parameter name"
                )));
            }
            let param_key = segs[2..].join(".");
            let clap_obj = cur
                .get_mut("clap")
                .and_then(serde_json::Value::as_object_mut)
                .ok_or_else(|| {
                    SchemaError::validation(format!(
                        "{context}: target {path:?} requires a `clap` instrument"
                    ))
                })?;
            let params_val = clap_obj
                .entry("params")
                .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
            let params_obj = params_val.as_object_mut().ok_or_else(|| {
                SchemaError::validation(format!("{context}: clap.params is not an object"))
            })?;
            params_obj.insert(param_key.clone(), replacement);
            return Ok(format!("clap.params.{param_key}"));
        }

        // Special-case `fx.<slot_id_or_idx>`
        if seg == "fx" && !is_last {
            let arr = cur
                .get_mut("fx")
                .and_then(serde_json::Value::as_array_mut)
                .ok_or_else(|| {
                    SchemaError::validation(format!("{context}: target {path:?} has no `fx` list"))
                })?;
            let next_seg = segs[i + 1];
            let (idx, resolved) = resolve_fx_array_index(arr, next_seg).ok_or_else(|| {
                SchemaError::validation(format!(
                    "{context}: target {path:?} references unknown FX slot {next_seg:?}"
                ))
            })?;
            if i + 2 >= segs.len() {
                return Err(SchemaError::validation(format!(
                    "{context}: target {path:?} must specify a field on FX slot {resolved:?}"
                )));
            }
            cur = &mut arr[idx];
            canon_parts.push("fx".to_string());
            canon_parts.push(resolved);
            i += 2;
            continue;
        }

        // Special-case `branches.<branch_id_or_idx>` inside `parallel`
        if seg == "branches" && !is_last {
            let arr = cur
                .get_mut("branches")
                .and_then(serde_json::Value::as_array_mut)
                .ok_or_else(|| {
                    SchemaError::validation(format!(
                        "{context}: target {path:?} has no `branches` list"
                    ))
                })?;
            let next_seg = segs[i + 1];
            let (idx, resolved) = resolve_branch_array_index(arr, next_seg).ok_or_else(|| {
                SchemaError::validation(format!(
                    "{context}: target {path:?} references unknown branch {next_seg:?}"
                ))
            })?;
            if i + 2 >= segs.len() {
                return Err(SchemaError::validation(format!(
                    "{context}: target {path:?} must specify a field on branch {resolved:?}"
                )));
            }
            cur = &mut arr[idx];
            canon_parts.push("branches".to_string());
            canon_parts.push(resolved);
            i += 2;
            continue;
        }

        // Special-case `pads.<pad_name_or_idx>` inside `drum_rack`
        if seg == "pads" && !is_last {
            let arr = cur
                .get_mut("pads")
                .and_then(serde_json::Value::as_array_mut)
                .ok_or_else(|| {
                    SchemaError::validation(format!(
                        "{context}: target {path:?} has no `pads` list"
                    ))
                })?;
            let next_seg = segs[i + 1];
            let (idx, resolved) = resolve_pad_array_index(arr, next_seg).ok_or_else(|| {
                SchemaError::validation(format!(
                    "{context}: target {path:?} references unknown drum_rack pad {next_seg:?}"
                ))
            })?;
            if i + 2 >= segs.len() {
                return Err(SchemaError::validation(format!(
                    "{context}: target {path:?} must specify a field on pad {next_seg:?}"
                )));
            }
            cur = &mut arr[idx];
            canon_parts.push("pads".to_string());
            canon_parts.push(resolved);
            i += 2;
            continue;
        }

        // Special-case CLAP FX / nested fx_chain `params.<key>` inside an FX slot
        if seg == "params"
            && !is_last
            && matches!(
                cur.get("type").and_then(serde_json::Value::as_str),
                Some("clap" | "fx_chain")
            )
        {
            let param_key = segs[i + 1..].join(".");
            let obj = cur.as_object_mut().ok_or_else(|| {
                SchemaError::validation(format!("{context}: expected object at {path:?}"))
            })?;
            let params_val = obj
                .entry("params")
                .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
            let params_obj = params_val.as_object_mut().ok_or_else(|| {
                SchemaError::validation(format!("{context}: FX params is not an object"))
            })?;
            params_obj.insert(param_key.clone(), replacement);
            canon_parts.push("params".to_string());
            canon_parts.push(param_key);
            return Ok(canon_parts.join("."));
        }

        if is_last {
            match cur {
                serde_json::Value::Object(map) => {
                    map.insert(seg.to_string(), replacement);
                    canon_parts.push(seg.to_string());
                    return Ok(canon_parts.join("."));
                }
                serde_json::Value::Array(arr) => {
                    let idx: usize = seg.parse().map_err(|_| {
                        SchemaError::validation(format!(
                            "{context}: expected array index at segment {seg:?} of {path:?}"
                        ))
                    })?;
                    let slot = arr.get_mut(idx).ok_or_else(|| {
                        SchemaError::validation(format!(
                            "{context}: array index {idx} out of bounds in {path:?}"
                        ))
                    })?;
                    *slot = replacement;
                    canon_parts.push(idx.to_string());
                    return Ok(canon_parts.join("."));
                }
                _ => {
                    return Err(SchemaError::validation(format!(
                        "{context}: cannot index into scalar at segment {seg:?} of {path:?}"
                    )));
                }
            }
        } else {
            match cur {
                serde_json::Value::Object(map) => {
                    cur = map.get_mut(seg).ok_or_else(|| {
                        SchemaError::validation(format!(
                            "{context}: missing field {seg:?} in target {path:?}"
                        ))
                    })?;
                    canon_parts.push(seg.to_string());
                }
                serde_json::Value::Array(arr) => {
                    let idx: usize = seg.parse().map_err(|_| {
                        SchemaError::validation(format!(
                            "{context}: expected array index at segment {seg:?} of {path:?}"
                        ))
                    })?;
                    cur = arr.get_mut(idx).ok_or_else(|| {
                        SchemaError::validation(format!(
                            "{context}: array index {idx} out of bounds in {path:?}"
                        ))
                    })?;
                    canon_parts.push(idx.to_string());
                }
                _ => {
                    return Err(SchemaError::validation(format!(
                        "{context}: cannot traverse scalar at segment {seg:?} of {path:?}"
                    )));
                }
            }
            i += 1;
        }
    }

    Err(SchemaError::validation(format!(
        "{context}: failed to resolve target path {path:?}"
    )))
}

fn expand_fx_list(
    owner: &str,
    fx_list: &[FxSpec],
    fx_chains: &BTreeMap<String, FxChainSpec>,
    stack: &mut Vec<String>,
) -> Result<Vec<FxSpec>, SchemaError> {
    if stack.len() > MAX_FX_CHAIN_DEPTH {
        return Err(SchemaError::validation(format!(
            "{owner}: fx_chain nesting exceeds maximum depth ({MAX_FX_CHAIN_DEPTH})"
        )));
    }

    let mut out = Vec::with_capacity(fx_list.len());
    for (idx, fx) in fx_list.iter().enumerate() {
        match fx {
            FxSpec::FxChain {
                id,
                name,
                params,
                wet,
                bypass,
            } => {
                let chain = fx_chains.get(name).ok_or_else(|| {
                    SchemaError::validation(format!(
                        "{owner}: fx slot {idx} references unknown fx_chain {name:?}"
                    ))
                })?;
                if let Some(pos) = stack.iter().position(|s| s == name) {
                    let mut path = stack[pos..].to_vec();
                    path.push(name.clone());
                    return Err(SchemaError::CycleDetected { path });
                }
                let inst_id = match id {
                    Some(explicit) => {
                        validate_fx_id(explicit)?;
                        explicit.clone()
                    }
                    None => format!("fx_chain_{idx}"),
                };
                if let Some(w) = wet {
                    w.validate(0.0, 1.0, "fx_chain.wet")?;
                }
                for key in params.keys() {
                    if !chain.params.contains_key(key) {
                        return Err(SchemaError::validation(format!(
                            "{owner}: fx_chain {name:?} ({inst_id:?}) received unknown param {key:?}"
                        )));
                    }
                }

                let mut inner_fx = chain.fx.clone();
                if !params.is_empty() {
                    let mut json_arr = serde_json::to_value(&inner_fx).map_err(|e| {
                        SchemaError::validation(format!(
                            "{owner}: failed to serialize fx_chain {name:?}: {e}"
                        ))
                    })?;
                    for (param_name, override_val) in params {
                        let targets = &chain.params[param_name];
                        let ctx = format!("{owner}: fx_chain {name:?} param {param_name:?}");
                        match targets {
                            ParamTargets::Single(t) => {
                                splice_json_path(
                                    &mut json_arr,
                                    t,
                                    override_val.clone(),
                                    true,
                                    &ctx,
                                )?;
                            }
                            ParamTargets::Multiple(list) => {
                                for t in list {
                                    splice_json_path(
                                        &mut json_arr,
                                        t,
                                        override_val.clone(),
                                        true,
                                        &ctx,
                                    )?;
                                }
                            }
                        }
                    }
                    inner_fx = serde_json::from_value(json_arr).map_err(|e| {
                        SchemaError::validation(format!(
                            "{owner}: invalid parameter override in fx_chain {name:?}: {e}"
                        ))
                    })?;
                }

                stack.push(name.clone());
                let mut expanded_inner = expand_fx_list(owner, &inner_fx, fx_chains, stack)?;
                stack.pop();

                for (inner_idx, slot) in expanded_inner.iter_mut().enumerate() {
                    let ty = fx_spec_type_name(slot);
                    let slot_id = fx_spec_id_mut(slot);
                    let inner_id = slot_id
                        .clone()
                        .unwrap_or_else(|| format!("{ty}_{inner_idx}"));
                    *slot_id = Some(format!("{inst_id}__{inner_id}"));
                    if *bypass {
                        set_fx_spec_bypass(slot, true);
                    }
                }

                let is_full_wet = wet.as_ref().is_none_or(|w| w.is_constant_approx(1.0, 1e-9));
                if *bypass || is_full_wet {
                    out.extend(expanded_inner);
                } else {
                    out.push(FxSpec::Parallel {
                        id: Some(inst_id),
                        dry_db: None,
                        branches: vec![FxBranchSpec {
                            id: Some("chain".to_string()),
                            gain: Param::Scalar(0.0),
                            pan: Param::Scalar(0.0),
                            mute: false,
                            phase_invert: false,
                            fx: expanded_inner,
                        }],
                        wet: wet.clone(),
                        bypass: false,
                    });
                }
            }
            FxSpec::Parallel {
                id,
                dry_db,
                branches,
                wet,
                bypass,
            } => {
                let mut new_branches = Vec::with_capacity(branches.len());
                for b in branches {
                    let mut nb = b.clone();
                    nb.fx = expand_fx_list(owner, &b.fx, fx_chains, stack)?;
                    new_branches.push(nb);
                }
                out.push(FxSpec::Parallel {
                    id: id.clone(),
                    dry_db: dry_db.clone(),
                    branches: new_branches,
                    wet: wet.clone(),
                    bypass: *bypass,
                });
            }
            FxSpec::MultibandSplit {
                id,
                low_hz,
                high_hz,
                low,
                mid,
                high,
                wet,
                bypass,
            } => {
                let mut n_low = low.clone();
                let mut n_mid = mid.clone();
                let mut n_high = high.clone();
                n_low.fx = expand_fx_list(owner, &low.fx, fx_chains, stack)?;
                n_mid.fx = expand_fx_list(owner, &mid.fx, fx_chains, stack)?;
                n_high.fx = expand_fx_list(owner, &high.fx, fx_chains, stack)?;
                out.push(FxSpec::MultibandSplit {
                    id: id.clone(),
                    low_hz: *low_hz,
                    high_hz: *high_hz,
                    low: n_low,
                    mid: n_mid,
                    high: n_high,
                    wet: wet.clone(),
                    bypass: *bypass,
                });
            }
            FxSpec::MidSide {
                id,
                mid,
                side,
                wet,
                bypass,
            } => {
                let mut n_mid = mid.clone();
                let mut n_side = side.clone();
                n_mid.fx = expand_fx_list(owner, &mid.fx, fx_chains, stack)?;
                n_side.fx = expand_fx_list(owner, &side.fx, fx_chains, stack)?;
                out.push(FxSpec::MidSide {
                    id: id.clone(),
                    mid: n_mid,
                    side: n_side,
                    wet: wet.clone(),
                    bypass: *bypass,
                });
            }
            other => out.push(other.clone()),
        }
    }
    Ok(out)
}

fn validate_macro_spec(owner: &str, macro_name: &str, spec: &MacroSpec) -> Result<(), SchemaError> {
    validate_entity_id(macro_name, "macro")?;
    spec.value
        .validate(0.0, 1.0, &format!("{owner}.macros.{macro_name}.value"))?;
    if spec.bindings.is_empty() || spec.bindings.len() > 32 {
        return Err(SchemaError::validation(format!(
            "{owner}.macros.{macro_name}: bindings must contain 1..=32 entries"
        )));
    }
    for (idx, b) in spec.bindings.iter().enumerate() {
        if b.target.trim().is_empty() {
            return Err(SchemaError::validation(format!(
                "{owner}.macros.{macro_name}.bindings[{idx}]: target must not be empty"
            )));
        }
        if !b.min.is_finite() || !b.max.is_finite() {
            return Err(SchemaError::validation(format!(
                "{owner}.macros.{macro_name}.bindings[{idx}]: min and max must be finite"
            )));
        }
        if let Some(k) = b.tension {
            validate_finite_range(k, 0.25, 16.0, "macro.binding.tension")?;
        }
    }
    Ok(())
}

fn macro_curve_to_kind(c: MacroCurve) -> CurveKind {
    match c {
        MacroCurve::Linear => CurveKind::Linear,
        MacroCurve::Exp => CurveKind::Exp,
        MacroCurve::Log => CurveKind::Log,
        MacroCurve::SCurve => CurveKind::SCurve,
    }
}

fn map_macro_breakpoints(pts: &[Breakpoint], b: &MacroBindingSpec) -> Param {
    let kind = macro_curve_to_kind(b.curve);
    let map_u = |u: f64| interpolate_segment(b.min, b.max, u.clamp(0.0, 1.0), kind, b.tension);

    if pts.len() <= 1 {
        let mapped = pts
            .iter()
            .map(|p| Breakpoint {
                beat: p.beat,
                value: map_u(p.value),
                curve: p.curve,
                tension: p.tension,
            })
            .collect();
        return Param::Curve(AutomationCurve {
            points: mapped,
            lfo: None,
        });
    }

    if b.curve == MacroCurve::Linear {
        let mapped = pts
            .iter()
            .map(|p| Breakpoint {
                beat: p.beat,
                value: map_u(p.value),
                curve: p.curve,
                tension: p.tension,
            })
            .collect();
        return Param::Curve(AutomationCurve {
            points: mapped,
            lfo: None,
        });
    }

    let mut out = Vec::new();
    for win in pts.windows(2) {
        let p0 = &win[0];
        let p1 = &win[1];
        if p0.curve == CurveKind::Step {
            out.push(Breakpoint {
                beat: p0.beat,
                value: map_u(p0.value),
                curve: CurveKind::Step,
                tension: None,
            });
        } else if p0.curve == CurveKind::Linear
            && (p0.value - 0.0).abs() < 1e-12
            && (p1.value - 1.0).abs() < 1e-12
        {
            out.push(Breakpoint {
                beat: p0.beat,
                value: map_u(p0.value),
                curve: kind,
                tension: b.tension,
            });
        } else {
            const SUBSTEPS: usize = 16;
            for step in 0..SUBSTEPS {
                let s = (step as f64) / (SUBSTEPS as f64);
                let beat = p0.beat + (p1.beat - p0.beat) * s;
                let u = interpolate_segment(p0.value, p1.value, s, p0.curve, p0.tension);
                out.push(Breakpoint {
                    beat,
                    value: map_u(u),
                    curve: CurveKind::Linear,
                    tension: None,
                });
            }
        }
    }
    let last = pts.last().unwrap();
    out.push(Breakpoint {
        beat: last.beat,
        value: map_u(last.value),
        curve: last.curve,
        tension: last.tension,
    });
    Param::Curve(AutomationCurve {
        points: out,
        lfo: None,
    })
}

fn map_macro_lfo(
    lfo: &crate::param::LfoSpec,
    b: &MacroBindingSpec,
    is_curve_additive: bool,
    context: &str,
) -> Result<crate::param::LfoSpec, SchemaError> {
    if b.curve != MacroCurve::Linear {
        return Err(SchemaError::validation(format!(
            "{context}: non-linear macro curve {:?} is not supported on LFO-modulated macro value; use `curve: \"linear\"`",
            b.curve
        )));
    }
    let span = b.max - b.min;
    let inverted = span < 0.0;
    if inverted && lfo.shape == LfoShape::SampleAndHold {
        return Err(SchemaError::validation(format!(
            "{context}: inverted macro (min > max) is not supported on `sample_and_hold` LFO macro value"
        )));
    }
    let mut mapped = lfo.clone();
    mapped.depth = lfo.depth * span.abs();
    mapped.center = if is_curve_additive {
        span * lfo.center
    } else {
        b.min + span * lfo.center
    };
    if inverted {
        match mapped.shape {
            LfoShape::Sine | LfoShape::Triangle | LfoShape::Square => mapped.phase += 0.5,
            LfoShape::SawUp => mapped.shape = LfoShape::SawDown,
            LfoShape::SawDown => mapped.shape = LfoShape::SawUp,
            LfoShape::SampleAndHold => unreachable!(),
        }
    }
    // Enforce normalized [0.0, 1.0] macro bounds (intersected with any explicit LFO clamp)
    // before mapping into [b.min, b.max] so LFO swings never overshoot binding limits.
    let (u_lo, u_hi) = match lfo.clamp {
        Some([c_lo, c_hi]) if c_lo.max(0.0) <= c_hi.min(1.0) => (c_lo.max(0.0), c_hi.min(1.0)),
        _ => (0.0, 1.0),
    };
    let a = b.min + span * u_lo;
    let c = b.min + span * u_hi;
    mapped.clamp = Some([a.min(c), a.max(c)]);
    Ok(mapped)
}

fn map_macro_param(
    value: &Param,
    b: &MacroBindingSpec,
    context: &str,
) -> Result<Param, SchemaError> {
    let kind = macro_curve_to_kind(b.curve);
    match value {
        Param::Scalar(u) => Ok(Param::Scalar(interpolate_segment(
            b.min,
            b.max,
            u.clamp(0.0, 1.0),
            kind,
            b.tension,
        ))),
        Param::LegacyPoints(pts) => {
            let bps: Vec<Breakpoint> = pts
                .iter()
                .map(|&[beat, val]| Breakpoint {
                    beat,
                    value: val,
                    curve: CurveKind::Linear,
                    tension: None,
                })
                .collect();
            Ok(map_macro_breakpoints(&bps, b))
        }
        Param::Curve(c) => match &c.lfo {
            None => Ok(map_macro_breakpoints(&c.points, b)),
            Some(lfo) => {
                let mapped_lfo = map_macro_lfo(lfo, b, true, context)?;
                let span = b.max - b.min;
                let points = c
                    .points
                    .iter()
                    .map(|p| Breakpoint {
                        beat: p.beat,
                        value: b.min + span * p.value.clamp(0.0, 1.0),
                        curve: p.curve,
                        tension: p.tension,
                    })
                    .collect();
                Ok(Param::Curve(AutomationCurve {
                    points,
                    lfo: Some(mapped_lfo),
                }))
            }
        },
        Param::LfoOnly(spec) => {
            let mapped_lfo = map_macro_lfo(&spec.lfo, b, false, context)?;
            Ok(Param::LfoOnly(LfoOnlySpec { lfo: mapped_lfo }))
        }
    }
}

type ResolvedMacroMaps = (
    BTreeMap<String, CanonicalMacro>,
    BTreeMap<String, BTreeMap<String, CanonicalMacro>>,
    BTreeMap<String, BTreeMap<String, CanonicalMacro>>,
);

/// Macro ownership metadata for a canonical target parameter path.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct MacroOwnershipEntry {
    /// Canonical target path (e.g. `tracks.Pad.fx.pump.depth`, `buses.DrumBus.gain`,
    /// `tracks.Pad.macros.pump_amt.value`).
    pub target: String,
    /// Immediate macro binding directly to `target` (e.g. `tracks.Pad.macros.pump_amt`
    /// or `macros.energy`).
    pub direct_macro: String,
    /// Root controlling macro: equals `direct_macro` unless a project macro chains into
    /// `direct_macro.value`, in which case this is `macros.<project_macro>`.
    pub controlled_by: String,
    /// Ownership chain from root controlling macro to direct macro (`[root]` or
    /// `[project_macro, track_or_bus_macro]`).
    pub chain: Vec<String>,
    /// Number of OTHER distinct targets sharing `controlled_by` (excluding `target` itself).
    pub other_targets: usize,
    /// Number of OTHER targets bound directly to `direct_macro` (excluding `target` itself).
    pub direct_other_targets: usize,
    /// Compiled post-macro effective `Param`.
    pub effective_param: Param,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum EffectiveParamSource {
    Authored,
    Default,
    Macro,
}

/// Effective value inspection result for a dot-path on a `ProjectV2`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct EffectiveTarget {
    /// Canonical resolved target path.
    pub canonical_path: String,
    /// How the effective value was determined (`authored` | `default` | `macro`).
    pub source: EffectiveParamSource,
    /// Authored JSON value before macro resolution (`None` if omitted and using schema default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authored: Option<serde_json::Value>,
    /// Effective compiled JSON value after `fx_chains`, `subgraphs`, defaults, and `macros`.
    pub effective: serde_json::Value,
    /// Compiled `Param` when the effective value represents an automatable `Param`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_param: Option<Param>,
    /// Macro ownership metadata when `source == EffectiveParamSource::Macro`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub macro_ownership: Option<MacroOwnershipEntry>,
    /// Evaluated scalar value at the requested `beat` (when `beat` is provided and evaluable).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value_at_beat: Option<f64>,
}

/// Single-source-of-truth macro ownership & effective parameter resolver produced directly from
/// `validate.rs`'s macro expansion pipeline (no duplicate path resolver needed in CLI).
#[derive(Debug, Clone, Default)]
pub struct MacroOwnershipMap {
    /// Canonical target path -> ownership entry.
    pub entries: BTreeMap<String, MacroOwnershipEntry>,
    /// Controlling macro key -> sorted canonical targets owned by that macro.
    pub macro_targets: BTreeMap<String, Vec<String>>,
    post_tracks: BTreeMap<String, serde_json::Value>,
    post_buses: BTreeMap<String, serde_json::Value>,
    post_master: serde_json::Value,
    post_project_macros: BTreeMap<String, serde_json::Value>,
    post_project_top: serde_json::Value,
    fx_chains: BTreeMap<String, FxChainSpec>,
    authored_fx: BTreeMap<String, Vec<FxSpec>>,
}

/// Constructs a `TempoMap` directly from a `ProjectV2` without compiling audio assets.
pub fn tempo_map_from_project_v2(project: &ProjectV2) -> Result<TempoMap, SchemaError> {
    let time_sig = TimeSig {
        num: project.time_sig[0],
        den: project.time_sig[1],
    };
    TempoMap::from_points(project.bpm, &project.tempo_map, time_sig)
}

/// Evaluates a `Param` at musical `beat` using `tempo_map` when static/curve/LFO-evaluable.
/// Returns `None` if `beat` is invalid or an `LfoRate::Hz` LFO is evaluated without a `TempoMap`.
pub fn eval_param_at_beat(param: &Param, beat: f64, tempo_map: Option<&TempoMap>) -> Option<f64> {
    if !beat.is_finite() || beat < 0.0 {
        return None;
    }
    let needs_seconds = match param {
        Param::LfoOnly(spec) => matches!(spec.lfo.rate, LfoRate::Hz { .. }),
        Param::Curve(c) => c
            .lfo
            .as_ref()
            .is_some_and(|l| matches!(l.rate, LfoRate::Hz { .. })),
        Param::Scalar(_) | Param::LegacyPoints(_) => false,
    };
    if needs_seconds && tempo_map.is_none() {
        return None;
    }
    let seconds = tempo_map.map_or(0.0, |tm| tm.beat_to_seconds(beat));
    let val = param.eval_at(beat, seconds, (-1e12, 1e12));
    val.is_finite().then_some(val)
}

fn default_wet_for_fx_type(fx_type: &str) -> f64 {
    match fx_type {
        "delay" | "room" => 0.18,
        _ => 1.0,
    }
}

type ExpandedWorkingSpecs = (
    BTreeMap<String, TrackSpec>,
    BTreeMap<String, BusSpec>,
    MasterSpec,
);

fn expand_v2_working_specs(p: &ProjectV2) -> Result<ExpandedWorkingSpecs, SchemaError> {
    let mut work_tracks: BTreeMap<String, TrackSpec> = BTreeMap::new();
    for (name, t) in &p.tracks {
        let mut wt = t.clone();
        let mut chain_stack = Vec::new();
        wt.fx = expand_fx_list(name, &wt.fx, &p.fx_chains, &mut chain_stack)?;
        if let Some(m) = &wt.modular {
            wt.modular = Some(expand_modular_subgraphs(name, m, &p.subgraphs)?);
        }
        if let Some(dr) = &mut wt.drum_rack {
            for (idx, pad) in dr.pads.iter_mut().enumerate() {
                let pad_label = match &pad.name {
                    Some(pname) => format!("{name}.drum_rack[{pname}]"),
                    None => format!("{name}.drum_rack[{idx}]"),
                };
                pad.modular = expand_modular_subgraphs(&pad_label, &pad.modular, &p.subgraphs)?;
            }
        }
        work_tracks.insert(name.clone(), wt);
    }

    let mut work_buses: BTreeMap<String, BusSpec> = BTreeMap::new();
    for (name, b) in &p.buses {
        let mut wb = b.clone();
        let mut chain_stack = Vec::new();
        wb.fx = expand_fx_list(name, &wb.fx, &p.fx_chains, &mut chain_stack)?;
        work_buses.insert(name.clone(), wb);
    }

    let mut work_master: MasterSpec = p.master.clone();
    {
        let mut chain_stack = Vec::new();
        work_master.fx = expand_fx_list("master", &work_master.fx, &p.fx_chains, &mut chain_stack)?;
    }

    Ok((work_tracks, work_buses, work_master))
}

/// Resolves single-source-of-truth macro ownership and effective parameters directly from a
/// `ProjectV2` (reusing `validate.rs`'s exact `subgraphs`, `fx_chains`, and macro resolution
/// pipeline without requiring external audio assets on disk).
pub fn resolve_macro_ownership(project: &ProjectV2) -> Result<MacroOwnershipMap, SchemaError> {
    validate_subgraphs(&project.subgraphs)?;
    validate_fx_chains(&project.fx_chains)?;
    let (mut work_tracks, mut work_buses, mut work_master) = expand_v2_working_specs(project)?;
    let (_, ownership) = resolve_v2_macros_with_ownership(
        &project.macros,
        &mut work_tracks,
        &mut work_buses,
        &mut work_master,
        &project.fx_chains,
        project,
        true,
    )?;
    Ok(ownership)
}

fn expand_fx_chain_param_targets(
    fx_list: &[FxSpec],
    fx_chains: &BTreeMap<String, FxChainSpec>,
    slot_seg: &str,
    param_name: &str,
    depth: usize,
) -> Vec<String> {
    if depth > MAX_FX_CHAIN_DEPTH {
        return Vec::new();
    }
    let found = if let Ok(idx) = slot_seg.parse::<usize>() {
        fx_list.get(idx).map(|fx| (idx, fx))
    } else {
        fx_list.iter().enumerate().find(|(i, fx)| {
            fx_spec_id(fx) == Some(slot_seg)
                || (fx_spec_id(fx).is_none()
                    && format!("{}_{i}", fx_spec_type_name(fx)) == slot_seg)
        })
    };
    let Some((
        idx,
        FxSpec::FxChain {
            id,
            name,
            wet,
            bypass,
            ..
        },
    )) = found
    else {
        return Vec::new();
    };
    let Some(chain) = fx_chains.get(name) else {
        return Vec::new();
    };
    let Some(targets) = chain.params.get(param_name) else {
        return Vec::new();
    };

    let inst_id = id.clone().unwrap_or_else(|| format!("fx_chain_{idx}"));
    let is_full_wet = wet.as_ref().is_none_or(|w| w.is_constant_approx(1.0, 1e-9));
    let prefix_wrap = !*bypass && !is_full_wet;

    let raw_targets: Vec<&str> = match targets {
        ParamTargets::Single(t) => vec![t.as_str()],
        ParamTargets::Multiple(list) => list.iter().map(String::as_str).collect(),
    };

    let mut expanded = Vec::new();
    for raw in raw_targets {
        let segs: Vec<&str> = raw.split('.').collect();
        if segs.len() < 2 {
            continue;
        }
        // Check if target forwards into a nested fx_chain's `params.<alias>`
        if segs.len() == 3 && segs[1] == "params" {
            let nested =
                expand_fx_chain_param_targets(&chain.fx, fx_chains, segs[0], segs[2], depth + 1);
            if !nested.is_empty() {
                for n in nested {
                    let tail = if prefix_wrap {
                        format!("{inst_id}.branches.chain.fx.{inst_id}__{n}")
                    } else {
                        format!("{inst_id}__{n}")
                    };
                    expanded.push(tail);
                }
                continue;
            }
        }
        let inner_found = if let Ok(inner_idx) = segs[0].parse::<usize>() {
            chain.fx.get(inner_idx).map(|fx| (inner_idx, fx))
        } else {
            chain.fx.iter().enumerate().find(|(i, fx)| {
                fx_spec_id(fx) == Some(segs[0])
                    || (fx_spec_id(fx).is_none()
                        && format!("{}_{i}", fx_spec_type_name(fx)) == segs[0])
            })
        };
        let inner_id = match inner_found {
            Some((inner_idx, inner_fx)) => fx_spec_id(inner_fx)
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| format!("{}_{inner_idx}", fx_spec_type_name(inner_fx))),
            None => segs[0].to_owned(),
        };
        let rest = segs[1..].join(".");
        let tail = if prefix_wrap {
            format!("{inst_id}.branches.chain.fx.{inst_id}__{inner_id}.{rest}")
        } else {
            format!("{inst_id}__{inner_id}.{rest}")
        };
        expanded.push(tail);
    }
    expanded
}

/// Traverses a serialized Track/Bus/Master JSON object along `subpath`, returning
/// `(canonical_subpath, value, enclosing_fx_type)`. Mirrors `splice_json_path` exactly.
fn traverse_entity_json<'a>(
    root: &'a serde_json::Value,
    subpath: &str,
) -> Option<(String, &'a serde_json::Value, Option<&'a str>)> {
    let segs: Vec<&str> = subpath.split('.').collect();
    if segs.is_empty() || segs.iter().any(|s| s.is_empty()) {
        return None;
    }

    // Special-case `sends.<bus>` and `sends.<bus>.gain`
    if segs[0] == "sends" && (segs.len() == 2 || (segs.len() == 3 && segs[2] == "gain")) {
        let sends_obj = root.get("sends")?.as_object()?;
        let bus_name = segs[1];
        let entry = sends_obj.get(bus_name)?;
        let val = if let Some(detail) = entry.as_object()
            && let Some(g) = detail.get("gain")
        {
            g
        } else {
            entry
        };
        return Some((format!("sends.{bus_name}.gain"), val, None));
    }

    // Special-case `clap.params.<param_name>`
    if segs[0] == "clap" && segs.get(1) == Some(&"params") && segs.len() >= 3 {
        let param_key = segs[2..].join(".");
        let val = root.get("clap")?.get("params")?.get(&param_key)?;
        return Some((format!("clap.params.{param_key}"), val, None));
    }

    let mut cur = root;
    let mut canon_parts: Vec<String> = Vec::with_capacity(segs.len());
    let mut enclosing_fx_type: Option<&'a str> = None;
    let mut i = 0usize;

    while i < segs.len() {
        let seg = segs[i];
        let is_last = i + 1 == segs.len();

        if seg == "fx" && !is_last {
            let arr = cur.get("fx")?.as_array()?;
            let (idx, resolved) = resolve_fx_array_index(arr, segs[i + 1])?;
            cur = &arr[idx];
            enclosing_fx_type = cur.get("type").and_then(serde_json::Value::as_str);
            canon_parts.push("fx".to_string());
            canon_parts.push(resolved);
            i += 2;
            continue;
        }

        if seg == "branches" && !is_last {
            let arr = cur.get("branches")?.as_array()?;
            let (idx, resolved) = resolve_branch_array_index(arr, segs[i + 1])?;
            cur = &arr[idx];
            enclosing_fx_type = None;
            canon_parts.push("branches".to_string());
            canon_parts.push(resolved);
            i += 2;
            continue;
        }

        if seg == "pads" && !is_last {
            let arr = cur.get("pads")?.as_array()?;
            let (idx, resolved) = resolve_pad_array_index(arr, segs[i + 1])?;
            cur = &arr[idx];
            enclosing_fx_type = None;
            canon_parts.push("pads".to_string());
            canon_parts.push(resolved);
            i += 2;
            continue;
        }

        if seg == "params"
            && !is_last
            && matches!(
                cur.get("type").and_then(serde_json::Value::as_str),
                Some("clap" | "fx_chain")
            )
        {
            let param_key = segs[i + 1..].join(".");
            let val = cur.get("params")?.get(&param_key)?;
            canon_parts.push("params".to_string());
            canon_parts.push(param_key);
            return Some((canon_parts.join("."), val, enclosing_fx_type));
        }

        match cur {
            serde_json::Value::Object(map) => {
                cur = map.get(seg)?;
                canon_parts.push(seg.to_string());
            }
            serde_json::Value::Array(arr) => {
                let idx: usize = seg.parse().ok()?;
                cur = arr.get(idx)?;
                canon_parts.push(idx.to_string());
            }
            _ => return None,
        }
        i += 1;
    }

    Some((canon_parts.join("."), cur, enclosing_fx_type))
}

/// Reads an authored JSON value along `raw_path` from the raw pre-deserialization document,
/// returning `None` if the field was omitted.
fn read_authored_json_value(root: &serde_json::Value, raw_path: &str) -> Option<serde_json::Value> {
    if let Some(rest) = raw_path.strip_prefix("tracks.") {
        let (tid, subpath) = rest.split_once('.')?;
        let track_obj = root.get("tracks")?.get(tid)?;
        let (_, val, _) = traverse_entity_json(track_obj, subpath)?;
        return Some(val.clone());
    }
    if let Some(rest) = raw_path.strip_prefix("buses.") {
        let (bid, subpath) = rest.split_once('.')?;
        let bus_obj = root.get("buses")?.get(bid)?;
        let (_, val, _) = traverse_entity_json(bus_obj, subpath)?;
        return Some(val.clone());
    }
    if let Some(subpath) = raw_path.strip_prefix("master.") {
        let master_obj = root.get("master")?;
        let (_, val, _) = traverse_entity_json(master_obj, subpath)?;
        return Some(val.clone());
    }
    let mut cur = root;
    for seg in raw_path.split('.') {
        match cur {
            serde_json::Value::Object(map) => cur = map.get(seg)?,
            serde_json::Value::Array(arr) => {
                let idx: usize = seg.parse().ok()?;
                cur = arr.get(idx)?;
            }
            _ => return None,
        }
    }
    Some(cur.clone())
}

fn dot_ancestors(path: &str) -> impl Iterator<Item = &str> {
    let mut current = Some(path);
    std::iter::from_fn(move || {
        let out = current?;
        current = out.rfind('.').map(|idx| &out[..idx]);
        Some(out)
    })
}

fn is_param_child_segment(seg: &str) -> bool {
    seg == "points" || seg == "lfo" || seg.parse::<usize>().is_ok()
}

impl MacroOwnershipMap {
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Canonicalizes an authored dot-path (resolving numeric FX/branch/pad indices, `sends.<bus>`
    /// shorthand, and `fx.<chain_inst>.params.<alias>` overrides) into canonical target path(s).
    pub fn canonicalize_path(&self, raw_path: &str) -> Vec<String> {
        if self.entries.contains_key(raw_path) {
            return vec![raw_path.to_owned()];
        }

        let (owner_prefix, entity_val, subpath) = if let Some(rest) =
            raw_path.strip_prefix("tracks.")
            && let Some((tid, sub)) = rest.split_once('.')
        {
            (format!("tracks.{tid}"), self.post_tracks.get(tid), sub)
        } else if let Some(rest) = raw_path.strip_prefix("buses.")
            && let Some((bid, sub)) = rest.split_once('.')
        {
            (format!("buses.{bid}"), self.post_buses.get(bid), sub)
        } else if let Some(sub) = raw_path.strip_prefix("master.") {
            ("master".to_string(), Some(&self.post_master), sub)
        } else {
            return vec![raw_path.to_owned()];
        };

        // Check `fx.<chain_inst>.params.<alias>` against authored `fx_chains`
        let sub_segs: Vec<&str> = subpath.split('.').collect();
        if sub_segs.len() == 4
            && sub_segs[0] == "fx"
            && sub_segs[2] == "params"
            && let Some(authored_list) = self.authored_fx.get(&owner_prefix)
        {
            let expanded = expand_fx_chain_param_targets(
                authored_list,
                &self.fx_chains,
                sub_segs[1],
                sub_segs[3],
                0,
            );
            if !expanded.is_empty() {
                let mut out = Vec::with_capacity(expanded.len());
                for tail in expanded {
                    let expanded_sub = format!("fx.{tail}");
                    if let Some(ev) = entity_val
                        && let Some((canon_sub, _, _)) = traverse_entity_json(ev, &expanded_sub)
                    {
                        out.push(format!("{owner_prefix}.{canon_sub}"));
                    } else {
                        out.push(format!("{owner_prefix}.{expanded_sub}"));
                    }
                }
                return out;
            }
        }

        if let Some(ev) = entity_val
            && let Some((canon_sub, _, _)) = traverse_entity_json(ev, subpath)
        {
            return vec![format!("{owner_prefix}.{canon_sub}")];
        }

        vec![raw_path.to_owned()]
    }

    /// Looks up exact canonical macro ownership (no ancestor fallback).
    pub fn lookup_exact(&self, raw_path: &str) -> Option<&MacroOwnershipEntry> {
        for canon in self.canonicalize_path(raw_path) {
            if let Some(entry) = self.entries.get(&canon) {
                return Some(entry);
            }
        }
        None
    }

    /// Looks up macro ownership for an authored or canonical target path, including any
    /// nested sub-path inside a macro-controlled automation curve or LFO (walking `.`-segment
    /// boundaries so sibling prefixes like `depth_extra` or `sends.Verb.tap` never false-match).
    pub fn lookup(&self, raw_path: &str) -> Option<&MacroOwnershipEntry> {
        self.lookup_all(raw_path).into_iter().next()
    }

    /// Looks up ALL macro ownership entries hit by `raw_path` or a `.`-segment-boundary owning
    /// parameter ancestor (supports automation sub-paths like `tracks.Pad.fx.pump.depth.0.1`,
    /// numeric indices like `tracks.Pad.fx.0.depth.0.1`, rich curve/LFO sub-paths, and
    /// multi-target `fx_chain` param aliases). Each returned `MacroOwnershipEntry::target` is
    /// the owning canonical parameter path.
    pub fn lookup_all(&self, raw_path: &str) -> Vec<&MacroOwnershipEntry> {
        let mut out = Vec::new();
        let mut seen = BTreeSet::new();
        for prefix in dot_ancestors(raw_path) {
            if prefix.len() < raw_path.len() {
                let next_seg = raw_path[prefix.len() + 1..].split('.').next().unwrap_or("");
                if !is_param_child_segment(next_seg) {
                    continue;
                }
            }
            for canon in self.canonicalize_path(prefix) {
                for canon_ancestor in dot_ancestors(&canon) {
                    if canon_ancestor.len() < canon.len() {
                        let next_seg = canon[canon_ancestor.len() + 1..]
                            .split('.')
                            .next()
                            .unwrap_or("");
                        if !is_param_child_segment(next_seg) {
                            continue;
                        }
                    }
                    if let Some(entry) = self.entries.get(canon_ancestor) {
                        if seen.insert(entry.target.clone()) {
                            out.push(entry);
                        }
                        break;
                    }
                }
            }
            if !out.is_empty() {
                break;
            }
        }
        out
    }

    /// Resolves the effective compiled value, source (`authored` | `default` | `macro`), macro
    /// ownership metadata, and optional evaluation at `beat` for any dot-path on a `ProjectV2`.
    /// Distinguishes omitted defaults from genuinely invalid paths (returning `UNKNOWN_PATH`).
    pub fn resolve_effective(
        &self,
        authored_root: &serde_json::Value,
        raw_path: &str,
        tempo_map: Option<&TempoMap>,
        beat: Option<f64>,
    ) -> Result<EffectiveTarget, SchemaError> {
        let authored = read_authored_json_value(authored_root, raw_path);
        let candidates = self.canonicalize_path(raw_path);
        let primary_canon = candidates
            .first()
            .cloned()
            .unwrap_or_else(|| raw_path.to_owned());

        // Resolve value from post-macro, post-default project representation
        let resolved: Result<(String, serde_json::Value, Option<&str>), SchemaError> = (|| {
            if let Some(rest) = primary_canon.strip_prefix("tracks.") {
                let (tid, sub) = rest.split_once('.').ok_or_else(|| {
                    SchemaError::validation(format!("UNKNOWN_PATH: invalid path {raw_path:?}"))
                })?;
                let entity = self.post_tracks.get(tid).ok_or_else(|| {
                    SchemaError::validation(format!(
                        "UNKNOWN_PATH: unknown track {tid:?} in {raw_path:?}"
                    ))
                })?;
                let (csub, val, fx_ty) = traverse_entity_json(entity, sub).ok_or_else(|| {
                    SchemaError::validation(format!("UNKNOWN_PATH: path {raw_path:?} not found"))
                })?;
                Ok((format!("tracks.{tid}.{csub}"), val.clone(), fx_ty))
            } else if let Some(rest) = primary_canon.strip_prefix("buses.") {
                let (bid, sub) = rest.split_once('.').ok_or_else(|| {
                    SchemaError::validation(format!("UNKNOWN_PATH: invalid path {raw_path:?}"))
                })?;
                let entity = self.post_buses.get(bid).ok_or_else(|| {
                    SchemaError::validation(format!(
                        "UNKNOWN_PATH: unknown bus {bid:?} in {raw_path:?}"
                    ))
                })?;
                let (csub, val, fx_ty) = traverse_entity_json(entity, sub).ok_or_else(|| {
                    SchemaError::validation(format!("UNKNOWN_PATH: path {raw_path:?} not found"))
                })?;
                Ok((format!("buses.{bid}.{csub}"), val.clone(), fx_ty))
            } else if let Some(sub) = primary_canon.strip_prefix("master.") {
                let (csub, val, fx_ty) =
                    traverse_entity_json(&self.post_master, sub).ok_or_else(|| {
                        SchemaError::validation(format!(
                            "UNKNOWN_PATH: path {raw_path:?} not found"
                        ))
                    })?;
                Ok((format!("master.{csub}"), val.clone(), fx_ty))
            } else if let Some(rest) = primary_canon.strip_prefix("macros.") {
                let mut parts = rest.split('.');
                let mname = parts.next().unwrap_or("");
                let mval = self.post_project_macros.get(mname).ok_or_else(|| {
                    SchemaError::validation(format!(
                        "UNKNOWN_PATH: unknown project macro {mname:?} in {raw_path:?}"
                    ))
                })?;
                let mut cur = mval;
                for seg in parts {
                    cur = match cur {
                        serde_json::Value::Object(map) => map.get(seg),
                        serde_json::Value::Array(arr) => {
                            seg.parse::<usize>().ok().and_then(|idx| arr.get(idx))
                        }
                        _ => None,
                    }
                    .ok_or_else(|| {
                        SchemaError::validation(format!(
                            "UNKNOWN_PATH: path {raw_path:?} not found"
                        ))
                    })?;
                }
                Ok((primary_canon.clone(), cur.clone(), None))
            } else {
                let mut cur = &self.post_project_top;
                for seg in primary_canon.split('.') {
                    cur = match cur {
                        serde_json::Value::Object(map) => map.get(seg),
                        serde_json::Value::Array(arr) => {
                            seg.parse::<usize>().ok().and_then(|idx| arr.get(idx))
                        }
                        _ => None,
                    }
                    .ok_or_else(|| {
                        SchemaError::validation(format!(
                            "UNKNOWN_PATH: path {raw_path:?} not found"
                        ))
                    })?;
                }
                Ok((primary_canon.clone(), cur.clone(), None))
            }
        })();

        let (mut canonical_path, mut effective_val, enclosing_fx_type) = match resolved {
            Ok(tuple) => tuple,
            Err(err) => {
                // If post-macro traversal failed (e.g. an authored automation sub-path whose
                // post-macro value became a scalar or different curve shape), surface the owning
                // macro parameter when `raw_path` exists in the authored document.
                if authored.is_some()
                    && let Some(entry) = self.lookup(raw_path).cloned()
                {
                    let eff_val = serde_json::to_value(&entry.effective_param).map_err(|e| {
                        SchemaError::validation(format!("failed to serialize effective param: {e}"))
                    })?;
                    let value_at_beat =
                        beat.and_then(|b| eval_param_at_beat(&entry.effective_param, b, tempo_map));
                    return Ok(EffectiveTarget {
                        canonical_path: entry.target.clone(),
                        source: EffectiveParamSource::Macro,
                        authored,
                        effective: eff_val,
                        effective_param: Some(entry.effective_param.clone()),
                        macro_ownership: Some(entry),
                        value_at_beat,
                    });
                }
                return Err(err);
            }
        };

        // Fill lowered default for omitted `fx.*.wet` (`Option<Param>` serializes as `null`)
        if effective_val.is_null()
            && canonical_path.ends_with(".wet")
            && let Some(fx_ty) = enclosing_fx_type
        {
            effective_val = serde_json::json!(default_wet_for_fx_type(fx_ty));
        }

        // Check both exact ownership and owning `Param` ancestor ownership (handles when BOTH
        // the macro and the target parameter use the same automation curve/LFO structure,
        // e.g. `tracks.Pad.fx.pump.depth.points.0.value`).
        let macro_ownership = self
            .lookup(&canonical_path)
            .or_else(|| self.lookup(raw_path))
            .cloned();
        let (source, effective_param) = if let Some(entry) = &macro_ownership {
            canonical_path = entry.target.clone();
            effective_val = serde_json::to_value(&entry.effective_param).unwrap_or(effective_val);
            (
                EffectiveParamSource::Macro,
                Some(entry.effective_param.clone()),
            )
        } else {
            let src = if authored.is_some() {
                EffectiveParamSource::Authored
            } else {
                EffectiveParamSource::Default
            };
            let parsed_param = serde_json::from_value::<Param>(effective_val.clone()).ok();
            (src, parsed_param)
        };

        let value_at_beat = match (beat, &effective_param) {
            (Some(b), Some(p)) => eval_param_at_beat(p, b, tempo_map),
            _ => None,
        };

        Ok(EffectiveTarget {
            canonical_path,
            source,
            authored,
            effective: effective_val,
            effective_param,
            macro_ownership,
            value_at_beat,
        })
    }
}

#[allow(clippy::too_many_arguments)]
fn resolve_v2_macros_with_ownership(
    project_macros_in: &BTreeMap<String, MacroSpec>,
    work_tracks: &mut BTreeMap<String, TrackSpec>,
    work_buses: &mut BTreeMap<String, BusSpec>,
    work_master: &mut MasterSpec,
    fx_chains: &BTreeMap<String, FxChainSpec>,
    authored_project: &ProjectV2,
    build_ownership: bool,
) -> Result<(ResolvedMacroMaps, MacroOwnershipMap), SchemaError> {
    let mut track_native: BTreeMap<String, BTreeMap<String, MacroSpec>> = BTreeMap::new();
    let mut bus_native: BTreeMap<String, BTreeMap<String, MacroSpec>> = BTreeMap::new();

    for (mname, spec) in project_macros_in {
        validate_macro_spec("project", mname, spec)?;
    }

    for (tname, t) in work_tracks.iter() {
        let mut tmap = BTreeMap::new();
        for (mname, entry) in &t.macros {
            match entry {
                TrackMacroEntry::SurgeScalar(_) => {
                    if t.patch.is_none() {
                        return Err(SchemaError::validation(format!(
                            "{tname}: scalar macro {mname:?} requires legacy `patch`; use `{{\"value\": ..., \"bindings\": [...]}}` for native macros"
                        )));
                    }
                }
                TrackMacroEntry::Native(spec) => {
                    validate_macro_spec(tname, mname, spec)?;
                    tmap.insert(mname.clone(), spec.clone());
                }
            }
        }
        if !tmap.is_empty() {
            track_native.insert(tname.clone(), tmap);
        }
    }

    for (bname, b) in work_buses.iter() {
        let mut bmap = BTreeMap::new();
        for (mname, spec) in &b.macros {
            validate_macro_spec(bname, mname, spec)?;
            bmap.insert(mname.clone(), spec.clone());
        }
        if !bmap.is_empty() {
            bus_native.insert(bname.clone(), bmap);
        }
    }

    let mut written_targets: BTreeSet<String> = BTreeSet::new();
    let mut raw_records: Vec<(String, String, Param, bool)> = Vec::new();
    let mut macro_chain_parent: BTreeMap<String, String> = BTreeMap::new();

    let mut record_write = |canon_path: String,
                            direct_macro: String,
                            mapped: Param,
                            is_macro_value_link: bool,
                            ctx: &str|
     -> Result<(), SchemaError> {
        if !written_targets.insert(canon_path.clone()) {
            return Err(SchemaError::validation(format!(
                "MACRO_TARGET_CONFLICT: multiple macro bindings target {canon_path:?} ({ctx})"
            )));
        }
        if build_ownership {
            raw_records.push((canon_path, direct_macro, mapped, is_macro_value_link));
        }
        Ok(())
    };

    if !(project_macros_in.is_empty() && track_native.is_empty() && bus_native.is_empty()) {
        // Pass 1: Resolve 1-level project macro bindings targeting `tracks.<t>.macros.<m>.value`
        // or `buses.<b>.macros.<m>.value` first.
        let mut remaining_project_bindings: Vec<(String, Param, MacroBindingSpec)> = Vec::new();
        for (mname, spec) in project_macros_in {
            let proj_key = format!("macros.{mname}");
            for b in &spec.bindings {
                let parts: Vec<&str> = b.target.split('.').collect();
                if parts.len() == 5
                    && parts[0] == "tracks"
                    && parts[2] == "macros"
                    && parts[4] == "value"
                {
                    let tid = parts[1];
                    let tm = parts[3];
                    let ctx = format!("project.macros.{mname} -> {}", b.target);
                    let target_spec = track_native
                        .get_mut(tid)
                        .and_then(|m| m.get_mut(tm))
                        .ok_or_else(|| {
                            SchemaError::validation(format!(
                                "{ctx}: unknown track native macro tracks.{tid}.macros.{tm}"
                            ))
                        })?;
                    let mapped = map_macro_param(&spec.value, b, &ctx)?;
                    mapped.validate(0.0, 1.0, &ctx)?;
                    record_write(
                        format!("tracks.{tid}.macros.{tm}.value"),
                        proj_key.clone(),
                        mapped.clone(),
                        true,
                        &ctx,
                    )?;
                    macro_chain_parent
                        .insert(format!("tracks.{tid}.macros.{tm}"), proj_key.clone());
                    target_spec.value = mapped;
                } else if parts.len() == 5
                    && parts[0] == "buses"
                    && parts[2] == "macros"
                    && parts[4] == "value"
                {
                    let bid = parts[1];
                    let bm = parts[3];
                    let ctx = format!("project.macros.{mname} -> {}", b.target);
                    let target_spec = bus_native
                        .get_mut(bid)
                        .and_then(|m| m.get_mut(bm))
                        .ok_or_else(|| {
                            SchemaError::validation(format!(
                                "{ctx}: unknown bus native macro buses.{bid}.macros.{bm}"
                            ))
                        })?;
                    let mapped = map_macro_param(&spec.value, b, &ctx)?;
                    mapped.validate(0.0, 1.0, &ctx)?;
                    record_write(
                        format!("buses.{bid}.macros.{bm}.value"),
                        proj_key.clone(),
                        mapped.clone(),
                        true,
                        &ctx,
                    )?;
                    macro_chain_parent.insert(format!("buses.{bid}.macros.{bm}"), proj_key.clone());
                    target_spec.value = mapped;
                } else {
                    remaining_project_bindings.push((mname.clone(), spec.value.clone(), b.clone()));
                }
            }
        }

        // Serialize working targets lazily into JSON values for uniform path splicing
        let mut track_json: BTreeMap<String, serde_json::Value> = BTreeMap::new();
        let mut bus_json: BTreeMap<String, serde_json::Value> = BTreeMap::new();
        let mut master_json: Option<serde_json::Value> = None;

        let ensure_track_json = |tid: &str,
                                 work_tracks: &BTreeMap<String, TrackSpec>,
                                 track_json: &mut BTreeMap<String, serde_json::Value>,
                                 ctx: &str|
         -> Result<(), SchemaError> {
            if !track_json.contains_key(tid) {
                let t = work_tracks.get(tid).ok_or_else(|| {
                    SchemaError::validation(format!("{ctx}: unknown track {tid:?}"))
                })?;
                let val = serde_json::to_value(t)
                    .map_err(|e| SchemaError::validation(format!("{ctx}: serialize error: {e}")))?;
                track_json.insert(tid.to_string(), val);
            }
            Ok(())
        };

        let ensure_bus_json = |bid: &str,
                               work_buses: &BTreeMap<String, BusSpec>,
                               bus_json: &mut BTreeMap<String, serde_json::Value>,
                               ctx: &str|
         -> Result<(), SchemaError> {
            if !bus_json.contains_key(bid) {
                let b = work_buses.get(bid).ok_or_else(|| {
                    SchemaError::validation(format!("{ctx}: unknown bus {bid:?}"))
                })?;
                let val = serde_json::to_value(b)
                    .map_err(|e| SchemaError::validation(format!("{ctx}: serialize error: {e}")))?;
                bus_json.insert(bid.to_string(), val);
            }
            Ok(())
        };

        // Pass 2A: Remaining project-level macro bindings
        for (mname, val, b) in &remaining_project_bindings {
            let ctx = format!("project.macros.{mname} -> {}", b.target);
            let proj_key = format!("macros.{mname}");
            let mapped = map_macro_param(val, b, &ctx)?;
            let mapped_val = serde_json::to_value(&mapped).map_err(|e| {
                SchemaError::validation(format!("{ctx}: param serialize error: {e}"))
            })?;

            if let Some(rest) = b.target.strip_prefix("tracks.") {
                let (tid, subpath) = rest.split_once('.').ok_or_else(|| {
                    SchemaError::validation(format!("{ctx}: invalid track target {:?}", b.target))
                })?;
                ensure_track_json(tid, work_tracks, &mut track_json, &ctx)?;
                let canon_sub = splice_json_path(
                    track_json.get_mut(tid).unwrap(),
                    subpath,
                    mapped_val,
                    false,
                    &ctx,
                )?;
                record_write(
                    format!("tracks.{tid}.{canon_sub}"),
                    proj_key,
                    mapped,
                    false,
                    &ctx,
                )?;
            } else if let Some(rest) = b.target.strip_prefix("buses.") {
                let (bid, subpath) = rest.split_once('.').ok_or_else(|| {
                    SchemaError::validation(format!("{ctx}: invalid bus target {:?}", b.target))
                })?;
                ensure_bus_json(bid, work_buses, &mut bus_json, &ctx)?;
                let canon_sub = splice_json_path(
                    bus_json.get_mut(bid).unwrap(),
                    subpath,
                    mapped_val,
                    false,
                    &ctx,
                )?;
                record_write(
                    format!("buses.{bid}.{canon_sub}"),
                    proj_key,
                    mapped,
                    false,
                    &ctx,
                )?;
            } else if let Some(subpath) = b.target.strip_prefix("master.") {
                if master_json.is_none() {
                    master_json = Some(serde_json::to_value(&*work_master).map_err(|e| {
                        SchemaError::validation(format!("{ctx}: serialize master error: {e}"))
                    })?);
                }
                let canon_sub = splice_json_path(
                    master_json.as_mut().unwrap(),
                    subpath,
                    mapped_val,
                    false,
                    &ctx,
                )?;
                record_write(format!("master.{canon_sub}"), proj_key, mapped, false, &ctx)?;
            } else {
                return Err(SchemaError::validation(format!(
                    "{ctx}: project macro target must start with `tracks.`, `buses.`, or `master.`"
                )));
            }
        }

        // Pass 2B: Track-scoped native macros
        for (tid, tmap) in &track_native {
            for (mname, spec) in tmap {
                let track_key = format!("tracks.{tid}.macros.{mname}");
                for b in &spec.bindings {
                    let ctx = format!("tracks.{tid}.macros.{mname} -> {}", b.target);
                    let mapped = map_macro_param(&spec.value, b, &ctx)?;
                    let mapped_val = serde_json::to_value(&mapped).map_err(|e| {
                        SchemaError::validation(format!("{ctx}: param serialize error: {e}"))
                    })?;
                    ensure_track_json(tid, work_tracks, &mut track_json, &ctx)?;
                    let canon_sub = splice_json_path(
                        track_json.get_mut(tid).unwrap(),
                        &b.target,
                        mapped_val,
                        false,
                        &ctx,
                    )?;
                    record_write(
                        format!("tracks.{tid}.{canon_sub}"),
                        track_key.clone(),
                        mapped,
                        false,
                        &ctx,
                    )?;
                }
            }
        }

        // Pass 2C: Bus-scoped native macros
        for (bid, bmap) in &bus_native {
            for (mname, spec) in bmap {
                let bus_key = format!("buses.{bid}.macros.{mname}");
                for b in &spec.bindings {
                    let ctx = format!("buses.{bid}.macros.{mname} -> {}", b.target);
                    let mapped = map_macro_param(&spec.value, b, &ctx)?;
                    let mapped_val = serde_json::to_value(&mapped).map_err(|e| {
                        SchemaError::validation(format!("{ctx}: param serialize error: {e}"))
                    })?;
                    ensure_bus_json(bid, work_buses, &mut bus_json, &ctx)?;
                    let canon_sub = splice_json_path(
                        bus_json.get_mut(bid).unwrap(),
                        &b.target,
                        mapped_val,
                        false,
                        &ctx,
                    )?;
                    record_write(
                        format!("buses.{bid}.{canon_sub}"),
                        bus_key.clone(),
                        mapped,
                        false,
                        &ctx,
                    )?;
                }
            }
        }

        // Deserialize modified specs back into strongly-typed structs (catches invalid fields/types!)
        for (tid, val) in track_json {
            let updated: TrackSpec = serde_json::from_value(val).map_err(|e| {
                SchemaError::validation(format!(
                    "tracks.{tid}: macro binding produced invalid field or type: {e}"
                ))
            })?;
            work_tracks.insert(tid, updated);
        }
        for (bid, val) in bus_json {
            let updated: BusSpec = serde_json::from_value(val).map_err(|e| {
                SchemaError::validation(format!(
                    "buses.{bid}: macro binding produced invalid field or type: {e}"
                ))
            })?;
            work_buses.insert(bid, updated);
        }
        if let Some(val) = master_json {
            *work_master = serde_json::from_value(val).map_err(|e| {
                SchemaError::validation(format!(
                    "master: macro binding produced invalid field or type: {e}"
                ))
            })?;
        }
    }

    let ownership = if build_ownership {
        let mut direct_targets: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let mut root_leaf_targets: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();

        for (target, direct_macro, _, is_link) in &raw_records {
            direct_targets
                .entry(direct_macro.clone())
                .or_default()
                .insert(target.clone());
            if !*is_link {
                let root = macro_chain_parent
                    .get(direct_macro)
                    .cloned()
                    .unwrap_or_else(|| direct_macro.clone());
                root_leaf_targets
                    .entry(root)
                    .or_default()
                    .insert(target.clone());
            }
        }

        let mut entries: BTreeMap<String, MacroOwnershipEntry> = BTreeMap::new();
        let mut macro_targets_sets: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();

        for (target, direct_macro, effective_param, is_link) in raw_records {
            let (controlled_by, chain, other_targets) = if is_link {
                let direct_count = direct_targets.get(&direct_macro).map_or(0, BTreeSet::len);
                (
                    direct_macro.clone(),
                    vec![direct_macro.clone()],
                    direct_count.saturating_sub(1),
                )
            } else if let Some(parent) = macro_chain_parent.get(&direct_macro) {
                let root_count = root_leaf_targets.get(parent).map_or(0, BTreeSet::len);
                (
                    parent.clone(),
                    vec![parent.clone(), direct_macro.clone()],
                    root_count.saturating_sub(1),
                )
            } else {
                let root_count = root_leaf_targets
                    .get(&direct_macro)
                    .map_or(0, BTreeSet::len);
                (
                    direct_macro.clone(),
                    vec![direct_macro.clone()],
                    root_count.saturating_sub(1),
                )
            };
            let direct_other_targets = direct_targets
                .get(&direct_macro)
                .map_or(0, BTreeSet::len)
                .saturating_sub(1);

            macro_targets_sets
                .entry(controlled_by.clone())
                .or_default()
                .insert(target.clone());
            if direct_macro != controlled_by {
                macro_targets_sets
                    .entry(direct_macro.clone())
                    .or_default()
                    .insert(target.clone());
            }

            entries.insert(
                target.clone(),
                MacroOwnershipEntry {
                    target,
                    direct_macro,
                    controlled_by,
                    chain,
                    other_targets,
                    direct_other_targets,
                    effective_param,
                },
            );
        }

        let macro_targets = macro_targets_sets
            .into_iter()
            .map(|(k, v)| (k, v.into_iter().collect()))
            .collect();

        let mut post_tracks = BTreeMap::new();
        for (tid, t) in work_tracks.iter() {
            let mut val = serde_json::to_value(t).map_err(|e| {
                SchemaError::validation(format!("tracks.{tid}: serialize error: {e}"))
            })?;
            // Sync chained track macro values into post_tracks snapshot
            if let Some(tmap) = track_native.get(tid)
                && let Some(mobj) = val
                    .get_mut("macros")
                    .and_then(serde_json::Value::as_object_mut)
            {
                for (mname, spec) in tmap {
                    if let Ok(mval) = serde_json::to_value(spec) {
                        mobj.insert(mname.clone(), mval);
                    }
                }
            }
            post_tracks.insert(tid.clone(), val);
        }
        let mut post_buses = BTreeMap::new();
        for (bid, b) in work_buses.iter() {
            let mut val = serde_json::to_value(b).map_err(|e| {
                SchemaError::validation(format!("buses.{bid}: serialize error: {e}"))
            })?;
            if let Some(bmap) = bus_native.get(bid)
                && let Some(mobj) = val
                    .get_mut("macros")
                    .and_then(serde_json::Value::as_object_mut)
            {
                for (mname, spec) in bmap {
                    if let Ok(mval) = serde_json::to_value(spec) {
                        mobj.insert(mname.clone(), mval);
                    }
                }
            }
            post_buses.insert(bid.clone(), val);
        }
        let post_master = serde_json::to_value(&*work_master)
            .map_err(|e| SchemaError::validation(format!("master: serialize error: {e}")))?;
        let mut post_project_macros = BTreeMap::new();
        for (mname, spec) in project_macros_in {
            if let Ok(v) = serde_json::to_value(spec) {
                post_project_macros.insert(mname.clone(), v);
            }
        }
        let post_project_top = serde_json::to_value(authored_project).unwrap_or_default();

        let mut authored_fx = BTreeMap::new();
        for (tid, t) in &authored_project.tracks {
            authored_fx.insert(format!("tracks.{tid}"), t.fx.clone());
        }
        for (bid, b) in &authored_project.buses {
            authored_fx.insert(format!("buses.{bid}"), b.fx.clone());
        }
        authored_fx.insert("master".to_string(), authored_project.master.fx.clone());

        MacroOwnershipMap {
            entries,
            macro_targets,
            post_tracks,
            post_buses,
            post_master,
            post_project_macros,
            post_project_top,
            fx_chains: fx_chains.clone(),
            authored_fx,
        }
    } else {
        MacroOwnershipMap::default()
    };

    let c_proj = project_macros_in
        .iter()
        .map(|(k, v)| {
            (
                k.clone(),
                CanonicalMacro {
                    value: v.value.clone(),
                    bindings: v.bindings.clone(),
                },
            )
        })
        .collect();
    let c_tracks = track_native
        .into_iter()
        .map(|(tid, m)| {
            (
                tid,
                m.into_iter()
                    .map(|(k, v)| {
                        (
                            k,
                            CanonicalMacro {
                                value: v.value,
                                bindings: v.bindings,
                            },
                        )
                    })
                    .collect(),
            )
        })
        .collect();
    let c_buses = bus_native
        .into_iter()
        .map(|(bid, m)| {
            (
                bid,
                m.into_iter()
                    .map(|(k, v)| {
                        (
                            k,
                            CanonicalMacro {
                                value: v.value,
                                bindings: v.bindings,
                            },
                        )
                    })
                    .collect(),
            )
        })
        .collect();

    Ok(((c_proj, c_tracks, c_buses), ownership))
}

// ---------------------------------------------------------------------------
// Comprehensive Unit Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::param::{
        AutomationCurve, Breakpoint, CurveKind, LfoOnlySpec, LfoRate, LfoShape, LfoSpec,
    };
    use crate::tempo::{TempoCurve, TempoPoint, parse_bar_range};

    struct MockValidator;
    impl AssetValidator for MockValidator {
        fn probe_audio(&self, _path: &Path) -> Result<AudioFileMeta, String> {
            Ok(AudioFileMeta {
                channels: 2,
                frames: 48_000,
                sample_rate: 48_000,
                duration_secs: 1.0,
            })
        }
        fn load_midi_notes(
            &self,
            _path: &Path,
            _track_index: Option<usize>,
        ) -> Result<Vec<RawMidiNote>, String> {
            Ok(vec![RawMidiNote {
                beat: 0.0,
                duration_beats: 0.5,
                key: 60,
                velocity: 0.8,
                channel: 0,
            }])
        }
        fn validate_surge_fxp(
            &self,
            _path: &Path,
            _macros: &BTreeMap<String, f64>,
            _allow_bipolar: bool,
        ) -> Result<(), String> {
            Ok(())
        }
    }

    #[test]
    fn test_format1_tone_json_compiles() {
        let json = r#"{
            "format": 1, "bpm": 120, "bars": 1, "tail": 0.5,
            "tracks": {
                "Tone": {
                    "notes": [[0, 1, 69, 0.8]],
                    "stack": {"voices": [[0, 0.12, 0], [-7, 0.05, -0.8], [7, 0.05, 0.8]], "harmonics": [1, 0.42, 0.25], "seed": 1},
                    "sends": {"Room": -16}
                }
            },
            "buses": {"Room": {"fx": [{"type": "room", "seconds": 0.45, "wet": 1}]}}
        }"#;
        let doc = parse_project(json).expect("parse v1");
        let ir = compile_project(&doc, Path::new("."), Some(&MockValidator)).expect("compile v1");
        assert_eq!(ir.source_format, 1);
        assert_eq!(ir.bar_frames, 96_000);
        assert_eq!(ir.total_frames, 120_000);
        assert_eq!(ir.tracks["Tone"].source.notes().len(), 1);
        // v1 room lowers to Conv with seed 57
        match &ir.buses["Room"].fx[0].kind {
            CanonicalFxKind::Room { mode, seed, .. } => {
                assert_eq!(*mode, RoomMode::Conv);
                assert_eq!(*seed, 57);
            }
            other => panic!("expected room, got {other:?}"),
        }
    }

    #[test]
    fn test_format1_rejects_bad_hz_and_case_collision() {
        let bad_hz = r#"{
            "format": 1, "bpm": 120, "bars": 1,
            "tracks": {
                "Tone": {
                    "notes": [[0, 1, 60, 0.8]],
                    "stack": {"voices": [[0, 0.2, 0]], "harmonics": [1]},
                    "fx": [{"type": "hp", "hz": 26000}]
                }
            }
        }"#;
        let doc = parse_project(bad_hz).unwrap();
        assert!(compile_project(&doc, Path::new("."), None).is_err());

        let dup_case = r#"{
            "format": 1, "bpm": 120, "bars": 1,
            "tracks": {
                "Tone": {"notes": [[0, 1, 60, 0.8]], "stack": {"voices": [[0, 0.2, 0]], "harmonics": [1]}}
            },
            "buses": {"tone": {}}
        }"#;
        let doc2 = parse_project(dup_case).unwrap();
        assert!(compile_project(&doc2, Path::new("."), None).is_err());
    }

    #[test]
    fn test_tempo_map_linear_ramp_roundtrip_and_derivative() {
        let tm = TempoMap::from_points(
            120.0,
            &[
                TempoPoint {
                    beat: 0.0,
                    bpm: 120.0,
                    curve: TempoCurve::Linear,
                },
                TempoPoint {
                    beat: 8.0,
                    bpm: 180.0,
                    curve: TempoCurve::Step,
                },
            ],
            TimeSig::default(),
        )
        .unwrap();

        for &b in &[0.0, 1.5, 4.0, 7.99, 8.0, 12.0] {
            let t = tm.beat_to_seconds(b);
            let b_back = tm.seconds_to_beat(t);
            assert!(
                (b - b_back).abs() < 1e-9,
                "roundtrip failed for beat {b}: {b_back}"
            );
        }
        // Check analytical derivative at beat 4.0 (B=150, m=7.5 BPM/beat)
        let inc = tm.tempo_inc_per_sample(4.0, 48_000);
        let expected = 7.5 * 150.0 / (60.0 * 48_000.0);
        assert!((inc - expected).abs() < 1e-12);
        assert_eq!(tm.tempo_inc_per_sample(10.0, 48_000), 0.0);
    }

    #[test]
    fn test_param_curves_lfo_and_deny_unknown_fields() {
        let p = Param::Curve(AutomationCurve {
            points: vec![
                Breakpoint {
                    beat: 0.0,
                    value: 100.0,
                    curve: CurveKind::Exp,
                    tension: None,
                },
                Breakpoint {
                    beat: 2.0,
                    value: 400.0,
                    curve: CurveKind::SCurve,
                    tension: None,
                },
                Breakpoint {
                    beat: 4.0,
                    value: 100.0,
                    curve: CurveKind::Step,
                    tension: None,
                },
                Breakpoint {
                    beat: 6.0,
                    value: 250.0,
                    curve: CurveKind::Linear,
                    tension: None,
                },
            ],
            lfo: None,
        });
        p.validate(20.0, 20_000.0, "hz").unwrap();
        // Exp midpoint of 100..400 is geometric mean 200.0
        assert!((p.eval_at(1.0, 0.5, (20.0, 20_000.0)) - 200.0).abs() < 1e-9);
        // SCurve midpoint is exact 250.0
        assert!((p.eval_at(3.0, 1.5, (20.0, 20_000.0)) - 250.0).abs() < 1e-9);
        // Step holds 100 until beat 6.0
        assert!((p.eval_at(5.99, 2.995, (20.0, 20_000.0)) - 100.0).abs() < 1e-9);
        assert_eq!(p.step_transition_beats(), vec![6.0]);

        // LfoOnly with typo field must fail deserialization (#9)
        let bad_lfo = r#"{"lfo": {"shape": "sine", "rate": {"beats": 1.0}, "center": 500, "depth": 100}, "typo": 1}"#;
        assert!(serde_json::from_str::<Param>(bad_lfo).is_err());

        // Empty points rejected (#9)
        let empty = Param::Curve(AutomationCurve {
            points: vec![],
            lfo: None,
        });
        assert!(empty.validate(0.0, 1.0, "x").is_err());

        // Non-positive LfoRate rejected (#9)
        let bad_rate = Param::LfoOnly(LfoOnlySpec {
            lfo: LfoSpec {
                shape: LfoShape::Sine,
                rate: LfoRate::Beats { beats: 0.0 },
                center: 100.0,
                depth: 10.0,
                phase: 0.0,
                seed: 0,
                clamp: None,
            },
        });
        assert!(bad_rate.validate(0.0, 1000.0, "x").is_err());
    }

    #[test]
    fn test_format2_full_pipeline_sections_steps_modular_and_cycles() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("kick.wav"), b"mock").unwrap();
        std::fs::write(dir.path().join("snare.wav"), b"mock").unwrap();

        let json = r#"{
            "format": 2,
            "bpm": 174,
            "sections": [{"name": "intro", "bars": 2}, {"name": "drop", "bars": 2}],
            "patterns": {
                "drums": {
                    "length_beats": 4,
                    "steps": {
                        "step_beats": 0.25,
                        "lanes": {
                            "kick":  "X... | .... | ..X. | ....",
                            "snare": ".... | X~.. | .... | x..."
                        }
                    }
                },
                "bass": {
                    "length_beats": 4,
                    "notes": [{"beat": 0, "dur": 2, "key": "F1", "vel": 0.9}]
                }
            },
            "tracks": {
                "Drums": {
                    "sampler": {
                        "zones": [
                            {"name": "kick",  "file": "kick.wav",  "key": 36},
                            {"name": "snare", "file": "snare.wav", "key": 38}
                        ]
                    },
                    "clips": [{"pattern": "drums", "start_beat": 0, "repeat": 4, "humanize": {"timing_ms": 5, "velocity": 0.1, "seed": 42}}],
                    "output": "DrumBus"
                },
                "Bass": {
                    "modular": {
                        "polyphony": "mono",
                        "glide_ms": 20,
                        "nodes": {
                            "p": {"type": "pitch"},
                            "env": {"type": "adsr"},
                            "fm": {"type": "fm_osc", "freq": "p", "index": 1.2},
                            "out": {"type": "math", "op": "mul", "a": "fm", "b": "env"}
                        },
                        "output": "out"
                    },
                    "clips": [{"pattern": "bass", "start_beat": 0, "repeat": 4, "transpose": 12}],
                    "fx": [
                        {"id": "sub_mono", "type": "image", "hz": 150, "low": 0.0, "high": 1.1},
                        {"id": "sc_duck", "type": "duck", "sidechain": {"source": "DrumBus", "tap": "post_fader"}}
                    ]
                }
            },
            "buses": {
                "DrumBus": {"fx": [{"id": "glue", "type": "compress"}]}
            },
            "master": {
                "fx": [{"id": "master_lim", "type": "limit", "ceiling_dbtp": -1.0}]
            }
        }"#;

        let doc = parse_project(json).expect("parse v2");
        let ir = compile_project(&doc, dir.path(), Some(&MockValidator)).expect("compile v2");
        assert_eq!(ir.total_bars, 4);
        assert_eq!(ir.sections.len(), 2);
        assert_eq!(ir.sections[1].start_bar, 3);
        assert_eq!(ir.sections[1].end_bar, 5);
        // Verify beat-0 kick stayed >= 0 after humanize jitter
        for ev in ir.tracks["Drums"].source.notes() {
            assert!(ev.beat >= 0.0);
        }
        // Verify tie extended snare duration to 0.5 beats
        assert!(
            ir.tracks["Drums"]
                .source
                .notes()
                .iter()
                .any(|n| n.key == 38 && (n.duration_beats - 0.5).abs() < 1e-9)
        );
        // Verify transpose +12 on F1 (29) -> F2 (41)
        assert_eq!(ir.tracks["Bass"].source.notes()[0].key, 41);
    }

    #[test]
    fn test_rejects_numeric_fx_id_cycle_and_out_of_range_transpose() {
        // Purely numeric FX ID rejected (#9)
        let bad_fx = r#"{
            "format": 2, "bpm": 120, "bars": 2,
            "tracks": {
                "T": {
                    "stack": {"voices": [[0, 0.2, 0]], "harmonics": [1]},
                    "notes": [[0, 1, 60, 0.8]],
                    "fx": [{"id": "0", "type": "gain", "db": -3}]
                }
            }
        }"#;
        assert!(compile_project(&parse_project(bad_fx).unwrap(), Path::new("."), None).is_err());

        // Bus routing cycle detected with path
        let cyclic = r#"{
            "format": 2, "bpm": 120, "bars": 2,
            "tracks": {
                "T": {"stack": {"voices": [[0, 0.2, 0]], "harmonics": [1]}, "notes": [[0, 1, 60, 0.8]], "output": "BusA"}
            },
            "buses": {
                "BusA": {"output": "BusB"},
                "BusB": {"output": "BusA"}
            }
        }"#;
        let err =
            compile_project(&parse_project(cyclic).unwrap(), Path::new("."), None).unwrap_err();
        assert!(matches!(err, SchemaError::CycleDetected { .. }));

        // Out-of-range transpose fails instead of clamping (#9)
        let bad_tp = r#"{
            "format": 2, "bpm": 120, "bars": 2,
            "tracks": {
                "T": {
                    "stack": {"voices": [[0, 0.2, 0]], "harmonics": [1]},
                    "clips": [{"notes": [[0, 1, 120, 0.8]], "start_beat": 0, "transpose": 12}]
                }
            }
        }"#;
        assert!(compile_project(&parse_project(bad_tp).unwrap(), Path::new("."), None).is_err());
    }

    #[test]
    fn test_bar_range_and_json_schema() {
        let r1 = parse_bar_range("5..9", 16).unwrap();
        assert_eq!(r1.start_bar, 5);
        assert_eq!(r1.end_bar, 9);
        assert_eq!(r1.len_bars(), 4);
        assert_eq!(parse_bar_range("5..=8", 16).unwrap(), r1);
        assert_eq!(parse_bar_range("5", 16).unwrap().len_bars(), 1);
        assert!(parse_bar_range("0..4", 16).is_err());
        assert!(parse_bar_range("5..18", 16).is_err());

        let schema = json_schema();
        let rendered = serde_json::to_string(&schema).unwrap();
        assert!(rendered.contains("ProjectV2"));
        assert!(rendered.contains("ModularNodeSpec"));
    }

    #[test]
    fn test_note_name_parsing() {
        assert_eq!(parse_note_name("C4").unwrap(), 60);
        assert_eq!(parse_note_name("A4").unwrap(), 69);
        assert_eq!(parse_note_name("F#2").unwrap(), 42);
        assert_eq!(parse_note_name("Bb3").unwrap(), 58);
        assert_eq!(parse_note_name("C-1").unwrap(), 0);
        assert_eq!(parse_note_name("G9").unwrap(), 127);
        assert!(parse_note_name("C10").is_err());
    }

    #[test]
    fn test_subgraphs_drum_rack_expressive_nodes_and_cycles() {
        let json = r#"{
            "format": 2,
            "bpm": 140,
            "bars": 2,
            "subgraphs": {
                "sat_stage": {
                    "inputs": ["sig"],
                    "params": { "drive": 4.0 },
                    "nodes": {
                        "sat": { "type": "saturate", "input": "$sig", "drive_db": "$drive", "trim_db": -1.0, "oversample": 2 }
                    },
                    "output": "sat"
                },
                "sync_voice": {
                    "inputs": ["pitch_in", "vel_in"],
                    "params": { "cutoff": 2200.0, "drive": 6.0 },
                    "nodes": {
                        "master": { "type": "osc", "wave": "saw", "freq": "$pitch_in", "retrigger": true },
                        "slave_f": { "type": "math", "op": "scale_offset", "a": "$pitch_in", "scale": 2.5, "offset": 0.0 },
                        "slave": { "type": "osc", "wave": "saw", "freq": "slave_f", "sync_in": "master", "retrigger": true },
                        "flt": { "type": "svf", "input": "slave", "mode": "lp", "hz": "$cutoff", "q": 1.4 },
                        "drv": {
                            "type": "subgraph",
                            "name": "sat_stage",
                            "inputs": { "sig": "flt" },
                            "params": { "drive": "$drive" }
                        },
                        "vca": { "type": "math", "op": "mul", "a": "drv", "b": "$vel_in" }
                    },
                    "output": "vca"
                }
            },
            "patterns": {
                "kit_pat": {
                    "length_beats": 4,
                    "steps": {
                        "step_beats": 0.5,
                        "lanes": {
                            "kick": "X...x...",
                            "open_hat": "..x.....",
                            "closed_hat": "....X..."
                        }
                    }
                }
            },
            "tracks": {
                "Lead": {
                    "modular": {
                        "polyphony": "mono",
                        "glide_ms": 60,
                        "slide_only": true,
                        "nodes": {
                            "p": { "type": "pitch" },
                            "v": { "type": "velocity", "curve": 1.2, "min": 0.2, "max": 1.0 },
                            "kt": { "type": "key_track", "root_midi": 60, "scale": 800, "offset": 1600 },
                            "body": {
                                "type": "subgraph",
                                "name": "sync_voice",
                                "inputs": { "pitch_in": "p", "vel_in": "v" },
                                "params": { "cutoff": "kt", "drive": 8.0 }
                            }
                        },
                        "output": "body"
                    },
                    "clips": [
                        {
                            "notes": [
                                { "beat": 0.0, "dur": 1.0, "key": "D4", "vel": 0.9 },
                                { "beat": 1.0, "dur": 1.0, "key": "A4", "vel": 1.0, "slide": true }
                            ],
                            "start_beat": 0.0,
                            "repeat": 2,
                            "loop_beats": 2.0
                        }
                    ]
                },
                "Kit": {
                    "drum_rack": {
                        "pads": [
                            {
                                "name": "kick",
                                "key": "C1",
                                "modular": {
                                    "nodes": {
                                        "p": { "type": "pitch" },
                                        "o": { "type": "osc", "wave": "sine", "freq": "p", "retrigger": true },
                                        "s": { "type": "subgraph", "name": "sat_stage", "inputs": { "sig": "o" } }
                                    },
                                    "output": "s"
                                }
                            },
                            {
                                "name": "open_hat",
                                "key": "A#1",
                                "choke_group": "hats",
                                "choke_fade_ms": 4.0,
                                "modular": {
                                    "nodes": {
                                        "n": { "type": "osc", "wave": "white_noise", "freq": 1000 }
                                    },
                                    "output": "n"
                                }
                            },
                            {
                                "name": "closed_hat",
                                "key": "F#1",
                                "choke_group": "hats",
                                "modular": {
                                    "nodes": {
                                        "n": { "type": "osc", "wave": "white_noise", "freq": 1000 }
                                    },
                                    "output": "n"
                                }
                            }
                        ]
                    },
                    "clips": [
                        { "pattern": "kit_pat", "start_beat": 0, "repeat": 2 }
                    ]
                }
            }
        }"#;

        let doc = parse_project(json).expect("parse subgraph + drum_rack project");
        let ir = compile_project(&doc, Path::new("."), None).expect("compile project");

        // Lead modular graph must be completely flattened (no Subgraph nodes left)
        match &ir.tracks["Lead"].source {
            CanonicalSource::Modular { spec, notes } => {
                assert!(spec.slide_only);
                assert!(
                    !spec
                        .nodes
                        .values()
                        .any(|n| matches!(n, ModularNodeSpec::Subgraph { .. }))
                );
                assert!(spec.nodes.contains_key("body__drv__sat"));
                assert_eq!(spec.output, "body__vca");
                // Clip repeated twice: 4 notes, indices 1 and 3 must preserve slide=true
                assert_eq!(notes.len(), 4);
                assert!(!notes[0].slide);
                assert!(notes[1].slide);
                assert!(!notes[2].slide);
                assert!(notes[3].slide);
            }
            other => panic!("Expected Modular source, got {other:?}"),
        }

        // Kit drum_rack pads expanded and step-grid lanes mapped to C1(24), F#1(30), A#1(34)
        match &ir.tracks["Kit"].source {
            CanonicalSource::DrumRack { spec, notes } => {
                assert_eq!(spec.pads.len(), 3);
                assert!(spec.pads[0].modular.nodes.contains_key("s__sat"));
                assert!(notes.iter().any(|n| n.key == 24));
                assert!(notes.iter().any(|n| n.key == 30));
                assert!(notes.iter().any(|n| n.key == 34));
            }
            other => panic!("Expected DrumRack source, got {other:?}"),
        }

        // Recursive subgraph cycle A -> B -> A must fail with CycleDetected
        let cyclic_sg = r#"{
            "format": 2, "bpm": 120, "bars": 1,
            "subgraphs": {
                "a": { "nodes": { "b_call": { "type": "subgraph", "name": "b" } }, "output": "b_call" },
                "b": { "nodes": { "a_call": { "type": "subgraph", "name": "a" } }, "output": "a_call" }
            },
            "tracks": {
                "T": {
                    "modular": { "nodes": { "x": { "type": "subgraph", "name": "a" } }, "output": "x" },
                    "notes": [[0, 1, 60, 0.8]]
                }
            }
        }"#;
        let err =
            compile_project(&parse_project(cyclic_sg).unwrap(), Path::new("."), None).unwrap_err();
        assert!(matches!(err, SchemaError::CycleDetected { .. }));

        // Missing required subgraph input must fail validation
        let missing_in = r#"{
            "format": 2, "bpm": 120, "bars": 1,
            "subgraphs": {
                "g": { "inputs": ["sig"], "nodes": { "f": { "type": "svf", "input": "$sig", "mode": "lp", "hz": 1000 } }, "output": "f" }
            },
            "tracks": {
                "T": {
                    "modular": { "nodes": { "x": { "type": "subgraph", "name": "g" } }, "output": "x" },
                    "notes": [[0, 1, 60, 0.8]]
                }
            }
        }"#;
        assert!(
            compile_project(&parse_project(missing_in).unwrap(), Path::new("."), None).is_err()
        );
    }

    #[test]
    fn per_note_bend_validation_and_eval() {
        let json = r#"{
            "format": 2,
            "bpm": 120,
            "bars": 2,
            "patterns": {
                "p": {
                    "length_beats": 4,
                    "notes": [
                        {
                            "beat": 0, "dur": 1, "key": "C4", "vel": 0.9,
                            "bend": [[0.0, -200.0], [0.04, -200.0], [0.08, 0.0]]
                        },
                        {
                            "beat": 1, "dur": 1, "key": "D4", "vel": 0.85,
                            "bend": {
                                "unit": "beats",
                                "points": [
                                    {"time": 0.0, "cents": 0.0, "curve": "exp", "tension": 3.0},
                                    {"time": 0.5, "cents": -3200.0}
                                ]
                            }
                        },
                        [2, 1, 64, 0.8]
                    ]
                }
            },
            "tracks": {
                "Lead": {
                    "stack": { "voices": [[0, 1, 0]], "harmonics": [1.0] },
                    "clips": [{ "pattern": "p", "start_beat": 0, "repeat": 2 }]
                }
            }
        }"#;
        let doc = parse_project(json).expect("parse per-note bend");
        let ir = compile_project(&doc, Path::new("."), None).expect("compile per-note bend");
        let notes = ir.tracks["Lead"].source.notes();
        assert_eq!(notes.len(), 6);
        let b0 = notes[0].bend.as_ref().expect("compact bend preserved");
        assert_eq!(b0.unit, NoteBendTimeUnit::Seconds);
        assert_eq!(b0.points.len(), 3);
        assert!((b0.eval_at(0.0, 0.0) - (-200.0)).abs() < 1e-12);
        assert!((b0.eval_at(0.06, 0.0) - (-100.0)).abs() < 1e-12);
        assert!((b0.eval_at(0.2, 0.0) - 0.0).abs() < 1e-12);
        assert_eq!(notes[3].bend, notes[0].bend);
        let b1 = notes[1].bend.as_ref().expect("detailed bend preserved");
        assert_eq!(b1.unit, NoteBendTimeUnit::Beats);
        assert!((b1.eval_at(99.0, 0.5) - (-3200.0)).abs() < 1e-12);
        assert!(notes[2].bend.is_none());
        let note2_json = serde_json::to_string(&notes[2]).unwrap();
        assert!(
            !note2_json.contains("bend"),
            "unexpected bend in {note2_json}"
        );

        for bad_bend in [
            "[]",
            "[[0.05, 0], [0.05, 100]]",
            "[[0.1, 0], [0.05, 100]]",
            "[[0.0, -5000]]",
            r#"{"points": [{"time": 0, "cents": 0, "tension": 0.1}]}"#,
        ] {
            let bad = format!(
                r#"{{"format":2,"bpm":120,"bars":1,"tracks":{{"T":{{"stack":{{"voices":[[0,1,0]],"harmonics":[1.0]}},"notes":[{{"beat":0,"dur":1,"key":60,"vel":0.8,"bend":{bad_bend}}}]}}}}}}"#
            );
            let parsed = parse_project(&bad).expect("json syntax valid");
            assert!(
                compile_project(&parsed, Path::new("."), None).is_err(),
                "expected validation error for bend={bad_bend}"
            );
        }
    }

    #[test]
    fn test_env_curve_tension_validation_and_interpolate_guards() {
        use crate::param::interpolate_segment;

        // Guard against 0/0 or Inf/Inf NaN in interpolate_segment
        for curve in [CurveKind::Exp, CurveKind::Log] {
            for k in [Some(0.0), Some(-1e-9), Some(1000.0), Some(f64::NAN)] {
                let v = interpolate_segment(0.0, 1.0, 0.5, curve, k);
                assert!(v.is_finite(), "curve={curve:?} k={k:?} gave non-finite {v}");
            }
        }

        for bad_tension in ["0.0", "0.1", "32.0"] {
            let json = format!(
                r#"{{
                    "format": 2, "bpm": 120, "bars": 1,
                    "tracks": {{
                        "M": {{
                            "notes": [[0, 1, 60, 0.8]],
                            "modular": {{
                                "nodes": {{
                                    "env": {{"type": "env_curve", "points": [
                                        {{"beat": 0.0, "value": 0.0, "curve": "exp", "tension": {bad_tension}}},
                                        {{"beat": 1.0, "value": 1.0}}
                                    ]}},
                                    "osc": {{"type": "osc", "wave": "sine", "freq": 220}}
                                }},
                                "output": "osc"
                            }}
                        }}
                    }}
                }}"#
            );
            let doc = parse_project(&json).unwrap();
            assert!(
                compile_project(&doc, Path::new("."), None).is_err(),
                "expected EnvCurve tension={bad_tension} to fail validation"
            );
        }
    }

    #[test]
    fn test_direct_track_notes_apply_probability_deterministically() {
        let mut notes = Vec::new();
        // Keep one guaranteed anchor note plus 32 probability=0.0 notes and 32 probability=0.5 notes
        notes.push(
            r#"{"beat": 0.0, "dur": 0.25, "key": 60, "vel": 0.9, "probability": 1.0}"#.to_string(),
        );
        for i in 0..32 {
            let beat = 0.25 + (i as f64) * 0.1;
            notes.push(format!(
                r#"{{"beat": {beat:.2}, "dur": 0.05, "key": 62, "vel": 0.8, "probability": 0.0}}"#
            ));
            notes.push(format!(
                r#"{{"beat": {beat:.2}, "dur": 0.05, "key": 64, "vel": 0.8, "probability": 0.5}}"#
            ));
        }
        let json = format!(
            r#"{{
                "format": 2, "bpm": 120, "bars": 2,
                "tracks": {{
                    "T": {{
                        "stack": {{"voices": [[0, 1, 0]], "harmonics": [1.0]}},
                        "notes": [{}]
                    }}
                }}
            }}"#,
            notes.join(",")
        );
        let doc = parse_project(&json).unwrap();
        let ir1 = compile_project(&doc, Path::new("."), None).unwrap();
        let ir2 = compile_project(&doc, Path::new("."), None).unwrap();
        let n1 = ir1.tracks["T"].source.notes();
        let n2 = ir2.tracks["T"].source.notes();
        assert_eq!(n1, n2, "direct note probability must be deterministic");
        assert!(n1.iter().any(|n| n.key == 60));
        assert!(
            !n1.iter().any(|n| n.key == 62),
            "probability: 0.0 notes must never survive"
        );
        let half_count = n1.iter().filter(|n| n.key == 64).count();
        assert!(
            (1..32).contains(&half_count),
            "expected partial subset for probability=0.5, got {half_count}"
        );
    }

    #[test]
    fn test_frame_to_bar_beat_monotonic_on_odd_meters_and_rollover() {
        let sr = 48_000u32;
        for ts in [
            TimeSig { num: 7, den: 8 },
            TimeSig { num: 5, den: 16 },
            TimeSig { num: 4, den: 4 },
        ] {
            let tm = TempoMap::constant(120.0, ts).unwrap();
            let mut prev_key = (0u32, 0u32, 0u32);
            for step in 0..=400 {
                let beat = (step as f64) * 0.025;
                let frame = tm.beat_to_frame(beat, sr);
                let bb = tm.frame_to_bar_beat(frame, sr);
                let parts: Vec<u32> = bb
                    .formatted
                    .split('.')
                    .map(|p| p.parse().unwrap())
                    .collect();
                let key = (parts[0], parts[1], parts[2]);
                assert!(
                    key >= prev_key,
                    "non-monotonic bar_beat on {}/{}: {:?} after {:?} at beat {beat}",
                    ts.num,
                    ts.den,
                    bb.formatted,
                    prev_key
                );
                assert_eq!(bb.bar, parts[0]);
                assert!(
                    bb.beat_in_bar >= 1.0 && bb.beat_in_bar <= tm.beats_per_bar() + 1.0,
                    "beat_in_bar out of range: {bb:?}"
                );
                prev_key = key;
            }
        }
        // Specific regression: 7/8 beat 2.999 must stay in bar 1 ("1.4.00"), not jump to "2.1.00"
        let tm78 = TempoMap::constant(120.0, TimeSig { num: 7, den: 8 }).unwrap();
        let f_before = tm78.beat_to_frame(2.999, sr);
        let f_at = tm78.beat_to_frame(3.0, sr);
        assert_eq!(tm78.frame_to_bar_beat(f_before, sr).formatted, "1.4.00");
        assert_eq!(tm78.frame_to_bar_beat(f_at, sr).formatted, "1.4.00");
        // Rollover at 3.499 -> bar 2, beat_in_bar = 1.0, formatted = "2.1.00"
        let f_roll = tm78.beat_to_frame(3.499, sr);
        let bb_roll = tm78.frame_to_bar_beat(f_roll, sr);
        assert_eq!(bb_roll.bar, 2);
        assert_eq!(bb_roll.formatted, "2.1.00");
        assert!((bb_roll.beat_in_bar - 1.0).abs() < 1e-9);
    }

    #[test]
    fn test_is_filesystem_plugin_path_case_insensitive_clap() {
        assert!(is_filesystem_plugin_path("MySynth.CLAP"));
        assert!(is_filesystem_plugin_path("MySynth.clap"));
        assert!(!is_filesystem_plugin_path("org.surge-synth-team.surge-xt"));
    }

    #[test]
    fn test_phase2_fx_chains_expansion_overrides_wet_wrap_and_cycles() {
        let json = r#"{
            "format": 2, "bpm": 120, "bars": 2,
            "fx_chains": {
                "grit": {
                    "params": {
                        "drive": "sat.drive",
                        "cut": ["hp.hz", "lp.hz"]
                    },
                    "fx": [
                        {"id": "hp", "type": "hp", "hz": 100},
                        {"id": "sat", "type": "saturate", "drive": 4.0, "oversample": 2},
                        {"id": "lp", "type": "lp", "hz": 12000}
                    ]
                }
            },
            "tracks": {
                "Lead": {
                    "stack": {"voices": [[0, 1, 0]], "harmonics": [1.0]},
                    "notes": [[0, 2, 60, 0.9]],
                    "fx": [
                        {"id": "c_flat", "type": "fx_chain", "name": "grit", "params": {"drive": 9.5}},
                        {"id": "c_wet", "type": "fx_chain", "name": "grit", "wet": 0.4, "params": {"cut": 800}}
                    ]
                }
            }
        }"#;
        let ir = compile_project(&parse_project(json).unwrap(), Path::new("."), None).unwrap();
        let fx = &ir.tracks["Lead"].fx;
        // Flat splice produced 3 prefixed slots + 1 parallel-wrapped wet slot = 4 total
        assert_eq!(fx.len(), 4);
        assert_eq!(fx[0].id, "c_flat__hp");
        assert_eq!(fx[1].id, "c_flat__sat");
        assert_eq!(fx[2].id, "c_flat__lp");
        match &fx[1].kind {
            CanonicalFxKind::Saturate { drive, .. } => {
                assert_eq!(drive.as_constant(), Some(9.5));
            }
            other => panic!("expected saturate, got {other:?}"),
        }
        assert_eq!(fx[3].id, "c_wet");
        assert_eq!(fx[3].wet.as_constant(), Some(0.4));
        match &fx[3].kind {
            CanonicalFxKind::Parallel { branches, .. } => {
                assert_eq!(branches.len(), 1);
                assert_eq!(branches[0].fx.len(), 3);
                match &branches[0].fx[0].kind {
                    CanonicalFxKind::Hp { hz, .. } => assert_eq!(hz.as_constant(), Some(800.0)),
                    other => panic!("expected hp, got {other:?}"),
                }
                match &branches[0].fx[2].kind {
                    CanonicalFxKind::Lp { hz, .. } => assert_eq!(hz.as_constant(), Some(800.0)),
                    other => panic!("expected lp, got {other:?}"),
                }
            }
            other => panic!("expected wrapped parallel, got {other:?}"),
        }

        // Cycle detection in fx_chains
        let cyclic = r#"{
            "format": 2, "bpm": 120, "bars": 1,
            "fx_chains": {
                "a": {"fx": [{"type": "fx_chain", "name": "b"}]},
                "b": {"fx": [{"type": "fx_chain", "name": "a"}]}
            },
            "tracks": {
                "T": {"stack": {"voices": [[0, 1, 0]], "harmonics": [1.0]}, "notes": [[0, 1, 60, 0.8]]}
            }
        }"#;
        let err =
            compile_project(&parse_project(cyclic).unwrap(), Path::new("."), None).unwrap_err();
        assert!(
            matches!(err, SchemaError::CycleDetected { .. }),
            "expected CycleDetected, got {err:?}"
        );
    }

    #[test]
    fn test_phase2_containers_sidechain_hoisting_clap_rejection_and_multiband_wet() {
        let json = r#"{
            "format": 2, "bpm": 120, "bars": 2,
            "tracks": {
                "Kick": {
                    "stack": {"voices": [[0, 1, 0]], "harmonics": [1.0]},
                    "notes": [[0, 0.5, 36, 1.0]],
                    "output": "none"
                },
                "Bass": {
                    "stack": {"voices": [[0, 1, 0]], "harmonics": [1.0]},
                    "notes": [[0, 4, 36, 0.9]],
                    "fx": [
                        {
                            "id": "mb",
                            "type": "multiband_split",
                            "low_hz": 150,
                            "high_hz": 2500,
                            "wet": 0.6,
                            "low": {"fx": [{"type": "duck", "key": "Kick", "depth": 12}]},
                            "mid": {"gain": 1.5, "fx": [{"type": "saturate", "drive": 6}]},
                            "high": {"mute": false, "fx": [{"type": "dynamic_eq", "key": "Kick", "bands": [{"hz": 4000}]}]}
                        },
                        {
                            "id": "ms",
                            "type": "mid_side",
                            "mid": {"fx": [{"type": "eq", "oversample": 2, "bands": [{"mode": "bell", "hz": 12000, "db": 3}]}]},
                            "side": {"gain": 2.0, "fx": [{"type": "hp", "hz": 180}]}
                        },
                        {
                            "id": "par",
                            "type": "parallel",
                            "dry_db": -3.0,
                            "branches": [
                                {"id": "crush", "gain": -6.0, "phase_invert": true, "fx": [{"type": "clipper", "oversample": 2}]}
                            ]
                        }
                    ]
                }
            }
        }"#;
        let ir = compile_project(&parse_project(json).unwrap(), Path::new("."), None).unwrap();
        // output: "none" lowers to None and emits zero MainRoute edges for Kick
        assert_eq!(ir.tracks["Kick"].output, None);
        assert!(
            !ir.dag
                .audio_edges
                .iter()
                .any(|e| e.from == NodeId::Track("Kick".into()))
        );
        // MultibandSplit hoists matching Kick/Dry sidechain to outer slot & keeps outer wet = 1.0
        let mb = &ir.tracks["Bass"].fx[0];
        assert_eq!(mb.wet.as_constant(), Some(1.0));
        assert_eq!(
            mb.sidechain,
            Some(CanonicalSidechain {
                source: NodeId::Track("Kick".into()),
                tap: SidechainTap::Dry,
            })
        );
        match &mb.kind {
            CanonicalFxKind::MultibandSplit { wet, .. } => assert_eq!(wet.as_constant(), Some(0.6)),
            other => panic!("expected MultibandSplit, got {other:?}"),
        }
        assert_eq!(ir.dag.sidechain_edges.len(), 1);
        assert_eq!(ir.dag.sidechain_edges[0].fx_index, 0);

        // CLAP inside container rejected
        let clap_in_par = r#"{
            "format": 2, "bpm": 120, "bars": 1,
            "tracks": {
                "T": {
                    "stack": {"voices": [[0, 1, 0]], "harmonics": [1.0]},
                    "notes": [[0, 1, 60, 0.8]],
                    "fx": [{
                        "type": "parallel",
                        "branches": [{"fx": [{"type": "clap", "plugin": "org.example.fx"}]}]
                    }]
                }
            }
        }"#;
        assert!(
            compile_project(&parse_project(clap_in_par).unwrap(), Path::new("."), None).is_err()
        );

        // Conflicting external sidechains in one container rejected
        let conflict_sc = r#"{
            "format": 2, "bpm": 120, "bars": 1,
            "tracks": {
                "K1": {"stack": {"voices": [[0, 1, 0]], "harmonics": [1.0]}, "notes": [[0, 1, 36, 0.8]]},
                "K2": {"stack": {"voices": [[0, 1, 0]], "harmonics": [1.0]}, "notes": [[0, 1, 38, 0.8]]},
                "B": {
                    "stack": {"voices": [[0, 1, 0]], "harmonics": [1.0]},
                    "notes": [[0, 1, 48, 0.8]],
                    "fx": [{
                        "type": "mid_side",
                        "mid": {"fx": [{"type": "duck", "key": "K1"}]},
                        "side": {"fx": [{"type": "duck", "key": "K2"}]}
                    }]
                }
            }
        }"#;
        assert!(
            compile_project(&parse_project(conflict_sc).unwrap(), Path::new("."), None).is_err()
        );

        // Reserved track/bus name "none" rejected
        let reserved = r#"{
            "format": 2, "bpm": 120, "bars": 1,
            "tracks": {"none": {"stack": {"voices": [[0, 1, 0]], "harmonics": [1.0]}, "notes": [[0, 1, 60, 0.8]]}}
        }"#;
        assert!(compile_project(&parse_project(reserved).unwrap(), Path::new("."), None).is_err());
    }

    #[test]
    fn test_phase2_native_macros_chaining_curves_and_conflicts() {
        let json = r#"{
            "format": 2, "bpm": 120, "bars": 2,
            "macros": {
                "energy": {
                    "value": 0.5,
                    "bindings": [
                        {"target": "tracks.Lead.macros.bite.value", "min": 0.0, "max": 1.0},
                        {"target": "master.gain", "min": -6.0, "max": 0.0}
                    ]
                }
            },
            "tracks": {
                "Lead": {
                    "notes": [[0, 2, 60, 0.9]],
                    "sends": {"Verb": -18.0},
                    "modular": {
                        "nodes": {
                            "p": {"type": "pitch"},
                            "o": {"type": "osc", "wave": "saw", "freq": "p"},
                            "f": {"type": "svf", "input": "o", "mode": "lp", "hz": 400}
                        },
                        "output": "f"
                    },
                    "fx": [
                        {"id": "sat", "type": "saturate", "drive": 0.0}
                    ],
                    "macros": {
                        "bite": {
                            "value": 0.0,
                            "bindings": [
                                {"target": "modular.nodes.f.hz", "min": 200.0, "max": 8000.0, "curve": "exp"},
                                {"target": "fx.sat.drive", "min": 12.0, "max": 0.0},
                                {"target": "sends.Verb", "min": -24.0, "max": -6.0}
                            ]
                        }
                    }
                }
            },
            "buses": {
                "Verb": {
                    "output": "master",
                    "fx": [{"id": "rm", "type": "room", "seconds": 1.0, "wet": 0.5}],
                    "macros": {
                        "space": {
                            "value": {"lfo": {"shape": "sine", "rate": {"beats": 4}, "center": 0.5, "depth": 0.25}},
                            "bindings": [{"target": "fx.rm.wet", "min": 0.8, "max": 0.2}]
                        }
                    }
                }
            }
        }"#;
        let ir = compile_project(&parse_project(json).unwrap(), Path::new("."), None).unwrap();
        // Project macro energy=0.5 -> master.gain = -3.0 dB & Lead.macros.bite.value = 0.5
        assert!((ir.master.gain.as_constant().unwrap() - (-3.0)).abs() < 1e-9);
        assert_eq!(ir.macros["energy"].value.as_constant(), Some(0.5));
        assert_eq!(
            ir.tracks["Lead"].macros["bite"].value.as_constant(),
            Some(0.5)
        );
        // bite=0.5: exp(200..8000) = sqrt(200*8000) = 1264.911...; inverted sat.drive = 6.0; send = -15.0
        match &ir.tracks["Lead"].source {
            CanonicalSource::Modular { spec, .. } => match &spec.nodes["f"] {
                ModularNodeSpec::Svf {
                    hz: SignalOrParam::Param(p),
                    ..
                } => {
                    let expected = (200.0_f64 * 8000.0_f64).sqrt();
                    assert!((p.as_constant().unwrap() - expected).abs() < 1e-6);
                }
                other => panic!("expected svf, got {other:?}"),
            },
            other => panic!("expected modular, got {other:?}"),
        }
        match &ir.tracks["Lead"].fx[0].kind {
            CanonicalFxKind::Saturate { drive, .. } => {
                assert!((drive.as_constant().unwrap() - 6.0).abs() < 1e-9);
            }
            other => panic!("expected saturate, got {other:?}"),
        }
        assert!(
            (ir.tracks["Lead"].sends["Verb"].gain.as_constant().unwrap() - (-15.0)).abs() < 1e-9
        );
        // Inverted LFO macro on Verb room.wet: center=0.5 -> 0.5, depth=0.25*0.6=0.15, phase+=0.5
        match &ir.buses["Verb"].fx[0].wet {
            Param::LfoOnly(spec) => {
                assert!((spec.lfo.center - 0.5).abs() < 1e-9);
                assert!((spec.lfo.depth - 0.15).abs() < 1e-9);
                assert!((spec.lfo.phase - 0.5).abs() < 1e-9);
            }
            other => panic!("expected LfoOnly wet, got {other:?}"),
        }

        // MACRO_TARGET_CONFLICT rejected (fx.0.drive vs fx.sat.drive)
        let conflict = r#"{
            "format": 2, "bpm": 120, "bars": 1,
            "tracks": {
                "T": {
                    "stack": {"voices": [[0, 1, 0]], "harmonics": [1.0]},
                    "notes": [[0, 1, 60, 0.8]],
                    "fx": [{"id": "sat", "type": "saturate", "drive": 0}],
                    "macros": {
                        "m1": {"value": 0.5, "bindings": [{"target": "fx.sat.drive", "min": 0, "max": 6}]},
                        "m2": {"value": 0.5, "bindings": [{"target": "fx.0.drive", "min": 0, "max": 12}]}
                    }
                }
            }
        }"#;
        let err = compile_project(&parse_project(conflict).unwrap(), Path::new("."), None)
            .unwrap_err()
            .to_string();
        assert!(err.contains("MACRO_TARGET_CONFLICT"), "got: {err}");

        // Legacy Surge scalar rejected without `patch`
        let bad_scalar = r#"{
            "format": 2, "bpm": 120, "bars": 1,
            "tracks": {
                "T": {
                    "stack": {"voices": [[0, 1, 0]], "harmonics": [1.0]},
                    "notes": [[0, 1, 60, 0.8]],
                    "macros": {"Cutoff": 0.5}
                }
            }
        }"#;
        assert!(
            compile_project(&parse_project(bad_scalar).unwrap(), Path::new("."), None).is_err()
        );
    }

    #[test]
    fn test_phase2_dynamic_eq_and_eq_oversample_validation() {
        let json = r#"{
            "format": 2, "bpm": 120, "bars": 1,
            "tracks": {
                "Kick": {"stack": {"voices": [[0, 1, 0]], "harmonics": [1.0]}, "notes": [[0, 0.5, 36, 1.0]]},
                "Bass": {
                    "stack": {"voices": [[0, 1, 0]], "harmonics": [1.0]},
                    "notes": [[0, 2, 48, 0.9]],
                    "fx": [
                        {"id": "eq_os", "type": "eq", "oversample": 2, "bands": [{"mode": "high_shelf", "hz": 14000, "db": 3}]},
                        {
                            "id": "deq",
                            "type": "dynamic_eq",
                            "key": "Kick",
                            "lookahead_ms": 2.0,
                            "oversample": 2,
                            "bands": [
                                {"mode": "bell", "hz": 80, "q": 1.5, "threshold_db": -20, "range_db": -8, "ratio": 4, "sc_hz": 60, "sc_q": 2.0}
                            ]
                        }
                    ]
                }
            }
        }"#;
        let ir = compile_project(&parse_project(json).unwrap(), Path::new("."), None).unwrap();
        match &ir.tracks["Bass"].fx[0].kind {
            CanonicalFxKind::Eq { oversample, .. } => assert_eq!(*oversample, 2),
            other => panic!("expected Eq, got {other:?}"),
        }
        match &ir.tracks["Bass"].fx[1].kind {
            CanonicalFxKind::DynamicEq {
                bands,
                lookahead_ms,
                oversample,
                ..
            } => {
                assert_eq!(bands.len(), 1);
                assert!((lookahead_ms - 2.0).abs() < 1e-9);
                assert_eq!(*oversample, 2);
            }
            other => panic!("expected DynamicEq, got {other:?}"),
        }
        assert!(ir.tracks["Bass"].fx[1].sidechain.is_some());

        // Reject eq.oversample = 4 and dynamic_eq with both key & sidechain
        let bad_os = r#"{
            "format": 2, "bpm": 120, "bars": 1,
            "tracks": {"T": {"stack": {"voices": [[0, 1, 0]], "harmonics": [1.0]}, "notes": [[0, 1, 60, 0.8]], "fx": [{"type": "eq", "oversample": 4, "bands": [{"mode": "bell", "hz": 1000, "db": 2}]}]}}
        }"#;
        assert!(compile_project(&parse_project(bad_os).unwrap(), Path::new("."), None).is_err());

        let bad_deq_sc = r#"{
            "format": 2, "bpm": 120, "bars": 1,
            "tracks": {
                "K": {"stack": {"voices": [[0, 1, 0]], "harmonics": [1.0]}, "notes": [[0, 1, 36, 0.8]]},
                "T": {
                    "stack": {"voices": [[0, 1, 0]], "harmonics": [1.0]},
                    "notes": [[0, 1, 60, 0.8]],
                    "fx": [{"type": "dynamic_eq", "key": "K", "sidechain": {"source": "K"}, "bands": [{"hz": 200}]}]
                }
            }
        }"#;
        assert!(
            compile_project(&parse_project(bad_deq_sc).unwrap(), Path::new("."), None).is_err()
        );
    }

    #[test]
    fn test_phase2_rewrite_fx_chain_path_overrides() {
        let json = r#"{
            "format": 2, "bpm": 120, "bars": 1,
            "fx_chains": {
                "inner": {
                    "params": {
                        "ir": "hall.ir_file",
                        "par_ir": "par.branches.wet.fx.r.ir_file"
                    },
                    "fx": [
                        {"id": "hall", "type": "room", "mode": "conv", "ir_file": "default.wav", "wet": 1.0},
                        {
                            "id": "par",
                            "type": "parallel",
                            "branches": [
                                {"id": "wet", "fx": [{"id": "r", "type": "room", "mode": "conv", "ir_file": "default2.wav", "wet": 1.0}]}
                            ]
                        }
                    ]
                },
                "outer": {
                    "params": {"room_ir": "sub.params.ir"},
                    "fx": [
                        {"id": "sub", "type": "fx_chain", "name": "inner", "params": {"ir": "mid.wav"}}
                    ]
                }
            },
            "tracks": {
                "T": {
                    "stack": {"voices": [[0, 1, 0]], "harmonics": [1.0]},
                    "notes": [[0, 1, 60, 0.8]],
                    "fx": [
                        {"id": "a", "type": "fx_chain", "name": "inner", "params": {"ir": "hall.wav", "par_ir": "sub/room.wav"}},
                        {"id": "b", "type": "fx_chain", "name": "outer", "params": {"room_ir": "nested.wav"}}
                    ]
                }
            }
        }"#;
        let mut doc = parse_project(json).unwrap();
        let tmp_root = std::env::temp_dir().join(format!(
            "stemdesk_fx_chain_rewrite_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp_root);
        let new_base = tmp_root.join("take1");
        std::fs::create_dir_all(tmp_root.join("sub")).unwrap();
        std::fs::create_dir_all(&new_base).unwrap();
        for f in [
            "default.wav",
            "default2.wav",
            "mid.wav",
            "hall.wav",
            "sub/room.wav",
            "nested.wav",
        ] {
            std::fs::write(tmp_root.join(f), b"RIFF").unwrap();
        }
        rewrite_project_paths(&mut doc, &tmp_root, &new_base, &BTreeSet::new());

        let ProjectDocument::V2(p) = &doc else {
            panic!("expected V2");
        };
        let FxSpec::FxChain { params: pa, .. } = &p.tracks["T"].fx[0] else {
            panic!("expected FxChain");
        };
        assert_eq!(pa["ir"], serde_json::json!("../hall.wav"));
        assert_eq!(pa["par_ir"], serde_json::json!("../sub/room.wav"));
        let FxSpec::FxChain { params: pb, .. } = &p.tracks["T"].fx[1] else {
            panic!("expected nested FxChain");
        };
        assert_eq!(pb["room_ir"], serde_json::json!("../nested.wav"));
        let FxSpec::FxChain { params: psub, .. } = &p.fx_chains["outer"].fx[0] else {
            panic!("expected inner FxChain");
        };
        assert_eq!(psub["ir"], serde_json::json!("../mid.wav"));

        // Compiled IR from rewritten doc resolves all paths cleanly relative to new_base
        let ir = compile_project(&doc, &new_base, None).unwrap();
        let t_fx = &ir.tracks["T"].fx;
        match &t_fx[0].kind {
            CanonicalFxKind::Room { ir_file, .. } => {
                assert_eq!(
                    ir_file.as_deref(),
                    Some(
                        std::fs::canonicalize(tmp_root.join("hall.wav"))
                            .unwrap()
                            .as_path()
                    )
                );
            }
            other => panic!("expected Room, got {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&tmp_root);
    }

    #[test]
    fn test_phase2_lfo_macro_enforces_binding_bounds() {
        let json = r#"{
            "format": 2, "bpm": 120, "bars": 2,
            "tracks": {
                "Norm": {
                    "stack": {"voices": [[0, 1, 0]], "harmonics": [1.0]},
                    "notes": [[0, 4, 60, 0.8]],
                    "macros": {
                        "m": {
                            "value": {"lfo": {"shape": "sine", "rate": {"hz": 1.0}, "center": 0.5, "depth": 1.0}},
                            "bindings": [{"target": "gain", "min": -12.0, "max": 0.0}]
                        }
                    }
                },
                "Inv": {
                    "stack": {"voices": [[0, 1, 0]], "harmonics": [1.0]},
                    "notes": [[0, 4, 60, 0.8]],
                    "macros": {
                        "m": {
                            "value": {"lfo": {"shape": "sine", "rate": {"hz": 1.0}, "center": 0.5, "depth": 1.0}},
                            "bindings": [{"target": "gain", "min": 0.0, "max": -12.0}]
                        }
                    }
                },
                "Clamped": {
                    "stack": {"voices": [[0, 1, 0]], "harmonics": [1.0]},
                    "notes": [[0, 4, 60, 0.8]],
                    "macros": {
                        "m": {
                            "value": {"lfo": {"shape": "sine", "rate": {"hz": 1.0}, "center": 0.5, "depth": 1.0, "clamp": [0.2, 0.8]}},
                            "bindings": [{"target": "gain", "min": 0.0, "max": -12.0}]
                        }
                    }
                },
                "Additive": {
                    "stack": {"voices": [[0, 1, 0]], "harmonics": [1.0]},
                    "notes": [[0, 4, 60, 0.8]],
                    "macros": {
                        "m": {
                            "value": {
                                "points": [{"beat": 0.0, "value": 0.5}],
                                "lfo": {"shape": "sine", "rate": {"hz": 1.0}, "center": 0.0, "depth": 1.0}
                            },
                            "bindings": [{"target": "gain", "min": -12.0, "max": 0.0}]
                        }
                    }
                }
            }
        }"#;
        let ir = compile_project(&parse_project(json).unwrap(), Path::new("."), None).unwrap();
        let bounds = (-120.0, 24.0);

        // Normal: 1 Hz sine center=0.5, depth=1.0 -> u in [-0.5, 1.5] clamped to [0, 1] -> [-12, 0] dB
        let g_norm = &ir.tracks["Norm"].gain;
        assert!((g_norm.eval_at(0.0, 0.0, bounds) - (-6.0)).abs() < 1e-9);
        assert!((g_norm.eval_at(0.5, 0.25, bounds) - 0.0).abs() < 1e-9);
        assert!((g_norm.eval_at(1.5, 0.75, bounds) - (-12.0)).abs() < 1e-9);

        // Inverted: min=0, max=-12 -> at 0.25s (u=1.0) -> -12.0 dB; at 0.75s (u=0.0) -> 0.0 dB
        let g_inv = &ir.tracks["Inv"].gain;
        assert!((g_inv.eval_at(0.0, 0.0, bounds) - (-6.0)).abs() < 1e-9);
        assert!((g_inv.eval_at(0.5, 0.25, bounds) - (-12.0)).abs() < 1e-9);
        assert!((g_inv.eval_at(1.5, 0.75, bounds) - 0.0).abs() < 1e-9);

        // Explicit clamp [0.2, 0.8] intersected with [0, 1] on inverted [0, -12] -> [-9.6, -2.4] dB
        let g_clamped = &ir.tracks["Clamped"].gain;
        assert!((g_clamped.eval_at(0.5, 0.25, bounds) - (-9.6)).abs() < 1e-9);
        assert!((g_clamped.eval_at(1.5, 0.75, bounds) - (-2.4)).abs() < 1e-9);

        // Additive Curve + LFO: points=0.5 + sine(depth=1.0) -> clamped to [-12, 0] dB
        let g_add = &ir.tracks["Additive"].gain;
        assert!((g_add.eval_at(0.0, 0.0, bounds) - (-6.0)).abs() < 1e-9);
        assert!((g_add.eval_at(0.5, 0.25, bounds) - 0.0).abs() < 1e-9);
        assert!((g_add.eval_at(1.5, 0.75, bounds) - (-12.0)).abs() < 1e-9);
    }

    #[test]
    fn test_issue3_macro_ownership_single_shared_chained_and_effective_eval() {
        let json = r#"{
            "format": 2,
            "bpm": 120,
            "bars": 4,
            "fx_chains": {
                "warmth": {
                    "params": {"drive": "sat.drive"},
                    "fx": [{"id": "sat", "type": "saturate", "drive": 3.0}]
                }
            },
            "macros": {
                "energy": {
                    "value": {"points": [{"beat": 0.0, "value": 0.0}, {"beat": 4.0, "value": 1.0}]},
                    "bindings": [
                        {"target": "tracks.Pad.macros.pump_amt.value", "min": 0.2, "max": 1.0},
                        {"target": "buses.DrumBus.gain", "min": -6.0, "max": 0.0}
                    ]
                },
                "wobble": {
                    "value": {"lfo": {"shape": "sine", "rate": {"hz": 1.0}, "center": 0.5, "depth": 0.5}},
                    "bindings": [
                        {"target": "tracks.Lead.modular.nodes.flt.hz", "min": 400.0, "max": 1200.0}
                    ]
                }
            },
            "tracks": {
                "Kick": {
                    "stack": {"voices": [[0, 1, 0]], "harmonics": [1.0]},
                    "notes": [[0, 0.25, 36, 1.0]],
                    "output": "DrumBus"
                },
                "Pad": {
                    "stack": {"voices": [[0, 0.5, 0]], "harmonics": [1.0]},
                    "notes": [[0, 8, 60, 0.8]],
                    "sends": {"Verb": -12.0},
                    "fx": [
                        {"id": "pump", "type": "duck", "key": "Kick", "depth": 6.0},
                        {"id": "w", "type": "fx_chain", "name": "warmth", "params": {"drive": 4.0}}
                    ],
                    "macros": {
                        "pump_amt": {
                            "value": 0.5,
                            "bindings": [
                                {"target": "fx.pump.depth", "min": 2.0, "max": 12.0},
                                {"target": "fx.w__sat.drive", "min": 1.0, "max": 9.0}
                            ]
                        },
                        "solo_send": {
                            "value": 0.5,
                            "bindings": [
                                {"target": "sends.Verb", "min": -20.0, "max": 0.0}
                            ]
                        }
                    }
                },
                "Lead": {
                    "notes": [[0, 8, 60, 0.8]],
                    "modular": {
                        "nodes": {
                            "p": {"type": "pitch"},
                            "o": {"type": "osc", "wave": "saw", "freq": "p"},
                            "flt": {"type": "svf", "input": "o", "mode": "lp", "hz": 800.0}
                        },
                        "output": "flt"
                    }
                }
            },
            "buses": {
                "DrumBus": {"output": "master"},
                "Verb": {"output": "master"}
            }
        }"#;
        let raw_val: serde_json::Value = serde_json::from_str(json).unwrap();
        let ProjectDocument::V2(project) = parse_project(json).unwrap() else {
            panic!("expected V2");
        };
        let tm = tempo_map_from_project_v2(&project).unwrap();
        let map = resolve_macro_ownership(&project).unwrap();

        // 1. Chained ownership on tracks.Pad.fx.pump.depth (direct & numeric index alias)
        let e_pump = map.lookup("tracks.Pad.fx.pump.depth").expect("pump owned");
        assert_eq!(e_pump.target, "tracks.Pad.fx.pump.depth");
        assert_eq!(e_pump.direct_macro, "tracks.Pad.macros.pump_amt");
        assert_eq!(e_pump.controlled_by, "macros.energy");
        assert_eq!(
            e_pump.chain,
            vec!["macros.energy", "tracks.Pad.macros.pump_amt"]
        );
        assert_eq!(e_pump.direct_other_targets, 1); // fx.w__sat.drive
        assert_eq!(e_pump.other_targets, 2); // fx.w__sat.drive + buses.DrumBus.gain
        assert_eq!(map.lookup("tracks.Pad.fx.0.depth"), Some(e_pump));

        // 2. fx_chain instance param override alias resolves through to expanded macro-owned slot
        let e_chain_alias = map
            .lookup("tracks.Pad.fx.w.params.drive")
            .expect("fx_chain param alias resolves to macro-owned slot");
        assert_eq!(e_chain_alias.target, "tracks.Pad.fx.w__sat.drive");
        assert_eq!(e_chain_alias.controlled_by, "macros.energy");

        // 3. Intermediate chained macro value target
        let e_link = map
            .lookup("tracks.Pad.macros.pump_amt.value")
            .expect("chained macro value owned");
        assert_eq!(e_link.controlled_by, "macros.energy");
        assert_eq!(e_link.other_targets, 1); // buses.DrumBus.gain

        // 4. Single unchained macro binding via sends shorthand
        let e_send = map.lookup("tracks.Pad.sends.Verb").expect("send owned");
        assert_eq!(e_send.target, "tracks.Pad.sends.Verb.gain");
        assert_eq!(e_send.controlled_by, "tracks.Pad.macros.solo_send");
        assert_eq!(e_send.other_targets, 0);
        assert_eq!(map.lookup("tracks.Pad.sends.Verb.gain"), Some(e_send));

        // 5. Effective target inspection: macro + beat evaluation, authored, default, and unknown path
        // At beat 2.0 (energy=0.5 -> pump_amt=0.6 -> depth=2 + 0.6*10 = 8.0)
        let eff_pump = map
            .resolve_effective(&raw_val, "tracks.Pad.fx.pump.depth", Some(&tm), Some(2.0))
            .unwrap();
        assert_eq!(eff_pump.source, EffectiveParamSource::Macro);
        assert_eq!(eff_pump.authored, Some(serde_json::json!(6.0)));
        assert!((eff_pump.value_at_beat.unwrap() - 8.0).abs() < 1e-9);

        // Hz LFO macro evaluated with TempoMap at beat 0.5 (0.25s at 120 BPM -> sine=+1 -> 1200 Hz)
        let eff_lfo = map
            .resolve_effective(
                &raw_val,
                "tracks.Lead.modular.nodes.flt.hz",
                Some(&tm),
                Some(0.5),
            )
            .unwrap();
        assert_eq!(eff_lfo.source, EffectiveParamSource::Macro);
        assert!((eff_lfo.value_at_beat.unwrap() - 1200.0).abs() < 1e-9);
        // Without TempoMap, Hz LFO cannot evaluate beat->seconds and cleanly returns None
        assert_eq!(
            eval_param_at_beat(eff_lfo.effective_param.as_ref().unwrap(), 0.5, None),
            None
        );

        // Omitted default: tracks.Pad.fx.pump.wet -> Default = 1.0, authored = None
        let eff_wet = map
            .resolve_effective(&raw_val, "tracks.Pad.fx.pump.wet", Some(&tm), Some(0.0))
            .unwrap();
        assert_eq!(eff_wet.source, EffectiveParamSource::Default);
        assert_eq!(eff_wet.authored, None);
        assert_eq!(eff_wet.effective, serde_json::json!(1.0));
        assert_eq!(eff_wet.value_at_beat, Some(1.0));

        // Omitted default: tracks.Kick.gain -> Default = 0.0
        let eff_gain = map
            .resolve_effective(&raw_val, "tracks.Kick.gain", Some(&tm), None)
            .unwrap();
        assert_eq!(eff_gain.source, EffectiveParamSource::Default);
        assert_eq!(eff_gain.authored, None);
        assert_eq!(eff_gain.effective, serde_json::json!(0.0));

        // Authored non-macro field: tracks.Pad.fx.pump.key -> Authored = "Kick"
        let eff_key = map
            .resolve_effective(&raw_val, "tracks.Pad.fx.pump.key", Some(&tm), None)
            .unwrap();
        assert_eq!(eff_key.source, EffectiveParamSource::Authored);
        assert_eq!(eff_key.authored, Some(serde_json::json!("Kick")));
        assert_eq!(eff_key.effective, serde_json::json!("Kick"));

        // Invalid path -> UNKNOWN_PATH error
        let err = map
            .resolve_effective(
                &raw_val,
                "tracks.Pad.fx.pump.nonexistent_field",
                Some(&tm),
                None,
            )
            .unwrap_err();
        assert!(err.to_string().contains("UNKNOWN_PATH"), "got {err}");
    }

    #[test]
    fn test_issue3_macro_ownership_automation_subpaths_and_sibling_isolation() {
        let json = r#"{
            "format": 2,
            "bpm": 120,
            "bars": 4,
            "fx_chains": {
                "warmth": {
                    "params": {"drive": "sat.drive"},
                    "fx": [{"id": "sat", "type": "saturate", "drive": 3.0}]
                }
            },
            "tracks": {
                "Kick": {
                    "stack": {"voices": [[0, 1, 0]], "harmonics": [1.0]},
                    "notes": [[0, 0.25, 36, 1.0]]
                },
                "Pad": {
                    "stack": {"voices": [[0, 0.5, 0]], "harmonics": [1.0]},
                    "notes": [[0, 8, 60, 0.8]],
                    "sends": {
                        "Verb": {"gain": [[0, -14], [4, -8]], "tap": "post_fader"}
                    },
                    "fx": [
                        {"id": "pump", "type": "duck", "key": "Kick", "depth": [[0, 8], [4, 10]]},
                        {"id": "w", "type": "fx_chain", "name": "warmth", "params": {"drive": [[0, 2], [4, 6]]}}
                    ],
                    "macros": {
                        "pump_amt": {
                            "value": 0.5,
                            "bindings": [
                                {"target": "fx.pump.depth", "min": 2.0, "max": 12.0},
                                {"target": "fx.w__sat.drive", "min": 1.0, "max": 9.0},
                                {"target": "sends.Verb.gain", "min": -20.0, "max": 0.0}
                            ]
                        }
                    }
                }
            },
            "buses": {
                "Verb": {"output": "master"}
            }
        }"#;
        let ProjectDocument::V2(project) = parse_project(json).unwrap() else {
            panic!("expected V2");
        };
        let map = resolve_macro_ownership(&project).unwrap();

        // Exact match still works for both lookup and lookup_exact
        let exact = map
            .lookup_exact("tracks.Pad.fx.pump.depth")
            .expect("exact match");
        assert_eq!(exact.target, "tracks.Pad.fx.pump.depth");
        assert_eq!(exact.controlled_by, "tracks.Pad.macros.pump_amt");
        assert_eq!(exact.other_targets, 2);

        // Nested legacy automation sub-paths (repro: depth.0.1, depth.0)
        for sub in [
            "tracks.Pad.fx.pump.depth.0.1",
            "tracks.Pad.fx.pump.depth.0",
            "tracks.Pad.fx.0.depth.0.1",
            "tracks.Pad.fx.0.depth.0",
            "tracks.Pad.fx.pump.depth.points.0.value",
            "tracks.Pad.fx.0.depth.points.0.value",
            "tracks.Pad.fx.pump.depth.lfo.depth",
            "tracks.Pad.fx.0.depth.lfo.rate.beats",
        ] {
            let entry = map
                .lookup(sub)
                .unwrap_or_else(|| panic!("expected hit on {sub}"));
            assert_eq!(
                entry.target, "tracks.Pad.fx.pump.depth",
                "wrong target for {sub}"
            );
            assert_eq!(entry.controlled_by, "tracks.Pad.macros.pump_amt");
            assert_eq!(map.lookup_all(sub).len(), 1);
            assert!(
                map.lookup_exact(sub).is_none(),
                "lookup_exact should not match sub-path {sub}"
            );
        }

        // Nested automation sub-path on fx_chain param alias & send gain
        let chain_sub = map
            .lookup("tracks.Pad.fx.w.params.drive.0.1")
            .expect("fx_chain param automation sub-path hits expanded macro target");
        assert_eq!(chain_sub.target, "tracks.Pad.fx.w__sat.drive");
        let send_sub = map
            .lookup("tracks.Pad.sends.Verb.gain.0.1")
            .expect("send gain automation sub-path hits send macro target");
        assert_eq!(send_sub.target, "tracks.Pad.sends.Verb.gain");
        let send_short_sub = map
            .lookup("tracks.Pad.sends.Verb.0.1")
            .expect("shorthand send automation sub-path hits send macro target");
        assert_eq!(send_short_sub.target, "tracks.Pad.sends.Verb.gain");

        // Sibling prefixes and non-param fields MUST NOT false-match
        for non_match in [
            "tracks.Pad.fx.pump.depth_extra",
            "tracks.Pad.fx.pump.depth2",
            "tracks.Pad.fx.pump.depth2.0.1",
            "tracks.Pad.fx.0.depth_extra",
            "tracks.Pad.fx.pump.threshold",
            "tracks.Pad.sends.Verb.tap",
        ] {
            assert!(
                map.lookup(non_match).is_none(),
                "sibling/non-param path {non_match} must not false-match"
            );
            assert!(map.lookup_all(non_match).is_empty());
        }
    }

    #[test]
    fn test_issue3_resolve_effective_same_structure_macro_and_target_curve_subpath() {
        let json = r#"{
            "format": 2,
            "bpm": 120,
            "bars": 4,
            "macros": {
                "energy": {
                    "value": {
                        "points": [
                            {"beat": 0.0, "value": 0.1},
                            {"beat": 4.0, "value": 0.9}
                        ]
                    },
                    "bindings": [
                        {"target": "tracks.Pad.fx.pump.depth", "min": 2.0, "max": 12.0},
                        {"target": "tracks.Pad.sends.Verb.gain", "min": -20.0, "max": 0.0}
                    ]
                }
            },
            "tracks": {
                "Kick": {
                    "stack": {"voices": [[0, 1, 0]], "harmonics": [1.0]},
                    "notes": [[0, 0.25, 36, 1.0]]
                },
                "Pad": {
                    "stack": {"voices": [[0, 0.5, 0]], "harmonics": [1.0]},
                    "notes": [[0, 8, 60, 0.8]],
                    "sends": {
                        "Verb": {
                            "points": [
                                {"beat": 0.0, "value": -10.0},
                                {"beat": 4.0, "value": -6.0}
                            ]
                        }
                    },
                    "fx": [
                        {
                            "id": "pump",
                            "type": "duck",
                            "key": "Kick",
                            "depth": {
                                "points": [
                                    {"beat": 0.0, "value": 8.0},
                                    {"beat": 4.0, "value": 10.0}
                                ]
                            },
                            "threshold": {
                                "points": [
                                    {"beat": 0.0, "value": -24.0},
                                    {"beat": 4.0, "value": -18.0}
                                ]
                            }
                        }
                    ]
                }
            },
            "buses": {
                "Verb": {"output": "master"}
            }
        }"#;
        let raw_val: serde_json::Value = serde_json::from_str(json).unwrap();
        let ProjectDocument::V2(project) = parse_project(json).unwrap() else {
            panic!("expected V2");
        };
        let tm = tempo_map_from_project_v2(&project).unwrap();
        let map = resolve_macro_ownership(&project).unwrap();
        let expected_entry = map.lookup_exact("tracks.Pad.fx.pump.depth").unwrap();

        // Both macro and target use `points` curve -> sub-path must STILL report Macro ownership
        for path in [
            "tracks.Pad.fx.pump.depth.points.0.value",
            "tracks.Pad.fx.0.depth.points.0.value",
        ] {
            let eff = map
                .resolve_effective(&raw_val, path, Some(&tm), None)
                .unwrap();
            assert_eq!(eff.source, EffectiveParamSource::Macro, "path={path}");
            assert_eq!(eff.canonical_path, "tracks.Pad.fx.pump.depth");
            assert_eq!(eff.authored, Some(serde_json::json!(8.0)));
            assert_eq!(
                eff.effective,
                serde_json::to_value(&expected_entry.effective_param).unwrap()
            );
            assert_eq!(eff.macro_ownership.as_ref(), Some(expected_entry));
            assert_eq!(eff.value_at_beat, None);

            // With beat=0.0 -> 2.0 + 0.1 * 10.0 = 3.0; with beat=2.0 -> 2.0 + 0.5 * 10.0 = 7.0
            let eff_b0 = map
                .resolve_effective(&raw_val, path, Some(&tm), Some(0.0))
                .unwrap();
            assert!((eff_b0.value_at_beat.unwrap() - 3.0).abs() < 1e-9);
            let eff_b2 = map
                .resolve_effective(&raw_val, path, Some(&tm), Some(2.0))
                .unwrap();
            assert!((eff_b2.value_at_beat.unwrap() - 7.0).abs() < 1e-9);
        }

        // Same-structure curve on sends shorthand sub-path
        let eff_send = map
            .resolve_effective(
                &raw_val,
                "tracks.Pad.sends.Verb.points.0.value",
                Some(&tm),
                Some(0.0),
            )
            .unwrap();
        assert_eq!(eff_send.source, EffectiveParamSource::Macro);
        assert_eq!(eff_send.canonical_path, "tracks.Pad.sends.Verb.gain");
        assert_eq!(eff_send.authored, Some(serde_json::json!(-10.0)));
        assert!((eff_send.value_at_beat.unwrap() - (-18.0)).abs() < 1e-9);

        // Non-macro sibling curve sub-path remains Authored
        let eff_thr = map
            .resolve_effective(
                &raw_val,
                "tracks.Pad.fx.pump.threshold.points.0.value",
                Some(&tm),
                None,
            )
            .unwrap();
        assert_eq!(eff_thr.source, EffectiveParamSource::Authored);
        assert_eq!(eff_thr.authored, Some(serde_json::json!(-24.0)));
        assert_eq!(eff_thr.effective, serde_json::json!(-24.0));
        assert!(eff_thr.macro_ownership.is_none());

        // Bogus out-of-range point index still fails with UNKNOWN_PATH
        let err = map
            .resolve_effective(
                &raw_val,
                "tracks.Pad.fx.pump.depth.points.99.value",
                Some(&tm),
                None,
            )
            .unwrap_err();
        assert!(err.to_string().contains("UNKNOWN_PATH"), "got {err}");
    }

    #[test]
    fn test_pr5_compile_inline_midi_clip_note_timings_swing_repro() {
        // Exact Codex repro: start_beat=3.4, notes=[[0.5, 0.2, 36, 1]], swing=0.5, swing_grid_beats=0.5
        // compiles to onset beat 4.15 (Bar 2), NOT 3.9 (Bar 1)!
        let json = r#"{
            "format": 2,
            "bpm": 120,
            "bars": 2,
            "tracks": {
                "Kick": {
                    "stack": {"voices": [[0, 1, 0]], "harmonics": [1.0]},
                    "clips": [
                        {
                            "start_beat": 3.4,
                            "notes": [[0.5, 0.2, 36, 1.0]],
                            "swing": 0.5,
                            "swing_grid_beats": 0.5
                        }
                    ]
                }
            }
        }"#;
        let doc = parse_project(json).unwrap();
        let ProjectDocument::V2(ref p) = doc else {
            panic!("expected V2");
        };
        let TrackClipSpec::Midi(ref mc) = p.tracks["Kick"].clips.as_ref().unwrap()[0] else {
            panic!("expected Midi clip");
        };

        let timings = compile_inline_midi_clip_note_timings("Kick", mc).unwrap();
        assert!(!timings.has_stochastic_timing);
        assert!(!timings.has_stochastic_velocity);
        assert!(!timings.has_probability);
        assert_eq!(timings.notes.len(), 1);
        assert_eq!(timings.notes[0].source_idx, 0);
        assert!((timings.notes[0].compiled_beat - 4.15).abs() < 1e-12);
        assert!((timings.notes[0].compiled_end_beat - 4.35).abs() < 1e-12);

        // Matches full compiled IR exactly
        let ir = compile_project(&doc, Path::new("."), None).unwrap();
        let ir_notes = ir.tracks["Kick"].source.notes();
        assert_eq!(ir_notes.len(), 1);
        assert!((ir_notes[0].beat - timings.notes[0].compiled_beat).abs() < 1e-12);
    }

    #[test]
    fn test_pr5_realize_clip_repeat_for_detach_stochastic_ir_identity() {
        // Exact Codex repro: 4-bar 128 BPM Pulse clip with repeat=3, seed=42, timing_ms=8,
        // velocity=0.1, 4 rich notes at beats 0,1,2,3 (dur=0.2, key=36, vel=0.8, probability=0.5)
        let json = r#"{
            "format": 2,
            "bpm": 128,
            "bars": 4,
            "patterns": {
                "beat": {
                    "length_beats": 4.0,
                    "notes": [
                        {"beat": 0.0, "dur": 0.2, "key": 36, "vel": 0.8, "probability": 0.5, "pitch_cents": 15.0, "pan": -0.2, "slide": true},
                        {"beat": 1.0, "dur": 0.2, "key": 36, "vel": 0.8, "probability": 0.5},
                        {"beat": 2.0, "dur": 0.2, "key": 36, "vel": 0.8, "probability": 0.5, "bend": [[0.0, 0.0], [0.1, -200.0]]},
                        {"beat": 3.0, "dur": 0.2, "key": 36, "vel": 0.8, "probability": 0.5}
                    ]
                }
            },
            "tracks": {
                "Pulse": {
                    "stack": {"voices": [[0, 1, 0]], "harmonics": [1.0]},
                    "clips": [
                        {
                            "pattern": "beat",
                            "start_beat": 0.0,
                            "repeat": 3,
                            "humanize": {"timing_ms": 8.0, "velocity": 0.1, "seed": 42}
                        }
                    ]
                }
            }
        }"#;
        let orig_doc = parse_project(json).unwrap();
        let orig_ir = compile_project(&orig_doc, Path::new("."), None).unwrap();
        let orig_notes = orig_ir.tracks["Pulse"].source.notes().to_vec();

        let ProjectDocument::V2(mut detached_proj) = orig_doc.clone() else {
            panic!("expected V2");
        };
        let realized = realize_clip_repeat_for_detach(&detached_proj, "Pulse", 0, 2).unwrap();
        assert!(realized.is_stochastic);
        assert!(realized.has_prefix);
        assert!(!realized.has_suffix);
        assert!(realized.realized_clip.humanize.is_none());
        assert_eq!(realized.realized_clip.repeat, 1);
        assert_eq!(realized.realized_clip.swing, 0.0);
        assert_eq!(realized.realized_clip.transpose, 0);
        assert_eq!(realized.realized_clip.velocity_scale, 1.0);

        // Mutate clips: keep prefix [0..2) in place at clip_idx=0, append realized_clip at clip_idx=1
        {
            let clips = detached_proj
                .tracks
                .get_mut("Pulse")
                .unwrap()
                .clips
                .as_mut()
                .unwrap();
            if let TrackClipSpec::Midi(mc) = &mut clips[0] {
                mc.repeat = 2;
            }
            clips.push(TrackClipSpec::Midi(realized.realized_clip.clone()));
        }

        let detached_doc = ProjectDocument::V2(detached_proj);
        let detached_ir = compile_project(&detached_doc, Path::new("."), None).unwrap();
        let detached_notes = detached_ir.tracks["Pulse"].source.notes();

        // Exact IR identity across every note and every expressive field!
        assert_eq!(
            detached_notes.len(),
            orig_notes.len(),
            "detached track note count must match original IR exactly"
        );
        for (idx, (a, b)) in orig_notes.iter().zip(detached_notes.iter()).enumerate() {
            assert!(
                (a.beat - b.beat).abs() < 1e-12,
                "note[{idx}] beat mismatch: {} vs {}",
                a.beat,
                b.beat
            );
            assert!((a.duration_beats - b.duration_beats).abs() < 1e-12);
            assert_eq!(a.key, b.key);
            assert!((a.velocity - b.velocity).abs() < 1e-12);
            assert!((a.pitch_offset_cents - b.pitch_offset_cents).abs() < 1e-12);
            assert!((a.pan - b.pan).abs() < 1e-12);
            assert_eq!(a.channel, b.channel);
            assert_eq!(a.slide, b.slide);
            assert_eq!(a.bend, b.bend);
        }
    }

    #[test]
    fn test_pr5_compiled_track_note_onsets_matches_compiler_without_unrelated_assets() {
        let json = r#"{
            "format": 2,
            "bpm": 120,
            "bars": 4,
            "patterns": {
                "p": {
                    "length_beats": 4.0,
                    "steps": {
                        "step_beats": 0.5,
                        "lanes": {"C2": "x.x.|..x~"}
                    }
                }
            },
            "tracks": {
                "Kick": {
                    "stack": {"voices": [[0, 1, 0]], "harmonics": [1.0]},
                    "clips": [
                        {
                            "pattern": "p",
                            "start_beat": 0.0,
                            "repeat": 2,
                            "swing": 0.25,
                            "swing_grid_beats": 0.5,
                            "humanize": {"timing_ms": 5.0, "velocity": 0.05, "seed": 7}
                        }
                    ]
                },
                "Shifted": {
                    "stack": {"voices": [[0, 1, 0]], "harmonics": [1.0]},
                    "start": 4.0,
                    "notes": [[0.0, 0.5, 48, 0.9], [2.0, 0.5, 50, 0.8]]
                },
                "MissingAudio": {
                    "file": "does_not_exist_on_disk.wav"
                }
            }
        }"#;
        let doc = parse_project(json).unwrap();
        let kick_onsets = compiled_track_note_onsets(&doc, "Kick").unwrap();
        assert_eq!(kick_onsets.len(), 6);
        let shifted_onsets = compiled_track_note_onsets(&doc, "Shifted").unwrap();
        assert_eq!(shifted_onsets, vec![4.0, 6.0]);
        let audio_onsets = compiled_track_note_onsets(&doc, "MissingAudio").unwrap();
        assert!(audio_onsets.is_empty());

        // Compare Kick onsets against full compile_project (dropping MissingAudio so compile_project passes)
        let ProjectDocument::V2(mut p_clean) = doc else {
            panic!("expected V2");
        };
        p_clean.tracks.remove("MissingAudio");
        let ir = compile_project(&ProjectDocument::V2(p_clean), Path::new("."), None).unwrap();
        let ir_kick: Vec<f64> = ir.tracks["Kick"]
            .source
            .notes()
            .iter()
            .map(|n| n.beat)
            .collect();
        assert_eq!(kick_onsets, ir_kick);
    }

    #[test]
    fn test_issue3_report_coverage_backward_compat_deserialization() {
        use crate::report::{
            AudioAnalysis, BandMetrics, BandsProfile, CacheReport, ChannelInventory, MaskingStatus,
            PdcReport, PeakLocation, RenderCoverage, RenderMode, RenderRangeReport, RenderReport,
        };

        let band = BandMetrics {
            hz_low: 20.0,
            hz_high: 60.0,
            rms_dbfs: -20.0,
            relative_db: 0.0,
            width: 0.0,
            side_to_mid_db: -60.0,
            correlation: Some(1.0),
            mono_loss_db: Some(0.0),
        };
        let analysis = AudioAnalysis {
            seconds: 2.0,
            frames: 96_000,
            peak_dbfs: -6.0,
            true_peak_dbtp: -5.9,
            lufs_i: Some(-14.0),
            rms_dbfs: -15.0,
            correlation: Some(1.0),
            lufs_s_max: None,
            lufs_s_min: None,
            lufs_m_max: None,
            lra_lu: None,
            crest_db: 9.0,
            plr_db: Some(8.1),
            dc_offset_dbfs: -120.0,
            spectral_centroid_hz: 500.0,
            sub_mono_safe: true,
            bands: BandsProfile {
                sub: band.clone(),
                bass: band.clone(),
                low_mid: band.clone(),
                mid: band.clone(),
                hi_mid: band.clone(),
                presence: band.clone(),
                air: band,
            },
            peak_location: PeakLocation {
                bar: Some(1),
                beat: Some(0.0),
                bar_beat: Some("1.1.00".into()),
                frame: 0,
                seconds: 0.0,
                value_dbtp: -5.9,
                top_contributors: Vec::new(),
            },
            per_bar: Vec::new(),
            warnings: Vec::new(),
        };
        let report = RenderReport {
            preview: true,
            coverage: Some(RenderCoverage {
                render_mode: RenderMode::Preview,
                masking_status: MaskingStatus::SkippedInPreview,
                stems_exported: false,
                mix_per_bar: false,
                channel_per_bar: false,
                peak_attribution: false,
                verbose_report: false,
                bar_range: Some((1, 2)),
                solo: None,
                focused_channels: vec!["Lead".into()],
                channel_inventory: ChannelInventory {
                    tracks: vec!["Lead".into(), "Muted".into()],
                    buses: vec!["BusA".into()],
                    rendered_tracks: Vec::new(),
                    rendered_buses: Vec::new(),
                    muted_tracks: vec!["Muted".into()],
                    muted_buses: Vec::new(),
                    skipped_tracks: vec!["Lead".into()],
                    skipped_buses: vec!["BusA".into()],
                },
            }),
            path: "take/mix.wav".into(),
            report: "take/report.json".into(),
            bpm: 120.0,
            bars: 1,
            loop_render: false,
            sample_rate: 48_000,
            render_range: RenderRangeReport {
                start_bar: 1,
                end_bar: 2,
                preroll_frames: 0,
                sim_frames: 96_000,
            },
            timing_ms: BTreeMap::new(),
            safety_gain_db: 0.0,
            mix: analysis,
            tracks: BTreeMap::new(),
            buses: BTreeMap::new(),
            fx_telemetry: BTreeMap::new(),
            masking_clashes: Vec::new(),
            pdc: PdcReport::default(),
            cache: CacheReport::default(),
            warnings: Vec::new(),
        };

        // Round-trip with coverage present
        let mut val = serde_json::to_value(&report).unwrap();
        let parsed: RenderReport = serde_json::from_value(val.clone()).unwrap();
        assert_eq!(parsed.coverage, report.coverage);
        assert!(
            parsed
                .coverage
                .as_ref()
                .unwrap()
                .channel_inventory
                .contains_channel("Lead")
        );
        assert!(
            !parsed
                .coverage
                .as_ref()
                .unwrap()
                .channel_inventory
                .contains_channel("Bogus")
        );

        // Backward compatibility: legacy report JSON without `coverage` deserializes cleanly
        val.as_object_mut().unwrap().remove("coverage");
        let legacy: RenderReport = serde_json::from_value(val).unwrap();
        assert_eq!(legacy.coverage, None);
        assert!(legacy.preview);
    }
}
