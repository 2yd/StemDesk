use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use serde::Serialize;
use serde_json::{Value, json};
use stemdesk_analyze::{analyze_audio, compare_reference, loudness_integrated, true_peak_linear};
use stemdesk_clap::inspect::inspect_plugin;
use stemdesk_clap::preset::PresetSource;
use stemdesk_clap::scanner::scan_plugins;
use stemdesk_dsp::io::{probe_audio, read_audio, write_wav_pcm24};
use stemdesk_schema::{
    ALLOWED_SAMPLE_RATES, BarRange, DEFAULT_SAMPLE_RATE, DitherMode, MasterSpec, MasterV1, Param,
    ProjectDocument, ProjectV1, ProjectV2, StereoBuffer, TempoMap, TimeSig, TrackSpec, TrackV1,
    db_to_amp, parse_bar_range, posix_relative_path,
};

use crate::history::commit_project;

#[derive(Debug, Serialize)]
pub struct InitResult {
    pub project: String,
    pub format: u8,
    pub tracks: Vec<String>,
    pub bars: u32,
}

#[derive(Debug, Serialize)]
pub struct AbResult {
    pub path: String,
    pub a_lufs: Option<f64>,
    pub b_lufs: Option<f64>,
    pub b_start: f64,
}

fn sanitize_track_name(stem: &str, existing_count: usize) -> String {
    let mut out = String::new();
    let mut prev_us = false;
    for ch in stem.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            out.push(ch);
            prev_us = false;
        } else if !prev_us {
            out.push('_');
            prev_us = true;
        }
    }
    let trimmed = out.trim_matches(|c| c == '_' || c == '-');
    let mut base: String = trimmed.chars().take(46).collect();
    if base.is_empty() || !base.as_bytes()[0].is_ascii_alphanumeric() {
        base = format!("track_{existing_count}");
    }
    base
}

pub fn run_init(
    project_path: &Path,
    audio_files: &[PathBuf],
    bpm: f64,
    bars_opt: Option<u32>,
    format: u8,
) -> Result<InitResult> {
    if project_path.exists() {
        bail!("Project already exists: {}", project_path.display());
    }
    if !bpm.is_finite() || !(20.0..=400.0).contains(&bpm) {
        bail!("bpm must be in 20..=400, got {bpm}");
    }
    if format != 1 && format != 2 {
        bail!("format must be 1 or 2, got {format}");
    }
    if audio_files.is_empty() {
        bail!("Provide at least one audio file");
    }

    // A bare filename has an empty parent, which cannot be canonicalized.
    let parent = project_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let parent_abs = fs::canonicalize(parent)?;

    let mut longest_secs = 0.0_f64;
    let mut entries: Vec<(String, String)> = Vec::with_capacity(audio_files.len());
    let mut used_lower = std::collections::BTreeSet::new();
    used_lower.insert("master".to_string());

    for f in audio_files {
        let meta = probe_audio(f)?;
        longest_secs = longest_secs.max(meta.duration_secs);
        let stem = f.file_stem().and_then(|s| s.to_str()).unwrap_or("track");
        let mut name = sanitize_track_name(stem, entries.len());
        if !used_lower.insert(name.to_ascii_lowercase()) {
            name = format!("{name}_{}", entries.len());
            if !used_lower.insert(name.to_ascii_lowercase()) {
                bail!("Duplicate source track name: {name}");
            }
        }
        let f_abs = fs::canonicalize(f).unwrap_or_else(|_| f.to_path_buf());
        let rel = posix_relative_path(&f_abs, &parent_abs);
        entries.push((name, rel));
    }

    let bars = match bars_opt {
        Some(b) if (1..=4096).contains(&b) => b,
        Some(b) => bail!("bars must be 1..=4096, got {b}"),
        None => ((longest_secs * bpm / 240.0 - 1e-5).ceil() as i64).max(1) as u32,
    };
    let raw_tail = (longest_secs - (bars as f64) * 240.0 / bpm).max(0.0);
    let tail = (raw_tail * 1e7).round() / 1e7;

    let track_names: Vec<String> = entries.iter().map(|(n, _)| n.clone()).collect();
    let doc = if format == 1 {
        let mut tracks = BTreeMap::new();
        for (name, rel) in entries {
            tracks.insert(
                name,
                TrackV1 {
                    gain: Param::Scalar(0.0),
                    pan: Param::Scalar(0.0),
                    fx: Vec::new(),
                    mute: false,
                    file: Some(rel),
                    stack: None,
                    patch: None,
                    midi: None,
                    midi_track: None,
                    notes: None,
                    start: 0.0,
                    macros: BTreeMap::new(),
                    output: "master".to_string(),
                    sends: BTreeMap::new(),
                },
            );
        }
        ProjectDocument::V1(ProjectV1 {
            format: 1,
            bpm,
            bars,
            tail,
            tracks,
            buses: BTreeMap::new(),
            master: MasterV1::default(),
        })
    } else {
        let mut tracks = BTreeMap::new();
        for (name, rel) in entries {
            tracks.insert(
                name,
                TrackSpec {
                    gain: Param::Scalar(0.0),
                    pan: Param::Scalar(0.0),
                    fx: Vec::new(),
                    mute: false,
                    output: "master".to_string(),
                    sends: BTreeMap::new(),
                    file: Some(rel),
                    start: 0.0,
                    clips: None,
                    stack: None,
                    sampler: None,
                    modular: None,
                    drum_rack: None,
                    clap: None,
                    patch: None,
                    macros: BTreeMap::new(),
                    midi: None,
                    midi_track: None,
                    notes: None,
                },
            );
        }
        ProjectDocument::V2(ProjectV2 {
            format: 2,
            sample_rate: DEFAULT_SAMPLE_RATE,
            bpm,
            time_sig: [4, 4],
            tempo_map: Vec::new(),
            bars: Some(bars),
            tail,
            max_duration_secs: 600.0,
            sections: None,
            patterns: BTreeMap::new(),
            subgraphs: BTreeMap::new(),
            tracks,
            buses: BTreeMap::new(),
            master: MasterSpec::default(),
        })
    };

    commit_project(project_path, &doc)?;
    Ok(InitResult {
        project: project_path.display().to_string(),
        format,
        tracks: track_names,
        bars,
    })
}

