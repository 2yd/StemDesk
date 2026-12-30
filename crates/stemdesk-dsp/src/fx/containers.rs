use stemdesk_schema::{
    AudioProcessor, CanonicalFx, CanonicalFxBranch, CanonicalMidSideChannel, Param, ProcessContext,
    ProcessorTelemetry, StereoBlockMut, StereoBlockRef, db_to_amp,
};

use crate::DspError;
use crate::dsp_core::{Lr4Crossover3, StereoIntDelay};
use crate::fx::build_processor;
use crate::fx::filter::RmsStats;
use crate::inst::AssetBank;
use crate::param::ParamEvaluator;

struct CompiledSlot {
    proc: Box<dyn AudioProcessor>,
    has_sidechain: bool,
    latency: usize,
    sc_delay: StereoIntDelay,
}

struct CompiledBranch {
    slots: Vec<CompiledSlot>,
    branch_latency: usize,
    align_delay: StereoIntDelay,
    gain: Param,
    pan: Param,
    mute: bool,
    phase_invert: bool,
    ev_gain: ParamEvaluator,
    ev_pan: ParamEvaluator,
    work_l: Vec<f64>,
    work_r: Vec<f64>,
    sc_work_l: Vec<f64>,
    sc_work_r: Vec<f64>,
}

impl CompiledBranch {
    fn from_branch(
        spec: &CanonicalFxBranch,
        sr: u32,
        max_block_size: usize,
        assets: &AssetBank,
    ) -> Result<Self, DspError> {
        Self::build(
            &spec.fx,
            spec.gain.clone(),
            spec.pan.clone(),
            spec.mute,
            spec.phase_invert,
            sr,
            max_block_size,
            assets,
        )
    }

