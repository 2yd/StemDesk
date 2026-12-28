//! Block-based built-in source rendering, slot-by-slot FX execution with exact
//! `[win_start, win_end)` telemetry windowing, `f64` bus summing with pre-PDC send gain,
//! and gain/pan processing.

use std::collections::HashMap;
use std::sync::Arc;

use stemdesk_dsp::inst::AssetBank;
use stemdesk_schema::{
    AudioEdge, AudioEdgeKind, AudioProcessor, AudioSource, BlockNoteEvent, CanonicalFx,
    CanonicalNoteBend, CanonicalSource, NodeId, NoteEventKind, Param, ProcessContext,
    ProcessorTelemetry, StereoBuffer, TapKind, TempoMap, db_to_amp,
};

use crate::EngineError;
use crate::dag::AudioDag;
use crate::pdc::PdcPlan;

pub(crate) struct NodeOutputs {
    pub(crate) dry: Option<Arc<StereoBuffer>>,
    pub(crate) dry_key: Option<blake3::Hash>,
    pub(crate) pre_fader: Option<Arc<StereoBuffer>>,
    pub(crate) post_fader: Option<Arc<StereoBuffer>>,
    pub(crate) node_key: Option<blake3::Hash>,
    pub(crate) telemetry: Vec<ProcessorTelemetry>,
}

/// Renders any built-in `AudioSource` in `block_size` chunks with sample-accurate `BlockNoteEvent`s.
pub fn render_builtin_source(
    src: &CanonicalSource,
    assets: &AssetBank,
    sim_start: u64,
    total_frames: usize,
    sample_rate: u32,
    block_size: usize,
    tempo_map: &TempoMap,
) -> Result<StereoBuffer, EngineError> {
    let mut built: Box<dyn AudioSource> =
        stemdesk_dsp::inst::build_source(src, sample_rate, block_size, assets)?;
    built.reset(sample_rate, block_size);

    let mut out = StereoBuffer::zeros(total_frames, sample_rate);
    let notes = src.notes();

    struct FrameNote {
        start: u64,
        end: u64,
        dur: u64,
        key: u8,
        velocity: f64,
        channel: u8,
        pitch_offset_cents: f64,
        pan: f64,
        slide: bool,
        bend: Option<Arc<CanonicalNoteBend>>,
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
                dur: e - s,
                key: n.key,
                velocity: n.velocity,
                channel: n.channel,
                pitch_offset_cents: n.pitch_offset_cents,
                pan: n.pan,
                slide: n.slide,
                bend: n.bend.as_ref().map(|b| Arc::new(b.clone())),
            }
        })
        .collect();
    frame_notes.sort_by_key(|n| (n.start, n.key));

    let mut events = Vec::with_capacity(32);
    let mut pos = 0usize;
    while pos < total_frames {
        let n = (total_frames - pos).min(block_size);
        let block_start = sim_start + pos as u64;
        let block_end = block_start + n as u64;
        events.clear();

        for note in &frame_notes {
            if note.end >= block_start && note.end < block_end && note.start >= sim_start {
                events.push(BlockNoteEvent {
                    sample_offset: (note.end - block_start) as u32,
                    kind: NoteEventKind::NoteOff {
                        key: note.key,
                        channel: note.channel,
                    },
                });
            }
            if note.start >= block_start && note.start < block_end {
                events.push(BlockNoteEvent {
                    sample_offset: (note.start - block_start) as u32,
                    kind: NoteEventKind::NoteOn {
                        key: note.key,
                        velocity: note.velocity,
                        channel: note.channel,
                        duration_frames: note.dur,
                        pitch_offset_cents: note.pitch_offset_cents,
                        pan: note.pan,
                        slide: note.slide,
                        bend: note.bend.clone(),
                    },
                });
            }
        }
        events.sort_by_key(|e| {
            let prio = match e.kind {
                NoteEventKind::NoteOff { .. } => 0u8,
                NoteEventKind::NoteOn { .. } => 1u8,
            };
            (e.sample_offset, prio)
        });

        let ctx = ProcessContext {
            sample_rate,
            musical_start_frame: block_start as i64,
            block_len: n,
            tempo_map,
            sidechain: None,
        };
        let mut slice = out.slice_mut(pos, pos + n);
        built.render_block(&mut slice, &events, &ctx);
        if let Some(err) = built.take_error() {
            return Err(EngineError::Message(err));
        }
        pos += n;
    }

    Ok(out)
}

