use std::f64::consts::{LN_2, TAU};
use std::sync::Arc;

use rand::RngExt;
use rand::SeedableRng;
use rand_chacha::ChaCha8Rng;
use realfft::RealFftPlanner;
use rustfft::num_complex::Complex64;
use stemdesk_schema::{
    BandshapePoint, Breakpoint, CanonicalNoteBend, EnvCurveMode, FormantBand, FormantMode, LfoSpec,
    MathOp, MixInput, ModalModeSpec, ModularNodeSpec, NoteBendTimeUnit, OscWave, Param,
    ProcessContext, SaturateMode, SignalOrParam, SvfMode, db_to_amp, eval_breakpoints,
};

use crate::dsp_core::{
    DcBlocker, FractionalDelayLine, Lr4Crossover3, Oversampler, StereoIntDelay, TptSvf,
    flush_denormal, waveshape,
};
use crate::param::ParamEvaluator;

#[derive(Debug, Clone)]
pub struct SignalBuf {
    pub left: Vec<f64>,
    pub right: Vec<f64>,
    pub is_stereo: bool,
}

impl SignalBuf {
    pub fn new(cap: usize) -> Self {
        Self {
            left: vec![0.0; cap],
            right: vec![0.0; cap],
            is_stereo: false,
        }
    }

    pub fn ensure_len(&mut self, n: usize) {
        if self.left.len() < n {
            self.left.resize(n, 0.0);
            self.right.resize(n, 0.0);
        }
    }
}

#[derive(Debug, Clone)]
pub enum CompiledInput {
    Node {
        idx: usize,
        delay: StereoIntDelay,
    },
    Param {
        param: Param,
        bounds: (f64, f64),
        eval: ParamEvaluator,
        in_lat: usize,
    },
}

impl CompiledInput {
    pub fn from_sop(
        sop: &SignalOrParam,
        node_index: &std::collections::HashMap<String, usize>,
        target_in_lat: usize,
        node_lats: &[usize],
        bounds: (f64, f64),
        max_block_size: usize,
    ) -> Self {
        match sop {
            SignalOrParam::NodeRef(name) => {
                let idx = node_index[name];
                let d = target_in_lat.saturating_sub(node_lats[idx]);
                Self::Node {
                    idx,
                    delay: StereoIntDelay::new(d),
                }
            }
            SignalOrParam::Param(p) => Self::Param {
                param: p.clone(),
                bounds,
                eval: ParamEvaluator::new(max_block_size),
                in_lat: target_in_lat,
            },
        }
    }

    pub fn reset(&mut self) {
        if let Self::Node { delay, .. } = self {
            delay.reset();
        }
    }

    pub fn eval_mono(&mut self, bufs: &[SignalBuf], ctx: &ProcessContext<'_>, out: &mut [f64]) {
        let n = ctx.block_len;
        match self {
            Self::Node { idx, delay } => {
                let src = &bufs[*idx];
                if delay.is_empty() {
                    if src.is_stereo {
                        for (i, dst) in out[..n].iter_mut().enumerate() {
                            *dst = 0.5 * (src.left[i] + src.right[i]);
                        }
                    } else {
                        out[..n].copy_from_slice(&src.left[..n]);
                    }
                } else {
                    for (i, dst) in out[..n].iter_mut().enumerate() {
                        let m = if src.is_stereo {
                            0.5 * (src.left[i] + src.right[i])
                        } else {
                            src.left[i]
                        };
                        let (dl, _) = delay.push_pop(m, 0.0);
                        *dst = dl;
                    }
                }
            }
            Self::Param {
                param,
                bounds,
                eval,
                in_lat,
            } => {
                let p_ctx = ProcessContext {
                    sample_rate: ctx.sample_rate,
                    musical_start_frame: ctx.musical_start_frame - (*in_lat as i64),
                    block_len: n,
                    tempo_map: ctx.tempo_map,
                    sidechain: None,
                };
                let blk = eval.eval_block(param, &p_ctx, *bounds);
                for (i, slot) in out.iter_mut().enumerate().take(n) {
                    *slot = blk.at(i);
                }
            }
        }
    }

    pub fn eval_stereo(
        &mut self,
        bufs: &[SignalBuf],
        ctx: &ProcessContext<'_>,
        out_l: &mut [f64],
        out_r: &mut [f64],
    ) -> bool {
        let n = ctx.block_len;
        match self {
            Self::Node { idx, delay } => {
                let src = &bufs[*idx];
                let is_st = src.is_stereo;
                if delay.is_empty() {
                    out_l[..n].copy_from_slice(&src.left[..n]);
                    if is_st {
                        out_r[..n].copy_from_slice(&src.right[..n]);
                    } else {
                        out_r[..n].copy_from_slice(&src.left[..n]);
                    }
                } else {
                    for i in 0..n {
                        let l = src.left[i];
                        let r = if is_st { src.right[i] } else { l };
                        let (dl, dr) = delay.push_pop(l, r);
                        out_l[i] = dl;
                        out_r[i] = dr;
                    }
                }
                is_st
            }
            Self::Param {
                param,
                bounds,
                eval,
                in_lat,
            } => {
                let p_ctx = ProcessContext {
                    sample_rate: ctx.sample_rate,
                    musical_start_frame: ctx.musical_start_frame - (*in_lat as i64),
                    block_len: n,
                    tempo_map: ctx.tempo_map,
                    sidechain: None,
                };
                let blk = eval.eval_block(param, &p_ctx, *bounds);
                for i in 0..n {
                    let v = blk.at(i);
                    out_l[i] = v;
                    out_r[i] = v;
                }
                false
            }
        }
    }
}

pub struct StftFormantChannel {
    fft_size: usize,
    hop_size: usize,
    window: Vec<f64>,
    in_ring: Vec<f64>,
    in_pos: usize,
    hop_fill: usize,
    ola: Vec<f64>,
    ola_norm: Vec<f64>,
    out_queue: Vec<f64>,
    out_read: usize,
    r2c: Arc<dyn realfft::RealToComplex<f64>>,
    c2r: Arc<dyn realfft::ComplexToReal<f64>>,
    time_buf: Vec<f64>,
    freq_buf: Vec<Complex64>,
    scratch_fwd: Vec<Complex64>,
    scratch_inv: Vec<Complex64>,
}

impl StftFormantChannel {
    pub fn new(fft_size: usize, hop_size: usize) -> Self {
        let n = fft_size.clamp(128, 8192).next_power_of_two();
        let h = hop_size.clamp(16, n / 2);
        let mut planner = RealFftPlanner::<f64>::new();
        let r2c = planner.plan_fft_forward(n);
        let c2r = planner.plan_fft_inverse(n);
        let window: Vec<f64> = (0..n)
            .map(|i| (0.5 * (1.0 - (TAU * (i as f64) / (n as f64)).cos())).sqrt())
            .collect();

        Self {
            fft_size: n,
            hop_size: h,
            window,
            in_ring: vec![0.0; n],
            in_pos: 0,
            hop_fill: 0,
            ola: vec![0.0; n],
            ola_norm: vec![0.0; n],
            out_queue: vec![0.0; h],
            out_read: 0,
            time_buf: r2c.make_input_vec(),
            freq_buf: r2c.make_output_vec(),
            scratch_fwd: r2c.make_scratch_vec(),
            scratch_inv: c2r.make_scratch_vec(),
            r2c,
            c2r,
        }
    }

    pub fn reset(&mut self) {
        self.in_ring.fill(0.0);
        self.in_pos = 0;
        self.hop_fill = 0;
        self.ola.fill(0.0);
        self.ola_norm.fill(0.0);
        self.out_queue.fill(0.0);
        self.out_read = 0;
    }

    #[inline]
    pub fn process_sample(&mut self, x: f64, sr: f64, bands: &[(f64, f64, f64)]) -> f64 {
        let n = self.fft_size;
        let h = self.hop_size;
        self.in_ring[self.in_pos] = x;
        self.in_pos = (self.in_pos + 1) % n;

        let y = self.out_queue[self.out_read];
        self.out_read += 1;
        self.hop_fill += 1;

        if self.hop_fill == h {
            for i in 0..n {
                let idx = (self.in_pos + i) % n;
                self.time_buf[i] = self.in_ring[idx] * self.window[i];
            }
            let _ = self.r2c.process_with_scratch(
                &mut self.time_buf,
                &mut self.freq_buf,
                &mut self.scratch_fwd,
            );

            let bin_hz = sr / (n as f64);
            let inv_n = 1.0 / (n as f64);
            for (k, bin) in self.freq_buf.iter_mut().enumerate() {
                let f = ((k as f64) * bin_hz).max(15.0);
                let mut db_gain = 0.0;
                for &(hz, width_oct, db) in bands {
                    let u = (f / hz.max(15.0)).log2() / width_oct.max(0.05);
                    db_gain += (-0.5 * u * u).exp() * db;
                }
                let lin = (db_gain * 0.115_129_254_649_702_29).exp() * inv_n;
                *bin *= lin;
            }
            self.freq_buf[0].im = 0.0;
            if let Some(last) = self.freq_buf.last_mut() {
                last.im = 0.0;
            }
            let _ = self.c2r.process_with_scratch(
                &mut self.freq_buf,
                &mut self.time_buf,
                &mut self.scratch_inv,
            );

            for i in 0..n {
                let w = self.window[i];
                self.ola[i] += self.time_buf[i] * w;
                self.ola_norm[i] += w * w;
            }
            for i in 0..h {
                let norm = self.ola_norm[i];
                self.out_queue[i] = if norm > 1e-12 {
                    self.ola[i] / norm
                } else {
                    0.0
                };
            }
            self.ola.copy_within(h..n, 0);
            self.ola[n - h..n].fill(0.0);
            self.ola_norm.copy_within(h..n, 0);
            self.ola_norm[n - h..n].fill(0.0);

            self.hop_fill = 0;
            self.out_read = 0;
        }
        y
    }
}

