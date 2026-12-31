use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::audio::DEFAULT_SAMPLE_RATE;
use crate::param::{Breakpoint, CurveKind, LfoRate, LfoShape, Param, SignalOrParam};
use crate::tempo::TempoPoint;

fn param_zero() -> Param {
    Param::Scalar(0.0)
}
fn param_one() -> Param {
    Param::Scalar(1.0)
}
fn default_master_output() -> String {
    "master".to_string()
}
fn default_sr() -> u32 {
    DEFAULT_SAMPLE_RATE
}
fn default_time_sig() -> [u8; 2] {
    [4, 4]
}
fn default_max_duration() -> f64 {
    600.0
}
fn default_safety_ceiling() -> Option<f64> {
    Some(-1.0)
}
fn default_true() -> bool {
    true
}
fn default_repeat() -> u32 {
    1
}
fn default_one() -> f64 {
    1.0
}
fn default_half() -> f64 {
    0.5
}
fn default_two() -> f64 {
    2.0
}
fn default_fade_ms() -> f64 {
    2.0
}
fn default_max_voices() -> u8 {
    8
}
fn default_oversample() -> u8 {
    2
}
fn default_one_u8() -> u8 {
    1
}
fn default_dyn_range_neg6() -> Param {
    Param::Scalar(-6.0)
}
fn default_ratio_3() -> Param {
    Param::Scalar(3.0)
}
fn default_knee_6() -> f64 {
    6.0
}
fn default_attack_8() -> Param {
    Param::Scalar(8.0)
}
fn default_release_80() -> Param {
    Param::Scalar(80.0)
}
fn default_detector_rms() -> DetectorMode {
    DetectorMode::Rms
}
fn default_slope_db() -> u8 {
    12
}
fn default_bandshape_order() -> u8 {
    4
}
fn default_fft_size() -> usize {
    1024
}
fn default_hop_size() -> usize {
    96
}
fn default_comb_detune() -> f64 {
    0.022
}
fn default_max_delay_ms() -> f64 {
    50.0
}
fn default_delay_max_ms() -> f64 {
    5000.0
}
fn default_q_0707() -> Param {
    Param::Scalar(std::f64::consts::FRAC_1_SQRT_2)
}
fn default_q_08() -> Param {
    Param::Scalar(0.8)
}
fn default_q_09() -> Param {
    Param::Scalar(0.9)
}
fn default_drive_3() -> Param {
    Param::Scalar(3.0)
}
fn default_bits_8() -> Param {
    Param::Scalar(8.0)
}
fn default_rate_12000() -> Param {
    Param::Scalar(12000.0)
}
fn default_trim_neg2() -> Param {
    Param::Scalar(-2.0)
}
fn default_threshold_neg18() -> Param {
    Param::Scalar(-18.0)
}
fn default_attack_5() -> Param {
    Param::Scalar(5.0)
}
fn default_release_110() -> Param {
    Param::Scalar(110.0)
}
fn default_ratio_4() -> Param {
    Param::Scalar(4.0)
}
fn default_depth_24() -> Param {
    Param::Scalar(24.0)
}
fn default_delay_beats() -> Param {
    Param::Scalar(0.75)
}
fn default_delay_fb() -> Param {
    Param::Scalar(0.32)
}
fn default_delay_damp() -> Param {
    Param::Scalar(12000.0)
}
fn default_delay_hp() -> Param {
    Param::Scalar(80.0)
}
fn default_room_seconds() -> f64 {
    1.4
}
fn default_room_seed() -> u64 {
    57
}
fn default_room_hp() -> f64 {
    170.0
}
fn default_room_lp() -> f64 {
    9000.0
}
fn default_room_damp() -> Param {
    Param::Scalar(6500.0)
}
fn default_limit_lookahead() -> f64 {
    5.0
}
fn default_limit_release() -> f64 {
    80.0
}
fn default_limit_ceiling() -> Param {
    Param::Scalar(-1.0)
}
fn default_mb_low() -> f64 {
    165.0
}
fn default_mb_high() -> f64 {
    2600.0
}
fn default_ott_low() -> f64 {
    140.0
}
fn default_ott_high() -> f64 {
    2500.0
}
fn default_ott_depth() -> Param {
    Param::Scalar(0.5)
}
fn default_ott_time() -> f64 {
    1.0
}
fn default_ott_up_ratio() -> f64 {
    4.0
}
fn default_ott_down_ratio() -> f64 {
    8.0
}
fn default_ott_max_up() -> f64 {
    15.0
}
fn default_zero_3() -> [f64; 3] {
    [0.0, 0.0, 0.0]
}
fn default_chorus_rate() -> Param {
    Param::Scalar(0.8)
}
fn default_chorus_depth() -> Param {
    Param::Scalar(2.4)
}
fn default_chorus_delay() -> f64 {
    9.0
}
fn default_chorus_hp() -> f64 {
    220.0
}
fn default_chorus_lp() -> f64 {
    12000.0
}
fn default_phaser_stages() -> u8 {
    6
}
fn default_phaser_rate() -> Param {
    Param::Scalar(0.6)
}
fn default_phaser_min() -> f64 {
    300.0
}
fn default_phaser_max() -> f64 {
    4500.0
}
fn default_phaser_fb() -> Param {
    Param::Scalar(0.45)
}
fn default_phaser_st() -> f64 {
    0.25
}
fn default_diffuser_stages() -> u8 {
    6
}
fn default_diffuser_low_hz() -> f64 {
    180.0
}
fn default_diffuser_freq() -> Param {
    Param::Scalar(1200.0)
}
fn default_diffuser_spread() -> Param {
    Param::Scalar(0.65)
}
fn default_clip_knee() -> f64 {
    2.5
}
fn default_clip_tone() -> f64 {
    20000.0
}
fn default_modal_decay() -> f64 {
    45.0
}
fn default_mb_drive() -> [Param; 3] {
    [Param::Scalar(1.1), Param::Scalar(2.8), Param::Scalar(1.7)]
}
fn default_mb_gain() -> [Param; 3] {
    [Param::Scalar(1.0), Param::Scalar(1.0), Param::Scalar(1.0)]
}
fn default_dc_hz() -> f64 {
    20.0
}
fn default_stack_attack() -> Param {
    Param::Scalar(5.0)
}
fn stack_decay_param() -> Param {
    Param::Scalar(default_stack_decay())
}
fn default_stack_decay() -> f64 {
    120.0
}
fn default_stack_sustain() -> Param {
    Param::Scalar(0.82)
}
fn default_stack_release() -> Param {
    Param::Scalar(65.0)
}
fn default_stack_drift() -> f64 {
    2.0
}
fn default_vel_range() -> [f64; 2] {
    [0.0, 1.0]
}
fn default_choke_fade_ms() -> f64 {
    3.0
}
fn default_keytrack_root() -> f64 {
    60.0
}

