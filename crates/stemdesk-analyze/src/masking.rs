use std::f64::consts::TAU;

use realfft::RealFftPlanner;
use stemdesk_schema::{AMP_FLOOR, BarRange, MaskingClash, StereoBuffer, TempoMap};

use crate::spectrum::{BAND_DEFS, fft_size_for_sr};

const ACTIVE_FLOOR_DB: f64 = -45.0;
const MAX_CLASH_DIFF_DB: f64 = 12.0;
const MIX_PROMINENCE_DB: f64 = 18.0;
const MIN_CLASH_SCORE: f64 = 0.10;

#[inline]
fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

#[inline]
fn round3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

#[inline]
fn power_to_db(p: f64) -> f64 {
    10.0 * p.max(AMP_FLOOR * AMP_FLOOR).log10()
}

#[derive(Clone)]
struct PairBandAccum {
    active_frames: usize,
    clash_frames: usize,
    weight_sum: f64,
    diff_sum: f64,
    bar_weights: Vec<f64>,
    cross_sum: f64,
    pa_sum: f64,
    pb_sum: f64,
}

impl PairBandAccum {
    fn new(num_bars: usize) -> Self {
        Self {
            active_frames: 0,
            clash_frames: 0,
            weight_sum: 0.0,
            diff_sum: 0.0,
            bar_weights: vec![0.0_f64; num_bars],
            cross_sum: 0.0,
            pa_sum: 0.0,
            pb_sum: 0.0,
        }
    }
}

