pub mod loudness;
pub mod masking;
pub mod ref_diff;
pub mod spectrum;
pub mod timeline;
pub mod true_peak;

use stemdesk_schema::{
    AudioAnalysis, BarRange, MaskingClash, RefDiffReport, StereoBuffer, TempoMap, amp_to_db,
};
use thiserror::Error;

use crate::loudness::{loudness_integrated_slice, measure_loudness};
use crate::spectrum::analyze_spectrum;
use crate::timeline::{build_peak_location, build_per_bar_metrics, correlation_slice};
use crate::true_peak::TruePeakFilter;

#[derive(Debug, Error)]
pub enum AnalyzeError {
    #[error("Analysis error: {0}")]
    Message(String),
}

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

pub fn true_peak_linear(buf: &StereoBuffer) -> (f64, usize) {
    TruePeakFilter::new().measure_stereo(&buf.left, &buf.right)
}

pub fn loudness_integrated(buf: &StereoBuffer) -> Option<f64> {
    loudness_integrated_slice(&buf.left, &buf.right, buf.sample_rate).map(round2)
}

pub fn analyze_audio(
    buf: &StereoBuffer,
    tempo: Option<&TempoMap>,
    bar_range: Option<BarRange>,
    stems: Option<&[(&str, &StereoBuffer)]>,
    include_per_bar: bool,
) -> Result<AudioAnalysis, AnalyzeError> {
    if buf.is_empty() || buf.sample_rate == 0 {
        return Err(AnalyzeError::Message(
            "Empty audio buffer or zero sample rate".into(),
        ));
    }
    if !buf.is_all_finite() {
        return Err(AnalyzeError::Message(
            "Non-finite sample encountered in audio buffer".into(),
        ));
    }

    let n = buf.len();
    let sr = buf.sample_rate;

    let mut sample_peak = 0.0_f64;
    let mut sum_sq = 0.0_f64;
    let mut sum_l = 0.0_f64;
    let mut sum_r = 0.0_f64;
    for i in 0..n {
        let l = buf.left[i];
        let r = buf.right[i];
        sample_peak = sample_peak.max(l.abs()).max(r.abs());
        sum_sq += l * l + r * r;
        sum_l += l;
        sum_r += r;
    }

    let rms = (sum_sq / (2.0 * (n as f64))).sqrt();
    let peak_dbfs = amp_to_db(sample_peak);
    let rms_dbfs = amp_to_db(rms);
    let dc_lin = (sum_l / (n as f64)).abs().max((sum_r / (n as f64)).abs());
    let dc_offset_dbfs = amp_to_db(dc_lin);

    let tp_filter = TruePeakFilter::new();
    let (tp_lin, peak_frame) = tp_filter.measure_stereo(&buf.left, &buf.right);
    let true_peak_dbtp = amp_to_db(tp_lin);

    let lm = measure_loudness(&buf.left, &buf.right, sr);
    let lufs_i = lm.lufs_i.map(round2);
    let lufs_s_max = lm.lufs_s_max.map(round2);
    let lufs_s_min = lm.lufs_s_min.map(round2);
    let lufs_m_max = lm.lufs_m_max.map(round2);
    let lra_lu = lm.lra_lu.map(round2);

    let correlation = correlation_slice(&buf.left, &buf.right).map(round3);
    let crest_db = round2((peak_dbfs - rms_dbfs).max(0.0));
    let plr_db = lm.lufs_i.map(|l| round2(true_peak_dbtp - l));

    let spec = analyze_spectrum(&buf.left, &buf.right, sr, rms_dbfs);
    let peak_location = build_peak_location(buf, tp_lin, peak_frame, tempo, bar_range, stems);

    let per_bar = if include_per_bar {
        if let Some(tm) = tempo {
            build_per_bar_metrics(buf, tm, bar_range, &tp_filter)
        } else {
            Vec::new()
        }
    } else {
        Vec::new()
    };

    let mut warnings = Vec::new();
    if peak_dbfs < -100.0 {
        warnings.push(format!(
            "Signal is effectively silent (peak={peak_dbfs:.2} dBFS)"
        ));
    }
    if true_peak_dbtp > -0.1 {
        warnings.push(format!(
            "True-peak clipping/ISP risk: {true_peak_dbtp:.2} dBTP exceeds -0.1 dBTP"
        ));
    }
    if dc_offset_dbfs > -40.0 {
        warnings.push(format!(
            "Significant DC offset detected: {dc_offset_dbfs:.2} dBFS"
        ));
    }
    if let Some(w) = spec.sub_mono_warning {
        warnings.push(w);
    }

    Ok(AudioAnalysis {
        seconds: round6((n as f64) / (sr as f64)),
        frames: n,
        peak_dbfs: round3(peak_dbfs),
        true_peak_dbtp: round3(true_peak_dbtp),
        lufs_i,
        rms_dbfs: round2(rms_dbfs),
        correlation,
        lufs_s_max,
        lufs_s_min,
        lufs_m_max,
        lra_lu,
        crest_db,
        plr_db,
        dc_offset_dbfs: round2(dc_offset_dbfs),
        spectral_centroid_hz: spec.spectral_centroid_hz,
        sub_mono_safe: spec.sub_mono_safe,
        bands: spec.bands,
        peak_location,
        per_bar,
        warnings,
    })
}

