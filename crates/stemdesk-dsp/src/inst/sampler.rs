use std::sync::Arc;

use stemdesk_schema::{
    AudioSource, BlockNoteEvent, CanonicalNoteBend, CanonicalSampler, CanonicalSamplerZone,
    NoteBendTimeUnit, NoteEventKind, ProcessContext, StereoBlockMut, StereoBuffer, ZoneAdsrSpec,
    ZoneFilterSpec, ZoneMode, ZonePitchEnvSpec, db_to_amp,
};

use crate::dsp_core::TptSvf;

const MAX_SAMPLER_VOICES: usize = 128;

struct PreparedZone {
    spec: CanonicalSamplerZone,
    buf: Arc<StereoBuffer>,
    gain_lin: f64,
    decay_coeff: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EnvStage {
    Attack,
    Decay,
    Sustain,
    Release,
    Done,
}

struct SamplerVoice {
    note_id: u64,
    zone_idx: usize,
    key: u8,
    channel: u8,
    velocity: f64,
    pan: f64,
    pos: f64,
    start_f: usize,
    end_f: usize,
    base_ratio: f64,
    age_samples: u64,
    note_start_beat: f64,
    bend: Option<Arc<CanonicalNoteBend>>,
    // Amp envelope
    env_stage: EnvStage,
    env_val: f64,
    // Choke fade (4 ms smooth anti-click ramp)
    choking: bool,
    choke_gain: f64,
    choke_step: f64,
    // Optional per-voice SVF
    filt_l: Option<TptSvf>,
    filt_r: Option<TptSvf>,
}

pub struct SamplerSource {
    zones: Vec<PreparedZone>,
    voices: Vec<SamplerVoice>,
    matched_zones: Vec<usize>,
    next_note_id: u64,
    sr: f64,
}

impl SamplerSource {
    pub fn new(spec: &CanonicalSampler, buffers: Vec<Arc<StereoBuffer>>, sr: u32) -> Self {
        let sr_f = sr as f64;
        let zones = spec
            .zones
            .iter()
            .zip(buffers)
            .map(|(z, buf)| {
                let decay_coeff = z.amp_env.as_ref().map_or(0.0, |env| {
                    (-1.0 / ((env.decay_ms * 0.001 * sr_f).max(1.0))).exp()
                });
                PreparedZone {
                    gain_lin: db_to_amp(z.gain_db),
                    decay_coeff,
                    spec: z.clone(),
                    buf,
                }
            })
            .collect();
        Self {
            zones,
            voices: Vec::new(),
            matched_zones: Vec::with_capacity(8),
            next_note_id: 0,
            sr: sr_f,
        }
    }
}

#[inline]
fn cubic_sample(data: &[f64], pos: f64, lo: usize, hi: usize, looping: bool) -> f64 {
    let span = hi.saturating_sub(lo);
    if span == 0 {
        return 0.0;
    }
    let i0 = pos.floor() as isize;
    let frac = pos - (i0 as f64);
    let get = |idx: isize| -> f64 {
        if looping {
            let rel = (idx - lo as isize).rem_euclid(span as isize) as usize;
            data[lo + rel]
        } else if idx < (lo as isize) || idx >= (hi as isize) {
            0.0
        } else {
            data[idx as usize]
        }
    };
    let ym1 = get(i0 - 1);
    let y0 = get(i0);
    let y1 = get(i0 + 1);
    let y2 = get(i0 + 2);
    let c0 = y0;
    let c1 = 0.5 * (y1 - ym1);
    let c2 = ym1 - 2.5 * y0 + 2.0 * y1 - 0.5 * y2;
    let c3 = 0.5 * (y2 - ym1) + 1.5 * (y0 - y1);
    ((c3 * frac + c2) * frac + c1) * frac + c0
}

impl AudioSource for SamplerSource {
    fn reset(&mut self, sample_rate: u32, _max_block_size: usize) {
        self.sr = sample_rate as f64;
        for z in &mut self.zones {
            z.decay_coeff = z.spec.amp_env.as_ref().map_or(0.0, |env| {
                (-1.0 / ((env.decay_ms * 0.001 * self.sr).max(1.0))).exp()
            });
        }
        self.voices.clear();
        self.next_note_id = 0;
    }