/// Runs a single built-in `AudioProcessor` slot over `buf` with exact boundary splitting
/// at `win_start` (`reset_telemetry()`) and `win_end` (snapshot `telemetry()` before flush
/// frames) and per-block `take_error()` checking (#9 #2, #4).
#[allow(clippy::too_many_arguments)]
pub(crate) fn run_builtin_fx_slot(
    proc: &mut dyn AudioProcessor,
    fx: &CanonicalFx,
    buf: &mut StereoBuffer,
    sidechain: Option<&StereoBuffer>,
    sim_start: u64,
    input_cumulative_delay: usize,
    win_start: usize,
    win_end: usize,
    sample_rate: u32,
    block_size: usize,
    tempo_map: &TempoMap,
) -> Result<ProcessorTelemetry, EngineError> {
    proc.reset(sample_rate, block_size);
    let total_frames = buf.len();
    let win_s = win_start.min(total_frames);
    let win_e = win_end.min(total_frames);
    let mut captured: Option<ProcessorTelemetry> = None;

    let mut pos = 0usize;
    while pos < total_frames {
        if pos == win_s {
            proc.reset_telemetry();
        }
        let mut next_end = (pos + block_size).min(total_frames);
        if pos < win_s && next_end > win_s {
            next_end = win_s;
        } else if pos < win_e && next_end > win_e {
            next_end = win_e;
        }

        let sc_ref = sidechain.map(|sc| sc.slice(pos, next_end));
        let ctx = ProcessContext {
            sample_rate,
            musical_start_frame: (sim_start as i64 + pos as i64) - input_cumulative_delay as i64,
            block_len: next_end - pos,
            tempo_map,
            sidechain: sc_ref,
        };
        let mut io = buf.slice_mut(pos, next_end);
        proc.process(&mut io, &ctx);
        if let Some(err) = proc.take_error() {
            return Err(EngineError::Message(format!(
                "FX '{}' failed: {err}",
                fx.id
            )));
        }

        if next_end == win_e && captured.is_none() {
            captured = Some(proc.telemetry());
        }
        pos = next_end;
    }

    let mut tele = captured.unwrap_or_else(|| proc.telemetry());
    if tele.fx_id.is_empty() {
        tele.fx_id = fx.id.clone();
    }
    if tele.fx_type.is_empty() {
        tele.fx_type = fx.fx_type.clone();
    }
    tele.bypassed = false;
    tele.latency_samples = proc.latency_samples();
    Ok(tele)
}

/// Sums incoming audio edges into a bus/master buffer in `f64`.
/// Send gains are multiplied *before* incoming bus PDC delay `comp(e)` (#9 #3c)
/// so send automation aligns accurately with `D_tap(from)`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn sum_incoming_edges(
    dag: &AudioDag,
    pdc: &PdcPlan,
    to: &NodeId,
    outputs: &HashMap<NodeId, NodeOutputs>,
    sim_start: u64,
    out_len: usize,
    sample_rate: u32,
    tempo_map: &TempoMap,
) -> StereoBuffer {
    let mut sum = StereoBuffer::zeros(out_len, sample_rate);

    for (edge_idx, edge) in dag.incoming_audio_edges(to) {
        let Some(up) = outputs.get(&edge.from) else {
            continue;
        };
        add_audio_edge(&mut sum, edge_idx, edge, up, pdc, sim_start, tempo_map);
    }

    sum
}

