//! Bridge between `stemdesk-clap` and `stemdesk-engine` (main-thread lifecycle,
//! tempo-accurate CLAP transport, deterministic 16-sample + `Step` parameter automation,
//! uniform fixed block sizing, sidechain input routing, latency-aligned wet mix, and telemetry).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use stemdesk_clap::preset::PresetSource;
use stemdesk_clap::scanner::{ScanResult, resolve_plugin_bundle_with_scan};
use stemdesk_clap::session::{
    ClapAudioProcessor, ClapBlockEvent, ClapEventKind, ClapHostConfig, ClapMainHandle,
    ClapNoteExpression, ClapRuntimeMode, ClapSession, ParamSelector, TransportBlock,
};
use stemdesk_schema::{
    CanonicalNoteBend, CanonicalNoteEvent, CanonicalPreset, CurveKind, NoteBendTimeUnit, Param,
    ProcessorTelemetry, StereoBuffer, TempoMap, amp_to_db,
};

use crate::EngineError;

/// Deterministic sample cadence for `ParamBlock::Varying` CLAP parameter updates (#9 #4, #11).
pub const CLAP_PARAM_CADENCE_SAMPLES: usize = 16;

pub fn canonical_preset_to_clap(preset: &CanonicalPreset) -> PresetSource {
    match preset {
        CanonicalPreset::Default => PresetSource::Default,
        CanonicalPreset::SurgeFxp { path, macros } => PresetSource::SurgeFxp {
            path: path.clone(),
            macros: macros.clone(),
        },
        CanonicalPreset::ClapState { path } => PresetSource::ClapStateFile(path.clone()),
    }
}

pub fn resolve_clap_spec(
    plugin: &str,
    plugin_path: Option<&Path>,
    extra_paths: &[PathBuf],
) -> Result<(PathBuf, String), EngineError> {
    resolve_clap_spec_with_scan(plugin, plugin_path, extra_paths, &mut None)
}

pub(crate) fn resolve_clap_spec_with_scan(
    plugin: &str,
    plugin_path: Option<&Path>,
    extra_paths: &[PathBuf],
    cached_scan: &mut Option<ScanResult>,
) -> Result<(PathBuf, String), EngineError> {
    if let Some(path) = plugin_path {
        let (_, id) =
            resolve_plugin_bundle_with_scan(&path.to_string_lossy(), extra_paths, cached_scan)?;
        let resolved_id = if plugin.is_empty() || stemdesk_schema::is_filesystem_plugin_path(plugin)
        {
            id
        } else {
            plugin.to_owned()
        };
        let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        return Ok((canonical, resolved_id));
    }
    Ok(resolve_plugin_bundle_with_scan(
        plugin,
        extra_paths,
        cached_scan,
    )?)
}

#[derive(Debug, Clone)]
pub struct AutomatedClapParam {
    pub param_id: u32,
    pub min: f64,
    pub max: f64,
    pub param: Param,
    pub last_sent: Option<f64>,
}

/// Prepared, activated CLAP plugin split into main-thread owner and `'static + Send` audio processor.
pub struct ActivatedClap {
    pub main_handle: ClapMainHandle,
    pub processor: ClapAudioProcessor,
    pub automated_params: Vec<AutomatedClapParam>,
    pub latency_samples: usize,
    pub tail_samples: Option<u32>,
}

/// Opens, loads preset & static params, resolves automated params, and activates a CLAP plugin
/// strictly on the caller's (main) thread, returning post-activate `clap.latency`.
pub fn open_and_activate_clap(
    bundle: &Path,
    plugin_id: &str,
    preset: &CanonicalPreset,
    params: &BTreeMap<String, Param>,
    sample_rate: u32,
    block_size: usize,
) -> Result<ActivatedClap, EngineError> {
    let clap_preset = canonical_preset_to_clap(preset);

    // Split static scalar params (applied immediately at open + block 0) vs automated params
    let mut static_params = Vec::new();
    for (key, param) in params {
        if let Some(val) = param.as_constant() {
            static_params.push((ParamSelector::Name(key.clone()), val));
        }
    }

    let session = ClapSession::open(bundle, plugin_id, &clap_preset, &static_params)?;

    let mut automated_params = Vec::new();
    for (key, param) in params {
        if param.as_constant().is_none() {
            let resolved = session.resolve_param(&ParamSelector::Name(key.clone()))?;
            automated_params.push(AutomatedClapParam {
                param_id: resolved.id,
                min: resolved.min,
                max: resolved.max,
                param: param.clone(),
                last_sent: None,
            });
        }
    }

    let (main_handle, mut processor) = session.activate(ClapHostConfig {
        sample_rate: sample_rate as f64,
        block_size,
        mode: ClapRuntimeMode::InProcess,
    })?;
    let latency_samples = processor.latency_samples() as usize;
    let tail_samples = match processor.probe_tail_samples() {
        Ok(tail) => tail,
        Err(e) => {
            main_handle.deactivate(processor);
            return Err(e.into());
        }
    };

    Ok(ActivatedClap {
        main_handle,
        processor,
        automated_params,
        latency_samples,
        tail_samples,
    })
}

