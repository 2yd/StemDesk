//! Time-range calculation (`--bars` / `--section`) and automatic pre-roll estimation.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use stemdesk_dsp::inst::AssetBank;
use stemdesk_schema::{
    BarRange, CanonicalFx, CanonicalFxKind, CanonicalProject, CanonicalSource, ModularNodeSpec,
    ModularSpec, NodeId, Param, PolyphonyMode, RenderOptions, RenderRangeReport, RoomMode,
    SaturateMode, SignalOrParam, ZoneMode,
};

use crate::EngineError;
use crate::dag::AudioDag;

#[derive(Debug, Clone, Copy)]
pub struct RenderWindow {
    pub bar_range: BarRange,
    pub render_start: u64,
    pub render_end: u64,
    pub sim_start: u64,
    pub sim_end: u64,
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
    compute_render_window_with_assets(ir, dag, opts, clap_tails_samples, None, 0)
}

pub(crate) fn compute_render_window_with_assets(
    ir: &CanonicalProject,
    dag: &AudioDag,
    opts: &RenderOptions,
    clap_tails_samples: &BTreeMap<NodeId, u32>,
    assets: Option<&AssetBank>,
    pdc_postroll_samples: u64,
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
        // Non-decaying phase accumulators (e.g. Bitcrush) need frame-0 history on default
        // range renders unless the caller explicitly opts into --fast-range or --preroll-bars.
        let needs_full_history = !opts.fast_range
            && opts.preroll_bars.is_none()
            && dag.topo_order.iter().any(|node| {
                dag.needs_fx_chain(node)
                    && ir
                        .node_fx(node)
                        .iter()
                        .any(|f| !f.bypass && fx_requires_full_history(&f.kind))
            });
        if needs_full_history {
            render_start
        } else {
            // Preserve full-history warmup for AudioClips only when stateful FX lie on or
            // downstream of that track (unless --fast-range or --preroll-bars is specified).
            let clip_history_nodes = if !opts.fast_range && opts.preroll_bars.is_none() {
                nodes_with_stateful_fx_downstream(ir, dag)
            } else {
                BTreeSet::new()
            };
            let four_bars_start = bar_range.start_bar.saturating_sub(4).max(1);
            let four_bars_frames =
                render_start.saturating_sub(ir.tempo_map.bar_to_frame(four_bars_start, sr));
            let cap = four_bars_frames.min((8.0 * sr_f).round() as u64);

            let preroll_notes = estimate_note_and_clip_preroll(
                ir,
                dag,
                render_start,
                &clip_history_nodes,
                clap_tails_samples,
                assets,
                cap,
            );
            let preroll_fx = if let Some(pb) = opts.preroll_bars {
                let from_bar = bar_range.start_bar.saturating_sub(pb).max(1);
                let from_frame = ir.tempo_map.bar_to_frame(from_bar, sr);
                render_start.saturating_sub(from_frame)
            } else {
                let est = estimate_fx_preroll_samples(ir, dag, clap_tails_samples, assets);
                est.min(cap)
            };
            preroll_notes.max(preroll_fx).min(render_start)
        }
    };

    let sim_start = render_start - preroll_frames;
    // Extend range simulation by total pipeline PDC latency (clamped to project end) so causal
    // linear-phase FIR oversamplers and lookahead processors see real post-boundary audio instead
    // of zero padding at `render_end`.
    let sim_end = if is_full_render {
        render_end
    } else {
        render_end
            .saturating_add(pdc_postroll_samples)
            .min(ir.total_frames)
    };
    let sim_len = usize::try_from(sim_end - sim_start)
        .map_err(|_| EngineError::Message("Render window too large".into()))?;
    let out_len = usize::try_from(render_end - render_start)
        .map_err(|_| EngineError::Message("Render output too large".into()))?;

    Ok(RenderWindow {
        bar_range,
        render_start,
        render_end,
        sim_start,
        sim_end,
        preroll_frames,
        sim_len,
        out_len,
        is_full_render,
    })
}

