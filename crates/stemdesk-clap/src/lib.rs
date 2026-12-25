use thiserror::Error;

#[derive(Debug, Error)]
pub enum ClapError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("CLAP error: {0}")]
    Message(String),
}

pub mod scanner {
    use super::ClapError;
    use serde::{Deserialize, Serialize};
    use std::path::{Path, PathBuf};

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct ClapPluginSummary {
        pub id: String,
        pub name: String,
        pub vendor: Option<String>,
        pub version: Option<String>,
        pub description: Option<String>,
        pub features: Vec<String>,
        pub bundle_path: PathBuf,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    pub struct ScanResult {
        pub search_paths: Vec<PathBuf>,
        pub plugins: Vec<ClapPluginSummary>,
        pub warnings: Vec<String>,
    }

    pub fn default_search_paths(_extra: &[PathBuf]) -> Vec<PathBuf> {
        unimplemented!("stemdesk-clap::scanner::default_search_paths implemented by plugin-eng")
    }

    pub fn scan_plugins(_extra_paths: &[PathBuf]) -> ScanResult {
        unimplemented!("stemdesk-clap::scanner::scan_plugins implemented by plugin-eng")
    }

    pub fn resolve_plugin_bundle(
        _id_or_path: &str,
        _extra_paths: &[PathBuf],
    ) -> Result<(PathBuf, String), ClapError> {
        unimplemented!("stemdesk-clap::scanner::resolve_plugin_bundle implemented by plugin-eng")
    }

    pub fn fingerprint_binary_path(_bundle_path: &Path) -> PathBuf {
        unimplemented!("stemdesk-clap::scanner::fingerprint_binary_path implemented by plugin-eng")
    }
}

pub mod preset {
    use super::ClapError;
    use serde::{Deserialize, Serialize};
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct SurgePatchInfo {
        pub name: Option<String>,
        pub macros: BTreeMap<String, f64>,
        pub bipolar_macros: BTreeMap<String, bool>,
    }

    #[derive(Debug, Clone)]
    pub enum PresetSource {
        Default,
        SurgeFxp {
            path: PathBuf,
            macros: BTreeMap<String, f64>,
        },
        ClapStateFile(PathBuf),
        ClapStateBytes(Vec<u8>),
    }

    pub fn inspect_surge_fxp(_path: &Path) -> Result<SurgePatchInfo, ClapError> {
        unimplemented!("stemdesk-clap::preset::inspect_surge_fxp implemented by plugin-eng")
    }

    pub fn patch_surge_fxp(
        _bytes: &[u8],
        _macros: &BTreeMap<String, f64>,
        _allow_bipolar: bool,
    ) -> Result<(Vec<u8>, SurgePatchInfo), ClapError> {
        unimplemented!("stemdesk-clap::preset::patch_surge_fxp implemented by plugin-eng")
    }

