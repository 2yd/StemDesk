use std::collections::VecDeque;

use stemdesk_schema::{
    AudioProcessor, DetectorMode, Param, ProcessContext, ProcessorTelemetry, StereoBlockMut,
    SvfMode, amp_to_db, db_to_amp,
};

use crate::dsp_core::{StereoIntDelay, StreamingTruePeak, TptSvf};
use crate::fx::filter::{RmsStats, round2};
use crate::param::ParamEvaluator;

#[inline]
fn round3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

/// Studio Compressor / Sidechain Ducker with Giannoulis-Reiss decoupled smooth peak detector
/// (fixing the Python `audio.py:follow()` transient release collapse bug) and sliding RMS mode.
pub struct DynamicsFx {
    id: String,
    fx_type: String,
    is_duck: bool,
    threshold: Param,
    attack: Param,
    release: Param,
    ratio: Param,
    depth: Param,
    makeup_db: Param,
    knee: f64,
    detector: DetectorMode,
    sc_hp_hz: Option<f64>,
    lookahead_ms: f64,
    sr: f64,
    // Detector state
    sc_hpf_l: TptSvf,
    sc_hpf_r: TptSvf,
    y_rel: f64,
    y_env: f64,
    rms_ring: Vec<f64>,
    rms_pos: usize,
    rms_sum: f64,
    look_delay: StereoIntDelay,
    // Param evaluators
    ev_thresh: ParamEvaluator,
    ev_att: ParamEvaluator,
    ev_rel: ParamEvaluator,
    ev_ratio: ParamEvaluator,
    ev_depth: ParamEvaluator,
    ev_makeup: ParamEvaluator,
    // Telemetry
    stats: RmsStats,
    max_gr_db: f64,
    sum_gr_db: f64,
    active_frames: u64,
    total_frames: u64,
}

