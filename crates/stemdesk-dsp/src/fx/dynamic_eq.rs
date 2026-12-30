use stemdesk_schema::{
    AudioProcessor, DetectorMode, DynamicEqBandMode, DynamicEqBandSpec, ProcessContext,
    ProcessorTelemetry, StereoBlockMut, SvfMode,
};

use crate::dsp_core::{Oversampler, StereoIntDelay, TptSvf, flush_denormal};
use crate::fx::filter::{RmsStats, round2};
use crate::param::ParamEvaluator;

#[inline]
fn round3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

#[inline]
fn band_mode_to_svf(mode: DynamicEqBandMode) -> SvfMode {
    match mode {
        DynamicEqBandMode::Bell => SvfMode::Bell,
        DynamicEqBandMode::LowShelf => SvfMode::LowShelf,
        DynamicEqBandMode::HighShelf => SvfMode::HighShelf,
    }
}

#[inline]
fn detector_mode_to_svf(mode: DynamicEqBandMode) -> SvfMode {
    match mode {
        DynamicEqBandMode::Bell => SvfMode::Bp,
        DynamicEqBandMode::LowShelf => SvfMode::Lp,
        DynamicEqBandMode::HighShelf => SvfMode::Hp,
    }
}

struct DynamicBandRuntime {
    spec: DynamicEqBandSpec,
    det_svf: TptSvf,
    env: f64,
    aud_l: TptSvf,
    aud_r: TptSvf,
    ev_hz: ParamEvaluator,
    ev_q: ParamEvaluator,
    ev_gain: ParamEvaluator,
    ev_thresh: ParamEvaluator,
    ev_range: ParamEvaluator,
    ev_ratio: ParamEvaluator,
    ev_att: ParamEvaluator,
    ev_rel: ParamEvaluator,
    // Preallocated per-block scratch to avoid hot-path allocations
    hz_buf: Vec<f64>,
    q_buf: Vec<f64>,
    gain_buf: Vec<f64>,
    thresh_buf: Vec<f64>,
    range_buf: Vec<f64>,
    ratio_buf: Vec<f64>,
    att_buf: Vec<f64>,
    rel_buf: Vec<f64>,
    last_det_hz: f64,
    last_det_q: f64,
}

impl DynamicBandRuntime {
    fn new(spec: DynamicEqBandSpec, max_block_size: usize) -> Self {
        let mbs = max_block_size.max(1);
        Self {
            spec,
            det_svf: TptSvf::new(),
            env: 0.0,
            aud_l: TptSvf::new(),
            aud_r: TptSvf::new(),
            ev_hz: ParamEvaluator::new(mbs),
            ev_q: ParamEvaluator::new(mbs),
            ev_gain: ParamEvaluator::new(mbs),
            ev_thresh: ParamEvaluator::new(mbs),
            ev_range: ParamEvaluator::new(mbs),
            ev_ratio: ParamEvaluator::new(mbs),
            ev_att: ParamEvaluator::new(mbs),
            ev_rel: ParamEvaluator::new(mbs),
            hz_buf: vec![0.0; mbs],
            q_buf: vec![0.0; mbs],
            gain_buf: vec![0.0; mbs],
            thresh_buf: vec![0.0; mbs],
            range_buf: vec![0.0; mbs],
            ratio_buf: vec![0.0; mbs],
            att_buf: vec![0.0; mbs],
            rel_buf: vec![0.0; mbs],
            last_det_hz: f64::NAN,
            last_det_q: f64::NAN,
        }
    }

