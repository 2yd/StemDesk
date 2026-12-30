use stemdesk_schema::{
    AudioProcessor, Param, ProcessContext, ProcessorTelemetry, SaturateMode, StereoBlockMut,
    SvfMode, db_to_amp,
};

use crate::dsp_core::{DcBlocker, Lr4Crossover3, Oversampler, TptSvf, waveshape};
use crate::fx::filter::RmsStats;
use crate::param::ParamEvaluator;

pub struct SaturateFx {
    id: String,
    drive: Param,
    trim: Param,
    mode: SaturateMode,
    oversample: u8,
    os_l: Oversampler,
    os_r: Oversampler,
    dc_l: DcBlocker,
    dc_r: DcBlocker,
    ev_drive: ParamEvaluator,
    ev_trim: ParamEvaluator,
    stats: RmsStats,
}

impl SaturateFx {
    pub fn new(
        id: String,
        drive: Param,
        trim: Param,
        mode: SaturateMode,
        oversample: u8,
        sr: u32,
        max_block_size: usize,
    ) -> Self {
        Self {
            id,
            drive,
            trim,
            mode,
            oversample,
            os_l: Oversampler::new(oversample),
            os_r: Oversampler::new(oversample),
            dc_l: DcBlocker::new(5.0, sr as f64),
            dc_r: DcBlocker::new(5.0, sr as f64),
            ev_drive: ParamEvaluator::new(max_block_size),
            ev_trim: ParamEvaluator::new(max_block_size),
            stats: RmsStats::default(),
        }
    }
}

impl AudioProcessor for SaturateFx {
    fn reset(&mut self, sample_rate: u32, max_block_size: usize) {
        self.os_l.reset();
        self.os_r.reset();
        self.dc_l = DcBlocker::new(5.0, sample_rate as f64);
        self.dc_r = DcBlocker::new(5.0, sample_rate as f64);
        self.ev_drive = ParamEvaluator::new(max_block_size);
        self.ev_trim = ParamEvaluator::new(max_block_size);
        self.stats.reset();
    }

    fn latency_samples(&self) -> usize {
        self.os_l.latency_samples()
    }

    fn process(&mut self, io: &mut StereoBlockMut<'_>, ctx: &ProcessContext<'_>) {
        let n = ctx.block_len;
        let drv_b = self.ev_drive.eval_block(&self.drive, ctx, (-24.0, 36.0));
        let trm_b = self.ev_trim.eval_block(&self.trim, ctx, (-96.0, 24.0));
        let mode = self.mode;
        let need_dc = matches!(mode, SaturateMode::Tube);

        for i in 0..n {
            let drv = db_to_amp(drv_b.at(i));
            let trm = db_to_amp(trm_b.at(i));
            let il = io.left[i];
            let ir = io.right[i];
            self.stats.record_in(il, ir);

            let mut ol = self.os_l.process_sample(il, |s| waveshape(s * drv, mode)) * trm;
            let mut or = self.os_r.process_sample(ir, |s| waveshape(s * drv, mode)) * trm;
            if need_dc {
                ol = self.dc_l.process(ol);
                or = self.dc_r.process(or);
            }

            io.left[i] = ol;
            io.right[i] = or;
            self.stats.record_out(ol, or);
        }
    }

    fn reset_telemetry(&mut self) {
        self.stats.reset();
    }

    fn telemetry(&self) -> ProcessorTelemetry {
        let (in_rms, out_rms) = self.stats.finalize();
        let _ = self.oversample;
        ProcessorTelemetry {
            fx_id: self.id.clone(),
            fx_type: "saturate".into(),
            latency_samples: self.latency_samples(),
            input_rms_dbfs: in_rms,
            output_rms_dbfs: out_rms,
            ..Default::default()
        }
    }
}

/// Phase-coherent 3-band LR4 crossover + per-band 1x/2x/4x oversampled waveshaper
/// (upgrading `neuro.py:split_drive`).
pub struct MultibandDriveFx {
    id: String,
    low_hz: f64,
    high_hz: f64,
    drive: [Param; 3],
    gain: [Param; 3],
    mode: SaturateMode,
    xover_l: Lr4Crossover3,
    xover_r: Lr4Crossover3,
    os_l: [Oversampler; 3],
    os_r: [Oversampler; 3],
    dc_l: DcBlocker,
    dc_r: DcBlocker,
    ev_drv: [ParamEvaluator; 3],
    ev_gain: [ParamEvaluator; 3],
    stats: RmsStats,
}