    fn from_ms_channel(
        spec: &CanonicalMidSideChannel,
        sr: u32,
        max_block_size: usize,
        assets: &AssetBank,
    ) -> Result<Self, DspError> {
        Self::build(
            &spec.fx,
            spec.gain.clone(),
            Param::Scalar(0.0),
            spec.mute,
            false,
            sr,
            max_block_size,
            assets,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn build(
        fx_specs: &[CanonicalFx],
        gain: Param,
        pan: Param,
        mute: bool,
        phase_invert: bool,
        sr: u32,
        max_block_size: usize,
        assets: &AssetBank,
    ) -> Result<Self, DspError> {
        let mut slots = Vec::new();
        let mut cur_lat = 0usize;
        if !mute {
            slots.reserve(fx_specs.len());
            for f in fx_specs {
                if f.bypass {
                    continue;
                }
                let proc = build_processor(f, sr, max_block_size, assets)?;
                let latency = proc.latency_samples();
                let has_sidechain = f.sidechain.is_some();
                let sc_delay = StereoIntDelay::new(if has_sidechain { cur_lat } else { 0 });
                slots.push(CompiledSlot {
                    proc,
                    has_sidechain,
                    latency,
                    sc_delay,
                });
                cur_lat += latency;
            }
        }
        let mbs = if mute { 0 } else { max_block_size.max(1) };
        Ok(Self {
            slots,
            branch_latency: cur_lat,
            align_delay: StereoIntDelay::new(0),
            gain,
            pan,
            mute,
            phase_invert,
            ev_gain: ParamEvaluator::new(mbs),
            ev_pan: ParamEvaluator::new(mbs),
            work_l: vec![0.0; mbs],
            work_r: vec![0.0; mbs],
            sc_work_l: vec![0.0; mbs],
            sc_work_r: vec![0.0; mbs],
        })
    }

    fn reset(&mut self, sr: u32, max_block_size: usize) {
        if self.mute {
            self.branch_latency = 0;
            self.align_delay = StereoIntDelay::new(0);
            return;
        }
        let mut cur_lat = 0usize;
        for slot in &mut self.slots {
            slot.proc.reset(sr, max_block_size);
            slot.latency = slot.proc.latency_samples();
            slot.sc_delay = StereoIntDelay::new(if slot.has_sidechain { cur_lat } else { 0 });
            cur_lat += slot.latency;
        }
        self.branch_latency = cur_lat;
        let mbs = max_block_size.max(1);
        self.ev_gain = ParamEvaluator::new(mbs);
        self.ev_pan = ParamEvaluator::new(mbs);
        self.work_l.resize(mbs, 0.0);
        self.work_r.resize(mbs, 0.0);
        self.sc_work_l.resize(mbs, 0.0);
        self.sc_work_r.resize(mbs, 0.0);
    }

    fn set_container_latency(&mut self, container_latency: usize) {
        let pad = if self.mute {
            0
        } else {
            container_latency.saturating_sub(self.branch_latency)
        };
        self.align_delay = StereoIntDelay::new(pad);
    }

    fn ensure_len(&mut self, n: usize) {
        if self.work_l.len() < n {
            self.work_l.resize(n, 0.0);
            self.work_r.resize(n, 0.0);
            self.sc_work_l.resize(n, 0.0);
            self.sc_work_r.resize(n, 0.0);
        }
    }

    /// Processes `work_l[..n]` / `work_r[..n]` through this branch's serial FX chain,
    /// aligns to `container_latency`, and applies PDC-aligned branch `gain`, `pan`, and polarity.
    fn process_in_place(
        &mut self,
        ctx: &ProcessContext<'_>,
        container_latency: usize,
        apply_pan: bool,
    ) {
        let n = ctx.block_len;
        let mut cur_lat = 0usize;
        for slot in &mut self.slots {
            let aligned_sc = if slot.has_sidechain {
                if let Some(sc) = ctx.sidechain {
                    if slot.sc_delay.is_empty() {
                        Some(sc)
                    } else {
                        for i in 0..n {
                            let (sl, sr_s) = slot.sc_delay.push_pop(sc.left[i], sc.right[i]);
                            self.sc_work_l[i] = sl;
                            self.sc_work_r[i] = sr_s;
                        }
                        Some(StereoBlockRef {
                            left: &self.sc_work_l[..n],
                            right: &self.sc_work_r[..n],
                        })
                    }
                } else {
                    None
                }
            } else {
                None
            };

            let slot_ctx = ProcessContext {
                sample_rate: ctx.sample_rate,
                musical_start_frame: ctx.musical_start_frame - (cur_lat as i64),
                block_len: n,
                tempo_map: ctx.tempo_map,
                sidechain: aligned_sc,
            };
            let mut blk = StereoBlockMut {
                left: &mut self.work_l[..n],
                right: &mut self.work_r[..n],
            };
            slot.proc.process(&mut blk, &slot_ctx);
            cur_lat += slot.latency;
        }

        if !self.align_delay.is_empty() {
            for i in 0..n {
                let (dl, dr) = self.align_delay.push_pop(self.work_l[i], self.work_r[i]);
                self.work_l[i] = dl;
                self.work_r[i] = dr;
            }
        }

        let post_ctx = ProcessContext {
            sample_rate: ctx.sample_rate,
            musical_start_frame: ctx.musical_start_frame - (container_latency as i64),
            block_len: n,
            tempo_map: ctx.tempo_map,
            sidechain: None,
        };
        let gain_b = self
            .ev_gain
            .eval_block(&self.gain, &post_ctx, (-120.0, 24.0));
        let sign = if self.phase_invert { -1.0 } else { 1.0 };

        if apply_pan {
            let pan_b = self.ev_pan.eval_block(&self.pan, &post_ctx, (-1.0, 1.0));
            if gain_b.is_constant() && pan_b.is_constant() {
                let amp = db_to_amp(gain_b.at(0)) * sign;
                let p = pan_b.at(0).clamp(-1.0, 1.0);
                let lg = amp * (1.0 - p).max(0.0).sqrt();
                let rg = amp * (1.0 + p).max(0.0).sqrt();
                for i in 0..n {
                    self.work_l[i] *= lg;
                    self.work_r[i] *= rg;
                }
            } else {
                for i in 0..n {
                    let amp = db_to_amp(gain_b.at(i)) * sign;
                    let p = pan_b.at(i).clamp(-1.0, 1.0);
                    self.work_l[i] *= amp * (1.0 - p).max(0.0).sqrt();
                    self.work_r[i] *= amp * (1.0 + p).max(0.0).sqrt();
                }
            }
        } else if gain_b.is_constant() {
            let amp = db_to_amp(gain_b.at(0)) * sign;
            if (amp - 1.0).abs() > 1e-12 {
                for i in 0..n {
                    self.work_l[i] *= amp;
                    self.work_r[i] *= amp;
                }
            }
        } else {
            for i in 0..n {
                let amp = db_to_amp(gain_b.at(i)) * sign;
                self.work_l[i] *= amp;
                self.work_r[i] *= amp;
            }
        }
    }

    fn reset_telemetry(&mut self) {
        for slot in &mut self.slots {
            slot.proc.reset_telemetry();
        }
    }

    fn take_error(&mut self) -> Option<String> {
        for slot in &mut self.slots {
            if let Some(err) = slot.proc.take_error() {
                return Some(err);
            }
        }
        None
    }
}

/// Phase-aligned Parallel FX Rack with optional PDC-aligned dry pass-through (`dry_db`)
/// and per-branch gain, pan, mute, polarity invert, and sidechain delay alignment.
pub struct ParallelFx {
    id: String,
    dry_db: Option<Param>,
    dry_delay: StereoIntDelay,
    ev_dry: ParamEvaluator,
    branches: Vec<CompiledBranch>,
    container_latency: usize,
    in_l: Vec<f64>,
    in_r: Vec<f64>,
    stats: RmsStats,
}

impl ParallelFx {
    pub fn new(
        id: String,
        dry_db: Option<Param>,
        branch_specs: &[CanonicalFxBranch],
        sr: u32,
        max_block_size: usize,
        assets: &AssetBank,
    ) -> Result<Self, DspError> {
        let mut branches = Vec::with_capacity(branch_specs.len());
        let mut container_latency = 0usize;
        for b in branch_specs {
            let cb = CompiledBranch::from_branch(b, sr, max_block_size, assets)?;
            if !cb.mute {
                container_latency = container_latency.max(cb.branch_latency);
            }
            branches.push(cb);
        }
        for b in &mut branches {
            b.set_container_latency(container_latency);
        }
        let mbs = max_block_size.max(1);
        Ok(Self {
            id,
            dry_db,
            dry_delay: StereoIntDelay::new(container_latency),
            ev_dry: ParamEvaluator::new(mbs),
            branches,
            container_latency,
            in_l: vec![0.0; mbs],
            in_r: vec![0.0; mbs],
            stats: RmsStats::default(),
        })
    }
}

impl AudioProcessor for ParallelFx {
    fn reset(&mut self, sample_rate: u32, max_block_size: usize) {
        let mut container_latency = 0usize;
        for b in &mut self.branches {
            b.reset(sample_rate, max_block_size);
            if !b.mute {
                container_latency = container_latency.max(b.branch_latency);
            }
        }
        for b in &mut self.branches {
            b.set_container_latency(container_latency);
        }
        self.container_latency = container_latency;
        self.dry_delay = StereoIntDelay::new(container_latency);
        let mbs = max_block_size.max(1);
        self.ev_dry = ParamEvaluator::new(mbs);
        self.in_l.resize(mbs, 0.0);
        self.in_r.resize(mbs, 0.0);
        self.stats.reset();
    }

    fn latency_samples(&self) -> usize {
        self.container_latency
    }

    fn process(&mut self, io: &mut StereoBlockMut<'_>, ctx: &ProcessContext<'_>) {
        let n = ctx.block_len;
        if n == 0 {
            return;
        }
        if self.in_l.len() < n {
            self.in_l.resize(n, 0.0);
            self.in_r.resize(n, 0.0);
        }

        for i in 0..n {
            let il = io.left[i];
            let ir = io.right[i];
            self.stats.record_in(il, ir);
            self.in_l[i] = il;
            self.in_r[i] = ir;
        }

        io.left[..n].fill(0.0);
        io.right[..n].fill(0.0);

        if let Some(ref dry_p) = self.dry_db {
            let dry_ctx = ProcessContext {
                sample_rate: ctx.sample_rate,
                musical_start_frame: ctx.musical_start_frame - (self.container_latency as i64),
                block_len: n,
                tempo_map: ctx.tempo_map,
                sidechain: None,
            };
            let dry_b = self.ev_dry.eval_block(dry_p, &dry_ctx, (-120.0, 24.0));
            for i in 0..n {
                let (dl, dr) = self.dry_delay.push_pop(self.in_l[i], self.in_r[i]);
                let g = db_to_amp(dry_b.at(i));
                io.left[i] += dl * g;
                io.right[i] += dr * g;
            }
        }

        for b in &mut self.branches {
            if b.mute {
                continue;
            }
            b.ensure_len(n);
            b.work_l[..n].copy_from_slice(&self.in_l[..n]);
            b.work_r[..n].copy_from_slice(&self.in_r[..n]);
            b.process_in_place(ctx, self.container_latency, true);
            for i in 0..n {
                io.left[i] += b.work_l[i];
                io.right[i] += b.work_r[i];
            }
        }

        for i in 0..n {
            self.stats.record_out(io.left[i], io.right[i]);
        }
    }

    fn reset_telemetry(&mut self) {
        self.stats.reset();
        for b in &mut self.branches {
            b.reset_telemetry();
        }
    }

    fn telemetry(&self) -> ProcessorTelemetry {
        let (in_rms, out_rms) = self.stats.finalize();
        ProcessorTelemetry {
            fx_id: self.id.clone(),
            fx_type: "parallel".into(),
            latency_samples: self.latency_samples(),
            input_rms_dbfs: in_rms,
            output_rms_dbfs: out_rms,
            ..Default::default()
        }
    }

    fn take_error(&mut self) -> Option<String> {
        for b in &mut self.branches {
            if let Some(err) = b.take_error() {
                return Some(err);
            }
        }
        None
    }
}

/// Phase-coherent 3-band LR4 Multiband Split FX Container with internal per-band PDC
/// and phase-matched LR4 dry/wet blending (`0 dB` flat unity at any `wet`).
pub struct MultibandSplitFx {
    id: String,
    low_hz: f64,
    high_hz: f64,
    xover_l: Lr4Crossover3,
    xover_r: Lr4Crossover3,
    low: CompiledBranch,
    mid: CompiledBranch,
    high: CompiledBranch,
    wet: Param,
    ev_wet: ParamEvaluator,
    dry_lr4_delay: StereoIntDelay,
    dry_l: Vec<f64>,
    dry_r: Vec<f64>,
    container_latency: usize,
    stats: RmsStats,
}

impl MultibandSplitFx {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        id: String,
        low_hz: f64,
        high_hz: f64,
        low_spec: &CanonicalFxBranch,
        mid_spec: &CanonicalFxBranch,
        high_spec: &CanonicalFxBranch,
        wet: Param,
        sr: u32,
        max_block_size: usize,
        assets: &AssetBank,
    ) -> Result<Self, DspError> {
        let mut low = CompiledBranch::from_branch(low_spec, sr, max_block_size, assets)?;
        let mut mid = CompiledBranch::from_branch(mid_spec, sr, max_block_size, assets)?;
        let mut high = CompiledBranch::from_branch(high_spec, sr, max_block_size, assets)?;
        let mut container_latency = 0usize;
        for b in [&low, &mid, &high] {
            if !b.mute {
                container_latency = container_latency.max(b.branch_latency);
            }
        }
        low.set_container_latency(container_latency);
        mid.set_container_latency(container_latency);
        high.set_container_latency(container_latency);
        let mbs = max_block_size.max(1);
        Ok(Self {
            id,
            low_hz,
            high_hz,
            xover_l: Lr4Crossover3::new(low_hz, high_hz, sr as f64),
            xover_r: Lr4Crossover3::new(low_hz, high_hz, sr as f64),
            low,
            mid,
            high,
            wet,
            ev_wet: ParamEvaluator::new(mbs),
            dry_lr4_delay: StereoIntDelay::new(container_latency),
            dry_l: vec![0.0; mbs],
            dry_r: vec![0.0; mbs],
            container_latency,
            stats: RmsStats::default(),
        })
    }
}

impl AudioProcessor for MultibandSplitFx {
    fn reset(&mut self, sample_rate: u32, max_block_size: usize) {
        self.xover_l = Lr4Crossover3::new(self.low_hz, self.high_hz, sample_rate as f64);
        self.xover_r = Lr4Crossover3::new(self.low_hz, self.high_hz, sample_rate as f64);
        self.low.reset(sample_rate, max_block_size);
        self.mid.reset(sample_rate, max_block_size);
        self.high.reset(sample_rate, max_block_size);
        let mut container_latency = 0usize;
        for b in [&self.low, &self.mid, &self.high] {
            if !b.mute {
                container_latency = container_latency.max(b.branch_latency);
            }
        }
        self.low.set_container_latency(container_latency);
        self.mid.set_container_latency(container_latency);
        self.high.set_container_latency(container_latency);
        self.container_latency = container_latency;
        self.dry_lr4_delay = StereoIntDelay::new(container_latency);
        let mbs = max_block_size.max(1);
        self.ev_wet = ParamEvaluator::new(mbs);
        self.dry_l.resize(mbs, 0.0);
        self.dry_r.resize(mbs, 0.0);
        self.stats.reset();
    }