    fn reset(&mut self, max_block_size: usize) {
        self.det_svf.reset();
        self.env = 0.0;
        self.aud_l.reset();
        self.aud_r.reset();
        let mbs = max_block_size.max(1);
        self.ev_hz = ParamEvaluator::new(mbs);
        self.ev_q = ParamEvaluator::new(mbs);
        self.ev_gain = ParamEvaluator::new(mbs);
        self.ev_thresh = ParamEvaluator::new(mbs);
        self.ev_range = ParamEvaluator::new(mbs);
        self.ev_ratio = ParamEvaluator::new(mbs);
        self.ev_att = ParamEvaluator::new(mbs);
        self.ev_rel = ParamEvaluator::new(mbs);
        self.hz_buf.resize(mbs, 0.0);
        self.q_buf.resize(mbs, 0.0);
        self.gain_buf.resize(mbs, 0.0);
        self.thresh_buf.resize(mbs, 0.0);
        self.range_buf.resize(mbs, 0.0);
        self.ratio_buf.resize(mbs, 0.0);
        self.att_buf.resize(mbs, 0.0);
        self.rel_buf.resize(mbs, 0.0);
        self.last_det_hz = f64::NAN;
        self.last_det_q = f64::NAN;
    }

    fn eval_params(&mut self, ctx: &ProcessContext<'_>, max_hz: f64) {
        let n = ctx.block_len;
        if self.hz_buf.len() < n {
            self.hz_buf.resize(n, 0.0);
            self.q_buf.resize(n, 0.0);
            self.gain_buf.resize(n, 0.0);
            self.thresh_buf.resize(n, 0.0);
            self.range_buf.resize(n, 0.0);
            self.ratio_buf.resize(n, 0.0);
            self.att_buf.resize(n, 0.0);
            self.rel_buf.resize(n, 0.0);
        }
        let hz_b = self.ev_hz.eval_block(&self.spec.hz, ctx, (10.0, max_hz));
        let q_b = self.ev_q.eval_block(&self.spec.q, ctx, (0.1, 20.0));
        let g_b = self
            .ev_gain
            .eval_block(&self.spec.gain_db, ctx, (-24.0, 24.0));
        let th_b = self
            .ev_thresh
            .eval_block(&self.spec.threshold_db, ctx, (-80.0, 12.0));
        let rg_b = self
            .ev_range
            .eval_block(&self.spec.range_db, ctx, (-24.0, 24.0));
        let rt_b = self.ev_ratio.eval_block(&self.spec.ratio, ctx, (1.0, 20.0));
        let at_b = self
            .ev_att
            .eval_block(&self.spec.attack_ms, ctx, (0.5, 500.0));
        let rl_b = self
            .ev_rel
            .eval_block(&self.spec.release_ms, ctx, (5.0, 2000.0));

        for i in 0..n {
            self.hz_buf[i] = hz_b.at(i);
            self.q_buf[i] = q_b.at(i);
            self.gain_buf[i] = g_b.at(i);
            self.thresh_buf[i] = th_b.at(i);
            self.range_buf[i] = rg_b.at(i);
            self.ratio_buf[i] = rt_b.at(i);
            self.att_buf[i] = at_b.at(i);
            self.rel_buf[i] = rl_b.at(i);
        }
    }
}

/// Sidechainable Multi-Band Dynamic EQ (FabFilter Pro-Q style) with per-band frequency-selective
/// detection (`Bell`/`LowShelf`/`HighShelf`), soft-knee dynamic cut or boost, lookahead, and
/// optional 2x oversampled Nyquist decramping.
///
/// Exact PDC latency = `lookahead_samples + (if oversample == 2 { 15 } else { 0 })`.
pub struct DynamicEqFx {
    id: String,
    bands: Vec<DynamicBandRuntime>,
    detector: DetectorMode,
    lookahead_ms: f64,
    oversample: u8,
    sr: f64,
    look_delay: StereoIntDelay,
    os_l: Oversampler,
    os_r: Oversampler,
    // Telemetry
    stats: RmsStats,
    max_gr_db: f64,
    sum_gr_db: f64,
    active_frames: u64,
    total_frames: u64,
}

