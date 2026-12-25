use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};
use stemdesk_schema::{
    AssetValidator, AudioFileMeta, CanonicalProject, FreezeOptions, NodeId, PdcReport,
    ProjectDocument, RawMidiNote, RenderOptions, RenderReport, SchemaError,
};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum EngineError {
    #[error("Schema error: {0}")]
    Schema(#[from] SchemaError),
    #[error("DSP error: {0}")]
    Dsp(#[from] stemdesk_dsp::DspError),
    #[error("CLAP error: {0}")]
    Clap(#[from] stemdesk_clap::ClapError),
    #[error("Analysis error: {0}")]
    Analyze(#[from] stemdesk_analyze::AnalyzeError),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("Engine error: {0}")]
    Message(String),
}

/// Production `AssetValidator` backed by `stemdesk-dsp` and `stemdesk-clap`.
#[derive(Debug, Default, Clone, Copy)]
pub struct DefaultAssetValidator;

impl AssetValidator for DefaultAssetValidator {
    fn probe_audio(&self, path: &Path) -> Result<AudioFileMeta, String> {
        stemdesk_dsp::io::probe_audio(path).map_err(|e| e.to_string())
    }

    fn load_midi_notes(
        &self,
        path: &Path,
        track_index: Option<usize>,
    ) -> Result<Vec<RawMidiNote>, String> {
        stemdesk_dsp::midi::read_midi_notes(path, track_index).map_err(|e| e.to_string())
    }

    fn validate_surge_fxp(
        &self,
        path: &Path,
        macros: &BTreeMap<String, f64>,
        allow_bipolar: bool,
    ) -> Result<(), String> {
        stemdesk_clap::preset::validate_surge_fxp(path, macros, allow_bipolar)
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
}

#[derive(Debug, Clone)]
pub struct AudioDag;

#[derive(Debug, Clone, Default)]
pub struct NodeLatencies {
    pub source_latency: BTreeMap<NodeId, usize>,
    pub fx_latencies: BTreeMap<NodeId, Vec<usize>>,
}

#[derive(Debug, Clone, Default)]
pub struct PdcPlan {
    pub report: PdcReport,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FreezeResult {
    pub project: String,
    pub tracks: Vec<String>,
}

pub fn compile_and_validate(
    project_path: &Path,
) -> Result<(ProjectDocument, CanonicalProject), EngineError> {
    Ok(stemdesk_schema::load_and_compile(
        project_path,
        Some(&DefaultAssetValidator),
    )?)
}

pub fn compile_dag(
    _ir: &CanonicalProject,
    _solo: Option<&[String]>,
) -> Result<AudioDag, EngineError> {
    unimplemented!("stemdesk-engine::compile_dag implemented by plugin-eng in Step 2.1")
}

pub fn solve_pdc(_dag: &AudioDag, _latencies: &NodeLatencies) -> PdcPlan {
    unimplemented!("stemdesk-engine::solve_pdc implemented by plugin-eng in Step 2.1")
}

pub fn render_project(
    _project_path: &Path,
    _doc: &ProjectDocument,
    _ir: &CanonicalProject,
    _opts: &RenderOptions,
) -> Result<RenderReport, EngineError> {
    unimplemented!("stemdesk-engine::render_project implemented by plugin-eng in Step 2.1")
}

pub fn freeze_project(
    _project_path: &Path,
    _doc: &ProjectDocument,
    _ir: &CanonicalProject,
    _output_dir: &Path,
    _opts: &FreezeOptions,
) -> Result<FreezeResult, EngineError> {
    unimplemented!("stemdesk-engine::freeze_project implemented by plugin-eng in Step 2.1")
}
