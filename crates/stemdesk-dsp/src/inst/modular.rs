use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use stemdesk_schema::{
    AudioSource, BlockNoteEvent, CanonicalNoteBend, ModularNodeSpec, ModularSpec, NoteEventKind,
    PolyphonyMode, ProcessContext, SignalOrParam, StereoBlockMut,
};

use crate::DspError;
use crate::inst::modular_nodes::{
    ModularNodeRuntime, SignalBuf, VoiceStateInfo, node_self_latency,
};

fn push_sop(deps: &mut Vec<String>, sop: &SignalOrParam) {
    if let SignalOrParam::NodeRef(id) = sop {
        deps.push(id.clone());
    }
}

fn node_deps(spec: &ModularNodeSpec) -> Vec<String> {
    let mut deps = Vec::new();
    match spec {
        ModularNodeSpec::Pitch { mod_in, .. } => {
            if let Some(m) = mod_in {
                deps.push(m.clone());
            }
        }
        ModularNodeSpec::Osc {
            freq,
            pulse_width,
            sync_in,
            ..
        } => {
            push_sop(&mut deps, freq);
            push_sop(&mut deps, pulse_width);
            if let Some(si) = sync_in {
                deps.push(si.clone());
            }
        }
        ModularNodeSpec::FmOsc {
            freq,
            index,
            ratio,
            warp,
            ..
        } => {
            push_sop(&mut deps, freq);
            push_sop(&mut deps, index);
            push_sop(&mut deps, ratio);
            push_sop(&mut deps, warp);
        }
        ModularNodeSpec::Adsr { .. }
        | ModularNodeSpec::EnvCurve { .. }
        | ModularNodeSpec::Lfo { .. }
        | ModularNodeSpec::Velocity { .. }
        | ModularNodeSpec::KeyTrack { .. }
        | ModularNodeSpec::Subgraph { .. } => {}
        ModularNodeSpec::Math { a, b, .. } => {
            push_sop(&mut deps, a);
            if let Some(bi) = b {
                push_sop(&mut deps, bi);
            }
        }
        ModularNodeSpec::Mix { inputs } => {
            for inp in inputs {
                deps.push(inp.signal.clone());
                push_sop(&mut deps, &inp.gain);
            }
        }
        ModularNodeSpec::StereoPair { mid, side, width } => {
            push_sop(&mut deps, mid);
            push_sop(&mut deps, side);
            push_sop(&mut deps, width);
        }
        ModularNodeSpec::Svf {
            input, hz, q, db, ..
        } => {
            deps.push(input.clone());
            push_sop(&mut deps, hz);
            push_sop(&mut deps, q);
            push_sop(&mut deps, db);
        }
        ModularNodeSpec::FormantSweep { input, bands, .. } => {
            deps.push(input.clone());
            for b in bands {
                push_sop(&mut deps, &b.hz);
                push_sop(&mut deps, &b.width_oct);
                push_sop(&mut deps, &b.db);
            }
        }
        ModularNodeSpec::Comb {
            input,
            delay_ms,
            depth,
            feedback,
            damping_hz,
            ..
        } => {
            deps.push(input.clone());
            push_sop(&mut deps, delay_ms);
            push_sop(&mut deps, depth);
            push_sop(&mut deps, feedback);
            push_sop(&mut deps, damping_hz);
        }
        ModularNodeSpec::Bandshape { input, .. } => deps.push(input.clone()),
        ModularNodeSpec::SplitDrive {
            input, drive, gain, ..
        } => {
            deps.push(input.clone());
            for d in drive {
                push_sop(&mut deps, d);
            }
            for g in gain {
                push_sop(&mut deps, g);
            }
        }
        ModularNodeSpec::Saturate {
            input,
            drive_db,
            trim_db,
            ..
        } => {
            deps.push(input.clone());
            push_sop(&mut deps, drive_db);
            push_sop(&mut deps, trim_db);
        }
        ModularNodeSpec::Width { input, amount, .. } => {
            deps.push(input.clone());
            push_sop(&mut deps, amount);
        }
        ModularNodeSpec::ModalBank { input, freq, .. } => {
            deps.push(input.clone());
            push_sop(&mut deps, freq);
        }
    }
    deps
}

struct CompiledGraphPlan {
    order: Vec<String>,
    node_index: HashMap<String, usize>,
    in_latencies: Vec<usize>,
    out_latencies: Vec<usize>,
    output_idx: usize,
    total_latency: usize,
}

