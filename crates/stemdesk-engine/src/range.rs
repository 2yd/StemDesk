//! Time-range calculation (`--bars` / `--section`) and automatic pre-roll estimation.

use std::collections::BTreeMap;

use stemdesk_schema::{
    BarRange, CanonicalFxKind, CanonicalProject, CanonicalSource, NodeId, RenderOptions,
    RenderRangeReport,
};

use crate::EngineError;
use crate::dag::AudioDag;

#[derive(Debug, Clone, Copy)]
pub struct RenderWindow {
    pub bar_range: BarRange,
    pub render_start: u64,
    pub render_end: u64,
    pub sim_start: u64,
    pub preroll_frames: u64,
    pub sim_len: usize,
    pub out_len: usize,
    pub is_full_render: bool,
}

impl RenderWindow {
    pub fn to_report(&self) -> RenderRangeReport {
        RenderRangeReport {
            start_bar: self.bar_range.start_bar,
            end_bar: self.bar_range.end_bar,
            preroll_frames: self.preroll_frames,
            sim_frames: self.sim_len as u64,
        }
    }
}

/// Computes the exact musical window and automatic pre-roll simulation start.
///
/// Rules (`#9`, Sec 7.4):
/// - `--bars` / `--section` cannot be combined with `--loop`.
/// - `preroll_notes` ALWAYS honors the earliest overlapping note onset
///   crossing `render_start`, even when `--preroll-bars` is explicitly passed.
/// - `preroll_fx` estimates upstream FX/CLAP warmup (capped at `min(4 bars, 8.0s)`), or
///   uses exact `preroll_bars` when specified.
pub fn compute_render_window(
    ir: &CanonicalProject,
    dag: &AudioDag,
    opts: &RenderOptions,
    clap_tails_samples: &BTreeMap<NodeId, u32>,
) -> Result<RenderWindow, EngineError> {
    let sr = ir.sample_rate;
    let sr_f = sr as f64;

    if opts.bar_range.is_some() && opts.loop_render {
        return Err(EngineError::Message(
            "--bars/--section range rendering cannot be combined with --loop".into(),
        ));
    }

    let (bar_range, render_start, render_end, is_full_render) = match opts.bar_range {
        None => (
            BarRange {
                start_bar: 1,
                end_bar: ir.total_bars + 1,
            },
            0u64,
            ir.total_frames,
            true,
        ),
        Some(range) => {
            if range.start_bar < 1
                || range.end_bar <= range.start_bar
                || range.end_bar > ir.total_bars + 1
            {
                return Err(EngineError::Message(format!(
                    "Bar range {}..{} out of bounds for {}-bar project",
                    range.start_bar, range.end_bar, ir.total_bars
                )));
            }
            let s = ir.tempo_map.bar_to_frame(range.start_bar, sr);
            let e = ir.tempo_map.bar_to_frame(range.end_bar, sr);
            if e <= s {
                return Err(EngineError::Message("Empty render bar range".into()));
            }
            (range, s, e, false)
        }
    };

    let preroll_frames = if render_start == 0 {
        0
    } else {
        // Preserve the historical warmup for stateful chains unless the caller
        // explicitly requests a faster approximation. Dry clips are seekable.
        let keep_history = !opts.fast_range
            && opts.preroll_bars.is_none()
            && dag
                .topo_order
                .iter()
                .any(|n| ir.node_fx(n).iter().any(|f| !f.bypass));
        let preroll_notes = estimate_note_and_clip_preroll(ir, dag, render_start, keep_history);
        let preroll_fx = if let Some(pb) = opts.preroll_bars {
            let from_bar = bar_range.start_bar.saturating_sub(pb).max(1);
            let from_frame = ir.tempo_map.bar_to_frame(from_bar, sr);
            render_start.saturating_sub(from_frame)
        } else {
            let est = estimate_fx_preroll_samples(ir, dag, clap_tails_samples);
            let four_bars_start = bar_range.start_bar.saturating_sub(4).max(1);
            let four_bars_frames =
                render_start.saturating_sub(ir.tempo_map.bar_to_frame(four_bars_start, sr));
            let cap = four_bars_frames.min((8.0 * sr_f).round() as u64);
            est.min(cap)
        };
        preroll_notes.max(preroll_fx).min(render_start)
    };

    let sim_start = render_start - preroll_frames;
    let sim_len = usize::try_from(render_end - sim_start)
        .map_err(|_| EngineError::Message("Render window too large".into()))?;
    let out_len = usize::try_from(render_end - render_start)
        .map_err(|_| EngineError::Message("Render output too large".into()))?;

    Ok(RenderWindow {
        bar_range,
        render_start,
        render_end,
        sim_start,
        preroll_frames,
        sim_len,
        out_len,
        is_full_render,
    })
}

