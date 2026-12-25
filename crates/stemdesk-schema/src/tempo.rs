use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::audio::BarRange;
use crate::error::SchemaError;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TempoCurve {
    #[default]
    Step,
    Linear,
}

/// Tempo change point on the musical beat timeline.
/// `points[i].curve` governs the segment `[points[i].beat, points[i + 1].beat)`.
/// After the final point, tempo remains constant at `points.last().bpm`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TempoPoint {
    pub beat: f64,
    pub bpm: f64,
    #[serde(default)]
    pub curve: TempoCurve,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TimeSig {
    pub num: u8,
    pub den: u8,
}

impl Default for TimeSig {
    fn default() -> Self {
        Self { num: 4, den: 4 }
    }
}

impl TimeSig {
    pub fn validate(&self) -> Result<(), SchemaError> {
        if !(1..=16).contains(&self.num) {
            return Err(SchemaError::validation(format!(
                "time_sig numerator must be 1..=16, got {}",
                self.num
            )));
        }
        if !matches!(self.den, 2 | 4 | 8 | 16) {
            return Err(SchemaError::validation(format!(
                "time_sig denominator must be one of 2, 4, 8, 16, got {}",
                self.den
            )));
        }
        Ok(())
    }

    #[inline]
    pub fn beats_per_bar(&self) -> f64 {
        4.0 * (self.num as f64) / (self.den as f64)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct BarBeat {
    pub bar: u32,
    pub beat_in_bar: f64,
    pub formatted: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TempoSegment {
    pub beat_start: f64,
    pub beat_end: Option<f64>,
    pub bpm_start: f64,
    pub bpm_end: f64,
    pub time_start_sec: f64,
    pub time_end_sec: Option<f64>,
    pub curve: TempoCurve,
}

impl TempoSegment {
    #[inline]
    fn slope(&self) -> f64 {
        match (self.curve, self.beat_end) {
            (TempoCurve::Linear, Some(b1)) if (b1 - self.beat_start) > 0.0 => {
                (self.bpm_end - self.bpm_start) / (b1 - self.beat_start)
            }
            _ => 0.0,
        }
    }

    fn delta_seconds(&self, db: f64) -> f64 {
        let m = self.slope();
        if m.abs() < 1e-12 {
            60.0 * db / self.bpm_start
        } else {
            let r = (m * db) / self.bpm_start;
            (60.0 / m) * r.ln_1p()
        }
    }

    fn delta_beats(&self, dt: f64) -> f64 {
        let m = self.slope();
        if m.abs() < 1e-12 {
            dt * self.bpm_start / 60.0
        } else {
            (self.bpm_start / m) * (m * dt / 60.0).exp_m1()
        }
    }

    fn bpm_at(&self, beat: f64) -> f64 {
        let m = self.slope();
        if m.abs() < 1e-12 {
            self.bpm_start
        } else {
            self.bpm_start + m * (beat - self.beat_start)
        }
    }
}

/// Exact analytical piecewise tempo map supporting constant, step, and linear BPM ramps.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TempoMap {
    pub time_sig: TimeSig,
    pub segments: Vec<TempoSegment>,
}

impl TempoMap {
    pub fn constant(bpm: f64, time_sig: TimeSig) -> Result<Self, SchemaError> {
        Self::from_points(bpm, &[], time_sig)
    }

    pub fn from_points(
        base_bpm: f64,
        points: &[TempoPoint],
        time_sig: TimeSig,
    ) -> Result<Self, SchemaError> {
        time_sig.validate()?;
        if !base_bpm.is_finite() || !(20.0..=400.0).contains(&base_bpm) {
            return Err(SchemaError::validation(format!(
                "bpm: expected 20..=400, got {base_bpm}"
            )));
        }

        let mut normalized: Vec<TempoPoint> = Vec::with_capacity(points.len() + 1);
        let mut prev_beat = -1.0_f64;
        for pt in points {
            if !pt.beat.is_finite() || pt.beat < 0.0 {
                return Err(SchemaError::validation(format!(
                    "tempo_map beat must be finite and >= 0, got {}",
                    pt.beat
                )));
            }
            if pt.beat <= prev_beat {
                return Err(SchemaError::validation(
                    "tempo_map beats must strictly increase",
                ));
            }
            if !pt.bpm.is_finite() || !(20.0..=400.0).contains(&pt.bpm) {
                return Err(SchemaError::validation(format!(
                    "tempo_map bpm must be 20..=400, got {}",
                    pt.bpm
                )));
            }
            prev_beat = pt.beat;
            normalized.push(pt.clone());
        }

        if normalized.is_empty() {
            normalized.push(TempoPoint {
                beat: 0.0,
                bpm: base_bpm,
                curve: TempoCurve::Step,
            });
        } else if normalized[0].beat > 0.0 {
            normalized.insert(
                0,
                TempoPoint {
                    beat: 0.0,
                    bpm: base_bpm,
                    curve: TempoCurve::Step,
                },
            );
        }

        let mut segments = Vec::with_capacity(normalized.len());
        let mut t_acc = 0.0_f64;
        for i in 0..normalized.len() {
            let p0 = &normalized[i];
            if i + 1 < normalized.len() {
                let p1 = &normalized[i + 1];
                let mut seg = TempoSegment {
                    beat_start: p0.beat,
                    beat_end: Some(p1.beat),
                    bpm_start: p0.bpm,
                    bpm_end: match p0.curve {
                        TempoCurve::Linear => p1.bpm,
                        TempoCurve::Step => p0.bpm,
                    },
                    time_start_sec: t_acc,
                    time_end_sec: None,
                    curve: p0.curve,
                };
                let dt = seg.delta_seconds(p1.beat - p0.beat);
                t_acc += dt;
                seg.time_end_sec = Some(t_acc);
                segments.push(seg);
            } else {
                segments.push(TempoSegment {
                    beat_start: p0.beat,
                    beat_end: None,
                    bpm_start: p0.bpm,
                    bpm_end: p0.bpm,
                    time_start_sec: t_acc,
                    time_end_sec: None,
                    curve: TempoCurve::Step,
                });
            }
        }

        Ok(Self { time_sig, segments })
    }

    #[inline]
    pub fn beats_per_bar(&self) -> f64 {
        self.time_sig.beats_per_bar()
    }

    #[inline]
    pub fn initial_bpm(&self) -> f64 {
        self.segments[0].bpm_start
    }

    fn segment_for_beat(&self, beat: f64) -> &TempoSegment {
        let idx = self
            .segments
            .partition_point(|s| s.beat_start <= beat)
            .saturating_sub(1);
        &self.segments[idx]
    }

    fn segment_for_seconds(&self, seconds: f64) -> &TempoSegment {
        let idx = self
            .segments
            .partition_point(|s| s.time_start_sec <= seconds)
            .saturating_sub(1);
        &self.segments[idx]
    }

    pub fn beat_to_seconds(&self, beat: f64) -> f64 {
        let b = beat.max(0.0);
        let seg = self.segment_for_beat(b);
        seg.time_start_sec + seg.delta_seconds(b - seg.beat_start)
    }

    pub fn seconds_to_beat(&self, seconds: f64) -> f64 {
        let t = seconds.max(0.0);
        let seg = self.segment_for_seconds(t);
        seg.beat_start + seg.delta_beats(t - seg.time_start_sec)
    }

    #[inline]
    pub fn beat_to_frame(&self, beat: f64, sample_rate: u32) -> u64 {
        (self.beat_to_seconds(beat) * (sample_rate as f64))
            .round()
            .max(0.0) as u64
    }

    #[inline]
    pub fn frame_to_seconds(&self, frame: u64, sample_rate: u32) -> f64 {
        (frame as f64) / (sample_rate as f64)
    }

    #[inline]
    pub fn frame_to_beat(&self, frame: u64, sample_rate: u32) -> f64 {
        self.seconds_to_beat(self.frame_to_seconds(frame, sample_rate))
    }

    /// Converts a 1-indexed musical bar number to its starting beat (`bar 1 -> beat 0.0`).
    #[inline]
    pub fn bar_to_beat(&self, bar_1indexed: u32) -> f64 {
        (bar_1indexed.saturating_sub(1) as f64) * self.beats_per_bar()
    }

    #[inline]
    pub fn bar_to_frame(&self, bar_1indexed: u32, sample_rate: u32) -> u64 {
        self.beat_to_frame(self.bar_to_beat(bar_1indexed), sample_rate)
    }

    pub fn tempo_at_beat(&self, beat: f64) -> f64 {
        let b = beat.max(0.0);
        self.segment_for_beat(b).bpm_at(b)
    }

    /// Exact instantaneous BPM change per audio sample for CLAP `TransportEvent`:
    /// `dB/dsample = m * B(b) / (60.0 * sr)`.
    pub fn tempo_inc_per_sample(&self, beat: f64, sample_rate: u32) -> f64 {
        let b = beat.max(0.0);
        let seg = self.segment_for_beat(b);
        let m = seg.slope();
        if m.abs() < 1e-12 {
            0.0
        } else {
            m * seg.bpm_at(b) / (60.0 * (sample_rate as f64))
        }
    }

    /// Formats a musical frame as 1-indexed `bar.beat` (e.g. `"5.1.00"`).
    pub fn frame_to_bar_beat(&self, frame: u64, sample_rate: u32) -> BarBeat {
        let total_beats = self.frame_to_beat(frame, sample_rate);
        let bpb = self.beats_per_bar();
        let bar_0 = (total_beats / bpb).floor().max(0.0) as u32;
        let beat_in_bar = (total_beats - (bar_0 as f64) * bpb).max(0.0);
        let beat_1 = beat_in_bar + 1.0;
        let whole_beat = beat_1.floor() as u32;
        let frac = ((beat_1 - (whole_beat as f64)) * 100.0).round() as u32;
        let (bar, wb, sub) = if frac >= 100 {
            let next_wb = whole_beat + 1;
            if (next_wb as f64) > bpb + 1e-9 {
                (bar_0 + 2, 1, 0)
            } else {
                (bar_0 + 1, next_wb, 0)
            }
        } else {
            (bar_0 + 1, whole_beat, frac)
        };
        BarBeat {
            bar,
            beat_in_bar: beat_1,
            formatted: format!("{bar}.{wb}.{sub:02}"),
        }
    }
}

/// Parses `--bars` range syntax:
/// - Half-open `START..END` (1-indexed, e.g. `5..9` -> bars 5, 6, 7, 8)
/// - Inclusive `START..=END` (e.g. `5..=8` -> bars 5..9)
/// - Single bar `BAR` (e.g. `5` -> bars 5..6)
pub fn parse_bar_range(spec: &str, total_bars: u32) -> Result<BarRange, SchemaError> {
    let s = spec.trim();
    let (start_bar, end_bar) = if let Some((a, b)) = s.split_once("..=") {
        let start: u32 = a
            .trim()
            .parse()
            .map_err(|_| SchemaError::validation(format!("invalid bar range start: {spec}")))?;
        let end_inc: u32 = b
            .trim()
            .parse()
            .map_err(|_| SchemaError::validation(format!("invalid bar range end: {spec}")))?;
        (start, end_inc.saturating_add(1))
    } else if let Some((a, b)) = s.split_once("..") {
        let start: u32 = a
            .trim()
            .parse()
            .map_err(|_| SchemaError::validation(format!("invalid bar range start: {spec}")))?;
        let end: u32 = b
            .trim()
            .parse()
            .map_err(|_| SchemaError::validation(format!("invalid bar range end: {spec}")))?;
        (start, end)
    } else {
        let bar: u32 = s
            .parse()
            .map_err(|_| SchemaError::validation(format!("invalid bar range: {spec}")))?;
        (bar, bar.saturating_add(1))
    };

    if start_bar < 1 || end_bar <= start_bar || end_bar > total_bars + 1 {
        return Err(SchemaError::validation(format!(
            "bar range {spec} out of bounds for {total_bars}-bar project (valid: 1..={total_bars})"
        )));
    }
    Ok(BarRange { start_bar, end_bar })
}