/// Builds an exact tempo-map-accurate CLAP `TransportBlock` for `musical_start_frame`.
pub fn transport_for_frame(
    steady_time: i64,
    musical_start_frame: i64,
    sample_rate: u32,
    tempo_map: &TempoMap,
) -> TransportBlock {
    let clamped_frame = musical_start_frame.max(0) as u64;
    let seconds = tempo_map.frame_to_seconds(clamped_frame, sample_rate);
    let beats = tempo_map.seconds_to_beat(seconds);
    let tempo = tempo_map.tempo_at_beat(beats);
    let tempo_inc = tempo_map.tempo_inc_per_sample(beats, sample_rate);
    let bpb = tempo_map.beats_per_bar();
    let bar_number = (beats / bpb).floor().max(0.0) as i32;
    let bar_start_beats = (bar_number as f64) * bpb;

    TransportBlock {
        steady_time,
        song_pos_beats: beats,
        song_pos_seconds: seconds,
        tempo,
        tempo_inc,
        bar_start_beats,
        bar_number,
        tsig_num: u16::from(tempo_map.time_sig.num),
        tsig_den: u16::from(tempo_map.time_sig.den),
    }
}

/// Schedules deterministic `ParamValueEvent`s for one block:
/// sample offset `0`, every 16 samples (`16, 32, ...`), plus exact sample offsets
/// of any `CurveKind::Step` transitions within the block (#9 #4, #11).
pub fn schedule_param_events(
    automated: &mut [AutomatedClapParam],
    musical_start_frame: i64,
    block_len: usize,
    sample_rate: u32,
    tempo_map: &TempoMap,
    out_events: &mut Vec<ClapBlockEvent>,
) {
    if automated.is_empty() || block_len == 0 {
        return;
    }

    let block_end_frame = musical_start_frame + block_len as i64;
    for ap in automated.iter_mut() {
        let mut offsets = Vec::with_capacity(block_len / CLAP_PARAM_CADENCE_SAMPLES + 4);
        let mut off = 0usize;
        while off < block_len {
            offsets.push(off);
            off += CLAP_PARAM_CADENCE_SAMPLES;
        }
        for step_beat in ap.param.step_transition_beats() {
            let f = tempo_map.beat_to_frame(step_beat, sample_rate) as i64;
            if f >= musical_start_frame && f < block_end_frame {
                offsets.push((f - musical_start_frame) as usize);
            }
        }
        offsets.sort_unstable();
        offsets.dedup();

        for sample_off in offsets {
            let frame = (musical_start_frame + sample_off as i64).max(0) as u64;
            let secs = tempo_map.frame_to_seconds(frame, sample_rate);
            let beat = tempo_map.seconds_to_beat(secs);
            let val = ap.param.eval_at(beat, secs, (ap.min, ap.max));
            let changed = ap.last_sent.is_none_or(|prev| (prev - val).abs() > 1e-12);
            if changed {
                ap.last_sent = Some(val);
                out_events.push(ClapBlockEvent {
                    sample_offset: sample_off as u32,
                    kind: ClapEventKind::ParamValue {
                        param_id: ap.param_id,
                        value: val,
                    },
                });
            }
        }
    }
}