#[inline]
fn poly_blep(t: f64, dt: f64) -> f64 {
    if dt <= 0.0 {
        return 0.0;
    }
    if t < dt {
        let u = t / dt;
        u + u - u * u - 1.0
    } else if t > 1.0 - dt {
        let u = (t - 1.0) / dt;
        u * u + u + u + 1.0
    } else {
        0.0
    }
}

/// 2-point cubic PolyBLAMP residual for a unit `+1` slope corner at `t = 0` (`t in [0, 1)`).
#[inline]
fn poly_blamp(t: f64, dt: f64) -> f64 {
    if dt <= 0.0 {
        return 0.0;
    }
    if t < dt {
        let u = 1.0 - t / dt;
        (dt / 6.0) * u * u * u
    } else if t > 1.0 - dt {
        let u = 1.0 - (1.0 - t) / dt;
        (dt / 6.0) * u * u * u
    } else {
        0.0
    }
}

#[inline]
pub fn node_self_latency(spec: &ModularNodeSpec) -> usize {
    match spec {
        ModularNodeSpec::FmOsc { oversample, .. } => {
            Oversampler::new(*oversample).synth_latency_samples()
        }
        ModularNodeSpec::SplitDrive { oversample, .. }
        | ModularNodeSpec::Saturate { oversample, .. } => {
            Oversampler::new(*oversample).latency_samples()
        }
        ModularNodeSpec::FormantSweep {
            mode: FormantMode::Stft,
            fft_size,
            ..
        } => (*fft_size).clamp(128, 8192).next_power_of_two(),
        _ => 0,
    }
}

pub struct VoiceStateInfo<'a> {
    pub target_freq_hz: f64,
    pub glide_start_log_hz: f64,
    pub glide_target_log_hz: f64,
    pub glide_coeff: f64,
    pub key: u8,
    pub gate: bool,
    pub note_age_samples: u64,
    pub note_start_beat: f64,
    pub bend: Option<&'a CanonicalNoteBend>,
    pub velocity: f64,
}

// Geometry is independent of the automation. Keep scalar unison on the
// original precomputed path and only refresh coefficients when a value moves.
pub struct UnisonMotion {
    detune: Param,
    spread: Param,
    latency: usize,
    geometry: Vec<(f64, f64, f64)>,
    last: (f64, f64),
}

impl UnisonMotion {
    fn update(
        &mut self,
        ctx: &ProcessContext<'_>,
        i: usize,
        factors: &mut [f64],
        gains: &mut [(f64, f64)],
    ) {
        let frame = (ctx.musical_start_frame + i as i64 - self.latency as i64).max(0) as u64;
        let sec = ctx.tempo_map.frame_to_seconds(frame, ctx.sample_rate);
        let beat = ctx.tempo_map.seconds_to_beat(sec);
        let detune = self.detune.eval_at(beat, sec, (0., 200.));
        let spread = self.spread.eval_at(beat, sec, (0., 1.));
        if detune != self.last.0 {
            for (factor, &(offset, _, _)) in factors.iter_mut().zip(&self.geometry) {
                *factor = 2.0_f64.powf(offset * detune / 1200.);
            }
        }
        if spread != self.last.1 {
            for (gains, &(_, frac, gain)) in gains.iter_mut().zip(&self.geometry) {
                let pan = (frac * spread).clamp(-1., 1.);
                *gains = ((1. - pan).sqrt() * gain, (1. + pan).sqrt() * gain);
            }
        }
        self.last = (detune, spread);
    }
}

#[allow(clippy::large_enum_variant)]
pub enum ModularNodeRuntime {
    Pitch {
        semitone_offset: f64,
        mod_in: Option<(usize, StereoIntDelay)>,
        mod_semitones: f64,
    },
    Osc {
        wave: OscWave,
        freq: CompiledInput,
        pulse_width: CompiledInput,
        retrigger: bool,
        sync_in: Option<(usize, StereoIntDelay)>,
        sync_prev: f64,
        init_phases: Vec<f64>,
        phases: Vec<f64>,
        detune_factors: Vec<f64>,
        stereo_gains: Vec<(f64, f64)>,
        motion: Option<Box<UnisonMotion>>,
        // Last rendered frame boundary and frequency for pooled free-running voices.
        phase_clock: Option<(i64, f64)>,
        seed: u64,
        rng: ChaCha8Rng,
        pink_b: [f64; 7],
    },
    FmOsc {
        freq: CompiledInput,
        index: CompiledInput,
        ratio: CompiledInput,
        warp: CompiledInput,
        drive: f64,
        init_phase: f64,
        init_mod_phase: f64,
        phase: f64,
        mod_phase: f64,
        oversample: u8,
        os: Oversampler,
    },
    Adsr {
        attack_ms: Param,
        decay_ms: Param,
        sustain: Param,
        release_ms: Param,
        curve: f64,
        held: [f64; 4],
        stage: u8,
        level: f64,
        att_start_level: f64,
        rel_start_level: f64,
        stage_pos: f64,
    },
    EnvCurve {
        points: Vec<Breakpoint>,
        mode: EnvCurveMode,
    },
    Lfo {
        spec: LfoSpec,
        retrigger: bool,
        note_phase_beats: f64,
        note_phase_secs: f64,
    },
    Math {
        op: MathOp,
        a: CompiledInput,
        b: Option<CompiledInput>,
        scale: f64,
        offset: f64,
        min: f64,
        max: f64,
    },
    Mix {
        inputs: Vec<(usize, StereoIntDelay, CompiledInput)>,
    },
    StereoPair {
        mid: CompiledInput,
        side: CompiledInput,
        width: CompiledInput,
    },
    Svf {
        input: usize,
        in_delay: StereoIntDelay,
        mode: SvfMode,
        hz: CompiledInput,
        q: CompiledInput,
        db: CompiledInput,
        stages: usize,
        fl: Vec<TptSvf>,
        fr: Vec<TptSvf>,
    },
    FormantSweep {
        input: usize,
        in_delay: StereoIntDelay,
        mode: FormantMode,
        bands: Vec<(CompiledInput, CompiledInput, CompiledInput)>,
        svf_l: Vec<TptSvf>,
        svf_r: Vec<TptSvf>,
        stft_l: Option<StftFormantChannel>,
        stft_r: Option<StftFormantChannel>,
        b_hz: Vec<Vec<f64>>,
        b_w: Vec<Vec<f64>>,
        b_db: Vec<Vec<f64>>,
        frame_bands: Vec<(f64, f64, f64)>,
    },
    Comb {
        input: usize,
        in_delay: StereoIntDelay,
        delay_ms: CompiledInput,
        depth: CompiledInput,
        feedback: CompiledInput,
        damping_hz: CompiledInput,
        stereo_detune: f64,
        max_delay_ms: f64,
        dl: FractionalDelayLine,
        dr: FractionalDelayLine,
        damp_l: TptSvf,
        damp_r: TptSvf,
    },
    Bandshape {
        input: usize,
        in_delay: StereoIntDelay,
        bands: Vec<BandshapePoint>,
        filters_l: Vec<Vec<TptSvf>>,
        filters_r: Vec<Vec<TptSvf>>,
        rms_env: Vec<f64>,
    },
    SplitDrive {
        input: usize,
        in_delay: StereoIntDelay,
        drive: [CompiledInput; 3],
        gain: [CompiledInput; 3],
        mode: SaturateMode,
        xover_l: Lr4Crossover3,
        xover_r: Lr4Crossover3,
        os_l: [Oversampler; 3],
        os_r: [Oversampler; 3],
        dc_l: DcBlocker,
        dc_r: DcBlocker,
        d_vals: [Vec<f64>; 3],
        g_vals: [Vec<f64>; 3],
    },
    Saturate {
        input: usize,
        in_delay: StereoIntDelay,
        drive_db: CompiledInput,
        trim_db: CompiledInput,
        mode: SaturateMode,
        os_l: Oversampler,
        os_r: Oversampler,
        dc_l: DcBlocker,
        dc_r: DcBlocker,
    },
    Width {
        input: usize,
        in_delay: StereoIntDelay,
        amount: CompiledInput,
        rms_match: bool,
        hp_m: TptSvf,
        hp_s: TptSvf,
        env_m: f64,
        env_s: f64,
    },
    ModalBank {
        input: usize,
        in_delay: StereoIntDelay,
        freq: CompiledInput,
        modes: Vec<ModalModeSpec>,
        mode_rads: Vec<f64>,
        mode_gains: Vec<f64>,
        mode_pan_l: Vec<f64>,
        mode_pan_r: Vec<f64>,
        y1: Vec<f64>,
        y2: Vec<f64>,
        x1: f64,
        x2: f64,
    },
    Velocity {
        curve: f64,
        min: f64,
        max: f64,
    },
    KeyTrack {
        root_midi: f64,
        scale: f64,
        offset: f64,
    },
}

