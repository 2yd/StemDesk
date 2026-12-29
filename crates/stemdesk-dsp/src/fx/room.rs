use std::f64::consts::TAU;
use std::sync::Arc;

use rand::RngExt;
use rand::SeedableRng;
use rand_chacha::ChaCha8Rng;
use realfft::RealFftPlanner;
use rustfft::num_complex::Complex64;
use stemdesk_schema::{
    AudioProcessor, Param, ProcessContext, ProcessorTelemetry, StereoBlockMut, StereoBuffer,
    SvfMode,
};

use crate::dsp_core::{StereoIntDelay, TptSvf, flush_denormal};
use crate::fx::filter::RmsStats;
use crate::param::ParamEvaluator;

pub struct PartitionedConvolver {
    part_size: usize,
    head_ir: Vec<f64>,
    head_non_zero: bool,
    head_ring: Vec<f64>,
    head_pos: usize,
    ir_parts: Vec<Vec<Complex64>>,
    fdl: Vec<Vec<Complex64>>,
    fdl_pos: usize,
    prev_block: Vec<f64>,
    curr_block: Vec<f64>,
    block_fill: usize,
    tail_out: Vec<f64>,
    r2c: Arc<dyn realfft::RealToComplex<f64>>,
    c2r: Arc<dyn realfft::ComplexToReal<f64>>,
    fft_time: Vec<f64>,
    fft_freq: Vec<Complex64>,
    fft_acc: Vec<Complex64>,
    scratch_fwd: Vec<Complex64>,
    scratch_inv: Vec<Complex64>,
}

impl PartitionedConvolver {
    pub fn new(ir: &[f64], part_size: usize) -> Self {
        let b = part_size.max(64).next_power_of_two();
        let fft_n = b * 2;
        let mut planner = RealFftPlanner::<f64>::new();
        let r2c = planner.plan_fft_forward(fft_n);
        let c2r = planner.plan_fft_inverse(fft_n);

        let head_len = ir.len().min(b);
        let mut head_ir = vec![0.0; b];
        head_ir[..head_len].copy_from_slice(&ir[..head_len]);
        let head_non_zero = head_ir.iter().any(|&v| v.abs() > 1e-15);

        let num_tail_parts = if ir.len() > b {
            (ir.len() - b).div_ceil(b)
        } else {
            0
        };

        let mut ir_parts = Vec::with_capacity(num_tail_parts);
        let mut tmp_in = r2c.make_input_vec();
        let mut tmp_scratch = r2c.make_scratch_vec();
        let norm = 1.0 / (fft_n as f64);

        for p in 0..num_tail_parts {
            let start = (p + 1) * b;
            let end = (start + b).min(ir.len());
            tmp_in.fill(0.0);
            tmp_in[..end - start].copy_from_slice(&ir[start..end]);
            let mut spec = r2c.make_output_vec();
            let _ = r2c.process_with_scratch(&mut tmp_in, &mut spec, &mut tmp_scratch);
            for c in &mut spec {
                *c *= norm;
            }
            ir_parts.push(spec);
        }

        let num_bins = fft_n / 2 + 1;
        let fdl = vec![vec![Complex64::new(0.0, 0.0); num_bins]; num_tail_parts.max(1)];

        Self {
            part_size: b,
            head_ir,
            head_non_zero,
            head_ring: vec![0.0; b],
            head_pos: 0,
            ir_parts,
            fdl,
            fdl_pos: 0,
            prev_block: vec![0.0; b],
            curr_block: vec![0.0; b],
            block_fill: 0,
            tail_out: vec![0.0; b],
            fft_time: r2c.make_input_vec(),
            fft_freq: r2c.make_output_vec(),
            fft_acc: vec![Complex64::new(0.0, 0.0); num_bins],
            scratch_fwd: r2c.make_scratch_vec(),
            scratch_inv: c2r.make_scratch_vec(),
            r2c,
            c2r,
        }
    }

    pub fn reset(&mut self) {
        self.head_ring.fill(0.0);
        self.head_pos = 0;
        for slot in &mut self.fdl {
            slot.fill(Complex64::new(0.0, 0.0));
        }
        self.fdl_pos = 0;
        self.prev_block.fill(0.0);
        self.curr_block.fill(0.0);
        self.block_fill = 0;
        self.tail_out.fill(0.0);
    }