/// Returns `true` for FX whose state does not decay over time (phase accumulators initialized
/// at simulation start), requiring frame-0 simulation history on default range renders.
fn fx_requires_full_history(kind: &CanonicalFxKind) -> bool {
    match kind {
        CanonicalFxKind::Bitcrush { .. } => true,
        CanonicalFxKind::Parallel { branches, .. } => {
            branches.iter().filter(|b| !b.mute).any(|b| {
                b.fx.iter()
                    .any(|f| !f.bypass && fx_requires_full_history(&f.kind))
            })
        }
        CanonicalFxKind::MultibandSplit { low, mid, high, .. } => {
            [low, mid, high].into_iter().filter(|b| !b.mute).any(|b| {
                b.fx.iter()
                    .any(|f| !f.bypass && fx_requires_full_history(&f.kind))
            })
        }
        CanonicalFxKind::MidSide { mid, side } => {
            [mid, side].into_iter().filter(|ch| !ch.mute).any(|ch| {
                ch.fx
                    .iter()
                    .any(|f| !f.bypass && fx_requires_full_history(&f.kind))
            })
        }
        _ => false,
    }
}

/// Returns `true` for FX with internal state across samples (filters, oversamplers, DC blockers,
/// sample-and-hold, dynamics, delay/reverb, modulation, CLAP, recursive containers). Only purely
/// memoryless processors (`Gain`, `Width`, 1x non-`Tube` `Saturate`, 1x symmetric unfiltered
/// `Clipper`) return `false` so AudioClips don't rewind unnecessarily.
fn fx_is_stateful(kind: &CanonicalFxKind) -> bool {
    match kind {
        CanonicalFxKind::Gain { .. } | CanonicalFxKind::Width { .. } => false,
        CanonicalFxKind::Saturate {
            mode, oversample, ..
        } => *oversample > 1 || *mode == SaturateMode::Tube,
        CanonicalFxKind::Clipper {
            asymmetry,
            tone_hz,
            oversample,
            ..
        } => *oversample > 1 || asymmetry.abs() > 1e-4 || *tone_hz < 19_500.0,
        CanonicalFxKind::Parallel { branches, .. } => branches
            .iter()
            .filter(|b| !b.mute)
            .any(|b| b.fx.iter().any(|f| !f.bypass && fx_is_stateful(&f.kind))),
        CanonicalFxKind::MidSide { mid, side } => [mid, side]
            .into_iter()
            .filter(|ch| !ch.mute)
            .any(|ch| ch.fx.iter().any(|f| !f.bypass && fx_is_stateful(&f.kind))),
        // MultibandSplit uses IIR LR4 crossover filters, so it is always stateful.
        CanonicalFxKind::MultibandSplit { .. } => true,
        _ => true,
    }
}

/// Computes the set of DAG nodes that either run a stateful FX themselves or feed
/// (via audio or sidechain edges) a downstream node that runs a stateful FX.
fn nodes_with_stateful_fx_downstream(ir: &CanonicalProject, dag: &AudioDag) -> BTreeSet<NodeId> {
    let mut dirty: BTreeSet<NodeId> = BTreeSet::new();
    let mut queue: VecDeque<NodeId> = VecDeque::new();

    for node in &dag.topo_order {
        if dag.needs_fx_chain(node)
            && ir
                .node_fx(node)
                .iter()
                .any(|f| !f.bypass && fx_is_stateful(&f.kind))
            && dirty.insert(node.clone())
        {
            queue.push_back(node.clone());
        }
    }

    while let Some(dst) = queue.pop_front() {
        for (_, edge) in dag.incoming_audio_edges(&dst) {
            if dirty.insert(edge.from.clone()) {
                queue.push_back(edge.from.clone());
            }
        }
        for sc in dag.incoming_sidechain_edges(&dst) {
            if dirty.insert(sc.from.clone()) {
                queue.push_back(sc.from.clone());
            }
        }
    }

    dirty
}