impl ModularNodeRuntime {
    pub fn build(
        spec: &ModularNodeSpec,
        node_index: &std::collections::HashMap<String, usize>,
        in_lat: usize,
        node_lats: &[usize],
        sr: u32,
        mbs: usize,
    ) -> Self {
        let sr_f = sr as f64;
        let mk_delay = |name: &str| -> (usize, StereoIntDelay) {
            let idx = node_index[name];
            (
                idx,
                StereoIntDelay::new(in_lat.saturating_sub(node_lats[idx])),
            )
        };
        let mk_in = |sop: &SignalOrParam, bounds: (f64, f64)| -> CompiledInput {
            CompiledInput::from_sop(sop, node_index, in_lat, node_lats, bounds, mbs)
        };

        match spec {
            ModularNodeSpec::Pitch {
                octave,
                semitones,
                cents,
                mod_in,
                mod_semitones,
            } => Self::Pitch {
                semitone_offset: (*octave as f64) * 12.0 + semitones + cents / 100.0,
                mod_in: mod_in.as_deref().map(mk_delay),
                mod_semitones: *mod_semitones,
            },
            ModularNodeSpec::Osc {
                wave,
                freq,
                phase,
                pulse_width,
                retrigger,
                sync_in,
                detune_cents,
                unison,
                voices,
                spread,
                seed,
            } => {
                let n_v = if matches!(*wave, OscWave::SuperSaw | OscWave::SuperPulse) {
                    (*voices as usize).clamp(1, 16)
                } else {
                    1
                };
                let mut rng = ChaCha8Rng::seed_from_u64(*seed);
                let cents = detune_cents.eval_at(0., 0., (0., 200.));
                let width = spread.eval_at(0., 0., (0., 1.));
                let mut motion = (n_v > 1
                    && (detune_cents.as_constant().is_none() || spread.as_constant().is_none()))
                .then(|| {
                    Box::new(UnisonMotion {
                        detune: detune_cents.clone(),
                        spread: spread.clone(),
                        latency: in_lat,
                        geometry: Vec::with_capacity(n_v),
                        last: (cents, width),
                    })
                });
                let mut phases = Vec::with_capacity(n_v);
                let mut detune_factors = Vec::with_capacity(n_v);
                let mut stereo_gains = Vec::with_capacity(n_v);
                let curve = unison.as_ref().map_or(1., |u| u.detune_curve);
                let center = unison.as_ref().map_or(1., |u| db_to_amp(u.center_db));
                let balance = (n_v as f64 / (n_v as f64 - 1. + center * center)).sqrt();
                for v in 0..n_v {
                    let frac = if n_v == 1 {
                        0.0
                    } else {
                        (v as f64) / ((n_v - 1) as f64) * 2.0 - 1.0
                    };
                    phases.push(
                        (*phase + if v == 0 { 0.0 } else { rng.random::<f64>() }).rem_euclid(1.0),
                    );
                    let offset = if curve == 1. {
                        frac
                    } else {
                        frac.abs().powf(curve).copysign(frac)
                    };
                    detune_factors.push(2.0_f64.powf((offset * cents) / 1200.0));
                    let pan = (frac * width).clamp(-1., 1.);
                    let gain = if frac == 0. {
                        center * balance
                    } else {
                        balance
                    };
                    if let Some(m) = &mut motion {
                        m.geometry.push((offset, frac, gain));
                    }
                    stereo_gains.push(((1. - pan).sqrt() * gain, (1. + pan).sqrt() * gain));
                }
                let init_phases = phases.clone();
                Self::Osc {
                    wave: *wave,
                    freq: mk_in(freq, (1.0, 0.49 * sr_f)),
                    pulse_width: mk_in(pulse_width, (0.05, 0.95)),
                    retrigger: *retrigger,
                    sync_in: sync_in.as_deref().map(mk_delay),
                    sync_prev: 0.0,
                    init_phases,
                    phases,
                    detune_factors,
                    stereo_gains,
                    motion,
                    phase_clock: unison.as_ref().filter(|u| u.free_run).map(|_| (0, 0.)),
                    seed: *seed,
                    rng,
                    pink_b: [0.0; 7],
                }
            }
            ModularNodeSpec::FmOsc {
                freq,
                index,
                ratio,
                warp,
                drive,
                phase,
                oversample,
            } => {
                let init_phase = phase.rem_euclid(1.0);
                let init_mod_phase = if let SignalOrParam::Param(Param::Scalar(r)) = ratio {
                    (init_phase * *r).rem_euclid(1.0)
                } else {
                    0.0
                };
                Self::FmOsc {
                    freq: mk_in(freq, (1.0, 0.49 * sr_f)),
                    index: mk_in(index, (0.0, 64.0)),
                    ratio: mk_in(ratio, (0.01, 32.0)),
                    warp: mk_in(warp, (-16.0, 16.0)),
                    drive: *drive,
                    init_phase,
                    init_mod_phase,
                    phase: init_phase,
                    mod_phase: init_mod_phase,
                    oversample: *oversample,
                    os: Oversampler::new(*oversample),
                }
            }
            ModularNodeSpec::Adsr {
                attack_ms,
                decay_ms,
                sustain,
                release_ms,
                curve,
            } => Self::Adsr {
                attack_ms: attack_ms.clone(),
                decay_ms: decay_ms.clone(),
                sustain: sustain.clone(),
                release_ms: release_ms.clone(),
                curve: *curve,
                held: [0.; 4],
                stage: 0,
                level: 0.0,
                att_start_level: 0.0,
                rel_start_level: 0.0,
                stage_pos: 0.0,
            },
            ModularNodeSpec::EnvCurve { points, mode } => Self::EnvCurve {
                points: points.clone(),
                mode: *mode,
            },
            ModularNodeSpec::Lfo {
                shape,
                rate,
                center,
                depth,
                phase,
                retrigger,
                seed,
            } => Self::Lfo {
                spec: LfoSpec {
                    shape: *shape,
                    rate: *rate,
                    center: *center,
                    depth: *depth,
                    phase: *phase,
                    seed: *seed,
                    clamp: None,
                },
                retrigger: *retrigger,
                note_phase_beats: 0.0,
                note_phase_secs: 0.0,
            },
            ModularNodeSpec::Math {
                op,
                a,
                b,
                scale,
                offset,
                min,
                max,
            } => Self::Math {
                op: *op,
                a: mk_in(a, (-1e9, 1e9)),
                b: b.as_ref().map(|x| mk_in(x, (-1e9, 1e9))),
                scale: *scale,
                offset: *offset,
                min: *min,
                max: *max,
            },
            ModularNodeSpec::Mix { inputs } => Self::Mix {
                inputs: inputs
                    .iter()
                    .map(|MixInput { signal, gain }| {
                        let (idx, d) = mk_delay(signal);
                        (idx, d, mk_in(gain, (-64.0, 64.0)))
                    })
                    .collect(),
            },
            ModularNodeSpec::StereoPair { mid, side, width } => Self::StereoPair {
                mid: mk_in(mid, (-1e6, 1e6)),
                side: mk_in(side, (-1e6, 1e6)),
                width: mk_in(width, (0.0, 4.0)),
            },
            ModularNodeSpec::Svf {
                input,
                mode,
                hz,
                q,
                db,
                slope_db,
            } => {
                let (idx, d) = mk_delay(input);
                let stages = match mode {
                    SvfMode::Lp | SvfMode::Hp | SvfMode::Bp => {
                        ((*slope_db / 12) as usize).clamp(1, 4)
                    }
                    _ => 1,
                };
                Self::Svf {
                    input: idx,
                    in_delay: d,
                    mode: *mode,
                    hz: mk_in(hz, (5.0, 0.49 * sr_f)),
                    q: mk_in(q, (0.05, 30.0)),
                    db: mk_in(db, (-96.0, 36.0)),
                    stages,
                    fl: vec![TptSvf::new(); stages],
                    fr: vec![TptSvf::new(); stages],
                }
            }
            ModularNodeSpec::FormantSweep {
                input,
                mode,
                bands,
                fft_size,
                hop_size,
            } => {
                let (idx, d) = mk_delay(input);
                let compiled: Vec<_> = bands
                    .iter()
                    .map(|FormantBand { hz, width_oct, db }| {
                        (
                            mk_in(hz, (20.0, 0.49 * sr_f)),
                            mk_in(width_oct, (0.05, 6.0)),
                            mk_in(db, (-48.0, 48.0)),
                        )
                    })
                    .collect();
                let nb = compiled.len();
                let (stft_l, stft_r) = match mode {
                    FormantMode::Stft => (
                        Some(StftFormantChannel::new(*fft_size, *hop_size)),
                        Some(StftFormantChannel::new(*fft_size, *hop_size)),
                    ),
                    FormantMode::Svf => (None, None),
                };
                Self::FormantSweep {
                    input: idx,
                    in_delay: d,
                    mode: *mode,
                    bands: compiled,
                    svf_l: vec![TptSvf::new(); nb],
                    svf_r: vec![TptSvf::new(); nb],
                    stft_l,
                    stft_r,
                    b_hz: vec![vec![0.0; mbs]; nb],
                    b_w: vec![vec![0.0; mbs]; nb],
                    b_db: vec![vec![0.0; mbs]; nb],
                    frame_bands: Vec::with_capacity(nb),
                }
            }
            ModularNodeSpec::Comb {
                input,
                delay_ms,
                depth,
                feedback,
                damping_hz,
                stereo_detune,
                max_delay_ms,
            } => {
                let (idx, d) = mk_delay(input);
                let max_samp = ((*max_delay_ms * sr_f) / 1000.0).ceil() as usize + 16;
                Self::Comb {
                    input: idx,
                    in_delay: d,
                    delay_ms: mk_in(delay_ms, (0.05, *max_delay_ms)),
                    depth: mk_in(depth, (-2.0, 2.0)),
                    feedback: mk_in(feedback, (-0.98, 0.98)),
                    damping_hz: mk_in(damping_hz, (100.0, 0.49 * sr_f)),
                    stereo_detune: *stereo_detune,
                    max_delay_ms: *max_delay_ms,
                    dl: FractionalDelayLine::new(max_samp),
                    dr: FractionalDelayLine::new(max_samp),
                    damp_l: TptSvf::new(),
                    damp_r: TptSvf::new(),
                }
            }
            ModularNodeSpec::Bandshape {
                input,
                bands,
                order,
            } => {
                let (idx, d) = mk_delay(input);
                let stages = ((*order as usize).div_ceil(2)).clamp(1, 4);
                let q = std::f64::consts::FRAC_1_SQRT_2;
                let mut filters_l = Vec::with_capacity(bands.len());
                let mut filters_r = Vec::with_capacity(bands.len());
                for b in bands {
                    let mut fl = Vec::new();
                    let mut fr = Vec::new();
                    if let Some(lo) = b.low_hz {
                        for _ in 0..stages {
                            let mut a = TptSvf::new();
                            let mut c = TptSvf::new();
                            a.set_params(SvfMode::Hp, lo, q, 0.0, sr_f);
                            c.set_params(SvfMode::Hp, lo, q, 0.0, sr_f);
                            fl.push(a);
                            fr.push(c);
                        }
                    }
                    if let Some(hi) = b.high_hz {
                        for _ in 0..stages {
                            let mut a = TptSvf::new();
                            let mut c = TptSvf::new();
                            a.set_params(SvfMode::Lp, hi, q, 0.0, sr_f);
                            c.set_params(SvfMode::Lp, hi, q, 0.0, sr_f);
                            fl.push(a);
                            fr.push(c);
                        }
                    }
                    filters_l.push(fl);
                    filters_r.push(fr);
                }
                let nb = bands.len();
                Self::Bandshape {
                    input: idx,
                    in_delay: d,
                    bands: bands.clone(),
                    filters_l,
                    filters_r,
                    rms_env: vec![1e-4; nb],
                }
            }
            ModularNodeSpec::SplitDrive {
                input,
                low_hz,
                high_hz,
                drive,
                gain,
                mode,
                oversample,
            } => {
                let (idx, d) = mk_delay(input);
                Self::SplitDrive {
                    input: idx,
                    in_delay: d,
                    drive: [
                        mk_in(&drive[0], (0.01, 64.0)),
                        mk_in(&drive[1], (0.01, 64.0)),
                        mk_in(&drive[2], (0.01, 64.0)),
                    ],
                    gain: [
                        mk_in(&gain[0], (0.0, 8.0)),
                        mk_in(&gain[1], (0.0, 8.0)),
                        mk_in(&gain[2], (0.0, 8.0)),
                    ],
                    mode: *mode,
                    xover_l: Lr4Crossover3::new(*low_hz, *high_hz, sr_f),
                    xover_r: Lr4Crossover3::new(*low_hz, *high_hz, sr_f),
                    os_l: [
                        Oversampler::new(*oversample),
                        Oversampler::new(*oversample),
                        Oversampler::new(*oversample),
                    ],
                    os_r: [
                        Oversampler::new(*oversample),
                        Oversampler::new(*oversample),
                        Oversampler::new(*oversample),
                    ],
                    dc_l: DcBlocker::new(5.0, sr_f),
                    dc_r: DcBlocker::new(5.0, sr_f),
                    d_vals: [vec![0.0; mbs], vec![0.0; mbs], vec![0.0; mbs]],
                    g_vals: [vec![0.0; mbs], vec![0.0; mbs], vec![0.0; mbs]],
                }
            }
            ModularNodeSpec::Saturate {
                input,
                drive_db,
                trim_db,
                mode,
                oversample,
            } => {
                let (idx, d) = mk_delay(input);
                Self::Saturate {
                    input: idx,
                    in_delay: d,
                    drive_db: mk_in(drive_db, (-24.0, 36.0)),
                    trim_db: mk_in(trim_db, (-96.0, 24.0)),
                    mode: *mode,
                    os_l: Oversampler::new(*oversample),
                    os_r: Oversampler::new(*oversample),
                    dc_l: DcBlocker::new(5.0, sr_f),
                    dc_r: DcBlocker::new(5.0, sr_f),
                }
            }
            ModularNodeSpec::Width {
                input,
                amount,
                low_hz,
                rms_match,
            } => {
                let (idx, d) = mk_delay(input);
                let q = std::f64::consts::FRAC_1_SQRT_2;
                let mut hp_m = TptSvf::new();
                let mut hp_s = TptSvf::new();
                hp_m.set_params(SvfMode::Hp, *low_hz, q, 0.0, sr_f);
                hp_s.set_params(SvfMode::Hp, *low_hz, q, 0.0, sr_f);
                Self::Width {
                    input: idx,
                    in_delay: d,
                    amount: mk_in(amount, (0.0, 4.0)),
                    rms_match: *rms_match,
                    hp_m,
                    hp_s,
                    env_m: 1e-6,
                    env_s: 1e-6,
                }
            }
            ModularNodeSpec::ModalBank { input, freq, modes } => {
                let (idx, d) = mk_delay(input);
                let nm = modes.len();
                let inv_sr = 1.0 / sr_f;
                let mut mode_rads = Vec::with_capacity(nm);
                let mut mode_gains = Vec::with_capacity(nm);
                let mut mode_pan_l = Vec::with_capacity(nm);
                let mut mode_pan_r = Vec::with_capacity(nm);
                for md in modes {
                    let tau_s = (md.decay_ms * 0.001).max(0.002);
                    let rad = (-6.907_755_278_982_137 * inv_sr / tau_s)
                        .exp()
                        .clamp(0.5, 0.99995);
                    let p = md.pan.clamp(-1.0_f64, 1.0_f64);
                    mode_rads.push(rad);
                    mode_gains.push((1.0 - rad) * md.gain);
                    mode_pan_l.push((1.0_f64 - p).max(0.0).sqrt());
                    mode_pan_r.push((1.0_f64 + p).max(0.0).sqrt());
                }
                Self::ModalBank {
                    input: idx,
                    in_delay: d,
                    freq: mk_in(freq, (20.0, 12_000.0)),
                    modes: modes.clone(),
                    mode_rads,
                    mode_gains,
                    mode_pan_l,
                    mode_pan_r,
                    y1: vec![0.0; nm],
                    y2: vec![0.0; nm],
                    x1: 0.0,
                    x2: 0.0,
                }
            }
            ModularNodeSpec::Velocity { curve, min, max } => Self::Velocity {
                curve: *curve,
                min: *min,
                max: *max,
            },
            ModularNodeSpec::KeyTrack {
                root_midi,
                scale,
                offset,
            } => Self::KeyTrack {
                root_midi: *root_midi,
                scale: *scale,
                offset: *offset,
            },
            ModularNodeSpec::Subgraph { .. } => {
                unreachable!("Subgraph nodes must be expanded before building runtime")
            }
        }
    }