pub fn detect_masking(
    stems: &[(&str, &StereoBuffer)],
    tempo: &TempoMap,
    bar_range: BarRange,
) -> Vec<MaskingClash> {
    masking::detect_masking(stems, tempo, bar_range)
}

pub fn slice_buffer(
    buf: &StereoBuffer,
    start_frame: usize,
    end_frame: usize,
) -> Result<StereoBuffer, AnalyzeError> {
    if start_frame >= end_frame || end_frame > buf.len() {
        return Err(AnalyzeError::Message(format!(
            "Invalid audio slice [{start_frame}..{end_frame}) for buffer of {} frames",
            buf.len()
        )));
    }
    Ok(StereoBuffer::from_vecs(
        buf.left[start_frame..end_frame].to_vec(),
        buf.right[start_frame..end_frame].to_vec(),
        buf.sample_rate,
    ))
}

pub fn compare_reference(mix: &AudioAnalysis, reference: &AudioAnalysis) -> RefDiffReport {
    ref_diff::compare_reference(mix, reference)
}

pub fn compare_reference_by_bar(
    mix_buf: &StereoBuffer,
    ref_buf: &StereoBuffer,
    tempo: &TempoMap,
    start_bar: u32,
) -> Result<RefDiffReport, AnalyzeError> {
    ref_diff::compare_reference_by_bar(mix_buf, ref_buf, tempo, start_bar)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::TAU;
    use stemdesk_schema::TimeSig;

    fn sine_stereo(freq: f64, amp: f64, frames: usize, sr: u32) -> StereoBuffer {
        let mut buf = StereoBuffer::zeros(frames, sr);
        for i in 0..frames {
            let v = amp * (TAU * freq * (i as f64) / (sr as f64)).sin();
            buf.left[i] = v;
            buf.right[i] = v;
        }
        buf
    }

    #[test]
    fn reference_meter_matches_python_baseline_and_ebur128() {
        let full_scale = sine_stereo(1000.0, 1.0, 48_000, 48_000);
        let lufs = loudness_integrated(&full_scale).expect("non-silent");
        assert!(
            (lufs - (-0.04)).abs() <= 0.06,
            "expected -0.04 +- 0.06, got {lufs}"
        );

        let silent = StereoBuffer::zeros(48_000, 48_000);
        assert_eq!(loudness_integrated(&silent), None);

        let tone04 = sine_stereo(1000.0, 0.4, 48_000, 48_000);
        let (tp, _) = true_peak_linear(&tone04);
        assert!((tp - 0.4).abs() <= 0.001, "expected 0.4 +- 0.001, got {tp}");

        for sr in [48_000_u32, 44_100_u32, 96_000_u32] {
            let sig = sine_stereo(1000.0, 0.5, (sr as usize) * 4, sr);
            let ours = loudness_integrated(&sig).expect("loudness");
            let mut ebu = ebur128::EbuR128::new(2, sr, ebur128::Mode::I).unwrap();
            let mut inter = Vec::with_capacity(sig.len() * 2);
            for i in 0..sig.len() {
                inter.push(sig.left[i]);
                inter.push(sig.right[i]);
            }
            ebu.add_frames_f64(&inter).unwrap();
            let ref_lufs = ebu.loudness_global().unwrap();
            assert!(
                (ours - ref_lufs).abs() < 0.08,
                "sr={sr}: ours={ours} vs ebur128={ref_lufs}"
            );
        }
    }

    #[test]
    fn true_peak_detects_intersample_peak() {
        let n = 4096;
        let mut buf = StereoBuffer::zeros(n, 48_000);
        for i in 0..n {
            let v = (TAU * 0.25 * (i as f64) + std::f64::consts::FRAC_PI_4).sin();
            buf.left[i] = v;
            buf.right[i] = v;
        }
        let sample_peak = buf.left.iter().map(|v| v.abs()).fold(0.0_f64, f64::max);
        assert!(sample_peak < 0.72);
        let (tp, _) = true_peak_linear(&buf);
        assert!(tp > 0.99 && tp < 1.02, "ISP detection failed: {tp}");
    }

    #[test]
    fn spectral_sub_mono_warning_and_bands() {
        let n = 48_000;
        let mut sub_oop = StereoBuffer::zeros(n, 48_000);
        for i in 0..n {
            let v = 0.5 * (TAU * 40.0 * (i as f64) / 48_000.0).sin();
            sub_oop.left[i] = v;
            sub_oop.right[i] = -v;
        }
        let a = analyze_audio(&sub_oop, None, None, None, false).unwrap();
        assert!(!a.sub_mono_safe);
        assert!(a.bands.sub.rms_dbfs > -15.0);
        assert!(a.bands.air.rms_dbfs < -60.0);
        assert!(a.warnings.iter().any(|w| w.contains("Sub/low-end")));

        let sub_mono = sine_stereo(40.0, 0.5, n, 48_000);
        let b = analyze_audio(&sub_mono, None, None, None, false).unwrap();
        assert!(b.sub_mono_safe);
    }

    #[test]
    fn bar_range_timeline_peak_attribution_and_masking() {
        let tm = TempoMap::constant(120.0, TimeSig::default()).unwrap();
        let br = BarRange {
            start_bar: 5,
            end_bar: 9,
        };
        let n = 48_000 * 8;
        let mut kick = StereoBuffer::zeros(n, 48_000);
        let mut bass = StereoBuffer::zeros(n, 48_000);
        let mut mix = StereoBuffer::zeros(n, 48_000);

        for i in 0..n {
            let t = (i as f64) / 48_000.0;
            let k = 0.35 * (TAU * 120.0 * t).sin();
            let b = 0.30 * (TAU * 120.0 * t).sin();
            kick.left[i] = k;
            kick.right[i] = k;
            bass.left[i] = b;
            bass.right[i] = b;
            mix.left[i] = k + b;
            mix.right[i] = k + b;
        }
        for i in 192_000..192_480 {
            kick.left[i] += 0.5;
            kick.right[i] += 0.5;
            mix.left[i] += 0.5;
            mix.right[i] += 0.5;
        }

        let stems = [("Kick", &kick), ("Bass", &bass)];
        let report = analyze_audio(&mix, Some(&tm), Some(br), Some(&stems), true).unwrap();
        assert_eq!(report.per_bar.len(), 4);
        assert_eq!(report.per_bar[0].bar, 5);
        assert_eq!(report.per_bar[3].bar, 8);
        assert_eq!(report.peak_location.bar, Some(7));
        assert!(!report.peak_location.top_contributors.is_empty());
        assert_eq!(report.peak_location.top_contributors[0].track, "Kick");
        assert!(report.lra_lu.is_some());

        let clashes = detect_masking(&stems, &tm, br);
        assert!(!clashes.is_empty(), "expected bass-band clash at 120 Hz");
        assert_eq!(clashes[0].band, "bass");
        assert!((5..9).contains(&clashes[0].worst_bar));
    }

    #[test]
    fn ref_diff_loudness_matched() {
        let tm = TempoMap::constant(120.0, TimeSig::default()).unwrap();
        let mix_buf = sine_stereo(1000.0, 0.25, 48_000 * 4, 48_000);
        let ref_buf = sine_stereo(1000.0, 0.50, 48_000 * 4, 48_000);
        let mix_a = analyze_audio(&mix_buf, Some(&tm), None, None, false).unwrap();
        let ref_a = analyze_audio(&ref_buf, Some(&tm), None, None, false).unwrap();
        let diff = compare_reference(&mix_a, &ref_a);
        assert!((diff.gain_offset_db - (-6.02)).abs() < 0.15);
        let mid = diff.bands.iter().find(|b| b.band == "mid").unwrap();
        assert!(mid.level_delta_db.abs() < 0.2, "got {}", mid.level_delta_db);
    }
}

