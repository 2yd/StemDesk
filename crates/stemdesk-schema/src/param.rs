use std::f64::consts::TAU;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::error::SchemaError;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CurveKind {
    #[default]
    Linear,
    Exp,
    Log,
    Step,
    SCurve,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Breakpoint {
    pub beat: f64,
    pub value: f64,
    #[serde(default)]
    pub curve: CurveKind,
    #[serde(default)]
    pub tension: Option<f64>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LfoShape {
    #[default]
    Sine,
    Triangle,
    SawUp,
    SawDown,
    Square,
    SampleAndHold,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum LfoRate {
    Beats { beats: f64 },
    Hz { hz: f64 },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LfoSpec {
    #[serde(default)]
    pub shape: LfoShape,
    pub rate: LfoRate,
    #[serde(default)]
    pub center: f64,
    pub depth: f64,
    #[serde(default)]
    pub phase: f64,
    #[serde(default)]
    pub seed: u64,
    #[serde(default)]
    pub clamp: Option<[f64; 2]>,
}

impl LfoSpec {
    pub fn validate(&self, name: &str) -> Result<(), SchemaError> {
        match self.rate {
            LfoRate::Beats { beats } if !beats.is_finite() || beats <= 0.0 => {
                return Err(SchemaError::validation(format!(
                    "{name}: LFO rate.beats must be finite and > 0, got {beats}"
                )));
            }
            LfoRate::Hz { hz } if !hz.is_finite() || hz <= 0.0 => {
                return Err(SchemaError::validation(format!(
                    "{name}: LFO rate.hz must be finite and > 0, got {hz}"
                )));
            }
            _ => {}
        }
        if !self.center.is_finite() {
            return Err(SchemaError::validation(format!(
                "{name}: LFO center must be finite"
            )));
        }
        if !self.depth.is_finite() || self.depth < 0.0 {
            return Err(SchemaError::validation(format!(
                "{name}: LFO depth must be finite and >= 0, got {}",
                self.depth
            )));
        }
        if !self.phase.is_finite() {
            return Err(SchemaError::validation(format!(
                "{name}: LFO phase must be finite"
            )));
        }
        if let Some([lo, hi]) = self.clamp
            && (!lo.is_finite() || !hi.is_finite() || lo > hi)
        {
            return Err(SchemaError::validation(format!(
                "{name}: LFO clamp must be finite with lo <= hi"
            )));
        }
        Ok(())
    }

    /// Evaluates LFO bipolar waveform in `[-1.0, 1.0]` at `(beat, seconds)`.
    pub fn eval_unit(&self, beat: f64, seconds: f64) -> f64 {
        let cycles = match self.rate {
            LfoRate::Beats { beats } => beat / beats,
            LfoRate::Hz { hz } => seconds * hz,
        } + self.phase;
        let frac = cycles.rem_euclid(1.0);
        match self.shape {
            LfoShape::Sine => (TAU * frac).sin(),
            LfoShape::Triangle => {
                if frac < 0.25 {
                    4.0 * frac
                } else if frac < 0.75 {
                    2.0 - 4.0 * frac
                } else {
                    4.0 * frac - 4.0
                }
            }
            LfoShape::SawUp => 2.0 * frac - 1.0,
            LfoShape::SawDown => 1.0 - 2.0 * frac,
            LfoShape::Square => {
                if frac < 0.5 {
                    1.0
                } else {
                    -1.0
                }
            }
            LfoShape::SampleAndHold => {
                let step = cycles.floor() as i64 as u64;
                let h = splitmix64(self.seed ^ step.wrapping_mul(0x9E37_79B9_7F4A_7C15));
                // Map u64 uniformly to [-1.0, 1.0]
                let unit = ((h >> 11) as f64) * (1.0 / ((1_u64 << 53) as f64));
                2.0 * unit - 1.0
            }
        }
    }

    pub fn eval_offset(&self, beat: f64, seconds: f64) -> f64 {
        self.center + self.depth * self.eval_unit(beat, seconds)
    }
}

#[inline]
fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationCurve {
    pub points: Vec<Breakpoint>,
    #[serde(default)]
    pub lfo: Option<LfoSpec>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LfoOnlySpec {
    pub lfo: LfoSpec,
}

/// Unified first-class automatable parameter: scalar, v1 `[[beat, val]]`,
/// rich multi-curve breakpoints (with optional additive LFO), or standalone LFO.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum Param {
    Scalar(f64),
    LegacyPoints(Vec<[f64; 2]>),
    Curve(AutomationCurve),
    LfoOnly(LfoOnlySpec),
}

impl Default for Param {
    fn default() -> Self {
        Self::Scalar(0.0)
    }
}

impl Param {
    pub fn scalar(v: f64) -> Self {
        Self::Scalar(v)
    }

    /// Returns `Some(v)` when this parameter evaluates to a time-invariant constant.
    pub fn as_constant(&self) -> Option<f64> {
        match self {
            Self::Scalar(v) => Some(*v),
            Self::LegacyPoints(pts) if pts.len() == 1 => Some(pts[0][1]),
            Self::LegacyPoints(pts)
                if !pts.is_empty() && pts.iter().all(|p| (p[1] - pts[0][1]).abs() == 0.0) =>
            {
                Some(pts[0][1])
            }
            Self::Curve(c) if c.lfo.is_none() && c.points.len() == 1 => Some(c.points[0].value),
            Self::Curve(c)
                if c.lfo.is_none()
                    && !c.points.is_empty()
                    && c.points
                        .iter()
                        .all(|p| (p.value - c.points[0].value).abs() == 0.0) =>
            {
                Some(c.points[0].value)
            }
            Self::LfoOnly(l) if l.lfo.depth == 0.0 => {
                let v = match l.lfo.clamp {
                    Some([lo, hi]) if lo <= hi => l.lfo.center.clamp(lo, hi),
                    _ => l.lfo.center,
                };
                Some(v)
            }
            _ => None,
        }
    }

    pub fn is_constant_approx(&self, target: f64, eps: f64) -> bool {
        self.as_constant()
            .is_some_and(|v| (v - target).abs() <= eps)
    }

    pub fn validate(&self, lo: f64, hi: f64, name: &str) -> Result<(), SchemaError> {
        match self {
            Self::Scalar(v) => validate_finite_range(*v, lo, hi, name),
            Self::LegacyPoints(pts) => {
                if pts.is_empty() {
                    return Err(SchemaError::validation(format!("{name}: empty automation")));
                }
                let mut prev = -1.0_f64;
                for [beat, val] in pts {
                    validate_finite_range(*beat, 0.0, 1e6, "beat")?;
                    if *beat <= prev {
                        return Err(SchemaError::validation(format!(
                            "{name}: automation beats must strictly increase"
                        )));
                    }
                    validate_finite_range(*val, lo, hi, name)?;
                    prev = *beat;
                }
                Ok(())
            }
            Self::Curve(c) => {
                if c.points.is_empty() {
                    return Err(SchemaError::validation(format!(
                        "{name}: automation points must not be empty"
                    )));
                }
                let mut prev_beat = -1.0_f64;
                let mut prev_curve: Option<CurveKind> = None;
                let mut same_beat_run = 0usize;
                for pt in &c.points {
                    validate_finite_range(pt.beat, 0.0, 1e6, "beat")?;
                    if pt.beat < prev_beat {
                        return Err(SchemaError::validation(format!(
                            "{name}: automation beats must not decrease"
                        )));
                    }
                    if pt.beat == prev_beat {
                        same_beat_run += 1;
                        if prev_curve != Some(CurveKind::Step) || same_beat_run > 1 {
                            return Err(SchemaError::validation(format!(
                                "{name}: duplicate automation beat {} is only allowed once immediately after a `step` breakpoint",
                                pt.beat
                            )));
                        }
                    } else {
                        same_beat_run = 0;
                    }
                    validate_finite_range(pt.value, lo, hi, name)?;
                    if let Some(k) = pt.tension {
                        validate_finite_range(k, 0.25, 16.0, "tension")?;
                    }
                    prev_beat = pt.beat;
                    prev_curve = Some(pt.curve);
                }
                if let Some(lfo) = &c.lfo {
                    lfo.validate(name)?;
                }
                Ok(())
            }
            Self::LfoOnly(spec) => {
                spec.lfo.validate(name)?;
                validate_finite_range(spec.lfo.center, lo, hi, name)?;
                Ok(())
            }
        }
    }

    /// Evaluates the parameter at `(beat, seconds)` clamped to `lfo.clamp` intersected with `bounds`.
    pub fn eval_at(&self, beat: f64, seconds: f64, bounds: (f64, f64)) -> f64 {
        let (mut lo, mut hi) = bounds;
        let raw = match self {
            Self::Scalar(v) => *v,
            Self::LegacyPoints(pts) => eval_legacy_points(pts, beat),
            Self::Curve(c) => {
                let base = eval_breakpoints(&c.points, beat);
                if let Some(lfo) = &c.lfo {
                    if let Some([c_lo, c_hi]) = lfo.clamp {
                        lo = lo.max(c_lo);
                        hi = hi.min(c_hi);
                    }
                    base + lfo.eval_offset(beat, seconds)
                } else {
                    base
                }
            }
            Self::LfoOnly(spec) => {
                if let Some([c_lo, c_hi]) = spec.lfo.clamp {
                    lo = lo.max(c_lo);
                    hi = hi.min(c_hi);
                }
                spec.lfo.eval_offset(beat, seconds)
            }
        };
        if lo <= hi {
            raw.clamp(lo, hi)
        } else {
            raw.clamp(bounds.0, bounds.1)
        }
    }

    /// Returns sorted musical beats where `CurveKind::Step` transitions occur.
    pub fn step_transition_beats(&self) -> Vec<f64> {
        let mut out = Vec::new();
        if let Self::Curve(c) = self {
            for win in c.points.windows(2) {
                if win[0].curve == CurveKind::Step {
                    out.push(win[1].beat);
                }
            }
        }
        out
    }
}

fn eval_legacy_points(pts: &[[f64; 2]], beat: f64) -> f64 {
    if pts.is_empty() {
        return 0.0;
    }
    if beat <= pts[0][0] {
        return pts[0][1];
    }
    let last = pts[pts.len() - 1];
    if beat >= last[0] {
        return last[1];
    }
    let idx = pts.partition_point(|p| p[0] <= beat).saturating_sub(1);
    let [b0, v0] = pts[idx];
    let [b1, v1] = pts[idx + 1];
    let u = (beat - b0) / (b1 - b0);
    v0 + (v1 - v0) * u
}

pub fn eval_breakpoints(pts: &[Breakpoint], beat: f64) -> f64 {
    if pts.is_empty() {
        return 0.0;
    }
    if beat < pts[0].beat {
        return pts[0].value;
    }
    let last = &pts[pts.len() - 1];
    if beat >= last.beat {
        return last.value;
    }
    let idx = pts.partition_point(|p| p.beat <= beat).saturating_sub(1);
    let p0 = &pts[idx];
    let p1 = &pts[idx + 1];
    let u = ((beat - p0.beat) / (p1.beat - p0.beat)).clamp(0.0, 1.0);
    interpolate_segment(p0.value, p1.value, u, p0.curve, p0.tension)
}

pub fn interpolate_segment(
    v0: f64,
    v1: f64,
    u: f64,
    curve: CurveKind,
    tension: Option<f64>,
) -> f64 {
    match curve {
        CurveKind::Linear => v0 + (v1 - v0) * u,
        CurveKind::Step => {
            if u < 1.0 {
                v0
            } else {
                v1
            }
        }
        CurveKind::SCurve => {
            let s = u * u * (3.0 - 2.0 * u);
            v0 + (v1 - v0) * s
        }
        CurveKind::Exp => {
            if v0 > 0.0 && v1 > 0.0 && tension.is_none() {
                v0 * (v1 / v0).powf(u)
            } else {
                let k = tension.unwrap_or(4.0);
                if !k.is_finite() || k.abs() < 1e-6 {
                    v0 + (v1 - v0) * u
                } else {
                    let k = k.clamp(-64.0, 64.0);
                    let shaped = (k * u).exp_m1() / k.exp_m1();
                    v0 + (v1 - v0) * shaped
                }
            }
        }
        CurveKind::Log => {
            let k = tension.unwrap_or(4.0);
            if !k.is_finite() || k.abs() < 1e-6 {
                v0 + (v1 - v0) * u
            } else {
                let k = k.clamp(-64.0, 64.0);
                let shaped = 1.0 - (k * (1.0 - u)).exp_m1() / k.exp_m1();
                v0 + (v1 - v0) * shaped
            }
        }
    }
}

pub fn validate_finite_range(v: f64, lo: f64, hi: f64, name: &str) -> Result<(), SchemaError> {
    if !v.is_finite() || v < lo || v > hi {
        return Err(SchemaError::OutOfRange {
            field: name.to_owned(),
            min: lo,
            max: hi,
            actual: v,
        });
    }
    Ok(())
}

/// Input for a modular synth node parameter: either a reference to another node's output
/// signal (`NodeRef`) or a static/automated `Param`.
/// Unambiguous because `Param` never deserializes from a plain JSON string (#10).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum SignalOrParam {
    NodeRef(String),
    Param(Param),
}

impl SignalOrParam {
    pub fn scalar(v: f64) -> Self {
        Self::Param(Param::Scalar(v))
    }
}

/// Result of applying a local linear automation ramp over `[start_beat, end_beat]`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct LinearRampOutcome {
    pub param: Param,
    pub start_beat: f64,
    pub end_beat: f64,
    pub from: f64,
    pub to: f64,
    pub points_before: usize,
    pub points_after: usize,
    pub value_at_start_before: f64,
    pub value_at_start_after: f64,
    pub value_at_end_before: f64,
    pub value_at_end_after: f64,
    pub discontinuous_start: bool,
    pub discontinuous_end: bool,
}

/// Applies a local linear automation ramp over `[start_beat, end_beat]` while preserving exact
/// evaluated values strictly outside `[start_beat, end_beat]`.
///
/// Rules:
/// - Rejects `LfoOnly` or `Curve` with `lfo.is_some()` (`UNSUPPORTED_AUTOMATION_TRANSFORM:`).
/// - Rejects if any positive-length segment touching or overlapping `[start_beat, end_beat]`
///   (`p0.beat <= end_beat && p1.beat >= start_beat`) is nonlinear (`curve != Linear` or
///   `tension.is_some()`), or if a zero-length step discontinuity lies strictly inside
///   `(start_beat, end_beat)`. Nonlinear segments strictly outside `[start_beat, end_beat]`
///   are preserved intact.
/// - Converts `Scalar(v)` into a linear breakpoint curve preserving constant `v` outside
///   `[start_beat, end_beat]`.
/// - When `from` is `None`, defaults `from` to the exact original value at `start_beat`.
/// - When `from != v_left_limit` (for `start_beat > 0`) or `to != v_right_limit`, emits a valid
///   same-beat `CurveKind::Step` boundary pair so all `t < start_beat` and `t >= end_beat`
///   remain mathematically identical to the original parameter while `t in [start_beat, end_beat)`
///   ramps linearly from `from` toward `to`.
pub fn apply_linear_local_ramp(
    param: &Param,
    start_beat: f64,
    end_beat: f64,
    from: Option<f64>,
    to: f64,
) -> Result<LinearRampOutcome, SchemaError> {
    if !start_beat.is_finite() || !(0.0..=1e6).contains(&start_beat) {
        return Err(SchemaError::validation(format!(
            "UNSUPPORTED_AUTOMATION_TRANSFORM: invalid start_beat {start_beat} (expected finite 0..=1e6)"
        )));
    }
    if !end_beat.is_finite() || !(0.0..=1e6).contains(&end_beat) || end_beat <= start_beat {
        return Err(SchemaError::validation(format!(
            "UNSUPPORTED_AUTOMATION_TRANSFORM: end_beat ({end_beat}) must be finite, <= 1e6, and > start_beat ({start_beat})"
        )));
    }
    if !to.is_finite() {
        return Err(SchemaError::validation(format!(
            "UNSUPPORTED_AUTOMATION_TRANSFORM: non-finite ramp target `to` ({to})"
        )));
    }
    if let Some(f) = from
        && !f.is_finite()
    {
        return Err(SchemaError::validation(format!(
            "UNSUPPORTED_AUTOMATION_TRANSFORM: non-finite ramp start `from` ({f})"
        )));
    }

    match param {
        Param::LfoOnly(_) => {
            return Err(SchemaError::validation(
                "UNSUPPORTED_AUTOMATION_TRANSFORM: cannot apply local linear ramp to an LFO-only parameter",
            ));
        }
        Param::Curve(c) if c.lfo.is_some() => {
            return Err(SchemaError::validation(
                "UNSUPPORTED_AUTOMATION_TRANSFORM: cannot apply local linear ramp to an LFO-modulated automation curve",
            ));
        }
        _ => {}
    }

    param.validate(-1e12, 1e12, "param")?;

    let (pts, points_before): (Vec<Breakpoint>, usize) = match param {
        Param::Scalar(v) => (
            vec![Breakpoint {
                beat: 0.0,
                value: *v,
                curve: CurveKind::Linear,
                tension: None,
            }],
            0,
        ),
        Param::LegacyPoints(list) => (
            list.iter()
                .map(|&[beat, value]| Breakpoint {
                    beat,
                    value,
                    curve: CurveKind::Linear,
                    tension: None,
                })
                .collect(),
            list.len(),
        ),
        Param::Curve(c) => (c.points.clone(), c.points.len()),
        Param::LfoOnly(_) => unreachable!(),
    };

    // Reject any nonlinear segment overlapping or touching [start_beat, end_beat],
    // or any zero-length step discontinuity strictly inside (start_beat, end_beat).
    for win in pts.windows(2) {
        let p0 = &win[0];
        let p1 = &win[1];
        if p0.beat <= end_beat && p1.beat >= start_beat {
            if p0.beat == p1.beat {
                if p0.beat > start_beat && p0.beat < end_beat {
                    return Err(SchemaError::validation(format!(
                        "UNSUPPORTED_AUTOMATION_TRANSFORM: step discontinuity at beat {} lies inside [{start_beat}, {end_beat}]",
                        p0.beat
                    )));
                }
            } else if p0.curve != CurveKind::Linear || p0.tension.is_some() {
                return Err(SchemaError::validation(format!(
                    "UNSUPPORTED_AUTOMATION_TRANSFORM: nonlinear segment ({:?}, tension {:?}) on [{}, {}] overlaps or touches [{start_beat}, {end_beat}]",
                    p0.curve, p0.tension, p0.beat, p1.beat
                )));
            }
        }
    }

    let value_at_start_before = eval_breakpoints(&pts, start_beat);
    let value_at_end_before = eval_breakpoints(&pts, end_beat);

    // Exact left-hand limit as t -> start_beat^- (honors any existing step pair at start_beat)
    let v_before_start = pts
        .windows(2)
        .find(|w| w[0].beat == start_beat && w[1].beat == start_beat)
        .map_or(value_at_start_before, |w| w[0].value);
    // Right-hand limit as t -> end_beat^+ (eval_breakpoints is right-continuous)
    let v_after_end = value_at_end_before;

    let ramp_from = from.unwrap_or(value_at_start_before);
    let discontinuous_start = start_beat > 0.0 && (ramp_from - v_before_start).abs() > 1e-12;
    let discontinuous_end = (to - v_after_end).abs() > 1e-12;

    let mut left_pts: Vec<Breakpoint> = pts
        .iter()
        .filter(|p| p.beat < start_beat)
        .cloned()
        .collect();
    let right_pts: Vec<Breakpoint> = pts.iter().filter(|p| p.beat > end_beat).cloned().collect();

    // If original curve ended strictly before start_beat (constant hold into [start_beat, ...]),
    // clear any unused curve/tension on that old tail point so the connecting segment is linear.
    if !left_pts.is_empty()
        && pts.iter().all(|p| p.beat < start_beat)
        && let Some(last_left) = left_pts.last_mut()
    {
        last_left.curve = CurveKind::Linear;
        last_left.tension = None;
    }

    let mut out: Vec<Breakpoint> = Vec::with_capacity(left_pts.len() + right_pts.len() + 5);
    out.extend(left_pts);

    if discontinuous_start {
        // Ensure a point strictly before start_beat exists so both Rust & JS evaluators
        // hold `v_before_start` for t < start_beat and jump cleanly to `ramp_from` at start_beat.
        if out.is_empty() {
            out.push(Breakpoint {
                beat: 0.0,
                value: v_before_start,
                curve: CurveKind::Linear,
                tension: None,
            });
        }
        out.push(Breakpoint {
            beat: start_beat,
            value: v_before_start,
            curve: CurveKind::Step,
            tension: None,
        });
    }
    out.push(Breakpoint {
        beat: start_beat,
        value: ramp_from,
        curve: CurveKind::Linear,
        tension: None,
    });

    if discontinuous_end {
        out.push(Breakpoint {
            beat: end_beat,
            value: to,
            curve: CurveKind::Step,
            tension: None,
        });
        out.push(Breakpoint {
            beat: end_beat,
            value: v_after_end,
            curve: CurveKind::Linear,
            tension: None,
        });
    } else {
        out.push(Breakpoint {
            beat: end_beat,
            value: to,
            curve: CurveKind::Linear,
            tension: None,
        });
    }

    out.extend(right_pts);

    let value_at_start_after = eval_breakpoints(&out, start_beat);
    let value_at_end_after = eval_breakpoints(&out, end_beat);
    let points_after = out.len();
    let new_param = Param::Curve(AutomationCurve {
        points: out,
        lfo: None,
    });
    new_param.validate(-1e12, 1e12, "ramp")?;

    Ok(LinearRampOutcome {
        param: new_param,
        start_beat,
        end_beat,
        from: ramp_from,
        to,
        points_before,
        points_after,
        value_at_start_before,
        value_at_start_after,
        value_at_end_before,
        value_at_end_after,
        discontinuous_start,
        discontinuous_end,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn eval_no_lfo(p: &Param, beat: f64) -> f64 {
        p.eval_at(beat, 0.0, (-1e12, 1e12))
    }

    #[test]
    fn test_same_beat_step_validation_and_eval() {
        // Valid single same-beat step pair
        let valid = Param::Curve(AutomationCurve {
            points: vec![
                Breakpoint {
                    beat: 0.0,
                    value: 0.0,
                    curve: CurveKind::Linear,
                    tension: None,
                },
                Breakpoint {
                    beat: 4.0,
                    value: 0.0,
                    curve: CurveKind::Step,
                    tension: None,
                },
                Breakpoint {
                    beat: 4.0,
                    value: 10.0,
                    curve: CurveKind::Linear,
                    tension: None,
                },
                Breakpoint {
                    beat: 8.0,
                    value: 20.0,
                    curve: CurveKind::Linear,
                    tension: None,
                },
            ],
            lfo: None,
        });
        assert!(valid.validate(-100.0, 100.0, "test").is_ok());
        assert!((eval_no_lfo(&valid, 3.999) - 0.0).abs() < 1e-12);
        assert!((eval_no_lfo(&valid, 4.0) - 10.0).abs() < 1e-12);
        assert!((eval_no_lfo(&valid, 6.0) - 15.0).abs() < 1e-12);
        assert_eq!(valid.step_transition_beats(), vec![4.0]);

        // Duplicate beat after non-step curve MUST be rejected
        let dup_linear = Param::Curve(AutomationCurve {
            points: vec![
                Breakpoint {
                    beat: 4.0,
                    value: 0.0,
                    curve: CurveKind::Linear,
                    tension: None,
                },
                Breakpoint {
                    beat: 4.0,
                    value: 10.0,
                    curve: CurveKind::Linear,
                    tension: None,
                },
            ],
            lfo: None,
        });
        assert!(dup_linear.validate(-100.0, 100.0, "test").is_err());

        // Three points at the exact same beat MUST be rejected even with Step
        let triple_step = Param::Curve(AutomationCurve {
            points: vec![
                Breakpoint {
                    beat: 4.0,
                    value: 0.0,
                    curve: CurveKind::Step,
                    tension: None,
                },
                Breakpoint {
                    beat: 4.0,
                    value: 5.0,
                    curve: CurveKind::Step,
                    tension: None,
                },
                Breakpoint {
                    beat: 4.0,
                    value: 10.0,
                    curve: CurveKind::Linear,
                    tension: None,
                },
            ],
            lfo: None,
        });
        assert!(triple_step.validate(-100.0, 100.0, "test").is_err());

        // LegacyPoints still rejects duplicate beats
        let dup_legacy = Param::LegacyPoints(vec![[4.0, 0.0], [4.0, 10.0]]);
        assert!(dup_legacy.validate(-100.0, 100.0, "test").is_err());

        // First step-pair right at beat 0 evaluates right-continuously to the post-step value (-3)
        let first_step_zero = Param::Curve(AutomationCurve {
            points: vec![
                Breakpoint {
                    beat: 0.0,
                    value: -12.0,
                    curve: CurveKind::Step,
                    tension: None,
                },
                Breakpoint {
                    beat: 0.0,
                    value: -3.0,
                    curve: CurveKind::Linear,
                    tension: None,
                },
            ],
            lfo: None,
        });
        assert!(first_step_zero.validate(-100.0, 100.0, "test").is_ok());
        assert!((eval_no_lfo(&first_step_zero, 0.0) - (-3.0)).abs() < 1e-12);
        assert!((eval_no_lfo(&first_step_zero, 1.0) - (-3.0)).abs() < 1e-12);

        // First step-pair at beat 4 holds -12 before 4, jumps to -3 at 4, ramps to 0 at 8
        let first_step_four = Param::Curve(AutomationCurve {
            points: vec![
                Breakpoint {
                    beat: 4.0,
                    value: -12.0,
                    curve: CurveKind::Step,
                    tension: None,
                },
                Breakpoint {
                    beat: 4.0,
                    value: -3.0,
                    curve: CurveKind::Linear,
                    tension: None,
                },
                Breakpoint {
                    beat: 8.0,
                    value: 0.0,
                    curve: CurveKind::Linear,
                    tension: None,
                },
            ],
            lfo: None,
        });
        assert!(first_step_four.validate(-100.0, 100.0, "test").is_ok());
        assert!((eval_no_lfo(&first_step_four, 3.999) - (-12.0)).abs() < 1e-12);
        assert!((eval_no_lfo(&first_step_four, 4.0) - (-3.0)).abs() < 1e-12);
        assert!((eval_no_lfo(&first_step_four, 6.0) - (-1.5)).abs() < 1e-12);
        assert!((eval_no_lfo(&first_step_four, 8.0) - 0.0).abs() < 1e-12);
    }

    #[test]
    fn test_apply_linear_local_ramp_from_scalar_continuous_and_discontinuous() {
        let base = Param::Scalar(-6.0);

        // Continuous start (from=None -> -6.0) to -1.0 over [4.0, 8.0]
        let r1 = apply_linear_local_ramp(&base, 4.0, 8.0, None, -1.0).unwrap();
        assert_eq!(r1.points_before, 0);
        assert!(!r1.discontinuous_start);
        assert!(r1.discontinuous_end);
        assert!((r1.from - (-6.0)).abs() < 1e-12);
        assert!((r1.value_at_start_after - (-6.0)).abs() < 1e-12);
        assert!((r1.value_at_end_after - (-6.0)).abs() < 1e-12);
        for t in [0.0, 1.5, 3.9999, 8.0, 8.0001, 12.0, 20.0] {
            assert!(
                (eval_no_lfo(&r1.param, t) - (-6.0)).abs() < 1e-6,
                "outside mismatch at t={t}: {}",
                eval_no_lfo(&r1.param, t)
            );
        }
        for step in 0..40 {
            let t = 4.0 + (step as f64) * 0.1;
            let expected = -6.0 + (-1.0 - (-6.0)) * ((t - 4.0) / 4.0);
            assert!(
                (eval_no_lfo(&r1.param, t) - expected).abs() < 1e-6,
                "inside mismatch at t={t}"
            );
        }

        // Discontinuous both ends: from=-12.0, to=0.0 over [4.0, 8.0]
        let r2 = apply_linear_local_ramp(&base, 4.0, 8.0, Some(-12.0), 0.0).unwrap();
        assert!(r2.discontinuous_start);
        assert!(r2.discontinuous_end);
        assert!((r2.value_at_start_before - (-6.0)).abs() < 1e-12);
        assert!((r2.value_at_start_after - (-12.0)).abs() < 1e-12);
        assert!((r2.value_at_end_before - (-6.0)).abs() < 1e-12);
        assert!((r2.value_at_end_after - (-6.0)).abs() < 1e-12);
        for t in [0.0, 2.0, 3.9999, 8.0, 8.0001, 16.0] {
            assert!(
                (eval_no_lfo(&r2.param, t) - (-6.0)).abs() < 1e-6,
                "outside mismatch at t={t}: {}",
                eval_no_lfo(&r2.param, t)
            );
        }
        for step in 0..40 {
            let t = 4.0 + (step as f64) * 0.1;
            let expected = -12.0 + 12.0 * ((t - 4.0) / 4.0);
            assert!((eval_no_lfo(&r2.param, t) - expected).abs() < 1e-6);
        }

        // Re-ramping the exact same [4.0, 8.0] window composes idempotently!
        let r3 = apply_linear_local_ramp(&r2.param, 4.0, 8.0, Some(-3.0), 3.0).unwrap();
        assert_eq!(r3.points_after, r2.points_after);
        for t in [0.0, 3.9999, 8.0, 12.0] {
            assert!((eval_no_lfo(&r3.param, t) - (-6.0)).abs() < 1e-6);
        }
        assert!((eval_no_lfo(&r3.param, 4.0) - (-3.0)).abs() < 1e-6);
        assert!((eval_no_lfo(&r3.param, 6.0) - 0.0).abs() < 1e-6);
    }

    #[test]
    fn test_apply_linear_local_ramp_replaces_interior_and_preserves_linear_outside() {
        // Linear curve with interior breakpoints inside [4, 8] and sloped segments outside
        let base = Param::LegacyPoints(vec![
            [0.0, 0.0],
            [2.0, 2.0],
            [5.0, 9.0],
            [7.0, 1.0],
            [10.0, 10.0],
            [16.0, 4.0],
        ]);

        // Continuous start (from=None), discontinuous end (to=20.0)
        let r = apply_linear_local_ramp(&base, 4.0, 8.0, None, 20.0).unwrap();
        assert_eq!(r.points_before, 6);
        assert!(!r.discontinuous_start);
        assert!(r.discontinuous_end);

        // Dense checks strictly outside [4, 8]: must match `base` within 1e-6
        for i in 0..40 {
            let t = (i as f64) * 0.1; // 0.0 .. 3.9
            assert!(
                (eval_no_lfo(&r.param, t) - eval_no_lfo(&base, t)).abs() < 1e-6,
                "left outside mismatch at t={t}"
            );
        }
        for i in 80..=160 {
            let t = (i as f64) * 0.1; // 8.0 .. 16.0
            assert!(
                (eval_no_lfo(&r.param, t) - eval_no_lfo(&base, t)).abs() < 1e-6,
                "right outside mismatch at t={t}: got {} vs {}",
                eval_no_lfo(&r.param, t),
                eval_no_lfo(&base, t)
            );
        }

        // Dense checks inside [4, 8): exact linear ramp from v(4) to 20.0
        let v4 = eval_no_lfo(&base, 4.0);
        for i in 0..40 {
            let t = 4.0 + (i as f64) * 0.1;
            let expected = v4 + (20.0 - v4) * ((t - 4.0) / 4.0);
            assert!(
                (eval_no_lfo(&r.param, t) - expected).abs() < 1e-6,
                "inside mismatch at t={t}"
            );
        }
    }

    #[test]
    fn test_apply_linear_local_ramp_rejections_and_strictly_outside_nonlinear() {
        // 1. LfoOnly and Curve+LFO rejected
        let lfo_only = Param::LfoOnly(LfoOnlySpec {
            lfo: LfoSpec {
                shape: LfoShape::Sine,
                rate: LfoRate::Beats { beats: 4.0 },
                center: 0.5,
                depth: 0.25,
                phase: 0.0,
                seed: 0,
                clamp: None,
            },
        });
        assert!(
            apply_linear_local_ramp(&lfo_only, 0.0, 4.0, None, 1.0)
                .unwrap_err()
                .to_string()
                .contains("UNSUPPORTED_AUTOMATION_TRANSFORM")
        );

        let curve_lfo = Param::Curve(AutomationCurve {
            points: vec![Breakpoint {
                beat: 0.0,
                value: 0.5,
                curve: CurveKind::Linear,
                tension: None,
            }],
            lfo: Some(LfoSpec {
                shape: LfoShape::Sine,
                rate: LfoRate::Beats { beats: 2.0 },
                center: 0.0,
                depth: 0.1,
                phase: 0.0,
                seed: 0,
                clamp: None,
            }),
        });
        assert!(
            apply_linear_local_ramp(&curve_lfo, 0.0, 4.0, None, 1.0)
                .unwrap_err()
                .to_string()
                .contains("UNSUPPORTED_AUTOMATION_TRANSFORM")
        );

        // 2. Nonlinear segments (Exp, Log, SCurve, Step, tension) overlapping or touching [4, 8] rejected
        for (curve, tension) in [
            (CurveKind::Exp, None),
            (CurveKind::Log, None),
            (CurveKind::SCurve, None),
            (CurveKind::Step, None),
            (CurveKind::Linear, Some(2.0)),
        ] {
            // Segment entering start_beat [0, 4]
            let entering = Param::Curve(AutomationCurve {
                points: vec![
                    Breakpoint {
                        beat: 0.0,
                        value: 100.0,
                        curve,
                        tension,
                    },
                    Breakpoint {
                        beat: 4.0,
                        value: 400.0,
                        curve: CurveKind::Linear,
                        tension: None,
                    },
                    Breakpoint {
                        beat: 8.0,
                        value: 400.0,
                        curve: CurveKind::Linear,
                        tension: None,
                    },
                ],
                lfo: None,
            });
            assert!(
                apply_linear_local_ramp(&entering, 4.0, 8.0, None, 800.0)
                    .unwrap_err()
                    .to_string()
                    .contains("UNSUPPORTED_AUTOMATION_TRANSFORM"),
                "expected entering ({curve:?}, {tension:?}) to be rejected"
            );

            // Segment leaving end_beat [8, 12]
            let leaving = Param::Curve(AutomationCurve {
                points: vec![
                    Breakpoint {
                        beat: 0.0,
                        value: 100.0,
                        curve: CurveKind::Linear,
                        tension: None,
                    },
                    Breakpoint {
                        beat: 8.0,
                        value: 400.0,
                        curve,
                        tension,
                    },
                    Breakpoint {
                        beat: 12.0,
                        value: 800.0,
                        curve: CurveKind::Linear,
                        tension: None,
                    },
                ],
                lfo: None,
            });
            assert!(
                apply_linear_local_ramp(&leaving, 4.0, 8.0, None, 600.0)
                    .unwrap_err()
                    .to_string()
                    .contains("UNSUPPORTED_AUTOMATION_TRANSFORM"),
                "expected leaving ({curve:?}, {tension:?}) to be rejected"
            );
        }

        // 3. Nonlinear segments STRICTLY OUTSIDE [4, 8] (separated by linear segments) are preserved!
        let mixed = Param::Curve(AutomationCurve {
            points: vec![
                Breakpoint {
                    beat: 0.0,
                    value: 100.0,
                    curve: CurveKind::Exp,
                    tension: None,
                },
                Breakpoint {
                    beat: 2.0,
                    value: 400.0,
                    curve: CurveKind::Linear,
                    tension: None,
                },
                Breakpoint {
                    beat: 10.0,
                    value: 400.0,
                    curve: CurveKind::Linear,
                    tension: None,
                },
                Breakpoint {
                    beat: 12.0,
                    value: 800.0,
                    curve: CurveKind::SCurve,
                    tension: None,
                },
                Breakpoint {
                    beat: 16.0,
                    value: 1600.0,
                    curve: CurveKind::Linear,
                    tension: None,
                },
            ],
            lfo: None,
        });
        let res = apply_linear_local_ramp(&mixed, 4.0, 8.0, Some(500.0), 900.0).unwrap();
        // Exp segment on [0, 2] and SCurve segment on [12, 16] preserved verbatim
        for t in [
            0.0, 0.5, 1.0, 1.5, 2.0, 3.0, 8.0, 9.0, 10.0, 13.0, 14.0, 15.0, 16.0,
        ] {
            assert!(
                (eval_no_lfo(&res.param, t) - eval_no_lfo(&mixed, t)).abs() < 1e-6,
                "strictly outside nonlinear mismatch at t={t}"
            );
        }
        assert!((eval_no_lfo(&res.param, 4.0) - 500.0).abs() < 1e-6);
        assert!((eval_no_lfo(&res.param, 6.0) - 700.0).abs() < 1e-6);

        // 4. Invalid ranges & non-finite values rejected
        assert!(apply_linear_local_ramp(&Param::Scalar(0.0), 4.0, 4.0, None, 1.0).is_err());
        assert!(apply_linear_local_ramp(&Param::Scalar(0.0), 8.0, 4.0, None, 1.0).is_err());
        assert!(apply_linear_local_ramp(&Param::Scalar(0.0), -1.0, 4.0, None, 1.0).is_err());
        assert!(
            apply_linear_local_ramp(&Param::Scalar(0.0), 0.0, 4.0, Some(f64::NAN), 1.0).is_err()
        );
        assert!(
            apply_linear_local_ramp(&Param::Scalar(0.0), 0.0, 4.0, None, f64::INFINITY).is_err()
        );
    }
}
