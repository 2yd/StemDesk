use thiserror::Error;

#[derive(Debug, Error)]
pub enum DspError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("DSP error: {0}")]
    Message(String),
}

pub mod io {
    use super::DspError;
    use std::path::Path;
    use stemdesk_schema::{AudioFileMeta, DitherMode, StereoBuffer};

    pub fn probe_audio(_path: &Path) -> Result<AudioFileMeta, DspError> {
        unimplemented!("stemdesk-dsp::io::probe_audio implemented by dsp-eng in Step 2.1")
    }

    pub fn read_audio(_path: &Path, _target_sr: u32) -> Result<StereoBuffer, DspError> {
        unimplemented!("stemdesk-dsp::io::read_audio implemented by dsp-eng in Step 2.1")
    }

    pub fn write_wav_pcm24(
        _path: &Path,
        _buf: &StereoBuffer,
        _dither: DitherMode,
    ) -> Result<(), DspError> {
        unimplemented!("stemdesk-dsp::io::write_wav_pcm24 implemented by dsp-eng in Step 2.1")
    }

    pub fn write_wav_f32(_path: &Path, _buf: &StereoBuffer) -> Result<(), DspError> {
        unimplemented!("stemdesk-dsp::io::write_wav_f32 implemented by dsp-eng in Step 2.1")
    }
}

pub mod midi {
    use super::DspError;
    use std::path::Path;
    use stemdesk_schema::RawMidiNote;

    pub fn read_midi_notes(
        _path: &Path,
        _track_index: Option<usize>,
    ) -> Result<Vec<RawMidiNote>, DspError> {
        unimplemented!("stemdesk-dsp::midi::read_midi_notes implemented by dsp-eng in Step 2.1")
    }
}

pub mod param {
    use stemdesk_schema::{Param, ProcessContext};

    pub enum ParamBlock<'a> {
        Constant(f64),
        Varying(&'a [f64]),
    }

    #[derive(Debug, Default)]
    pub struct ParamEvaluator {
        scratch: Vec<f64>,
    }

    impl ParamEvaluator {
        pub fn new(max_block_size: usize) -> Self {
            Self {
                scratch: vec![0.0; max_block_size],
            }
        }

        pub fn eval_block(
            &mut self,
            _param: &Param,
            _ctx: &ProcessContext<'_>,
            _bounds: (f64, f64),
        ) -> ParamBlock<'_> {
            let _ = &mut self.scratch;
            unimplemented!("stemdesk-dsp::param::ParamEvaluator implemented by dsp-eng in Step 2.1")
        }

        pub fn step_transition_offsets(
            _param: &Param,
            _ctx: &ProcessContext<'_>,
        ) -> Vec<(u32, f64)> {
            unimplemented!(
                "stemdesk-dsp::param::step_transition_offsets implemented by dsp-eng in Step 2.1"
            )
        }
    }
}

pub mod inst {
    use super::DspError;
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use stemdesk_schema::{AudioSource, CanonicalSource, StereoBuffer};

    #[derive(Debug, Default, Clone)]
    pub struct AssetBank {
        pub buffers: HashMap<PathBuf, Arc<StereoBuffer>>,
    }

    impl AssetBank {
        pub fn new() -> Self {
            Self::default()
        }

        pub fn load_or_get(
            &mut self,
            _path: &Path,
            _target_sr: u32,
        ) -> Result<Arc<StereoBuffer>, DspError> {
            unimplemented!("stemdesk-dsp::inst::AssetBank implemented by dsp-eng in Step 2.1")
        }
    }

    pub fn build_source(
        _src: &CanonicalSource,
        _sample_rate: u32,
        _max_block_size: usize,
        _assets: &AssetBank,
    ) -> Result<Box<dyn AudioSource>, DspError> {
        unimplemented!("stemdesk-dsp::inst::build_source implemented by dsp-eng in Step 2.1")
    }
}

pub mod fx {
    use super::DspError;
    use super::inst::AssetBank;
    use stemdesk_schema::{
        AudioProcessor, CanonicalFx, Param, ProcessContext, ProcessorTelemetry, StereoBlockMut,
    };

    pub struct WetMixWrapper {
        inner: Box<dyn AudioProcessor>,
        _wet: Param,
    }

    impl WetMixWrapper {
        pub fn new(inner: Box<dyn AudioProcessor>, wet: Param) -> Self {
            Self { inner, _wet: wet }
        }
    }

    impl AudioProcessor for WetMixWrapper {
        fn reset(&mut self, sr: u32, max_block_size: usize) {
            self.inner.reset(sr, max_block_size);
        }
        fn latency_samples(&self) -> usize {
            self.inner.latency_samples()
        }
        fn process(&mut self, _io: &mut StereoBlockMut<'_>, _ctx: &ProcessContext<'_>) {
            unimplemented!("stemdesk-dsp::fx::WetMixWrapper implemented by dsp-eng in Step 2.1")
        }
        fn reset_telemetry(&mut self) {
            self.inner.reset_telemetry();
        }
        fn telemetry(&self) -> ProcessorTelemetry {
            self.inner.telemetry()
        }
        fn take_error(&mut self) -> Option<String> {
            self.inner.take_error()
        }
    }

    pub fn build_processor(
        _fx: &CanonicalFx,
        _sample_rate: u32,
        _max_block_size: usize,
        _assets: &AssetBank,
    ) -> Result<Box<dyn AudioProcessor>, DspError> {
        unimplemented!("stemdesk-dsp::fx::build_processor implemented by dsp-eng in Step 2.1")
    }
}