#[cfg(test)]
mod edge_tests {
    use super::*;
    use stemdesk_schema::{TempoCurve, TempoPoint, TimeSig};

    #[test]
    fn rejects_empty_and_non_finite_and_warns_on_dc_and_silence() {
        let empty = StereoBuffer::zeros(0, 48_000);
        assert!(analyze_audio(&empty, None, None, None, false).is_err());

        let mut nan_buf = StereoBuffer::zeros(1024, 48_000);
        nan_buf.left[10] = f64::NAN;
        assert!(analyze_audio(&nan_buf, None, None, None, false).is_err());

        let silent = StereoBuffer::zeros(2048, 48_000);
        let sa = analyze_audio(&silent, None, None, None, false).unwrap();
        assert_eq!(sa.lufs_i, None);
        assert!(sa.peak_dbfs.is_finite());
        assert!(sa.warnings.iter().any(|w| w.contains("silent")));

        let mut dc = StereoBuffer::zeros(4096, 48_000);
        dc.left.fill(0.1);
        dc.right.fill(0.1);
        let da = analyze_audio(&dc, None, None, None, false).unwrap();
        assert!(da.warnings.iter().any(|w| w.contains("DC offset")));
    }

    #[test]
    fn variable_tempo_map_bar_timeline_stays_exact() {
        let tm = TempoMap::from_points(
            120.0,
            &[
                TempoPoint {
                    beat: 0.0,
                    bpm: 120.0,
                    curve: TempoCurve::Step,
                },
                TempoPoint {
                    beat: 4.0,
                    bpm: 160.0,
                    curve: TempoCurve::Step,
                },
            ],
            TimeSig::default(),
        )
        .unwrap();
        let total = tm.bar_to_frame(3, 48_000) as usize;
        let mut buf = StereoBuffer::zeros(total, 48_000);
        for i in 0..total {
            let v = 0.25 * (std::f64::consts::TAU * 440.0 * (i as f64) / 48_000.0).sin();
            buf.left[i] = v;
            buf.right[i] = v;
        }
        let rep = analyze_audio(&buf, Some(&tm), Some(BarRange::full(2)), None, true).unwrap();
        assert_eq!(rep.per_bar.len(), 2);
        assert_eq!(rep.per_bar[0].bar, 1);
        assert_eq!(rep.per_bar[1].bar, 2);
    }

