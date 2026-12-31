use std::f64::consts::TAU;
use std::sync::Arc;

use rand::RngExt;
use rand::SeedableRng;
use rand_chacha::ChaCha8Rng;
use realfft::RealFftPlanner;
use rustfft::num_complex::Complex64;
use stemdesk_schema::{
    AudioSource, BlockNoteEvent, CanonicalNoteBend, CanonicalStack, NoteBendTimeUnit,
    NoteEventKind, ProcessContext, StereoBlockMut, SvfMode,
};

use crate::dsp_core::TptSvf;
use crate::param::ParamEvaluator;

const TABLE_SIZE: usize = 4096;
const MAX_STACK_VOICES: usize = 64;

struct StackVoice {
    key: u8,
    channel: u8,
    velocity: f64,
    base_freq: f64,
    age_samples: u64,
    dur_samples: u64,
    released: bool,
    release_start: u64,
    attack_s: f64,
    decay_s: f64,
    sustain: f64,
    release_s: Option<f64>,
    glide_cents_init: f64,
    pitch_offset_cents: f64,
    note_start_beat: f64,
    bend: Option<Arc<CanonicalNoteBend>>,
    note_pan: f64,
    osc_phases: Vec<f64>,
    filt_l: Option<TptSvf>,
    filt_r: Option<TptSvf>,
}

/// Upgraded streaming band-limited wavetable unison synth with prebuilt half-octave
/// mipmapped wavetables (click-free pitch bends/glides, zero RT FFT allocations).
pub struct StackSource {
    spec: CanonicalStack,
    sr: f64,
    rng: ChaCha8Rng,
    drift_phases: Vec<f64>,
    mip_harmonics: Vec<usize>,
    mip_tables: Vec<Vec<f64>>,
    voices: Vec<StackVoice>,
    last_note_start: Option<i64>,
    last_note_end: Option<i64>,
    last_key: Option<u8>,
    ev_spread: ParamEvaluator,
}

impl StackSource {
    pub fn new(spec: CanonicalStack, sr: u32, max_block_size: usize) -> Self {
        let mut s = Self {
            spec,
            sr: sr as f64,
            rng: ChaCha8Rng::seed_from_u64(0),
            drift_phases: Vec::new(),
            mip_harmonics: Vec::new(),
            mip_tables: Vec::new(),
            voices: Vec::new(),
            last_note_start: None,
            last_note_end: None,
            last_key: None,
            ev_spread: ParamEvaluator::new(max_block_size),
        };
        s.reset(sr, max_block_size);
        s
    }

    fn build_mipmaps(&mut self) {
        self.mip_harmonics.clear();
        self.mip_tables.clear();
        let max_h = self.spec.harmonics.len();
        if max_h == 0 {
            return;
        }
        // Half-octave spaced harmonic mip levels [1, 2, 3, 4, 6, 8, 11, ..., max_h]
        let mut ks = Vec::new();
        let mut k = 1usize;
        while k < max_h {
            ks.push(k);
            let next = ((k as f64) * std::f64::consts::SQRT_2).round() as usize;
            k = next.max(k + 1);
        }
        ks.push(max_h);

        let mut planner = RealFftPlanner::<f64>::new();
        let c2r = planner.plan_fft_inverse(TABLE_SIZE);
        let mut spec_buf = c2r.make_input_vec();
        let mut scratch = c2r.make_scratch_vec();

        for &kh in &ks {
            spec_buf.fill(Complex64::new(0.0, 0.0));
            for (bin, &amp) in spec_buf[1..=kh].iter_mut().zip(&self.spec.harmonics) {
                // Unnormalized C2R: bins[h] = -0.5j * A_h -> sum A_h * sin(2*pi*h*n/N)
                *bin = Complex64::new(0.0, -0.5 * amp);
            }
            let mut wave = c2r.make_output_vec();
            let _ = c2r.process_with_scratch(&mut spec_buf, &mut wave, &mut scratch);
            wave.push(wave[0]); // guard sample for linear wrap interpolation
            self.mip_harmonics.push(kh);
            self.mip_tables.push(wave);
        }
    }