    fn latency_samples(&self) -> usize {
        self.container_latency
    }

    fn process(&mut self, io: &mut StereoBlockMut<'_>, ctx: &ProcessContext<'_>) {
        let n = ctx.block_len;
        if n == 0 {
            return;
        }
        if self.dry_l.len() < n {
            self.dry_l.resize(n, 0.0);
            self.dry_r.resize(n, 0.0);
        }
        if !self.low.mute {
            self.low.ensure_len(n);
        }
        if !self.mid.mute {
            self.mid.ensure_len(n);
        }
        if !self.high.mute {
            self.high.ensure_len(n);
        }

        for i in 0..n {
            let il = io.left[i];
            let ir = io.right[i];
            self.stats.record_in(il, ir);

            let (ll, ml, hl) = self.xover_l.split(il);
            let (lr, mr, hr) = self.xover_r.split(ir);
            if !self.low.mute {
                self.low.work_l[i] = ll;
                self.low.work_r[i] = lr;
            }
            if !self.mid.mute {
                self.mid.work_l[i] = ml;
                self.mid.work_r[i] = mr;
            }
            if !self.high.mute {
                self.high.work_l[i] = hl;
                self.high.work_r[i] = hr;
            }

            let (dl, dr) = self.dry_lr4_delay.push_pop(ll + ml + hl, lr + mr + hr);
            self.dry_l[i] = dl;
            self.dry_r[i] = dr;
        }

        io.left[..n].fill(0.0);
        io.right[..n].fill(0.0);

        for band in [&mut self.low, &mut self.mid, &mut self.high] {
            if band.mute {
                continue;
            }
            band.process_in_place(ctx, self.container_latency, true);
            for i in 0..n {
                io.left[i] += band.work_l[i];
                io.right[i] += band.work_r[i];
            }
        }

        let wet_ctx = ProcessContext {
            sample_rate: ctx.sample_rate,
            musical_start_frame: ctx.musical_start_frame - (self.container_latency as i64),
            block_len: n,
            tempo_map: ctx.tempo_map,
            sidechain: None,
        };
        let wet_b = self.ev_wet.eval_block(&self.wet, &wet_ctx, (0.0, 1.0));
        for i in 0..n {
            let w = wet_b.at(i);
            let ol = self.dry_l[i] + (io.left[i] - self.dry_l[i]) * w;
            let or = self.dry_r[i] + (io.right[i] - self.dry_r[i]) * w;
            io.left[i] = ol;
            io.right[i] = or;
            self.stats.record_out(ol, or);
        }
    }