// Envelope times are bounded by schema validation. Include late, long releases
// in range pre-roll even when the first point is short.
fn envelope_max_ms(p: &Param) -> f64 {
    match p {
        Param::Scalar(v) => *v,
        Param::LegacyPoints(points) => points.iter().map(|pt| pt[1]).fold(0., f64::max),
        Param::Curve(c) if c.lfo.is_none() => c.points.iter().map(|pt| pt.value).fold(0., f64::max),
        _ => 10_000.,
    }
}

fn modular_tail_secs(spec: &ModularSpec) -> f64 {
    let mut max_secs = 0.5_f64;
    for node in spec.nodes.values() {
        match node {
            ModularNodeSpec::Adsr { release_ms, .. } => {
                max_secs = max_secs.max(envelope_max_ms(release_ms) / 1000.0);
            }
            ModularNodeSpec::ModalBank { modes, .. } => {
                for m in modes {
                    max_secs = max_secs.max((m.decay_ms * 4.0) / 1000.0);
                }
            }
            ModularNodeSpec::Comb {
                feedback,
                max_delay_ms,
                ..
            } => {
                let fb = match feedback {
                    SignalOrParam::Param(p) => p.as_constant().unwrap_or(0.5),
                    SignalOrParam::NodeRef(_) => 0.5,
                }
                .abs();
                if fb > 1e-3 {
                    let est = (*max_delay_ms / 1000.0) * (-3.0 / fb.clamp(0.01, 0.98).log10());
                    max_secs = max_secs.max(est.min(4.0));
                }
            }
            _ => {}
        }
    }
    max_secs.min(10.0)
}

fn modular_drone_warmup_secs(spec: &ModularSpec) -> f64 {
    let mut warmup = 0.5_f64;
    for node in spec.nodes.values() {
        if let ModularNodeSpec::Adsr {
            attack_ms,
            decay_ms,
            ..
        } = node
        {
            warmup = warmup.max((envelope_max_ms(attack_ms) + envelope_max_ms(decay_ms)) / 1000.0);
        }
    }
    warmup.min(8.0)
}

fn sampler_tail_secs(spec: &stemdesk_schema::CanonicalSampler, assets: Option<&AssetBank>) -> f64 {
    let mut max_secs = 0.5_f64;
    for z in &spec.zones {
        if let Some(env) = &z.amp_env {
            max_secs = max_secs.max(env.release_ms / 1000.0);
        }
        if z.mode == ZoneMode::OneShot {
            let zone_secs = if let Some(te) = z.trim_end_sec {
                (te - z.trim_start_sec.unwrap_or(0.0)).max(0.0)
            } else if let Some(bank) = assets
                && let Ok(buf) = bank.get(&z.file)
                && buf.sample_rate > 0
            {
                let full = (buf.len() as f64) / (buf.sample_rate as f64);
                (full - z.trim_start_sec.unwrap_or(0.0)).max(0.0)
            } else {
                4.0
            };
            max_secs = max_secs.max(zone_secs.min(12.0));
        }
    }
    max_secs
}

