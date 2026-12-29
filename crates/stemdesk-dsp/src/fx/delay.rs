use std::f64::consts::TAU;

use stemdesk_schema::{
    AudioProcessor, Param, ProcessContext, ProcessorTelemetry, StereoBlockMut, SvfMode,
};

use crate::dsp_core::{FractionalDelayLine, TptSvf};
use crate::fx::filter::RmsStats;
use crate::param::ParamEvaluator;

pub struct DelayFx {
    id: String,
    beats: Param,
    ms: Option<Param>,
    feedback: Param,
    pingpong: bool,
    damping_hz: Param,
    hp_hz: Param,
    mod_rate_hz: Param,
    mod_depth_ms: Param,
    max_delay_ms: f64,
    sr: f64,
    del_l: FractionalDelayLine,
    del_r: FractionalDelayLine,
    lp_l: TptSvf,
    lp_r: TptSvf,
    hp_l: TptSvf,
    hp_r: TptSvf,
    lfo_phase: f64,
    ev_beats: ParamEvaluator,
    ev_ms: ParamEvaluator,
    ev_fb: ParamEvaluator,
    ev_damp: ParamEvaluator,
    ev_hp: ParamEvaluator,
    ev_mrate: ParamEvaluator,
    ev_mdep: ParamEvaluator,
    stats: RmsStats,
}

impl DelayFx {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        id: String,
        beats: Param,
        ms: Option<Param>,
        feedback: Param,
        pingpong: bool,
        damping_hz: Param,
        hp_hz: Param,
        mod_rate_hz: Param,
        mod_depth_ms: Param,
        max_delay_ms: f64,
        sr: u32,
        max_block_size: usize,
    ) -> Self {
        let max_ms = max_delay_ms.clamp(50.0, 20_000.0);
        let max_samp = ((max_ms * (sr as f64)) / 1000.0).ceil() as usize + 16;
        let mut s = Self {
            id,
            beats,
            ms,
            feedback,
            pingpong,
            damping_hz,
            hp_hz,
            mod_rate_hz,
            mod_depth_ms,
            max_delay_ms: max_ms,
            sr: sr as f64,
            del_l: FractionalDelayLine::new(max_samp),
            del_r: FractionalDelayLine::new(max_samp),
            lp_l: TptSvf::new(),
            lp_r: TptSvf::new(),
            hp_l: TptSvf::new(),
            hp_r: TptSvf::new(),
            lfo_phase: 0.0,
            ev_beats: ParamEvaluator::new(max_block_size),
            ev_ms: ParamEvaluator::new(max_block_size),
            ev_fb: ParamEvaluator::new(max_block_size),
            ev_damp: ParamEvaluator::new(max_block_size),
            ev_hp: ParamEvaluator::new(max_block_size),
            ev_mrate: ParamEvaluator::new(max_block_size),
            ev_mdep: ParamEvaluator::new(max_block_size),
            stats: RmsStats::default(),
        };
        s.reset(sr, max_block_size);
        s
    }
}

impl AudioProcessor for DelayFx {
    fn reset(&mut self, sample_rate: u32, max_block_size: usize) {
        self.sr = sample_rate as f64;
        let max_samp = ((self.max_delay_ms * self.sr) / 1000.0).ceil() as usize + 16;
        self.del_l = FractionalDelayLine::new(max_samp);
        self.del_r = FractionalDelayLine::new(max_samp);
        self.lp_l.reset();
        self.lp_r.reset();
        self.hp_l.reset();
        self.hp_r.reset();
        self.lfo_phase = 0.0;
        self.ev_beats = ParamEvaluator::new(max_block_size);
        self.ev_ms = ParamEvaluator::new(max_block_size);
        self.ev_fb = ParamEvaluator::new(max_block_size);
        self.ev_damp = ParamEvaluator::new(max_block_size);
        self.ev_hp = ParamEvaluator::new(max_block_size);
        self.ev_mrate = ParamEvaluator::new(max_block_size);
        self.ev_mdep = ParamEvaluator::new(max_block_size);
        self.stats.reset();
    }

