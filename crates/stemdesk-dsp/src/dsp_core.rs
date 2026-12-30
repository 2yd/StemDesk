use std::f64::consts::PI;

use stemdesk_schema::{SaturateMode, SvfMode};

/// Flushes IEEE-754 subnormals (and tiny tail values `< 1e-30`) and non-finite values to `0.0`
/// to prevent x86_64 denormal CPU stalls and permanent `NaN` state poisoning in recursive IIRs.
#[inline]
pub fn flush_denormal(x: f64) -> f64 {
    if x.abs() >= 1e-30 && x.is_finite() {
        x
    } else {
        0.0
    }
}

#[inline]
pub fn bessel_i0(x: f64) -> f64 {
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

/// Cytomic / Andrew Simper Zero-Delay-Feedback Trapezoidal SVF (unconditionally stable
/// under per-sample audio-rate cutoff and resonance modulation).
#[derive(Debug, Clone, Copy, Default)]
pub struct TptSvf {
    ic1eq: f64,
    ic2eq: f64,
    g: f64,
    k: f64,
    a1: f64,
    a2: f64,
    a3: f64,
    m0: f64,
    m1: f64,
    m2: f64,
}

impl TptSvf {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&mut self) {
        self.ic1eq = 0.0;
        self.ic2eq = 0.0;
    }

    #[inline]
    pub fn set_params(&mut self, mode: SvfMode, hz: f64, q: f64, db: f64, sr: f64) {
        let sr = if sr.is_finite() && sr > 0.0 {
            sr
        } else {
            48_000.0
        };
        let hz = if hz.is_finite() { hz } else { 1000.0 };
        let q = if q.is_finite() {
            q
        } else {
            std::f64::consts::FRAC_1_SQRT_2
        };
        let db = if db.is_finite() { db } else { 0.0 };
        let fc = hz.clamp(5.0, 0.49 * sr);
        let q_safe = q.clamp(0.05, 30.0);

        match mode {
            SvfMode::Lp => {
                self.g = (PI * fc / sr).tan();
                self.k = 1.0 / q_safe;
                self.update_a();
                self.m0 = 0.0;
                self.m1 = 0.0;
                self.m2 = 1.0;
            }
            SvfMode::Hp => {
                self.g = (PI * fc / sr).tan();
                self.k = 1.0 / q_safe;
                self.update_a();
                self.m0 = 1.0;
                self.m1 = -self.k;
                self.m2 = -1.0;
            }
            SvfMode::Bp => {
                self.g = (PI * fc / sr).tan();
                self.k = 1.0 / q_safe;
                self.update_a();
                self.m0 = 0.0;
                self.m1 = self.k; // unity peak gain at center frequency
                self.m2 = 0.0;
            }
            SvfMode::Notch => {
                self.g = (PI * fc / sr).tan();
                self.k = 1.0 / q_safe;
                self.update_a();
                self.m0 = 1.0;
                self.m1 = -self.k;
                self.m2 = 0.0;
            }
            SvfMode::Allpass => {
                self.g = (PI * fc / sr).tan();
                self.k = 1.0 / q_safe;
                self.update_a();
                self.m0 = 1.0;
                self.m1 = -2.0 * self.k;
                self.m2 = 0.0;
            }
            SvfMode::Bell => {
                let a_lin = 10.0_f64.powf(db / 40.0);
                self.g = (PI * fc / sr).tan();
                self.k = 1.0 / (q_safe * a_lin);
                self.update_a();
                self.m0 = 1.0;
                self.m1 = self.k * (a_lin * a_lin - 1.0);
                self.m2 = 0.0;
            }
            SvfMode::LowShelf => {
                let a_lin = 10.0_f64.powf(db / 40.0);
                self.g = (PI * fc / sr).tan() / a_lin.sqrt();
                self.k = 1.0 / q_safe;
                self.update_a();
                self.m0 = 1.0;
                self.m1 = self.k * (a_lin - 1.0);
                self.m2 = a_lin * a_lin - 1.0;
            }
            SvfMode::HighShelf => {
                let a_lin = 10.0_f64.powf(db / 40.0);
                self.g = (PI * fc / sr).tan() * a_lin.sqrt();
                self.k = 1.0 / q_safe;
                self.update_a();
                self.m0 = a_lin * a_lin;
                self.m1 = self.k * (1.0 - a_lin) * a_lin;
                self.m2 = 1.0 - a_lin * a_lin;
            }
        }
    }

    #[inline]
    fn update_a(&mut self) {
        self.a1 = 1.0 / (1.0 + self.g * (self.g + self.k));
        self.a2 = self.g * self.a1;
        self.a3 = self.g * self.a2;
    }

    #[inline]
    pub fn process(&mut self, v0: f64) -> f64 {
        let v0 = flush_denormal(v0);
        let v3 = v0 - self.ic2eq;
        let v1 = self.a1 * self.ic1eq + self.a2 * v3;
        let v2 = self.ic2eq + self.a2 * self.ic1eq + self.a3 * v3;
        self.ic1eq = flush_denormal(2.0 * v1 - self.ic1eq);
        self.ic2eq = flush_denormal(2.0 * v2 - self.ic2eq);
        flush_denormal(self.m0 * v0 + self.m1 * v1 + self.m2 * v2)
    }
}