    #[test]
    fn mono_loss_db_and_sub_warning_min_correlation() {
        let n = 48_000;
        let mut mono = StereoBuffer::zeros(n, 48_000);
        let mut hard_pan = StereoBuffer::zeros(n, 48_000);
        let mut anti = StereoBuffer::zeros(n, 48_000);
        let mut mixed_low = StereoBuffer::zeros(n, 48_000);

        for i in 0..n {
            let t = (i as f64) / 48_000.0;
            let s = 0.5 * (std::f64::consts::TAU * 1000.0 * t).sin();
            mono.left[i] = s;
            mono.right[i] = s;

            hard_pan.left[i] = s;
            hard_pan.right[i] = 0.0;

            anti.left[i] = s;
            anti.right[i] = -s;

            // Out-of-phase 40 Hz sub + strong mono 90 Hz bass: sub fails while low120 is mostly mono.
            let sub = 0.12 * (std::f64::consts::TAU * 40.0 * t).sin();
            let bass90 = 0.5 * (std::f64::consts::TAU * 90.0 * t).sin();
            mixed_low.left[i] = bass90 + sub;
            mixed_low.right[i] = bass90 - sub;
        }

        let am = analyze_audio(&mono, None, None, None, false).unwrap();
        assert_eq!(am.bands.mid.mono_loss_db, Some(0.0));
        assert_eq!(am.bands.air.mono_loss_db, None);

        let ah = analyze_audio(&hard_pan, None, None, None, false).unwrap();
        let loss = ah.bands.mid.mono_loss_db.unwrap();
        assert!(
            (loss - 3.01).abs() < 0.05,
            "expected ~3.01 dB loss, got {loss}"
        );

        let aa = analyze_audio(&anti, None, None, None, false).unwrap();
        assert!(aa.bands.mid.mono_loss_db.unwrap() >= 59.9);

        let ax = analyze_audio(&mixed_low, None, None, None, false).unwrap();
        assert!(!ax.sub_mono_safe);
        let warn = ax
            .warnings
            .iter()
            .find(|w| w.contains("Sub/low-end"))
            .expect("sub warning");
        assert!(
            warn.contains("correlation=-"),
            "warning should report negative sub correlation, got: {warn}"
        );
    }

