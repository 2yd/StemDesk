//! Standalone interactive arrangement & stem viewer exporter.
//! Default mode writes a lightweight directory bundle (`<stem>-view/index.html`
//! and lazy-loaded `audio/<n>.js` FLAC payloads) that opens directly via `file://`
//! without any runtime server. Passing `--single-file` or `-o foo.html` writes a
//! single self-contained HTML file.
use std::{
    fs::{self, File},
    io::{BufWriter, Read, Write},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD, write::EncoderWriter};
use flacenc::{
    bitsink::ByteSink, component::BitRepr, config::Encoder, error::Verify, source::MemSource,
};
use rayon::prelude::*;
use serde::Deserialize;
use serde_json::{Value, json, value::RawValue};
use stemdesk_engine::{compile_and_validate, render_project};
use stemdesk_schema::{RenderOptions, StereoBuffer, db_to_amp};
use tempfile::NamedTempFile;

const MARKER: &str = "<!doctype html><!-- StemDesk view -->";
const SILENCE_THRESHOLD: f64 = 1e-5; // -100 dBFS
const PEAK_BINS: usize = 16384;

pub struct ExportOptions {
    pub file: PathBuf,
    pub out: Option<PathBuf>,
    pub no_cache: bool,
    pub cache_mib: Option<u64>,
    pub clap_paths: Vec<PathBuf>,
    pub only: Vec<String>,
    pub mix_only: bool,
    pub single_file: bool,
}

// Canonical maps are sorted by ID. Retain the author's lane order within
// each output group without changing serialization for the rest of the CLI.
#[derive(Deserialize)]
struct Layout<'a> {
    #[serde(borrow)]
    tracks: std::collections::BTreeMap<String, &'a RawValue>,
}

fn has_view_marker(path: &Path) -> Result<bool> {
    if !path.is_file() || path.is_symlink() {
        return Ok(false);
    }
    let mut header = [0u8; MARKER.len()];
    Ok(File::open(path)?.read_exact(&mut header).is_ok() && header == MARKER.as_bytes())
}

fn default_bundle_dir(file: &Path) -> PathBuf {
    let stem = file
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("project");
    file.with_file_name(format!("{stem}-view"))
}

