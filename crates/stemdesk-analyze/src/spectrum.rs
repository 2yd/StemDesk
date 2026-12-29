use std::f64::consts::TAU;

use realfft::RealFftPlanner;
use stemdesk_schema::{AMP_FLOOR, BandMetrics, BandsProfile, DB_FLOOR};

pub const BAND_DEFS: [(&str, f64, f64); 7] = [
    ("sub", 20.0, 60.0),
    ("bass", 60.0, 250.0),
    ("low_mid", 250.0, 500.0),
    ("mid", 500.0, 2000.0),
    ("hi_mid", 2000.0, 4000.0),
    ("presence", 4000.0, 8000.0),
    ("air", 8000.0, 20000.0),
];

/// Scale FFT size with sample rate so sub-bass frequency resolution stays <= ~12 Hz/bin
/// (4096 @ <=48 kHz, 8192 @ 88.2/96 kHz, 16384 @ >96 kHz).
pub(crate) fn fft_size_for_sr(sample_rate: u32) -> usize {
    if sample_rate <= 48_000 {
        4096
    } else if sample_rate <= 96_000 {
        8192
    } else {
        16384
    }
}

#[derive(Debug, Clone)]
pub struct SpectralAnalysis {
    pub bands: BandsProfile,
    pub spectral_centroid_hz: f64,
    pub sub_mono_safe: bool,
    pub sub_mono_warning: Option<String>,
}

#[derive(Default, Clone, Copy)]
struct BandAccum {
    e_l: f64,
    e_r: f64,
    e_m: f64,
    e_s: f64,
    x_lr: f64,
}

impl BandAccum {
    fn to_metrics(
        self,
        hz_low: f64,
        hz_high: f64,
        inv_frames: f64,
        total_rms_dbfs: f64,
    ) -> BandMetrics {
        let el = self.e_l * inv_frames;
        let er = self.e_r * inv_frames;
        let em = self.e_m * inv_frames;
        let es = self.e_s * inv_frames;
        let xlr = self.x_lr * inv_frames;

        let mean_p = 0.5 * (el + er);
        let rms_dbfs = if mean_p > AMP_FLOOR * AMP_FLOOR {
            (10.0 * mean_p.log10()).clamp(DB_FLOOR, 120.0)
        } else {
            DB_FLOOR
        };
        let relative_db = if total_rms_dbfs > DB_FLOOR + 1.0 {
            rms_dbfs - total_rms_dbfs
        } else {
            0.0
        };

        let ms_tot = em + es;
        let width = if ms_tot > 1e-18 {
            (es / ms_tot).sqrt().clamp(0.0, 1.0)
        } else {
            0.0
        };
        let side_to_mid_db = if ms_tot > 1e-18 {
            (10.0 * (es.max(1e-18) / em.max(1e-18)).log10()).clamp(DB_FLOOR, 180.0)
        } else {
            DB_FLOOR
        };
        let norm = (el * er).sqrt();
        let correlation = if norm > 1e-12 && rms_dbfs > -90.0 {
            Some((xlr / norm).clamp(-1.0, 1.0))
        } else {
            None
        };
        let mono_loss_db = if rms_dbfs > -90.0 && mean_p > 1e-18 {
            Some(round2(
                (10.0 * (mean_p / em.max(1e-18)).log10()).clamp(0.0, 60.0),
            ))
        } else {
            None
        };

        BandMetrics {
            hz_low,
            hz_high,
            rms_dbfs: round2(rms_dbfs),
            relative_db: round2(relative_db),
            width: round3(width),
            side_to_mid_db: round2(side_to_mid_db),
            correlation: correlation.map(round3),
            mono_loss_db,
        }
    }
}

#[inline]
fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

#[inline]
fn round3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