fn estimate_note_and_clip_preroll(
    ir: &CanonicalProject,
    dag: &AudioDag,
    render_start: u64,
    keep_history: bool,
) -> u64 {
    let sr = ir.sample_rate;
    let mut max_lookback = 0u64;

    for node in &dag.topo_order {
        let NodeId::Track(track_id) = node else {
            continue;
        };
        let Some(track) = ir.tracks.get(track_id) else {
            continue;
        };
        match &track.source {
            // AudioClipSource computes offsets, pitch, fades and reverse playback
            // from absolute frame numbers. Only downstream FX require warmup.
            CanonicalSource::AudioClips { .. } if !keep_history => {}
            CanonicalSource::AudioClips { clips } => {
                for clip in clips {
                    let s = ir.tempo_map.beat_to_frame(clip.start_beat, sr);
                    if s >= render_start {
                        continue;
                    }
                    // Conservatively check explicit clip length or assume clip may overlap render_start
                    let overlaps = if let Some(len_b) = clip.length_beats {
                        let e = ir.tempo_map.beat_to_frame(clip.start_beat + len_b, sr);
                        e > render_start
                    } else if let Some(len_s) = clip.length_sec {
                        s + (len_s * sr as f64).round() as u64 > render_start
                    } else {
                        true
                    };
                    if overlaps {
                        max_lookback = max_lookback.max(render_start - s);
                    }
                }
            }
            other => {
                let release_pad_frames = match other {
                    CanonicalSource::Stack { spec, .. } => {
                        ((spec.release / 1000.0) * sr as f64).round() as u64
                    }
                    _ => (0.5 * sr as f64).round() as u64,
                };
                for note in other.notes() {
                    let s = ir.tempo_map.beat_to_frame(note.beat, sr);
                    let e = ir
                        .tempo_map
                        .beat_to_frame(note.beat + note.duration_beats, sr)
                        .saturating_add(release_pad_frames);
                    if s < render_start && e > render_start {
                        max_lookback = max_lookback.max(render_start - s);
                    }
                }
            }
        }
    }

    max_lookback
}

fn estimate_fx_preroll_samples(
    ir: &CanonicalProject,
    dag: &AudioDag,
    clap_tails_samples: &BTreeMap<NodeId, u32>,
) -> u64 {
    let sr = ir.sample_rate as f64;
    let mut max_samples = 0u64;

    for &tail in clap_tails_samples.values() {
        max_samples = max_samples.max(tail as u64);
    }

    for node in &dag.topo_order {
        if !dag.needs_fx_chain(node) {
            continue;
        }
        for fx in ir.node_fx(node) {
            if fx.bypass {
                continue;
            }
            let est = match &fx.kind {
                CanonicalFxKind::Room {
                    seconds,
                    pre_delay_ms,
                    ..
                } => ((seconds + pre_delay_ms / 1000.0) * sr).round() as u64,
                CanonicalFxKind::Delay { max_delay_ms, .. } => {
                    ((max_delay_ms * 3.0 / 1000.0) * sr).round() as u64
                }
                CanonicalFxKind::Compress {
                    release,
                    lookahead_ms,
                    ..
                }
                | CanonicalFxKind::Duck {
                    release,
                    lookahead_ms,
                    ..
                } => {
                    let rel_ms = release.as_constant().unwrap_or(200.0);
                    (((rel_ms * 3.0 + lookahead_ms) / 1000.0) * sr).round() as u64
                }
                CanonicalFxKind::Limit {
                    release_ms,
                    lookahead_ms,
                    ..
                } => (((release_ms * 3.0 + lookahead_ms) / 1000.0) * sr).round() as u64,
                CanonicalFxKind::Clap { .. } => (2.0 * sr).round() as u64,
                _ => 0,
            };
            max_samples = max_samples.max(est);
        }
    }

    max_samples
}