    fn advance_fft_block(&mut self) {
        if self.ir_parts.is_empty() {
            return;
        }
        let b = self.part_size;
        self.fft_time[..b].copy_from_slice(&self.prev_block);
        self.fft_time[b..2 * b].copy_from_slice(&self.curr_block);
        let _ = self.r2c.process_with_scratch(
            &mut self.fft_time,
            &mut self.fft_freq,
            &mut self.scratch_fwd,
        );

        let num_parts = self.ir_parts.len();
        self.fdl[self.fdl_pos].copy_from_slice(&self.fft_freq);

        self.fft_acc.fill(Complex64::new(0.0, 0.0));
        for p in 0..num_parts {
            let fdl_idx = (self.fdl_pos + num_parts - p) % num_parts;
            let x_spec = &self.fdl[fdl_idx];
            let h_spec = &self.ir_parts[p];
            for k in 0..self.fft_acc.len() {
                self.fft_acc[k] += x_spec[k] * h_spec[k];
            }
        }

        self.fft_acc[0].im = 0.0;
        if let Some(last) = self.fft_acc.last_mut() {
            last.im = 0.0;
        }
        let _ = self.c2r.process_with_scratch(
            &mut self.fft_acc,
            &mut self.fft_time,
            &mut self.scratch_inv,
        );
        self.tail_out.copy_from_slice(&self.fft_time[b..2 * b]);

        self.fdl_pos = (self.fdl_pos + 1) % num_parts;
        self.prev_block.copy_from_slice(&self.curr_block);
    }

    #[inline]
    pub fn process_sample(&mut self, x: f64) -> f64 {
        let b = self.part_size;
        self.head_ring[self.head_pos] = x;

        let mut y = self.tail_out[self.block_fill];
        if self.head_non_zero {
            let mut idx = self.head_pos;
            for &h in &self.head_ir {
                y += self.head_ring[idx] * h;
                if idx == 0 {
                    idx = b - 1;
                } else {
                    idx -= 1;
                }
            }
        }

        self.head_pos += 1;
        if self.head_pos == b {
            self.head_pos = 0;
        }

        self.curr_block[self.block_fill] = x;
        self.block_fill += 1;
        if self.block_fill == b {
            self.advance_fft_block();
            self.block_fill = 0;
        }

        y
    }
}

fn generate_synthetic_room_ir(
    seconds: f64,
    pre_delay_ms: f64,
    hp_hz: f64,
    lp_hz: f64,
    seed: u64,
    sr: u32,
) -> (Vec<f64>, Vec<f64>) {
    let n = ((sr as f64) * seconds.clamp(0.08, 10.0)).round() as usize;
    let pre = ((sr as f64) * pre_delay_ms.max(0.0) * 0.001).round() as usize;
    let mut rng = ChaCha8Rng::seed_from_u64(seed);
    let mut ir_l = vec![0.0_f64; n];
    let mut ir_r = vec![0.0_f64; n];

    let mut next_gauss = || -> f64 {
        let u1 = rng.random::<f64>().max(1e-15);
        let u2 = rng.random::<f64>();
        (-2.0 * u1.ln()).sqrt() * (TAU * u2).cos()
    };

    for i in 0..n {
        let t = (i as f64) / (sr as f64);
        let env = (-6.91 * t / seconds.max(0.08)).exp();
        if i >= pre {
            ir_l[i] = next_gauss() * env;
            ir_r[i] = next_gauss() * env;
        }
    }

    let q = std::f64::consts::FRAC_1_SQRT_2;
    let mut hp_l = TptSvf::new();
    let mut hp_r = TptSvf::new();
    let mut lp_l = TptSvf::new();
    let mut lp_r = TptSvf::new();
    hp_l.set_params(SvfMode::Hp, hp_hz, q, 0.0, sr as f64);
    hp_r.set_params(SvfMode::Hp, hp_hz, q, 0.0, sr as f64);
    lp_l.set_params(SvfMode::Lp, lp_hz, q, 0.0, sr as f64);
    lp_r.set_params(SvfMode::Lp, lp_hz, q, 0.0, sr as f64);

    let mut e_l = 0.0;
    let mut e_r = 0.0;
    for i in 0..n {
        let fl = lp_l.process(hp_l.process(ir_l[i]));
        let fr = lp_r.process(hp_r.process(ir_r[i]));
        ir_l[i] = fl;
        ir_r[i] = fr;
        e_l += fl * fl;
        e_r += fr * fr;
    }

    let norm_l = e_l.sqrt().max(1e-12);
    let norm_r = e_r.sqrt().max(1e-12);
    for i in 0..n {
        ir_l[i] /= norm_l;
        ir_r[i] /= norm_r;
    }

    (ir_l, ir_r)
}