pub fn export(cfg: ExportOptions) -> Result<Value> {
    let single_file = cfg.single_file
        || cfg
            .out
            .as_ref()
            .and_then(|p| p.extension())
            .is_some_and(|e| e.eq_ignore_ascii_case("html"));

    let path = fs::canonicalize(&cfg.file)?;
    let (target_html, bundle_dir, replace_html) = if single_file {
        let target = cfg.out.unwrap_or_else(|| cfg.file.with_extension("html"));
        ensure!(
            target
                .extension()
                .is_some_and(|s| s.eq_ignore_ascii_case("html")),
            "Single-file view output must end in .html"
        );
        let replace = target.try_exists()?;
        if replace {
            ensure!(
                has_view_marker(&target)? && fs::canonicalize(&target)? != path,
                "Refusing to overwrite {}. Choose another HTML path with -o",
                target.display()
            );
        }
        (target, None, replace)
    } else {
        let dir = cfg.out.unwrap_or_else(|| default_bundle_dir(&cfg.file));
        let index = dir.join("index.html");
        if dir.try_exists()? {
            ensure!(
                dir.is_dir() && !dir.is_symlink() && has_view_marker(&index)?,
                "Refusing to overwrite {}. Choose another output directory with -o",
                dir.display()
            );
        }
        let replace = index.try_exists()?;
        (index, Some(dir), replace)
    };

    let (doc, ir) = compile_and_validate(&path)?;
    for id in &cfg.only {
        ensure!(
            id == "master" || ir.tracks.contains_key(id) || ir.buses.contains_key(id),
            "Unknown audition channel {id}"
        );
        if let Some(t) = ir.tracks.get(id) {
            ensure!(!t.mute, "Cannot audition muted track {id} with --only");
        }
        if let Some(b) = ir.buses.get(id) {
            ensure!(!b.mute, "Cannot audition muted bus {id} with --only");
        }
    }
    let raw = fs::read_to_string(&path)?;
    let layout: Layout = serde_json::from_str(&raw)?;
    let mut order: Vec<_> = ir.tracks.keys().collect();
    order.sort_by_key(|&id| layout.tracks.get(id).map(|v| v.get().as_ptr()));

    let temp = tempfile::tempdir()?;
    let mut opts = RenderOptions::new(temp.path().join("render"));
    opts.use_cache = !cfg.no_cache;
    opts.cache_mib = cfg.cache_mib;
    opts.extra_clap_paths = cfg.clap_paths;
    let report = render_project(&path, &doc, &ir, &opts)?;

    for id in &cfg.only {
        ensure!(
            id == "master" || report.tracks.contains_key(id) || report.buses.contains_key(id),
            "No audio rendered for {id}"
        );
    }

    let parent = target_html
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;

    // Stage bundle audio files into a sibling temporary directory and swap atomically
    // only after all encoding and HTML serialization succeed.
    let audio_dir = bundle_dir.as_ref().map(|d| d.join("audio"));
    let staged_audio_dir = if let Some(ref d) = bundle_dir {
        Some(
            tempfile::Builder::new()
                .prefix(".audio-staging-")
                .tempdir_in(d)?,
        )
    } else {
        None
    };

    let title = cfg
        .file
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let title_html = escape_html(&title);

    let mut html = NamedTempFile::new_in(parent)?;
    let mut writer = BufWriter::new(html.as_file_mut());
    let csp = if single_file {
        "default-src 'none'; base-uri 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'"
    } else {
        "default-src 'none'; base-uri 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline' 'self' file:"
    };
    writeln!(
        writer,
        r#"{MARKER}
<html lang="zh-CN"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<meta http-equiv="Content-Security-Policy" content="{csp}">
<title>{title_html}</title><style>{}</style></head><body>
{}"#,
        include_str!("style.css"),
        include_str!("index.html")
    )?;

    struct ChannelTask {
        index: usize,
        id: String,
        wav: PathBuf,
        lufs: Option<f64>,
        peak: f64,
        peak_dbfs: f64,
        rms: f64,
        corr: Option<f64>,
        sub_mono_safe: bool,
        peak_sec: f64,
        include_audio: bool,
    }
    let mut tasks = vec![ChannelTask {
        index: 0,
        id: "master".to_string(),
        wav: opts.output_dir.join("mix.wav"),
        lufs: report.mix.lufs_i,
        peak: report.mix.true_peak_dbtp,
        peak_dbfs: report.mix.peak_dbfs,
        rms: report.mix.rms_dbfs,
        corr: report.mix.correlation,
        sub_mono_safe: report.mix.sub_mono_safe,
        peak_sec: report.mix.peak_location.seconds,
        include_audio: true,
    }];
    for (dir, reports) in [("tracks", &report.tracks), ("buses", &report.buses)] {
        for (id, a) in reports {
            if !cfg.only.is_empty() && !cfg.only.contains(id) {
                continue;
            }
            tasks.push(ChannelTask {
                index: tasks.len(),
                id: id.clone(),
                wav: opts.output_dir.join(dir).join(format!("{id}.wav")),
                lufs: a.lufs_i,
                peak: a.true_peak_dbtp,
                peak_dbfs: a.peak_dbfs,
                rms: a.rms_dbfs,
                corr: a.correlation,
                sub_mono_safe: a.sub_mono_safe,
                peak_sec: a.peak_location.seconds,
                include_audio: !cfg.mix_only,
            });
        }
    }

    struct EncodedChannel {
        index: usize,
        id: String,
        wave: Vec<u8>,
        wave_peak: f64,
        lufs: Option<f64>,
        peak: f64,
        peak_dbfs: f64,
        rms: f64,
        corr: Option<f64>,
        sub_mono_safe: bool,
        peak_sec: f64,
        trim: f64,
        flac: Option<Vec<u8>>,
        offset_sec: f64,
        active_sec: f64,
    }
    let sample_rate = ir.sample_rate;
    let encoded: Vec<EncodedChannel> = tasks
        .into_par_iter()
        .map(|t| -> Result<EncodedChannel> {
            let buf = stemdesk_dsp::io::read_audio(&t.wav, sample_rate)?;
            let trim = if t.id == "master" {
                0.0
            } else {
                -(t.peak + 0.1).max(0.0)
            };
            let (wave, wave_peak) = peaks(&buf);
            let mut flac_bytes = None;
            let mut offset_sec = 0.0;
            let mut active_sec = 0.0;
            if t.include_audio {
                let (start_frame, end_frame) = if t.id == "master" {
                    (0, buf.len())
                } else {
                    active_bounds(&buf)
                };
                if end_frame > start_frame {
                    offset_sec = start_frame as f64 / sample_rate as f64;
                    active_sec = (end_frame - start_frame) as f64 / sample_rate as f64;
                    let flac = encode_slice(&buf, start_frame, end_frame, db_to_amp(trim))
                        .with_context(|| format!("Encoding {}", t.id))?;
                    flac_bytes = Some(flac.as_slice().to_vec());
                }
            }
            Ok(EncodedChannel {
                index: t.index,
                id: t.id,
                wave,
                wave_peak,
                lufs: t.lufs,
                peak: t.peak,
                peak_dbfs: t.peak_dbfs,
                rms: t.rms,
                corr: t.corr,
                sub_mono_safe: t.sub_mono_safe,
                peak_sec: t.peak_sec,
                trim,
                flac: flac_bytes,
                offset_sec,
                active_sec,
            })
        })
        .collect::<Result<Vec<_>>>()?;

    let mut channels = serde_json::Map::new();
    let mut audio_bytes_total: u64 = 0;
    let mut audio_files_written: usize = 0;

    for ch in encoded {
        let mut meta = serde_json::Map::new();
        meta.insert("index".into(), json!(ch.index));
        meta.insert("wave".into(), json!(STANDARD.encode(&ch.wave)));
        meta.insert("wavePeak".into(), json!(ch.wave_peak));
        meta.insert("lufs".into(), json!(ch.lufs));
        meta.insert("peak".into(), json!(ch.peak));
        meta.insert("peakDbfs".into(), json!(ch.peak_dbfs));
        meta.insert("rms".into(), json!(ch.rms));
        meta.insert("corr".into(), json!(ch.corr));
        meta.insert("subMonoSafe".into(), json!(ch.sub_mono_safe));
        meta.insert("peakSec".into(), json!(ch.peak_sec));
        meta.insert("trim".into(), json!(ch.trim));

        if let Some(ref flac_slice) = ch.flac {
            if let Some(ref staged) = staged_audio_dir {
                let rel = format!("audio/{}.js", ch.index);
                let file_path = staged.path().join(format!("{}.js", ch.index));
                let mut af = BufWriter::new(File::create(&file_path)?);
                write!(af, r#"window.__sdAudio({},"audio/flac",""#, ch.index)?;
                {
                    let mut b64 = EncoderWriter::new(&mut af, &STANDARD);
                    b64.write_all(flac_slice)?;
                    b64.finish()?;
                }
                writeln!(af, r#"");"#)?;
                af.flush()?;
                drop(af);
                audio_bytes_total += file_path.metadata()?.len();
                meta.insert("src".into(), json!(rel));
            } else {
                write!(
                    writer,
                    r#"<script type="audio/flac" id="audio-{}">"#,
                    ch.index
                )?;
                {
                    let mut b64 = EncoderWriter::new(&mut writer, &STANDARD);
                    b64.write_all(flac_slice)?;
                    b64.finish()?;
                }
                writeln!(writer, "</script>")?;
            }
            audio_files_written += 1;
            meta.insert("playable".into(), json!(true));
            if ch.offset_sec > 0.0 {
                meta.insert("offset".into(), json!(ch.offset_sec));
            }
            meta.insert("activeDuration".into(), json!(ch.active_sec));
        } else {
            meta.insert("playable".into(), json!(false));
        }
        channels.insert(ch.id, Value::Object(meta));
    }
    for id in &cfg.only {
        ensure!(channels.contains_key(id), "No audio rendered for {id}");
    }

    let fx_tel: serde_json::Map<String, Value> = report
        .fx_telemetry
        .iter()
        .filter(|(id, _)| {
            cfg.only.is_empty() || id.as_str() == "master" || cfg.only.iter().any(|s| s == *id)
        })
        .map(|(k, v)| (k.clone(), json!(v)))
        .collect();
    let per_bar: Vec<Value> = report
        .mix
        .per_bar
        .iter()
        .map(|b| {
            json!({
                "bar": b.bar,
                "lufs": b.lufs,
                "rms": b.rms_dbfs,
                "peak": b.peak_dbfs,
                "tp": b.true_peak_dbtp,
                "corr": b.correlation,
            })
        })
        .collect();
    let telemetry = json!({
        "peakLocation": report.mix.peak_location,
        "perBar": per_bar,
        "subMonoSafe": report.mix.sub_mono_safe,
        "correlation": report.mix.correlation,
        "lra": report.mix.lra_lu,
        "crest": report.mix.crest_db,
        "plr": report.mix.plr_db,
        "pdc": {
            "samples": report.pdc.total_samples,
            "ms": report.pdc.total_ms,
            "nodes": report.pdc.node_latencies,
        },
        "fx": fx_tel,
        "warnings": report.warnings,
    });

    let mut data = json!({
        "title": title,
        "duration": report.mix.frames as f64 / ir.sample_rate as f64,
        "bars": ir.total_bars,
        "sampleRate": ir.sample_rate,
        "tempo": ir.tempo_map,
        "order": order,
        "sections": ir.sections,
        "tracks": ir.tracks,
        "buses": ir.buses,
        "master": ir.master,
        "macros": ir.macros,
        "audio": channels,
        "telemetry": telemetry,
    });
    if !cfg.only.is_empty() {
        for group in ["tracks", "buses"] {
            data[group]
                .as_object_mut()
                .unwrap()
                .retain(|id, _| cfg.only.contains(id));
        }
        data["order"]
            .as_array_mut()
            .unwrap()
            .retain(|id| cfg.only.iter().any(|s| id == s));
    }
    strip_paths(&mut data);
    // JSON is in an HTML raw text element. A project string must never close it.
    let payload = serde_json::to_string(&data)?.replace('<', r"\u003c");
    writeln!(
        writer,
        r#"<script type="application/json" id="data">{payload}</script>"#
    )?;
    writeln!(
        writer,
        "<script>\n{}\n{}\n{}\n{}\n</script></body></html>",
        include_str!("core.js"),
        include_str!("canvas.js"),
        include_str!("inspector.js"),
        include_str!("app.js")
    )?;
    writer.flush()?;
    drop(writer);

    let html_bytes = html.as_file().metadata()?.len();
    if let (Some(adir), Some(staged)) = (audio_dir, staged_audio_dir) {
        let staged_path = staged.keep();
        let backup_path = adir.with_file_name(format!(".audio-backup-{}", std::process::id()));
        if backup_path.exists() {
            let _ = fs::remove_dir_all(&backup_path);
        }
        let had_old = adir.exists();
        if had_old {
            fs::rename(&adir, &backup_path)?;
        }
        if let Err(err) = fs::rename(&staged_path, &adir) {
            let _ = fs::remove_dir_all(&staged_path);
            if had_old {
                let _ = fs::rename(&backup_path, &adir);
            }
            return Err(err.into());
        }
        let persist_res = if replace_html {
            html.persist(&target_html).map(|_| ())
        } else {
            html.persist_noclobber(&target_html).map(|_| ())
        };
        if let Err(err) = persist_res {
            let _ = fs::remove_dir_all(&adir);
            if had_old {
                let _ = fs::rename(&backup_path, &adir);
            }
            return Err(err.into());
        }
        if had_old {
            let _ = fs::remove_dir_all(&backup_path);
        }
    } else if replace_html {
        html.persist(&target_html)?;
    } else {
        html.persist_noclobber(&target_html)?;
    }
    let total_bytes = html_bytes + audio_bytes_total;

    let mut out_json = json!({
        "path": target_html,
        "mode": if single_file { "single_file" } else { "bundle" },
        "bytes": total_bytes,
        "html_bytes": html_bytes,
        "audio_bytes": audio_bytes_total,
        "audio_channels": audio_files_written,
        "tracks": data["tracks"].as_object().unwrap().len(),
        "buses": data["buses"].as_object().unwrap().len(),
        "seconds": report.mix.seconds,
        "warnings": report.warnings,
    });
    if let Some(dir) = bundle_dir {
        out_json["bundle_dir"] = json!(dir);
    }
    Ok(out_json)
}

fn escape_html(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

// The compiler resolves assets to absolute paths. Display only the file names.
fn strip_paths(value: &mut Value) {
    match value {
        Value::Object(map) => {
            for (key, v) in map {
                if matches!(
                    key.as_str(),
                    "file" | "path" | "plugin" | "plugin_path" | "ir_file"
                ) && let Value::String(s) = v
                {
                    *s = s.rsplit(['/', '\\']).next().unwrap_or_default().to_owned();
                } else {
                    strip_paths(v);
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(strip_paths),
        _ => {}
    }
}

fn peaks(buf: &StereoBuffer) -> (Vec<u8>, f64) {
    if buf.is_empty() {
        return (Vec::new(), 0.0);
    }
    let bins = buf.len().min(PEAK_BINS);
    let mut p = vec![0.0_f64; bins];
    for (i, (l, r)) in buf.left.iter().zip(&buf.right).enumerate() {
        let b = i * bins / buf.len();
        p[b] = p[b].max(l.abs()).max(r.abs());
    }
    let raw_max = p.iter().copied().fold(0.0_f64, f64::max);
    let max = raw_max.max(1e-9);
    let encoded = p
        .into_iter()
        .map(|x| (255.0 * (x / max).powf(0.72)).round() as u8)
        .collect();
    (encoded, raw_max)
}

fn active_bounds(buf: &StereoBuffer) -> (usize, usize) {
    let n = buf.len();
    if n == 0 {
        return (0, 0);
    }
    let first = (0..n)
        .find(|&i| buf.left[i].abs() > SILENCE_THRESHOLD || buf.right[i].abs() > SILENCE_THRESHOLD);
    let Some(first) = first else {
        return (0, 0);
    };
    let last = (first..n)
        .rev()
        .find(|&i| buf.left[i].abs() > SILENCE_THRESHOLD || buf.right[i].abs() > SILENCE_THRESHOLD)
        .unwrap_or(first);
    let pad_pre = (buf.sample_rate as usize / 60).min(first);
    let pad_post = buf.sample_rate as usize / 20;
    let start = first.saturating_sub(pad_pre);
    let end = (last + 1 + pad_post).min(n);
    (start, end)
}

fn is_mono_slice(buf: &StereoBuffer, start: usize, end: usize) -> bool {
    buf.left[start..end]
        .iter()
        .zip(&buf.right[start..end])
        .all(|(&l, &r)| (l - r).abs() <= 1e-6)
}

fn encode_slice(buf: &StereoBuffer, start: usize, end: usize, gain: f64) -> Result<ByteSink> {
    let mut config = Encoder::default();
    // LPC gives much smaller FLAC payloads on trimmed active regions while remaining fast in release builds.
    config.subframe_coding.use_lpc = true;
    let config = config.into_verified().map_err(|(_, err)| err)?;

    let mono = is_mono_slice(buf, start, end);
    let channels = if mono { 1 } else { 2 };
    let pcm: Vec<i32> = if mono {
        buf.left[start..end]
            .iter()
            .map(|&l| (l * gain * 32768.0).round().clamp(-32768.0, 32767.0) as i32)
            .collect()
    } else {
        buf.left[start..end]
            .iter()
            .zip(&buf.right[start..end])
            .flat_map(|(&l, &r)| [l, r])
            .map(|x| (x * gain * 32768.0).round().clamp(-32768.0, 32767.0) as i32)
            .collect()
    };

    let source = MemSource::from_samples(&pcm, channels, 16, buf.sample_rate as usize);
    drop(pcm);
    let mut stream = flacenc::encode_with_fixed_block_size(&config, source, config.block_size)
        .map_err(|e| anyhow::anyhow!(e.to_string()))?;
    // Fixed-block FLAC excludes the shorter final frame from the STREAMINFO
    // minimum. Otherwise strict decoders interpret the stream as variable-block.
    stream
        .stream_info_mut()
        .set_block_sizes(config.block_size, config.block_size)?;
    let mut sink = ByteSink::new();
    stream.write(&mut sink)?;
    Ok(sink)
}