#[allow(clippy::too_many_arguments)]
fn estimate_note_and_clip_preroll(
    ir: &CanonicalProject,
    dag: &AudioDag,
    render_start: u64,
    clip_history_nodes: &BTreeSet<NodeId>,
    clap_tails_samples: &BTreeMap<NodeId, u32>,
    assets: Option<&AssetBank>,
    drone_cap_frames: u64,
) -> u64 {
    let sr = ir.sample_rate;
    let sr_f = sr as f64;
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
            // from absolute frame numbers. Only downstream stateful FX require warmup.
            CanonicalSource::AudioClips { .. } if !clip_history_nodes.contains(node) => {}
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
                        s + (len_s * sr_f).round() as u64 > render_start
                    } else {
                        true
                    };
                    if overlaps {
                        max_lookback = max_lookback.max(render_start - s);
                    }
                }
            }
            other => {
                if let CanonicalSource::Modular { spec, .. } = other
                    && spec.polyphony == PolyphonyMode::Drone
                {
                    let warm = ((modular_drone_warmup_secs(spec) * sr_f).round() as u64)
                        .min(drone_cap_frames);
                    max_lookback = max_lookback.max(warm);
                }
                let release_pad_frames = match other {
                    CanonicalSource::Stack { spec, .. } => {
                        ((envelope_max_ms(&spec.release) / 1000.0) * sr_f).round() as u64
                    }
                    CanonicalSource::Sampler { spec, .. } => {
                        (sampler_tail_secs(spec, assets) * sr_f).round() as u64
                    }
                    CanonicalSource::Modular { spec, .. } => {
                        (modular_tail_secs(spec) * sr_f).round() as u64
                    }
                    CanonicalSource::DrumRack { spec, .. } => {
                        let secs = spec
                            .pads
                            .iter()
                            .map(|p| modular_tail_secs(&p.modular))
                            .fold(0.5_f64, f64::max);
                        (secs * sr_f).round() as u64
                    }
                    CanonicalSource::Clap { .. } => clap_tails_samples
                        .get(node)
                        .copied()
                        .map_or((2.0 * sr_f).round() as u64, u64::from),
                    CanonicalSource::AudioClips { .. } => 0,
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

fn estimate_single_fx_preroll_samples(
    ir: &CanonicalProject,
    node: &NodeId,
    fx: &CanonicalFx,
    clap_tails_samples: &BTreeMap<NodeId, u32>,
    assets: Option<&AssetBank>,
) -> u64 {
    if fx.bypass {
        return 0;
    }
    let sr = ir.sample_rate as f64;
    match &fx.kind {
        CanonicalFxKind::Room {
            mode,
            seconds,
            pre_delay_ms,
            ir_file,
            ..
        } => {
            let ir_secs = if *mode == RoomMode::Conv
                && let Some(path) = ir_file
                && let Some(bank) = assets
                && let Ok(buf) = bank.get(path)
                && buf.sample_rate > 0
            {
                (buf.len() as f64) / (buf.sample_rate as f64)
            } else {
                0.0
            };
            ((seconds.max(ir_secs) + pre_delay_ms / 1000.0) * sr).round() as u64
        }
        CanonicalFxKind::Delay {
            beats,
            ms,
            feedback,
            max_delay_ms,
            ..
        } => {
            let tap_ms = if let Some(ms_p) = ms {
                ms_p.as_constant()
                    .unwrap_or(*max_delay_ms)
                    .clamp(0.5, *max_delay_ms)
            } else {
                let b = beats.as_constant().unwrap_or(1.0);
                let bpm = ir.tempo_map.initial_bpm().max(20.0);
                ((b * 60_000.0) / bpm).clamp(0.5, *max_delay_ms)
            };
            let fb = feedback.as_constant().unwrap_or(0.5).clamp(0.0, 0.98);
            let taps = if fb <= 1e-3 {
                1.0
            } else {
                (-3.0 / fb.log10()).clamp(1.0, 12.0)
            };
            ((tap_ms * taps / 1000.0) * sr).round() as u64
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
        CanonicalFxKind::DynamicEq {
            bands,
            lookahead_ms,
            ..
        } => {
            let max_rel = bands
                .iter()
                .filter(|b| !b.bypass)
                .map(|b| b.release_ms.as_constant().unwrap_or(200.0))
                .fold(0.0_f64, f64::max);
            (((max_rel * 3.0 + lookahead_ms) / 1000.0) * sr).round() as u64
        }
        CanonicalFxKind::Limit {
            release_ms,
            lookahead_ms,
            ..
        } => (((release_ms * 3.0 + lookahead_ms) / 1000.0) * sr).round() as u64,
        CanonicalFxKind::Ott { time, bands, .. } => {
            let longest = bands
                .iter()
                .flat_map(|b| b.as_array())
                .flat_map(|band| [band.attack_ms, band.release_ms])
                .flatten()
                .fold(0., f64::max);
            let seconds = (0.5 * time).clamp(0.2, 4.).max(0.005 * longest * time);
            (seconds * sr).round() as u64
        }
        CanonicalFxKind::Transient { speed, .. } => {
            ((0.3 / speed.max(0.2)).clamp(0.1, 1.5) * sr).round() as u64
        }
        CanonicalFxKind::Chorus { delay_ms, .. } => {
            (((delay_ms + 25.0) * 3.0 / 1000.0) * sr).round() as u64
        }
        CanonicalFxKind::Phaser { .. } => (0.25 * sr).round() as u64,
        CanonicalFxKind::Diffuser { haas_ms, .. } => {
            (((haas_ms + 30.0) / 1000.0) * sr).round() as u64
        }
        CanonicalFxKind::Saturate {
            mode, oversample, ..
        } => {
            if *mode == SaturateMode::Tube {
                // 5 Hz 1-pole DcBlocker settling (~15 time constants)
                (0.5 * sr).round() as u64
            } else if *oversample > 1 {
                128
            } else {
                0
            }
        }
        CanonicalFxKind::Clipper {
            asymmetry,
            tone_hz,
            oversample,
            ..
        } => {
            if asymmetry.abs() > 1e-4 {
                // 12 Hz 1-pole DcBlocker settling (~18 time constants)
                (0.25 * sr).round() as u64
            } else if *tone_hz < 19_500.0 {
                (0.05 * sr).round() as u64
            } else if *oversample > 1 {
                128
            } else {
                0
            }
        }
        CanonicalFxKind::MultibandDrive { mode, .. } => {
            if *mode == SaturateMode::Tube {
                (0.5 * sr).round() as u64
            } else {
                (0.1 * sr).round() as u64
            }
        }
        CanonicalFxKind::DcBlock { hz } => {
            let secs = (14.0 / (std::f64::consts::TAU * hz.max(1.0))).min(1.0);
            (secs * sr).round() as u64
        }
        CanonicalFxKind::Hp { .. }
        | CanonicalFxKind::Lp { .. }
        | CanonicalFxKind::Bp { .. }
        | CanonicalFxKind::Notch { .. }
        | CanonicalFxKind::Bell { .. }
        | CanonicalFxKind::LowShelf { .. }
        | CanonicalFxKind::HighShelf { .. }
        | CanonicalFxKind::Allpass { .. }
        | CanonicalFxKind::Eq { .. }
        | CanonicalFxKind::Sweep { .. }
        | CanonicalFxKind::Image { .. } => (0.05 * sr).round() as u64,
        CanonicalFxKind::Parallel { branches, .. } => branches
            .iter()
            .filter(|b| !b.mute)
            .flat_map(|b| b.fx.iter())
            .map(|f| estimate_single_fx_preroll_samples(ir, node, f, clap_tails_samples, assets))
            .max()
            .unwrap_or(0),
        CanonicalFxKind::MultibandSplit { low, mid, high, .. } => [low, mid, high]
            .into_iter()
            .filter(|b| !b.mute)
            .flat_map(|b| b.fx.iter())
            .map(|f| estimate_single_fx_preroll_samples(ir, node, f, clap_tails_samples, assets))
            .max()
            .unwrap_or(0)
            .max((0.1 * sr).round() as u64),
        CanonicalFxKind::MidSide { mid, side } => [mid, side]
            .into_iter()
            .filter(|ch| !ch.mute)
            .flat_map(|ch| ch.fx.iter())
            .map(|f| estimate_single_fx_preroll_samples(ir, node, f, clap_tails_samples, assets))
            .max()
            .unwrap_or(0),
        CanonicalFxKind::Clap { .. } => clap_tails_samples
            .get(node)
            .copied()
            .map_or((2.0 * sr).round() as u64, u64::from),
        _ => 0,
    }
}

fn estimate_fx_preroll_samples(
    ir: &CanonicalProject,
    dag: &AudioDag,
    clap_tails_samples: &BTreeMap<NodeId, u32>,
    assets: Option<&AssetBank>,
) -> u64 {
    let mut max_samples = 0u64;

    for &tail in clap_tails_samples.values() {
        max_samples = max_samples.max(tail as u64);
    }

    for node in &dag.topo_order {
        if !dag.needs_fx_chain(node) {
            continue;
        }
        for fx in ir.node_fx(node) {
            let est = estimate_single_fx_preroll_samples(ir, node, fx, clap_tails_samples, assets);
            max_samples = max_samples.max(est);
        }
    }

    max_samples
}
