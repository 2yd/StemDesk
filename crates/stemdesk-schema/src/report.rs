use std::collections::BTreeMap;
use std::path::PathBuf;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::audio::{BarRange, DEFAULT_BLOCK_SIZE, DitherMode, OutputFormat};

/// Per-FX processor telemetry.
/// Convention: GR values are positive attenuation magnitudes in dB (`>= 0.0`; `6.0` = `-6 dB` GR).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ProcessorTelemetry {
    pub fx_id: String,
    pub fx_type: String,
    #[serde(default)]
    pub bypassed: bool,
    pub latency_samples: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_gr_db: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub avg_gr_db: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_ratio: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ceiling_hits: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_true_peak_dbtp: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_true_peak_dbtp: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_rms_dbfs: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_rms_dbfs: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clipped_samples: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct BandMetrics {
    pub hz_low: f64,
    pub hz_high: f64,
    pub rms_dbfs: f64,
    pub relative_db: f64,
    pub width: f64,
    pub side_to_mid_db: f64,
    pub correlation: Option<f64>,
    /// Energy lost when summing L/R to mono in dB (>= 0.0; 0.0 = mono, 3.01 = uncorrelated/hard-panned).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mono_loss_db: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct BandsProfile {
    pub sub: BandMetrics,
    pub bass: BandMetrics,
    pub low_mid: BandMetrics,
    pub mid: BandMetrics,
    pub hi_mid: BandMetrics,
    pub presence: BandMetrics,
    pub air: BandMetrics,
}

