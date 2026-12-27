use std::sync::Arc;

use crate::audio::{StereoBlockMut, StereoBlockRef};
use crate::ir::CanonicalNoteBend;
use crate::report::ProcessorTelemetry;
use crate::tempo::TempoMap;

/// Per-block execution context shared by all built-in DSP and CLAP adapters.
pub struct ProcessContext<'a> {
    pub sample_rate: u32,
    /// Exact musical timeline frame corresponding to sample 0 of the current block:
    /// `musical_start_frame = (sim_start as i64 + proc_offset as i64) - upstream_latency_samples as i64`.
    /// Negative values occur only while flushing initial upstream PDC padding before beat 0;
    /// parameter evaluators clamp negative frames to 0 (holding initial value).
    pub musical_start_frame: i64,
    pub block_len: usize,
    pub tempo_map: &'a TempoMap,
    /// Sidechain buffer pre-PDC-aligned by the engine so sample `i` matches `musical_start_frame + i`.
    pub sidechain: Option<StereoBlockRef<'a>>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum NoteEventKind {
    NoteOn {
        key: u8,
        velocity: f64,
        channel: u8,
        duration_frames: u64,
        pitch_offset_cents: f64,
        pan: f64,
        slide: bool,
        bend: Option<Arc<CanonicalNoteBend>>,
    },
    NoteOff {
        key: u8,
        channel: u8,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct BlockNoteEvent {
    pub sample_offset: u32,
    pub kind: NoteEventKind,
}

/// Streaming block-based audio effect processor.
pub trait AudioProcessor: Send {
    fn reset(&mut self, sample_rate: u32, max_block_size: usize);

    /// Constant processing latency in samples reported to the engine PDC solver.
    /// For CLAP effects, queried strictly AFTER `activate()` (#7).
    fn latency_samples(&self) -> usize {
        0
    }

    fn process(&mut self, io: &mut StereoBlockMut<'_>, ctx: &ProcessContext<'_>);

    /// Clears telemetry accumulators ONLY while keeping DSP filter/envelope state warm.
    fn reset_telemetry(&mut self);

    fn telemetry(&self) -> ProcessorTelemetry;

    /// Retrieves and clears any latched runtime/non-finite/CLAP fault.
    /// Forwarded by `WetMixWrapper` and checked by `stemdesk-engine` on every block (#9, #10, #11).
    fn take_error(&mut self) -> Option<String> {
        None
    }
}

/// Streaming block-based audio source (audio clips, wavetable stack, sampler, modular, CLAP synth).
pub trait AudioSource: Send {
    fn reset(&mut self, sample_rate: u32, max_block_size: usize);

    fn latency_samples(&self) -> usize {
        0
    }

    fn render_block(
        &mut self,
        out: &mut StereoBlockMut<'_>,
        events: &[BlockNoteEvent],
        ctx: &ProcessContext<'_>,
    );

    /// Retrieves and clears any latched runtime/non-finite/CLAP fault (#10, #11).
    fn take_error(&mut self) -> Option<String> {
        None
    }
}