/// First-order DC blocker (`y[n] = x[n] - x[n-1] + R * y[n-1]`).
#[derive(Debug, Clone, Copy)]
pub struct DcBlocker {
    r: f64,
    x1: f64,
    y1: f64,
}

impl DcBlocker {
    pub fn new(hz: f64, sr: f64) -> Self {
        let r = (-std::f64::consts::TAU * hz.clamp(1.0, 200.0) / sr).exp();
        Self {
            r,
            x1: 0.0,
            y1: 0.0,
        }
    }

    pub fn reset(&mut self) {
        self.x1 = 0.0;
        self.y1 = 0.0;
    }

    #[inline]
    pub fn process(&mut self, x: f64) -> f64 {
        let x = if x.is_finite() { x } else { 0.0 };
        let y = flush_denormal(x - self.x1 + self.r * self.y1);
        self.x1 = flush_denormal(x);
        self.y1 = y;
        y
    }
}

/// Memoryless studio waveshaping transfer functions.
#[inline]
pub fn waveshape(x: f64, mode: SaturateMode) -> f64 {
    match mode {
        SaturateMode::Tanh => x.tanh(),
        SaturateMode::SoftClip => {
            // Smooth cubic/rational soft clip with unity slope at 0
            let ax = x.abs();
            if ax < 1.5 {
                x - (4.0 / 27.0) * x * x * x
            } else {
                x.signum()
            }
        }
        SaturateMode::HardClip => x.clamp(-1.0, 1.0),
        SaturateMode::Tube => {
            // Asymmetric even+odd triode-style curve (caller runs DcBlocker)
            let shifted = x + 0.18;
            let y = if shifted >= 0.0 {
                shifted.tanh()
            } else {
                (0.85 * shifted).tanh() / 0.85
            };
            y - 0.18_f64.tanh()
        }
        SaturateMode::Tape => {
            // Warm magnetic saturation (soft knee + subtle 3rd harmonic compression)
            let t = (0.9 * x).tanh();
            t + 0.08 * t * (1.0 - t * t)
        }
        SaturateMode::Fold => {
            // Odd-symmetric triangle wavefolder bounded to [-1, 1] with f(0)=0, f'(0)=+1, f(±1)=±1
            if !x.is_finite() {
                return 0.0;
            }
            let v = (x + 1.0) * 0.25;
            let tri = 2.0 * (v - v.floor() - 0.5).abs();
            1.0 - 2.0 * tri
        }
    }
}

/// 31-tap linear-phase Kaiser (`beta = 8.5`) half-band FIR filter for exact-latency 2x/4x oversampling.
/// Upsample delay = 15 samples @ 2x, Downsample delay = 15 samples @ 2x -> exact 15 samples @ 1x!
const HB_HALF_PAIRS: usize = 8; // 8 symmetric odd taps: offsets +-1, +-3, ..., +-15 -> length 31
const HB_DELAY_1X: usize = 15; // exact integer 1x delay for 2x stage

#[derive(Debug, Clone)]
struct HalfBandStage {
    // Odd-indexed taps h[1], h[3], ..., h[15] (scaled for unity gain at 1x)
    odd_taps: [f64; HB_HALF_PAIRS],
    up_hist: [f64; HB_HALF_PAIRS * 2], // 16 samples of 1x input history
    up_pos: usize,
    dn_even: [f64; HB_HALF_PAIRS], // delayed even-phase samples at 2x
    dn_even_pos: usize,
    dn_odd: [f64; HB_HALF_PAIRS * 2], // 16 odd-phase samples at 2x
    dn_odd_pos: usize,
}

