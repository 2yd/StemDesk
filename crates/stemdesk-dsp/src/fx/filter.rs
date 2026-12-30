use stemdesk_schema::{
    AudioProcessor, EqBandSpec, Param, ProcessContext, ProcessorTelemetry, StereoBlockMut, SvfMode,
    amp_to_db, db_to_amp,
};

use crate::dsp_core::{DcBlocker, Oversampler, TptSvf};
use crate::param::ParamEvaluator;

#[derive(Default, Clone, Copy)]
pub(crate) struct RmsStats {
    in_sq: f64,
    out_sq: f64,
    frames: u64,
}

impl RmsStats {
    pub(crate) fn reset(&mut self) {
        *self = Self::default();
    }

    #[inline]
    pub(crate) fn record_in(&mut self, l: f64, r: f64) {
        self.in_sq += l * l + r * r;
    }

    #[inline]
    pub(crate) fn record_out(&mut self, l: f64, r: f64) {
        self.out_sq += l * l + r * r;
        self.frames += 1;
    }

    pub(crate) fn finalize(&self) -> (Option<f64>, Option<f64>) {
        if self.frames == 0 {
            return (None, None);
        }
        let denom = 2.0 * (self.frames as f64);
        let in_rms = (self.in_sq / denom).sqrt();
        let out_rms = (self.out_sq / denom).sqrt();
        (
            Some(round2(amp_to_db(in_rms))),
            Some(round2(amp_to_db(out_rms))),
        )
    }
}

#[inline]
pub(crate) fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

pub struct FilterFx {
    id: String,
    fx_type: String,
    mode: SvfMode,
    hz: Param,
    q: Param,
    db: Param,
    stages: usize,
    sr: f64,
    svf_l: Vec<TptSvf>,
    svf_r: Vec<TptSvf>,
    ev_hz: ParamEvaluator,
    ev_q: ParamEvaluator,
    ev_db: ParamEvaluator,
    stats: RmsStats,
}

impl FilterFx {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        id: String,
        fx_type: String,
        mode: SvfMode,
        hz: Param,
        q: Param,
        db: Param,
        slope_db: u8,
        sr: u32,
        max_block_size: usize,
    ) -> Self {
        let stages = match mode {
            SvfMode::Lp | SvfMode::Hp | SvfMode::Bp => ((slope_db / 12) as usize).clamp(1, 4),
            _ => 1,
        };
        let mut s = Self {
            id,
            fx_type,
            mode,
            hz,
            q,
            db,
            stages,
            sr: sr as f64,
            svf_l: vec![TptSvf::new(); stages],
            svf_r: vec![TptSvf::new(); stages],
            ev_hz: ParamEvaluator::new(max_block_size),
            ev_q: ParamEvaluator::new(max_block_size),
            ev_db: ParamEvaluator::new(max_block_size),
            stats: RmsStats::default(),
        };
        s.reset(sr, max_block_size);
        s
    }
}

impl AudioProcessor for FilterFx {
    fn reset(&mut self, sample_rate: u32, max_block_size: usize) {
        self.sr = sample_rate as f64;
        for f in &mut self.svf_l {
            f.reset();
        }
        for f in &mut self.svf_r {
            f.reset();
        }
        self.ev_hz = ParamEvaluator::new(max_block_size);
        self.ev_q = ParamEvaluator::new(max_block_size);
        self.ev_db = ParamEvaluator::new(max_block_size);
        self.stats.reset();
    }

