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
                let mut prev = -1.0_f64;
                for pt in &c.points {
                    validate_finite_range(pt.beat, 0.0, 1e6, "beat")?;
                    if pt.beat <= prev {
                        return Err(SchemaError::validation(format!(
                            "{name}: automation beats must strictly increase"
                        )));
                    }
                    validate_finite_range(pt.value, lo, hi, name)?;
                    if let Some(k) = pt.tension {
                        validate_finite_range(k, 0.25, 16.0, "tension")?;
                    }
                    prev = pt.beat;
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
    if beat <= pts[0].beat {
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