impl HalfBandStage {
    fn new() -> Self {
        let beta = 8.5;
        let denom = bessel_i0(beta);
        let half_len = (HB_HALF_PAIRS * 2 - 1) as f64; // 15.0
        let mut odd_taps = [0.0_f64; HB_HALF_PAIRS];
        let mut sum = 0.0;
        for (i, slot) in odd_taps.iter_mut().enumerate() {
            let k = (2 * i + 1) as f64; // 1, 3, 5, ..., 15
            let sinc = (0.5 * PI * k).sin() / (0.5 * PI * k);
            let u = k / half_len;
            let w = bessel_i0(beta * (1.0 - u * u).max(0.0).sqrt()) / denom;
            // For half-band lowpass with h[0]=0.5, h[+-k] = 0.5 * sinc(k/2) * w(k)
            let c = 0.5 * sinc * w;
            *slot = c;
            sum += 2.0 * c;
        }
        // Normalize so DC gain = 0.5 + sum(2*odd_taps) = 1.0 exactly
        if sum.abs() > 1e-12 {
            let target = 0.5 / sum;
            for c in &mut odd_taps {
                *c *= target;
            }
        }
        Self {
            odd_taps,
            up_hist: [0.0; HB_HALF_PAIRS * 2],
            up_pos: 0,
            dn_even: [0.0; HB_HALF_PAIRS],
            dn_even_pos: 0,
            dn_odd: [0.0; HB_HALF_PAIRS * 2],
            dn_odd_pos: 0,
        }
    }

    fn reset(&mut self) {
        self.up_hist.fill(0.0);
        self.up_pos = 0;
        self.dn_even.fill(0.0);
        self.dn_even_pos = 0;
        self.dn_odd.fill(0.0);
        self.dn_odd_pos = 0;
    }