impl CompiledGraphPlan {
    fn compile(spec: &ModularSpec) -> Result<Self, DspError> {
        let mut indegree: HashMap<String, usize> = HashMap::new();
        let mut adj: HashMap<String, Vec<String>> = HashMap::new();
        for id in spec.nodes.keys() {
            indegree.insert(id.clone(), 0);
            adj.insert(id.clone(), Vec::new());
        }

        for (id, node) in &spec.nodes {
            if let ModularNodeSpec::Subgraph { name, .. } = node {
                return Err(DspError::Message(format!(
                    "Unexpanded modular subgraph node `{id}` (`{name}`); compile via stemdesk-schema first"
                )));
            }
            let mut seen = std::collections::HashSet::new();
            for dep in node_deps(node) {
                if !spec.nodes.contains_key(&dep) {
                    return Err(DspError::Message(format!(
                        "Modular node `{id}` references unknown node `{dep}`"
                    )));
                }
                if seen.insert(dep.clone()) {
                    adj.get_mut(&dep).unwrap().push(id.clone());
                    *indegree.get_mut(id).unwrap() += 1;
                }
            }
        }

        let mut q: VecDeque<String> = indegree
            .iter()
            .filter_map(|(k, &d)| if d == 0 { Some(k.clone()) } else { None })
            .collect();
        let mut order = Vec::with_capacity(spec.nodes.len());
        while let Some(u) = q.pop_front() {
            order.push(u.clone());
            if let Some(nexts) = adj.get(&u) {
                for v in nexts {
                    let deg = indegree.get_mut(v).unwrap();
                    *deg -= 1;
                    if *deg == 0 {
                        q.push_back(v.clone());
                    }
                }
            }
        }

        if order.len() != spec.nodes.len() {
            return Err(DspError::Message(
                "Cycle detected in modular synth graph".into(),
            ));
        }

        let mut node_index = HashMap::with_capacity(order.len());
        for (i, id) in order.iter().enumerate() {
            node_index.insert(id.clone(), i);
        }

        let output_idx = *node_index.get(&spec.output).ok_or_else(|| {
            DspError::Message(format!("Modular output node `{}` not found", spec.output))
        })?;

        let mut in_latencies = vec![0usize; order.len()];
        let mut out_latencies = vec![0usize; order.len()];
        for (i, id) in order.iter().enumerate() {
            let node = &spec.nodes[id];
            let max_pred = node_deps(node)
                .iter()
                .map(|d| out_latencies[node_index[d]])
                .max()
                .unwrap_or(0);
            in_latencies[i] = max_pred;
            out_latencies[i] = max_pred + node_self_latency(node);
        }

        let total_latency = out_latencies[output_idx];
        Ok(Self {
            order,
            node_index,
            in_latencies,
            out_latencies,
            output_idx,
            total_latency,
        })
    }
}

struct HeldMonoNote {
    key: u8,
    channel: u8,
    velocity: f64,
    pitch_offset_cents: f64,
    pan: f64,
    slide: bool,
    bend: Option<Arc<CanonicalNoteBend>>,
    note_start_beat: f64,
    note_start_frame: i64,
}

struct StealFade {
    left: f64,
    right: f64,
    gain: f64,
    step: f64,
}

struct ModularVoice {
    active: bool,
    gate: bool,
    key: u8,
    channel: u8,
    velocity: f64,
    pan: f64,
    curr_log_freq: f64,
    target_log_freq: f64,
    target_freq: f64,
    has_last_freq: bool,
    note_age_samples: u64,
    note_start_beat: f64,
    bend: Option<Arc<CanonicalNoteBend>>,
    release_tail_samples: u64,
    silent_tail_samples: u64,
    has_adsr: bool,
    has_resonant_tail: bool,
    last_out_l: f64,
    last_out_r: f64,
    nodes: Vec<ModularNodeRuntime>,
    bufs: Vec<SignalBuf>,
}