    fn process(&mut self, io: &mut StereoBlockMut<'_>, ctx: &ProcessContext<'_>) {
        let n = ctx.block_len;
        let max_hz = 0.49 * self.sr;
        let hz_b = self.ev_hz.eval_block(&self.hz, ctx, (5.0, max_hz));
        let q_b = self.ev_q.eval_block(&self.q, ctx, (0.05, 30.0));
        let db_b = self.ev_db.eval_block(&self.db, ctx, (-96.0, 36.0));

        let all_const = hz_b.is_constant() && q_b.is_constant() && db_b.is_constant();
        if all_const {
            let hz = hz_b.at(0);
            let q = q_b.at(0);
            let db = db_b.at(0);
            for s in 0..self.stages {
                self.svf_l[s].set_params(self.mode, hz, q, db, self.sr);
                self.svf_r[s].set_params(self.mode, hz, q, db, self.sr);
            }
            for i in 0..n {
                let mut l = io.left[i];
                let mut r = io.right[i];
                self.stats.record_in(l, r);
                for s in 0..self.stages {
                    l = self.svf_l[s].process(l);
                    r = self.svf_r[s].process(r);
                }
                io.left[i] = l;
                io.right[i] = r;
                self.stats.record_out(l, r);
            }
        } else {
            for i in 0..n {
                let hz = hz_b.at(i);
                let q = q_b.at(i);
                let db = db_b.at(i);
                let mut l = io.left[i];
                let mut r = io.right[i];
                self.stats.record_in(l, r);
                for s in 0..self.stages {
                    self.svf_l[s].set_params(self.mode, hz, q, db, self.sr);
                    self.svf_r[s].set_params(self.mode, hz, q, db, self.sr);
                    l = self.svf_l[s].process(l);
                    r = self.svf_r[s].process(r);
                }
                io.left[i] = l;
                io.right[i] = r;
                self.stats.record_out(l, r);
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
            fx_type: self.fx_type.clone(),
            latency_samples: 0,
            input_rms_dbfs: in_rms,
            output_rms_dbfs: out_rms,
            ..Default::default()
        }
    }
}

struct EqBandRuntime {
    mode: SvfMode,
    hz: Param,
    q: Param,
    db: Param,
    stages: usize,
    svf_l: Vec<TptSvf>,
    svf_r: Vec<TptSvf>,
    ev_hz: ParamEvaluator,
    ev_q: ParamEvaluator,
    ev_db: ParamEvaluator,
    hz_buf: Vec<f64>,
    q_buf: Vec<f64>,
    db_buf: Vec<f64>,
    all_const: bool,
}

impl EqBandRuntime {
    fn new(spec: EqBandSpec, max_block_size: usize) -> Self {
        let stages = match spec.mode {
            SvfMode::Lp | SvfMode::Hp | SvfMode::Bp => ((spec.slope_db / 12) as usize).clamp(1, 4),
            _ => 1,
        };
        let mbs = max_block_size.max(1);
        Self {
            mode: spec.mode,
            hz: spec.hz,
            q: spec.q,
            db: spec.db,
            stages,
            svf_l: vec![TptSvf::new(); stages],
            svf_r: vec![TptSvf::new(); stages],
            ev_hz: ParamEvaluator::new(mbs),
            ev_q: ParamEvaluator::new(mbs),
            ev_db: ParamEvaluator::new(mbs),
            hz_buf: vec![0.0; mbs],
            q_buf: vec![0.0; mbs],
            db_buf: vec![0.0; mbs],
            all_const: false,
        }
    }

    fn reset(&mut self, max_block_size: usize) {
        for f in self.svf_l.iter_mut().chain(self.svf_r.iter_mut()) {
            f.reset();
        }
        let mbs = max_block_size.max(1);
        self.ev_hz = ParamEvaluator::new(mbs);
        self.ev_q = ParamEvaluator::new(mbs);
        self.ev_db = ParamEvaluator::new(mbs);
        self.hz_buf.resize(mbs, 0.0);
        self.q_buf.resize(mbs, 0.0);
        self.db_buf.resize(mbs, 0.0);
    }