    fn reset_telemetry(&mut self) {
        self.stats.reset();
        self.low.reset_telemetry();
        self.mid.reset_telemetry();
        self.high.reset_telemetry();
    }

    fn telemetry(&self) -> ProcessorTelemetry {
        let (in_rms, out_rms) = self.stats.finalize();
        ProcessorTelemetry {
            fx_id: self.id.clone(),
            fx_type: "multiband_split".into(),
            latency_samples: self.latency_samples(),
            input_rms_dbfs: in_rms,
            output_rms_dbfs: out_rms,
            ..Default::default()
        }
    }

    fn take_error(&mut self) -> Option<String> {
        self.low
            .take_error()
            .or_else(|| self.mid.take_error())
            .or_else(|| self.high.take_error())
    }
}

/// Classic unity-sum Mid/Side FX Container (`M = 0.5*(L+R)`, `S = 0.5*(L-R)`, `L = M+S`, `R = M-S`)
/// with exact internal Mid/Side branch PDC and external sidechain delay alignment.
pub struct MidSideFx {
    id: String,
    mid: CompiledBranch,
    side: CompiledBranch,
    container_latency: usize,
    stats: RmsStats,
}

impl MidSideFx {
    pub fn new(
        id: String,
        mid_spec: &CanonicalMidSideChannel,
        side_spec: &CanonicalMidSideChannel,
        sr: u32,
        max_block_size: usize,
        assets: &AssetBank,
    ) -> Result<Self, DspError> {
        let mut mid = CompiledBranch::from_ms_channel(mid_spec, sr, max_block_size, assets)?;
        let mut side = CompiledBranch::from_ms_channel(side_spec, sr, max_block_size, assets)?;
        let mut container_latency = 0usize;
        for b in [&mid, &side] {
            if !b.mute {
                container_latency = container_latency.max(b.branch_latency);
            }
        }
        mid.set_container_latency(container_latency);
        side.set_container_latency(container_latency);
        Ok(Self {
            id,
            mid,
            side,
            container_latency,
            stats: RmsStats::default(),
        })
    }
}

impl AudioProcessor for MidSideFx {
    fn reset(&mut self, sample_rate: u32, max_block_size: usize) {
        self.mid.reset(sample_rate, max_block_size);
        self.side.reset(sample_rate, max_block_size);
        let mut container_latency = 0usize;
        for b in [&self.mid, &self.side] {
            if !b.mute {
                container_latency = container_latency.max(b.branch_latency);
            }
        }
        self.mid.set_container_latency(container_latency);
        self.side.set_container_latency(container_latency);
        self.container_latency = container_latency;
        self.stats.reset();
    }

