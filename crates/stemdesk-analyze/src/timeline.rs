use stemdesk_schema::{
    BarMetrics, BarRange, PeakLocation, StereoBuffer, TempoMap, TrackPeakContribution, amp_to_db,
};

use crate::loudness::loudness_integrated_slice;
use crate::true_peak::TruePeakFilter;

#[inline]
fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

#[inline]
fn round3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

#[inline]
fn round6(v: f64) -> f64 {
    (v * 1_000_000.0).round() / 1_000_000.0
}

pub fn correlation_slice(left: &[f64], right: &[f64]) -> Option<f64> {
    let n = left.len().min(right.len());
    if n == 0 {
        return None;
    }
    let mut el = 0.0;
    let mut er = 0.0;
    let mut dot = 0.0;
    for i in 0..n {
        let l = left[i];
        let r = right[i];
        el += l * l;
        er += r * r;
        dot += l * r;
    }
    let norm = (el * er).sqrt();
    if norm > 1e-12 {
        Some((dot / norm).clamp(-1.0, 1.0))
    } else {
        None
    }
}

pub fn build_peak_location(
    buf: &StereoBuffer,
    tp_linear: f64,
    peak_frame: usize,
    tempo: Option<&TempoMap>,
    bar_range: Option<BarRange>,
    stems: Option<&[(&str, &StereoBuffer)]>,
) -> PeakLocation {
    let sr = buf.sample_rate;
    let origin_frame = match (tempo, bar_range) {
        (Some(tm), Some(br)) => tm.bar_to_frame(br.start_bar, sr),
        _ => 0,
    };

    let (bar, beat, bar_beat) = if let Some(tm) = tempo {
        let bb = tm.frame_to_bar_beat(origin_frame + peak_frame as u64, sr);
        (
            Some(bb.bar),
            Some(round3(bb.beat_in_bar)),
            Some(bb.formatted),
        )
    } else {
        (None, None, None)
    };

    let mut top_contributors = Vec::new();
    if let Some(stem_list) = stems
        && !buf.is_empty()
    {
        let half = ((sr as f64) * 0.005).round() as usize;
        let win_start = peak_frame.saturating_sub(half);
        let win_end = (peak_frame + half + 1).min(buf.len());
        let win_len = win_end.saturating_sub(win_start);
        if win_len > 0 {
            let mut mix_e = 0.0;
            for i in win_start..win_end {
                mix_e += buf.left[i] * buf.left[i] + buf.right[i] * buf.right[i];
            }
            if mix_e > 1e-18 {
                for &(name, sbuf) in stem_list {
                    let s_end = win_end.min(sbuf.len());
                    if s_end <= win_start {
                        continue;
                    }
                    let mut dot = 0.0;
                    let mut stem_e = 0.0;
                    for i in win_start..s_end {
                        let sl = sbuf.left[i];
                        let sr_s = sbuf.right[i];
                        dot += sl * buf.left[i] + sr_s * buf.right[i];
                        stem_e += sl * sl + sr_s * sr_s;
                    }
                    let local_rms = (stem_e / (2.0 * (win_len as f64))).sqrt();
                    let local_rms_dbfs = amp_to_db(local_rms);
                    if local_rms_dbfs <= -120.0 {
                        continue;
                    }
                    let projected_share = dot / mix_e;
                    top_contributors.push(TrackPeakContribution {
                        track: name.to_string(),
                        projected_share: round3(projected_share),
                        local_rms_dbfs: round2(local_rms_dbfs),
                    });
                }
                top_contributors.sort_by(|a, b| {
                    b.projected_share
                        .total_cmp(&a.projected_share)
                        .then_with(|| b.local_rms_dbfs.total_cmp(&a.local_rms_dbfs))
                        .then_with(|| a.track.cmp(&b.track))
                });
                top_contributors.truncate(5);
            }
        }
    }

    PeakLocation {
        bar,
        beat,
        bar_beat,
        frame: peak_frame,
        seconds: round6((peak_frame as f64) / (sr as f64)),
        value_dbtp: round3(amp_to_db(tp_linear)),
        top_contributors,
    }
}

pub fn build_per_bar_metrics(
    buf: &StereoBuffer,
    tempo: &TempoMap,
    bar_range: Option<BarRange>,
    tp_filter: &TruePeakFilter,
) -> Vec<BarMetrics> {
    let sr = buf.sample_rate;
    if buf.is_empty() || sr == 0 {
        return Vec::new();
    }

    let range = match bar_range {
        Some(br) => br,
        None => {
            let total_beats = tempo.frame_to_beat(buf.len() as u64, sr);
            let bpb = tempo.beats_per_bar();
            let est_bars = (total_beats / bpb).ceil().max(1.0) as u32;
            BarRange::full(est_bars)
        }
    };

    let origin_frame = tempo.bar_to_frame(range.start_bar, sr);
    let mut out = Vec::with_capacity(range.len_bars() as usize);

    for bar in range.start_bar..range.end_bar {
        let s = tempo.bar_to_frame(bar, sr).saturating_sub(origin_frame) as usize;
        let e =
            (tempo.bar_to_frame(bar + 1, sr).saturating_sub(origin_frame) as usize).min(buf.len());
        if s >= e {
            break;
        }
        let sl = &buf.left[s..e];
        let sr_s = &buf.right[s..e];

        let mut peak = 0.0_f64;
        let mut sum_sq = 0.0_f64;
        for i in 0..sl.len() {
            let l = sl[i];
            let r = sr_s[i];
            peak = peak.max(l.abs()).max(r.abs());
            sum_sq += l * l + r * r;
        }
        let rms = (sum_sq / (2.0 * (sl.len() as f64))).sqrt();
        let peak_db = amp_to_db(peak);
        let rms_db = amp_to_db(rms);
        let (tp_lin, _) = tp_filter.measure_stereo(sl, sr_s);
        let tp_db = amp_to_db(tp_lin);
        let lufs = loudness_integrated_slice(sl, sr_s, sr).map(round2);
        let corr = correlation_slice(sl, sr_s).map(round3);

        out.push(BarMetrics {
            bar,
            lufs,
            rms_dbfs: round2(rms_db),
            peak_dbfs: round3(peak_db),
            true_peak_dbtp: round3(tp_db),
            correlation: corr,
            crest_db: round2((peak_db - rms_db).max(0.0)),
        });
    }

    out
}
