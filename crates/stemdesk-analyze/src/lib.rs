use stemdesk_schema::{
    AudioAnalysis, BarRange, MaskingClash, RefDiffReport, StereoBuffer, TempoMap,
};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum AnalyzeError {
    #[error("Analysis error: {0}")]
    Message(String),
}

pub fn true_peak_linear(_buf: &StereoBuffer) -> (f64, usize) {
    unimplemented!("stemdesk-analyze::true_peak_linear implemented by dsp-eng in Step 2.1")
}

pub fn loudness_integrated(_buf: &StereoBuffer) -> Option<f64> {
    unimplemented!("stemdesk-analyze::loudness_integrated implemented by dsp-eng in Step 2.1")
}

pub fn analyze_audio(
    _buf: &StereoBuffer,
    _tempo: Option<&TempoMap>,
    _bar_range: Option<BarRange>,
    _stems: Option<&[(&str, &StereoBuffer)]>,
    _include_per_bar: bool,
) -> Result<AudioAnalysis, AnalyzeError> {
    unimplemented!("stemdesk-analyze::analyze_audio implemented by dsp-eng in Step 2.1")
}

pub fn detect_masking(
    _stems: &[(&str, &StereoBuffer)],
    _tempo: &TempoMap,
    _bar_range: BarRange,
) -> Vec<MaskingClash> {
    unimplemented!("stemdesk-analyze::detect_masking implemented by dsp-eng in Step 2.1")
}

pub fn compare_reference(_mix: &AudioAnalysis, _reference: &AudioAnalysis) -> RefDiffReport {
    unimplemented!("stemdesk-analyze::compare_reference implemented by dsp-eng in Step 2.1")
}