/// Schedules CLAP `NoteExpression` tuning updates for an active bent note over one block.
#[allow(clippy::too_many_arguments)]
fn schedule_note_bend_events(
    note_id: u32,
    key: i16,
    channel: i16,
    note_start: u64,
    note_start_beat: f64,
    pitch_offset_cents: f64,
    bend: &CanonicalNoteBend,
    last_tuning_cents: &mut Option<f64>,
    block_start: u64,
    block_len: usize,
    sample_rate: u32,
    tempo_map: &TempoMap,
    out_events: &mut Vec<ClapBlockEvent>,
) {
    let block_end = block_start + block_len as u64;
    if block_end <= note_start {
        return;
    }
    let start_off = note_start.saturating_sub(block_start) as usize;
    let mut offsets = Vec::with_capacity(block_len / CLAP_PARAM_CADENCE_SAMPLES + 4);
    let mut off = start_off;
    while off < block_len {
        offsets.push(off);
        off += CLAP_PARAM_CADENCE_SAMPLES;
    }
    for win in bend.points.windows(2) {
        if win[0].curve == CurveKind::Step {
            let abs_frame = match bend.unit {
                NoteBendTimeUnit::Seconds => {
                    note_start + (win[1].time * sample_rate as f64).round() as u64
                }
                NoteBendTimeUnit::Beats => {
                    tempo_map.beat_to_frame(note_start_beat + win[1].time, sample_rate)
                }
            };
            if abs_frame >= block_start && abs_frame < block_end {
                offsets.push((abs_frame - block_start) as usize);
            }
        }
    }
    offsets.sort_unstable();
    offsets.dedup();

    let sr_f = sample_rate as f64;
    for sample_off in offsets {
        let abs_frame = block_start + sample_off as u64;
        if abs_frame < note_start {
            continue;
        }
        let age_sec = (abs_frame - note_start) as f64 / sr_f;
        let age_beats =
            (tempo_map.frame_to_beat(abs_frame, sample_rate) - note_start_beat).max(0.0);
        let total_cents = pitch_offset_cents + bend.eval_at(age_sec, age_beats);
        let changed = last_tuning_cents.is_none_or(|prev| (prev - total_cents).abs() > 1e-6);
        if changed {
            *last_tuning_cents = Some(total_cents);
            out_events.push(ClapBlockEvent {
                sample_offset: sample_off as u32,
                kind: ClapEventKind::NoteExpression {
                    key,
                    channel,
                    note_id: Some(note_id),
                    expression: ClapNoteExpression::Tuning,
                    value: total_cents / 100.0,
                },
            });
        }
    }
}