    fn latency_samples(&self) -> usize {
        self.container_latency
    }

    fn process(&mut self, io: &mut StereoBlockMut<'_>, ctx: &ProcessContext<'_>) {
        let n = ctx.block_len;
        if n == 0 {
            return;
        }
        if !self.mid.mute {
            self.mid.ensure_len(n);
        }
        if !self.side.mute {
            self.side.ensure_len(n);
        }

        for i in 0..n {
            let il = io.left[i];
            let ir = io.right[i];
            self.stats.record_in(il, ir);
            let m = 0.5 * (il + ir);
            let s = 0.5 * (il - ir);
            if !self.mid.mute {
                self.mid.work_l[i] = m;
                self.mid.work_r[i] = m;
            }
            if !self.side.mute {
                self.side.work_l[i] = s;
                self.side.work_r[i] = s;
            }
        }

        if !self.mid.mute {
            self.mid
                .process_in_place(ctx, self.container_latency, false);
        }
        if !self.side.mute {
            self.side
                .process_in_place(ctx, self.container_latency, false);
        }

        for i in 0..n {
            let m_out = if self.mid.mute {
                0.0
            } else {
                0.5 * (self.mid.work_l[i] + self.mid.work_r[i])
            };
            let s_out = if self.side.mute {
                0.0
            } else {
                0.5 * (self.side.work_l[i] + self.side.work_r[i])
            };
            let ol = m_out + s_out;
            let or = m_out - s_out;
            io.left[i] = ol;
            io.right[i] = or;
            self.stats.record_out(ol, or);
        }
    }

    fn reset_telemetry(&mut self) {
        self.stats.reset();
        self.mid.reset_telemetry();
        self.side.reset_telemetry();
    }

    fn telemetry(&self) -> ProcessorTelemetry {
        let (in_rms, out_rms) = self.stats.finalize();
        ProcessorTelemetry {
            fx_id: self.id.clone(),
            fx_type: "mid_side".into(),
            latency_samples: self.latency_samples(),
            input_rms_dbfs: in_rms,
            output_rms_dbfs: out_rms,
            ..Default::default()
        }
    }

    fn take_error(&mut self) -> Option<String> {
        self.mid.take_error().or_else(|| self.side.take_error())
    }
}
