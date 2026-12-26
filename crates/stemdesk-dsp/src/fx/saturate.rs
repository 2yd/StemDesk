use stemdesk_schema::{
    AudioProcessor, Param, ProcessContext, ProcessorTelemetry, SaturateMode, StereoBlockMut,
    db_to_amp,
};

use crate::dsp_core::{DcBlocker, Lr4Crossover3, Oversampler, waveshape};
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
                    self.os_l[b].process_sample(bands_l[b], |s| waveshape(s * k, mode)) * inv_k;
                let sr =
                    self.os_r[b].process_sample(bands_r[b], |s| waveshape(s * k, mode)) * inv_k;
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