    #[test]
    fn masking_overlap_catches_downbeat_transients_96khz_and_phase_cancellation() {
        let tm = TempoMap::constant(120.0, TimeSig::default()).unwrap();
        let br = BarRange::full(2);
        let sr = 96_000_u32;
        let total = tm.bar_to_frame(3, sr) as usize;
        let mut kick = StereoBuffer::zeros(total, sr);
        let mut bass = StereoBuffer::zeros(total, sr);

        // 30 ms bursts at every downbeat/beat (0.0s, 0.5s, 1.0s, ...) in opposite phase at 120 Hz.
        // The old zero-overlap 100ms hop @ 96kHz skipped 57.3% of frames and nulled beat onsets.
        let burst = (sr as usize * 35) / 1000;
        for beat in 0..8 {
            let start = (beat * sr as usize) / 2;
            for j in 0..burst {
                let idx = start + j;
                if idx < total {
                    let t = (idx as f64) / (sr as f64);
                    let v = 0.4 * (std::f64::consts::TAU * 120.0 * t).sin();
                    kick.left[idx] = v;
                    kick.right[idx] = v;
                    bass.left[idx] = -v;
                    bass.right[idx] = -v;
                }
            }
        }

        let stems = [("Kick", &kick), ("Bass", &bass)];
        let clashes = detect_masking(&stems, &tm, br);
        let bass_clash = clashes
            .iter()
            .find(|c| c.band == "bass")
            .expect("expected bass clash at 96 kHz downbeats");
        let corr = bass_clash
            .phase_correlation
            .expect("expected phase_correlation");
        assert!(
            corr < -0.95,
            "expected destructive phase correlation ~ -1.0, got {corr}"
        );
    }

    #[test]
    fn ref_diff_floor_gates_silent_bands_and_supports_by_bar_windows() {
        let tm = TempoMap::constant(120.0, TimeSig::default()).unwrap();
        let sr = 48_000_u32;
        let bar_frames = tm.bar_to_frame(2, sr) as usize;
        let total = bar_frames * 2;

        // Pure 1 kHz sines differing by 6 dB: all non-mid bands are silent and must not trigger false alerts.
        let mut mix = StereoBuffer::zeros(total, sr);
        let mut reference = StereoBuffer::zeros(total, sr);
        for i in 0..total {
            let t = (i as f64) / (sr as f64);
            let s = (std::f64::consts::TAU * 1000.0 * t).sin();
            // Bar 1: mix louder; Bar 2: mix quieter (averages cancel globally, visible per-bar).
            let gm = if i < bar_frames { 0.4 } else { 0.1 };
            mix.left[i] = gm * s;
            mix.right[i] = gm * s;
            reference.left[i] = 0.25 * s;
            reference.right[i] = 0.25 * s;
        }

        let report = compare_reference_by_bar(&mix, &reference, &tm, 1).unwrap();
        let air = report.bands.iter().find(|b| b.band == "air").unwrap();
        assert_eq!(air.level_delta_db, 0.0);
        assert!(
            !report.diagnostics.iter().any(|d| d.starts_with("air")),
            "silent air band should not emit diagnostic: {:?}",
            report.diagnostics
        );

        let windows = report.windows.expect("expected by-bar windows");
        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].bar, Some(1));
        assert_eq!(windows[1].bar, Some(2));
        assert!(windows[0].lufs_delta.unwrap() > 3.0);
        assert!(windows[1].lufs_delta.unwrap() < -6.0);
    }
}