    fn eval_block(&mut self, ctx: &ProcessContext<'_>, max_hz: f64, sr_eff: f64) {
        let n = ctx.block_len;
        if self.hz_buf.len() < n {
            self.hz_buf.resize(n, 0.0);
            self.q_buf.resize(n, 0.0);
            self.db_buf.resize(n, 0.0);
        }
        let hz_b = self.ev_hz.eval_block(&self.hz, ctx, (5.0, max_hz));
        let q_b = self.ev_q.eval_block(&self.q, ctx, (0.05, 30.0));
        let db_b = self.ev_db.eval_block(&self.db, ctx, (-96.0, 36.0));
        self.all_const = hz_b.is_constant() && q_b.is_constant() && db_b.is_constant();
        if self.all_const {
            let hz = hz_b.at(0);
            let q = q_b.at(0);
            let db = db_b.at(0);
            for s in 0..self.stages {
                self.svf_l[s].set_params(self.mode, hz, q, db, sr_eff);
                self.svf_r[s].set_params(self.mode, hz, q, db, sr_eff);
            }
        } else {
            for i in 0..n {
                self.hz_buf[i] = hz_b.at(i);
                self.q_buf[i] = q_b.at(i);
                self.db_buf[i] = db_b.at(i);
            }
        }
    }
}

pub struct EqFx {
    id: String,
    bands: Vec<EqBandRuntime>,
    oversample: u8,
    sr: f64,
    os_l: Oversampler,
    os_r: Oversampler,
    stats: RmsStats,
}

impl EqFx {
    pub fn new(
        id: String,
        specs: Vec<EqBandSpec>,
        oversample: u8,
        sr: u32,
        max_block_size: usize,
    ) -> Self {
        let os_fac = if oversample == 2 { 2 } else { 1 };
        let bands = specs
            .into_iter()
            .map(|b| EqBandRuntime::new(b, max_block_size))
            .collect();
        Self {
            id,
            bands,
            oversample: os_fac,
            sr: sr as f64,
            os_l: Oversampler::new(os_fac),
            os_r: Oversampler::new(os_fac),
            stats: RmsStats::default(),
        }
    }
}

impl AudioProcessor for EqFx {
    fn reset(&mut self, sample_rate: u32, max_block_size: usize) {
        self.sr = sample_rate as f64;
        self.os_l.reset();
        self.os_r.reset();
        for b in &mut self.bands {
            b.reset(max_block_size);
        }
        self.stats.reset();
    }

    fn latency_samples(&self) -> usize {
        if self.oversample == 2 {
            self.os_l.latency_samples()
        } else {
            0
        }
    }

