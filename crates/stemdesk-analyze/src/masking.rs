use std::f64::consts::TAU;

use realfft::RealFftPlanner;
use stemdesk_schema::{AMP_FLOOR, BarRange, MaskingClash, StereoBuffer, TempoMap};

use crate::spectrum::BAND_DEFS;

const FFT_SIZE: usize = 4096;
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

    let hop = ((sr as usize) / 10).max(1);
    let num_frames = if max_len <= FFT_SIZE {
        1
    } else {
        (max_len - FFT_SIZE) / hop + 1
    };

    let mut planner = RealFftPlanner::<f64>::new();
    let r2c = planner.plan_fft_forward(FFT_SIZE);

    let mut window = vec![0.0_f64; FFT_SIZE];
    let mut win_pow = 0.0;
    for (i, w) in window.iter_mut().enumerate() {
        let v = 0.5 * (1.0 - (TAU * (i as f64) / (FFT_SIZE as f64)).cos());
        *w = v;
        win_pow += v * v;
    }
    let scale = 1.0 / ((FFT_SIZE as f64) * win_pow);

    let bin_hz = (sr as f64) / (FFT_SIZE as f64);
    let num_bins = FFT_SIZE / 2 + 1;
    let mut bin_band = vec![None::<usize>; num_bins];
    for (k, slot) in bin_band.iter_mut().enumerate() {
        let f = (k as f64) * bin_hz;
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

    let origin_frame = tempo.bar_to_frame(bar_range.start_bar, sr);
    let max_bar = bar_range.end_bar.saturating_sub(1).max(bar_range.start_bar);
    let frame_bars: Vec<u32> = (0..num_frames)
        .map(|f| {
            let center = origin_frame + (f * hop + FFT_SIZE / 2) as u64;
            tempo
                .frame_to_bar_beat(center, sr)
                .bar
                .clamp(bar_range.start_bar, max_bar)
        })
        .collect();

    let mut in_l = r2c.make_input_vec();
    let mut in_r = r2c.make_input_vec();
    let mut out_l = r2c.make_output_vec();
    let mut out_r = r2c.make_output_vec();
    let mut scratch = r2c.make_scratch_vec();

    let mut track_power: Vec<Vec<[f64; 7]>> = Vec::with_capacity(stems.len());
    let mut total_power = vec![[0.0_f64; 7]; num_frames];

    for &(_, buf) in stems {
        let mut frames_p = vec![[0.0_f64; 7]; num_frames];
        for (fi, band_p) in frames_p.iter_mut().enumerate() {
            let offset = fi * hop;
            for i in 0..FFT_SIZE {
                let idx = offset + i;
                let w = window[i];
                if idx < buf.len() {
                    in_l[i] = buf.left[idx] * w;
                    in_r[i] = buf.right[idx] * w;
                } else {
                    in_l[i] = 0.0;
                    in_r[i] = 0.0;
                }
            }
            let _ = r2c.process_with_scratch(&mut in_l, &mut out_l, &mut scratch);
            let _ = r2c.process_with_scratch(&mut in_r, &mut out_r, &mut scratch);

            for k in 0..num_bins {
                if let Some(bi) = bin_band[k] {
                    let c_k = if k == 0 || k == num_bins - 1 {
                        scale
                    } else {
                        2.0 * scale
                    };
                    let p = 0.5 * c_k * (out_l[k].norm_sqr() + out_r[k].norm_sqr());
                    band_p[bi] += p;
                }
            }
            for bi in 0..7 {
                total_power[fi][bi] += band_p[bi];
            }
        }
        track_power.push(frames_p);
    }

    let num_bars = bar_range.len_bars() as usize;
    let mut clashes = Vec::new();

    for i in 0..stems.len() {
        for j in (i + 1)..stems.len() {
            for (bi, &(band_name, hz_lo, hz_hi)) in BAND_DEFS.iter().enumerate() {
                let mut active_frames = 0usize;
                let mut clash_frames = 0usize;
                let mut weight_sum = 0.0_f64;
                let mut diff_sum = 0.0_f64;
                let mut bar_weights = vec![0.0_f64; num_bars];

                for fi in 0..num_frames {
                    let pa = track_power[i][fi][bi];
                    let pb = track_power[j][fi][bi];
                    let dba = power_to_db(pa);
                    let dbb = power_to_db(pb);
                    if dba <= ACTIVE_FLOOR_DB && dbb <= ACTIVE_FLOOR_DB {
                        continue;
                    }
                    active_frames += 1;

                    if dba > ACTIVE_FLOOR_DB && dbb > ACTIVE_FLOOR_DB {
                        let diff = (dba - dbb).abs();
                        let mix_db = power_to_db(total_power[fi][bi]);
                        if diff <= MAX_CLASH_DIFF_DB
                            && dba >= mix_db - MIX_PROMINENCE_DB
                            && dbb >= mix_db - MIX_PROMINENCE_DB
                        {
                            let closeness = 1.0 - diff / MAX_CLASH_DIFF_DB;
                            let prominence = ((pa + pb) / total_power[fi][bi].max(1e-18)).min(1.0);
                            let w = closeness * prominence;
                            clash_frames += 1;
                            weight_sum += w;
                            diff_sum += diff;
                            let bar_idx = (frame_bars[fi] - bar_range.start_bar) as usize;
                            if bar_idx < bar_weights.len() {
                                bar_weights[bar_idx] += w;
                            }
                        }
                    }
                }

                if active_frames == 0 || clash_frames < 2 {
                    continue;
                }
                let clash_score = (weight_sum / (active_frames as f64)).clamp(0.0, 1.0);
                if clash_score < MIN_CLASH_SCORE {
                    continue;
                }
                let overlap_ratio = (clash_frames as f64) / (active_frames as f64);
                let energy_diff_db = diff_sum / (clash_frames as f64);

                let worst_offset = bar_weights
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
                });
            }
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