impl ModularVoice {
    fn new(spec: &ModularSpec, plan: &CompiledGraphPlan, sr: u32, mbs: usize) -> Self {
        let mut has_adsr = false;
        let mut has_resonant_tail = false;
        let nodes: Vec<ModularNodeRuntime> = plan
            .order
            .iter()
            .enumerate()
            .map(|(i, id)| {
                let nspec = &spec.nodes[id];
                if matches!(nspec, ModularNodeSpec::Adsr { .. }) {
                    has_adsr = true;
                }
                if matches!(
                    nspec,
                    ModularNodeSpec::ModalBank { .. } | ModularNodeSpec::Comb { .. }
                ) {
                    has_resonant_tail = true;
                }
                ModularNodeRuntime::build(
                    nspec,
                    &plan.node_index,
                    plan.in_latencies[i],
                    &plan.out_latencies,
                    sr,
                    mbs,
                )
            })
            .collect();
        let bufs = (0..nodes.len()).map(|_| SignalBuf::new(mbs)).collect();
        let default_hz = 261.625_565_f64;
        Self {
            active: false,
            gate: false,
            key: 60,
            channel: 0,
            velocity: 1.0,
            pan: 0.0,
            curr_log_freq: default_hz.ln(),
            target_log_freq: default_hz.ln(),
            target_freq: default_hz,
            has_last_freq: false,
            note_age_samples: 0,
            note_start_beat: 0.0,
            bend: None,
            release_tail_samples: 0,
            silent_tail_samples: 0,
            has_adsr,
            has_resonant_tail,
            last_out_l: 0.0,
            last_out_r: 0.0,
            nodes,
            bufs,
        }
    }