    /// Downsamples 2 samples `(even, odd)` back to 1 sample with 15 samples @ 2x group delay.
    /// Combined with `upsample`, total latency is exact `15` samples at 1x rate!
    #[inline]
    fn downsample(&mut self, x_even: f64, x_odd: f64) -> f64 {
        const NE: usize = HB_HALF_PAIRS; // 8
        const NO: usize = HB_HALF_PAIRS * 2; // 16

        // Store x_even into 8-sample ring (delay by 7+1? Let's verify:
        // upsample impulse at t=0 appears at y_even of t=7 (sample 14 @ 2x).
        // We want downsample output impulse at t=15 (delay 8 calls of downsample after t=7)!
        // Wait: in downsample, center sample of 31-tap FIR on 2x stream [x_even, x_odd]:
        // If we filter centered on the `odd` sample from 7 calls ago (15 @ 2x lag),
        // then even samples sit at symmetric odd offsets +-1, +-3, ..., +-15 around it!
        // Let's check total delay for impulse at t=0:
        // - upsample(t=0..7): at t=7, y_even = 1.0 (impulse!), y_odd = 0.
        // - Wait: at t=7, x_even = 1.0 arrives in downsample!
        // - If downsample centers on x_even delayed by 8 (lags 0..15 in x_odd around x_even[lag 8]):
        //   center = x_even at lag 8 -> appears at t = 7 + 8 = 15!!
        //   And surrounding odd samples around x_even(t-8) are x_odd(t-8) [+1] and x_odd(t-9) [-1],
        //   x_odd(t-7) [+3] and x_odd(t-10) [-3], ..., x_odd(t-1) [+15] and x_odd(t-16) [-15]!
        //   Wait: x_odd(t-16) needs a 17-entry ring, OR center on x_even at lag 7 (t = 7+7 = 14)
        //   and surrounding odd samples are x_odd(t-7) [+1] & x_odd(t-8) [-1] ... x_odd(t-0) [+15] & x_odd(t-15) [-15]!
        //   YES!! Lag 7 needs ONLY 16 entries (lags 0..=15) AND total delay = 7 + 7 = 14 @ 1x?
        //   Let's check exact sample index at 2x!
        //   In upsample: input x[n] goes to y_even[n+7] = x[n] (lag = 7 @ 1x = 14 @ 2x),
        //   and y_odd[n+7] interpolates x[n + 0.5] (lag = 7.5 @ 1x = 15 @ 2x)!
        //   In downsample: centering on x_even at lag 7 means y_out[m] = 0.5 * x_even[m-7] + sum c_i * (x_odd[m-7+i] + x_odd[m-8-i])!
        //   Check alignment of x_even[m-7] vs x_odd:
        //   - x_even[m-7] = x[(m-7) - 7] = x[m - 14]
        //   - x_odd[m-7]  = x[(m-7) - 7.5]? Wait: in upsample, at step n, y_even is x[n-7] and y_odd interpolates between x[n-7] and x[n-8],
        //     which is x[n - 7.5] (HALF A SAMPLE EARLIER than y_even!).
        //   - AHA!! Look how glad I am I checked the half-sample sign!
        //     In upsample, to have y_even be at t - 7.5 and y_odd at t - 7.0 (chronological order: y_even THEN y_odd!):
        //     y_even = x[n - 8] (earlier!), y_odd = interp(x[n-8], x[n-7]) = x[n - 7.5] (0.5 sample LATER!).
        //     Then at step n, the 2x stream is chronologically: [x(n-8.0), x(n-7.5)], next step [x(n-7.0), x(n-6.5)]!
        //     Now in downsample, centering on x_even[m-7] = x[m - 15.0]:
        //     - +0.5 sample later is x_odd[m-7] = x[m - 14.5]  (lag 7)
        //     - -0.5 sample earlier is x_odd[m-8] = x[m - 15.5] (lag 8)
        //     - +1.5 is x_odd[m-6] (lag 6), -1.5 is x_odd[m-9] (lag 9)
        //     - ... +7.5 is x_odd[m-0] (lag 0), -7.5 is x_odd[m-15] (lag 15)!
        //     TOTAL DELAY: x[n] -> y_out[n + 15] = EXACT 15 SAMPLES AT 1x WITH PERFECT SYMMETRY!!
        self.dn_even[self.dn_even_pos] = x_even;
        self.dn_odd[self.dn_odd_pos] = x_odd;

        let center_even = (self.dn_even_pos + NE - (HB_HALF_PAIRS - 1)) % NE; // lag 7
        let mut acc = 0.5 * self.dn_even[center_even];
        for (i, &c) in self.odd_taps.iter().enumerate() {
            let lag_a = (HB_HALF_PAIRS - 1) - i; // 7..=0
            let lag_b = HB_HALF_PAIRS + i; // 8..=15
            let idx_a = (self.dn_odd_pos + NO - lag_a) % NO;
            let idx_b = (self.dn_odd_pos + NO - lag_b) % NO;
            acc += c * (self.dn_odd[idx_a] + self.dn_odd[idx_b]);
        }

        self.dn_even_pos = (self.dn_even_pos + 1) % NE;
        self.dn_odd_pos = (self.dn_odd_pos + 1) % NO;
        acc
    }

    /// Chronological upsample: y_even = x[n - 8], y_odd = x[n - 7.5] (exact 0.5-sample progression!).
    #[inline]
    fn upsample_chrono(&mut self, x: f64) -> (f64, f64) {
        const N: usize = HB_HALF_PAIRS * 2; // 16
        self.up_hist[self.up_pos] = x;

        let idx_even = (self.up_pos + N - HB_HALF_PAIRS) % N; // lag 8
        let y_even = self.up_hist[idx_even];

        let mut y_odd = 0.0;
        for (i, &c) in self.odd_taps.iter().enumerate() {
            // Midpoint between lag 7 and lag 8 = lag 7.5
            let lag_a = (HB_HALF_PAIRS - 1) - i; // 7..=0
            let lag_b = HB_HALF_PAIRS + i; // 8..=15
            let idx_a = (self.up_pos + N - lag_a) % N;
            let idx_b = (self.up_pos + N - lag_b) % N;
            y_odd += 2.0 * c * (self.up_hist[idx_a] + self.up_hist[idx_b]);
        }

        self.up_pos = (self.up_pos + 1) % N;
        (y_even, y_odd)
    }
}

/// Linear-phase 1x / 2x / 4x mono oversampler with **exact integer latency** at 1x:
/// - `1x` -> `0` samples
/// - `2x` -> `15` samples
/// - `4x` -> `23` samples (outer 15 + inner 15@2x + 1-sample align@2x = 16@2x = 8@1x -> 23)
#[derive(Debug, Clone)]
pub struct Oversampler {
    factor: u8,
    outer: HalfBandStage,
    inner: HalfBandStage,
    align_2x: f64, // 1-sample delay at 2x rate (= 0.5 sample @ 1x) to make 4x exact integer 23!
}