pub fn run_analyze(
    audio_path: &Path,
    bpm: Option<f64>,
    bars_spec: Option<&str>,
    detailed_bars: bool,
) -> Result<Value> {
    let buf = read_audio(audio_path, DEFAULT_SAMPLE_RATE)?;
    let tempo = match bpm {
        Some(b) => Some(TempoMap::constant(b, TimeSig::default())?),
        None => None,
    };
    let bar_range = match (&tempo, bars_spec) {
        (Some(_), Some(spec)) => Some(parse_bar_range(spec, 4096)?),
        (Some(tm), None) => {
            let secs = (buf.len() as f64) / (buf.sample_rate as f64);
            let beats = tm.seconds_to_beat(secs);
            let n_bars = (beats / tm.beats_per_bar()).ceil().max(1.0) as u32;
            Some(BarRange::full(n_bars))
        }
        (None, Some(_)) => bail!("--bars requires --bpm when analyzing a standalone audio file"),
        (None, None) => None,
    };
    let analysis = analyze_audio(&buf, tempo.as_ref(), bar_range, None, detailed_bars)?;
    Ok(serde_json::to_value(analysis)?)
}

pub fn run_ref_diff(mix_path: &Path, ref_path: &Path) -> Result<Value> {
    let mix_buf = read_audio(mix_path, DEFAULT_SAMPLE_RATE)?;
    let ref_buf = read_audio(ref_path, DEFAULT_SAMPLE_RATE)?;
    let mix_a = analyze_audio(&mix_buf, None, None, None, false)?;
    let ref_a = analyze_audio(&ref_buf, None, None, None, false)?;
    let diff = compare_reference(&mix_a, &ref_a);
    Ok(serde_json::to_value(diff)?)
}

pub fn run_ab(a_path: &Path, b_path: &Path, dest: &Path) -> Result<AbResult> {
    AbReference::load(a_path)?.write_pair(b_path, dest)
}

pub struct AbReference {
    audio: StereoBuffer,
    loudness: f64,
}

impl AbReference {
    pub fn load(a_path: &Path) -> Result<Self> {
        let audio = read_audio(a_path, DEFAULT_SAMPLE_RATE)?;
        let loudness = loudness_integrated(&audio)
            .ok_or_else(|| anyhow::anyhow!("Cannot match silence (input A)"))?;
        Ok(Self { audio, loudness })
    }