impl DynamicEqFx {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        id: String,
        specs: Vec<DynamicEqBandSpec>,
        detector: DetectorMode,
        lookahead_ms: f64,
        oversample: u8,
        sr: u32,
        max_block_size: usize,
    ) -> Self {
        let os_fac = if oversample == 2 { 2 } else { 1 };
        let bands = specs
            .into_iter()
            .filter(|b| !b.bypass)
            .map(|b| DynamicBandRuntime::new(b, max_block_size))
            .collect();
        let mut s = Self {
            id,
            bands,
            detector,
            lookahead_ms: lookahead_ms.clamp(0.0, 20.0),
            oversample: os_fac,
            sr: sr as f64,
            look_delay: StereoIntDelay::new(0),
            os_l: Oversampler::new(os_fac),
            os_r: Oversampler::new(os_fac),
            stats: RmsStats::default(),
            max_gr_db: 0.0,
            sum_gr_db: 0.0,
            active_frames: 0,
            total_frames: 0,
        };
        s.reset(sr, max_block_size);
        s
    }
}

impl AudioProcessor for DynamicEqFx {
    fn reset(&mut self, sample_rate: u32, max_block_size: usize) {
        self.sr = sample_rate as f64;
        let look_samples = ((self.lookahead_ms * self.sr) / 1000.0).round() as usize;
        self.look_delay = StereoIntDelay::new(look_samples);
        self.os_l.reset();
        self.os_r.reset();
        for b in &mut self.bands {
            b.reset(max_block_size);
        }
        self.reset_telemetry();
    }

    fn latency_samples(&self) -> usize {
        let os_lat = if self.oversample == 2 {
            self.os_l.latency_samples()
        } else {
            0
        };
        self.look_delay.len() + os_lat
    }

