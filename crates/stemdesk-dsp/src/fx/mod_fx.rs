use std::f64::consts::TAU;

use stemdesk_schema::{
    AudioProcessor, Param, ProcessContext, ProcessorTelemetry, StereoBlockMut, SvfMode,
};

use crate::dsp_core::{FractionalDelayLine, TptSvf};
use crate::fx::filter::RmsStats;
use crate::param::ParamEvaluator;

/// 4-voice quadrature-LFO stereo BBD / Dimension-D style analog Chorus / Micro-Doubler.
/// Zero latency. Thickens leads and creates ultra-wide stereo risers without blurring transients.
pub struct ChorusFx {
    id: String,
    rate_hz: Param,
    depth_ms: Param,
    delay_ms: f64,
    feedback: Param,
    hp_hz: f64,
    lp_hz: f64,
    width: Param,
    sr: f64,
    dl: [FractionalDelayLine; 2],
    dr: [FractionalDelayLine; 2],
    hp_l: TptSvf,
    hp_r: TptSvf,
    lp_l: TptSvf,
    lp_r: TptSvf,
    phase: f64,
    fb_l: f64,
    fb_r: f64,
    ev_rate: ParamEvaluator,
    ev_depth: ParamEvaluator,
    ev_fb: ParamEvaluator,
    ev_width: ParamEvaluator,
    stats: RmsStats,
}

impl ChorusFx {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        id: String,
        rate_hz: Param,
        depth_ms: Param,
        delay_ms: f64,
        feedback: Param,
        hp_hz: f64,
        lp_hz: f64,
        width: Param,
        sr: u32,
        max_block_size: usize,
    ) -> Self {
        let max_samps = (((delay_ms + 30.0) * (sr as f64)) / 1000.0).ceil() as usize + 16;
        let mut s = Self {
            id,
            rate_hz,
            depth_ms,
            delay_ms: delay_ms.clamp(1.0, 40.0),
            feedback,
            hp_hz: hp_hz.clamp(20.0, 12_000.0),
            lp_hz: lp_hz.clamp(500.0, 22_000.0),
            width,
            sr: sr as f64,
            dl: [
                FractionalDelayLine::new(max_samps),
                FractionalDelayLine::new(max_samps),
            ],
            dr: [
                FractionalDelayLine::new(max_samps),
                FractionalDelayLine::new(max_samps),
            ],
            hp_l: TptSvf::new(),
            hp_r: TptSvf::new(),
            lp_l: TptSvf::new(),
            lp_r: TptSvf::new(),
            phase: 0.0,
            fb_l: 0.0,
            fb_r: 0.0,
            ev_rate: ParamEvaluator::new(max_block_size),
            ev_depth: ParamEvaluator::new(max_block_size),
            ev_fb: ParamEvaluator::new(max_block_size),
            ev_width: ParamEvaluator::new(max_block_size),
            stats: RmsStats::default(),
        };
        s.reset(sr, max_block_size);
        s
    }
}

impl AudioProcessor for ChorusFx {
    fn reset(&mut self, sample_rate: u32, max_block_size: usize) {
        self.sr = sample_rate as f64;
        let max_samps = (((self.delay_ms + 30.0) * self.sr) / 1000.0).ceil() as usize + 16;
        self.dl = [
            FractionalDelayLine::new(max_samps),
            FractionalDelayLine::new(max_samps),
        ];
        self.dr = [
            FractionalDelayLine::new(max_samps),
            FractionalDelayLine::new(max_samps),
        ];
        let q = std::f64::consts::FRAC_1_SQRT_2;
        self.hp_l.reset();
        self.hp_r.reset();
        self.lp_l.reset();
        self.lp_r.reset();
        self.hp_l
            .set_params(SvfMode::Hp, self.hp_hz, q, 0.0, self.sr);
        self.hp_r
            .set_params(SvfMode::Hp, self.hp_hz, q, 0.0, self.sr);
        self.lp_l
            .set_params(SvfMode::Lp, self.lp_hz, q, 0.0, self.sr);
        self.lp_r
            .set_params(SvfMode::Lp, self.lp_hz, q, 0.0, self.sr);
        self.phase = 0.0;
        self.fb_l = 0.0;
        self.fb_r = 0.0;
        self.ev_rate = ParamEvaluator::new(max_block_size);
        self.ev_depth = ParamEvaluator::new(max_block_size);
        self.ev_fb = ParamEvaluator::new(max_block_size);
        self.ev_width = ParamEvaluator::new(max_block_size);
        self.stats.reset();
    }