    fn process(&mut self, io: &mut StereoBlockMut<'_>, ctx: &ProcessContext<'_>) {
        let n = ctx.block_len;
        if n == 0 {
            return;
        }
        let max_hz = 0.49 * self.sr;
        let sr_eff = if self.oversample == 2 {
            2.0 * self.sr
        } else {
            self.sr
        };
        for b in &mut self.bands {
            b.eval_block(ctx, max_hz, sr_eff);
        }

        if self.oversample == 2 {
            for i in 0..n {
                let il = io.left[i];
                let ir = io.right[i];
                self.stats.record_in(il, ir);
                for b in &mut self.bands {
                    if !b.all_const {
                        let hz = b.hz_buf[i];
                        let q = b.q_buf[i];
                        let db = b.db_buf[i];
                        for s in 0..b.stages {
                            b.svf_l[s].set_params(b.mode, hz, q, db, sr_eff);
                            b.svf_r[s].set_params(b.mode, hz, q, db, sr_eff);
                        }
                    }
                }
                let bands = &mut self.bands;
                let ol = self.os_l.process_sample(il, |mut s| {
                    for b in bands.iter_mut() {
                        for st in &mut b.svf_l {
                            s = st.process(s);
                        }
                    }
                    s
                });
                let or = self.os_r.process_sample(ir, |mut s| {
                    for b in bands.iter_mut() {
                        for st in &mut b.svf_r {
                            s = st.process(s);
                        }
                    }
                    s
                });
                io.left[i] = ol;
                io.right[i] = or;
                self.stats.record_out(ol, or);
            }
        } else {
            for i in 0..n {
                let mut l = io.left[i];
                let mut r = io.right[i];
                self.stats.record_in(l, r);
                for b in &mut self.bands {
                    if !b.all_const {
                        let hz = b.hz_buf[i];
                        let q = b.q_buf[i];
                        let db = b.db_buf[i];
                        for s in 0..b.stages {
                            b.svf_l[s].set_params(b.mode, hz, q, db, sr_eff);
                            b.svf_r[s].set_params(b.mode, hz, q, db, sr_eff);
                        }
                    }
                    for s in 0..b.stages {
                        l = b.svf_l[s].process(l);
                        r = b.svf_r[s].process(r);
                    }
                }
                io.left[i] = l;
                io.right[i] = r;
                self.stats.record_out(l, r);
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
            fx_type: "eq".into(),
            latency_samples: self.latency_samples(),
            input_rms_dbfs: in_rms,
            output_rms_dbfs: out_rms,
            ..Default::default()
        }
    }
}

/// 2-stage cascaded resonant TPT-SVF lowpass matching `format: 1` `motion.py:lowpass`
/// (Stage 1 fixed Q = 0.87, Stage 2 Q = automated param), upgraded to smooth per-sample modulation.
pub struct SweepFx {
    id: String,
    hz: Param,
    q: Param,
    sr: f64,
    s1_l: TptSvf,
    s1_r: TptSvf,
    s2_l: TptSvf,
    s2_r: TptSvf,
    ev_hz: ParamEvaluator,
    ev_q: ParamEvaluator,
    stats: RmsStats,
}

impl SweepFx {
    pub fn new(id: String, hz: Param, q: Param, sr: u32, max_block_size: usize) -> Self {
        Self {
            id,
            hz,
            q,
            sr: sr as f64,
            s1_l: TptSvf::new(),
            s1_r: TptSvf::new(),
            s2_l: TptSvf::new(),
            s2_r: TptSvf::new(),
            ev_hz: ParamEvaluator::new(max_block_size),
            ev_q: ParamEvaluator::new(max_block_size),
            stats: RmsStats::default(),
        }
    }
}

impl AudioProcessor for SweepFx {
    fn reset(&mut self, sample_rate: u32, max_block_size: usize) {
        self.sr = sample_rate as f64;
        self.s1_l.reset();
        self.s1_r.reset();
        self.s2_l.reset();
        self.s2_r.reset();
        self.ev_hz = ParamEvaluator::new(max_block_size);
        self.ev_q = ParamEvaluator::new(max_block_size);
        self.stats.reset();
    }

    fn process(&mut self, io: &mut StereoBlockMut<'_>, ctx: &ProcessContext<'_>) {
        let n = ctx.block_len;
        let hz_b = self.ev_hz.eval_block(&self.hz, ctx, (20.0, 0.49 * self.sr));
        let q_b = self.ev_q.eval_block(&self.q, ctx, (0.4, 10.0));
        for i in 0..n {
            let hz = hz_b.at(i);
            let q = q_b.at(i);
            self.s1_l.set_params(SvfMode::Lp, hz, 0.87, 0.0, self.sr);
            self.s1_r.set_params(SvfMode::Lp, hz, 0.87, 0.0, self.sr);
            self.s2_l.set_params(SvfMode::Lp, hz, q, 0.0, self.sr);
            self.s2_r.set_params(SvfMode::Lp, hz, q, 0.0, self.sr);

            let il = io.left[i];
            let ir = io.right[i];
            self.stats.record_in(il, ir);
            let ol = self.s2_l.process(self.s1_l.process(il));
            let or = self.s2_r.process(self.s1_r.process(ir));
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
            fx_type: "sweep".into(),
            latency_samples: 0,
            input_rms_dbfs: in_rms,
            output_rms_dbfs: out_rms,
            ..Default::default()
        }
    }
}

pub struct GainFx {
    id: String,
    db: Param,
    ev_db: ParamEvaluator,
    stats: RmsStats,
}

impl GainFx {
    pub fn new(id: String, db: Param, max_block_size: usize) -> Self {
        Self {
            id,
            db,
            ev_db: ParamEvaluator::new(max_block_size),
            stats: RmsStats::default(),
        }
    }
}

impl AudioProcessor for GainFx {
    fn reset(&mut self, _sr: u32, max_block_size: usize) {
        self.ev_db = ParamEvaluator::new(max_block_size);
        self.stats.reset();
    }