impl MultibandDriveFx {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        id: String,
        low_hz: f64,
        high_hz: f64,
        drive: [Param; 3],
        gain: [Param; 3],
        mode: SaturateMode,
        oversample: u8,
        sr: u32,
        max_block_size: usize,
    ) -> Self {
        Self {
            id,
            low_hz,
            high_hz,
            drive,
            gain,
            mode,
            xover_l: Lr4Crossover3::new(low_hz, high_hz, sr as f64),
            xover_r: Lr4Crossover3::new(low_hz, high_hz, sr as f64),
            os_l: [
                Oversampler::new(oversample),
                Oversampler::new(oversample),
                Oversampler::new(oversample),
            ],
            os_r: [
                Oversampler::new(oversample),
                Oversampler::new(oversample),
                Oversampler::new(oversample),
            ],
            dc_l: DcBlocker::new(5.0, sr as f64),
            dc_r: DcBlocker::new(5.0, sr as f64),
            ev_drv: [
                ParamEvaluator::new(max_block_size),
                ParamEvaluator::new(max_block_size),
                ParamEvaluator::new(max_block_size),
            ],
            ev_gain: [
                ParamEvaluator::new(max_block_size),
                ParamEvaluator::new(max_block_size),
                ParamEvaluator::new(max_block_size),
            ],
            stats: RmsStats::default(),
        }
    }
}

impl AudioProcessor for MultibandDriveFx {
    fn reset(&mut self, sample_rate: u32, max_block_size: usize) {
        self.xover_l
            .set_freqs(self.low_hz, self.high_hz, sample_rate as f64);
        self.xover_r
            .set_freqs(self.low_hz, self.high_hz, sample_rate as f64);
        self.xover_l.reset();
        self.xover_r.reset();
        for b in 0..3 {
            self.os_l[b].reset();
            self.os_r[b].reset();
            self.ev_drv[b] = ParamEvaluator::new(max_block_size);
            self.ev_gain[b] = ParamEvaluator::new(max_block_size);
        }
        self.dc_l = DcBlocker::new(5.0, sample_rate as f64);
        self.dc_r = DcBlocker::new(5.0, sample_rate as f64);
        self.stats.reset();
    }

    fn latency_samples(&self) -> usize {
        self.os_l[0].latency_samples()
    }

    fn process(&mut self, io: &mut StereoBlockMut<'_>, ctx: &ProcessContext<'_>) {
        let n = ctx.block_len;
        let mode = self.mode;
        let need_dc = matches!(mode, SaturateMode::Tube);

        let [ev_d0, ev_d1, ev_d2] = &mut self.ev_drv;
        let [ev_g0, ev_g1, ev_g2] = &mut self.ev_gain;
        let d0 = ev_d0.eval_block(&self.drive[0], ctx, (0.01, 64.0));
        let d1 = ev_d1.eval_block(&self.drive[1], ctx, (0.01, 64.0));
        let d2 = ev_d2.eval_block(&self.drive[2], ctx, (0.01, 64.0));
        let g0 = ev_g0.eval_block(&self.gain[0], ctx, (0.0, 8.0));
        let g1 = ev_g1.eval_block(&self.gain[1], ctx, (0.0, 8.0));
        let g2 = ev_g2.eval_block(&self.gain[2], ctx, (0.0, 8.0));

        for i in 0..n {
            let il = io.left[i];
            let ir = io.right[i];
            self.stats.record_in(il, ir);

            let (lo_l, mid_l, hi_l) = self.xover_l.split(il);
            let (lo_r, mid_r, hi_r) = self.xover_r.split(ir);

            let drvs = [d0.at(i), d1.at(i), d2.at(i)];
            let gains = [g0.at(i), g1.at(i), g2.at(i)];
            let bands_l = [lo_l, mid_l, hi_l];
            let bands_r = [lo_r, mid_r, hi_r];

            let mut ol = 0.0;
            let mut or = 0.0;
            for b in 0..3 {
                let k = drvs[b].max(1e-5);
                let inv_k = 1.0 / k;
                let sl =
                    self.os_l[b].process_sample(bands_l[b], |s| waveshape(s * k, mode) * inv_k);
                let sr =
                    self.os_r[b].process_sample(bands_r[b], |s| waveshape(s * k, mode) * inv_k);
                ol += gains[b] * sl;
                or += gains[b] * sr;
            }
            if need_dc {
                ol = self.dc_l.process(ol);
                or = self.dc_r.process(or);
            }

            io.left[i] = ol;
            io.right[i] = or;
            self.stats.record_out(ol, or);
        }
    }

    fn reset_telemetry(&mut self) {
        self.stats.reset();
    }

    fn telemetry(&self) -> ProcessorTelemetry {
        let (in_rms, out_rms) = self.stats.finalize();
        ProcessorTelemetry {
            fx_id: self.id.clone(),
            fx_type: "multiband_drive".into(),
            latency_samples: self.latency_samples(),
            input_rms_dbfs: in_rms,
            output_rms_dbfs: out_rms,
            ..Default::default()
        }
    }
}