    /// Resets all stateful DSP memory in-place so pooled polyphonic voices can be reused
    /// with zero heap allocation or FFT planner reconstruction on the audio path.
    pub fn reset_state(&mut self) {
        match self {
            Self::Pitch { mod_in, .. } => {
                if let Some((_, d)) = mod_in {
                    d.reset();
                }
            }
            Self::Osc {
                freq,
                pulse_width,
                sync_in,
                sync_prev,
                init_phases,
                phases,
                phase_clock,
                seed,
                rng,
                pink_b,
                ..
            } => {
                freq.reset();
                pulse_width.reset();
                if let Some((_, d)) = sync_in {
                    d.reset();
                }
                *sync_prev = 0.0;
                if phase_clock.is_none() {
                    phases.copy_from_slice(init_phases);
                }
                *rng = ChaCha8Rng::seed_from_u64(*seed);
                pink_b.fill(0.0);
            }
            Self::FmOsc {
                freq,
                index,
                ratio,
                warp,
                init_phase,
                init_mod_phase,
                phase,
                mod_phase,
                os,
                ..
            } => {
                freq.reset();
                index.reset();
                ratio.reset();
                warp.reset();
                *phase = *init_phase;
                *mod_phase = *init_mod_phase;
                os.reset();
            }
            Self::Adsr {
                stage,
                level,
                att_start_level,
                rel_start_level,
                stage_pos,
                ..
            } => {
                *stage = 0;
                *level = 0.0;
                *att_start_level = 0.0;
                *rel_start_level = 0.0;
                *stage_pos = 0.0;
            }
            Self::EnvCurve { .. } | Self::Velocity { .. } | Self::KeyTrack { .. } => {}
            Self::Lfo {
                note_phase_beats,
                note_phase_secs,
                ..
            } => {
                *note_phase_beats = 0.0;
                *note_phase_secs = 0.0;
            }
            Self::Math { a, b, .. } => {
                a.reset();
                if let Some(bi) = b {
                    bi.reset();
                }
            }
            Self::Mix { inputs } => {
                for (_, d, g) in inputs {
                    d.reset();
                    g.reset();
                }
            }
            Self::StereoPair { mid, side, width } => {
                mid.reset();
                side.reset();
                width.reset();
            }
            Self::Svf {
                in_delay,
                hz,
                q,
                db,
                fl,
                fr,
                ..
            } => {
                in_delay.reset();
                hz.reset();
                q.reset();
                db.reset();
                for f in fl.iter_mut().chain(fr.iter_mut()) {
                    f.reset();
                }
            }
            Self::FormantSweep {
                in_delay,
                bands,
                svf_l,
                svf_r,
                stft_l,
                stft_r,
                ..
            } => {
                in_delay.reset();
                for (h, w, db) in bands {
                    h.reset();
                    w.reset();
                    db.reset();
                }
                for f in svf_l.iter_mut().chain(svf_r.iter_mut()) {
                    f.reset();
                }
                if let Some(s) = stft_l {
                    s.reset();
                }
                if let Some(s) = stft_r {
                    s.reset();
                }
            }
            Self::Comb {
                in_delay,
                delay_ms,
                depth,
                feedback,
                damping_hz,
                dl,
                dr,
                damp_l,
                damp_r,
                ..
            } => {
                in_delay.reset();
                delay_ms.reset();
                depth.reset();
                feedback.reset();
                damping_hz.reset();
                dl.reset();
                dr.reset();
                damp_l.reset();
                damp_r.reset();
            }
            Self::Bandshape {
                in_delay,
                filters_l,
                filters_r,
                rms_env,
                ..
            } => {
                in_delay.reset();
                for chain in filters_l.iter_mut().chain(filters_r.iter_mut()) {
                    for f in chain {
                        f.reset();
                    }
                }
                rms_env.fill(1e-4);
            }
            Self::SplitDrive {
                in_delay,
                drive,
                gain,
                xover_l,
                xover_r,
                os_l,
                os_r,
                dc_l,
                dc_r,
                ..
            } => {
                in_delay.reset();
                for b in 0..3 {
                    drive[b].reset();
                    gain[b].reset();
                    os_l[b].reset();
                    os_r[b].reset();
                }
                xover_l.reset();
                xover_r.reset();
                dc_l.reset();
                dc_r.reset();
            }
            Self::Saturate {
                in_delay,
                drive_db,
                trim_db,
                os_l,
                os_r,
                dc_l,
                dc_r,
                ..
            } => {
                in_delay.reset();
                drive_db.reset();
                trim_db.reset();
                os_l.reset();
                os_r.reset();
                dc_l.reset();
                dc_r.reset();
            }
            Self::Width {
                in_delay,
                amount,
                hp_m,
                hp_s,
                env_m,
                env_s,
                ..
            } => {
                in_delay.reset();
                amount.reset();
                hp_m.reset();
                hp_s.reset();
                *env_m = 1e-6;
                *env_s = 1e-6;
            }
            Self::ModalBank {
                in_delay,
                freq,
                y1,
                y2,
                x1,
                x2,
                ..
            } => {
                in_delay.reset();
                freq.reset();
                y1.fill(0.0);
                y2.fill(0.0);
                *x1 = 0.0;
                *x2 = 0.0;
            }
        }
    }