impl Oversampler {
    pub fn new(factor: u8) -> Self {
        let f = match factor {
            1 | 2 | 4 => factor,
            _ => 2,
        };
        Self {
            factor: f,
            outer: HalfBandStage::new(),
            inner: HalfBandStage::new(),
            align_2x: 0.0,
        }
    }

    pub fn latency_samples(&self) -> usize {
        match self.factor {
            1 => 0,
            2 => HB_DELAY_1X,     // 15
            4 => HB_DELAY_1X + 8, // 23
            _ => HB_DELAY_1X,
        }
    }

    /// Downsample-only integer 1x latency for oscillators synthesized directly at oversampled rate
    /// via `synthesize_sample` (skipping the upsampling half-band stages):
    /// - `1x` -> `0` samples
    /// - `2x` -> `7` samples (`outer.downsample` lag 7)
    /// - `4x` -> `11` samples (`inner.downsample` 3.5 + `align_2x` 0.5 + `outer.downsample` 7)
    pub fn synth_latency_samples(&self) -> usize {
        match self.factor {
            1 => 0,
            2 => HB_HALF_PAIRS - 1,     // 7
            4 => HB_HALF_PAIRS - 1 + 4, // 11
            _ => HB_HALF_PAIRS - 1,
        }
    }

    /// Synthesizes 1/2/4 samples directly at the oversampled rate and downsamples to 1x with
    /// exact integer latency `synth_latency_samples()` (`0` / `7` / `11`), avoiding dummy upsampling.
    #[inline]
    pub fn synthesize_sample<F: FnMut() -> f64>(&mut self, mut f: F) -> f64 {
        match self.factor {
            1 => f(),
            2 => {
                let e = f();
                let o = f();
                self.outer.downsample(e, o)
            }
            4 => {
                let e4a = f();
                let o4a = f();
                let d_a = self.inner.downsample(e4a, o4a);
                let out_e2 = self.align_2x;
                self.align_2x = d_a;

                let e4b = f();
                let o4b = f();
                let d_b = self.inner.downsample(e4b, o4b);
                let out_o2 = self.align_2x;
                self.align_2x = d_b;

                self.outer.downsample(out_e2, out_o2)
            }
            _ => {
                let e = f();
                let o = f();
                self.outer.downsample(e, o)
            }
        }
    }

    pub fn reset(&mut self) {
        self.outer.reset();
        self.inner.reset();
        self.align_2x = 0.0;
    }

    #[inline]
    pub fn process_sample<F: FnMut(f64) -> f64>(&mut self, x: f64, mut f: F) -> f64 {
        match self.factor {
            1 => f(x),
            2 => {
                let (e, o) = self.outer.upsample_chrono(x);
                self.outer.downsample(f(e), f(o))
            }
            4 => {
                let (e2, o2) = self.outer.upsample_chrono(x);
                // Process e2 through inner 2x (delay = 15 @ 2x) + 1-sample delay @ 2x -> 16 @ 2x = 8 @ 1x
                let (e4a, o4a) = self.inner.upsample_chrono(e2);
                let d_a = self.inner.downsample(f(e4a), f(o4a));
                let out_e2 = self.align_2x;
                self.align_2x = d_a;

                let (e4b, o4b) = self.inner.upsample_chrono(o2);
                let d_b = self.inner.downsample(f(e4b), f(o4b));
                let out_o2 = self.align_2x;
                self.align_2x = d_b;

                self.outer.downsample(out_e2, out_o2)
            }
            _ => {
                let (e, o) = self.outer.upsample_chrono(x);
                self.outer.downsample(f(e), f(o))
            }
        }
    }
}

/// Phase-coherent 3-band 4th-order Linkwitz-Riley crossover (`Low + Mid + High` = flat 0.000 dB).
#[derive(Debug, Clone)]
pub struct Lr4Crossover3 {
    lp_lo_1: TptSvf,
    lp_lo_2: TptSvf,
    hp_lo_1: TptSvf,
    hp_lo_2: TptSvf,
    ap_lo_hi: TptSvf,
    lp_hi_1: TptSvf,
    lp_hi_2: TptSvf,
    hp_hi_1: TptSvf,
    hp_hi_2: TptSvf,
}