impl DynamicsFx {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        id: String,
        is_duck: bool,
        threshold: Param,
        attack: Param,
        release: Param,
        ratio: Param,
        depth: Param,
        makeup_db: Param,
        knee: f64,
        detector: DetectorMode,
        sc_hp_hz: Option<f64>,
        lookahead_ms: f64,
        sr: u32,
        max_block_size: usize,
    ) -> Self {
        let mut s = Self {
            id,
            fx_type: if is_duck { "duck" } else { "compress" }.into(),
            is_duck,
            threshold,
            attack,
            release,
            ratio,
            depth,
            makeup_db,
            knee: knee.clamp(0.0, 24.0),
            detector,
            sc_hp_hz,
            lookahead_ms: lookahead_ms.clamp(0.0, 20.0),
            sr: sr as f64,
            sc_hpf_l: TptSvf::new(),
            sc_hpf_r: TptSvf::new(),
            y_rel: 0.0,
            y_env: 0.0,
            rms_ring: Vec::new(),
            rms_pos: 0,
            rms_sum: 0.0,
            look_delay: StereoIntDelay::new(0),
            ev_thresh: ParamEvaluator::new(max_block_size),
            ev_att: ParamEvaluator::new(max_block_size),
            ev_rel: ParamEvaluator::new(max_block_size),
            ev_ratio: ParamEvaluator::new(max_block_size),
            ev_depth: ParamEvaluator::new(max_block_size),
            ev_makeup: ParamEvaluator::new(max_block_size),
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

impl AudioProcessor for DynamicsFx {
    fn reset(&mut self, sample_rate: u32, max_block_size: usize) {
        self.sr = sample_rate as f64;
        self.sc_hpf_l.reset();
        self.sc_hpf_r.reset();
        if let Some(hz) = self.sc_hp_hz {
            let q = std::f64::consts::FRAC_1_SQRT_2;
            self.sc_hpf_l.set_params(SvfMode::Hp, hz, q, 0.0, self.sr);
            self.sc_hpf_r.set_params(SvfMode::Hp, hz, q, 0.0, self.sr);
        }
        self.y_rel = 0.0;
        self.y_env = 0.0;
        let rms_len = ((self.sr * 0.010).round() as usize).max(1);
        self.rms_ring = vec![0.0; rms_len];
        self.rms_pos = 0;
        self.rms_sum = 0.0;

        let look_samples = ((self.lookahead_ms * self.sr) / 1000.0).round() as usize;
        self.look_delay = StereoIntDelay::new(look_samples);

        self.ev_thresh = ParamEvaluator::new(max_block_size);
        self.ev_att = ParamEvaluator::new(max_block_size);
        self.ev_rel = ParamEvaluator::new(max_block_size);
        self.ev_ratio = ParamEvaluator::new(max_block_size);
        self.ev_depth = ParamEvaluator::new(max_block_size);
        self.ev_makeup = ParamEvaluator::new(max_block_size);
        self.reset_telemetry();
    }

    fn latency_samples(&self) -> usize {
        self.look_delay.len()
    }

    fn process(&mut self, io: &mut StereoBlockMut<'_>, ctx: &ProcessContext<'_>) {
        let n = ctx.block_len;
        let th_b = self
            .ev_thresh
            .eval_block(&self.threshold, ctx, (-100.0, 12.0));
        let att_b = self.ev_att.eval_block(&self.attack, ctx, (0.1, 1000.0));
        let rel_b = self.ev_rel.eval_block(&self.release, ctx, (0.1, 5000.0));
        let rat_b = self.ev_ratio.eval_block(&self.ratio, ctx, (1.0, 100.0));
        let dep_b = self.ev_depth.eval_block(&self.depth, ctx, (0.0, 96.0));
        let mk_b = self
            .ev_makeup
            .eval_block(&self.makeup_db, ctx, (-36.0, 36.0));

        let rms_len_f = self.rms_ring.len() as f64;
        let half_knee = 0.5 * self.knee;

        for i in 0..n {
            let in_l = io.left[i];
            let in_r = io.right[i];

            let (mut det_l, mut det_r) = if let Some(sc) = ctx.sidechain {
                (sc.left[i], sc.right[i])
            } else if self.is_duck {
                (0.0, 0.0)
            } else {
                (in_l, in_r)
            };

            if self.sc_hp_hz.is_some() {
                det_l = self.sc_hpf_l.process(det_l);
                det_r = self.sc_hpf_r.process(det_r);
            }

            let raw_det = match self.detector {
                DetectorMode::Peak => det_l.abs().max(det_r.abs()),
                DetectorMode::Rms => {
                    let sq = 0.5 * (det_l * det_l + det_r * det_r);
                    let old = self.rms_ring[self.rms_pos];
                    self.rms_ring[self.rms_pos] = sq;
                    self.rms_pos += 1;
                    if self.rms_pos == self.rms_ring.len() {
                        self.rms_pos = 0;
                    }
                    self.rms_sum = (self.rms_sum + sq - old).max(0.0);
                    (self.rms_sum / rms_len_f).sqrt()
                }
            };

            // Giannoulis-Massberg-Reiss smooth decoupled peak/envelope detector:
            // Holds peaks on transients and decays strictly with `release_ms` (zero release collapse).
            let att_s = (att_b.at(i) * 0.001).max(1e-5);
            let rel_s = (rel_b.at(i) * 0.001).max(1e-5);
            let a_att = (-1.0 / (self.sr * att_s)).exp();
            let a_rel = (-1.0 / (self.sr * rel_s)).exp();

            self.y_rel = raw_det.max(a_rel * self.y_rel + (1.0 - a_rel) * raw_det);
            self.y_env = a_att * self.y_env + (1.0 - a_att) * self.y_rel;

            let level_db = 20.0 * (self.y_env + 1e-10).log10();
            let thresh = th_b.at(i);
            let ratio = rat_b.at(i).max(1.0);
            let depth = dep_b.at(i).max(0.0);
            let slope = 1.0 - 1.0 / ratio;

            let diff = level_db - thresh;
            let raw_gr_db = if self.knee <= 1e-6 {
                diff.max(0.0) * slope
            } else if diff <= -half_knee {
                0.0
            } else if diff >= half_knee {
                diff * slope
            } else {
                let x = diff + half_knee;
                slope * x * x / (2.0 * self.knee)
            };
            let gr_db = raw_gr_db.clamp(0.0, depth);
            let gain = db_to_amp(-gr_db + mk_b.at(i));

            let (aud_l, aud_r) = self.look_delay.push_pop(in_l, in_r);
            self.stats.record_in(aud_l, aud_r);
            let out_l = aud_l * gain;
            let out_r = aud_r * gain;
            io.left[i] = out_l;
            io.right[i] = out_r;
            self.stats.record_out(out_l, out_r);

            if gr_db > self.max_gr_db {
                self.max_gr_db = gr_db;
            }
            self.sum_gr_db += gr_db;
            if gr_db > 0.1 {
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
            fx_type: self.fx_type.clone(),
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

/// ISP-safe Lookahead True-Peak Brickwall Limiter reporting exact `lookahead` latency to PDC.
/// Uses 4x Kaiser polyphase FIR detector + O(1) monotonic-deque sliding min gain + causal
/// lookahead attack smoothing + dual-stage program-dependent release.
pub struct LimiterFx {
    id: String,
    ceiling_dbtp: Param,
    drive_db: Param,
    lookahead_ms: f64,
    release_ms: f64,
    true_peak: bool,
    link: bool,
    sr: f64,
    // Lookahead geometry
    total_latency: usize,
    look_eff: usize,
    audio_delay: StereoIntDelay,
    // Detectors
    tp_in_l: StreamingTruePeak,
    tp_in_r: StreamingTruePeak,
    tp_out_l: StreamingTruePeak,
    tp_out_r: StreamingTruePeak,
    // Monotonic deque + smoother per channel (or linked channel 0)
    deque_l: VecDeque<(u64, f64)>,
    deque_r: VecDeque<(u64, f64)>,
    sample_counter: u64,
    rel_fast_l: f64,
    rel_slow_l: f64,
    rel_fast_r: f64,
    rel_slow_r: f64,
    box_l: Vec<f64>,
    box_r: Vec<f64>,
    box_pos: usize,
    box_sum_l: f64,
    box_sum_r: f64,
    // Delay-aligned input true-peak ring for exact telemetry window match (#9 #2)
    in_tp_ring: Vec<f64>,
    in_tp_pos: usize,
    // Param evaluators
    ev_ceil: ParamEvaluator,
    ev_drive: ParamEvaluator,
    // Telemetry
    stats: RmsStats,
    max_gr_db: f64,
    sum_gr_db: f64,
    active_frames: u64,
    ceiling_hits: u64,
    total_frames: u64,
    max_in_tp: f64,
    max_out_tp: f64,
}

impl LimiterFx {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        id: String,
        ceiling_dbtp: Param,
        drive_db: Param,
        lookahead_ms: f64,
        release_ms: f64,
        true_peak: bool,
        link: bool,
        sr: u32,
        max_block_size: usize,
    ) -> Self {
        let mut s = Self {
            id,
            ceiling_dbtp,
            drive_db,
            lookahead_ms: lookahead_ms.clamp(0.5, 20.0),
            release_ms: release_ms.clamp(5.0, 2000.0),
            true_peak,
            link,
            sr: sr as f64,
            total_latency: 0,
            look_eff: 1,
            audio_delay: StereoIntDelay::new(0),
            tp_in_l: StreamingTruePeak::new(),
            tp_in_r: StreamingTruePeak::new(),
            tp_out_l: StreamingTruePeak::new(),
            tp_out_r: StreamingTruePeak::new(),
            deque_l: VecDeque::new(),
            deque_r: VecDeque::new(),
            sample_counter: 0,
            rel_fast_l: 1.0,
            rel_slow_l: 1.0,
            rel_fast_r: 1.0,
            rel_slow_r: 1.0,
            box_l: Vec::new(),
            box_r: Vec::new(),
            box_pos: 0,
            box_sum_l: 0.0,
            box_sum_r: 0.0,
            in_tp_ring: Vec::new(),
            in_tp_pos: 0,
            ev_ceil: ParamEvaluator::new(max_block_size),
            ev_drive: ParamEvaluator::new(max_block_size),
            stats: RmsStats::default(),
            max_gr_db: 0.0,
            sum_gr_db: 0.0,
            active_frames: 0,
            ceiling_hits: 0,
            total_frames: 0,
            max_in_tp: 0.0,
            max_out_tp: 0.0,
        };
        s.reset(sr, max_block_size);
        s
    }

    #[inline]
    fn push_deque(dq: &mut VecDeque<(u64, f64)>, idx: u64, val: f64, win: u64) -> f64 {
        while let Some(&(_, back_v)) = dq.back() {
            if back_v >= val {
                dq.pop_back();
            } else {
                break;
            }
        }
        dq.push_back((idx, val));
        while let Some(&(front_idx, _)) = dq.front() {
            if idx.saturating_sub(front_idx) >= win {
                dq.pop_front();
            } else {
                break;
            }
        }
        dq.front().map_or(1.0, |&(_, v)| v)
    }
}

impl AudioProcessor for LimiterFx {
    fn reset(&mut self, sample_rate: u32, max_block_size: usize) {
        self.sr = sample_rate as f64;
        let fir_delay = if self.true_peak {
            StreamingTruePeak::GROUP_DELAY
        } else {
            0
        };
        let requested = ((self.lookahead_ms * self.sr) / 1000.0).round() as usize;
        self.total_latency = requested.max(fir_delay + 4);
        self.look_eff = self.total_latency - fir_delay;

        self.audio_delay = StereoIntDelay::new(self.total_latency);
        self.tp_in_l.reset();
        self.tp_in_r.reset();
        self.tp_out_l.reset();
        self.tp_out_r.reset();
        self.deque_l.clear();
        self.deque_r.clear();
        self.sample_counter = 0;
        self.rel_fast_l = 1.0;
        self.rel_slow_l = 1.0;
        self.rel_fast_r = 1.0;
        self.rel_slow_r = 1.0;

        self.box_l = vec![1.0; self.look_eff];
        self.box_r = vec![1.0; self.look_eff];
        self.box_pos = 0;
        self.box_sum_l = self.look_eff as f64;
        self.box_sum_r = self.look_eff as f64;

        self.in_tp_ring = vec![0.0; self.look_eff];
        self.in_tp_pos = 0;

        self.ev_ceil = ParamEvaluator::new(max_block_size);
        self.ev_drive = ParamEvaluator::new(max_block_size);
        self.reset_telemetry();
    }

    fn latency_samples(&self) -> usize {
        self.total_latency
    }

    fn process(&mut self, io: &mut StereoBlockMut<'_>, ctx: &ProcessContext<'_>) {
        let n = ctx.block_len;
        let ceil_b = self
            .ev_ceil
            .eval_block(&self.ceiling_dbtp, ctx, (-24.0, 0.0));
        let drv_b = self.ev_drive.eval_block(&self.drive_db, ctx, (-24.0, 36.0));

        // Dual-stage program-dependent release constants
        let rel_s = (self.release_ms * 0.001).max(0.005);
        let a_fast = (-1.0 / (self.sr * (rel_s * 0.25).max(0.004))).exp();
        let a_slow = (-1.0 / (self.sr * rel_s)).exp();

        let win_u64 = (self.look_eff + 3) as u64;
        let inv_box = 1.0 / (self.look_eff as f64);

        for i in 0..n {
            let drv = db_to_amp(drv_b.at(i));
            let ceil_lin = db_to_amp(ceil_b.at(i)) * 0.996; // 0.03 dB ISP safety margin
            let hard_ceil = db_to_amp(ceil_b.at(i));

            let dl = io.left[i] * drv;
            let dr = io.right[i] * drv;

            let (det_l, det_r) = if self.true_peak {
                (self.tp_in_l.process(dl), self.tp_in_r.process(dr))
            } else {
                (dl.abs(), dr.abs())
            };

            let (p_l, p_r) = if self.link {
                let m = det_l.max(det_r);
                (m, m)
            } else {
                (det_l, det_r)
            };

            // Delay-align input true-peak for exact telemetry window match
            let aligned_in_tp = self.in_tp_ring[self.in_tp_pos];
            self.in_tp_ring[self.in_tp_pos] = det_l.max(det_r);
            self.in_tp_pos += 1;
            if self.in_tp_pos == self.in_tp_ring.len() {
                self.in_tp_pos = 0;
            }

            let req_l = if p_l > ceil_lin { ceil_lin / p_l } else { 1.0 };
            let req_r = if p_r > ceil_lin { ceil_lin / p_r } else { 1.0 };

            let min_l = Self::push_deque(&mut self.deque_l, self.sample_counter, req_l, win_u64);
            let min_r = if self.link {
                min_l
            } else {
                Self::push_deque(&mut self.deque_r, self.sample_counter, req_r, win_u64)
            };
            self.sample_counter += 1;

            // Dual-stage release: fast recovery for short peaks, slower recovery on sustained hits
            self.rel_fast_l = min_l.min(a_fast * self.rel_fast_l + (1.0 - a_fast) * min_l);
            self.rel_slow_l = min_l.min(a_slow * self.rel_slow_l + (1.0 - a_slow) * min_l);
            let held_l = 0.5 * (self.rel_fast_l + self.rel_slow_l).min(min_l)
                + 0.5 * self.rel_fast_l.min(self.rel_slow_l);
            let held_l = held_l.min(min_l);

            let held_r = if self.link {
                held_l
            } else {
                self.rel_fast_r = min_r.min(a_fast * self.rel_fast_r + (1.0 - a_fast) * min_r);
                self.rel_slow_r = min_r.min(a_slow * self.rel_slow_r + (1.0 - a_slow) * min_r);
                (0.5 * (self.rel_fast_r + self.rel_slow_r).min(min_r)
                    + 0.5 * self.rel_fast_r.min(self.rel_slow_r))
                .min(min_r)
            };

            // Causal boxcar lookahead smoother: reaches exact target gain right as peak exits delay
            let old_l = self.box_l[self.box_pos];
            self.box_l[self.box_pos] = held_l;
            self.box_sum_l += held_l - old_l;

            let old_r = self.box_r[self.box_pos];
            self.box_r[self.box_pos] = held_r;
            self.box_sum_r += held_r - old_r;

            self.box_pos += 1;
            if self.box_pos == self.look_eff {
                self.box_pos = 0;
                // Periodic exact refresh to eliminate floating-point drift over long renders
                self.box_sum_l = self.box_l.iter().sum();
                self.box_sum_r = self.box_r.iter().sum();
            }

            let gain_l = (self.box_sum_l * inv_box).clamp(1e-6, 1.0);
            let gain_r = (self.box_sum_r * inv_box).clamp(1e-6, 1.0);

            let (aud_l, aud_r) = self.audio_delay.push_pop(dl, dr);
            self.stats.record_in(aud_l, aud_r);

            let out_l = (aud_l * gain_l).clamp(-hard_ceil, hard_ceil);
            let out_r = (aud_r * gain_r).clamp(-hard_ceil, hard_ceil);
            io.left[i] = out_l;
            io.right[i] = out_r;
            self.stats.record_out(out_l, out_r);

            let out_tp = if self.true_peak {
                self.tp_out_l
                    .process(out_l)
                    .max(self.tp_out_r.process(out_r))
            } else {
                out_l.abs().max(out_r.abs())
            };

            let gr_lin = gain_l.min(gain_r);
            let gr_db = (-20.0 * gr_lin.log10()).max(0.0);
            if gr_db > self.max_gr_db {
                self.max_gr_db = gr_db;
            }
            self.sum_gr_db += gr_db;
            if gr_db > 0.1 {
                self.active_frames += 1;
            }
            if gr_db > 0.05 {
                self.ceiling_hits += 1;
            }
            self.max_in_tp = self.max_in_tp.max(aligned_in_tp);
            self.max_out_tp = self.max_out_tp.max(out_tp);
            self.total_frames += 1;
        }
    }

    fn reset_telemetry(&mut self) {
        self.stats.reset();
        self.max_gr_db = 0.0;
        self.sum_gr_db = 0.0;
        self.active_frames = 0;
        self.ceiling_hits = 0;
        self.total_frames = 0;
        self.max_in_tp = 0.0;
        self.max_out_tp = 0.0;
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
            fx_type: "limit".into(),
            latency_samples: self.latency_samples(),
            max_gr_db: Some(round2(self.max_gr_db)),
            avg_gr_db: avg_gr,
            active_ratio: active,
            ceiling_hits: Some(self.ceiling_hits),
            input_true_peak_dbtp: Some(round3(amp_to_db(self.max_in_tp))),
            output_true_peak_dbtp: Some(round3(amp_to_db(self.max_out_tp))),
            input_rms_dbfs: in_rms,
            output_rms_dbfs: out_rms,
            ..Default::default()
        }
    }
}