    pub fn trigger_note(&mut self) {
        match self {
            Self::Osc {
                retrigger: true,
                init_phases,
                phases,
                sync_prev,
                ..
            } => {
                phases.copy_from_slice(init_phases);
                *sync_prev = 0.0;
            }
            Self::Adsr {
                stage,
                level,
                att_start_level,
                stage_pos,
                ..
            } => {
                *att_start_level = *level;
                *stage = 1;
                *stage_pos = 0.0;
            }
            Self::Lfo {
                retrigger: true,
                note_phase_beats,
                note_phase_secs,
                ..
            } => {
                *note_phase_beats = 0.0;
                *note_phase_secs = 0.0;
            }
            _ => {}
        }
    }

    pub fn release_note(&mut self) {
        if let Self::Adsr {
            stage,
            level,
            rel_start_level,
            stage_pos,
            ..
        } = self
            && *stage != 0
            && *stage != 4
        {
            *stage = 4;
            *rel_start_level = *level;
            *stage_pos = 0.0;
        }
    }

    pub fn is_adsr_finished(&self) -> Option<bool> {
        if let Self::Adsr { stage, .. } = self {
            Some(*stage == 0)
        } else {
            None
        }
    }
}

impl ModularNodeRuntime {
    #[allow(clippy::too_many_arguments)]
    pub fn process(
        &mut self,
        bufs: &[SignalBuf],
        out: &mut SignalBuf,
        ctx: &ProcessContext<'_>,
        voice: &VoiceStateInfo<'_>,
        scratch_a: &mut Vec<f64>,
        scratch_b: &mut Vec<f64>,
        scratch_c: &mut Vec<f64>,
        scratch_d: &mut Vec<f64>,
    ) {
        let n = ctx.block_len;
        let sr = ctx.sample_rate as f64;
        out.ensure_len(n);
        if scratch_a.len() < n {
            scratch_a.resize(n, 0.0);
            scratch_b.resize(n, 0.0);
            scratch_c.resize(n, 0.0);
            scratch_d.resize(n, 0.0);
        }

        match self {
            Self::Pitch {
                semitone_offset,
                mod_in,
                mod_semitones,
            } => {
                out.is_stereo = false;
                let offset_ratio = 2.0_f64.powf(*semitone_offset / 12.0);
                let gliding = voice.glide_coeff > 0.0
                    && (voice.glide_start_log_hz - voice.glide_target_log_hz).abs() > 1e-12;
                let mut cur_log_hz = voice.glide_start_log_hz;
                let static_base_hz = voice.target_freq_hz * offset_ratio;

                if let Some((idx, delay)) = mod_in {
                    let src = &bufs[*idx];
                    for i in 0..n {
                        let base_hz = if gliding {
                            let hz = cur_log_hz.exp() * offset_ratio;
                            cur_log_hz = voice.glide_target_log_hz
                                + voice.glide_coeff * (cur_log_hz - voice.glide_target_log_hz);
                            hz
                        } else {
                            static_base_hz
                        };
                        let m = if src.is_stereo {
                            0.5 * (src.left[i] + src.right[i])
                        } else {
                            src.left[i]
                        };
                        let (dm, _) = delay.push_pop(m, 0.0);
                        let bend_semi = if let Some(nb) = voice.bend {
                            let age_sec = ((voice.note_age_samples + i as u64) as f64) / sr;
                            let age_beats = if nb.unit == NoteBendTimeUnit::Beats {
                                let f = (ctx.musical_start_frame + i as i64).max(0) as u64;
                                (ctx.tempo_map.frame_to_beat(f, ctx.sample_rate)
                                    - voice.note_start_beat)
                                    .max(0.0)
                            } else {
                                0.0
                            };
                            nb.eval_at(age_sec, age_beats) / 100.0
                        } else {
                            0.0
                        };
                        out.left[i] = (base_hz
                            * 2.0_f64.powf((dm * *mod_semitones + bend_semi) / 12.0))
                        .clamp(1.0, 0.49 * sr);
                    }
                } else if let Some(nb) = voice.bend {
                    for (i, slot) in out.left.iter_mut().enumerate().take(n) {
                        let base_hz = if gliding {
                            let hz = cur_log_hz.exp() * offset_ratio;
                            cur_log_hz = voice.glide_target_log_hz
                                + voice.glide_coeff * (cur_log_hz - voice.glide_target_log_hz);
                            hz
                        } else {
                            static_base_hz
                        };
                        let age_sec = ((voice.note_age_samples + i as u64) as f64) / sr;
                        let age_beats = if nb.unit == NoteBendTimeUnit::Beats {
                            let f = (ctx.musical_start_frame + i as i64).max(0) as u64;
                            (ctx.tempo_map.frame_to_beat(f, ctx.sample_rate)
                                - voice.note_start_beat)
                                .max(0.0)
                        } else {
                            0.0
                        };
                        let bend_semi = nb.eval_at(age_sec, age_beats) / 100.0;
                        *slot = (base_hz * 2.0_f64.powf(bend_semi / 12.0)).clamp(1.0, 0.49 * sr);
                    }
                } else if gliding {
                    for slot in out.left.iter_mut().take(n) {
                        let hz = cur_log_hz.exp() * offset_ratio;
                        cur_log_hz = voice.glide_target_log_hz
                            + voice.glide_coeff * (cur_log_hz - voice.glide_target_log_hz);
                        *slot = hz.clamp(1.0, 0.49 * sr);
                    }
                } else {
                    out.left[..n].fill(static_base_hz.clamp(1.0, 0.49 * sr));
                }
            }
            Self::Osc {
                wave,
                freq,
                pulse_width,
                sync_in,
                sync_prev,
                init_phases,
                phases,
                detune_factors,
                stereo_gains,
                motion,
                phase_clock,
                rng,
                pink_b,
                ..
            } => {
                freq.eval_mono(bufs, ctx, scratch_a);
                if let Some((end, last_hz)) = phase_clock
                    && n > 0
                {
                    // Advance through idle time in O(voices), not O(silent frames).
                    // A fresh slot runs from transport zero at its first pitch.
                    let gap = ctx.musical_start_frame.saturating_sub(*end).max(0);
                    if gap > 0 {
                        // Hold the last active tuning across an idle gap. On the
                        // first trigger there is no history, so use onset tuning.
                        if *last_hz == 0.
                            && let Some(m) = motion
                        {
                            m.update(ctx, 0, detune_factors, stereo_gains);
                        }
                        let hz = if *last_hz > 0. {
                            *last_hz
                        } else {
                            scratch_a[0]
                        };
                        for (phase, factor) in phases.iter_mut().zip(detune_factors.iter()) {
                            let step = (hz * factor / sr).clamp(0., 0.49);
                            *phase = (*phase + gap as f64 * step).rem_euclid(1.);
                        }
                    }
                    *end = ctx.musical_start_frame + n as i64;
                    *last_hz = scratch_a[n - 1];
                }
                let has_sync = if let Some((s_idx, s_delay)) = sync_in {
                    let src = &bufs[*s_idx];
                    for (i, dst) in scratch_c[..n].iter_mut().enumerate() {
                        let x = if src.is_stereo {
                            0.5 * (src.left[i] + src.right[i])
                        } else {
                            src.left[i]
                        };
                        let (dx, _) = s_delay.push_pop(x, 0.0);
                        *dst = dx;
                    }
                    true
                } else {
                    false
                };
                match wave {
                    OscWave::SuperSaw => {
                        out.is_stereo = true;
                        let nv = phases.len();
                        let norm = 1.0 / (nv as f64).sqrt();
                        for (i, &f0) in scratch_a[..n].iter().enumerate() {
                            if let Some(m) = motion {
                                m.update(ctx, i, detune_factors, stereo_gains);
                            }
                            let sync_frac = if has_sync {
                                let cur = scratch_c[i];
                                let trig = (*sync_prev <= 0.0 && cur > 0.0)
                                    .then(|| (cur / (cur - *sync_prev)).clamp(0.0, 1.0));
                                *sync_prev = cur;
                                trig
                            } else {
                                None
                            };
                            let mut sl = 0.0;
                            let mut sr_s = 0.0;
                            for v in 0..nv {
                                let dt = (f0 * detune_factors[v] / sr).clamp(0.0, 0.49);
                                if let Some(frac) = sync_frac {
                                    phases[v] = (init_phases[v] + frac * dt).rem_euclid(1.0);
                                }
                                let ph = phases[v];
                                let saw = (2.0 * ph - 1.0) - poly_blep(ph, dt);
                                phases[v] = (ph + dt).rem_euclid(1.0);
                                sl += saw * stereo_gains[v].0;
                                sr_s += saw * stereo_gains[v].1;
                            }
                            out.left[i] = sl * norm;
                            out.right[i] = sr_s * norm;
                        }
                    }
                    OscWave::SuperPulse => {
                        out.is_stereo = true;
                        pulse_width.eval_mono(bufs, ctx, scratch_b);
                        let nv = phases.len();
                        let norm = 1.0 / (nv as f64).sqrt();
                        for (i, &f0) in scratch_a[..n].iter().enumerate() {
                            if let Some(m) = motion {
                                m.update(ctx, i, detune_factors, stereo_gains);
                            }
                            let sync_frac = if has_sync {
                                let cur = scratch_c[i];
                                let trig = (*sync_prev <= 0.0 && cur > 0.0)
                                    .then(|| (cur / (cur - *sync_prev)).clamp(0.0, 1.0));
                                *sync_prev = cur;
                                trig
                            } else {
                                None
                            };
                            let pw = scratch_b[i].clamp(0.05, 0.95);
                            let dc = 2.0 * pw - 1.0;
                            let mut sl = 0.0;
                            let mut sr_s = 0.0;
                            for v in 0..nv {
                                let dt = (f0 * detune_factors[v] / sr).clamp(0.0, 0.49);
                                if let Some(frac) = sync_frac {
                                    phases[v] = (init_phases[v] + frac * dt).rem_euclid(1.0);
                                }
                                let ph = phases[v];
                                let raw = if ph < pw { 1.0 } else { -1.0 };
                                let b1 = poly_blep(ph, dt);
                                let b2 = poly_blep((ph + 1.0 - pw).rem_euclid(1.0), dt);
                                let sq = raw + b1 - b2 - dc;
                                phases[v] = (ph + dt).rem_euclid(1.0);
                                sl += sq * stereo_gains[v].0;
                                sr_s += sq * stereo_gains[v].1;
                            }
                            out.left[i] = sl * norm;
                            out.right[i] = sr_s * norm;
                        }
                    }
                    OscWave::Sine => {
                        out.is_stereo = false;
                        for (i, &freq) in scratch_a[..n].iter().enumerate() {
                            let dt = (freq / sr).clamp(0.0, 0.49);
                            if has_sync {
                                let cur = scratch_c[i];
                                if *sync_prev <= 0.0 && cur > 0.0 {
                                    let frac = (cur / (cur - *sync_prev)).clamp(0.0, 1.0);
                                    phases[0] = (init_phases[0] + frac * dt).rem_euclid(1.0);
                                }
                                *sync_prev = cur;
                            }
                            out.left[i] = (TAU * phases[0]).sin();
                            phases[0] = (phases[0] + dt).rem_euclid(1.0);
                        }
                    }
                    OscWave::Saw => {
                        out.is_stereo = false;
                        for (i, &freq) in scratch_a[..n].iter().enumerate() {
                            let dt = (freq / sr).clamp(0.0, 0.49);
                            if has_sync {
                                let cur = scratch_c[i];
                                if *sync_prev <= 0.0 && cur > 0.0 {
                                    let frac = (cur / (cur - *sync_prev)).clamp(0.0, 1.0);
                                    phases[0] = (init_phases[0] + frac * dt).rem_euclid(1.0);
                                }
                                *sync_prev = cur;
                            }
                            let ph = phases[0];
                            out.left[i] = (2.0 * ph - 1.0) - poly_blep(ph, dt);
                            phases[0] = (ph + dt).rem_euclid(1.0);
                        }
                    }
                    OscWave::Square => {
                        out.is_stereo = false;
                        pulse_width.eval_mono(bufs, ctx, scratch_b);
                        for i in 0..n {
                            let dt = (scratch_a[i] / sr).clamp(0.0, 0.49);
                            if has_sync {
                                let cur = scratch_c[i];
                                if *sync_prev <= 0.0 && cur > 0.0 {
                                    let frac = (cur / (cur - *sync_prev)).clamp(0.0, 1.0);
                                    phases[0] = (init_phases[0] + frac * dt).rem_euclid(1.0);
                                }
                                *sync_prev = cur;
                            }
                            let pw = scratch_b[i].clamp(0.05, 0.95);
                            let ph = phases[0];
                            let raw = if ph < pw { 1.0 } else { -1.0 };
                            let b1 = poly_blep(ph, dt);
                            let b2 = poly_blep((ph + 1.0 - pw).rem_euclid(1.0), dt);
                            let dc = 2.0 * pw - 1.0;
                            out.left[i] = raw + b1 - b2 - dc;
                            phases[0] = (ph + dt).rem_euclid(1.0);
                        }
                    }
                    OscWave::Tri => {
                        out.is_stereo = false;
                        for (i, &freq) in scratch_a[..n].iter().enumerate() {
                            let dt = (freq / sr).clamp(1e-6, 0.49);
                            if has_sync {
                                let cur = scratch_c[i];
                                if *sync_prev <= 0.0 && cur > 0.0 {
                                    let frac = (cur / (cur - *sync_prev)).clamp(0.0, 1.0);
                                    phases[0] = (init_phases[0] + frac * dt).rem_euclid(1.0);
                                }
                                *sync_prev = cur;
                            }
                            let ph = phases[0];
                            // PolyBLAMP triangle: exact unity amplitude at all frequencies/SRs,
                            // zero startup DC transient, C2 band-limited corners at ph=0.25 & 0.75.
                            let naive = if ph < 0.25 {
                                4.0 * ph
                            } else if ph < 0.75 {
                                2.0 - 4.0 * ph
                            } else {
                                4.0 * ph - 4.0
                            };
                            let tri = naive - 8.0 * poly_blamp((ph + 0.75).rem_euclid(1.0), dt)
                                + 8.0 * poly_blamp((ph + 0.25).rem_euclid(1.0), dt);
                            out.left[i] = tri.clamp(-1.0, 1.0);
                            phases[0] = (ph + dt).rem_euclid(1.0);
                        }
                    }
                    OscWave::WhiteNoise => {
                        out.is_stereo = false;
                        for slot in out.left.iter_mut().take(n) {
                            *slot = rng.random::<f64>() * 2.0 - 1.0;
                        }
                    }
                    OscWave::PinkNoise => {
                        out.is_stereo = false;
                        for slot in out.left.iter_mut().take(n) {
                            let w = rng.random::<f64>() * 2.0 - 1.0;
                            pink_b[0] = 0.99886 * pink_b[0] + w * 0.0555179;
                            pink_b[1] = 0.99332 * pink_b[1] + w * 0.0750759;
                            pink_b[2] = 0.96900 * pink_b[2] + w * 0.1538520;
                            pink_b[3] = 0.86650 * pink_b[3] + w * 0.3104856;
                            pink_b[4] = 0.55000 * pink_b[4] + w * 0.5329522;
                            pink_b[5] = -0.7616 * pink_b[5] - w * 0.0168980;
                            let p = pink_b[0]
                                + pink_b[1]
                                + pink_b[2]
                                + pink_b[3]
                                + pink_b[4]
                                + pink_b[5]
                                + pink_b[6]
                                + w * 0.5362;
                            pink_b[6] = w * 0.115926;
                            *slot = (p * 0.11).clamp(-1.0, 1.0);
                        }
                    }
                }
            }
            Self::FmOsc {
                freq,
                index,
                ratio,
                warp,
                drive,
                phase,
                mod_phase,
                oversample,
                os,
                ..
            } => {
                out.is_stereo = false;
                freq.eval_mono(bufs, ctx, scratch_a);
                index.eval_mono(bufs, ctx, scratch_b);
                ratio.eval_mono(bufs, ctx, scratch_c);
                warp.eval_mono(bufs, ctx, scratch_d);
                let drv = *drive;
                let os_f = (*oversample).max(1) as f64;
                for i in 0..n {
                    let df = scratch_a[i] / (sr * os_f);
                    let idx = scratch_b[i];
                    let rat = scratch_c[i];
                    let wrp = scratch_d[i];
                    let y = os.synthesize_sample(|| {
                        *phase = (*phase + df).rem_euclid(1.0);
                        *mod_phase = (*mod_phase + df * rat).rem_euclid(1.0);
                        let p = *phase;
                        let mp = *mod_phase;
                        let z = (TAU
                            * (p + idx
                                * (TAU * (mp + wrp * (TAU * (3.0 * p + 0.14)).sin())).sin()))
                        .sin();
                        (drv * z).tanh()
                    });
                    out.left[i] = y;
                }
            }
            Self::Adsr {
                attack_ms,
                decay_ms,
                sustain,
                release_ms,
                curve,
                held,
                stage,
                level,
                att_start_level,
                rel_start_level,
                stage_pos,
            } => {
                out.is_stereo = false;
                // Gate events split blocks. Latch ADS on (re)trigger and R on
                // release so later edits cannot jump an envelope already in flight.
                if n > 0 && *stage_pos == 0. && matches!(*stage, 1 | 4) {
                    let secs = ctx
                        .tempo_map
                        .frame_to_seconds(ctx.musical_start_frame.max(0) as u64, ctx.sample_rate);
                    let beat = ctx.tempo_map.seconds_to_beat(secs);
                    let frames = |p: &Param, min: f64| {
                        (p.eval_at(beat, secs, (min, 10_000.)) * 0.001 * sr).max(1.)
                    };
                    if *stage == 1 {
                        held[0] = frames(attack_ms, 0.);
                        held[1] = frames(decay_ms, 0.1);
                        held[2] = sustain.eval_at(beat, secs, (0., 1.));
                    } else {
                        held[3] = frames(release_ms, 0.1);
                    }
                }
                let [att_n, dec_n, sus, rel_n] = *held;
                let crv = curve.clamp(0.2, 5.0);
                for slot in out.left.iter_mut().take(n) {
                    match *stage {
                        1 => {
                            *stage_pos += 1.0;
                            let u = (*stage_pos / att_n).clamp(0.0, 1.0);
                            *level = *att_start_level + (1.0 - *att_start_level) * u.powf(crv);
                            if *stage_pos >= att_n {
                                *level = 1.0;
                                *stage = 2;
                                *stage_pos = 0.0;
                            }
                        }
                        2 => {
                            *stage_pos += 1.0;
                            let u = (*stage_pos / dec_n).clamp(0.0, 1.0);
                            *level = sus + (1.0 - sus) * (1.0 - u).powf(crv);
                            if *stage_pos >= dec_n {
                                *level = sus;
                                *stage = 3;
                            }
                        }
                        3 => {
                            *level = sus;
                        }
                        4 => {
                            *stage_pos += 1.0;
                            let u = (*stage_pos / rel_n).clamp(0.0, 1.0);
                            *level = *rel_start_level * (1.0 - u).powf(crv);
                            if *stage_pos >= rel_n {
                                *level = 0.0;
                                *stage = 0;
                            }
                        }
                        _ => {
                            *level = 0.0;
                        }
                    }
                    *slot = *level * voice.velocity;
                }
            }
            Self::EnvCurve { points, mode } => {
                out.is_stereo = false;
                for (i, slot) in out.left.iter_mut().enumerate().take(n) {
                    let pos = match mode {
                        EnvCurveMode::NoteTime => ((voice.note_age_samples + i as u64) as f64) / sr,
                        EnvCurveMode::BeatTime => {
                            let f = (ctx.musical_start_frame + i as i64).max(0) as u64;
                            ctx.tempo_map.frame_to_beat(f, ctx.sample_rate)
                        }
                    };
                    *slot = eval_breakpoints(points, pos);
                }
            }
            Self::Lfo {
                spec,
                retrigger,
                note_phase_beats,
                note_phase_secs,
            } => {
                out.is_stereo = false;
                if *retrigger {
                    let start_f = ctx.musical_start_frame.max(0) as u64;
                    let bpm = ctx
                        .tempo_map
                        .tempo_at_beat(ctx.tempo_map.frame_to_beat(start_f, ctx.sample_rate));
                    let db = bpm / (60.0 * sr);
                    let ds = 1.0 / sr;
                    for slot in out.left.iter_mut().take(n) {
                        *slot = spec.eval_offset(*note_phase_beats, *note_phase_secs);
                        *note_phase_beats += db;
                        *note_phase_secs += ds;
                    }
                } else {
                    for (i, slot) in out.left.iter_mut().enumerate().take(n) {
                        let f = (ctx.musical_start_frame + i as i64).max(0) as u64;
                        let secs = ctx.tempo_map.frame_to_seconds(f, ctx.sample_rate);
                        let beat = ctx.tempo_map.seconds_to_beat(secs);
                        *slot = spec.eval_offset(beat, secs);
                    }
                }
            }
            Self::Math {
                op,
                a,
                b,
                scale,
                offset,
                min,
                max,
            } => {
                let st_a = a.eval_stereo(bufs, ctx, scratch_a, scratch_b);
                let st_b = if let Some(bi) = b {
                    bi.eval_stereo(bufs, ctx, scratch_c, scratch_d)
                } else {
                    scratch_c[..n].fill(0.0);
                    scratch_d[..n].fill(0.0);
                    false
                };
                out.is_stereo = st_a || st_b;
                let apply = |va: f64, vb: f64| -> f64 {
                    match op {
                        MathOp::Add => va + vb,
                        MathOp::Sub => va - vb,
                        MathOp::Mul => va * vb,
                        MathOp::ScaleOffset => va * *scale + *offset,
                        MathOp::Clip => va.clamp(*min, *max),
                        MathOp::Abs => va.abs(),
                        MathOp::Tanh => (va * *scale).tanh(),
                    }
                };
                for i in 0..n {
                    out.left[i] = apply(scratch_a[i], scratch_c[i]);
                    if out.is_stereo {
                        out.right[i] = apply(scratch_b[i], scratch_d[i]);
                    }
                }
            }
            Self::Mix { inputs } => {
                let any_stereo = inputs.iter().any(|(idx, _, _)| bufs[*idx].is_stereo);
                out.is_stereo = any_stereo;
                out.left[..n].fill(0.0);
                if any_stereo {
                    out.right[..n].fill(0.0);
                }
                for (idx, delay, gain_in) in inputs.iter_mut() {
                    gain_in.eval_mono(bufs, ctx, scratch_a);
                    let src = &bufs[*idx];
                    for (i, &g) in scratch_a[..n].iter().enumerate() {
                        let sl = src.left[i];
                        let sr_s = if src.is_stereo { src.right[i] } else { sl };
                        let (dl, dr) = delay.push_pop(sl, sr_s);
                        out.left[i] += dl * g;
                        if any_stereo {
                            out.right[i] += dr * g;
                        }
                    }
                }
            }
            Self::StereoPair { mid, side, width } => {
                out.is_stereo = true;
                mid.eval_mono(bufs, ctx, scratch_a);
                side.eval_mono(bufs, ctx, scratch_b);
                width.eval_mono(bufs, ctx, scratch_c);
                for i in 0..n {
                    let m = scratch_a[i];
                    let s = scratch_b[i] * scratch_c[i];
                    out.left[i] = m + s;
                    out.right[i] = m - s;
                }
            }
            Self::Svf {
                input,
                in_delay,
                mode,
                hz,
                q,
                db,
                stages,
                fl,
                fr,
            } => {
                hz.eval_mono(bufs, ctx, scratch_a);
                q.eval_mono(bufs, ctx, scratch_b);
                db.eval_mono(bufs, ctx, scratch_c);
                let src = &bufs[*input];
                out.is_stereo = src.is_stereo;
                for i in 0..n {
                    let il = src.left[i];
                    let ir = if src.is_stereo { src.right[i] } else { il };
                    let (mut l, mut r) = in_delay.push_pop(il, ir);
                    let f = scratch_a[i];
                    let qv = scratch_b[i];
                    let dbv = scratch_c[i];
                    for s in 0..*stages {
                        fl[s].set_params(*mode, f, qv, dbv, sr);
                        l = fl[s].process(l);
                        if out.is_stereo {
                            fr[s].set_params(*mode, f, qv, dbv, sr);
                            r = fr[s].process(r);
                        }
                    }
                    out.left[i] = l;
                    if out.is_stereo {
                        out.right[i] = r;
                    }
                }
            }
            Self::FormantSweep {
                input,
                in_delay,
                mode,
                bands,
                svf_l,
                svf_r,
                stft_l,
                stft_r,
                b_hz,
                b_w,
                b_db,
                frame_bands,
            } => {
                let src = &bufs[*input];
                out.is_stereo = src.is_stereo;
                let nb = bands.len();
                for bi in 0..nb {
                    if b_hz[bi].len() < n {
                        b_hz[bi].resize(n, 0.0);
                        b_w[bi].resize(n, 0.0);
                        b_db[bi].resize(n, 0.0);
                    }
                    bands[bi].0.eval_mono(bufs, ctx, &mut b_hz[bi]);
                    bands[bi].1.eval_mono(bufs, ctx, &mut b_w[bi]);
                    bands[bi].2.eval_mono(bufs, ctx, &mut b_db[bi]);
                }

                match mode {
                    FormantMode::Svf => {
                        for i in 0..n {
                            let il = src.left[i];
                            let ir = if src.is_stereo { src.right[i] } else { il };
                            let (mut l, mut r) = in_delay.push_pop(il, ir);
                            for bi in 0..nb {
                                let w_oct = b_w[bi][i].clamp(0.05, 6.0);
                                let q =
                                    (1.0 / (2.0 * (0.5 * LN_2 * w_oct).sinh())).clamp(0.2, 24.0);
                                svf_l[bi].set_params(
                                    SvfMode::Bell,
                                    b_hz[bi][i],
                                    q,
                                    b_db[bi][i],
                                    sr,
                                );
                                l = svf_l[bi].process(l);
                                if out.is_stereo {
                                    svf_r[bi].set_params(
                                        SvfMode::Bell,
                                        b_hz[bi][i],
                                        q,
                                        b_db[bi][i],
                                        sr,
                                    );
                                    r = svf_r[bi].process(r);
                                }
                            }
                            out.left[i] = l;
                            if out.is_stereo {
                                out.right[i] = r;
                            }
                        }
                    }
                    FormantMode::Stft => {
                        let sl_ch = stft_l.as_mut().expect("stft_l");
                        let sr_ch = stft_r.as_mut().expect("stft_r");
                        for i in 0..n {
                            frame_bands.clear();
                            for bi in 0..nb {
                                frame_bands.push((b_hz[bi][i], b_w[bi][i], b_db[bi][i]));
                            }
                            let il = src.left[i];
                            let ir = if src.is_stereo { src.right[i] } else { il };
                            let (l, r) = in_delay.push_pop(il, ir);
                            out.left[i] = sl_ch.process_sample(l, sr, frame_bands);
                            if out.is_stereo {
                                out.right[i] = sr_ch.process_sample(r, sr, frame_bands);
                            }
                        }
                    }
                }
            }
            Self::Comb {
                input,
                in_delay,
                delay_ms,
                depth,
                feedback,
                damping_hz,
                stereo_detune,
                max_delay_ms,
                dl,
                dr,
                damp_l,
                damp_r,
            } => {
                out.is_stereo = true;
                delay_ms.eval_mono(bufs, ctx, scratch_a);
                depth.eval_mono(bufs, ctx, scratch_b);
                feedback.eval_mono(bufs, ctx, scratch_c);
                damping_hz.eval_mono(bufs, ctx, scratch_d);
                let src = &bufs[*input];
                let q = std::f64::consts::FRAC_1_SQRT_2;
                let max_d = (*max_delay_ms * sr * 0.001).max(2.0);
                for i in 0..n {
                    let il = src.left[i];
                    let ir = if src.is_stereo { src.right[i] } else { il };
                    let (l, r) = in_delay.push_pop(il, ir);

                    let d_l = (scratch_a[i] * sr * 0.001).clamp(1.0, max_d);
                    let d_r =
                        (scratch_a[i] * (1.0 + *stereo_detune) * sr * 0.001).clamp(1.0, max_d);
                    let tap_l = dl.read_cubic(d_l);
                    let tap_r = dr.read_cubic(d_r);

                    let damp_hz = scratch_d[i];
                    let (fb_l, fb_r) = if damp_hz < 19_500.0 {
                        damp_l.set_params(SvfMode::Lp, damp_hz, q, 0.0, sr);
                        damp_r.set_params(SvfMode::Lp, damp_hz, q, 0.0, sr);
                        (damp_l.process(tap_l), damp_r.process(tap_r))
                    } else {
                        (tap_l, tap_r)
                    };

                    let fb = scratch_c[i];
                    dl.push(l + fb_l * fb);
                    dr.push(r + fb_r * fb);

                    let dep = scratch_b[i];
                    out.left[i] = l + dep * tap_l;
                    out.right[i] = r + dep * tap_r;
                }
            }
            Self::Bandshape {
                input,
                in_delay,
                bands,
                filters_l,
                filters_r,
                rms_env,
            } => {
                let src = &bufs[*input];
                out.is_stereo = src.is_stereo;
                let a_env = (-1.0 / (sr * 0.050)).exp();
                for i in 0..n {
                    let il = src.left[i];
                    let ir = if src.is_stereo { src.right[i] } else { il };
                    let (l, r) = in_delay.push_pop(il, ir);
                    let mut acc_l = 0.0;
                    let mut acc_r = 0.0;
                    for bi in 0..bands.len() {
                        let mut bl = l;
                        let mut br = r;
                        for f in &mut filters_l[bi] {
                            bl = f.process(bl);
                        }
                        if out.is_stereo {
                            for f in &mut filters_r[bi] {
                                br = f.process(br);
                            }
                        } else {
                            br = bl;
                        }
                        let p = 0.5 * (bl * bl + br * br);
                        rms_env[bi] = a_env * rms_env[bi] + (1.0 - a_env) * p;
                        let norm = (rms_env[bi].sqrt() + 1e-4).max(1e-4);
                        let g = bands[bi].amp / norm;
                        acc_l += bl * g;
                        acc_r += br * g;
                    }
                    out.left[i] = acc_l;
                    if out.is_stereo {
                        out.right[i] = acc_r;
                    }
                }
            }
            Self::SplitDrive {
                input,
                in_delay,
                drive,
                gain,
                mode,
                xover_l,
                xover_r,
                os_l,
                os_r,
                dc_l,
                dc_r,
                d_vals,
                g_vals,
            } => {
                let src = &bufs[*input];
                out.is_stereo = src.is_stereo;
                for b in 0..3 {
                    if d_vals[b].len() < n {
                        d_vals[b].resize(n, 0.0);
                        g_vals[b].resize(n, 0.0);
                    }
                    drive[b].eval_mono(bufs, ctx, &mut d_vals[b]);
                    gain[b].eval_mono(bufs, ctx, &mut g_vals[b]);
                }
                let m = *mode;
                let need_dc = matches!(m, SaturateMode::Tube);
                for i in 0..n {
                    let il = src.left[i];
                    let ir = if src.is_stereo { src.right[i] } else { il };
                    let (l, r) = in_delay.push_pop(il, ir);
                    let (ll, ml, hl) = xover_l.split(l);
                    let bl = [ll, ml, hl];
                    let mut ol = 0.0;
                    for b in 0..3 {
                        let k = d_vals[b][i].max(1e-5);
                        let inv_k = 1.0 / k;
                        ol += g_vals[b][i]
                            * os_l[b].process_sample(bl[b], |s| waveshape(s * k, m) * inv_k);
                    }
                    if need_dc {
                        ol = dc_l.process(ol);
                    }
                    out.left[i] = ol;

                    if out.is_stereo {
                        let (lr, mr, hr) = xover_r.split(r);
                        let br = [lr, mr, hr];
                        let mut or = 0.0;
                        for b in 0..3 {
                            let k = d_vals[b][i].max(1e-5);
                            let inv_k = 1.0 / k;
                            or += g_vals[b][i]
                                * os_r[b].process_sample(br[b], |s| waveshape(s * k, m) * inv_k);
                        }
                        if need_dc {
                            or = dc_r.process(or);
                        }
                        out.right[i] = or;
                    }
                }
            }
            Self::Saturate {
                input,
                in_delay,
                drive_db,
                trim_db,
                mode,
                os_l,
                os_r,
                dc_l,
                dc_r,
            } => {
                let src = &bufs[*input];
                out.is_stereo = src.is_stereo;
                drive_db.eval_mono(bufs, ctx, scratch_a);
                trim_db.eval_mono(bufs, ctx, scratch_b);
                let m = *mode;
                let need_dc = matches!(m, SaturateMode::Tube);
                for i in 0..n {
                    let drv = db_to_amp(scratch_a[i]);
                    let trm = db_to_amp(scratch_b[i]);
                    let il = src.left[i];
                    let ir = if src.is_stereo { src.right[i] } else { il };
                    let (l, r) = in_delay.push_pop(il, ir);
                    let mut ol = os_l.process_sample(l, |s| waveshape(s * drv, m)) * trm;
                    if need_dc {
                        ol = dc_l.process(ol);
                    }
                    out.left[i] = ol;
                    if out.is_stereo {
                        let mut or = os_r.process_sample(r, |s| waveshape(s * drv, m)) * trm;
                        if need_dc {
                            or = dc_r.process(or);
                        }
                        out.right[i] = or;
                    }
                }
            }
            Self::Width {
                input,
                in_delay,
                amount,
                rms_match,
                hp_m,
                hp_s,
                env_m,
                env_s,
            } => {
                out.is_stereo = true;
                amount.eval_mono(bufs, ctx, scratch_a);
                let src = &bufs[*input];
                let a_env = (-1.0 / (sr * 0.050)).exp();
                for (i, &amt) in scratch_a[..n].iter().enumerate() {
                    let il = src.left[i];
                    let ir = if src.is_stereo { src.right[i] } else { il };
                    let (l, r) = in_delay.push_pop(il, ir);
                    let m = 0.5 * (l + r);
                    let s_hp = hp_s.process(0.5 * (l - r));
                    let s_scaled = if *rms_match {
                        let m_hp = hp_m.process(m);
                        *env_m = a_env * *env_m + (1.0 - a_env) * (m_hp * m_hp);
                        *env_s = a_env * *env_s + (1.0 - a_env) * (s_hp * s_hp);
                        let rms_m = env_m.sqrt().max(1e-6);
                        let rms_s = env_s.sqrt().max(1e-6);
                        s_hp * (amt * (rms_m / rms_s).min(8.0))
                    } else {
                        s_hp * amt
                    };
                    out.left[i] = m + s_scaled;
                    out.right[i] = m - s_scaled;
                }
            }
            Self::ModalBank {
                input,
                in_delay,
                freq,
                modes,
                mode_rads,
                mode_gains,
                mode_pan_l,
                mode_pan_r,
                y1,
                y2,
                x1,
                x2,
            } => {
                out.is_stereo = true;
                freq.eval_mono(bufs, ctx, scratch_a);
                let src = &bufs[*input];
                let nm = modes.len();
                let inv_sr = 1.0 / sr;
                let norm = 1.0 / (nm as f64).sqrt().max(1.0);
                for (i, &f0) in scratch_a[..n].iter().enumerate() {
                    let il = src.left[i];
                    let ir = if src.is_stereo { src.right[i] } else { il };
                    let (l, r) = in_delay.push_pop(il, ir);
                    let x = 0.5 * (l + r);
                    let mut sl = 0.0;
                    let mut sr_s = 0.0;
                    for m_idx in 0..nm {
                        let fm = (f0 * modes[m_idx].ratio).clamp(20.0, 0.45 * sr);
                        let rad = mode_rads[m_idx];
                        let w = TAU * fm * inv_sr;
                        let a1 = 2.0 * rad * w.cos();
                        let a2 = rad * rad;
                        let g = mode_gains[m_idx];
                        let y =
                            flush_denormal(g * (x - rad * *x2) + a1 * y1[m_idx] - a2 * y2[m_idx]);
                        y2[m_idx] = y1[m_idx];
                        y1[m_idx] = y;
                        sl += y * mode_pan_l[m_idx];
                        sr_s += y * mode_pan_r[m_idx];
                    }
                    *x2 = *x1;
                    *x1 = x;
                    out.left[i] = sl * norm;
                    out.right[i] = sr_s * norm;
                }
            }
            Self::Velocity { curve, min, max } => {
                out.is_stereo = false;
                let shaped = voice.velocity.clamp(0.0, 1.0).powf(*curve);
                let val = *min + (*max - *min) * shaped;
                out.left[..n].fill(val);
            }
            Self::KeyTrack {
                root_midi,
                scale,
                offset,
            } => {
                out.is_stereo = false;
                let val = (((voice.key as f64) - *root_midi) / 12.0) * *scale + *offset;
                out.left[..n].fill(val);
            }
        }
    }
}
