//! Audio Build Engine for StemDesk vNext:
//! General Audio/Control DAG, exact multi-tap PDC solver, two-layer BLAKE3 incremental cache,
//! `rayon` level-parallel block streaming, `--bars`/`--section` automatic pre-roll,
//! atomic staged rendering, and deterministic `freeze`.

pub mod cache;
pub mod clap_bridge;
pub mod dag;
pub mod executor;
pub mod freeze;
pub mod pdc;
pub mod range;
pub mod render;
pub mod strip;

use std::collections::BTreeMap;
use std::path::Path;

use stemdesk_schema::{
    AssetValidator, AudioFileMeta, CanonicalProject, ProjectDocument, RawMidiNote, SchemaError,
};
use thiserror::Error;

pub use dag::{AudioDag, compile_dag};
pub use freeze::{FreezeResult, freeze_project};
pub use pdc::{
    NodeLatencies, NodePdcPlan, PdcPlan, SlotPdcPlan, fx_spec_latency_samples,
    modular_latency_samples, solve_pdc, solve_pdc_with_sr, source_spec_latency_samples,
};
pub use render::render_project;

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

pub fn compile_and_validate(
    project_path: &Path,
) -> Result<(ProjectDocument, CanonicalProject), EngineError> {
    Ok(stemdesk_schema::load_and_compile(
        project_path,
        Some(&DefaultAssetValidator),
    )?)
}