    fn latency_samples(&self) -> usize {
        0
    }

    fn process(&mut self, io: &mut StereoBlockMut<'_>, ctx: &ProcessContext<'_>) {
        let n = ctx.block_len;
        let rate_b = self.ev_rate.eval_block(&self.rate_hz, ctx, (0.05, 12.0));
        let depth_b = self.ev_depth.eval_block(&self.depth_ms, ctx, (0.0, 20.0));
        let fb_b = self.ev_fb.eval_block(&self.feedback, ctx, (-0.85, 0.85));
        let w_b = self.ev_width.eval_block(&self.width, ctx, (0.0, 2.5));

        let ms_to_s = self.sr * 0.001;

        for i in 0..n {
            let il = io.left[i];
            let ir = io.right[i];
            self.stats.record_in(il, ir);

            let rate = rate_b.at(i);
            let depth = depth_b.at(i);
            let fb = fb_b.at(i);
            let w = w_b.at(i);

            let p0 = self.phase * TAU;
            let lfo_l0 = p0.sin();
            let lfo_r0 = (p0 + 0.5 * std::f64::consts::PI).sin();
            let lfo_l1 = (p0 + std::f64::consts::PI).sin();
            let lfo_r1 = (p0 + 1.5 * std::f64::consts::PI).sin();
            self.phase = (self.phase + rate / self.sr).rem_euclid(1.0);

            let base_l0 = (self.delay_ms + depth * lfo_l0).max(0.5) * ms_to_s;
            let base_l1 = (self.delay_ms * 1.37 + depth * 0.85 * lfo_l1).max(0.5) * ms_to_s;
            let base_r0 = (self.delay_ms * 1.13 + depth * lfo_r0).max(0.5) * ms_to_s;
            let base_r1 = (self.delay_ms * 1.51 + depth * 0.85 * lfo_r1).max(0.5) * ms_to_s;

            let xl = il + self.fb_l * fb;
            let xr = ir + self.fb_r * fb;

            let y_l0 = self.dl[0].read_cubic(base_l0);
            let y_l1 = self.dl[1].read_cubic(base_l1);
            let y_r0 = self.dr[0].read_cubic(base_r0);
            let y_r1 = self.dr[1].read_cubic(base_r1);

            self.dl[0].push(xl);
            self.dl[1].push(xl);
            self.dr[0].push(xr);
            self.dr[1].push(xr);

            let mut wl = 0.5 * (y_l0 + y_l1);
            let mut wr = 0.5 * (y_r0 + y_r1);
            wl = self.lp_l.process(self.hp_l.process(wl));
            wr = self.lp_r.process(self.hp_r.process(wr));
            self.fb_l = wl;
            self.fb_r = wr;

            // Stereo width shaping on the wet chorus output
            let m = 0.5 * (wl + wr);
            let s = 0.5 * (wl - wr) * w;
            let ol = m + s;
            let or = m - s;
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
            fx_type: "chorus".into(),
            latency_samples: 0,
            input_rms_dbfs: in_rms,
            output_rms_dbfs: out_rms,
            ..Default::default()
        }
    }
}

/// Multi-stage stereo allpass Phaser with stereo quadrature LFO & resonant feedback.
/// Zero latency. Adds liquid, sweeping motion to risers, synths, and pads.
pub struct PhaserFx {
    id: String,
    stages: usize,
    rate_hz: Param,
    min_hz: f64,
    max_hz: f64,
    feedback: Param,
    stereo_phase: f64,
    sr: f64,
    ap_l: Vec<f64>,
    ap_r: Vec<f64>,
    fb_l: f64,
    fb_r: f64,
    phase: f64,
    ev_rate: ParamEvaluator,
    ev_fb: ParamEvaluator,
    stats: RmsStats,
}

