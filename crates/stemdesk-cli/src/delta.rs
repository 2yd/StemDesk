//! Compact comparisons of saved reports, with exact changes retained on disk in each take.
use crate::diagnostic::failure;
use anyhow::{Result, ensure};
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use stemdesk_dsp::io::{probe_audio, read_audio};
use stemdesk_schema::{ProcessorTelemetry, RenderReport};

pub fn wav_for_take(take_path: &Path, report: &RenderReport) -> PathBuf {
    let local = if take_path.is_dir() {
        take_path.join("mix.wav")
    } else {
        take_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."))
            .join("mix.wav")
    };
    if local.is_file() {
        local
    } else {
        PathBuf::from(&report.path)
    }
}

/// Decoded PCM equality check across two rendered mix WAVs sharing sample rate & frame count.
pub fn attach_pcm_check(changes: &mut Value, a_wav: &Path, b_wav: &Path) -> Result<()> {
    let meta_a = probe_audio(a_wav)?;
    let meta_b = probe_audio(b_wav)?;
    ensure!(
        meta_a.sample_rate == meta_b.sample_rate && meta_a.frames == meta_b.frames,
        failure(
            "RANGE_MISMATCH",
            json!({
                "a_frames": meta_a.frames,
                "b_frames": meta_b.frames,
                "a_sample_rate": meta_a.sample_rate,
                "b_sample_rate": meta_b.sample_rate,
            }),
            "PCM comparison requires matching sample rate and frame count"
        )
    );
    let buf_a = read_audio(a_wav, meta_a.sample_rate)?;
    let buf_b = read_audio(b_wav, meta_b.sample_rate)?;
    let frames = buf_a.len().min(buf_b.len());
    let mut diff_frames = 0usize;
    let mut max_abs_diff = 0.0_f64;
    for i in 0..frames {
        let dl = (buf_a.left[i] - buf_b.left[i]).abs();
        let dr = (buf_a.right[i] - buf_b.right[i]).abs();
        let d = dl.max(dr);
        if d > 0.0 {
            diff_frames += 1;
            if d > max_abs_diff {
                max_abs_diff = d;
            }
        }
    }
    let identical = diff_frames == 0 && buf_a.len() == buf_b.len();
    if let Some(obj) = changes.as_object_mut() {
        obj.insert("audio_identical".into(), json!(identical));
        obj.insert("pcm_window_frames".into(), json!(frames));
        if !identical {
            obj.insert("pcm_diff_frames".into(), json!(diff_frames));
            obj.insert(
                "pcm_max_abs_diff".into(),
                json!((max_abs_diff * 1e9).round() / 1e9),
            );
        }
    }
    Ok(())
}

pub fn compatible(a: &RenderReport, b: &RenderReport) -> Result<()> {
    check_window(
        a,
        b.sample_rate,
        b.bpm,
        b.render_range.start_bar,
        b.render_range.end_bar,
        b.mix.frames as u64,
        b.loop_render,
    )
}

pub fn check_window(
    a: &RenderReport,
    sr: u32,
    bpm: f64,
    start: u32,
    end: u32,
    frames: u64,
    looped: bool,
) -> Result<()> {
    ensure!(
        a.sample_rate == sr
            && a.bpm == bpm
            && a.render_range.start_bar == start
            && a.render_range.end_bar == end
            && a.mix.frames as u64 == frames
            && a.loop_render == looped,
        failure(
            "RANGE_MISMATCH",
            json!({}),
            "Compare the same BPM, bars, loop mode, frame count and sample rate"
        )
    );
    Ok(())
}

fn diff(out: &mut Map<String, Value>, key: &str, a: Option<f64>, b: Option<f64>) {
    if a == b {
        return;
    }
    let value = match (a, b) {
        (Some(x), Some(y)) => json!(((y - x) * 1000.).round() / 1000.),
        _ => json!({"from":a,"to":b}),
    };
    if value.as_f64() != Some(0.) {
        out.insert(key.into(), value);
    }
}