/// Bit-depth quantizer + zero-order-hold sample-rate reducer for chiptune / speedcore crunch.
pub struct BitcrushFx {
    id: String,
    bits: Param,
    rate_hz: Param,
    sr: f64,
    phase: f64,
    hold_l: f64,
    hold_r: f64,
    ev_bits: ParamEvaluator,
    ev_rate: ParamEvaluator,
    stats: RmsStats,
}

impl BitcrushFx {
    pub fn new(id: String, bits: Param, rate_hz: Param, sr: u32, max_block_size: usize) -> Self {
        Self {
            id,
            bits,
            rate_hz,
            sr: sr as f64,
            phase: 1.0,
            hold_l: 0.0,
            hold_r: 0.0,
            ev_bits: ParamEvaluator::new(max_block_size),
            ev_rate: ParamEvaluator::new(max_block_size),
            stats: RmsStats::default(),
        }
    }
}

impl AudioProcessor for BitcrushFx {
    fn reset(&mut self, sample_rate: u32, max_block_size: usize) {
        self.sr = sample_rate as f64;
        self.phase = 1.0;
        self.hold_l = 0.0;
        self.hold_r = 0.0;
        self.ev_bits = ParamEvaluator::new(max_block_size);
        self.ev_rate = ParamEvaluator::new(max_block_size);
        self.stats.reset();
    }

    fn latency_samples(&self) -> usize {
        0
    }

    fn process(&mut self, io: &mut StereoBlockMut<'_>, ctx: &ProcessContext<'_>) {
        let n = ctx.block_len;
        let bits_b = self.ev_bits.eval_block(&self.bits, ctx, (1.0, 24.0));
        let rate_b = self
            .ev_rate
            .eval_block(&self.rate_hz, ctx, (200.0, self.sr));

        for i in 0..n {
            let il = io.left[i];
            let ir = io.right[i];
            self.stats.record_in(il, ir);

            let rate = rate_b.at(i).clamp(200.0, self.sr);
            self.phase += rate / self.sr;
            if self.phase >= 1.0 {
                self.phase -= self.phase.floor();
                let b = bits_b.at(i).clamp(1.0, 24.0);
                if b < 23.5 {
                    let levels = 2.0_f64.powf(b - 1.0);
                    self.hold_l = (il * levels).round() / levels;
                    self.hold_r = (ir * levels).round() / levels;
                } else {
                    self.hold_l = il;
                    self.hold_r = ir;
                }
            }

            io.left[i] = self.hold_l;
            io.right[i] = self.hold_r;
            self.stats.record_out(self.hold_l, self.hold_r);
        }
    }

    fn reset_telemetry(&mut self) {
        self.stats.reset();
    }

    fn telemetry(&self) -> ProcessorTelemetry {
        let (in_rms, out_rms) = self.stats.finalize();
        ProcessorTelemetry {
            fx_id: self.id.clone(),
            fx_type: "bitcrush".into(),
            latency_samples: 0,
            input_rms_dbfs: in_rms,
            output_rms_dbfs: out_rms,
            ..Default::default()
        }
    }
}

/// Adjustable-knee Studio Hard/Soft Clipper with oversampling, optional asymmetric even-harmonic
/// warmth, DC blocking, and smooth post-clip low-pass tone control (StandardCLIP / KClip style).
pub struct ClipperFx {
    id: String,
    ceiling_db: Param,
    drive_db: Param,
    knee_db: f64,
    asymmetry: f64,
    tone_hz: f64,
    oversample: u8,
    sr: f64,
    os_l: Oversampler,
    os_r: Oversampler,
    dc_l: DcBlocker,
    dc_r: DcBlocker,
    lp_l: TptSvf,
    lp_r: TptSvf,
    ev_ceil: ParamEvaluator,
    ev_drive: ParamEvaluator,
    stats: RmsStats,
}

impl ClipperFx {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        id: String,
        ceiling_db: Param,
        drive_db: Param,
        knee_db: f64,
        asymmetry: f64,
        tone_hz: f64,
        oversample: u8,
        sr: u32,
        max_block_size: usize,
    ) -> Self {
        let mut s = Self {
            id,
            ceiling_db,
            drive_db,
            knee_db: knee_db.clamp(0.0, 18.0),
            asymmetry: asymmetry.clamp(-0.5, 0.5),
            tone_hz: tone_hz.clamp(500.0, 22_000.0),
            oversample,
            sr: sr as f64,
            os_l: Oversampler::new(oversample),
            os_r: Oversampler::new(oversample),
            dc_l: DcBlocker::new(12.0, sr as f64),
            dc_r: DcBlocker::new(12.0, sr as f64),
            lp_l: TptSvf::new(),
            lp_r: TptSvf::new(),
            ev_ceil: ParamEvaluator::new(max_block_size),
            ev_drive: ParamEvaluator::new(max_block_size),
            stats: RmsStats::default(),
        };
        s.reset(sr, max_block_size);
        s
    }
}

