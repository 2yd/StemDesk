//! Standalone viewer: render once with the normal engine, then package one
//! channel at a time. No runtime server, browser automation or external codec.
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
use serde::Deserialize;
use serde_json::value::RawValue;
use serde_json::{Value, json};
use stemdesk_engine::{compile_and_validate, render_project};
use stemdesk_schema::{AudioAnalysis, RenderOptions, StereoBuffer, db_to_amp};
use tempfile::NamedTempFile;

const MARKER: &str = "<!doctype html><!-- StemDesk view -->";

// Canonical maps are sorted by ID. Retain the author's lane order within
// each output group without changing serialization for the rest of the CLI.
#[derive(Deserialize)]
struct Layout<'a> {
    #[serde(borrow)]
    tracks: std::collections::BTreeMap<String, &'a RawValue>,
}

pub fn export(
    file: PathBuf,
    out: Option<PathBuf>,
    no_cache: bool,
    cache_mib: Option<u64>,
    clap_paths: Vec<PathBuf>,
    only: Vec<String>,
) -> Result<Value> {
    let target = out.unwrap_or_else(|| file.with_extension("html"));
    ensure!(
        target
            .extension()
            .is_some_and(|s| s.eq_ignore_ascii_case("html")),
        "View output must end in .html"
    );
    let path = fs::canonicalize(&file)?;
    let replace = target.try_exists()?;
    if replace {
        let mut header = [0; MARKER.len()];
        ensure!(
            target.is_file()
                && !target.is_symlink()
                && fs::canonicalize(&target)? != path
                && File::open(&target)?.read_exact(&mut header).is_ok()
                && header == MARKER.as_bytes(),
            "Refusing to overwrite {}. Choose another HTML path with -o",
            target.display()
        );
    }
    let (doc, ir) = compile_and_validate(&path)?;
    for id in &only {
        ensure!(
            id == "master" || ir.tracks.contains_key(id) || ir.buses.contains_key(id),
            "Unknown audition channel {id}"
        );
    }
    let raw = fs::read_to_string(&path)?;
    let layout: Layout = serde_json::from_str(&raw)?;
    let mut order: Vec<_> = ir.tracks.keys().collect();
    order.sort_by_key(|&id| layout.tracks.get(id).map(|v| v.get().as_ptr()));
    let temp = tempfile::tempdir()?;
    let mut opts = RenderOptions::new(temp.path().join("render"));
    opts.use_cache = !no_cache;
    opts.cache_mib = cache_mib;
    opts.extra_clap_paths = clap_paths;
    let report = render_project(&path, &doc, &ir, &opts)?;
    let parent = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;
    let mut html = NamedTempFile::new_in(parent)?;
    let mut writer = BufWriter::new(html.as_file_mut());
    writeln!(
        writer,
        r#"{MARKER}
<html lang="zh-CN"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'">
<title>StemDesk</title><style>{}</style></head><body>
{}"#,
        include_str!("style.css"),
        include_str!("index.html")
    )?;

    let mut channels = serde_json::Map::new();
    let mut add = |id: &str, wav: PathBuf, analysis: &AudioAnalysis| -> Result<()> {
        let buf = stemdesk_dsp::io::read_audio(&wav, ir.sample_rate)?;
        let trim = -(analysis.true_peak_dbtp + 0.1).max(0.0);
        let trim = if id == "master" { 0.0 } else { trim };
        let peaks = peaks(&buf);
        // Keep large payloads out of JSON.parse. Only decode the auditioned stem.
        let index = channels.len();
        let format = if id == "master" { "wav" } else { "flac" };
        write!(
            writer,
            r#"<script type="audio/{format}" id="audio-{index}">"#
        )?;
        {
            let mut b64 = EncoderWriter::new(&mut writer, &STANDARD);
            if id == "master" {
                std::io::copy(&mut File::open(wav)?, &mut b64)?;
            } else {
                let flac =
                    encode(&buf, db_to_amp(trim)).with_context(|| format!("Encoding {id}"))?;
                b64.write_all(flac.as_slice())?;
            }
            b64.finish()?;
        }
        writeln!(writer, "</script>")?;
        channels.insert(id.to_string(),json!({"index":index,"wave":STANDARD.encode(peaks),
            "lufs":analysis.lufs_i,"peak":analysis.true_peak_dbtp,"rms":analysis.rms_dbfs,"trim":trim}));
        Ok(())
    };
    add("master", opts.output_dir.join("mix.wav"), &report.mix)?;
    for (dir, reports) in [("tracks", &report.tracks), ("buses", &report.buses)] {
        for (id, a) in reports {
            if !only.is_empty() && !only.contains(id) {
                continue;
            }
            add(id, opts.output_dir.join(dir).join(format!("{id}.wav")), a)?;
        }
    }
    for id in &only {
        ensure!(channels.contains_key(id), "No audio rendered for {id}");
    }
    let mut data = json!({
        "title":file.file_stem().unwrap_or_default().to_string_lossy(),
        "duration":report.mix.frames as f64 / ir.sample_rate as f64,
        "bars":ir.total_bars, "sampleRate":ir.sample_rate, "tempo":ir.tempo_map, "order":order,
        "sections":ir.sections,"tracks":ir.tracks,"buses":ir.buses,"master":ir.master,
        "audio":channels,
    });
    if !only.is_empty() {
        for group in ["tracks", "buses"] {
            data[group]
                .as_object_mut()
                .unwrap()
                .retain(|id, _| only.contains(id));
        }
        data["order"]
            .as_array_mut()
            .unwrap()
            .retain(|id| only.iter().any(|s| id == s));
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
        "<script>\n{}\n{}\n</script></body></html>",
        include_str!("viewer.js"),
        include_str!("transport.js")
    )?;
    writer.flush()?;
    drop(writer);
    let bytes = html.as_file().metadata()?.len();
    if replace {
        html.persist(&target)?;
    } else {
        html.persist_noclobber(&target)?;
    }
    Ok(
        json!({"path":target,"bytes":bytes,"tracks":data["tracks"].as_object().unwrap().len(),"buses":data["buses"].as_object().unwrap().len(),
        "seconds":report.mix.seconds,"warnings":report.warnings}),
    )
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

fn peaks(buf: &StereoBuffer) -> Vec<u8> {
    let bins = buf.len().min(8192);
    let mut p = vec![0.0_f64; bins];
    for (i, (l, r)) in buf.left.iter().zip(&buf.right).enumerate() {
        let b = i * bins / buf.len();
        p[b] = p[b].max(l.abs()).max(r.abs());
    }
    let max = p.iter().copied().fold(1e-9, f64::max);
    p.into_iter()
        .map(|x| (255.0 * (x / max).powf(0.72)).round() as u8)
        .collect()
}

fn encode(buf: &StereoBuffer, gain: f64) -> Result<ByteSink> {
    let mut config = Encoder::default();
    // Fixed prediction is fast and handles long silent regions efficiently.
    config.subframe_coding.use_lpc = false;
    let config = config.into_verified().map_err(|(_, err)| err)?;
    let pcm: Vec<_> = buf
        .left
        .iter()
        .zip(&buf.right)
        .flat_map(|(&l, &r)| [l, r])
        .map(|x| (x * gain * 32768.0).round().clamp(-32768., 32767.) as i32)
        .collect();
    let source = MemSource::from_samples(&pcm, 2, 16, buf.sample_rate as usize);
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