fn fx_delta(
    old: &[ProcessorTelemetry],
    new: &[ProcessorTelemetry],
    fx: Option<&str>,
) -> Result<Map<String, Value>> {
    let ids: BTreeSet<_> = old
        .iter()
        .chain(new)
        .map(|f| f.fx_id.as_str())
        .filter(|id| fx.is_none_or(|v| v == *id))
        .collect();
    ensure!(
        fx.is_none() || !ids.is_empty(),
        failure(
            "FX_NOT_FOUND",
            json!({"fx":fx}),
            "Unknown effect in both reports"
        )
    );
    let mut changes = Map::new();
    for id in ids {
        let a = old.iter().find(|f| f.fx_id == id);
        let b = new.iter().find(|f| f.fx_id == id);
        let (Some(a), Some(b)) = (a, b) else {
            changes.insert(
                id.into(),
                json!(if b.is_some() { "added" } else { "removed" }),
            );
            continue;
        };
        if a == b {
            continue;
        }
        let (a, b) = (serde_json::to_value(a)?, serde_json::to_value(b)?);
        let mut fields = Map::new();
        let keys: BTreeSet<_> = a
            .as_object()
            .unwrap()
            .keys()
            .chain(b.as_object().unwrap().keys())
            .collect();
        for k in keys {
            if a[k] == b[k] {
                continue;
            }
            if a[k].is_number() && b[k].is_number() {
                diff(&mut fields, k, a[k].as_f64(), b[k].as_f64());
            } else {
                fields.insert(k.clone(), json!({"from":a[k],"to":b[k]}));
            }
        }
        if !fields.is_empty() {
            changes.insert(id.into(), Value::Object(fields));
        }
    }
    Ok(changes)
}

pub fn compare(
    a: &RenderReport,
    b: &RenderReport,
    owner: Option<&str>,
    fx: Option<&str>,
) -> Result<Value> {
    compatible(a, b)?;
    let mut changes = Map::new();
    let (x, y) = (&a.mix, &b.mix);
    diff(&mut changes, "lufs_i", x.lufs_i, y.lufs_i);
    for (k, u, v) in [
        ("true_peak_dbtp", x.true_peak_dbtp, y.true_peak_dbtp),
        ("safety_gain_db", a.safety_gain_db, b.safety_gain_db),
        ("rms_dbfs", x.rms_dbfs, y.rms_dbfs),
    ] {
        diff(&mut changes, k, Some(u), Some(v));
    }
    if x.sub_mono_safe != y.sub_mono_safe {
        changes.insert("sub_mono_safe".into(), json!(y.sub_mono_safe));
    }
    let mut bands = Map::new();
    for ((name, left), (_, right)) in x.bands.iter_named().into_iter().zip(y.bands.iter_named()) {
        if (right.relative_db - left.relative_db).abs() >= 0.095 {
            diff(
                &mut bands,
                name,
                Some(left.relative_db),
                Some(right.relative_db),
            );
        }
    }
    if !bands.is_empty() {
        changes.insert("relative_db".into(), Value::Object(bands));
    }
    if a.warnings != b.warnings {
        changes.insert("warnings".into(), json!(b.warnings));
    }
    if a.render_range.preroll_frames != b.render_range.preroll_frames {
        changes.insert("preroll_changed".into(), json!(true));
    }
    if let Some(name) = owner {
        let track = |r: &RenderReport| {
            r.tracks
                .get(name)
                .or_else(|| r.buses.get(name))
                .map(|t| t.rms_dbfs)
        };
        let (before, after) = (a.fx_telemetry.get(name), b.fx_telemetry.get(name));
        ensure!(
            name == "master"
                || before.is_some()
                || after.is_some()
                || track(a).is_some()
                || track(b).is_some(),
            failure(
                "TRACK_NOT_FOUND",
                json!({"track":name}),
                "Unknown channel in both reports"
            )
        );
        if track(a).is_some() && track(b).is_some() {
            diff(&mut changes, "track_rms_dbfs", track(a), track(b));
        }
        let fx = fx_delta(
            before.map_or(&[], Vec::as_slice),
            after.map_or(&[], Vec::as_slice),
            fx,
        )?;
        if !fx.is_empty() {
            changes.insert("fx".into(), Value::Object(fx));
        }
    }
    Ok(Value::Object(changes))
}