    fn process(&mut self, io: &mut StereoBlockMut<'_>, ctx: &ProcessContext<'_>) {
        let n = ctx.block_len;
        let db_b = self.ev_db.eval_block(&self.db, ctx, (-120.0, 36.0));
        if db_b.is_constant() {
            let g = db_to_amp(db_b.at(0));
            for i in 0..n {
                let il = io.left[i];
                let ir = io.right[i];
                self.stats.record_in(il, ir);
                let ol = il * g;
                let or = ir * g;
                io.left[i] = ol;
                io.right[i] = or;
                self.stats.record_out(ol, or);
            }
        } else {
            for i in 0..n {
                let g = db_to_amp(db_b.at(i));
                let il = io.left[i];
                let ir = io.right[i];
                self.stats.record_in(il, ir);
                let ol = il * g;
                let or = ir * g;
                io.left[i] = ol;
                io.right[i] = or;
                self.stats.record_out(ol, or);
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
            fx_type: "gain".into(),
            latency_samples: 0,
            input_rms_dbfs: in_rms,
            output_rms_dbfs: out_rms,
            ..Default::default()
        }
    }
}

pub struct WidthFx {
    id: String,
    amount: Param,
    ev_amt: ParamEvaluator,
    stats: RmsStats,
}

impl WidthFx {
    pub fn new(id: String, amount: Param, max_block_size: usize) -> Self {
        Self {
            id,
            amount,
            ev_amt: ParamEvaluator::new(max_block_size),
            stats: RmsStats::default(),
        }
    }
}

impl AudioProcessor for WidthFx {
    fn reset(&mut self, _sr: u32, max_block_size: usize) {
        self.ev_amt = ParamEvaluator::new(max_block_size);
        self.stats.reset();
    }

    fn process(&mut self, io: &mut StereoBlockMut<'_>, ctx: &ProcessContext<'_>) {
        let n = ctx.block_len;
        let a_b = self.ev_amt.eval_block(&self.amount, ctx, (0.0, 3.0));
        for i in 0..n {
            let amt = a_b.at(i);
            let il = io.left[i];
            let ir = io.right[i];
            self.stats.record_in(il, ir);
            let mid = 0.5 * (il + ir);
            let side = 0.5 * (il - ir) * amt;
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
            fx_type: "width".into(),
            latency_samples: 0,
            input_rms_dbfs: in_rms,
            output_rms_dbfs: out_rms,
            ..Default::default()
        }
    }
}

pub struct DcBlockFx {
    id: String,
    hz: f64,
    dc_l: DcBlocker,
    dc_r: DcBlocker,
    stats: RmsStats,
}

impl DcBlockFx {
    pub fn new(id: String, hz: f64, sr: u32) -> Self {
        Self {
            id,
            hz,
            dc_l: DcBlocker::new(hz, sr as f64),
            dc_r: DcBlocker::new(hz, sr as f64),
            stats: RmsStats::default(),
        }
    }
}

impl AudioProcessor for DcBlockFx {
    fn reset(&mut self, sample_rate: u32, _max_block_size: usize) {
        self.dc_l = DcBlocker::new(self.hz, sample_rate as f64);
        self.dc_r = DcBlocker::new(self.hz, sample_rate as f64);
        self.stats.reset();
    }

    fn process(&mut self, io: &mut StereoBlockMut<'_>, ctx: &ProcessContext<'_>) {
        for i in 0..ctx.block_len {
            let il = io.left[i];
            let ir = io.right[i];
            self.stats.record_in(il, ir);
            let ol = self.dc_l.process(il);
            let or = self.dc_r.process(ir);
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
            fx_type: "dc_block".into(),
            latency_samples: 0,
            input_rms_dbfs: in_rms,
            output_rms_dbfs: out_rms,
            ..Default::default()
        }
    }
}
