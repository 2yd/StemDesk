use std::f64::consts::PI;

const OVERSAMPLE: usize = 4;
const TAPS_PER_PHASE: usize = 16;
const HALF_TAPS: usize = TAPS_PER_PHASE / 2;
const KAISER_BETA: f64 = 8.0;

#[inline]
fn bessel_i0(x: f64) -> f64 {
    let half_x = 0.5 * x;
    let mut sum = 1.0;
    let mut term = 1.0;
    for k in 1..=25 {
        let ratio = half_x / (k as f64);
        term *= ratio * ratio;
        sum += term;
        if term < 1e-16 * sum {
            break;
        }
    }
    sum
}

/// Precomputed 4x Kaiser-windowed sinc polyphase FIR bank (`beta = 8.0`, 16 taps/phase = 64 taps).
/// Phase 0 is exact unit impulse so integer sample peaks match raw input exactly.
pub struct TruePeakFilter {
    phases: [[f64; TAPS_PER_PHASE]; OVERSAMPLE],
}

impl Default for TruePeakFilter {
    fn default() -> Self {
        Self::new()
    }
}

impl TruePeakFilter {
    pub fn new() -> Self {
        let mut phases = [[0.0_f64; TAPS_PER_PHASE]; OVERSAMPLE];
        let denom = bessel_i0(KAISER_BETA);
        let half_width = (HALF_TAPS as f64) * (OVERSAMPLE as f64);

        phases[0][HALF_TAPS - 1] = 1.0;

        for (p, coeffs) in phases.iter_mut().enumerate().skip(1) {
            let frac = (p as f64) / (OVERSAMPLE as f64);
            let mut sum = 0.0;
            for (k, slot) in coeffs.iter_mut().enumerate() {
                let dt = (k as f64) - ((HALF_TAPS - 1) as f64 + frac);
                let sinc = if dt.abs() < 1e-12 {
                    1.0
                } else {
                    let arg = PI * dt;
                    arg.sin() / arg
                };
                let u = (dt * (OVERSAMPLE as f64)) / half_width;
                let w = if u.abs() <= 1.0 {
                    bessel_i0(KAISER_BETA * (1.0 - u * u).max(0.0).sqrt()) / denom
                } else {
                    0.0
                };
                let c = sinc * w;
                *slot = c;
                sum += c;
            }
            if sum.abs() > 1e-12 {
                for c in coeffs.iter_mut() {
                    *c /= sum;
                }
            }
        }

        Self { phases }
    }

    pub fn measure_channel(&self, x: &[f64]) -> (f64, usize) {
        let n = x.len();
        if n == 0 {
            return (0.0, 0);
        }
        let mut peak = 0.0_f64;
        let mut peak_idx = 0usize;

        for i in 0..n {
            let v0 = x[i].abs();
            if v0 > peak {
                peak = v0;
                peak_idx = i;
            }

            if i >= HALF_TAPS - 1 && i + HALF_TAPS < n {
                let base = i - (HALF_TAPS - 1);
                let window = &x[base..base + TAPS_PER_PHASE];
                for coeffs in &self.phases[1..OVERSAMPLE] {
                    let mut acc = 0.0;
                    for k in 0..TAPS_PER_PHASE {
                        acc += window[k] * coeffs[k];
                    }
                    let v = acc.abs();
                    if v > peak {
                        peak = v;
                        peak_idx = i;
                    }
                }
            } else {
                for coeffs in &self.phases[1..OVERSAMPLE] {
                    let mut acc = 0.0;
                    for (k, &c) in coeffs.iter().enumerate() {
                        let idx = (i as isize) + (k as isize) - ((HALF_TAPS - 1) as isize);
                        if idx >= 0 && (idx as usize) < n {
                            acc += x[idx as usize] * c;
                        }
                    }
                    let v = acc.abs();
                    if v > peak {
                        peak = v;
                        peak_idx = i;
                    }
                }
            }
        }

        (peak, peak_idx)
    }

    pub fn measure_stereo(&self, left: &[f64], right: &[f64]) -> (f64, usize) {
        let (pl, il) = self.measure_channel(left);
        let (pr, ir) = self.measure_channel(right);
        if pr > pl { (pr, ir) } else { (pl, il) }
    }
}

pub fn true_peak_slice(left: &[f64], right: &[f64]) -> (f64, usize) {
    TruePeakFilter::new().measure_stereo(left, right)
}