impl BandsProfile {
    pub fn iter_named(&self) -> [(&'static str, &BandMetrics); 7] {
        [
            ("sub", &self.sub),
            ("bass", &self.bass),
            ("low_mid", &self.low_mid),
            ("mid", &self.mid),
            ("hi_mid", &self.hi_mid),
            ("presence", &self.presence),
            ("air", &self.air),
        ]
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TrackPeakContribution {
    pub track: String,
    pub projected_share: f64,
    pub local_rms_dbfs: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PeakLocation {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bar: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub beat: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bar_beat: Option<String>,
    pub frame: usize,
    pub seconds: f64,
    pub value_dbtp: f64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub top_contributors: Vec<TrackPeakContribution>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct BarMetrics {
    pub bar: u32,
    pub lufs: Option<f64>,
    pub rms_dbfs: f64,
    pub peak_dbfs: f64,
    pub true_peak_dbtp: f64,
    pub correlation: Option<f64>,
    pub crest_db: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AudioAnalysis {
    // Baseline format: 1 fields preserved identically
    pub seconds: f64,
    pub frames: usize,
    pub peak_dbfs: f64,
    pub true_peak_dbtp: f64,
    pub lufs_i: Option<f64>,
    pub rms_dbfs: f64,
    pub correlation: Option<f64>,

    // vNext psychoacoustic & dynamics fields
    pub lufs_s_max: Option<f64>,
    pub lufs_s_min: Option<f64>,
    pub lufs_m_max: Option<f64>,
    pub lra_lu: Option<f64>,
    pub crest_db: f64,
    pub plr_db: Option<f64>,
    pub dc_offset_dbfs: f64,
    pub spectral_centroid_hz: f64,
    pub sub_mono_safe: bool,
    pub bands: BandsProfile,
    pub peak_location: PeakLocation,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub per_bar: Vec<BarMetrics>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct MaskingClash {
    pub track_a: String,
    pub track_b: String,
    pub band: String,
    pub hz_range: [f64; 2],
    pub clash_score: f64,
    pub overlap_ratio: f64,
    pub worst_bar: u32,
    pub energy_diff_db: f64,
    /// Cross-stem phase correlation over clashing frames in [-1.0, 1.0]; negative indicates phase cancellation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase_correlation: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct BandDelta {
    pub band: String,
    pub hz_range: [f64; 2],
    pub level_delta_db: f64,
    pub width_delta: f64,
    pub correlation_delta: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct WindowRefDiff {
    pub index: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bar: Option<u32>,
    pub start_sec: f64,
    pub end_sec: f64,
    pub lufs_delta: Option<f64>,
    pub crest_delta: f64,
    pub bands: Vec<BandDelta>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RefDiffReport {
    pub mix_lufs_i: Option<f64>,
    pub ref_lufs_i: Option<f64>,
    pub gain_offset_db: f64,
    pub lufs_delta: Option<f64>,
    pub lra_delta: Option<f64>,
    pub crest_delta: f64,
    pub plr_delta: Option<f64>,
    pub spectral_centroid_delta_hz: f64,
    pub bands: Vec<BandDelta>,
    pub diagnostics: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub windows: Option<Vec<WindowRefDiff>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PdcEdgeReport {
    pub from: String,
    pub to: String,
    pub samples: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PdcReport {
    pub total_samples: usize,
    pub total_ms: f64,
    pub node_latencies: BTreeMap<String, usize>,
    pub edge_compensations: Vec<PdcEdgeReport>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CacheReport {
    pub source_hits: usize,
    pub source_misses: usize,
    pub node_hits: usize,
    pub node_misses: usize,
    pub elapsed_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RenderRangeReport {
    pub start_bar: u32,
    pub end_bar: u32,
    pub preroll_frames: u64,
    pub sim_frames: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RenderMode {
    Full,
    MixOnly,
    Preview,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MaskingStatus {
    Measured,
    SkippedInPreview,
    SkippedMixOnly,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ChannelInventory {
    /// All track IDs declared in the compiled project (sorted).
    #[serde(default)]
    pub tracks: Vec<String>,
    /// All bus IDs declared in the compiled project (sorted).
    #[serde(default)]
    pub buses: Vec<String>,
    /// Track IDs with per-track audio analysis present in `report.tracks`.
    #[serde(default)]
    pub rendered_tracks: Vec<String>,
    /// Bus IDs with per-bus audio analysis present in `report.buses`.
    #[serde(default)]
    pub rendered_buses: Vec<String>,
    /// Track IDs excluded from audible rendering (muted or pruned by `--solo`).
    #[serde(default)]
    pub muted_tracks: Vec<String>,
    /// Bus IDs excluded from audible rendering (muted or pruned by `--solo`).
    #[serde(default)]
    pub muted_buses: Vec<String>,
    /// Audible track IDs whose per-channel audio analysis was skipped (e.g. `--preview`).
    #[serde(default)]
    pub skipped_tracks: Vec<String>,
    /// Audible bus IDs whose per-channel audio analysis was skipped (e.g. `--preview`).
    #[serde(default)]
    pub skipped_buses: Vec<String>,
}

impl ChannelInventory {
    pub fn contains_track(&self, id: &str) -> bool {
        self.tracks.iter().any(|t| t == id)
    }

    pub fn contains_bus(&self, id: &str) -> bool {
        self.buses.iter().any(|b| b == id)
    }

    pub fn contains_channel(&self, id: &str) -> bool {
        id == "master" || self.contains_track(id) || self.contains_bus(id)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RenderCoverage {
    pub render_mode: RenderMode,
    pub masking_status: MaskingStatus,
    #[serde(default)]
    pub stems_exported: bool,
    #[serde(default)]
    pub mix_per_bar: bool,
    #[serde(default)]
    pub channel_per_bar: bool,
    #[serde(default)]
    pub peak_attribution: bool,
    #[serde(default)]
    pub verbose_report: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bar_range: Option<(u32, u32)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub solo: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub focused_channels: Vec<String>,
    #[serde(default)]
    pub channel_inventory: ChannelInventory,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RenderReport {
    /// A preview contains master analysis and FX telemetry but no stem analysis.
    #[serde(default)]
    pub preview: bool,
    /// Explicit render coverage & channel inventory (omitted on legacy reports).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coverage: Option<RenderCoverage>,
    pub path: String,
    pub report: String,
    pub bpm: f64,
    pub bars: u32,
    #[serde(rename = "loop")]
    pub loop_render: bool,
    pub sample_rate: u32,
    pub render_range: RenderRangeReport,
    #[serde(default)]
    pub timing_ms: BTreeMap<String, u64>,
    pub safety_gain_db: f64,
    pub mix: AudioAnalysis,
    pub tracks: BTreeMap<String, AudioAnalysis>,
    pub buses: BTreeMap<String, AudioAnalysis>,
    pub fx_telemetry: BTreeMap<String, Vec<ProcessorTelemetry>>,
    pub masking_clashes: Vec<MaskingClash>,
    pub pdc: PdcReport,
    pub cache: CacheReport,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct RenderOptions {
    pub output_dir: PathBuf,
    pub solo: Option<Vec<String>>,
    pub loop_render: bool,
    pub export_stems: bool,
    /// Skip stem retention, stem export, peak attribution and per-bar/masking analysis.
    pub preview: bool,
    pub bar_range: Option<BarRange>,
    pub fast_range: bool,
    pub safety_gain_db: Option<f64>,
    pub preroll_bars: Option<u32>,
    pub use_cache: bool,
    pub cache_dir: Option<PathBuf>,
    pub cache_mib: Option<u64>,
    pub block_size: usize,
    pub output_format: OutputFormat,
    pub dither: DitherMode,
    pub verbose_report: bool,
    pub focused_channels: Vec<String>,
    pub extra_clap_paths: Vec<PathBuf>,
}

impl RenderOptions {
    pub fn new(output_dir: PathBuf) -> Self {
        Self {
            output_dir,
            solo: None,
            loop_render: false,
            export_stems: true,
            preview: false,
            bar_range: None,
            fast_range: false,
            safety_gain_db: None,
            preroll_bars: None,
            use_cache: true,
            cache_dir: None,
            cache_mib: None,
            block_size: DEFAULT_BLOCK_SIZE,
            output_format: OutputFormat::Pcm24,
            dither: DitherMode::Tpdf,
            verbose_report: false,
            focused_channels: Vec::new(),
            extra_clap_paths: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct FreezeOptions {
    pub tracks: Option<Vec<String>>,
    pub use_cache: bool,
    pub cache_dir: Option<PathBuf>,
    pub cache_mib: Option<u64>,
    pub block_size: usize,
    pub extra_clap_paths: Vec<PathBuf>,
}

impl FreezeOptions {
    pub fn default_enabled() -> Self {
        Self {
            tracks: None,
            use_cache: true,
            cache_dir: None,
            cache_mib: None,
            block_size: DEFAULT_BLOCK_SIZE,
            extra_clap_paths: Vec::new(),
        }
    }
}