#[inline]
fn soft_knee_clip(x: f64, ceil: f64, knee_ratio: f64) -> f64 {
    let ax = x.abs();
    if knee_ratio <= 1e-4 {
        return x.clamp(-ceil, ceil);
    }
    let start = ceil * (1.0 - knee_ratio);
    if ax <= start {
        x
    } else {
        let excess = (ax - start) / (ceil - start).max(1e-6);
        // Smooth asymptotic tanh knee above `start`, strictly bounded by `ceil`
        let y = start + (ceil - start) * excess.tanh();
        x.signum() * y
    }
}

/// Asymmetric soft-knee clipper with `f(0) = 0`, unity small-signal slope, and strict output
/// bounds `[-ceil, +ceil]` (zero DC step on silence and ceiling automation).
#[inline]
fn soft_knee_clip_asym(x: f64, ceil: f64, knee_ratio: f64, asym: f64) -> f64 {
    let bias = asym * ceil;
    let dc_offset = soft_knee_clip(bias, ceil, knee_ratio);
    let y = soft_knee_clip(x + bias, ceil, knee_ratio) - dc_offset;
    y.clamp(-ceil, ceil)
}

impl AudioProcessor for ClipperFx {
    fn reset(&mut self, sample_rate: u32, max_block_size: usize) {
        self.sr = sample_rate as f64;
        self.os_l.reset();
        self.os_r.reset();
        self.dc_l = DcBlocker::new(12.0, self.sr);
        self.dc_r = DcBlocker::new(12.0, self.sr);
        let q = std::f64::consts::FRAC_1_SQRT_2;
        self.lp_l.reset();
        self.lp_r.reset();
        self.lp_l
            .set_params(SvfMode::Lp, self.tone_hz, q, 0.0, self.sr);
        self.lp_r
            .set_params(SvfMode::Lp, self.tone_hz, q, 0.0, self.sr);
        self.ev_ceil = ParamEvaluator::new(max_block_size);
        self.ev_drive = ParamEvaluator::new(max_block_size);
        self.stats.reset();
    }

    fn latency_samples(&self) -> usize {
        self.os_l.latency_samples()
    }

    fn process(&mut self, io: &mut StereoBlockMut<'_>, ctx: &ProcessContext<'_>) {
        let n = ctx.block_len;
        let ceil_b = self.ev_ceil.eval_block(&self.ceiling_db, ctx, (-36.0, 0.0));
        let drv_b = self.ev_drive.eval_block(&self.drive_db, ctx, (-12.0, 36.0));
        let knee_ratio = (self.knee_db / 18.0).clamp(0.0, 0.85);
        let asym = self.asymmetry;
        let do_lp = self.tone_hz < 19_500.0;
        let do_dc = asym.abs() > 1e-4;

        for i in 0..n {
            let ceil = db_to_amp(ceil_b.at(i));
            let drv = db_to_amp(drv_b.at(i));
            let il = io.left[i];
            let ir = io.right[i];
            self.stats.record_in(il, ir);

            let mut ol = self
                .os_l
                .process_sample(il, |s| soft_knee_clip_asym(s * drv, ceil, knee_ratio, asym));
            let mut or = self
                .os_r
                .process_sample(ir, |s| soft_knee_clip_asym(s * drv, ceil, knee_ratio, asym));
            if do_dc {
                ol = self.dc_l.process(ol);
                or = self.dc_r.process(or);
            }
            if do_lp {
                ol = self.lp_l.process(ol);
                or = self.lp_r.process(or);
            }
            // Post-downsample 1x safety ceiling clamp eliminates oversampler Gibbs overshoot
            ol = ol.clamp(-ceil, ceil);
            or = or.clamp(-ceil, ceil);
            io.left[i] = ol;
            io.right[i] = or;
            self.stats.record_out(ol, or);
        }
    }

    fn reset_telemetry(&mut self) {
        self.stats.reset();
    }

    fn telemetry(&self) -> ProcessorTelemetry {
        let (in_rms, out_rms) = self.stats.finalize();
        let _ = self.oversample;
        ProcessorTelemetry {
            fx_id: self.id.clone(),
            fx_type: "clipper".into(),
            latency_samples: self.latency_samples(),
            input_rms_dbfs: in_rms,
            output_rms_dbfs: out_rms,
            ..Default::default()
        }
    }
}