    fn process(&mut self, io: &mut StereoBlockMut<'_>, ctx: &ProcessContext<'_>) {
        let n = ctx.block_len;
        if n == 0 {
            return;
        }
        let sr = self.sr;
        let sr_audio = if self.oversample == 2 { 2.0 * sr } else { sr };
        let max_hz = (0.49 * sr).min(22_000.0);

        for b in &mut self.bands {
            b.eval_params(ctx, max_hz);
        }

        let detector = self.detector;
        let use_os = self.oversample == 2;
        let q_shelf_det = std::f64::consts::FRAC_1_SQRT_2;

        for i in 0..n {
            let in_l = io.left[i];
            let in_r = io.right[i];

            let (det_l, det_r) = if let Some(sc) = ctx.sidechain {
                (sc.left[i], sc.right[i])
            } else {
                (in_l, in_r)
            };
            let key_mono = 0.5 * (det_l + det_r);

            let (aud_l, aud_r) = self.look_delay.push_pop(in_l, in_r);
            self.stats.record_in(aud_l, aud_r);

            let mut total_cut_db = 0.0_f64;

            for b in &mut self.bands {
                let hz = b.hz_buf[i];
                let q = b.q_buf[i];
                let det_hz = b.spec.sc_hz.unwrap_or(hz).clamp(10.0, 0.49 * sr);
                let det_q = match b.spec.mode {
                    DynamicEqBandMode::Bell => b.spec.sc_q.unwrap_or(q).clamp(0.3, 12.0),
                    DynamicEqBandMode::LowShelf | DynamicEqBandMode::HighShelf => q_shelf_det,
                };
                if !b.last_det_hz.is_finite()
                    || (det_hz - b.last_det_hz).abs() > 1e-6
                    || (det_q - b.last_det_q).abs() > 1e-6
                {
                    b.det_svf
                        .set_params(detector_mode_to_svf(b.spec.mode), det_hz, det_q, 0.0, sr);
                    b.last_det_hz = det_hz;
                    b.last_det_q = det_q;
                }

                let det_band = b.det_svf.process(key_mono);
                let att_s = (b.att_buf[i] * 0.001).max(1e-4);
                let rel_s = (b.rel_buf[i] * 0.001).max(1e-4);
                let a_att = (-1.0 / (sr * att_s)).exp();
                let a_rel = (-1.0 / (sr * rel_s)).exp();

                let level = match detector {
                    DetectorMode::Peak => {
                        let raw = det_band.abs();
                        let c = if raw > b.env { a_att } else { a_rel };
                        b.env = flush_denormal(c * b.env + (1.0 - c) * raw);
                        b.env
                    }
                    DetectorMode::Rms => {
                        let sq = det_band * det_band;
                        let c = if sq > b.env { a_att } else { a_rel };
                        b.env = flush_denormal(c * b.env + (1.0 - c) * sq);
                        b.env.sqrt()
                    }
                };

                let env_db = 20.0 * (level + 1e-10).log10();
                let diff = env_db - b.thresh_buf[i];
                let knee = b.spec.knee_db.clamp(0.0, 24.0);
                let half_knee = 0.5 * knee;
                let over_db = if knee <= 1e-6 {
                    diff.max(0.0)
                } else if diff <= -half_knee {
                    0.0
                } else if diff >= half_knee {
                    diff
                } else {
                    let x = diff + half_knee;
                    x * x / (2.0 * knee)
                };

                let slope = 1.0 - 1.0 / b.ratio_buf[i].max(1.0);
                let excursion = over_db * slope;
                let range_db = b.range_buf[i];
                let dyn_db = if range_db < 0.0 {
                    -excursion.min(-range_db)
                } else if range_db > 0.0 {
                    excursion.min(range_db)
                } else {
                    0.0
                };
                if dyn_db < 0.0 {
                    total_cut_db += -dyn_db;
                }

                let total_db = (b.gain_buf[i] + dyn_db).clamp(-36.0, 36.0);
                let svf_mode = band_mode_to_svf(b.spec.mode);
                b.aud_l.set_params(svf_mode, hz, q, total_db, sr_audio);
                b.aud_r.set_params(svf_mode, hz, q, total_db, sr_audio);
            }

            let (ol, or) = if use_os {
                let bands = &mut self.bands;
                let l = self.os_l.process_sample(aud_l, |mut s| {
                    for b in bands.iter_mut() {
                        s = b.aud_l.process(s);
                    }
                    s
                });
                let r = self.os_r.process_sample(aud_r, |mut s| {
                    for b in bands.iter_mut() {
                        s = b.aud_r.process(s);
                    }
                    s
                });
                (l, r)
            } else {
                let mut l = aud_l;
                let mut r = aud_r;
                for b in &mut self.bands {
                    l = b.aud_l.process(l);
                    r = b.aud_r.process(r);
                }
                (l, r)
            };

            io.left[i] = ol;
            io.right[i] = or;
            self.stats.record_out(ol, or);

            if total_cut_db > self.max_gr_db {
                self.max_gr_db = total_cut_db;
            }
            self.sum_gr_db += total_cut_db;
            if total_cut_db > 0.1 {
                self.active_frames += 1;
            }
            self.total_frames += 1;
        }
    }

    fn reset_telemetry(&mut self) {
        self.stats.reset();
        self.max_gr_db = 0.0;
        self.sum_gr_db = 0.0;
        self.active_frames = 0;
        self.total_frames = 0;
    }

    fn telemetry(&self) -> ProcessorTelemetry {
        let (in_rms, out_rms) = self.stats.finalize();
        let (avg_gr, active) = if self.total_frames > 0 {
            let tf = self.total_frames as f64;
            (
                Some(round2(self.sum_gr_db / tf)),
                Some(round3((self.active_frames as f64) / tf)),
            )
        } else {
            (Some(0.0), Some(0.0))
        };
        ProcessorTelemetry {
            fx_id: self.id.clone(),
            fx_type: "dynamic_eq".into(),
            latency_samples: self.latency_samples(),
            max_gr_db: Some(round2(self.max_gr_db)),
            avg_gr_db: avg_gr,
            active_ratio: active,
            input_rms_dbfs: in_rms,
            output_rms_dbfs: out_rms,
            ..Default::default()
        }
    }
}