    pub fn write_pair(&self, b_path: &Path, dest: &Path) -> Result<AbResult> {
        if dest.exists() {
            bail!("A/B output exists: {}", dest.display());
        }
        let mut a = self.audio.clone();
        let mut b = read_audio(b_path, DEFAULT_SAMPLE_RATE)?;
        if a.len() != b.len() {
            bail!(
                "A/B requires equal lengths ({} vs {} frames)",
                a.len(),
                b.len()
            );
        }
        let la = self.loudness;
        let lb = loudness_integrated(&b)
            .ok_or_else(|| anyhow::anyhow!("Cannot match silence (input B)"))?;
        let target = la.min(lb);
        let ga = db_to_amp(target - la);
        let gb = db_to_amp(target - lb);
        for s in a.left.iter_mut().chain(a.right.iter_mut()) {
            *s *= ga;
        }
        for s in b.left.iter_mut().chain(b.right.iter_mut()) {
            *s *= gb;
        }

        let pause = (DEFAULT_SAMPLE_RATE / 2) as usize;
        let total = a.len() + pause + b.len();
        let mut left = Vec::with_capacity(total);
        let mut right = Vec::with_capacity(total);
        left.extend_from_slice(&a.left);
        left.resize(a.len() + pause, 0.0);
        left.extend_from_slice(&b.left);
        right.extend_from_slice(&a.right);
        right.resize(a.len() + pause, 0.0);
        right.extend_from_slice(&b.right);

        let mut both = StereoBuffer::from_vecs(left, right, DEFAULT_SAMPLE_RATE);
        let (tp, _) = true_peak_linear(&both);
        let guard = if tp > 0.0 {
            (db_to_amp(-1.0) / tp).min(1.0)
        } else {
            1.0
        };
        if guard < 1.0 {
            for s in both.left.iter_mut().chain(both.right.iter_mut()) {
                *s *= guard;
            }
            for s in a.left.iter_mut().chain(a.right.iter_mut()) {
                *s *= guard;
            }
            for s in b.left.iter_mut().chain(b.right.iter_mut()) {
                *s *= guard;
            }
        }

        if let Some(parent) = dest.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        write_wav_pcm24(dest, &both, DitherMode::Tpdf)?;

        Ok(AbResult {
            path: dest.display().to_string(),
            a_lufs: loudness_integrated(&a),
            b_lufs: loudness_integrated(&b),
            b_start: (a.len() as f64) / (DEFAULT_SAMPLE_RATE as f64) + 0.5,
        })
    }
}

pub fn run_plugin_list(extra_paths: &[PathBuf]) -> Result<Value> {
    let scan = scan_plugins(extra_paths);
    Ok(serde_json::to_value(scan)?)
}

pub fn run_plugin_inspect(
    id_or_path: &str,
    preset_path: Option<&Path>,
    probe_latency: bool,
    filter: Option<&str>,
    extra_paths: &[PathBuf],
) -> Result<Value> {
    let preset = match preset_path {
        None => None,
        Some(p) => {
            let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("");
            if ext.eq_ignore_ascii_case("fxp") {
                Some(PresetSource::SurgeFxp {
                    path: p.to_path_buf(),
                    macros: BTreeMap::new(),
                })
            } else {
                Some(PresetSource::ClapStateFile(p.to_path_buf()))
            }
        }
    };
    let mut info = inspect_plugin(id_or_path, preset.as_ref(), probe_latency, extra_paths)?;
    let total_params = info.params.len();
    if let Some(needle) = filter {
        let lower = needle.to_ascii_lowercase();
        info.params.retain(|p| {
            p.name.to_ascii_lowercase().contains(&lower)
                || p.module.to_ascii_lowercase().contains(&lower)
                || p.id.to_string().contains(&lower)
        });
    }
    let matched_params = info.params.len();
    let mut val = serde_json::to_value(info)?;
    if let Some(obj) = val.as_object_mut() {
        obj.insert("total_params".to_string(), json!(total_params));
        obj.insert("matched_params".to_string(), json!(matched_params));
    }
    Ok(val)
}

pub fn run_doctor(extra_paths: &[PathBuf]) -> Result<Value> {
    let scan = scan_plugins(extra_paths);
    let cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);
    let surge_xt = scan
        .plugins
        .iter()
        .any(|p| p.id == "org.surge-synth-team.surge-xt");
    let surge_xt_fx = scan
        .plugins
        .iter()
        .any(|p| p.id == "org.surge-synth-team.surge-xt-fx");

    Ok(json!({
        "version": env!("CARGO_PKG_VERSION"),
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "cpu_cores": cores,
        "sample_rate": DEFAULT_SAMPLE_RATE,
        "allowed_sample_rates": ALLOWED_SAMPLE_RATES,
        "clap_search_paths": scan.search_paths,
        "clap_plugin_count": scan.plugins.len(),
        "surge_clap": surge_xt,
        "surge_fx_clap": surge_xt_fx,
        "plugins": scan.plugins,
        "warnings": scan.warnings,
    }))
}