pub fn analyze_spectrum(
    left: &[f64],
    right: &[f64],
    sample_rate: u32,
    total_rms_dbfs: f64,
) -> SpectralAnalysis {
    let n = left.len().min(right.len());
    let fft_size = fft_size_for_sr(sample_rate);
    let hop_size = fft_size / 2;
    let win_len = n.clamp(1, fft_size);
    let mut planner = RealFftPlanner::<f64>::new();
    let r2c = planner.plan_fft_forward(fft_size);

    let mut window = vec![0.0_f64; win_len];
    let mut win_pow = 0.0;
    if win_len == 1 {
        window[0] = 1.0;
        win_pow = 1.0;
    } else {
        for (i, w) in window.iter_mut().enumerate() {
            let v = 0.5 * (1.0 - (TAU * (i as f64) / (win_len as f64)).cos());
            *w = v;
            win_pow += v * v;
        }
    }
    let scale = 1.0 / ((fft_size as f64) * win_pow);

    let bin_hz = (sample_rate as f64) / (fft_size as f64);
    let num_bins = fft_size / 2 + 1;

    let mut bin_band = vec![None::<usize>; num_bins];
    let mut bin_is_low120 = vec![false; num_bins];
    for (k, slot) in bin_band.iter_mut().enumerate() {
        let f = (k as f64) * bin_hz;
        if (20.0..120.0).contains(&f) {
            bin_is_low120[k] = true;
        }
        for (bi, &(_, lo, hi)) in BAND_DEFS.iter().enumerate() {
            let in_band = if bi == BAND_DEFS.len() - 1 {
                f >= lo && f <= hi
            } else {
                f >= lo && f < hi
            };
            if in_band {
                *slot = Some(bi);
                break;
            }
        }
    }

    let mut acc = [BandAccum::default(); 7];
    let mut low120 = BandAccum::default();
    let mut centroid_num = 0.0_f64;
    let mut centroid_den = 0.0_f64;

    let mut in_l = r2c.make_input_vec();
    let mut in_r = r2c.make_input_vec();
    let mut out_l = r2c.make_output_vec();
    let mut out_r = r2c.make_output_vec();
    let mut scratch = r2c.make_scratch_vec();

    let num_frames = if n <= fft_size {
        1
    } else {
        (n - fft_size) / hop_size + 1
    };

    for frame in 0..num_frames {
        let offset = frame * hop_size;
        for i in 0..fft_size {
            if i < win_len {
                let idx = offset + i;
                let w = window[i];
                in_l[i] = if idx < n { left[idx] * w } else { 0.0 };
                in_r[i] = if idx < n { right[idx] * w } else { 0.0 };
            } else {
                in_l[i] = 0.0;
                in_r[i] = 0.0;
            }
        }
        let _ = r2c.process_with_scratch(&mut in_l, &mut out_l, &mut scratch);
        let _ = r2c.process_with_scratch(&mut in_r, &mut out_r, &mut scratch);

        for k in 0..num_bins {
            let c_k = if k == 0 || k == num_bins - 1 {
                scale
            } else {
                2.0 * scale
            };
            let xl = out_l[k];
            let xr = out_r[k];
            let pl = c_k * xl.norm_sqr();
            let pr = c_k * xr.norm_sqr();
            let xm_re = 0.5 * (xl.re + xr.re);
            let xm_im = 0.5 * (xl.im + xr.im);
            let xs_re = 0.5 * (xl.re - xr.re);
            let xs_im = 0.5 * (xl.im - xr.im);
            let pm = c_k * (xm_re * xm_re + xm_im * xm_im);
            let ps = c_k * (xs_re * xs_re + xs_im * xs_im);
            let xlr = c_k * (xl.re * xr.re + xl.im * xr.im);

            let f = (k as f64) * bin_hz;
            if (20.0..=20_000.0).contains(&f) {
                let p_avg = 0.5 * (pl + pr);
                centroid_num += f * p_avg;
                centroid_den += p_avg;
            }

            if let Some(bi) = bin_band[k] {
                let b = &mut acc[bi];
                b.e_l += pl;
                b.e_r += pr;
                b.e_m += pm;
                b.e_s += ps;
                b.x_lr += xlr;
            }
            if bin_is_low120[k] {
                low120.e_l += pl;
                low120.e_r += pr;
                low120.e_m += pm;
                low120.e_s += ps;
                low120.x_lr += xlr;
            }
        }
    }

    let inv_frames = 1.0 / (num_frames as f64);
    let m: Vec<BandMetrics> = (0..7)
        .map(|bi| {
            let (_, lo, hi) = BAND_DEFS[bi];
            acc[bi].to_metrics(lo, hi, inv_frames, total_rms_dbfs)
        })
        .collect();
    let low120_m = low120.to_metrics(20.0, 120.0, inv_frames, total_rms_dbfs);

    let sub_bad =
        m[0].rms_dbfs > -45.0 && (m[0].correlation.is_some_and(|c| c < 0.85) || m[0].width > 0.20);
    let low120_bad = low120_m.rms_dbfs > -45.0
        && (low120_m.correlation.is_some_and(|c| c < 0.85) || low120_m.width > 0.20);
    let sub_mono_safe = !(sub_bad || low120_bad);

    let sub_mono_warning = if !sub_mono_safe {
        let corr = match (low120_m.correlation, m[0].correlation) {
            (Some(a), Some(b)) => a.min(b),
            (Some(a), None) | (None, Some(a)) => a,
            (None, None) => 0.0,
        };
        let width = low120_m.width.max(m[0].width);
        Some(format!(
            "Sub/low-end (<120 Hz) stereo phase/width risk: correlation={corr:.3}, width={width:.3} (recommend mono below 120 Hz)"
        ))
    } else {
        None
    };

    let spectral_centroid_hz = if centroid_den > 1e-18 {
        round2(centroid_num / centroid_den)
    } else {
        0.0
    };

    let bands = BandsProfile {
        sub: m[0].clone(),
        bass: m[1].clone(),
        low_mid: m[2].clone(),
        mid: m[3].clone(),
        hi_mid: m[4].clone(),
        presence: m[5].clone(),
        air: m[6].clone(),
    };

    SpectralAnalysis {
        bands,
        spectral_centroid_hz,
        sub_mono_safe,
        sub_mono_warning,
    }
}