impl PhaserFx {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        id: String,
        stages: u8,
        rate_hz: Param,
        min_hz: f64,
        max_hz: f64,
        feedback: Param,
        stereo_phase: f64,
        sr: u32,
        max_block_size: usize,
    ) -> Self {
        let st = (stages as usize).clamp(2, 12);
        let mut s = Self {
            id,
            stages: st,
            rate_hz,
            min_hz: min_hz.clamp(40.0, 12_000.0),
            max_hz: max_hz.clamp(80.0, 18_000.0),
            feedback,
            stereo_phase: stereo_phase.clamp(0.0, 1.0),
            sr: sr as f64,
            ap_l: vec![0.0; st],
            ap_r: vec![0.0; st],
            fb_l: 0.0,
            fb_r: 0.0,
            phase: 0.0,
            ev_rate: ParamEvaluator::new(max_block_size),
            ev_fb: ParamEvaluator::new(max_block_size),
            stats: RmsStats::default(),
        };
        s.reset(sr, max_block_size);
        s
    }
}

impl AudioProcessor for PhaserFx {
    fn reset(&mut self, sample_rate: u32, max_block_size: usize) {
        self.sr = sample_rate as f64;
        self.ap_l.fill(0.0);
        self.ap_r.fill(0.0);
        self.fb_l = 0.0;
        self.fb_r = 0.0;
        self.phase = 0.0;
        self.ev_rate = ParamEvaluator::new(max_block_size);
        self.ev_fb = ParamEvaluator::new(max_block_size);
        self.stats.reset();
    }

    fn latency_samples(&self) -> usize {
        0
    }

    fn process(&mut self, io: &mut StereoBlockMut<'_>, ctx: &ProcessContext<'_>) {
        let n = ctx.block_len;
        let rate_b = self.ev_rate.eval_block(&self.rate_hz, ctx, (0.02, 20.0));
        let fb_b = self.ev_fb.eval_block(&self.feedback, ctx, (-0.92, 0.92));

        let log_min = self.min_hz.ln();
        let log_span = (self.max_hz.max(self.min_hz + 10.0)).ln() - log_min;
        let inv_sr = 1.0 / self.sr;

        for i in 0..n {
            let il = io.left[i];
            let ir = io.right[i];
            self.stats.record_in(il, ir);

            let rate = rate_b.at(i);
            let fb = fb_b.at(i);

            let u_l = 0.5 + 0.5 * (self.phase * TAU).sin();
            let u_r = 0.5 + 0.5 * ((self.phase + self.stereo_phase) * TAU).sin();
            self.phase = (self.phase + rate * inv_sr).rem_euclid(1.0);

            let fl = (log_min + u_l * log_span).exp().clamp(30.0, 0.45 * self.sr);
            let fr = (log_min + u_r * log_span).exp().clamp(30.0, 0.45 * self.sr);
            let tl = (std::f64::consts::PI * fl * inv_sr).tan();
            let tr = (std::f64::consts::PI * fr * inv_sr).tan();
            let al = (tl - 1.0) / (tl + 1.0);
            let ar = (tr - 1.0) / (tr + 1.0);

            let mut yl = il + self.fb_l * fb;
            let mut yr = ir + self.fb_r * fb;
            for st in 0..self.stages {
                let z_l = self.ap_l[st];
                let out_l = al * yl + z_l;
                self.ap_l[st] = yl - al * out_l;
                yl = out_l;

                let z_r = self.ap_r[st];
                let out_r = ar * yr + z_r;
                self.ap_r[st] = yr - ar * out_r;
                yr = out_r;
            }
            self.fb_l = yl.clamp(-4.0, 4.0);
            self.fb_r = yr.clamp(-4.0, 4.0);

            // Classic phaser comb-sum (50% dry + 50% allpass-shifted) so notches hit full depth at wet=1.0
            let ol = 0.5 * (il + yl);
            let or = 0.5 * (ir + yr);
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
            fx_type: "phaser".into(),
            latency_samples: 0,
            input_rms_dbfs: in_rms,
            output_rms_dbfs: out_rms,
            ..Default::default()
        }
    }
}