    #[inline]
    fn sample_table(table: &[f64], ph: f64) -> f64 {
        let fidx = ph * (TABLE_SIZE as f64);
        let idx = (fidx as usize).min(TABLE_SIZE - 1);
        let frac = fidx - (idx as f64);
        table[idx] + frac * (table[idx + 1] - table[idx])
    }

    /// Samples the prebuilt mipmap pyramid with continuous alias-free crossfading across
    /// harmonic boundaries (never switches discontinuously during pitch bends or glides).
    #[inline]
    fn sample_mipmapped(
        mip_harmonics: &[usize],
        mip_tables: &[Vec<f64>],
        sr: f64,
        ph: f64,
        hz: f64,
    ) -> f64 {
        let m = mip_harmonics.len();
        if m == 0 {
            return 0.0;
        }
        let k_max = (0.49 * sr) / hz.max(1.0);
        if k_max < 1.0 {
            return 0.0;
        }
        if m == 1 {
            return Self::sample_table(&mip_tables[0], ph);
        }
        // Largest mip index `hi` whose harmonic count <= k_max (strictly alias-free)
        let hi = mip_harmonics
            .partition_point(|&kh| (kh as f64) <= k_max)
            .saturating_sub(1);
        if hi == 0 {
            return Self::sample_table(&mip_tables[0], ph);
        }
        let k_hi = mip_harmonics[hi] as f64;
        let k_next = if hi + 1 < m {
            mip_harmonics[hi + 1] as f64
        } else {
            k_hi * 1.25
        };
        if k_max >= k_next {
            return Self::sample_table(&mip_tables[hi], ph);
        }
        let u = ((k_max - k_hi) / (k_next - k_hi).max(1e-9)).clamp(0.0, 1.0);
        let z_lo = Self::sample_table(&mip_tables[hi - 1], ph);
        let z_hi = Self::sample_table(&mip_tables[hi], ph);
        z_lo + u * (z_hi - z_lo)
    }
}

impl AudioSource for StackSource {
    fn reset(&mut self, sample_rate: u32, max_block_size: usize) {
        self.sr = sample_rate as f64;
        self.rng = ChaCha8Rng::seed_from_u64(self.spec.seed);
        self.drift_phases = (0..self.spec.voices.len())
            .map(|_| self.rng.random::<f64>())
            .collect();
        self.build_mipmaps();
        self.voices.clear();
        self.last_note_start = None;
        self.last_note_end = None;
        self.last_key = None;
        self.ev_spread = ParamEvaluator::new(max_block_size);
    }