pub struct ConvRoomFx {
    id: String,
    seconds: f64,
    pre_delay_ms: f64,
    hp_hz: f64,
    lp_hz: f64,
    width: Param,
    seed: u64,
    ir_asset: Option<Arc<StereoBuffer>>,
    conv_l: PartitionedConvolver,
    conv_r: PartitionedConvolver,
    ev_width: ParamEvaluator,
    stats: RmsStats,
}

impl ConvRoomFx {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        id: String,
        seconds: f64,
        pre_delay_ms: f64,
        hp_hz: f64,
        lp_hz: f64,
        width: Param,
        seed: u64,
        ir_asset: Option<Arc<StereoBuffer>>,
        sr: u32,
        max_block_size: usize,
    ) -> Self {
        let (ir_l, ir_r) = Self::build_ir(seconds, pre_delay_ms, hp_hz, lp_hz, seed, &ir_asset, sr);
        Self {
            id,
            seconds,
            pre_delay_ms,
            hp_hz,
            lp_hz,
            width,
            seed,
            ir_asset,
            conv_l: PartitionedConvolver::new(&ir_l, 256),
            conv_r: PartitionedConvolver::new(&ir_r, 256),
            ev_width: ParamEvaluator::new(max_block_size),
            stats: RmsStats::default(),
        }
    }

    fn build_ir(
        seconds: f64,
        pre_delay_ms: f64,
        hp_hz: f64,
        lp_hz: f64,
        seed: u64,
        ir_asset: &Option<Arc<StereoBuffer>>,
        sr: u32,
    ) -> (Vec<f64>, Vec<f64>) {
        if let Some(buf) = ir_asset {
            let pre = ((sr as f64) * pre_delay_ms.max(0.0) * 0.001).round() as usize;
            let mut l = vec![0.0; pre + buf.len()];
            let mut r = vec![0.0; pre + buf.len()];
            l[pre..].copy_from_slice(&buf.left);
            r[pre..].copy_from_slice(&buf.right);
            let el: f64 = l.iter().map(|v| v * v).sum::<f64>().sqrt().max(1e-12);
            let er: f64 = r.iter().map(|v| v * v).sum::<f64>().sqrt().max(1e-12);
            let norm = 0.5 * (el + er);
            for v in &mut l {
                *v /= norm;
            }
            for v in &mut r {
                *v /= norm;
            }
            (l, r)
        } else {
            generate_synthetic_room_ir(seconds, pre_delay_ms, hp_hz, lp_hz, seed, sr)
        }
    }
}

impl AudioProcessor for ConvRoomFx {
    fn reset(&mut self, sample_rate: u32, max_block_size: usize) {
        let (ir_l, ir_r) = Self::build_ir(
            self.seconds,
            self.pre_delay_ms,
            self.hp_hz,
            self.lp_hz,
            self.seed,
            &self.ir_asset,
            sample_rate,
        );
        self.conv_l = PartitionedConvolver::new(&ir_l, 256);
        self.conv_r = PartitionedConvolver::new(&ir_r, 256);
        self.ev_width = ParamEvaluator::new(max_block_size);
        self.stats.reset();
    }

    fn process(&mut self, io: &mut StereoBlockMut<'_>, ctx: &ProcessContext<'_>) {
        let n = ctx.block_len;
        let w_b = self.ev_width.eval_block(&self.width, ctx, (0.0, 2.0));
        for i in 0..n {
            let il = io.left[i];
            let ir = io.right[i];
            self.stats.record_in(il, ir);
            let yl = self.conv_l.process_sample(il);
            let yr = self.conv_r.process_sample(ir);
            let w = w_b.at(i);
            let mid = 0.5 * (yl + yr);
            let side = 0.5 * (yl - yr) * w;
            let ol = mid + side;
            let or = mid - side;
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
            fx_type: "room".into(),
            latency_samples: 0,
            input_rms_dbfs: in_rms,
            output_rms_dbfs: out_rms,
            ..Default::default()
        }
    }
}

#[derive(Debug, Clone)]
struct AllpassDiffuser {
    buf: Vec<f64>,
    pos: usize,
    gain: f64,
}

impl AllpassDiffuser {
    fn new(len: usize, gain: f64) -> Self {
        Self {
            buf: vec![0.0; len.max(2)],
            pos: 0,
            gain,
        }
    }