pub fn detect_masking(
    stems: &[(&str, &StereoBuffer)],
    tempo: &TempoMap,
    bar_range: BarRange,
) -> Vec<MaskingClash> {
    if stems.len() < 2 || bar_range.len_bars() == 0 {
        return Vec::new();
    }
    let sr = stems[0].1.sample_rate;
    let max_len = stems.iter().map(|(_, b)| b.len()).max().unwrap_or(0);
    if sr == 0 || max_len == 0 {
        return Vec::new();
    }

    let fft_size = fft_size_for_sr(sr);
    let hop = fft_size / 2;
    let win_len = max_len.clamp(1, fft_size);
    let num_frames = if max_len <= fft_size {
        1
    } else {
        (max_len - fft_size) / hop + 1
    };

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

    let bin_hz = (sr as f64) / (fft_size as f64);
    let num_bins = fft_size / 2 + 1;
    let mut band_bins: [Vec<(usize, f64)>; 7] = std::array::from_fn(|_| Vec::new());
    for k in 0..num_bins {
        let f = (k as f64) * bin_hz;
        let c_k = if k == 0 || k == num_bins - 1 {
            scale
        } else {
            2.0 * scale
        };
        let half_ck = 0.5 * c_k;
        for (bi, &(_, lo, hi)) in BAND_DEFS.iter().enumerate() {
            let in_band = if bi == BAND_DEFS.len() - 1 {
                f >= lo && f <= hi
            } else {
                f >= lo && f < hi
            };
            if in_band {
                band_bins[bi].push((k, half_ck));
                break;
            }
        }
    }

    let origin_frame = tempo.bar_to_frame(bar_range.start_bar, sr);
    let max_bar = bar_range.end_bar.saturating_sub(1).max(bar_range.start_bar);
    let num_bars = bar_range.len_bars() as usize;
    let frame_bar_idx: Vec<usize> = (0..num_frames)
        .map(|f| {
            let center = origin_frame + (f * hop + win_len / 2) as u64;
            let bar = tempo
                .frame_to_bar_beat(center, sr)
                .bar
                .clamp(bar_range.start_bar, max_bar);
            (bar - bar_range.start_bar) as usize
        })
        .collect();

    let n_stems = stems.len();
    let n_pairs = n_stems * (n_stems - 1) / 2;
    let mut pair_accums: Vec<[PairBandAccum; 7]> = (0..n_pairs)
        .map(|_| std::array::from_fn(|_| PairBandAccum::new(num_bars)))
        .collect();

    let mut in_l = r2c.make_input_vec();
    let mut in_r = r2c.make_input_vec();
    let mut scratch = r2c.make_scratch_vec();
    let mut frame_l: Vec<_> = (0..n_stems).map(|_| r2c.make_output_vec()).collect();
    let mut frame_r: Vec<_> = (0..n_stems).map(|_| r2c.make_output_vec()).collect();
    let mut frame_band_p = vec![[0.0_f64; 7]; n_stems];

    for (fi, &bar_idx) in frame_bar_idx.iter().enumerate() {
        let offset = fi * hop;
        let mut total_power = [0.0_f64; 7];

        for (s, &(_, buf)) in stems.iter().enumerate() {
            let mut non_zero = false;
            for i in 0..fft_size {
                if i < win_len {
                    let idx = offset + i;
                    if idx < buf.len() {
                        let w = window[i];
                        let l = buf.left[idx] * w;
                        let r = buf.right[idx] * w;
                        in_l[i] = l;
                        in_r[i] = r;
                        if l != 0.0 || r != 0.0 {
                            non_zero = true;
                        }
                    } else {
                        in_l[i] = 0.0;
                        in_r[i] = 0.0;
                    }
                } else {
                    in_l[i] = 0.0;
                    in_r[i] = 0.0;
                }
            }
            if !non_zero {
                frame_band_p[s] = [0.0; 7];
                continue;
            }
            let _ = r2c.process_with_scratch(&mut in_l, &mut frame_l[s], &mut scratch);
            let _ = r2c.process_with_scratch(&mut in_r, &mut frame_r[s], &mut scratch);

            let out_l = &frame_l[s];
            let out_r = &frame_r[s];
            for bi in 0..7 {
                let mut bp = 0.0_f64;
                for &(k, half_ck) in &band_bins[bi] {
                    bp += half_ck * (out_l[k].norm_sqr() + out_r[k].norm_sqr());
                }
                frame_band_p[s][bi] = bp;
                total_power[bi] += bp;
            }
        }

        let mut pair_idx = 0usize;
        for i in 0..n_stems {
            for j in (i + 1)..n_stems {
                for bi in 0..7 {
                    let pa = frame_band_p[i][bi];
                    let pb = frame_band_p[j][bi];
                    let dba = power_to_db(pa);
                    let dbb = power_to_db(pb);
                    if dba <= ACTIVE_FLOOR_DB && dbb <= ACTIVE_FLOOR_DB {
                        continue;
                    }
                    let acc = &mut pair_accums[pair_idx][bi];
                    acc.active_frames += 1;

                    if dba > ACTIVE_FLOOR_DB && dbb > ACTIVE_FLOOR_DB {
                        let diff = (dba - dbb).abs();
                        let mix_db = power_to_db(total_power[bi]);
                        if diff <= MAX_CLASH_DIFF_DB
                            && dba >= mix_db - MIX_PROMINENCE_DB
                            && dbb >= mix_db - MIX_PROMINENCE_DB
                        {
                            let closeness = 1.0 - diff / MAX_CLASH_DIFF_DB;
                            let prominence = ((pa + pb) / total_power[bi].max(1e-18)).min(1.0);
                            let w = closeness * prominence;
                            acc.clash_frames += 1;
                            acc.weight_sum += w;
                            acc.diff_sum += diff;
                            if bar_idx < acc.bar_weights.len() {
                                acc.bar_weights[bar_idx] += w;
                            }

                            let al = &frame_l[i];
                            let ar = &frame_r[i];
                            let bl = &frame_l[j];
                            let br = &frame_r[j];
                            let mut cross = 0.0_f64;
                            for &(k, half_ck) in &band_bins[bi] {
                                cross += half_ck
                                    * (al[k].re * bl[k].re
                                        + al[k].im * bl[k].im
                                        + ar[k].re * br[k].re
                                        + ar[k].im * br[k].im);
                            }
                            acc.cross_sum += cross;
                            acc.pa_sum += pa;
                            acc.pb_sum += pb;
                        }
                    }
                }
                pair_idx += 1;
            }
        }
    }

    let mut clashes = Vec::new();
    let mut pair_idx = 0usize;
    for i in 0..n_stems {
        for j in (i + 1)..n_stems {
            for (bi, &(band_name, hz_lo, hz_hi)) in BAND_DEFS.iter().enumerate() {
                let acc = &pair_accums[pair_idx][bi];
                if acc.active_frames == 0 || acc.clash_frames < 2 {
                    continue;
                }
                let clash_score = (acc.weight_sum / (acc.active_frames as f64)).clamp(0.0, 1.0);
                if clash_score < MIN_CLASH_SCORE {
                    continue;
                }
                let overlap_ratio = (acc.clash_frames as f64) / (acc.active_frames as f64);
                let energy_diff_db = acc.diff_sum / (acc.clash_frames as f64);
                let norm = (acc.pa_sum * acc.pb_sum).sqrt();
                let phase_correlation = if norm > 1e-18 {
                    Some(round3((acc.cross_sum / norm).clamp(-1.0, 1.0)))
                } else {
                    None
                };

                let worst_offset = acc
                    .bar_weights
                    .iter()
                    .enumerate()
                    .max_by(|(_, a), (_, b)| a.total_cmp(b))
                    .map_or(0, |(idx, _)| idx);
                let worst_bar = bar_range.start_bar + worst_offset as u32;

                let (ta, tb) = if stems[i].0 <= stems[j].0 {
                    (stems[i].0, stems[j].0)
                } else {
                    (stems[j].0, stems[i].0)
                };

                clashes.push(MaskingClash {
                    track_a: ta.to_string(),
                    track_b: tb.to_string(),
                    band: band_name.to_string(),
                    hz_range: [hz_lo, hz_hi],
                    clash_score: round3(clash_score),
                    overlap_ratio: round3(overlap_ratio),
                    worst_bar,
                    energy_diff_db: round2(energy_diff_db),
                    phase_correlation,
                });
            }
            pair_idx += 1;
        }
    }

    clashes.sort_by(|a, b| {
        b.clash_score
            .total_cmp(&a.clash_score)
            .then_with(|| a.track_a.cmp(&b.track_a))
            .then_with(|| a.track_b.cmp(&b.track_b))
            .then_with(|| a.band.cmp(&b.band))
    });

    clashes
}
