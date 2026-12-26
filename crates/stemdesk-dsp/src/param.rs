use stemdesk_schema::{Param, ProcessContext};

pub enum ParamBlock<'a> {
    Constant(f64),
    Varying(&'a [f64]),
}

impl<'a> ParamBlock<'a> {
    #[inline]
    pub fn at(&self, i: usize) -> f64 {
        match self {
            Self::Constant(v) => *v,
            Self::Varying(slice) => slice[i],
        }
    }

    #[inline]
    pub fn is_constant(&self) -> bool {
        matches!(self, Self::Constant(_))
    }
}

#[derive(Debug, Default, Clone)]
pub struct ParamEvaluator {
    scratch: Vec<f64>,
}

impl ParamEvaluator {
    pub fn new(max_block_size: usize) -> Self {
        Self {
            scratch: vec![0.0; max_block_size],
        }
    }

    pub fn eval_block(
        &mut self,
        param: &Param,
        ctx: &ProcessContext<'_>,
        bounds: (f64, f64),
    ) -> ParamBlock<'_> {
        if let Param::Scalar(v) = param {
            return ParamBlock::Constant(v.clamp(bounds.0, bounds.1));
        }
        let n = ctx.block_len;
        if self.scratch.len() < n {
            self.scratch.resize(n, 0.0);
        }
        let sr = ctx.sample_rate;
        let tm = ctx.tempo_map;
        for (i, slot) in self.scratch.iter_mut().enumerate().take(n) {
            let frame = (ctx.musical_start_frame + i as i64).max(0) as u64;
            let secs = tm.frame_to_seconds(frame, sr);
            let beat = tm.seconds_to_beat(secs);
            *slot = param.eval_at(beat, secs, bounds);
        }
        ParamBlock::Varying(&self.scratch[..n])
    }

    /// Returns `(sample_offset, value)` for every `CurveKind::Step` transition falling inside
    /// `[ctx.musical_start_frame, ctx.musical_start_frame + ctx.block_len)`.
    pub fn step_transition_offsets(param: &Param, ctx: &ProcessContext<'_>) -> Vec<(u32, f64)> {
        let beats = param.step_transition_beats();
        if beats.is_empty() || ctx.block_len == 0 {
            return Vec::new();
        }
        let sr = ctx.sample_rate;
        let tm = ctx.tempo_map;
        let start = ctx.musical_start_frame;
        let end = start + ctx.block_len as i64;
        let mut out = Vec::new();
        for b in beats {
            let f = tm.beat_to_frame(b, sr) as i64;
            if f >= start && f < end {
                let offset = (f - start) as u32;
                let secs = tm.beat_to_seconds(b);
                let val = param.eval_at(b, secs, (f64::NEG_INFINITY, f64::INFINITY));
                out.push((offset, val));
            }
        }
        out.sort_by_key(|&(off, _)| off);
        out
    }
}
