use std::f64::consts::PI;

use stemdesk_schema::{
    AudioProcessor, ImagePhase, Param, ProcessContext, ProcessorTelemetry, StereoBlockMut, SvfMode,
};

use crate::dsp_core::{StereoIntDelay, TptSvf, bessel_i0};
use crate::fx::filter::RmsStats;
use crate::fx::room::PartitionedConvolver;
use crate::param::ParamEvaluator;

const LINEAR_FIR_HALF: usize = 512;
const LINEAR_FIR_TAPS: usize = LINEAR_FIR_HALF * 2 + 1;

fn design_kaiser_lp_fir(hz: f64, sr: f64) -> Vec<f64> {
    let fc = (hz / sr).clamp(1e-4, 0.49);
    let beta = 8.0;
    let denom = bessel_i0(beta);
    let mut h = vec![0.0_f64; LINEAR_FIR_TAPS];
    let m = LINEAR_FIR_HALF as f64;
    let mut sum = 0.0;
    for (i, slot) in h.iter_mut().enumerate() {
        let n = (i as f64) - m;
        let sinc = if n.abs() < 1e-12 {
            2.0 * fc
        } else {
            (2.0 * PI * fc * n).sin() / (PI * n)
        };
        let u = n / m;
        let w = bessel_i0(beta * (1.0 - u * u).max(0.0).sqrt()) / denom;
        let c = sinc * w;
        *slot = c;
        sum += c;
    }
    if sum.abs() > 1e-12 {
        for c in &mut h {
            *c /= sum;
        }
    }
    h
}

pub struct ImageFx {
    id: String,
    hz: f64,
    low: Param,
    high: Param,
    phase: ImagePhase,
    sr: f64,
    side_fir: Option<PartitionedConvolver>,
    mid_side_delay: StereoIntDelay,
    mid_ap: TptSvf,
    lp1: TptSvf,
    lp2: TptSvf,
    hp1: TptSvf,
    hp2: TptSvf,
    ev_low: ParamEvaluator,
    ev_high: ParamEvaluator,
    stats: RmsStats,
}

impl ImageFx {
    pub fn new(
        id: String,
        hz: f64,
        low: Param,
        high: Param,
        phase: ImagePhase,
        sr: u32,
        max_block_size: usize,
    ) -> Self {
        let mut s = Self {
            id,
            hz,
            low,
            high,
            phase,
            sr: sr as f64,
            side_fir: None,
            mid_side_delay: StereoIntDelay::new(0),
            mid_ap: TptSvf::new(),
            lp1: TptSvf::new(),
            lp2: TptSvf::new(),
            hp1: TptSvf::new(),
            hp2: TptSvf::new(),
            ev_low: ParamEvaluator::new(max_block_size),
            ev_high: ParamEvaluator::new(max_block_size),
            stats: RmsStats::default(),
        };
        s.reset(sr, max_block_size);
        s
    }
}

impl AudioProcessor for ImageFx {
    fn reset(&mut self, sample_rate: u32, max_block_size: usize) {
        self.sr = sample_rate as f64;
        match self.phase {
            ImagePhase::Linear => {
                let fir = design_kaiser_lp_fir(self.hz, self.sr);
                self.side_fir = Some(PartitionedConvolver::new(&fir, 256));
                self.mid_side_delay = StereoIntDelay::new(LINEAR_FIR_HALF);
            }
            ImagePhase::ZeroLatency => {
                self.side_fir = None;
                self.mid_side_delay = StereoIntDelay::new(0);
                let q = std::f64::consts::FRAC_1_SQRT_2;
                self.mid_ap.reset();
                self.lp1.reset();
                self.lp2.reset();
                self.hp1.reset();
                self.hp2.reset();
                self.mid_ap
                    .set_params(SvfMode::Allpass, self.hz, q, 0.0, self.sr);
                self.lp1.set_params(SvfMode::Lp, self.hz, q, 0.0, self.sr);
                self.lp2.set_params(SvfMode::Lp, self.hz, q, 0.0, self.sr);
                self.hp1.set_params(SvfMode::Hp, self.hz, q, 0.0, self.sr);
                self.hp2.set_params(SvfMode::Hp, self.hz, q, 0.0, self.sr);
            }
        }
        self.ev_low = ParamEvaluator::new(max_block_size);
        self.ev_high = ParamEvaluator::new(max_block_size);
        self.stats.reset();
    }

    fn latency_samples(&self) -> usize {
        match self.phase {
            ImagePhase::Linear => LINEAR_FIR_HALF,
            ImagePhase::ZeroLatency => 0,
        }
    }

    fn process(&mut self, io: &mut StereoBlockMut<'_>, ctx: &ProcessContext<'_>) {
        let n = ctx.block_len;
        let param_ctx = if matches!(self.phase, ImagePhase::Linear) {
            ProcessContext {
                sample_rate: ctx.sample_rate,
                musical_start_frame: ctx.musical_start_frame - (LINEAR_FIR_HALF as i64),
                block_len: n,
                tempo_map: ctx.tempo_map,
                sidechain: None,
            }
        } else {
            ProcessContext {
                sample_rate: ctx.sample_rate,
                musical_start_frame: ctx.musical_start_frame,
                block_len: n,
                tempo_map: ctx.tempo_map,
                sidechain: None,
            }
        };
        let low_b = self.ev_low.eval_block(&self.low, &param_ctx, (0.0, 3.0));
        let high_b = self.ev_high.eval_block(&self.high, &param_ctx, (0.0, 3.0));

        match self.phase {
            ImagePhase::Linear => {
                let conv = self.side_fir.as_mut().expect("linear FIR initialized");
                for i in 0..n {
                    let il = io.left[i];
                    let ir = io.right[i];
                    self.stats.record_in(il, ir);

                    let mid = 0.5 * (il + ir);
                    let side = 0.5 * (il - ir);
                    let side_lo = conv.process_sample(side);
                    let (mid_d, side_d) = self.mid_side_delay.push_pop(mid, side);
                    let side_hi = side_d - side_lo;
                    let side_out = side_lo * low_b.at(i) + side_hi * high_b.at(i);

                    let ol = mid_d + side_out;
                    let or = mid_d - side_out;
                    io.left[i] = ol;
                    io.right[i] = or;
                    self.stats.record_out(ol, or);
                }
            }
            ImagePhase::ZeroLatency => {
                for i in 0..n {
                    let il = io.left[i];
                    let ir = io.right[i];
                    self.stats.record_in(il, ir);

                    let mid = 0.5 * (il + ir);
                    let side = 0.5 * (il - ir);
                    let mid_ap = self.mid_ap.process(mid);
                    let side_lo = self.lp2.process(self.lp1.process(side));
                    let side_hi = self.hp2.process(self.hp1.process(side));
                    let side_out = side_lo * low_b.at(i) + side_hi * high_b.at(i);

                    let ol = mid_ap + side_out;
                    let or = mid_ap - side_out;
                    io.left[i] = ol;
                    io.right[i] = or;
                    self.stats.record_out(ol, or);
                }
            }
        }
    }

    fn reset_telemetry(&mut self) {
        self.stats.reset();
    }

    fn telemetry(&self) -> ProcessorTelemetry {
        let (in_rms, out_rms) = self.stats.finalize();
        ProcessorTelemetry {
            fx_id: self.id.clone(),
            fx_type: "image".into(),
            latency_samples: self.latency_samples(),
            input_rms_dbfs: in_rms,
            output_rms_dbfs: out_rms,
            ..Default::default()
        }
    }
}