    fn render_block(
        &mut self,
        out: &mut StereoBlockMut<'_>,
        events: &[BlockNoteEvent],
        ctx: &ProcessContext<'_>,
    ) {
        out.fill_zero();
        let n = ctx.block_len;
        if n == 0 || self.zones.is_empty() {
            return;
        }
        let choke_step = 1.0 / ((0.004 * self.sr).max(8.0));

        let mut ev_idx = 0usize;
        for i in 0..n {
            let global_frame = ctx.musical_start_frame + i as i64;
            while ev_idx < events.len() && (events[ev_idx].sample_offset as usize) == i {
                match &events[ev_idx].kind {
                    NoteEventKind::NoteOn {
                        key,
                        velocity,
                        channel,
                        pitch_offset_cents,
                        pan,
                        bend,
                        ..
                    } => {
                        let key = *key;
                        let velocity = *velocity;
                        let channel = *channel;
                        let pitch_offset_cents = *pitch_offset_cents;
                        let pan = *pan;
                        let note_start_beat = ctx
                            .tempo_map
                            .frame_to_beat(global_frame.max(0) as u64, ctx.sample_rate);
                        self.matched_zones.clear();
                        for zi in 0..self.zones.len() {
                            let z = &self.zones[zi].spec;
                            if key >= z.key_lo
                                && key <= z.key_hi
                                && velocity >= z.vel_lo
                                && velocity <= z.vel_hi
                            {
                                self.matched_zones.push(zi);
                            }
                        }

                        // Pass 1: choke existing voices in any triggered zone's choke group
                        // before spawning new layers from the same NoteOn.
                        for &zi in &self.matched_zones {
                            if let Some(ref grp) = self.zones[zi].spec.choke_group {
                                for v in &mut self.voices {
                                    if self.zones[v.zone_idx].spec.choke_group.as_deref()
                                        == Some(grp.as_str())
                                    {
                                        v.choking = true;
                                        v.choke_step = choke_step;
                                    }
                                }
                            }
                        }

                        // Pass 2: spawn voices for all matched zones sharing one note_id
                        let note_id = self.next_note_id;
                        self.next_note_id += 1;
                        for idx_in_match in 0..self.matched_zones.len() {
                            let zi = self.matched_zones[idx_in_match];
                            let z = &self.zones[zi].spec;
                            let buf_len = self.zones[zi].buf.len();
                            if buf_len == 0 {
                                continue;
                            }
                            let start_f = z
                                .trim_start_sec
                                .map_or(0, |s| (s * self.sr).round().max(0.0) as usize)
                                .min(buf_len.saturating_sub(1));
                            let end_f = z
                                .trim_end_sec
                                .map_or(buf_len, |s| (s * self.sr).round().max(0.0) as usize)
                                .clamp(start_f + 1, buf_len);

                            let semi = ((key as f64) - (z.root_key as f64))
                                + (z.tune_cents + pitch_offset_cents) / 100.0;
                            let base_ratio = 2.0_f64.powf(semi / 12.0);
                            let init_pos = if z.reverse {
                                (end_f - 1) as f64
                            } else {
                                start_f as f64
                            };

                            let (fl, fr) = if let Some(ZoneFilterSpec { mode, hz, q }) = z.filter {
                                let mut a = TptSvf::new();
                                let mut b = TptSvf::new();
                                a.set_params(mode, hz, q, 0.0, self.sr);
                                b.set_params(mode, hz, q, 0.0, self.sr);
                                (Some(a), Some(b))
                            } else {
                                (None, None)
                            };

                            let (env_stage, env_val) = if z.amp_env.is_some() {
                                (EnvStage::Attack, 0.0)
                            } else {
                                (EnvStage::Sustain, 1.0)
                            };

                            if self.voices.len() >= MAX_SAMPLER_VOICES {
                                let steal_idx = self
                                    .voices
                                    .iter()
                                    .enumerate()
                                    .filter(|(_, v)| v.choking)
                                    .max_by_key(|(_, v)| v.age_samples)
                                    .or_else(|| {
                                        self.voices
                                            .iter()
                                            .enumerate()
                                            .filter(|(_, v)| v.env_stage == EnvStage::Release)
                                            .max_by_key(|(_, v)| v.age_samples)
                                    })
                                    .or_else(|| {
                                        self.voices
                                            .iter()
                                            .enumerate()
                                            .max_by_key(|(_, v)| v.age_samples)
                                    })
                                    .map_or(0, |(i, _)| i);
                                self.voices.swap_remove(steal_idx);
                            }

                            self.voices.push(SamplerVoice {
                                note_id,
                                zone_idx: zi,
                                key,
                                channel,
                                velocity,
                                pan: (z.pan + pan).clamp(-1.0, 1.0),
                                pos: init_pos,
                                start_f,
                                end_f,
                                base_ratio,
                                age_samples: 0,
                                note_start_beat,
                                bend: bend.clone(),
                                env_stage,
                                env_val,
                                choking: false,
                                choke_gain: 1.0,
                                choke_step,
                                filt_l: fl,
                                filt_r: fr,
                            });
                        }
                    }
                    NoteEventKind::NoteOff { key, channel } => {
                        let key = *key;
                        let channel = *channel;
                        // FIFO release: find oldest unreleased note_id for (key, channel) and
                        // release all layered zones belonging to that NoteOn.
                        let target_id = self
                            .voices
                            .iter()
                            .filter(|v| {
                                v.key == key
                                    && v.channel == channel
                                    && self.zones[v.zone_idx].spec.mode == ZoneMode::Gated
                                    && v.env_stage != EnvStage::Release
                                    && v.env_stage != EnvStage::Done
                            })
                            .map(|v| v.note_id)
                            .min();
                        if let Some(tid) = target_id {
                            for v in &mut self.voices {
                                if v.note_id == tid
                                    && self.zones[v.zone_idx].spec.mode == ZoneMode::Gated
                                    && v.env_stage != EnvStage::Release
                                {
                                    v.env_stage = EnvStage::Release;
                                }
                            }
                        }
                    }
                }
                ev_idx += 1;
            }

            let mut sum_l = 0.0;
            let mut sum_r = 0.0;
            let mut vi = 0usize;

            while vi < self.voices.len() {
                let zi = self.voices[vi].zone_idx;
                let z = &self.zones[zi];

                // Advance amp envelope
                if let Some(ZoneAdsrSpec {
                    attack_ms,
                    decay_ms: _,
                    sustain,
                    release_ms,
                }) = z.spec.amp_env
                {
                    let v = &mut self.voices[vi];
                    match v.env_stage {
                        EnvStage::Attack => {
                            let step = 1.0 / ((attack_ms * 0.001 * self.sr).max(1.0));
                            v.env_val += step;
                            if v.env_val >= 1.0 {
                                v.env_val = 1.0;
                                v.env_stage = EnvStage::Decay;
                            }
                        }
                        EnvStage::Decay => {
                            let coeff = z.decay_coeff;
                            v.env_val = sustain + coeff * (v.env_val - sustain);
                            if (v.env_val - sustain).abs() < 1e-4 {
                                v.env_val = sustain;
                                v.env_stage = EnvStage::Sustain;
                            }
                        }
                        EnvStage::Sustain => {}
                        EnvStage::Release => {
                            let step = 1.0 / ((release_ms * 0.001 * self.sr).max(1.0));
                            v.env_val -= step;
                            if v.env_val <= 0.0 {
                                v.env_val = 0.0;
                                v.env_stage = EnvStage::Done;
                            }
                        }
                        EnvStage::Done => {}
                    }
                } else if self.voices[vi].env_stage == EnvStage::Release {
                    // Default 10 ms anti-click gated release when no amp_env specified
                    let step = 1.0 / ((0.010 * self.sr).max(1.0));
                    self.voices[vi].env_val -= step;
                    if self.voices[vi].env_val <= 0.0 {
                        self.voices[vi].env_stage = EnvStage::Done;
                    }
                }

                if self.voices[vi].choking {
                    self.voices[vi].choke_gain -= self.voices[vi].choke_step;
                    if self.voices[vi].choke_gain <= 0.0 {
                        self.voices.swap_remove(vi);
                        continue;
                    }
                }

                if self.voices[vi].env_stage == EnvStage::Done {
                    self.voices.swap_remove(vi);
                    continue;
                }

                let v = &mut self.voices[vi];
                let looping = z.spec.loop_sample;
                let reverse = z.spec.reverse;
                let span = (v.end_f - v.start_f) as f64;

                if !looping {
                    if !reverse && v.pos >= (v.end_f as f64) {
                        self.voices.swap_remove(vi);
                        continue;
                    }
                    if reverse && v.pos < (v.start_f as f64) {
                        self.voices.swap_remove(vi);
                        continue;
                    }
                } else if span > 0.0 {
                    while v.pos >= (v.end_f as f64) {
                        v.pos -= span;
                    }
                    while v.pos < (v.start_f as f64) {
                        v.pos += span;
                    }
                }

                let mut sl = cubic_sample(&z.buf.left, v.pos, v.start_f, v.end_f, looping);
                let mut sr_s = cubic_sample(&z.buf.right, v.pos, v.start_f, v.end_f, looping);

                if let (Some(fl), Some(fr)) = (v.filt_l.as_mut(), v.filt_r.as_mut()) {
                    sl = fl.process(sl);
                    sr_s = fr.process(sr_s);
                }

                let g = z.gain_lin * v.velocity * v.env_val * v.choke_gain;
                let pan_l = (1.0 - v.pan).max(0.0).sqrt();
                let pan_r = (1.0 + v.pan).max(0.0).sqrt();
                sum_l += sl * g * pan_l;
                sum_r += sr_s * g * pan_r;

                // Advance playback position with optional exponential pitch envelope & per-note bend
                let t = (v.age_samples as f64) / self.sr;
                let pitch_mod = if let Some(ZonePitchEnvSpec {
                    semitones,
                    decay_ms,
                }) = z.spec.pitch_env
                {
                    let d = (decay_ms * 0.001).max(1e-4);
                    2.0_f64.powf((semitones * (-t / d).exp()) / 12.0)
                } else {
                    1.0
                };
                let bend_mod = if let Some(ref nb) = v.bend {
                    let age_beats = if nb.unit == NoteBendTimeUnit::Beats {
                        (ctx.tempo_map
                            .frame_to_beat(global_frame.max(0) as u64, ctx.sample_rate)
                            - v.note_start_beat)
                            .max(0.0)
                    } else {
                        0.0
                    };
                    2.0_f64.powf(nb.eval_at(t, age_beats) / 1200.0)
                } else {
                    1.0
                };
                let step = v.base_ratio * pitch_mod * bend_mod;
                if reverse {
                    v.pos -= step;
                } else {
                    v.pos += step;
                }
                v.age_samples += 1;
                vi += 1;
            }

            out.left[i] = sum_l;
            out.right[i] = sum_r;
        }
    }
}