    fn process(&mut self, io: &mut StereoBlockMut<'_>, ctx: &ProcessContext<'_>) {
        let n = ctx.block_len;
        let beats_b = self.ev_beats.eval_block(&self.beats, ctx, (0.01, 64.0));
        let ms_b = self
            .ms
            .as_ref()
            .map(|p| self.ev_ms.eval_block(p, ctx, (1.0, self.max_delay_ms)));
        let fb_b = self.ev_fb.eval_block(&self.feedback, ctx, (0.0, 0.98));
        let damp_b = self
            .ev_damp
            .eval_block(&self.damping_hz, ctx, (200.0, 22_000.0));
        let hp_b = self.ev_hp.eval_block(&self.hp_hz, ctx, (10.0, 4000.0));
        let mr_b = self
            .ev_mrate
            .eval_block(&self.mod_rate_hz, ctx, (0.0, 20.0));
        let md_b = self
            .ev_mdep
            .eval_block(&self.mod_depth_ms, ctx, (0.0, 20.0));

        let q = std::f64::consts::FRAC_1_SQRT_2;
        let max_d_samples = (self.max_delay_ms * self.sr / 1000.0).max(2.0);
        let start_frame = ctx.musical_start_frame.max(0) as u64;
        let block_bpm = ctx
            .tempo_map
            .tempo_at_beat(ctx.tempo_map.frame_to_beat(start_frame, ctx.sample_rate));
        let damp_const = damp_b.is_constant();
        let hp_const = hp_b.is_constant();
        if damp_const {
            let hz = damp_b.at(0);
            if hz < 19_500.0 {
                self.lp_l.set_params(SvfMode::Lp, hz, q, 0.0, self.sr);
                self.lp_r.set_params(SvfMode::Lp, hz, q, 0.0, self.sr);
            }
        }
        if hp_const {
            let hz = hp_b.at(0);
            if hz > 25.0 {
                self.hp_l.set_params(SvfMode::Hp, hz, q, 0.0, self.sr);
                self.hp_r.set_params(SvfMode::Hp, hz, q, 0.0, self.sr);
            }
        }

        for i in 0..n {
            let il = io.left[i];
            let ir = io.right[i];
            self.stats.record_in(il, ir);

            let base_samples = if let Some(ref mb) = ms_b {
                mb.at(i) * self.sr * 0.001
            } else {
                beats_b.at(i) * (60.0 / block_bpm) * self.sr
            };

            let mod_depth = md_b.at(i) * self.sr * 0.001;
            let (dl_s, dr_s) = if mod_depth > 1e-6 {
                let m_l = (TAU * self.lfo_phase).sin() * mod_depth;
                let m_r = (TAU * (self.lfo_phase + 0.25)).sin() * mod_depth;
                (
                    (base_samples + m_l).clamp(1.0, max_d_samples),
                    (base_samples + m_r).clamp(1.0, max_d_samples),
                )
            } else {
                let d = base_samples.clamp(1.0, max_d_samples);
                (d, d)
            };
            self.lfo_phase = (self.lfo_phase + mr_b.at(i) / self.sr).rem_euclid(1.0);

            let tap_l = self.del_l.read_cubic(dl_s);
            let tap_r = self.del_r.read_cubic(dr_s);

            let damp_hz = damp_b.at(i);
            let hp_hz = hp_b.at(i);
            let mut fb_l = tap_l;
            let mut fb_r = tap_r;
            if damp_hz < 19_500.0 {
                if !damp_const {
                    self.lp_l.set_params(SvfMode::Lp, damp_hz, q, 0.0, self.sr);
                    self.lp_r.set_params(SvfMode::Lp, damp_hz, q, 0.0, self.sr);
                }
                fb_l = self.lp_l.process(fb_l);
                fb_r = self.lp_r.process(fb_r);
            }
            if hp_hz > 25.0 {
                if !hp_const {
                    self.hp_l.set_params(SvfMode::Hp, hp_hz, q, 0.0, self.sr);
                    self.hp_r.set_params(SvfMode::Hp, hp_hz, q, 0.0, self.sr);
                }
                fb_l = self.hp_l.process(fb_l);
                fb_r = self.hp_r.process(fb_r);
            }

            let fb = fb_b.at(i);
            if self.pingpong {
                // True mono-summed ping-pong so centered/mono signals bounce L -> R -> L -> R
                let mono_in = 0.5 * (il + ir);
                self.del_l.push(mono_in + fb_r * fb);
                self.del_r.push(fb_l * fb);
            } else {
                self.del_l.push(il + fb_l * fb);
                self.del_r.push(ir + fb_r * fb);
            }

            io.left[i] = tap_l;
            io.right[i] = tap_r;
            self.stats.record_out(tap_l, tap_r);
        }
    }

    fn reset_telemetry(&mut self) {
        self.stats.reset();
    }

    fn telemetry(&self) -> ProcessorTelemetry {
        let (in_rms, out_rms) = self.stats.finalize();
        ProcessorTelemetry {
            fx_id: self.id.clone(),
            fx_type: "delay".into(),
            latency_samples: 0,
            input_rms_dbfs: in_rms,
            output_rms_dbfs: out_rms,
            ..Default::default()
        }
    }
}
