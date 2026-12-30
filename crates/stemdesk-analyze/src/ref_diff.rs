use stemdesk_schema::report::WindowRefDiff;
use stemdesk_schema::{AudioAnalysis, BandDelta, RefDiffReport, StereoBuffer, TempoMap};

use crate::{AnalyzeError, analyze_audio, slice_buffer};

const BAND_SILENT_FLOOR_DB: f64 = -90.0;
const BAND_NEGLIGIBLE_DB: f64 = -70.0;
const BAND_NEGLIGIBLE_REL_DB: f64 = -55.0;

#[inline]
fn is_band_silent(rms_dbfs: f64, relative_db: f64) -> bool {
    rms_dbfs <= BAND_SILENT_FLOOR_DB
        || (rms_dbfs <= BAND_NEGLIGIBLE_DB && relative_db <= BAND_NEGLIGIBLE_REL_DB)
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

fn compare_bands(
    mix: &AudioAnalysis,
    reference: &AudioAnalysis,
    gain_offset_db: f64,
    mut diagnostics: Option<&mut Vec<String>>,
) -> Vec<BandDelta> {
    let mix_bands = mix.bands.iter_named();
    let ref_bands = reference.bands.iter_named();
    let mut bands = Vec::with_capacity(7);

    for ((name, mb), (_, rb)) in mix_bands.iter().zip(ref_bands.iter()) {
        let mix_silent = is_band_silent(mb.rms_dbfs, mb.relative_db);
        let ref_silent = is_band_silent(rb.rms_dbfs, rb.relative_db);
        let ref_matched_silent = (rb.rms_dbfs + gain_offset_db) <= BAND_SILENT_FLOOR_DB;

        let (level_delta_db, width_delta, correlation_delta) = if mix_silent
            && (ref_silent || ref_matched_silent)
        {
            (0.0, 0.0, None)
        } else {
            let mix_eff = mb.rms_dbfs.max(BAND_SILENT_FLOOR_DB);
            let ref_eff = rb.rms_dbfs.max(BAND_SILENT_FLOOR_DB);
            let ld = round2(mix_eff - (ref_eff + gain_offset_db));
            let wd = if !mix_silent && !ref_silent {
                round3(mb.width - rb.width)
            } else {
                0.0
            };
            let cd = if !mix_silent && !ref_silent {
                match (mb.correlation, rb.correlation) {
                    (Some(mc), Some(rc)) => Some(round3(mc - rc)),
                    _ => None,
                }
            } else {
                None
            };

            if let Some(diag) = diagnostics.as_deref_mut() {
                if ld.abs() >= 2.5 {
                    let dir = if ld > 0.0 { "hotter" } else { "quieter" };
                    diag.push(format!(
                            "{name} ({:.0}-{:.0} Hz) is {ld:+.2} dB {dir} than loudness-matched reference",
                            mb.hz_low, mb.hz_high
                        ));
                }
                if !mix_silent && !ref_silent && wd.abs() >= 0.15 {
                    let dir = if wd > 0.0 { "wider" } else { "narrower" };
                    diag.push(format!(
                        "{name} stereo width is {wd:+.3} {dir} than reference"
                    ));
                }
            }
            (ld, wd, cd)
        };

        bands.push(BandDelta {
            band: (*name).to_string(),
            hz_range: [mb.hz_low, mb.hz_high],
            level_delta_db,
            width_delta,
            correlation_delta,
        });
    }

    bands
}

pub fn compare_reference(mix: &AudioAnalysis, reference: &AudioAnalysis) -> RefDiffReport {
    let lufs_delta = match (mix.lufs_i, reference.lufs_i) {
        (Some(m), Some(r)) => Some(round2(m - r)),
        _ => None,
    };
    let gain_offset_db = lufs_delta.unwrap_or_else(|| round2(mix.rms_dbfs - reference.rms_dbfs));

    let lra_delta = match (mix.lra_lu, reference.lra_lu) {
        (Some(m), Some(r)) => Some(round2(m - r)),
        _ => None,
    };
    let crest_delta = round2(mix.crest_db - reference.crest_db);
    let plr_delta = match (mix.plr_db, reference.plr_db) {
        (Some(m), Some(r)) => Some(round2(m - r)),
        _ => None,
    };
    let spectral_centroid_delta_hz =
        round2(mix.spectral_centroid_hz - reference.spectral_centroid_hz);

    let mut diagnostics = Vec::new();

    if let Some(dl) = lufs_delta
        && dl.abs() >= 1.5
    {
        let dir = if dl > 0.0 { "louder" } else { "quieter" };
        diagnostics.push(format!(
            "Integrated loudness is {dl:+.2} LU {dir} than reference (mix={:.2} LUFS, ref={:.2} LUFS)",
            mix.lufs_i.unwrap_or(0.0),
            reference.lufs_i.unwrap_or(0.0)
        ));
    }

    if crest_delta.abs() >= 2.5 {
        let desc = if crest_delta > 0.0 {
            "more dynamic / less dense"
        } else {
            "more compressed / denser"
        };
        diagnostics.push(format!(
            "Crest factor is {crest_delta:+.2} dB ({desc}) relative to reference"
        ));
    }

    let bands = compare_bands(mix, reference, gain_offset_db, Some(&mut diagnostics));

    if !mix.sub_mono_safe && reference.sub_mono_safe {
        diagnostics.push(
            "Sub/low-end (<120 Hz) fails mono safety check while reference is mono-safe"
                .to_string(),
        );
    }

    RefDiffReport {
        mix_lufs_i: mix.lufs_i,
        ref_lufs_i: reference.lufs_i,
        gain_offset_db,
        lufs_delta,
        lra_delta,
        crest_delta,
        plr_delta,
        spectral_centroid_delta_hz,
        bands,
        diagnostics,
        windows: None,
    }
}

/// Compare two aligned stereo buffers overall and per-bar using the global loudness match offset.
pub fn compare_reference_by_bar(
    mix_buf: &StereoBuffer,
    ref_buf: &StereoBuffer,
    tempo: &TempoMap,
    start_bar: u32,
) -> Result<RefDiffReport, AnalyzeError> {
    if mix_buf.sample_rate != ref_buf.sample_rate {
        return Err(AnalyzeError::Message(format!(
            "Sample rate mismatch for by-bar reference diff: {} vs {}",
            mix_buf.sample_rate, ref_buf.sample_rate
        )));
    }
    let sr = mix_buf.sample_rate;
    let mix_a = analyze_audio(mix_buf, None, None, None, false)?;
    let ref_a = analyze_audio(ref_buf, None, None, None, false)?;
    let mut report = compare_reference(&mix_a, &ref_a);

    let common_len = mix_buf.len().min(ref_buf.len());
    let origin_frame = tempo.bar_to_frame(start_bar, sr);
    let mut windows = Vec::new();
    let mut bar = start_bar;
    let mut index = 0u32;

    loop {
        let s = tempo.bar_to_frame(bar, sr).saturating_sub(origin_frame) as usize;
        if s >= common_len {
            break;
        }
        let e =
            (tempo.bar_to_frame(bar + 1, sr).saturating_sub(origin_frame) as usize).min(common_len);
        if e.saturating_sub(s) < 16 {
            break;
        }
        let m_slice = slice_buffer(mix_buf, s, e)?;
        let r_slice = slice_buffer(ref_buf, s, e)?;
        let ma = analyze_audio(&m_slice, None, None, None, false)?;
        let ra = analyze_audio(&r_slice, None, None, None, false)?;
        let lufs_delta = match (ma.lufs_i, ra.lufs_i) {
            (Some(m), Some(r)) => Some(round2(m - r)),
            _ => None,
        };
        let crest_delta = round2(ma.crest_db - ra.crest_db);
        let bands = compare_bands(&ma, &ra, report.gain_offset_db, None);

        windows.push(WindowRefDiff {
            index,
            bar: Some(bar),
            start_sec: round6((s as f64) / (sr as f64)),
            end_sec: round6((e as f64) / (sr as f64)),
            lufs_delta,
            crest_delta,
            bands,
        });

        bar += 1;
        index += 1;
    }

    report.windows = Some(windows);
    Ok(report)
}