/// Renders a CLAP instrument over `[sim_start .. sim_start + total_frames)` using
/// strictly uniform `block_size` calls (zero-padding only the final partial tail block).
#[allow(clippy::too_many_arguments)]
pub fn render_clap_instrument(
    proc: &mut ClapAudioProcessor,
    automated: &mut [AutomatedClapParam],
    notes: &[CanonicalNoteEvent],
    sim_start: u64,
    total_frames: usize,
    sample_rate: u32,
    tempo_map: &TempoMap,
) -> Result<StereoBuffer, EngineError> {
    let block_size = proc.block_size();
    let mut out = StereoBuffer::zeros(total_frames, sample_rate);

    // Pre-compute sample-accurate note start/end frames and stable CLAP note IDs
    struct FrameNote {
        note_id: u32,
        start: u64,
        end: u64,
        bend_end: u64,
        start_beat: f64,
        key: i16,
        channel: i16,
        velocity: f64,
        pitch_offset_cents: f64,
        pan: f64,
        bend: Option<Arc<CanonicalNoteBend>>,
        last_tuning_cents: Option<f64>,
    }
    let mut frame_notes: Vec<FrameNote> = notes
        .iter()
        .map(|n| {
            let s = tempo_map.beat_to_frame(n.beat, sample_rate);
            let e = tempo_map
                .beat_to_frame(n.beat + n.duration_beats, sample_rate)
                .max(s + 1);
            let bend_end = match &n.bend {
                Some(b) => {
                    let last_t = b.points.last().map_or(0.0, |p| p.time);
                    let b_end = match b.unit {
                        NoteBendTimeUnit::Seconds => {
                            s + (last_t * sample_rate as f64).round() as u64
                        }
                        NoteBendTimeUnit::Beats => {
                            tempo_map.beat_to_frame(n.beat + last_t, sample_rate)
                        }
                    };
                    e.max(b_end.saturating_add(1))
                }
                None => e,
            };
            FrameNote {
                note_id: 0,
                start: s,
                end: e,
                bend_end,
                start_beat: n.beat,
                key: n.key as i16,
                channel: n.channel as i16,
                velocity: n.velocity,
                pitch_offset_cents: n.pitch_offset_cents,
                pan: n.pan,
                bend: n.bend.as_ref().map(|b| Arc::new(b.clone())),
                last_tuning_cents: None,
            }
        })
        .collect();
    frame_notes.sort_by_key(|n| (n.start, n.key));
    for (idx, note) in frame_notes.iter_mut().enumerate() {
        note.note_id = (idx as u32) + 1;
    }

    proc.start()?;
    let res = (|| -> Result<(), EngineError> {
        let mut events = Vec::with_capacity(64);
        let mut pos = 0usize;
        while pos < total_frames {
            let n = (total_frames - pos).min(block_size);
            let block_start = sim_start + pos as u64;
            let block_end = block_start + n as u64;
            events.clear();

            for note in &mut frame_notes {
                if note.end >= block_start && note.end < block_end && note.start >= sim_start {
                    events.push(ClapBlockEvent {
                        sample_offset: (note.end - block_start) as u32,
                        kind: ClapEventKind::NoteOffId {
                            key: note.key,
                            channel: note.channel,
                            note_id: note.note_id,
                            velocity: 0.0,
                        },
                    });
                }
                if note.start >= block_start && note.start < block_end {
                    let onset = (note.start - block_start) as u32;
                    events.push(ClapBlockEvent {
                        sample_offset: onset,
                        kind: ClapEventKind::NoteOnId {
                            key: note.key,
                            channel: note.channel,
                            note_id: note.note_id,
                            velocity: note.velocity,
                        },
                    });
                    if note.pan.abs() > 1e-12 {
                        events.push(ClapBlockEvent {
                            sample_offset: onset,
                            kind: ClapEventKind::NoteExpression {
                                key: note.key,
                                channel: note.channel,
                                note_id: Some(note.note_id),
                                expression: ClapNoteExpression::Pan,
                                value: (0.5 + 0.5 * note.pan).clamp(0.0, 1.0),
                            },
                        });
                    }
                    if note.bend.is_none() && note.pitch_offset_cents.abs() > 1e-9 {
                        events.push(ClapBlockEvent {
                            sample_offset: onset,
                            kind: ClapEventKind::NoteExpression {
                                key: note.key,
                                channel: note.channel,
                                note_id: Some(note.note_id),
                                expression: ClapNoteExpression::Tuning,
                                value: note.pitch_offset_cents / 100.0,
                            },
                        });
                    }
                }
                if let Some(bend) = note.bend.as_ref()
                    && note.start >= sim_start
                    && note.start < block_end
                    && note.bend_end > block_start
                {
                    schedule_note_bend_events(
                        note.note_id,
                        note.key,
                        note.channel,
                        note.start,
                        note.start_beat,
                        note.pitch_offset_cents,
                        bend,
                        &mut note.last_tuning_cents,
                        block_start,
                        n,
                        sample_rate,
                        tempo_map,
                        &mut events,
                    );
                }
            }

            let musical_start = block_start as i64;
            schedule_param_events(
                automated,
                musical_start,
                n,
                sample_rate,
                tempo_map,
                &mut events,
            );

            let tr = transport_for_frame(pos as i64, musical_start, sample_rate, tempo_map);
            proc.process_block(
                None,
                None,
                (&mut out.left[pos..pos + n], &mut out.right[pos..pos + n]),
                &events,
                &tr,
            )?;

            pos += n;
        }
        Ok(())
    })();
    proc.stop();
    res?;
    Ok(out)
}