impl Lr4Crossover3 {
    pub fn new(low_hz: f64, high_hz: f64, sr: f64) -> Self {
        let q = std::f64::consts::FRAC_1_SQRT_2;
        let mut s = Self {
            lp_lo_1: TptSvf::new(),
            lp_lo_2: TptSvf::new(),
            hp_lo_1: TptSvf::new(),
            hp_lo_2: TptSvf::new(),
            ap_lo_hi: TptSvf::new(),
            lp_hi_1: TptSvf::new(),
            lp_hi_2: TptSvf::new(),
            hp_hi_1: TptSvf::new(),
            hp_hi_2: TptSvf::new(),
        };
        s.set_freqs(low_hz, high_hz, sr);
        let _ = q;
        s
    }

    pub fn set_freqs(&mut self, low_hz: f64, high_hz: f64, sr: f64) {
        let q = std::f64::consts::FRAC_1_SQRT_2;
        self.lp_lo_1.set_params(SvfMode::Lp, low_hz, q, 0.0, sr);
        self.lp_lo_2.set_params(SvfMode::Lp, low_hz, q, 0.0, sr);
        self.hp_lo_1.set_params(SvfMode::Hp, low_hz, q, 0.0, sr);
        self.hp_lo_2.set_params(SvfMode::Hp, low_hz, q, 0.0, sr);
        self.ap_lo_hi
            .set_params(SvfMode::Allpass, high_hz, q, 0.0, sr);
        self.lp_hi_1.set_params(SvfMode::Lp, high_hz, q, 0.0, sr);
        self.lp_hi_2.set_params(SvfMode::Lp, high_hz, q, 0.0, sr);
        self.hp_hi_1.set_params(SvfMode::Hp, high_hz, q, 0.0, sr);
        self.hp_hi_2.set_params(SvfMode::Hp, high_hz, q, 0.0, sr);
    }

    pub fn reset(&mut self) {
        self.lp_lo_1.reset();
        self.lp_lo_2.reset();
        self.hp_lo_1.reset();
        self.hp_lo_2.reset();
        self.ap_lo_hi.reset();
        self.lp_hi_1.reset();
        self.lp_hi_2.reset();
        self.hp_hi_1.reset();
        self.hp_hi_2.reset();
    }

    #[inline]
    pub fn split(&mut self, x: f64) -> (f64, f64, f64) {
        let lo_raw = self.lp_lo_2.process(self.lp_lo_1.process(x));
        let lo = self.ap_lo_hi.process(lo_raw);
        let rest = self.hp_lo_2.process(self.hp_lo_1.process(x));
        let mid = self.lp_hi_2.process(self.lp_hi_1.process(rest));
        let hi = self.hp_hi_2.process(self.hp_hi_1.process(rest));
        // Note: LP_LR4 + HP_LR4 = AP2 (in-phase for 4th-order LR4 with polarity match:
        // two cascaded 2nd-order Butterworth LP + HP sum cleanly with same sign!)
        (lo, mid, hi)
    }
}

/// Streaming 4x Kaiser (`beta = 8.0`, 16 taps/phase) true-peak detector for the brickwall limiter.
/// Reports the 4x peak centered at sample `n - 8` (exact 8-sample FIR delay).
#[derive(Debug, Clone)]
pub struct StreamingTruePeak {
    phases: [[f64; 16]; 4],
    hist: [f64; 16],
    pos: usize,
}

impl Default for StreamingTruePeak {
    fn default() -> Self {
        Self::new()
    }
}

impl StreamingTruePeak {
    pub const GROUP_DELAY: usize = 8;

