use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::param::{Param, interpolate_segment};
use crate::spec::{
    DetectorMode, DynamicEqBandSpec, EqBandSpec, ImagePhase, MacroBindingSpec, ModularSpec,
    NoteBendPoint, NoteBendTimeUnit, PresetRef, RoomMode, SaturateMode, SendTap, SidechainTap,
    StackFilterSpec, StretchMode, ZoneAdsrSpec, ZoneFilterSpec, ZoneMode, ZonePitchEnvSpec,
};
use crate::tempo::TempoMap;

/// Node identifier in the audio/control DAG.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", content = "id", rename_all = "snake_case")]
pub enum NodeId {
    Track(String),
    Bus(String),
    Master,
}

impl NodeId {
    pub fn display_name(&self) -> &str {
        match self {
            Self::Track(id) | Self::Bus(id) => id.as_str(),
            Self::Master => "master",
        }
    }
}

/// Signal tap point exposed by every track and bus node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TapKind {
    Dry,
    PreFader,
    PostFader,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioEdgeKind {
    MainRoute,
    Send,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AudioEdge {
    pub from: NodeId,
    pub from_tap: TapKind,
    pub to: NodeId,
    pub kind: AudioEdgeKind,
    pub send_gain: Option<Param>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SidechainEdge {
    pub from: NodeId,
    pub from_tap: TapKind,
    pub to: NodeId,
    pub fx_index: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DagTopology {
    pub topo_order: Vec<NodeId>,
    pub levels: Vec<Vec<NodeId>>,
    pub audio_edges: Vec<AudioEdge>,
    pub sidechain_edges: Vec<SidechainEdge>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CanonicalSection {
    pub name: String,
    pub start_bar: u32,
    pub end_bar: u32,
    pub comment: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CanonicalAudioClip {
    pub file: PathBuf,
    pub start_beat: f64,
    pub offset_sec: f64,
    pub length_beats: Option<f64>,
    pub length_sec: Option<f64>,
    pub gain_db: f64,
    pub fade_in_ms: f64,
    pub fade_out_ms: f64,
    pub pitch_semitones: f64,
    pub reverse: bool,
    pub stretch_mode: StretchMode,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CanonicalNoteBend {
    pub unit: NoteBendTimeUnit,
    pub points: Vec<NoteBendPoint>,
}

impl CanonicalNoteBend {
    /// Evaluates pitch bend offset in cents at `(note_age_sec, note_age_beats)`.
    /// Holds the first point's value before `points[0].time` and the last point's value
    /// after `points.last().time`, matching `eval_breakpoints`.
    pub fn eval_at(&self, note_age_sec: f64, note_age_beats: f64) -> f64 {
        if self.points.is_empty() {
            return 0.0;
        }
        let pos = match self.unit {
            NoteBendTimeUnit::Seconds => note_age_sec,
            NoteBendTimeUnit::Beats => note_age_beats,
        };
        if pos <= self.points[0].time {
            return self.points[0].cents;
        }
        let last = &self.points[self.points.len() - 1];
        if pos >= last.time {
            return last.cents;
        }
        let idx = self
            .points
            .partition_point(|p| p.time <= pos)
            .saturating_sub(1);
        let p0 = &self.points[idx];
        let p1 = &self.points[idx + 1];
        let u = ((pos - p0.time) / (p1.time - p0.time)).clamp(0.0, 1.0);
        interpolate_segment(p0.cents, p1.cents, u, p0.curve, p0.tension)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CanonicalNoteEvent {
    pub beat: f64,
    pub duration_beats: f64,
    pub key: u8,
    pub velocity: f64,
    pub pitch_offset_cents: f64,
    pub pan: f64,
    pub channel: u8,
    #[serde(default)]
    pub slide: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bend: Option<CanonicalNoteBend>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CanonicalStack {
    pub voices: Vec<[f64; 3]>,
    pub harmonics: Vec<f64>,
    pub seed: u64,
    pub attack: Param,
    pub decay: Param,
    pub sustain: Param,
    pub release: Param,
    pub glide: f64,
    pub bend: f64,
    pub drift: f64,
    pub spread: Param,
    pub filter: Option<StackFilterSpec>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CanonicalSamplerZone {
    pub name: Option<String>,
    pub file: PathBuf,
    pub key_lo: u8,
    pub key_hi: u8,
    pub root_key: u8,
    pub vel_lo: f64,
    pub vel_hi: f64,
    pub mode: ZoneMode,
    pub choke_group: Option<String>,
    pub gain_db: f64,
    pub pan: f64,
    pub tune_cents: f64,
    pub trim_start_sec: Option<f64>,
    pub trim_end_sec: Option<f64>,
    pub reverse: bool,
    pub loop_sample: bool,
    pub amp_env: Option<ZoneAdsrSpec>,
    pub pitch_env: Option<ZonePitchEnvSpec>,
    pub filter: Option<ZoneFilterSpec>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CanonicalSampler {
    pub zones: Vec<CanonicalSamplerZone>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CanonicalDrumRackPad {
    pub name: Option<String>,
    pub key_lo: u8,
    pub key_hi: u8,
    pub root_key: u8,
    pub vel_lo: f64,
    pub vel_hi: f64,
    pub choke_group: Option<String>,
    pub choke_fade_ms: f64,
    pub gain_db: f64,
    pub pan: f64,
    pub modular: ModularSpec,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CanonicalDrumRack {
    pub pads: Vec<CanonicalDrumRackPad>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum CanonicalPreset {
    Default,
    SurgeFxp {
        path: PathBuf,
        macros: BTreeMap<String, f64>,
    },
    ClapState {
        path: PathBuf,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CanonicalClapInstrument {
    pub plugin: String,
    pub plugin_path: Option<PathBuf>,
    pub preset: CanonicalPreset,
    pub params: BTreeMap<String, Param>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CanonicalSource {
    AudioClips {
        clips: Vec<CanonicalAudioClip>,
    },
    Stack {
        spec: Box<CanonicalStack>,
        notes: Vec<CanonicalNoteEvent>,
    },
    Sampler {
        spec: CanonicalSampler,
        notes: Vec<CanonicalNoteEvent>,
    },
    Modular {
        spec: ModularSpec,
        notes: Vec<CanonicalNoteEvent>,
    },
    DrumRack {
        spec: CanonicalDrumRack,
        notes: Vec<CanonicalNoteEvent>,
    },
    Clap {
        spec: CanonicalClapInstrument,
        notes: Vec<CanonicalNoteEvent>,
    },
}

impl CanonicalSource {
    pub fn notes(&self) -> &[CanonicalNoteEvent] {
        match self {
            Self::AudioClips { .. } => &[],
            Self::Stack { notes, .. }
            | Self::Sampler { notes, .. }
            | Self::Modular { notes, .. }
            | Self::DrumRack { notes, .. }
            | Self::Clap { notes, .. } => notes,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CanonicalSidechain {
    pub source: NodeId,
    pub tap: SidechainTap,
}

impl CanonicalSidechain {
    pub fn tap_kind(&self) -> TapKind {
        match self.tap {
            SidechainTap::Dry => TapKind::Dry,
            SidechainTap::PostFx => TapKind::PreFader,
            SidechainTap::PostFader => TapKind::PostFader,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CanonicalSend {
    pub target: NodeId,
    pub gain: Param,
    pub tap: SendTap,
}

impl CanonicalSend {
    pub fn tap_kind(&self) -> TapKind {
        match self.tap {
            SendTap::PreFader => TapKind::PreFader,
            SendTap::PostFader => TapKind::PostFader,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CanonicalFxBranch {
    pub id: String,
    pub gain: Param,
    pub pan: Param,
    pub mute: bool,
    pub phase_invert: bool,
    pub fx: Vec<CanonicalFx>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CanonicalMidSideChannel {
    pub gain: Param,
    pub mute: bool,
    pub fx: Vec<CanonicalFx>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CanonicalMacro {
    pub value: Param,
    pub bindings: Vec<MacroBindingSpec>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)]
pub enum CanonicalFxKind {
    Hp {
        hz: Param,
        q: Param,
        slope_db: u8,
    },
    Lp {
        hz: Param,
        q: Param,
        slope_db: u8,
    },
    Bp {
        hz: Param,
        q: Param,
        slope_db: u8,
    },
    Notch {
        hz: Param,
        q: Param,
    },
    Bell {
        hz: Param,
        q: Param,
        db: Param,
    },
    LowShelf {
        hz: Param,
        q: Param,
        db: Param,
    },
    HighShelf {
        hz: Param,
        q: Param,
        db: Param,
    },
    Allpass {
        hz: Param,
        q: Param,
    },
    Eq {
        bands: Vec<EqBandSpec>,
        oversample: u8,
    },
    DynamicEq {
        bands: Vec<DynamicEqBandSpec>,
        detector: DetectorMode,
        lookahead_ms: f64,
        oversample: u8,
    },
    Sweep {
        hz: Param,
        q: Param,
    },
    Gain {
        db: Param,
    },
    Width {
        amount: Param,
    },
    Image {
        hz: f64,
        low: Param,
        high: Param,
        phase: ImagePhase,
    },
    DcBlock {
        hz: f64,
    },
    Saturate {
        drive: Param,
        trim: Param,
        mode: SaturateMode,
        oversample: u8,
    },
    Bitcrush {
        bits: Param,
        rate_hz: Param,
    },
    Ott {
        low_hz: f64,
        high_hz: f64,
        depth: Param,
        time: f64,
        in_gain_db: Param,
        out_gain_db: Param,
        band_gains_db: [f64; 3],
        upward_ratio: f64,
        downward_ratio: f64,
        max_up_db: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bands: Option<Box<crate::spec::OttBands>>,
    },
    Transient {
        attack_db: Param,
        sustain_db: Param,
        speed: f64,
    },
    Clipper {
        ceiling_db: Param,
        drive_db: Param,
        knee_db: f64,
        asymmetry: f64,
        tone_hz: f64,
        oversample: u8,
    },
    Chorus {
        rate_hz: Param,
        depth_ms: Param,
        delay_ms: f64,
        feedback: Param,
        hp_hz: f64,
        lp_hz: f64,
        width: Param,
    },
    Phaser {
        stages: u8,
        rate_hz: Param,
        min_hz: f64,
        max_hz: f64,
        feedback: Param,
        stereo_phase: f64,
    },
    Diffuser {
        stages: u8,
        low_hz: f64,
        freq_hz: Param,
        spread: Param,
        haas_ms: f64,
    },
    MultibandDrive {
        low_hz: f64,
        high_hz: f64,
        drive: [Param; 3],
        gain: [Param; 3],
        mode: SaturateMode,
        oversample: u8,
    },
    Compress {
        threshold: Param,
        attack: Param,
        release: Param,
        ratio: Param,
        depth: Param,
        makeup_db: Param,
        knee: f64,
        detector: DetectorMode,
        sc_hp_hz: Option<f64>,
        lookahead_ms: f64,
    },
    Duck {
        threshold: Param,
        attack: Param,
        release: Param,
        ratio: Param,
        depth: Param,
        makeup_db: Param,
        knee: f64,
        detector: DetectorMode,
        sc_hp_hz: Option<f64>,
        lookahead_ms: f64,
    },
    Limit {
        ceiling_dbtp: Param,
        drive_db: Param,
        lookahead_ms: f64,
        release_ms: f64,
        true_peak: bool,
        link: bool,
    },
    Delay {
        beats: Param,
        ms: Option<Param>,
        feedback: Param,
        pingpong: bool,
        damping_hz: Param,
        hp_hz: Param,
        mod_rate_hz: Param,
        mod_depth_ms: Param,
        max_delay_ms: f64,
    },
    Room {
        mode: RoomMode,
        seconds: f64,
        pre_delay_ms: f64,
        ir_file: Option<PathBuf>,
        hp_hz: f64,
        lp_hz: f64,
        damping_hz: Param,
        width: Param,
        seed: u64,
    },
    Parallel {
        dry_db: Option<Param>,
        branches: Vec<CanonicalFxBranch>,
    },
    MultibandSplit {
        low_hz: f64,
        high_hz: f64,
        low: CanonicalFxBranch,
        mid: CanonicalFxBranch,
        high: CanonicalFxBranch,
        wet: Param,
    },
    MidSide {
        mid: CanonicalMidSideChannel,
        side: CanonicalMidSideChannel,
    },
    Clap {
        plugin: String,
        plugin_path: Option<PathBuf>,
        preset: CanonicalPreset,
        params: BTreeMap<String, Param>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CanonicalFx {
    pub id: String,
    pub fx_type: String,
    pub bypass: bool,
    pub wet: Param,
    pub sidechain: Option<CanonicalSidechain>,
    pub kind: CanonicalFxKind,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CanonicalTrack {
    pub id: String,
    pub source: CanonicalSource,
    pub fx: Vec<CanonicalFx>,
    pub gain: Param,
    pub pan: Param,
    pub mute: bool,
    pub output: Option<NodeId>,
    pub sends: BTreeMap<String, CanonicalSend>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub macros: BTreeMap<String, CanonicalMacro>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CanonicalBus {
    pub id: String,
    pub fx: Vec<CanonicalFx>,
    pub gain: Param,
    pub pan: Param,
    pub mute: bool,
    pub output: Option<NodeId>,
    pub sends: BTreeMap<String, CanonicalSend>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub macros: BTreeMap<String, CanonicalMacro>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CanonicalMaster {
    pub fx: Vec<CanonicalFx>,
    pub gain: Param,
    pub pan: Param,
    pub mute: bool,
    pub safety_ceiling_dbtp: Option<f64>,
}

/// Immutable, validated, canonical deterministic IR consumed by `stemdesk-dsp`,
/// `stemdesk-engine`, and `stemdesk-analyze`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CanonicalProject {
    pub source_format: u8,
    pub sample_rate: u32,
    pub tempo_map: TempoMap,
    pub total_bars: u32,
    pub tail_secs: f64,
    pub bar_frames: u64,
    pub total_frames: u64,
    pub sections: Vec<CanonicalSection>,
    pub tracks: BTreeMap<String, CanonicalTrack>,
    pub buses: BTreeMap<String, CanonicalBus>,
    pub master: CanonicalMaster,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub macros: BTreeMap<String, CanonicalMacro>,
    pub dag: DagTopology,
}

impl CanonicalProject {
    pub fn find_section(&self, name: &str) -> Option<&CanonicalSection> {
        self.sections
            .iter()
            .find(|s| s.name.eq_ignore_ascii_case(name))
    }

    pub fn node_fx(&self, node: &NodeId) -> &[CanonicalFx] {
        match node {
            NodeId::Track(id) => self.tracks.get(id).map_or(&[], |t| &t.fx),
            NodeId::Bus(id) => self.buses.get(id).map_or(&[], |b| &b.fx),
            NodeId::Master => &self.master.fx,
        }
    }
}

#[allow(dead_code)]
fn _keep_preset_ref_used(_: Option<PresetRef>) {}