/// Full renders and incremental preview sums must perform exactly the same additions.
pub(crate) fn add_audio_edge(
    sum: &mut StereoBuffer,
    edge_idx: usize,
    edge: &AudioEdge,
    up: &NodeOutputs,
    pdc: &PdcPlan,
    sim_start: u64,
    tempo_map: &TempoMap,
) {
    let sample_rate = sum.sample_rate;
    let out_len = sum.len();
    let Some(src) = (match edge.from_tap {
        TapKind::Dry => up.dry.as_ref(),
        TapKind::PreFader => up.pre_fader.as_ref(),
        TapKind::PostFader => up.post_fader.as_ref(),
    }) else {
        return;
    };

    let comp = pdc.audio_edge_delays[edge_idx];
    if comp >= out_len {
        return;
    }
    let max_i = src.len().min(out_len - comp);
    let d_src = pdc.tap_delay(&edge.from, edge.from_tap);

    match (edge.kind, &edge.send_gain) {
        (AudioEdgeKind::Send, Some(gain_param)) => {
            if let Some(const_db) = gain_param.as_constant() {
                let amp = db_to_amp(const_db.clamp(-120.0, 24.0));
                for i in 0..max_i {
                    sum.left[comp + i] += src.left[i] * amp;
                    sum.right[comp + i] += src.right[i] * amp;
                }
            } else {
                for i in 0..max_i {
                    let m_frame = (sim_start as i64 + i as i64 - d_src as i64).max(0) as u64;
                    let secs = tempo_map.frame_to_seconds(m_frame, sample_rate);
                    let beat = tempo_map.seconds_to_beat(secs);
                    let db = gain_param.eval_at(beat, secs, (-120.0, 24.0));
                    let amp = db_to_amp(db);
                    sum.left[comp + i] += src.left[i] * amp;
                    sum.right[comp + i] += src.right[i] * amp;
                }
            }
        }
        _ => {
            for i in 0..max_i {
                sum.left[comp + i] += src.left[i];
                sum.right[comp + i] += src.right[i];
            }
        }
    }
}

/// Applies strip gain (dB) and equal-power pan law (`sqrt(1 - pan)` L, `sqrt(1 + pan)` R,
/// 0 dB center) evaluated at exact PDC-aligned musical timeline frames.
pub(crate) fn apply_gain_pan(
    buf: &mut StereoBuffer,
    gain: &Param,
    pan: &Param,
    sim_start: u64,
    node_delay: usize,
    sample_rate: u32,
    tempo_map: &TempoMap,
) {
    let const_gain = gain.as_constant();
    let const_pan = pan.as_constant();

    if let (Some(g_db), Some(p_val)) = (const_gain, const_pan) {
        if g_db.abs() < 1e-12 && p_val.abs() < 1e-12 {
            return;
        }
        let amp = db_to_amp(g_db.clamp(-120.0, 36.0));
        let p = p_val.clamp(-1.0, 1.0);
        let lg = amp * (1.0 - p).max(0.0).sqrt();
        let rg = amp * (1.0 + p).max(0.0).sqrt();
        for i in 0..buf.len() {
            buf.left[i] *= lg;
            buf.right[i] *= rg;
        }
        return;
    }

    for i in 0..buf.len() {
        let m_frame = (sim_start as i64 + i as i64 - node_delay as i64).max(0) as u64;
        let secs = tempo_map.frame_to_seconds(m_frame, sample_rate);
        let beat = tempo_map.seconds_to_beat(secs);
        let g_db = const_gain.unwrap_or_else(|| gain.eval_at(beat, secs, (-120.0, 36.0)));
        let p = const_pan
            .unwrap_or_else(|| pan.eval_at(beat, secs, (-1.0, 1.0)))
            .clamp(-1.0, 1.0);
        let amp = db_to_amp(g_db);
        buf.left[i] *= amp * (1.0 - p).max(0.0).sqrt();
        buf.right[i] *= amp * (1.0 + p).max(0.0).sqrt();
    }
}

pub(crate) fn delay_buffer_in_place(buf: &mut StereoBuffer, delay: usize) {
    if delay == 0 || buf.is_empty() {
        return;
    }
    let len = buf.len();
    if delay >= len {
        buf.left.fill(0.0);
        buf.right.fill(0.0);
        return;
    }
    buf.left.copy_within(0..len - delay, delay);
    buf.right.copy_within(0..len - delay, delay);
    buf.left[..delay].fill(0.0);
    buf.right[..delay].fill(0.0);
}