    fn render_block(
        &mut self,
        out: &mut StereoBlockMut<'_>,
        events: &[BlockNoteEvent],
        ctx: &ProcessContext<'_>,
    ) {
        out.fill_zero();
        let n = ctx.block_len;
        if n == 0 || self.spec.voices.is_empty() || self.mip_tables.is_empty() {
            return;
        }

        let spread_b = self
            .ev_spread
            .eval_block(&self.spec.spread, ctx, (0.0, 3.0));

        let glide_s = (self.spec.glide * 0.001).max(0.0);
        let bend = self.spec.bend;
        let drift = self.spec.drift;
        let legato_gap_frames = (0.035 * self.sr).round() as i64;

        let mut ev_idx = 0usize;
        for i in 0..n {
            let spread = spread_b.at(i);
            let global_frame = ctx.musical_start_frame + i as i64;

            while ev_idx < events.len() && (events[ev_idx].sample_offset as usize) == i {
                match &events[ev_idx].kind {
                    NoteEventKind::NoteOn {
                        key,
                        velocity,
                        channel,
                        duration_frames,
                        pitch_offset_cents,
                        pan,
                        bend,
                        ..
                    } => {
                        let key = *key;
                        let velocity = *velocity;
                        let channel = *channel;
                        let duration_frames = *duration_frames;
                        let pitch_offset_cents = *pitch_offset_cents;
                        let pan = *pan;
                        let eff_dur = if duration_frames == 0 {
                            u64::MAX
                        } else {
                            duration_frames
                        };
                        // Legato glide: trigger for strictly subsequent overlapping or <35ms-gap
                        // notes, avoiding accidental glides between simultaneous chord tones.
                        let glide_cents = if glide_s > 0.0 {
                            if let (Some(prev_s), Some(prev_e), Some(prev_k)) =
                                (self.last_note_start, self.last_note_end, self.last_key)
                            {
                                if global_frame > prev_s
                                    && global_frame <= prev_e + legato_gap_frames
                                {
                                    100.0 * ((prev_k as f64) - (key as f64))
                                } else {
                                    0.0
                                }
                            } else {
                                0.0
                            }
                        } else {
                            0.0
                        };

                        self.last_note_start = Some(global_frame);
                        self.last_note_end =
                            Some(global_frame.saturating_add(duration_frames as i64));
                        self.last_key = Some(key);

                        let osc_phases = (0..self.spec.voices.len())
                            .map(|_| self.rng.random::<f64>())
                            .collect();
                        let (fl, fr) = if self.spec.filter.is_some() {
                            (Some(TptSvf::new()), Some(TptSvf::new()))
                        } else {
                            (None, None)
                        };
                        let note_start_beat = ctx
                            .tempo_map
                            .frame_to_beat(global_frame.max(0) as u64, ctx.sample_rate);
                        if self.voices.len() >= MAX_STACK_VOICES {
                            let steal_idx = self
                                .voices
                                .iter()
                                .enumerate()
                                .filter(|(_, v)| v.released)
                                .max_by_key(|(_, v)| v.age_samples)
                                .or_else(|| {
                                    self.voices
                                        .iter()
                                        .enumerate()
                                        .max_by_key(|(_, v)| v.age_samples)
                                })
                                .map_or(0, |(idx, _)| idx);
                            self.voices.swap_remove(steal_idx);
                        }
                        let note_seconds = global_frame.max(0) as f64 / self.sr;
                        self.voices.push(StackVoice {
                            key,
                            channel,
                            velocity,
                            base_freq: 440.0 * 2.0_f64.powf(((key as f64) - 69.0) / 12.0),
                            age_samples: 0,
                            dur_samples: eff_dur,
                            released: false,
                            release_start: eff_dur,
                            attack_s: self.spec.attack.eval_at(
                                note_start_beat,
                                note_seconds,
                                (0.1, 5000.0),
                            ) * 0.001,
                            decay_s: self.spec.decay.eval_at(
                                note_start_beat,
                                note_seconds,
                                (1., 10000.),
                            ) * 0.001,
                            sustain: self.spec.sustain.eval_at(
                                note_start_beat,
                                note_seconds,
                                (0., 1.),
                            ),
                            release_s: None,
                            glide_cents_init: glide_cents,
                            pitch_offset_cents,
                            note_start_beat,
                            bend: bend.clone(),
                            note_pan: pan,
                            osc_phases,
                            filt_l: fl,
                            filt_r: fr,
                        });
                    }
                    NoteEventKind::NoteOff { key, channel } => {
                        let key = *key;
                        let channel = *channel;
                        for v in &mut self.voices {
                            if !v.released && v.key == key && v.channel == channel {
                                v.released = true;
                                v.release_start = v.age_samples.min(v.dur_samples);
                                break;
                            }
                        }
                    }
                }
                ev_idx += 1;
            }

            let u_sec = (global_frame.max(0) as f64) / self.sr;

            let mut sum_l = 0.0;
            let mut sum_r = 0.0;
            let mut vi = 0usize;
            while vi < self.voices.len() {
                let t = (self.voices[vi].age_samples as f64) / self.sr;
                let rel_t = if self.voices[vi].release_start == u64::MAX {
                    f64::INFINITY
                } else {
                    (self.voices[vi].release_start as f64) / self.sr
                };

                let voice = &mut self.voices[vi];
                let (att_s, dec_s, sus) = (voice.attack_s, voice.decay_s, voice.sustain);
                // Latch on both scheduled ends and explicit note-offs.
                let rel_s = if voice.age_samples >= voice.release_start {
                    *voice.release_s.get_or_insert_with(|| {
                        self.spec.release.eval_at(
                            ctx.tempo_map.seconds_to_beat(u_sec),
                            u_sec,
                            (0.1, 10000.),
                        ) * 0.001
                    })
                } else {
                    f64::INFINITY
                };
                if t >= rel_t + rel_s {
                    self.voices.swap_remove(vi);
                    continue;
                }

                let att_env = (t / att_s).min(1.0);
                let dec_env = sus + (1.0 - sus) * (-(t - att_s).max(0.0) / dec_s).exp();
                let rel_factor = if rel_t.is_finite() {
                    (1.0 - (t - rel_t) / rel_s).clamp(0.0, 1.0)
                } else {
                    1.0
                };
                let env = att_env * dec_env * rel_factor * rel_factor;

                let mut pitch_cents =
                    self.voices[vi].pitch_offset_cents + bend * (-t / 0.011).exp();
                if let Some(ref nb) = self.voices[vi].bend {
                    let age_beats = if nb.unit == NoteBendTimeUnit::Beats {
                        (ctx.tempo_map
                            .frame_to_beat(global_frame.max(0) as u64, ctx.sample_rate)
                            - self.voices[vi].note_start_beat)
                            .max(0.0)
                    } else {
                        0.0
                    };
                    pitch_cents += nb.eval_at(t, age_beats);
                }
                if self.voices[vi].glide_cents_init.abs() > 1e-9 && glide_s > 0.0 {
                    let g = (1.0 - t / glide_s).max(0.0);
                    pitch_cents += self.voices[vi].glide_cents_init * g * g;
                }

                let base_freq = self.voices[vi].base_freq;
                let velocity = self.voices[vi].velocity;
                let note_pan = self.voices[vi].note_pan;
                let n_osc = self.spec.voices.len();

                let mut vl = 0.0;
                let mut vr = 0.0;
                for j in 0..n_osc {
                    let [cents, gain, v_pan] = self.spec.voices[j];
                    let drift_mod = drift
                        * (TAU * (u_sec * (0.87 + 0.19 * (j as f64)) + self.drift_phases[j])).sin();
                    let hz = base_freq
                        * 2.0_f64.powf((pitch_cents + cents * spread + drift_mod) / 1200.0);
                    // Advance phase
                    let ph = (self.voices[vi].osc_phases[j] + hz / self.sr).rem_euclid(1.0);
                    self.voices[vi].osc_phases[j] = ph;

                    let z = Self::sample_mipmapped(
                        &self.mip_harmonics,
                        &self.mip_tables,
                        self.sr,
                        ph,
                        hz,
                    );

                    let pan = (v_pan + note_pan).clamp(-1.0, 1.0);
                    let amp = z * env * gain * velocity;
                    vl += amp * (1.0 - pan).max(0.0).sqrt();
                    vr += amp * (1.0 + pan).max(0.0).sqrt();
                }

                if let Some(ref fspec) = self.spec.filter {
                    let f_dec = (fspec.decay_ms * 0.001).max(1e-4);
                    let f_hz = (fspec.hz * 2.0_f64.powf(fspec.env_amount * (-t / f_dec).exp()))
                        .clamp(20.0, 0.49 * self.sr);
                    let voice = &mut self.voices[vi];
                    if let (Some(fl), Some(fr)) = (voice.filt_l.as_mut(), voice.filt_r.as_mut()) {
                        fl.set_params(SvfMode::Lp, f_hz, fspec.q, 0.0, self.sr);
                        fr.set_params(SvfMode::Lp, f_hz, fspec.q, 0.0, self.sr);
                        vl = fl.process(vl);
                        vr = fr.process(vr);
                    }
                }

                sum_l += vl;
                sum_r += vr;
                self.voices[vi].age_samples += 1;
                vi += 1;
            }

            out.left[i] = sum_l;
            out.right[i] = sum_r;
        }
    }
}
