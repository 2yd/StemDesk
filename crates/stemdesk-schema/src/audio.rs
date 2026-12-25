use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub const DEFAULT_SAMPLE_RATE: u32 = 48_000;
pub const ALLOWED_SAMPLE_RATES: &[u32] = &[44_100, 48_000, 88_200, 96_000];
pub const DEFAULT_BLOCK_SIZE: usize = 128;
pub const ALLOWED_BLOCK_SIZES: &[usize] = &[64, 128, 256];

/// Minimum amplitude floor corresponding to `-180.0 dBFS` (prevents `-Inf`/`NaN` in JSON).
pub const AMP_FLOOR: f64 = 1e-9;
pub const DB_FLOOR: f64 = -180.0;

/// Fixed deterministic seed (`"STEMDESK"`) for reproducible TPDF PCM24 dithering.
pub const TPDF_DITHER_SEED: u64 = 0x5354_454D_4445_534B;

#[inline]
pub fn amp_to_db(x: f64) -> f64 {
    20.0 * x.abs().max(AMP_FLOOR).log10()
}

#[inline]
pub fn db_to_amp(db: f64) -> f64 {
    10.0_f64.powf(db / 20.0)
}

#[inline]
pub fn canonical_f64(v: f64) -> f64 {
    if v == 0.0 { 0.0 } else { v }
}

/// Planar `f64` stereo audio buffer shared across DSP, analysis, and engine crates.
#[derive(Debug, Clone, PartialEq)]
pub struct StereoBuffer {
    pub left: Vec<f64>,
    pub right: Vec<f64>,
    pub sample_rate: u32,
}

impl StereoBuffer {
    pub fn zeros(frames: usize, sample_rate: u32) -> Self {
        Self {
            left: vec![0.0; frames],
            right: vec![0.0; frames],
            sample_rate,
        }
    }

    pub fn from_vecs(left: Vec<f64>, right: Vec<f64>, sample_rate: u32) -> Self {
        assert_eq!(
            left.len(),
            right.len(),
            "stereo channels must have equal length"
        );
        Self {
            left,
            right,
            sample_rate,
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.left.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.left.is_empty()
    }

    #[inline]
    pub fn as_block_ref(&self) -> StereoBlockRef<'_> {
        StereoBlockRef {
            left: &self.left,
            right: &self.right,
        }
    }

    #[inline]
    pub fn as_block_mut(&mut self) -> StereoBlockMut<'_> {
        StereoBlockMut {
            left: &mut self.left,
            right: &mut self.right,
        }
    }

    #[inline]
    pub fn slice(&self, start: usize, end: usize) -> StereoBlockRef<'_> {
        StereoBlockRef {
            left: &self.left[start..end],
            right: &self.right[start..end],
        }
    }

    #[inline]
    pub fn slice_mut(&mut self, start: usize, end: usize) -> StereoBlockMut<'_> {
        StereoBlockMut {
            left: &mut self.left[start..end],
            right: &mut self.right[start..end],
        }
    }

    pub fn is_all_finite(&self) -> bool {
        self.left.iter().all(|v| v.is_finite()) && self.right.iter().all(|v| v.is_finite())
    }

    pub fn resize_zeros(&mut self, frames: usize) {
        self.left.resize(frames, 0.0);
        self.right.resize(frames, 0.0);
    }

    pub fn slice_owned(&self, start: usize, end: usize) -> Self {
        Self {
            left: self.left[start..end].to_vec(),
            right: self.right[start..end].to_vec(),
            sample_rate: self.sample_rate,
        }
    }
}

/// Immutable planar stereo block view.
#[derive(Debug, Clone, Copy)]
pub struct StereoBlockRef<'a> {
    pub left: &'a [f64],
    pub right: &'a [f64],
}

impl<'a> StereoBlockRef<'a> {
    #[inline]
    pub fn len(&self) -> usize {
        self.left.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.left.is_empty()
    }

    #[inline]
    pub fn subslice(&self, start: usize, end: usize) -> StereoBlockRef<'a> {
        StereoBlockRef {
            left: &self.left[start..end],
            right: &self.right[start..end],
        }
    }
}

/// Mutable planar stereo block view.
#[derive(Debug)]
pub struct StereoBlockMut<'a> {
    pub left: &'a mut [f64],
    pub right: &'a mut [f64],
}

impl<'a> StereoBlockMut<'a> {
    #[inline]
    pub fn len(&self) -> usize {
        self.left.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.left.is_empty()
    }

    #[inline]
    pub fn as_ref(&self) -> StereoBlockRef<'_> {
        StereoBlockRef {
            left: self.left,
            right: self.right,
        }
    }

    #[inline]
    pub fn subslice_mut(&mut self, start: usize, end: usize) -> StereoBlockMut<'_> {
        StereoBlockMut {
            left: &mut self.left[start..end],
            right: &mut self.right[start..end],
        }
    }

    pub fn fill_zero(&mut self) {
        self.left.fill(0.0);
        self.right.fill(0.0);
    }

    pub fn is_all_finite(&self) -> bool {
        self.left.iter().all(|v| v.is_finite()) && self.right.iter().all(|v| v.is_finite())
    }
}

/// 1-indexed half-open musical bar range `[start_bar, end_bar)`.
/// Example: `BarRange { start_bar: 5, end_bar: 9 }` covers bars 5, 6, 7, 8 (4 bars total).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BarRange {
    pub start_bar: u32,
    pub end_bar: u32,
}

impl BarRange {
    pub fn full(total_bars: u32) -> Self {
        Self {
            start_bar: 1,
            end_bar: total_bars + 1,
        }
    }

    #[inline]
    pub fn len_bars(&self) -> u32 {
        self.end_bar.saturating_sub(self.start_bar)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OutputFormat {
    #[default]
    Pcm24,
    F32,
}

/// `Tpdf` uses fixed deterministic seed `TPDF_DITHER_SEED` so PCM24 renders are reproducible.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DitherMode {
    #[default]
    Tpdf,
    None,
}