// Modular default helpers
fn sop_zero() -> SignalOrParam {
    SignalOrParam::scalar(0.0)
}
fn sop_one() -> SignalOrParam {
    SignalOrParam::scalar(1.0)
}
fn sop_two() -> SignalOrParam {
    SignalOrParam::scalar(2.0)
}
fn sop_three() -> SignalOrParam {
    SignalOrParam::scalar(3.0)
}
fn sop_half() -> SignalOrParam {
    SignalOrParam::scalar(0.5)
}
fn sop_055() -> SignalOrParam {
    SignalOrParam::scalar(0.55)
}
fn sop_0707() -> SignalOrParam {
    SignalOrParam::scalar(std::f64::consts::FRAC_1_SQRT_2)
}
fn sop_08() -> SignalOrParam {
    SignalOrParam::scalar(0.8)
}
fn sop_16000() -> SignalOrParam {
    SignalOrParam::scalar(16000.0)
}
fn sop_ones_3() -> [SignalOrParam; 3] {
    [sop_one(), sop_one(), sop_one()]
}
fn d_detune_12() -> Param {
    Param::Scalar(12.0)
}
fn d_voices_5() -> u8 {
    5
}
fn d_spread_08() -> Param {
    Param::Scalar(0.8)
}
fn d_drive_225() -> f64 {
    2.25
}
fn d_adsr_attack_param() -> Param {
    Param::Scalar(d_adsr_attack())
}
fn d_adsr_attack() -> f64 {
    5.0
}
fn d_adsr_decay_param() -> Param {
    Param::Scalar(d_adsr_decay())
}
fn d_adsr_decay() -> f64 {
    120.0
}
fn d_adsr_sustain() -> Param {
    Param::Scalar(0.8)
}
fn d_adsr_release_param() -> Param {
    Param::Scalar(d_adsr_release())
}
fn d_adsr_release() -> f64 {
    80.0
}
fn d_neg1e6() -> f64 {
    -1e6
}
fn d_pos1e6() -> f64 {
    1e6
}
fn d_width_low() -> f64 {
    300.0
}

// ---------------------------------------------------------------------------
// Top-level ProjectDocument (format: 1 | format: 2)
// ---------------------------------------------------------------------------

/// Top-level StemDesk authoring project document supporting `format: 1` (v0.2 compat)
/// and `format: 2` (vNext).
#[derive(Debug, Clone, PartialEq)]
pub enum ProjectDocument {
    V1(ProjectV1),
    V2(ProjectV2),
}

impl ProjectDocument {
    pub fn format_version(&self) -> u8 {
        match self {
            Self::V1(_) => 1,
            Self::V2(_) => 2,
        }
    }
}

impl Serialize for ProjectDocument {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::V1(p) => p.serialize(serializer),
            Self::V2(p) => p.serialize(serializer),
        }
    }
}

impl<'de> Deserialize<'de> for ProjectDocument {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = serde_json::Value::deserialize(deserializer)?;
        let fmt = value
            .get("format")
            .and_then(|v| v.as_u64())
            .ok_or_else(|| {
                serde::de::Error::custom(
                    "Missing or invalid integer `format` field (expected 1 or 2)",
                )
            })?;
        match fmt {
            1 => serde_json::from_value(value)
                .map(Self::V1)
                .map_err(serde::de::Error::custom),
            2 => serde_json::from_value(value)
                .map(Self::V2)
                .map_err(serde::de::Error::custom),
            other => Err(serde::de::Error::custom(format!(
                "Unsupported project format {other}; expected 1 or 2"
            ))),
        }
    }
}

impl JsonSchema for ProjectDocument {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "ProjectDocument".into()
    }

    fn json_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
        let s2 = generator.subschema_for::<ProjectV2>();
        let s1 = generator.subschema_for::<ProjectV1>();
        schemars::json_schema!({
            "title": "StemDesk Project Document",
            "description": "StemDesk vNext project file supporting format 2 (vNext) and format 1 (v0.2 compatibility).",
            "oneOf": [s2, s1]
        })
    }
}

