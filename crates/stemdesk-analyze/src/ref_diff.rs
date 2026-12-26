use stemdesk_schema::{AudioAnalysis, BandDelta, RefDiffReport};

#[inline]
fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

#[inline]
fn round3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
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

    let mix_bands = mix.bands.iter_named();
    let ref_bands = reference.bands.iter_named();
    let mut bands = Vec::with_capacity(7);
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

    for ((name, mb), (_, rb)) in mix_bands.iter().zip(ref_bands.iter()) {
        let level_delta_db = round2(mb.rms_dbfs - (rb.rms_dbfs + gain_offset_db));
        let width_delta = round3(mb.width - rb.width);
        let correlation_delta = match (mb.correlation, rb.correlation) {
            (Some(mc), Some(rc)) => Some(round3(mc - rc)),
            _ => None,
        };

        if level_delta_db.abs() >= 2.5 {
            let dir = if level_delta_db > 0.0 {
                "hotter"
            } else {
                "quieter"
            };
            diagnostics.push(format!(
                "{name} ({:.0}-{:.0} Hz) is {level_delta_db:+.2} dB {dir} than loudness-matched reference",
                mb.hz_low, mb.hz_high
            ));
        }
        if width_delta.abs() >= 0.15 {
            let dir = if width_delta > 0.0 {
                "wider"
            } else {
                "narrower"
            };
            diagnostics.push(format!(
                "{name} stereo width is {width_delta:+.3} {dir} than reference"
            ));
        }

        bands.push(BandDelta {
            band: (*name).to_string(),
            hz_range: [mb.hz_low, mb.hz_high],
            level_delta_db,
            width_delta,
            correlation_delta,
        });
    }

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
    }
}