    pub fn validate_surge_fxp(
        _path: &Path,
        _macros: &BTreeMap<String, f64>,
        _allow_bipolar: bool,
    ) -> Result<SurgePatchInfo, ClapError> {
        unimplemented!("stemdesk-clap::preset::validate_surge_fxp implemented by plugin-eng")
    }
}

pub mod inspect {
    use super::ClapError;
    use super::preset::PresetSource;
    use serde::{Deserialize, Serialize};
    use std::path::PathBuf;

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct AudioPortInfo {
        pub id: u32,
        pub name: String,
        pub channels: u32,
        pub is_main: bool,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct NotePortInfo {
        pub id: u32,
        pub name: String,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct ParamInfo {
        pub id: u32,
        pub name: String,
        pub module: String,
        pub min: f64,
        pub max: f64,
        pub default: f64,
        pub current: f64,
        pub formatted_value: Option<String>,
        pub automatable: bool,
        pub modulatable: bool,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct PluginInspection {
        pub id: String,
        pub name: String,
        pub vendor: Option<String>,
        pub version: Option<String>,
        pub bundle_path: PathBuf,
        pub audio_inputs: Vec<AudioPortInfo>,
        pub audio_outputs: Vec<AudioPortInfo>,
        pub note_inputs: Vec<NotePortInfo>,
        pub latency_samples: Option<u32>,
        pub tail_samples: Option<u32>,
        pub params: Vec<ParamInfo>,
    }

    pub fn inspect_plugin(
        _id_or_path: &str,
        _preset: Option<&PresetSource>,
        _probe_latency: bool,
        _extra_paths: &[PathBuf],
    ) -> Result<PluginInspection, ClapError> {
        unimplemented!("stemdesk-clap::inspect::inspect_plugin implemented by plugin-eng")
    }
}

pub mod session {
    use super::ClapError;
    use super::preset::PresetSource;
    use std::path::Path;

    #[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
    pub enum ClapRuntimeMode {
        #[default]
        InProcess,
        IsolatedWorker,
    }

    #[derive(Debug, Clone, Copy)]
    pub struct ClapHostConfig {
        pub sample_rate: f64,
        pub block_size: usize,
        pub mode: ClapRuntimeMode,
    }

    #[derive(Debug, Clone)]
    pub enum ParamSelector {
        Id(u32),
        Name(String),
    }

    #[derive(Debug, Clone, Copy)]
    pub struct ResolvedParam {
        pub id: u32,
        pub min: f64,
        pub max: f64,
    }

    #[derive(Debug, Clone, Copy)]
    pub enum ClapEventKind {
        NoteOff {
            key: i16,
            channel: i16,
            velocity: f64,
        },
        ParamValue {
            param_id: u32,
            value: f64,
        },
        NoteOn {
            key: i16,
            channel: i16,
            velocity: f64,
        },
    }

    #[derive(Debug, Clone, Copy)]
    pub struct ClapBlockEvent {
        pub sample_offset: u32,
        pub kind: ClapEventKind,
    }

    #[derive(Debug, Clone, Copy)]
    pub struct TransportBlock {
        pub steady_time: i64,
        pub song_pos_beats: f64,
        pub song_pos_seconds: f64,
        pub tempo: f64,
        pub tempo_inc: f64,
        pub bar_start_beats: f64,
        pub bar_number: i32,
        pub tsig_num: u16,
        pub tsig_den: u16,
    }

    pub struct ClapSession;
    pub struct ClapMainHandle;
    pub struct ClapAudioProcessor;

    impl ClapSession {
        pub fn open(
            _bundle: &Path,
            _plugin_id: &str,
            _preset: &PresetSource,
            _static_params: &[(ParamSelector, f64)],
        ) -> Result<Self, ClapError> {
            unimplemented!("stemdesk-clap::session::ClapSession implemented by plugin-eng")
        }

        pub fn resolve_param(&self, _sel: &ParamSelector) -> Result<ResolvedParam, ClapError> {
            unimplemented!("stemdesk-clap::session::resolve_param implemented by plugin-eng")
        }

        pub fn activate(
            self,
            _cfg: ClapHostConfig,
        ) -> Result<(ClapMainHandle, ClapAudioProcessor), ClapError> {
            unimplemented!("stemdesk-clap::session::activate implemented by plugin-eng")
        }
    }

    impl ClapAudioProcessor {
        pub fn latency_samples(&self) -> u32 {
            0
        }
        pub fn start(&mut self) -> Result<(), ClapError> {
            unimplemented!()
        }
        pub fn process_block(
            &mut self,
            _main_in: Option<(&[f64], &[f64])>,
            _sidechain_in: Option<(&[f64], &[f64])>,
            _main_out: (&mut [f64], &mut [f64]),
            _events: &[ClapBlockEvent],
            _transport: &TransportBlock,
        ) -> Result<(), ClapError> {
            unimplemented!()
        }
        pub fn stop(&mut self) {}
    }

    impl ClapMainHandle {
        pub fn deactivate(self, _proc: ClapAudioProcessor) {}
    }
}