    fn reset(&mut self) {
        self.buf.fill(0.0);
        self.pos = 0;
    }

    #[inline]
    fn process(&mut self, x: f64) -> f64 {
        let delayed = self.buf[self.pos];
        let v = flush_denormal(x + self.gain * delayed);
        self.buf[self.pos] = v;
        self.pos += 1;
        if self.pos == self.buf.len() {
            self.pos = 0;
        }
        delayed - self.gain * v
    }
}

#[inline]
fn hadamard_8(x: &mut [f64; 8]) {
    let mut t = [0.0_f64; 8];
    for i in (0..8).step_by(2) {
        t[i] = x[i] + x[i + 1];
        t[i + 1] = x[i] - x[i + 1];
    }
    for base in [0, 4] {
        for j in 0..2 {
            x[base + j] = t[base + j] + t[base + j + 2];
            x[base + j + 2] = t[base + j] - t[base + j + 2];
        }
    }
    let norm = 1.0 / (8.0_f64).sqrt();
    for j in 0..4 {
        let a = x[j];
        let b = x[j + 4];
        x[j] = (a + b) * norm;
        x[j + 4] = (a - b) * norm;
    }
}

const FDN_PRIMES_48K: [usize; 8] = [1151, 1453, 1789, 2131, 2503, 2909, 3347, 3821];

pub struct FdnRoomFx {
    id: String,
    seconds: f64,
    pre_delay_ms: f64,
    hp_hz: f64,
    lp_hz: f64,
    damping_hz: Param,
    width: Param,
    sr: f64,
    pre_delay: StereoIntDelay,
    diff_l: [AllpassDiffuser; 4],
    diff_r: [AllpassDiffuser; 4],
    lines: Vec<Vec<f64>>,
    line_pos: [usize; 8],
    line_lens: [usize; 8],
    damp_state: [f64; 8],
    lfo_phases: [f64; 8],
    hp_l: TptSvf,
    hp_r: TptSvf,
    lp_l: TptSvf,
    lp_r: TptSvf,
    ev_damp: ParamEvaluator,
    ev_width: ParamEvaluator,
    stats: RmsStats,
}

impl FdnRoomFx {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        id: String,
        seconds: f64,
        pre_delay_ms: f64,
        hp_hz: f64,
        lp_hz: f64,
        damping_hz: Param,
        width: Param,
        sr: u32,
        max_block_size: usize,
    ) -> Self {
        let mut s = Self {
            id,
            seconds: seconds.clamp(0.08, 10.0),
            pre_delay_ms: pre_delay_ms.clamp(0.0, 250.0),
            hp_hz,
            lp_hz,
            damping_hz,
            width,
            sr: sr as f64,
            pre_delay: StereoIntDelay::new(0),
            diff_l: [
                AllpassDiffuser::new(149, 0.55),
                AllpassDiffuser::new(211, 0.55),
                AllpassDiffuser::new(307, 0.50),
                AllpassDiffuser::new(431, 0.50),
            ],
            diff_r: [
                AllpassDiffuser::new(163, 0.55),
                AllpassDiffuser::new(229, 0.55),
                AllpassDiffuser::new(331, 0.50),
                AllpassDiffuser::new(449, 0.50),
            ],
            lines: Vec::new(),
            line_pos: [0; 8],
            line_lens: FDN_PRIMES_48K,
            damp_state: [0.0; 8],
            lfo_phases: [0.0; 8],
            hp_l: TptSvf::new(),
            hp_r: TptSvf::new(),
            lp_l: TptSvf::new(),
            lp_r: TptSvf::new(),
            ev_damp: ParamEvaluator::new(max_block_size),
            ev_width: ParamEvaluator::new(max_block_size),
            stats: RmsStats::default(),
        };
        s.reset(sr, max_block_size);
        s
    }
}