/// Processes a CLAP audio effect in-place over `buf` using strictly uniform `block_size` blocks
/// (NEVER split mid-stream, preventing Surge XT Effects sub-block dropouts, #11),
/// with optional sidechain input, latency-aligned dry/wet mix, and exact `[win_start, win_end)`
/// host-side telemetry measurement (#9 #2).
#[allow(clippy::too_many_arguments)]
pub fn process_clap_fx(
    proc: &mut ClapAudioProcessor,
    automated: &mut [AutomatedClapParam],
    fx_id: &str,
    wet_param: &Param,
    buf: &mut StereoBuffer,
    sidechain: Option<&StereoBuffer>,
    sim_start: u64,
    input_cumulative_delay: usize,
    win_start: usize,
    win_end: usize,
    sample_rate: u32,
    tempo_map: &TempoMap,
) -> Result<ProcessorTelemetry, EngineError> {
    if sidechain.is_some() && !proc.has_sidechain_input() {
        return Err(EngineError::Message(format!(
            "CLAP FX '{fx_id}' has a sidechain configured, but the plugin exposes no auxiliary audio input port"
        )));
    }
    let total_frames = buf.len();
    let block_size = proc.block_size();
    let latency = proc.latency_samples() as usize;
    let use_wet = !wet_param.is_constant_approx(1.0, 1e-12);

    // Dry ring buffer of length `latency` for phase-aligned parallel wet/dry blend
    // AND delay-aligned input telemetry!
    let ring_len = latency.max(1);
    let mut dry_ring_l = vec![0.0f64; ring_len];
    let mut dry_ring_r = vec![0.0f64; ring_len];
    let mut ring_pos = 0usize;

    let mut scratch_in_l = vec![0.0f64; block_size];
    let mut scratch_in_r = vec![0.0f64; block_size];
    let mut scratch_sc_l = vec![0.0f64; block_size];
    let mut scratch_sc_r = vec![0.0f64; block_size];

    let mut in_sum_sq = 0.0f64;
    let mut out_sum_sq = 0.0f64;
    let mut in_peak = 0.0f64;
    let mut out_peak = 0.0f64;
    let mut clipped_samples = 0u64;
    let mut measured_frames = 0usize;

    let win_s = win_start.min(total_frames);
    let win_e = win_end.min(total_frames);

    proc.start()?;
    let res = (|| -> Result<(), EngineError> {
        let mut events = Vec::with_capacity(64);
        let mut pos = 0usize;
        while pos < total_frames {
            let n = (total_frames - pos).min(block_size);
            scratch_in_l[..n].copy_from_slice(&buf.left[pos..pos + n]);
            scratch_in_r[..n].copy_from_slice(&buf.right[pos..pos + n]);

            let sc_slices = if let Some(sc_buf) = sidechain {
                for i in 0..n {
                    let idx = pos + i;
                    if idx < sc_buf.len() {
                        scratch_sc_l[i] = sc_buf.left[idx];
                        scratch_sc_r[i] = sc_buf.right[idx];
                    } else {
                        scratch_sc_l[i] = 0.0;
                        scratch_sc_r[i] = 0.0;
                    }
                }
                Some((&scratch_sc_l[..n], &scratch_sc_r[..n]))
            } else {
                None
            };

            let musical_start = (sim_start as i64 + pos as i64) - input_cumulative_delay as i64;
            events.clear();
            schedule_param_events(
                automated,
                musical_start,
                n,
                sample_rate,
                tempo_map,
                &mut events,
            );
            let tr = transport_for_frame(pos as i64, musical_start, sample_rate, tempo_map);

            proc.process_block(
                Some((&scratch_in_l[..n], &scratch_in_r[..n])),
                sc_slices,
                (&mut buf.left[pos..pos + n], &mut buf.right[pos..pos + n]),
                &events,
                &tr,
            )?;

            // Latency-aligned wet/dry blend + exact [win_s, win_e) telemetry accumulation
            for i in 0..n {
                let sample_idx = pos + i;
                let (delayed_in_l, delayed_in_r) = if latency == 0 {
                    (scratch_in_l[i], scratch_in_r[i])
                } else {
                    let dl = dry_ring_l[ring_pos];
                    let dr = dry_ring_r[ring_pos];
                    dry_ring_l[ring_pos] = scratch_in_l[i];
                    dry_ring_r[ring_pos] = scratch_in_r[i];
                    ring_pos = (ring_pos + 1) % latency;
                    (dl, dr)
                };

                if use_wet {
                    let m_frame = (musical_start + i as i64 - latency as i64).max(0) as u64;
                    let secs = tempo_map.frame_to_seconds(m_frame, sample_rate);
                    let beat = tempo_map.seconds_to_beat(secs);
                    let w = wet_param.eval_at(beat, secs, (0.0, 1.0));
                    let dry_w = 1.0 - w;
                    buf.left[sample_idx] = dry_w * delayed_in_l + w * buf.left[sample_idx];
                    buf.right[sample_idx] = dry_w * delayed_in_r + w * buf.right[sample_idx];
                }

                if sample_idx >= win_s && sample_idx < win_e {
                    let ol = buf.left[sample_idx];
                    let or = buf.right[sample_idx];
                    in_sum_sq += delayed_in_l * delayed_in_l + delayed_in_r * delayed_in_r;
                    out_sum_sq += ol * ol + or * or;
                    in_peak = in_peak.max(delayed_in_l.abs()).max(delayed_in_r.abs());
                    out_peak = out_peak.max(ol.abs()).max(or.abs());
                    if ol.abs() > 1.0 || or.abs() > 1.0 {
                        clipped_samples += 1;
                    }
                    measured_frames += 1;
                }
            }

            pos += n;
        }
        Ok(())
    })();
    proc.stop();
    res?;

    let (input_rms_dbfs, output_rms_dbfs, input_true_peak_dbtp, output_true_peak_dbtp) =
        if measured_frames > 0 {
            let denom = (2 * measured_frames) as f64;
            (
                Some(amp_to_db((in_sum_sq / denom).sqrt())),
                Some(amp_to_db((out_sum_sq / denom).sqrt())),
                Some(amp_to_db(in_peak)),
                Some(amp_to_db(out_peak)),
            )
        } else {
            (None, None, None, None)
        };

    Ok(ProcessorTelemetry {
        fx_id: fx_id.to_owned(),
        fx_type: "clap".to_owned(),
        bypassed: false,
        latency_samples: latency,
        input_true_peak_dbtp,
        output_true_peak_dbtp,
        input_rms_dbfs,
        output_rms_dbfs,
        clipped_samples: Some(clipped_samples),
        ..ProcessorTelemetry::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use stemdesk_schema::{NoteBendPoint, TimeSig};

    #[test]
    fn test_schedule_note_bend_events_emits_tuning_at_cadence_and_step() {
        let tempo = TempoMap::constant(120.0, TimeSig::default()).unwrap();
        let sr = 48_000u32;
        let bend = CanonicalNoteBend {
            unit: NoteBendTimeUnit::Seconds,
            points: vec![
                NoteBendPoint {
                    time: 0.0,
                    cents: -200.0,
                    curve: CurveKind::Linear,
                    tension: None,
                },
                NoteBendPoint {
                    time: 0.001, // 48 samples
                    cents: 0.0,
                    curve: CurveKind::Step,
                    tension: None,
                },
                NoteBendPoint {
                    time: 0.0015, // 72 samples (between 64 and 80!)
                    cents: 500.0,
                    curve: CurveKind::Linear,
                    tension: None,
                },
            ],
        };
        let mut last = None;
        let mut evs = Vec::new();
        schedule_note_bend_events(
            7, 60, 0, 0, 0.0, 50.0, // +50 cents static pitch offset
            &bend, &mut last, 0, 128, sr, &tempo, &mut evs,
        );
        // Should emit at 0 (-150 cents -> -1.5 st), 16, 32, 48 (+50 cents -> +0.5 st),
        // deduplicate 64 (still +50 cents), and emit exact Step at 72 (+550 cents -> +5.5 st)!
        assert!(evs.iter().any(|e| {
            e.sample_offset == 0
                && matches!(
                    e.kind,
                    ClapEventKind::NoteExpression {
                        note_id: Some(7),
                        expression: ClapNoteExpression::Tuning,
                        value,
                        ..
                    } if (value - (-1.5)).abs() < 1e-6
                )
        }));
        assert!(evs.iter().any(|e| {
            e.sample_offset == 72
                && matches!(
                    e.kind,
                    ClapEventKind::NoteExpression {
                        note_id: Some(7),
                        expression: ClapNoteExpression::Tuning,
                        value,
                        ..
                    } if (value - 5.5).abs() < 1e-6
                )
        }));
        assert!(
            !evs.iter().any(|e| e.sample_offset == 64),
            "unchanged plateau sample 64 should be deduplicated"
        );
    }
}
