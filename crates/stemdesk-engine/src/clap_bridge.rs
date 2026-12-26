//! Bridge between `stemdesk-clap` and `stemdesk-engine` (main-thread lifecycle,
//! tempo-accurate CLAP transport, deterministic 16-sample + `Step` parameter automation,
//! uniform fixed block sizing, sidechain input routing, latency-aligned wet mix, and telemetry).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use stemdesk_clap::preset::PresetSource;
use stemdesk_clap::scanner::resolve_plugin_bundle;
use stemdesk_clap::session::{
    ClapAudioProcessor, ClapBlockEvent, ClapEventKind, ClapHostConfig, ClapMainHandle,
    ClapRuntimeMode, ClapSession, ParamSelector, TransportBlock,
};
use stemdesk_schema::{
    CanonicalNoteEvent, CanonicalPreset, Param, ProcessorTelemetry, StereoBuffer, TempoMap,
    amp_to_db,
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
    if let Some(path) = plugin_path {
        let (_, id) = resolve_plugin_bundle(&path.to_string_lossy(), extra_paths)?;
        let resolved_id = if plugin.is_empty() || stemdesk_schema::is_filesystem_plugin_path(plugin)
        {
            id
        } else {
            plugin.to_owned()
        };
        let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        return Ok((canonical, resolved_id));
    }
    Ok(resolve_plugin_bundle(plugin, extra_paths)?)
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

    let (main_handle, processor) = session.activate(ClapHostConfig {
        sample_rate: sample_rate as f64,
        block_size,
        mode: ClapRuntimeMode::InProcess,
    })?;
    let latency_samples = processor.latency_samples() as usize;
    let tail_samples = processor.tail_samples();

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

    // Pre-compute sample-accurate note start/end frames
    struct FrameNote {
        start: u64,
        end: u64,
        key: i16,
        channel: i16,
        velocity: f64,
    }
    let mut frame_notes: Vec<FrameNote> = notes
        .iter()
        .map(|n| {
            let s = tempo_map.beat_to_frame(n.beat, sample_rate);
            let e = tempo_map
                .beat_to_frame(n.beat + n.duration_beats, sample_rate)
                .max(s + 1);
            FrameNote {
                start: s,
                end: e,
                key: n.key as i16,
                channel: n.channel as i16,
                velocity: n.velocity,
            }
        })
        .collect();
    frame_notes.sort_by_key(|n| (n.start, n.key));

    proc.start()?;
    let res = (|| -> Result<(), EngineError> {
        let mut events = Vec::with_capacity(64);
        let mut pos = 0usize;
        while pos < total_frames {
            let n = (total_frames - pos).min(block_size);
            let block_start = sim_start + pos as u64;
            let block_end = block_start + n as u64;
            events.clear();

            for note in &frame_notes {
                if note.end >= block_start && note.end < block_end && note.start >= sim_start {
                    events.push(ClapBlockEvent {
                        sample_offset: (note.end - block_start) as u32,
                        kind: ClapEventKind::NoteOff {
                            key: note.key,
                            channel: note.channel,
                            velocity: 0.0,
                        },
                    });
                }
                if note.start >= block_start && note.start < block_end {
                    events.push(ClapBlockEvent {
                        sample_offset: (note.start - block_start) as u32,
                        kind: ClapEventKind::NoteOn {
                            key: note.key,
                            channel: note.channel,
                            velocity: note.velocity,
                        },
                    });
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