pub(crate) fn make_delayed_copy(
    src: &StereoBuffer,
    delay: usize,
    target_len: usize,
) -> StereoBuffer {
    let mut out = StereoBuffer::zeros(target_len, src.sample_rate);
    if delay < target_len {
        let copy_n = src.len().min(target_len - delay);
        out.left[delay..delay + copy_n].copy_from_slice(&src.left[..copy_n]);
        out.right[delay..delay + copy_n].copy_from_slice(&src.right[..copy_n]);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use stemdesk_schema::{AudioEdge, CanonicalFxKind, TimeSig, db_to_amp};

    struct TelemetryProbeFx {
        latency: usize,
        reset_called_at_frames: Vec<usize>,
        processed_frames_since_reset: usize,
        total_processed: usize,
        fail_after: Option<usize>,
        err: Option<String>,
    }

    impl AudioProcessor for TelemetryProbeFx {
        fn reset(&mut self, _sr: u32, _max_block_size: usize) {
            self.processed_frames_since_reset = 0;
            self.total_processed = 0;
        }
        fn latency_samples(&self) -> usize {
            self.latency
        }
        fn process(
            &mut self,
            io: &mut stemdesk_schema::StereoBlockMut<'_>,
            _ctx: &ProcessContext<'_>,
        ) {
            self.processed_frames_since_reset += io.len();
            self.total_processed += io.len();
            if let Some(limit) = self.fail_after
                && self.total_processed >= limit
            {
                self.err = Some("injected probe error".into());
            }
        }
        fn reset_telemetry(&mut self) {
            self.reset_called_at_frames.push(self.total_processed);
            self.processed_frames_since_reset = 0;
        }
        fn telemetry(&self) -> ProcessorTelemetry {
            ProcessorTelemetry {
                fx_id: "probe".into(),
                fx_type: "gain".into(),
                latency_samples: self.latency,
                ceiling_hits: Some(self.processed_frames_since_reset as u64),
                ..ProcessorTelemetry::default()
            }
        }
        fn take_error(&mut self) -> Option<String> {
            self.err.take()
        }
    }

    #[test]
    fn test_slot_telemetry_window_excludes_preroll_and_downstream_flush() {
        let tempo = TempoMap::constant(120.0, TimeSig::default()).unwrap();
        let fx = CanonicalFx {
            id: "probe".into(),
            fx_type: "gain".into(),
            bypass: false,
            wet: Param::scalar(1.0),
            sidechain: None,
            kind: CanonicalFxKind::Gain {
                db: Param::scalar(0.0),
            },
        };
        let mut proc = TelemetryProbeFx {
            latency: 32,
            reset_called_at_frames: Vec::new(),
            processed_frames_since_reset: 0,
            total_processed: 0,
            fail_after: None,
            err: None,
        };
        // preroll=100, cur_k=15, L_k=32 -> win_start = 147, out_len = 500 -> win_end = 647, trailing flush = 200 (total 847)
        let mut buf = StereoBuffer::zeros(847, 48_000);
        let tele = run_builtin_fx_slot(
            &mut proc, &fx, &mut buf, None, 0, 15, 147, 647, 48_000, 128, &tempo,
        )
        .unwrap();

        assert_eq!(proc.reset_called_at_frames, vec![147]);
        assert_eq!(proc.total_processed, 847);
        // Captured telemetry MUST measure strictly [147..647) = 500 frames, NOT 700!
        assert_eq!(tele.ceiling_hits, Some(500));

        // Verify take_error() aborts cleanly
        let mut bad = TelemetryProbeFx {
            latency: 0,
            reset_called_at_frames: Vec::new(),
            processed_frames_since_reset: 0,
            total_processed: 0,
            fail_after: Some(200),
            err: None,
        };
        let err = run_builtin_fx_slot(
            &mut bad, &fx, &mut buf, None, 0, 0, 0, 500, 48_000, 128, &tempo,
        )
        .unwrap_err();
        assert!(err.to_string().contains("injected probe error"));
    }

    #[test]
    fn test_send_gain_applied_before_bus_pdc_delay() {
        let tempo = TempoMap::constant(120.0, TimeSig::default()).unwrap();
        let sr = 48_000u32;
        // Step send gain: -60 dB before beat 0.5 (frame 12000), 0 dB at/after beat 0.5
        let send_gain: Param = serde_json::from_str(
            r#"{"points":[{"beat":0.0,"value":-60.0,"curve":"step"},{"beat":0.5,"value":0.0,"curve":"step"}]}"#,
        )
        .unwrap();

        let edge = AudioEdge {
            from: NodeId::Track("T".into()),
            from_tap: TapKind::PostFader,
            to: NodeId::Bus("B".into()),
            kind: AudioEdgeKind::Send,
            send_gain: Some(send_gain),
        };
        let dag = AudioDag {
            topo_order: vec![NodeId::Track("T".into()), NodeId::Bus("B".into())],
            levels: vec![
                vec![NodeId::Track("T".into())],
                vec![NodeId::Bus("B".into())],
            ],
            audio_edges: vec![edge],
            sidechain_edges: Vec::new(),
            audible_nodes: Default::default(),
            required_taps: Default::default(),
            enabled_tracks: vec!["T".into()],
            active_buses: vec!["B".into()],
            fx_counts: Default::default(),
        };
        // Track T has postfader_delay = 50; edge comp = 100 into Bus B (dry_delay = 150)
        let mut nodes = std::collections::BTreeMap::new();
        nodes.insert(
            NodeId::Track("T".into()),
            crate::pdc::NodePdcPlan {
                dry_delay: 50,
                slots: Vec::new(),
                prefader_delay: 50,
                postfader_delay: 50,
            },
        );
        nodes.insert(
            NodeId::Bus("B".into()),
            crate::pdc::NodePdcPlan {
                dry_delay: 150,
                slots: Vec::new(),
                prefader_delay: 150,
                postfader_delay: 150,
            },
        );
        let pdc = PdcPlan {
            nodes,
            audio_edge_delays: vec![100],
            total_samples: 150,
            report: Default::default(),
        };

        let mut outputs = HashMap::new();
        outputs.insert(
            NodeId::Track("T".into()),
            NodeOutputs {
                dry: None,
                dry_key: None,
                pre_fader: None,
                post_fader: Some(Arc::new(StereoBuffer::from_vecs(
                    vec![1.0; 13_000],
                    vec![1.0; 13_000],
                    sr,
                ))),
                node_key: None,
                telemetry: Vec::new(),
            },
        );

        let sum = sum_incoming_edges(
            &dag,
            &pdc,
            &NodeId::Bus("B".into()),
            &outputs,
            0,
            13_100,
            sr,
            &tempo,
        );
        // Musical frame 12000 (beat 0.5) sits at src index 12000 + d_src(50) = 12050,
        // and lands in Bus B at index 12050 + comp(100) = 12150!
        assert!((sum.left[12_149] - db_to_amp(-60.0)).abs() < 1e-6);
        assert!((sum.left[12_150] - 1.0).abs() < 1e-6);
    }

    #[test]
    fn test_equal_power_pan_law_and_gain() {
        let tempo = TempoMap::constant(120.0, TimeSig::default()).unwrap();
        let mut buf = StereoBuffer::from_vecs(vec![1.0; 4], vec![1.0; 4], 48_000);
        apply_gain_pan(
            &mut buf,
            &Param::scalar(-6.0),
            &Param::scalar(0.0),
            0,
            0,
            48_000,
            &tempo,
        );
        assert!((buf.left[0] - db_to_amp(-6.0)).abs() < 1e-12);
        assert!((buf.right[0] - db_to_amp(-6.0)).abs() < 1e-12);

        let mut panned = StereoBuffer::from_vecs(vec![1.0; 4], vec![1.0; 4], 48_000);
        apply_gain_pan(
            &mut panned,
            &Param::scalar(0.0),
            &Param::scalar(1.0),
            0,
            0,
            48_000,
            &tempo,
        );
        assert!(panned.left[0].abs() < 1e-12);
        assert!((panned.right[0] - 2.0_f64.sqrt()).abs() < 1e-12);
    }
}