// ---------------------------------------------------------------------------
// Format 1 (v0.2) Authoring Types — exact backward compatibility
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProjectV1 {
    #[schemars(range(min = 1, max = 1))]
    pub format: u8,
    pub bpm: f64,
    pub bars: u32,
    #[serde(default)]
    pub tail: f64,
    pub tracks: BTreeMap<String, TrackV1>,
    #[serde(default)]
    pub buses: BTreeMap<String, BusV1>,
    #[serde(default)]
    pub master: MasterV1,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BusV1 {
    #[serde(default = "param_zero")]
    pub gain: Param,
    #[serde(default = "param_zero")]
    pub pan: Param,
    #[serde(default)]
    pub fx: Vec<FxV1>,
    #[serde(default)]
    pub mute: bool,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MasterV1 {
    #[serde(default = "param_zero")]
    pub gain: Param,
    #[serde(default = "param_zero")]
    pub pan: Param,
    #[serde(default)]
    pub fx: Vec<FxV1>,
    #[serde(default)]
    pub mute: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TrackV1 {
    #[serde(default = "param_zero")]
    pub gain: Param,
    #[serde(default = "param_zero")]
    pub pan: Param,
    #[serde(default)]
    pub fx: Vec<FxV1>,
    #[serde(default)]
    pub mute: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stack: Option<StackSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub patch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub midi: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub midi_track: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<Vec<[f64; 4]>>,
    #[serde(default)]
    pub start: f64,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub macros: BTreeMap<String, f64>,
    #[serde(default = "default_master_output")]
    pub output: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub sends: BTreeMap<String, Param>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum FxV1 {
    Hp {
        hz: f64,
        #[serde(default)]
        wet: Option<Param>,
    },
    Lp {
        hz: f64,
        #[serde(default)]
        wet: Option<Param>,
    },
    Bell {
        hz: f64,
        #[serde(default = "default_q_08_f64")]
        q: f64,
        #[serde(default)]
        db: f64,
        #[serde(default)]
        wet: Option<Param>,
    },
    Sweep {
        hz: Param,
        #[serde(default = "default_q_09")]
        q: Param,
        #[serde(default)]
        wet: Option<Param>,
    },
    Image {
        hz: f64,
        #[serde(default = "default_one")]
        low: f64,
        #[serde(default = "default_one")]
        high: f64,
        #[serde(default)]
        wet: Option<Param>,
    },
    Gain {
        #[serde(default)]
        db: f64,
        #[serde(default)]
        wet: Option<Param>,
    },
    Width {
        #[serde(default = "default_one")]
        amount: f64,
        #[serde(default)]
        wet: Option<Param>,
    },
    Saturate {
        #[serde(default = "default_drive_3_f64")]
        drive: f64,
        #[serde(default = "default_trim_neg2_f64")]
        trim: f64,
        #[serde(default)]
        wet: Option<Param>,
    },
    Compress {
        #[serde(default = "default_threshold_neg18_f64")]
        threshold: f64,
        #[serde(default = "default_attack_5_f64")]
        attack: f64,
        #[serde(default = "default_release_110_f64")]
        release: f64,
        #[serde(default = "default_ratio_4_f64")]
        ratio: f64,
        #[serde(default = "default_depth_24_f64")]
        depth: f64,
        #[serde(default)]
        wet: Option<Param>,
    },
    Duck {
        key: String,
        #[serde(default = "default_threshold_neg18_f64")]
        threshold: f64,
        #[serde(default = "default_attack_5_f64")]
        attack: f64,
        #[serde(default = "default_release_110_f64")]
        release: f64,
        #[serde(default = "default_ratio_4_f64")]
        ratio: f64,
        #[serde(default = "default_depth_24_f64")]
        depth: f64,
        #[serde(default)]
        wet: Option<Param>,
    },
    Delay {
        #[serde(default = "default_delay_beats_f64")]
        beats: f64,
        #[serde(default = "default_delay_fb_f64")]
        feedback: f64,
        #[serde(default = "default_true")]
        pingpong: bool,
        #[serde(default)]
        wet: Option<Param>,
    },
    Room {
        #[serde(default = "default_room_seconds")]
        seconds: f64,
        #[serde(default)]
        wet: Option<Param>,
    },
}

fn default_q_08_f64() -> f64 {
    0.8
}
fn default_drive_3_f64() -> f64 {
    3.0
}
fn default_trim_neg2_f64() -> f64 {
    -2.0
}
fn default_threshold_neg18_f64() -> f64 {
    -18.0
}
fn default_attack_5_f64() -> f64 {
    5.0
}
fn default_release_110_f64() -> f64 {
    110.0
}
fn default_ratio_4_f64() -> f64 {
    4.0
}
fn default_depth_24_f64() -> f64 {
    24.0
}
fn default_delay_beats_f64() -> f64 {
    0.75
}
fn default_delay_fb_f64() -> f64 {
    0.32
}

// ---------------------------------------------------------------------------
// Format 2 (vNext) Authoring Types
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProjectV2 {
    #[schemars(range(min = 2, max = 2))]
    pub format: u8,
    #[serde(default = "default_sr")]
    pub sample_rate: u32,
    pub bpm: f64,
    #[serde(default = "default_time_sig")]
    pub time_sig: [u8; 2],
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tempo_map: Vec<TempoPoint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bars: Option<u32>,
    #[serde(default)]
    pub tail: f64,
    #[serde(default = "default_max_duration")]
    pub max_duration_secs: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sections: Option<Vec<SectionSpec>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub patterns: BTreeMap<String, PatternSpec>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub subgraphs: BTreeMap<String, SubgraphSpec>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub fx_chains: BTreeMap<String, FxChainSpec>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub macros: BTreeMap<String, MacroSpec>,
    pub tracks: BTreeMap<String, TrackSpec>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub buses: BTreeMap<String, BusSpec>,
    #[serde(default)]
    pub master: MasterSpec,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SectionSpec {
    pub name: String,
    pub bars: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum NoteKey {
    Midi(u8),
    Name(String),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum NoteBendTimeUnit {
    #[default]
    Seconds,
    Beats,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NoteBendPoint {
    pub time: f64,
    pub cents: f64,
    #[serde(default)]
    pub curve: CurveKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tension: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NoteBendDetailedSpec {
    #[serde(default)]
    pub unit: NoteBendTimeUnit,
    pub points: Vec<NoteBendPoint>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum NoteBendInput {
    Compact(Vec<[f64; 2]>),
    Detailed(NoteBendDetailedSpec),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RichNoteSpec {
    pub beat: f64,
    pub dur: f64,
    pub key: NoteKey,
    pub vel: f64,
    #[serde(default)]
    pub pitch_cents: f64,
    #[serde(default)]
    pub pan: f64,
    #[serde(default = "default_one")]
    pub probability: f64,
    #[serde(default)]
    pub channel: u8,
    #[serde(default)]
    pub slide: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bend: Option<NoteBendInput>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum NoteInput {
    Tuple([f64; 4]),
    Rich(RichNoteSpec),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StepGridSpec {
    pub step_beats: f64,
    pub lanes: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PatternSpec {
    pub length_beats: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<Vec<NoteInput>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steps: Option<StepGridSpec>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum StretchMode {
    #[default]
    None,
    Varispeed,
    Keylock,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AudioClipSpec {
    pub file: String,
    #[serde(default)]
    pub start_beat: f64,
    #[serde(default)]
    pub offset_sec: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub length_beats: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub length_sec: Option<f64>,
    #[serde(default)]
    pub gain_db: f64,
    #[serde(default = "default_fade_ms")]
    pub fade_in_ms: f64,
    #[serde(default = "default_fade_ms")]
    pub fade_out_ms: f64,
    #[serde(default)]
    pub pitch_semitones: f64,
    #[serde(default)]
    pub reverse: bool,
    #[serde(default)]
    pub stretch_mode: StretchMode,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HumanizeSpec {
    #[serde(default)]
    pub timing_ms: f64,
    #[serde(default)]
    pub velocity: f64,
    #[serde(default)]
    pub seed: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MidiClipSpec {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pattern: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<Vec<NoteInput>>,
    #[serde(default)]
    pub start_beat: f64,
    #[serde(default = "default_repeat")]
    pub repeat: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loop_beats: Option<f64>,
    #[serde(default)]
    pub transpose: i8,
    #[serde(default = "default_one")]
    pub velocity_scale: f64,
    #[serde(default)]
    pub swing: f64,
    #[serde(default = "default_half")]
    pub swing_grid_beats: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub humanize: Option<HumanizeSpec>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum TrackClipSpec {
    Audio(AudioClipSpec),
    Midi(MidiClipSpec),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SendTap {
    PreFader,
    #[default]
    PostFader,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DetailedSendSpec {
    pub gain: Param,
    #[serde(default)]
    pub tap: SendTap,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum SendSpec {
    Shorthand(Param),
    Detailed(DetailedSendSpec),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SidechainTap {
    Dry,
    PostFx,
    #[default]
    PostFader,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SidechainSpec {
    pub source: String,
    #[serde(default)]
    pub tap: SidechainTap,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TrackSpec {
    #[serde(default = "param_zero")]
    pub gain: Param,
    #[serde(default = "param_zero")]
    pub pan: Param,
    #[serde(default)]
    pub fx: Vec<FxSpec>,
    #[serde(default)]
    pub mute: bool,
    #[serde(default = "default_master_output")]
    pub output: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub sends: BTreeMap<String, SendSpec>,

    // Audio / clip sources
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(default)]
    pub start: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clips: Option<Vec<TrackClipSpec>>,

    // Instrument sources
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stack: Option<StackSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sampler: Option<SamplerSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modular: Option<ModularSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drum_rack: Option<DrumRackSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clap: Option<ClapInstrumentSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub patch: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub macros: BTreeMap<String, TrackMacroEntry>,

    // Performance inputs
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub midi: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub midi_track: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<Vec<NoteInput>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BusSpec {
    #[serde(default = "param_zero")]
    pub gain: Param,
    #[serde(default = "param_zero")]
    pub pan: Param,
    #[serde(default)]
    pub fx: Vec<FxSpec>,
    #[serde(default)]
    pub mute: bool,
    #[serde(default = "default_master_output")]
    pub output: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub sends: BTreeMap<String, SendSpec>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub macros: BTreeMap<String, MacroSpec>,
}

impl Default for BusSpec {
    fn default() -> Self {
        Self {
            gain: param_zero(),
            pan: param_zero(),
            fx: Vec::new(),
            mute: false,
            output: default_master_output(),
            sends: BTreeMap::new(),
            macros: BTreeMap::new(),
        }
    }
}

// ---------------------------------------------------------------------------
// Composable FX Chains, Containers & Native Macros (Phase 2)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum ParamTargets {
    Single(String),
    Multiple(Vec<String>),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FxChainSpec {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub params: BTreeMap<String, ParamTargets>,
    pub fx: Vec<FxSpec>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FxBranchSpec {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default = "param_zero")]
    pub gain: Param,
    #[serde(default = "param_zero")]
    pub pan: Param,
    #[serde(default)]
    pub mute: bool,
    #[serde(default)]
    pub phase_invert: bool,
    #[serde(default)]
    pub fx: Vec<FxSpec>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MultibandSplitBand {
    #[serde(default = "param_zero")]
    pub gain: Param,
    #[serde(default = "param_zero")]
    pub pan: Param,
    #[serde(default)]
    pub mute: bool,
    #[serde(default)]
    pub fx: Vec<FxSpec>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MidSideChannelSpec {
    #[serde(default = "param_zero")]
    pub gain: Param,
    #[serde(default)]
    pub mute: bool,
    #[serde(default)]
    pub fx: Vec<FxSpec>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MacroCurve {
    #[default]
    Linear,
    Exp,
    Log,
    SCurve,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MacroBindingSpec {
    pub target: String,
    pub min: f64,
    pub max: f64,
    #[serde(default)]
    pub curve: MacroCurve,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tension: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MacroSpec {
    #[serde(default = "param_zero")]
    pub value: Param,
    pub bindings: Vec<MacroBindingSpec>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum TrackMacroEntry {
    /// Legacy Surge XT `.fxp` scalar override (valid ONLY when `track.patch.is_some()`)
    SurgeScalar(f64),
    /// Native StemDesk macro (valid on ANY Format 2 track)
    Native(MacroSpec),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DynamicEqBandMode {
    #[default]
    Bell,
    LowShelf,
    HighShelf,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DynamicEqBandSpec {
    #[serde(default)]
    pub mode: DynamicEqBandMode,
    pub hz: Param,
    #[serde(default = "param_one")]
    pub q: Param,
    #[serde(default = "param_zero")]
    pub gain_db: Param,
    #[serde(default = "default_threshold_neg18")]
    pub threshold_db: Param,
    #[serde(default = "default_dyn_range_neg6")]
    pub range_db: Param,
    #[serde(default = "default_ratio_3")]
    pub ratio: Param,
    #[serde(default = "default_knee_6")]
    pub knee_db: f64,
    #[serde(default = "default_attack_8")]
    pub attack_ms: Param,
    #[serde(default = "default_release_80")]
    pub release_ms: Param,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sc_hz: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sc_q: Option<f64>,
    #[serde(default)]
    pub bypass: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MasterSpec {
    #[serde(default = "param_zero")]
    pub gain: Param,
    #[serde(default = "param_zero")]
    pub pan: Param,
    #[serde(default)]
    pub fx: Vec<FxSpec>,
    #[serde(default)]
    pub mute: bool,
    #[serde(default = "default_safety_ceiling")]
    pub safety_ceiling_dbtp: Option<f64>,
}

impl Default for MasterSpec {
    fn default() -> Self {
        Self {
            gain: param_zero(),
            pan: param_zero(),
            fx: Vec::new(),
            mute: false,
            safety_ceiling_dbtp: default_safety_ceiling(),
        }
    }
}

// ---------------------------------------------------------------------------
// Instruments: Stack, Sampler, Modular, CLAP
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StackFilterSpec {
    pub hz: f64,
    #[serde(default = "default_q_0707_f64")]
    pub q: f64,
    #[serde(default)]
    pub env_amount: f64,
    #[serde(default = "default_stack_decay")]
    pub decay_ms: f64,
}

fn default_q_0707_f64() -> f64 {
    std::f64::consts::FRAC_1_SQRT_2
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StackSpec {
    pub voices: Vec<[f64; 3]>,
    pub harmonics: Vec<f64>,
    #[serde(default)]
    pub seed: u64,
    #[serde(default = "default_stack_attack")]
    pub attack: Param,
    #[serde(default = "stack_decay_param")]
    pub decay: Param,
    #[serde(default = "default_stack_sustain")]
    pub sustain: Param,
    #[serde(default = "default_stack_release")]
    pub release: Param,
    #[serde(default)]
    pub glide: f64,
    #[serde(default)]
    pub bend: f64,
    #[serde(default = "default_stack_drift")]
    pub drift: f64,
    #[serde(default = "param_one")]
    pub spread: Param,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filter: Option<StackFilterSpec>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ZoneMode {
    #[default]
    OneShot,
    Gated,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ZoneAdsrSpec {
    #[serde(default = "d_adsr_attack")]
    pub attack_ms: f64,
    #[serde(default = "d_adsr_decay")]
    pub decay_ms: f64,
    #[serde(default = "default_one")]
    pub sustain: f64,
    #[serde(default = "d_adsr_release")]
    pub release_ms: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ZonePitchEnvSpec {
    pub semitones: f64,
    pub decay_ms: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ZoneFilterSpec {
    pub mode: SvfMode,
    pub hz: f64,
    #[serde(default = "default_q_0707_f64")]
    pub q: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SamplerZoneSpec {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub file: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<NoteKey>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_range: Option<[NoteKey; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_key: Option<NoteKey>,
    #[serde(default = "default_vel_range")]
    pub vel_range: [f64; 2],
    #[serde(default)]
    pub mode: ZoneMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub choke_group: Option<String>,
    #[serde(default)]
    pub gain_db: f64,
    #[serde(default)]
    pub pan: f64,
    #[serde(default)]
    pub tune_cents: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trim_start_sec: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trim_end_sec: Option<f64>,
    #[serde(default)]
    pub reverse: bool,
    #[serde(default)]
    pub loop_sample: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub amp_env: Option<ZoneAdsrSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pitch_env: Option<ZonePitchEnvSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filter: Option<ZoneFilterSpec>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SamplerSpec {
    pub zones: Vec<SamplerZoneSpec>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PolyphonyMode {
    #[default]
    Poly,
    Mono,
    Drone,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OscWave {
    Sine,
    Saw,
    Square,
    Tri,
    SuperSaw,
    SuperPulse,
    WhiteNoise,
    PinkNoise,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum EnvCurveMode {
    #[default]
    NoteTime,
    BeatTime,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MathOp {
    Add,
    Sub,
    Mul,
    ScaleOffset,
    Clip,
    Abs,
    Tanh,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MixInput {
    pub signal: String,
    #[serde(default = "sop_one")]
    pub gain: SignalOrParam,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SvfMode {
    Lp,
    Hp,
    Bp,
    Notch,
    Bell,
    LowShelf,
    HighShelf,
    Allpass,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FormantMode {
    #[default]
    Svf,
    Stft,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FormantBand {
    pub hz: SignalOrParam,
    #[serde(default = "sop_half")]
    pub width_oct: SignalOrParam,
    #[serde(default = "sop_zero")]
    pub db: SignalOrParam,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BandshapePoint {
    #[serde(default)]
    pub low_hz: Option<f64>,
    #[serde(default)]
    pub high_hz: Option<f64>,
    pub amp: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ModalModeSpec {
    pub ratio: f64,
    #[serde(default = "default_modal_decay")]
    pub decay_ms: f64,
    #[serde(default = "default_one")]
    pub gain: f64,
    #[serde(default)]
    pub pan: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DrumRackPadSpec {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<NoteKey>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_range: Option<[NoteKey; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_key: Option<NoteKey>,
    #[serde(default = "default_vel_range")]
    pub vel_range: [f64; 2],
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub choke_group: Option<String>,
    #[serde(default = "default_choke_fade_ms")]
    pub choke_fade_ms: f64,
    #[serde(default)]
    pub gain_db: f64,
    #[serde(default)]
    pub pan: f64,
    pub modular: ModularSpec,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DrumRackSpec {
    pub pads: Vec<DrumRackPadSpec>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SubgraphSpec {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inputs: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub params: BTreeMap<String, Param>,
    pub nodes: BTreeMap<String, ModularNodeSpec>,
    pub output: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ModularSpec {
    #[serde(default)]
    pub polyphony: PolyphonyMode,
    #[serde(default = "default_max_voices")]
    pub max_voices: u8,
    #[serde(default)]
    pub glide_ms: f64,
    #[serde(default)]
    pub slide_only: bool,
    pub nodes: BTreeMap<String, ModularNodeSpec>,
    pub output: String,
}

/// Optional controls for super_saw and super_pulse.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UnisonSpec {
    /// Exponent of absolute voice position. Values above 1 cluster voices near the root.
    #[serde(default = "default_one")]
    pub detune_curve: f64,
    /// Center voice gain relative to the others, with total power normalized.
    #[serde(default)]
    pub center_db: f64,
    /// Continue each pooled oscillator at its last pitch between notes.
    #[serde(default)]
    pub free_run: bool,
}

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct OttBandSpec {
    pub up_threshold_db: Option<f64>,
    pub down_threshold_db: Option<f64>,
    pub attack_ms: Option<f64>,
    pub release_ms: Option<f64>,
    pub upward_ratio: Option<f64>,
    pub downward_ratio: Option<f64>,
    pub max_up_db: Option<f64>,
}

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct OttBands {
    pub low: OttBandSpec,
    pub mid: OttBandSpec,
    pub high: OttBandSpec,
}

impl OttBands {
    pub const UP_DB: [f64; 3] = [-36., -34., -36.];
    pub const DOWN_DB: [f64; 3] = [-20., -21., -24.];
    pub fn as_array(&self) -> [&OttBandSpec; 3] {
        [&self.low, &self.mid, &self.high]
    }
}

/// Complete 16-node declarative audio-rate synth graph subsuming `src/neuro.py` (#10).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
#[allow(clippy::large_enum_variant)]
pub enum ModularNodeSpec {
    Pitch {
        #[serde(default)]
        octave: i8,
        #[serde(default)]
        semitones: f64,
        #[serde(default)]
        cents: f64,
        #[serde(default)]
        mod_in: Option<String>,
        #[serde(default)]
        mod_semitones: f64,
    },
    Osc {
        wave: OscWave,
        freq: SignalOrParam,
        #[serde(default)]
        phase: f64,
        #[serde(default = "sop_half")]
        pulse_width: SignalOrParam,
        #[serde(default)]
        retrigger: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sync_in: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        unison: Option<UnisonSpec>,
        #[serde(default = "d_detune_12")]
        detune_cents: Param,
        #[serde(default = "d_voices_5")]
        voices: u8,
        #[serde(default = "d_spread_08")]
        spread: Param,
        #[serde(default)]
        seed: u64,
    },
    FmOsc {
        freq: SignalOrParam,
        #[serde(default = "sop_zero")]
        index: SignalOrParam,
        #[serde(default = "sop_two")]
        ratio: SignalOrParam,
        #[serde(default = "sop_zero")]
        warp: SignalOrParam,
        #[serde(default = "d_drive_225")]
        drive: f64,
        #[serde(default)]
        phase: f64,
        #[serde(default = "default_oversample")]
        oversample: u8,
    },
    Adsr {
        #[serde(default = "d_adsr_attack_param")]
        attack_ms: Param,
        #[serde(default = "d_adsr_decay_param")]
        decay_ms: Param,
        #[serde(default = "d_adsr_sustain")]
        sustain: Param,
        #[serde(default = "d_adsr_release_param")]
        release_ms: Param,
        #[serde(default = "default_one")]
        curve: f64,
    },
    EnvCurve {
        points: Vec<Breakpoint>,
        #[serde(default)]
        mode: EnvCurveMode,
    },
    Lfo {
        #[serde(default)]
        shape: LfoShape,
        rate: LfoRate,
        #[serde(default)]
        center: f64,
        #[serde(default = "default_one")]
        depth: f64,
        #[serde(default)]
        phase: f64,
        #[serde(default)]
        retrigger: bool,
        #[serde(default)]
        seed: u64,
    },
    Math {
        op: MathOp,
        a: SignalOrParam,
        #[serde(default)]
        b: Option<SignalOrParam>,
        #[serde(default = "default_one")]
        scale: f64,
        #[serde(default)]
        offset: f64,
        #[serde(default = "d_neg1e6")]
        min: f64,
        #[serde(default = "d_pos1e6")]
        max: f64,
    },
    Mix {
        inputs: Vec<MixInput>,
    },
    StereoPair {
        mid: SignalOrParam,
        side: SignalOrParam,
        #[serde(default = "sop_one")]
        width: SignalOrParam,
    },
    Svf {
        input: String,
        mode: SvfMode,
        hz: SignalOrParam,
        #[serde(default = "sop_0707")]
        q: SignalOrParam,
        #[serde(default = "sop_zero")]
        db: SignalOrParam,
        #[serde(default = "default_slope_db")]
        slope_db: u8,
    },
    FormantSweep {
        input: String,
        #[serde(default)]
        mode: FormantMode,
        bands: Vec<FormantBand>,
        #[serde(default = "default_fft_size")]
        fft_size: usize,
        #[serde(default = "default_hop_size")]
        hop_size: usize,
    },
    Comb {
        input: String,
        delay_ms: SignalOrParam,
        #[serde(default = "sop_08")]
        depth: SignalOrParam,
        #[serde(default = "sop_zero")]
        feedback: SignalOrParam,
        #[serde(default = "sop_16000")]
        damping_hz: SignalOrParam,
        #[serde(default = "default_comb_detune")]
        stereo_detune: f64,
        #[serde(default = "default_max_delay_ms")]
        max_delay_ms: f64,
    },
    Bandshape {
        input: String,
        bands: Vec<BandshapePoint>,
        #[serde(default = "default_bandshape_order")]
        order: u8,
    },
    SplitDrive {
        input: String,
        #[serde(default = "default_mb_low")]
        low_hz: f64,
        #[serde(default = "default_mb_high")]
        high_hz: f64,
        drive: [SignalOrParam; 3],
        #[serde(default = "sop_ones_3")]
        gain: [SignalOrParam; 3],
        #[serde(default)]
        mode: SaturateMode,
        #[serde(default = "default_oversample")]
        oversample: u8,
    },
    Saturate {
        input: String,
        #[serde(default = "sop_three")]
        drive_db: SignalOrParam,
        #[serde(default = "sop_zero")]
        trim_db: SignalOrParam,
        #[serde(default)]
        mode: SaturateMode,
        #[serde(default = "default_oversample")]
        oversample: u8,
    },
    Width {
        input: String,
        #[serde(default = "sop_055")]
        amount: SignalOrParam,
        #[serde(default = "d_width_low")]
        low_hz: f64,
        #[serde(default = "default_true")]
        rms_match: bool,
    },
    ModalBank {
        input: String,
        freq: SignalOrParam,
        modes: Vec<ModalModeSpec>,
    },
    Velocity {
        #[serde(default = "default_one")]
        curve: f64,
        #[serde(default)]
        min: f64,
        #[serde(default = "default_one")]
        max: f64,
    },
    KeyTrack {
        #[serde(default = "default_keytrack_root")]
        root_midi: f64,
        #[serde(default = "default_one")]
        scale: f64,
        #[serde(default)]
        offset: f64,
    },
    Subgraph {
        name: String,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        inputs: BTreeMap<String, SignalOrParam>,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        params: BTreeMap<String, SignalOrParam>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PresetRef {
    SurgeFxp(String),
    ClapState(String),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ClapInstrumentSpec {
    pub plugin: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<PresetRef>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub macros: BTreeMap<String, f64>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub params: BTreeMap<String, Param>,
}

// ---------------------------------------------------------------------------
// Format 2 Built-in + CLAP FX Specifications
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DetectorMode {
    #[default]
    Peak,
    Rms,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SaturateMode {
    #[default]
    Tanh,
    SoftClip,
    HardClip,
    Tube,
    Tape,
    Fold,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RoomMode {
    #[default]
    Fdn,
    Conv,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ImagePhase {
    #[default]
    Linear,
    ZeroLatency,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EqBandSpec {
    pub mode: SvfMode,
    pub hz: Param,
    #[serde(default = "default_q_0707")]
    pub q: Param,
    #[serde(default = "param_zero")]
    pub db: Param,
    #[serde(default = "default_slope_db")]
    pub slope_db: u8,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ClapFxSpec {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub plugin: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<PresetRef>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub macros: BTreeMap<String, f64>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub params: BTreeMap<String, Param>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sidechain: Option<SidechainSpec>,
    #[serde(default = "param_one")]
    pub wet: Param,
    #[serde(default)]
    pub bypass: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
#[allow(clippy::large_enum_variant)]
pub enum FxSpec {
    Hp {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        hz: Param,
        #[serde(default = "default_q_0707")]
        q: Param,
        #[serde(default = "default_slope_db")]
        slope_db: u8,
        #[serde(default)]
        wet: Option<Param>,
        #[serde(default)]
        bypass: bool,
    },
    Lp {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        hz: Param,
        #[serde(default = "default_q_0707")]
        q: Param,
        #[serde(default = "default_slope_db")]
        slope_db: u8,
        #[serde(default)]
        wet: Option<Param>,
        #[serde(default)]
        bypass: bool,
    },
    Bp {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        hz: Param,
        #[serde(default = "default_q_0707")]
        q: Param,
        #[serde(default = "default_slope_db")]
        slope_db: u8,
        #[serde(default)]
        wet: Option<Param>,
        #[serde(default)]
        bypass: bool,
    },
    Notch {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        hz: Param,
        #[serde(default = "default_q_0707")]
        q: Param,
        #[serde(default)]
        wet: Option<Param>,
        #[serde(default)]
        bypass: bool,
    },
    Bell {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        hz: Param,
        #[serde(default = "default_q_08")]
        q: Param,
        #[serde(default = "param_zero")]
        db: Param,
        #[serde(default)]
        wet: Option<Param>,
        #[serde(default)]
        bypass: bool,
    },
    LowShelf {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        hz: Param,
        #[serde(default = "default_q_0707")]
        q: Param,
        #[serde(default = "param_zero")]
        db: Param,
        #[serde(default)]
        wet: Option<Param>,
        #[serde(default)]
        bypass: bool,
    },
    HighShelf {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        hz: Param,
        #[serde(default = "default_q_0707")]
        q: Param,
        #[serde(default = "param_zero")]
        db: Param,
        #[serde(default)]
        wet: Option<Param>,
        #[serde(default)]
        bypass: bool,
    },
    Allpass {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        hz: Param,
        #[serde(default = "default_q_0707")]
        q: Param,
        #[serde(default)]
        wet: Option<Param>,
        #[serde(default)]
        bypass: bool,
    },
    Eq {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        bands: Vec<EqBandSpec>,
        #[serde(default = "default_one_u8")]
        oversample: u8,
        #[serde(default)]
        wet: Option<Param>,
        #[serde(default)]
        bypass: bool,
    },
    DynamicEq {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        bands: Vec<DynamicEqBandSpec>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        key: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sidechain: Option<SidechainSpec>,
        #[serde(default = "default_detector_rms")]
        detector: DetectorMode,
        #[serde(default)]
        lookahead_ms: f64,
        #[serde(default = "default_one_u8")]
        oversample: u8,
        #[serde(default)]
        wet: Option<Param>,
        #[serde(default)]
        bypass: bool,
    },
    Sweep {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        hz: Param,
        #[serde(default = "default_q_09")]
        q: Param,
        #[serde(default)]
        wet: Option<Param>,
        #[serde(default)]
        bypass: bool,
    },
    Gain {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        #[serde(default = "param_zero")]
        db: Param,
        #[serde(default)]
        wet: Option<Param>,
        #[serde(default)]
        bypass: bool,
    },
    Width {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        #[serde(default = "param_one")]
        amount: Param,
        #[serde(default)]
        wet: Option<Param>,
        #[serde(default)]
        bypass: bool,
    },
    Image {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        hz: f64,
        #[serde(default = "param_one")]
        low: Param,
        #[serde(default = "param_one")]
        high: Param,
        #[serde(default)]
        phase: ImagePhase,
        #[serde(default)]
        wet: Option<Param>,
        #[serde(default)]
        bypass: bool,
    },
    DcBlock {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        #[serde(default = "default_dc_hz")]
        hz: f64,
        #[serde(default)]
        wet: Option<Param>,
        #[serde(default)]
        bypass: bool,
    },
    Saturate {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        #[serde(default = "default_drive_3")]
        drive: Param,
        #[serde(default = "default_trim_neg2")]
        trim: Param,
        #[serde(default)]
        mode: SaturateMode,
        #[serde(default = "default_oversample")]
        oversample: u8,
        #[serde(default)]
        wet: Option<Param>,
        #[serde(default)]
        bypass: bool,
    },
    Bitcrush {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        #[serde(default = "default_bits_8")]
        bits: Param,
        #[serde(default = "default_rate_12000")]
        rate_hz: Param,
        #[serde(default)]
        wet: Option<Param>,
        #[serde(default)]
        bypass: bool,
    },
    Ott {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        #[serde(default = "default_ott_low")]
        low_hz: f64,
        #[serde(default = "default_ott_high")]
        high_hz: f64,
        #[serde(default = "default_ott_depth")]
        depth: Param,
        #[serde(default = "default_ott_time")]
        time: f64,
        #[serde(default = "param_zero")]
        in_gain_db: Param,
        #[serde(default = "param_zero")]
        out_gain_db: Param,
        #[serde(default = "default_zero_3")]
        band_gains_db: [f64; 3],
        #[serde(default = "default_ott_up_ratio")]
        upward_ratio: f64,
        #[serde(default = "default_ott_down_ratio")]
        downward_ratio: f64,
        #[serde(default = "default_ott_max_up")]
        max_up_db: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bands: Option<Box<crate::spec::OttBands>>,
        #[serde(default)]
        wet: Option<Param>,
        #[serde(default)]
        bypass: bool,
    },
    Transient {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        #[serde(default = "param_zero")]
        attack_db: Param,
        #[serde(default = "param_zero")]
        sustain_db: Param,
        #[serde(default = "default_one")]
        speed: f64,
        #[serde(default)]
        wet: Option<Param>,
        #[serde(default)]
        bypass: bool,
    },
    Clipper {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        #[serde(default = "param_zero")]
        ceiling_db: Param,
        #[serde(default = "param_zero")]
        drive_db: Param,
        #[serde(default = "default_clip_knee")]
        knee_db: f64,
        #[serde(default)]
        asymmetry: f64,
        #[serde(default = "default_clip_tone")]
        tone_hz: f64,
        #[serde(default = "default_oversample")]
        oversample: u8,
        #[serde(default)]
        wet: Option<Param>,
        #[serde(default)]
        bypass: bool,
    },
    Chorus {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        #[serde(default = "default_chorus_rate")]
        rate_hz: Param,
        #[serde(default = "default_chorus_depth")]
        depth_ms: Param,
        #[serde(default = "default_chorus_delay")]
        delay_ms: f64,
        #[serde(default = "param_zero")]
        feedback: Param,
        #[serde(default = "default_chorus_hp")]
        hp_hz: f64,
        #[serde(default = "default_chorus_lp")]
        lp_hz: f64,
        #[serde(default = "param_one")]
        width: Param,
        #[serde(default)]
        wet: Option<Param>,
        #[serde(default)]
        bypass: bool,
    },
    Phaser {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        #[serde(default = "default_phaser_stages")]
        stages: u8,
        #[serde(default = "default_phaser_rate")]
        rate_hz: Param,
        #[serde(default = "default_phaser_min")]
        min_hz: f64,
        #[serde(default = "default_phaser_max")]
        max_hz: f64,
        #[serde(default = "default_phaser_fb")]
        feedback: Param,
        #[serde(default = "default_phaser_st")]
        stereo_phase: f64,
        #[serde(default)]
        wet: Option<Param>,
        #[serde(default)]
        bypass: bool,
    },
    Diffuser {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        #[serde(default = "default_diffuser_stages")]
        stages: u8,
        #[serde(default = "default_diffuser_low_hz")]
        low_hz: f64,
        #[serde(default = "default_diffuser_freq")]
        freq_hz: Param,
        #[serde(default = "default_diffuser_spread")]
        spread: Param,
        #[serde(default)]
        haas_ms: f64,
        #[serde(default)]
        wet: Option<Param>,
        #[serde(default)]
        bypass: bool,
    },
    MultibandDrive {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        #[serde(default = "default_mb_low")]
        low_hz: f64,
        #[serde(default = "default_mb_high")]
        high_hz: f64,
        #[serde(default = "default_mb_drive")]
        drive: [Param; 3],
        #[serde(default = "default_mb_gain")]
        gain: [Param; 3],
        #[serde(default)]
        mode: SaturateMode,
        #[serde(default = "default_oversample")]
        oversample: u8,
        #[serde(default)]
        wet: Option<Param>,
        #[serde(default)]
        bypass: bool,
    },
    Compress {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        #[serde(default = "default_threshold_neg18")]
        threshold: Param,
        #[serde(default = "default_attack_5")]
        attack: Param,
        #[serde(default = "default_release_110")]
        release: Param,
        #[serde(default = "default_ratio_4")]
        ratio: Param,
        #[serde(default = "default_depth_24")]
        depth: Param,
        #[serde(default = "param_zero")]
        makeup_db: Param,
        #[serde(default)]
        knee: f64,
        #[serde(default)]
        detector: DetectorMode,
        #[serde(default)]
        sc_hp_hz: Option<f64>,
        #[serde(default)]
        lookahead_ms: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sidechain: Option<SidechainSpec>,
        #[serde(default)]
        wet: Option<Param>,
        #[serde(default)]
        bypass: bool,
    },
    Duck {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        key: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sidechain: Option<SidechainSpec>,
        #[serde(default = "default_threshold_neg18")]
        threshold: Param,
        #[serde(default = "default_attack_5")]
        attack: Param,
        #[serde(default = "default_release_110")]
        release: Param,
        #[serde(default = "default_ratio_4")]
        ratio: Param,
        #[serde(default = "default_depth_24")]
        depth: Param,
        #[serde(default = "param_zero")]
        makeup_db: Param,
        #[serde(default)]
        knee: f64,
        #[serde(default)]
        detector: DetectorMode,
        #[serde(default)]
        sc_hp_hz: Option<f64>,
        #[serde(default)]
        lookahead_ms: f64,
        #[serde(default)]
        wet: Option<Param>,
        #[serde(default)]
        bypass: bool,
    },
    Limit {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        #[serde(default = "default_limit_ceiling")]
        ceiling_dbtp: Param,
        #[serde(default = "param_zero")]
        drive_db: Param,
        #[serde(default = "default_limit_lookahead")]
        lookahead_ms: f64,
        #[serde(default = "default_limit_release")]
        release_ms: f64,
        #[serde(default = "default_true")]
        true_peak: bool,
        #[serde(default = "default_true")]
        link: bool,
        #[serde(default)]
        wet: Option<Param>,
        #[serde(default)]
        bypass: bool,
    },
    Delay {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        #[serde(default = "default_delay_beats")]
        beats: Param,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ms: Option<Param>,
        #[serde(default = "default_delay_fb")]
        feedback: Param,
        #[serde(default = "default_true")]
        pingpong: bool,
        #[serde(default = "default_delay_damp")]
        damping_hz: Param,
        #[serde(default = "default_delay_hp")]
        hp_hz: Param,
        #[serde(default = "param_zero")]
        mod_rate_hz: Param,
        #[serde(default = "param_zero")]
        mod_depth_ms: Param,
        #[serde(default = "default_delay_max_ms")]
        max_delay_ms: f64,
        #[serde(default)]
        wet: Option<Param>,
        #[serde(default)]
        bypass: bool,
    },
    Room {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        #[serde(default)]
        mode: RoomMode,
        #[serde(default = "default_room_seconds")]
        seconds: f64,
        #[serde(default)]
        pre_delay_ms: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ir_file: Option<String>,
        #[serde(default = "default_room_hp")]
        hp_hz: f64,
        #[serde(default = "default_room_lp")]
        lp_hz: f64,
        #[serde(default = "default_room_damp")]
        damping_hz: Param,
        #[serde(default = "param_one")]
        width: Param,
        #[serde(default = "default_room_seed")]
        seed: u64,
        #[serde(default)]
        wet: Option<Param>,
        #[serde(default)]
        bypass: bool,
    },
    FxChain {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        name: String,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        params: BTreeMap<String, serde_json::Value>,
        #[serde(default)]
        wet: Option<Param>,
        #[serde(default)]
        bypass: bool,
    },
    Parallel {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        dry_db: Option<Param>,
        branches: Vec<FxBranchSpec>,
        #[serde(default)]
        wet: Option<Param>,
        #[serde(default)]
        bypass: bool,
    },
    MultibandSplit {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        #[serde(default = "default_mb_low")]
        low_hz: f64,
        #[serde(default = "default_mb_high")]
        high_hz: f64,
        #[serde(default)]
        low: MultibandSplitBand,
        #[serde(default)]
        mid: MultibandSplitBand,
        #[serde(default)]
        high: MultibandSplitBand,
        #[serde(default)]
        wet: Option<Param>,
        #[serde(default)]
        bypass: bool,
    },
    MidSide {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        #[serde(default)]
        mid: MidSideChannelSpec,
        #[serde(default)]
        side: MidSideChannelSpec,
        #[serde(default)]
        wet: Option<Param>,
        #[serde(default)]
        bypass: bool,
    },
    Clap(ClapFxSpec),
}

// Unused helper suppression if any
#[allow(dead_code)]
fn _keep_defaults_linked() -> f64 {
    default_two()
}