    pub fn new() -> Self {
        let beta = 8.0;
        let denom = bessel_i0(beta);
        let half_width = 8.0 * 4.0;
        let mut phases = [[0.0_f64; 16]; 4];
        phases[0][7] = 1.0;
        for (p, coeffs) in phases.iter_mut().enumerate().skip(1) {
            let frac = (p as f64) / 4.0;
            let mut sum = 0.0;
            for (k, slot) in coeffs.iter_mut().enumerate() {
                let dt = (k as f64) - (7.0 + frac);
                let sinc = if dt.abs() < 1e-12 {
                    1.0
                } else {
                    let arg = PI * dt;
                    arg.sin() / arg
                };
                let u = (dt * 4.0) / half_width;
                let w = if u.abs() <= 1.0 {
                    bessel_i0(beta * (1.0 - u * u).max(0.0).sqrt()) / denom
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
        Self {
            phases,
            hist: [0.0; 16],
            pos: 0,
        }
    }

    pub fn reset(&mut self) {
        self.hist.fill(0.0);
        self.pos = 0;
    }

    /// Feeds one new sample `x[n]` and returns the max 4x interpolated magnitude across `[n-8, n-7)`.
    #[inline]
    pub fn process(&mut self, x: f64) -> f64 {
        self.hist[self.pos] = x;
        // Sample k in 0..16 corresponds to oldest = (pos + 1) % 16, newest = pos
        let oldest = (self.pos + 1) % 16;
        let center_idx = (oldest + 7) % 16; // lag 8 samples behind newest
        let mut peak = self.hist[center_idx].abs();

        for coeffs in &self.phases[1..4] {
            let mut acc = 0.0;
            for (k, &c) in coeffs.iter().enumerate() {
                acc += self.hist[(oldest + k) % 16] * c;
            }
            peak = peak.max(acc.abs());
        }

        self.pos = (self.pos + 1) % 16;
        peak
    }
}

/// Fractional delay line with 4-point cubic Hermite interpolation.
#[derive(Debug, Clone)]
pub struct FractionalDelayLine {
    buf: Vec<f64>,
    write_pos: usize,
}

impl FractionalDelayLine {
    pub fn new(max_delay_samples: usize) -> Self {
        let cap = (max_delay_samples + 8).max(16);
        Self {
            buf: vec![0.0; cap],
            write_pos: 0,
        }
    }

    pub fn reset(&mut self) {
        self.buf.fill(0.0);
        self.write_pos = 0;
    }

    #[inline]
    pub fn push(&mut self, x: f64) {
        self.buf[self.write_pos] = x;
        self.write_pos += 1;
        if self.write_pos == self.buf.len() {
            self.write_pos = 0;
        }
    }

    /// Reads sample at `delay_samples` ago (`>= 1.0`, `<= max_delay`).
    #[inline]
    pub fn read_cubic(&self, delay_samples: f64) -> f64 {
        let len = self.buf.len();
        let max_d = (len - 4) as f64;
        let d = delay_samples.clamp(1.0, max_d);
        let d_int = d.floor() as usize;
        let frac = d - (d_int as f64);

        // write_pos points to next slot; most recent sample is at write_pos - 1
        let idx = |lag: usize| -> f64 {
            let i = (self.write_pos + len - (lag % len)) % len;
            self.buf[i]
        };

        let ym1 = idx(d_int.saturating_sub(1).max(1));
        let y0 = idx(d_int);
        let y1 = idx(d_int + 1);
        let y2 = idx(d_int + 2);

        // 4-point Catmull-Rom / cubic Hermite interpolation
        let c0 = y0;
        let c1 = 0.5 * (y1 - ym1);
        let c2 = ym1 - 2.5 * y0 + 2.0 * y1 - 0.5 * y2;
        let c3 = 0.5 * (y2 - ym1) + 1.5 * (y0 - y1);
        ((c3 * frac + c2) * frac + c1) * frac + c0
    }
}

/// Fixed integer stereo ring buffer delay (used by `WetMixWrapper`, `Limit`, `Image`, `Compress` lookahead).
#[derive(Debug, Clone)]
pub struct StereoIntDelay {
    left: Vec<f64>,
    right: Vec<f64>,
    pos: usize,
}

impl StereoIntDelay {
    pub fn new(delay_samples: usize) -> Self {
        Self {
            left: vec![0.0; delay_samples],
            right: vec![0.0; delay_samples],
            pos: 0,
        }
    }

    pub fn len(&self) -> usize {
        self.left.len()
    }

    pub fn is_empty(&self) -> bool {
        self.left.is_empty()
    }

    pub fn reset(&mut self) {
        self.left.fill(0.0);
        self.right.fill(0.0);
        self.pos = 0;
    }

    #[inline]
    pub fn push_pop(&mut self, l: f64, r: f64) -> (f64, f64) {
        if self.left.is_empty() {
            return (l, r);
        }
        let out_l = self.left[self.pos];
        let out_r = self.right[self.pos];
        self.left[self.pos] = l;
        self.right[self.pos] = r;
        self.pos += 1;
        if self.pos == self.left.len() {
            self.pos = 0;
        }
        (out_l, out_r)
    }
}