impl AudioProcessor for FdnRoomFx {
    fn reset(&mut self, sample_rate: u32, max_block_size: usize) {
        self.sr = sample_rate as f64;
        let sr_scale = self.sr / 48_000.0;
        let pre = ((self.pre_delay_ms * self.sr) / 1000.0).round() as usize;
        self.pre_delay = StereoIntDelay::new(pre);

        let dl_base = [149usize, 211, 307, 431];
        let dr_base = [163usize, 229, 331, 449];
        for i in 0..4 {
            let g = if i < 2 { 0.55 } else { 0.50 };
            self.diff_l[i] =
                AllpassDiffuser::new(((dl_base[i] as f64) * sr_scale).round() as usize, g);
            self.diff_r[i] =
                AllpassDiffuser::new(((dr_base[i] as f64) * sr_scale).round() as usize, g);
            self.diff_l[i].reset();
            self.diff_r[i].reset();
        }

        self.lines.clear();
        for (i, &p) in FDN_PRIMES_48K.iter().enumerate() {
            let len = (((p as f64) * sr_scale).round() as usize).max(64);
            self.line_lens[i] = len;
            self.lines.push(vec![0.0; len + 16]);
            self.line_pos[i] = 0;
            self.damp_state[i] = 0.0;
            self.lfo_phases[i] = (i as f64) * 0.125;
        }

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

        self.ev_damp = ParamEvaluator::new(max_block_size);
        self.ev_width = ParamEvaluator::new(max_block_size);
        self.stats.reset();
    }

    fn process(&mut self, io: &mut StereoBlockMut<'_>, ctx: &ProcessContext<'_>) {
        let n = ctx.block_len;
        let damp_b = self
            .ev_damp
            .eval_block(&self.damping_hz, ctx, (500.0, 20_000.0));
        let width_b = self.ev_width.eval_block(&self.width, ctx, (0.0, 2.0));

        let mut line_gains = [0.0_f64; 8];
        for (gain, &len) in line_gains.iter_mut().zip(&self.line_lens) {
            let d_sec = (len as f64) / self.sr;
            *gain = 10.0_f64.powf(-3.0 * d_sec / self.seconds).min(0.998);
        }
        let mod_rates = [0.19, 0.23, 0.29, 0.31, 0.37, 0.41, 0.43, 0.47];
        let mod_depth = 3.5 * (self.sr / 48_000.0);

        for i in 0..n {
            let il = io.left[i];
            let ir = io.right[i];
            self.stats.record_in(il, ir);

            let (pl, pr) = self.pre_delay.push_pop(il, ir);
            let mut dl = self.lp_l.process(self.hp_l.process(pl));
            let mut dr = self.lp_r.process(self.hp_r.process(pr));
            for d in &mut self.diff_l {
                dl = d.process(dl);
            }
            for d in &mut self.diff_r {
                dr = d.process(dr);
            }

            let damp_hz = damp_b.at(i);
            let damp_a = (-TAU * damp_hz / self.sr).exp();

            let mut taps = [0.0_f64; 8];
            for ch in 0..8 {
                let buf = &self.lines[ch];
                let cap = buf.len();
                let base_d = self.line_lens[ch] as f64;
                let m = (TAU * self.lfo_phases[ch]).sin() * mod_depth;
                self.lfo_phases[ch] =
                    (self.lfo_phases[ch] + mod_rates[ch] / self.sr).rem_euclid(1.0);
                let d = (base_d + m).clamp(4.0, (cap - 3) as f64);
                let d_int = d.floor() as usize;
                let frac = d - (d_int as f64);
                let idx0 = (self.line_pos[ch] + cap - d_int) % cap;
                let idx1 = (self.line_pos[ch] + cap - (d_int + 1)) % cap;
                let raw = buf[idx0] + (buf[idx1] - buf[idx0]) * frac;

                let lp = flush_denormal((1.0 - damp_a) * raw + damp_a * self.damp_state[ch]);
                self.damp_state[ch] = lp;
                taps[ch] = lp * line_gains[ch];
            }

            let mut mixed = taps;
            hadamard_8(&mut mixed);

            let in_scale = 0.25;
            for (ch, sample) in mixed.into_iter().enumerate() {
                let inj = if ch % 2 == 0 { dl } else { dr } * in_scale;
                let pos = self.line_pos[ch];
                self.lines[ch][pos] = sample + inj;
                self.line_pos[ch] = (pos + 1) % self.lines[ch].len();
            }

            let raw_l = 0.35 * (taps[0] - taps[2] + taps[4] - taps[6] + 0.5 * (taps[1] - taps[5]));
            let raw_r = 0.35 * (taps[1] - taps[3] + taps[5] - taps[7] + 0.5 * (taps[0] - taps[4]));
            let w = width_b.at(i);
            let mid = 0.5 * (raw_l + raw_r);
            let side = 0.5 * (raw_l - raw_r) * w;
            let ol = mid + side;
            let or = mid - side;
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
            fx_type: "room".into(),
            latency_samples: 0,
            input_rms_dbfs: in_rms,
            output_rms_dbfs: out_rms,
            ..Default::default()
        }
    }
}