    fn reset_for_note(&mut self) {
        self.active = false;
        self.gate = false;
        self.has_last_freq = false;
        self.note_age_samples = 0;
        self.release_tail_samples = 0;
        self.silent_tail_samples = 0;
        self.last_out_l = 0.0;
        self.last_out_r = 0.0;
        for node in &mut self.nodes {
            node.reset_state();
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn trigger(
        &mut self,
        key: u8,
        channel: u8,
        velocity: f64,
        pitch_offset_cents: f64,
        pan: f64,
        bend: Option<Arc<CanonicalNoteBend>>,
        note_start_beat: f64,
        note_age_samples: u64,
        glide: bool,
        retrigger_envelopes: bool,
    ) {
        let hz = 440.0 * 2.0_f64.powf((((key as f64) - 69.0) + pitch_offset_cents / 100.0) / 12.0);
        let log_hz = hz.ln();
        if !glide || !self.has_last_freq {
            self.curr_log_freq = log_hz;
        }
        self.has_last_freq = true;
        self.target_log_freq = log_hz;
        self.target_freq = hz;
        self.active = true;
        self.gate = true;
        self.key = key;
        self.channel = channel;
        self.velocity = velocity;
        self.pan = pan;
        self.note_age_samples = note_age_samples;
        self.note_start_beat = note_start_beat;
        self.bend = bend;
        self.release_tail_samples = 0;
        self.silent_tail_samples = 0;
        if retrigger_envelopes {
            for node in &mut self.nodes {
                node.trigger_note();
            }
        }
    }

    fn release(&mut self) {
        self.gate = false;
        for node in &mut self.nodes {
            node.release_note();
        }
    }
}

pub struct ModularSource {
    spec: ModularSpec,
    plan: CompiledGraphPlan,
    sr: u32,
    max_block_size: usize,
    voices: Vec<ModularVoice>,
    held_mono: Vec<HeldMonoNote>,
    steal_fades: Vec<StealFade>,
    last_poly_freq: Option<f64>,
    scratch_a: Vec<f64>,
    scratch_b: Vec<f64>,
    scratch_c: Vec<f64>,
    scratch_d: Vec<f64>,
}

impl ModularSource {
    pub fn new(spec: ModularSpec, sr: u32, max_block_size: usize) -> Result<Self, DspError> {
        let plan = CompiledGraphPlan::compile(&spec)?;
        let mut s = Self {
            spec,
            plan,
            sr,
            max_block_size,
            voices: Vec::new(),
            held_mono: Vec::new(),
            steal_fades: Vec::with_capacity(8),
            last_poly_freq: None,
            scratch_a: vec![0.0; max_block_size],
            scratch_b: vec![0.0; max_block_size],
            scratch_c: vec![0.0; max_block_size],
            scratch_d: vec![0.0; max_block_size],
        };
        s.reset(sr, max_block_size);
        Ok(s)
    }

    pub fn has_active_voices(&self) -> bool {
        self.voices.iter().any(|v| v.active) || !self.steal_fades.is_empty()
    }

    pub fn silence(&mut self) {
        self.held_mono.clear();
        self.steal_fades.clear();
        for v in &mut self.voices {
            v.active = false;
            v.gate = false;
        }
    }

    fn render_slice(
        &mut self,
        out: &mut StereoBlockMut<'_>,
        start: usize,
        len: usize,
        ctx: &ProcessContext<'_>,
    ) {
        if len == 0 {
            return;
        }
        let sub_ctx = ProcessContext {
            sample_rate: ctx.sample_rate,
            musical_start_frame: ctx.musical_start_frame + start as i64,
            block_len: len,
            tempo_map: ctx.tempo_map,
            sidechain: None,
        };
        let sr_f = ctx.sample_rate as f64;
        let glide_coeff = if self.spec.glide_ms > 0.05 {
            (-1.0 / (self.spec.glide_ms * 0.001 * sr_f)).exp()
        } else {
            0.0
        };
        let lat_u64 = self.plan.total_latency as u64;
        let flush_tail_default = lat_u64 + (ctx.sample_rate as u64 / 4);
        let silence_hold_samples = (ctx.sample_rate as u64 / 20).max(64); // 50 ms below -100 dBFS
        let resonant_tail_cap = lat_u64 + (ctx.sample_rate as u64 * 12); // 12 s safety ceiling

        // Drain any anti-click stolen-voice micro-fades
        if !self.steal_fades.is_empty() {
            let mut fi = 0usize;
            while fi < self.steal_fades.len() {
                let sf = &mut self.steal_fades[fi];
                for i in 0..len {
                    if sf.gain <= 0.0 {
                        break;
                    }
                    out.left[start + i] += sf.left * sf.gain;
                    out.right[start + i] += sf.right * sf.gain;
                    sf.gain = (sf.gain - sf.step).max(0.0);
                }
                if sf.gain <= 0.0 {
                    self.steal_fades.swap_remove(fi);
                } else {
                    fi += 1;
                }
            }
        }

        for voice in &mut self.voices {
            if !voice.active {
                continue;
            }

            let vinfo = VoiceStateInfo {
                target_freq_hz: voice.target_freq,
                glide_start_log_hz: voice.curr_log_freq,
                glide_target_log_hz: voice.target_log_freq,
                glide_coeff,
                key: voice.key,
                gate: voice.gate,
                note_age_samples: voice.note_age_samples,
                note_start_beat: voice.note_start_beat,
                bend: voice.bend.as_deref(),
                velocity: voice.velocity,
            };

            // Topological order guarantees every node input index < ni, enabling zero-copy
            // split_at_mut writes directly into voice.bufs[ni] without an intermediate memcpy.
            for ni in 0..voice.nodes.len() {
                let (prev_bufs, rest) = voice.bufs.split_at_mut(ni);
                let out_buf = &mut rest[0];
                out_buf.ensure_len(len);
                voice.nodes[ni].process(
                    prev_bufs,
                    out_buf,
                    &sub_ctx,
                    &vinfo,
                    &mut self.scratch_a,
                    &mut self.scratch_b,
                    &mut self.scratch_c,
                    &mut self.scratch_d,
                );
            }

            // Advance per-sample log-Hz glide state to the exact end of this slice
            if glide_coeff > 0.0 && (voice.curr_log_freq - voice.target_log_freq).abs() > 1e-12 {
                let factor = glide_coeff.powi(len as i32);
                voice.curr_log_freq =
                    voice.target_log_freq + factor * (voice.curr_log_freq - voice.target_log_freq);
            } else {
                voice.curr_log_freq = voice.target_log_freq;
            }

            let out_sig = &voice.bufs[self.plan.output_idx];
            let pan_l = (1.0 - voice.pan).max(0.0).sqrt();
            let pan_r = (1.0 + voice.pan).max(0.0).sqrt();
            let mut slice_peak = 0.0_f64;
            for i in 0..len {
                let l = out_sig.left[i] * pan_l;
                let r = if out_sig.is_stereo {
                    out_sig.right[i]
                } else {
                    out_sig.left[i]
                } * pan_r;
                slice_peak = slice_peak.max(l.abs().max(r.abs()));
                out.left[start + i] += l;
                out.right[start + i] += r;
            }
            voice.last_out_l = out_sig.left[len - 1] * pan_l;
            voice.last_out_r = if out_sig.is_stereo {
                out_sig.right[len - 1]
            } else {
                out_sig.left[len - 1]
            } * pan_r;

            voice.note_age_samples += len as u64;
            if !voice.gate && self.spec.polyphony != PolyphonyMode::Drone {
                let adsr_done = if voice.has_adsr {
                    voice
                        .nodes
                        .iter()
                        .filter_map(|n| n.is_adsr_finished())
                        .all(|d| d)
                } else {
                    true
                };
                if adsr_done {
                    voice.release_tail_samples += len as u64;
                    if slice_peak < 1e-5 {
                        voice.silent_tail_samples += len as u64;
                    } else {
                        voice.silent_tail_samples = 0;
                    }
                    let done = if voice.has_resonant_tail {
                        (voice.release_tail_samples >= lat_u64
                            && voice.silent_tail_samples >= silence_hold_samples)
                            || voice.release_tail_samples >= resonant_tail_cap
                    } else {
                        voice.release_tail_samples >= flush_tail_default
                    };
                    if done {
                        voice.active = false;
                    }
                }
            }
        }
    }
}

impl AudioSource for ModularSource {
    fn reset(&mut self, sample_rate: u32, max_block_size: usize) {
        self.sr = sample_rate;
        self.max_block_size = max_block_size.max(1);
        let n_voices = match self.spec.polyphony {
            PolyphonyMode::Drone | PolyphonyMode::Mono => 1,
            PolyphonyMode::Poly => (self.spec.max_voices as usize).clamp(1, 32),
        };
        self.voices = (0..n_voices)
            .map(|_| ModularVoice::new(&self.spec, &self.plan, sample_rate, self.max_block_size))
            .collect();
        self.held_mono.clear();
        self.steal_fades.clear();
        self.last_poly_freq = None;
        if self.spec.polyphony == PolyphonyMode::Drone {
            self.voices[0].trigger(36, 0, 1.0, 0.0, 0.0, None, 0.0, 0, false, true);
        }
        self.scratch_a.resize(self.max_block_size, 0.0);
        self.scratch_b.resize(self.max_block_size, 0.0);
        self.scratch_c.resize(self.max_block_size, 0.0);
        self.scratch_d.resize(self.max_block_size, 0.0);
    }

    fn latency_samples(&self) -> usize {
        self.plan.total_latency
    }

    fn render_block(
        &mut self,
        out: &mut StereoBlockMut<'_>,
        events: &[BlockNoteEvent],
        ctx: &ProcessContext<'_>,
    ) {
        out.fill_zero();
        let n = ctx.block_len;
        if n == 0 {
            return;
        }

        let steal_step = 1.0 / ((0.002 * (ctx.sample_rate as f64)).max(8.0));
        let mut cursor = 0usize;
        let mut ev_idx = 0usize;

        while cursor < n {
            // Apply all events occurring at `cursor`
            while ev_idx < events.len() && (events[ev_idx].sample_offset as usize) <= cursor {
                let event_frame_signed = ctx.musical_start_frame + cursor as i64;
                let event_frame = event_frame_signed.max(0) as u64;
                let note_start_beat = ctx.tempo_map.frame_to_beat(event_frame, ctx.sample_rate);
                match &events[ev_idx].kind {
                    NoteEventKind::NoteOn {
                        key,
                        velocity,
                        channel,
                        pitch_offset_cents,
                        pan,
                        slide,
                        bend,
                        ..
                    } => {
                        let key = *key;
                        let velocity = *velocity;
                        let channel = *channel;
                        let pitch_offset_cents = *pitch_offset_cents;
                        let pan = *pan;
                        let slide = *slide;
                        match self.spec.polyphony {
                            PolyphonyMode::Drone => {
                                self.voices[0].trigger(
                                    key,
                                    channel,
                                    velocity,
                                    pitch_offset_cents,
                                    pan,
                                    bend.clone(),
                                    note_start_beat,
                                    0,
                                    self.spec.glide_ms > 0.0,
                                    false,
                                );
                            }
                            PolyphonyMode::Mono => {
                                let overlapping = !self.held_mono.is_empty();
                                let glide = self.spec.glide_ms > 0.0
                                    && self.voices[0].has_last_freq
                                    && if self.spec.slide_only {
                                        slide
                                    } else {
                                        slide || overlapping
                                    };
                                let retrigger_envelopes = if self.spec.slide_only {
                                    !overlapping
                                } else {
                                    !(overlapping && self.spec.glide_ms > 0.0)
                                };
                                self.held_mono.push(HeldMonoNote {
                                    key,
                                    channel,
                                    velocity,
                                    pitch_offset_cents,
                                    pan,
                                    slide,
                                    bend: bend.clone(),
                                    note_start_beat,
                                    note_start_frame: event_frame_signed,
                                });
                                self.voices[0].trigger(
                                    key,
                                    channel,
                                    velocity,
                                    pitch_offset_cents,
                                    pan,
                                    bend.clone(),
                                    note_start_beat,
                                    0,
                                    glide,
                                    retrigger_envelopes,
                                );
                            }
                            PolyphonyMode::Poly => {
                                // Prefer inactive voice, else steal oldest released, else steal oldest
                                let slot = self
                                    .voices
                                    .iter()
                                    .position(|v| !v.active)
                                    .or_else(|| {
                                        self.voices
                                            .iter()
                                            .enumerate()
                                            .filter(|(_, v)| !v.gate)
                                            .max_by_key(|(_, v)| v.note_age_samples)
                                            .map(|(i, _)| i)
                                    })
                                    .unwrap_or_else(|| {
                                        self.voices
                                            .iter()
                                            .enumerate()
                                            .max_by_key(|(_, v)| v.note_age_samples)
                                            .map_or(0, |(i, _)| i)
                                    });
                                let prev_freq = self.last_poly_freq;
                                let hz = 440.0
                                    * 2.0_f64.powf(
                                        (((key as f64) - 69.0) + pitch_offset_cents / 100.0) / 12.0,
                                    );
                                self.last_poly_freq = Some(hz);

                                // Smooth 2 ms anti-click micro-fade when stealing an active voice
                                if self.voices[slot].active {
                                    let sl = self.voices[slot].last_out_l;
                                    let sr_v = self.voices[slot].last_out_r;
                                    if sl.abs() > 1e-6 || sr_v.abs() > 1e-6 {
                                        self.steal_fades.push(StealFade {
                                            left: sl,
                                            right: sr_v,
                                            gain: 1.0,
                                            step: steal_step,
                                        });
                                    }
                                }

                                // Reuse pooled voice in-place (zero heap/FFT allocation on audio path)
                                self.voices[slot].reset_for_note();
                                let glide =
                                    slide && self.spec.glide_ms > 0.0 && prev_freq.is_some();
                                if let Some(pf) = prev_freq
                                    && glide
                                {
                                    self.voices[slot].curr_log_freq = pf.ln();
                                    self.voices[slot].has_last_freq = true;
                                }
                                self.voices[slot].trigger(
                                    key,
                                    channel,
                                    velocity,
                                    pitch_offset_cents,
                                    pan,
                                    bend.clone(),
                                    note_start_beat,
                                    0,
                                    glide,
                                    true,
                                );
                            }
                        }
                    }
                    NoteEventKind::NoteOff { key, channel } => {
                        let key = *key;
                        let channel = *channel;
                        match self.spec.polyphony {
                            PolyphonyMode::Drone => {}
                            PolyphonyMode::Mono => {
                                let mut departing_slide = false;
                                self.held_mono.retain(|h| {
                                    if h.key == key && h.channel == channel {
                                        departing_slide = h.slide;
                                        false
                                    } else {
                                        true
                                    }
                                });
                                if let Some(h) = self.held_mono.last() {
                                    let glide = self.spec.glide_ms > 0.0
                                        && (!self.spec.slide_only || departing_slide || h.slide);
                                    // Preserve true elapsed note_age_samples of the resumed held note
                                    // so Seconds-unit bends and EnvCurve(NoteTime) stay synced with Beats.
                                    let restored_age =
                                        (event_frame_signed - h.note_start_frame).max(0) as u64;
                                    self.voices[0].trigger(
                                        h.key,
                                        h.channel,
                                        h.velocity,
                                        h.pitch_offset_cents,
                                        h.pan,
                                        h.bend.clone(),
                                        h.note_start_beat,
                                        restored_age,
                                        glide,
                                        false,
                                    );
                                } else {
                                    self.voices[0].release();
                                }
                            }
                            PolyphonyMode::Poly => {
                                for v in &mut self.voices {
                                    if v.active && v.gate && v.key == key && v.channel == channel {
                                        v.release();
                                        break;
                                    }
                                }
                            }
                        }
                    }
                }
                ev_idx += 1;
            }

            let next_ev = if ev_idx < events.len() {
                (events[ev_idx].sample_offset as usize).min(n)
            } else {
                n
            };
            let slice_len = next_ev.saturating_sub(cursor);
            if slice_len > 0 {
                self.render_slice(out, cursor, slice_len, ctx);
                cursor = next_ev;
            } else {
                break;
            }
        }
    }
}
