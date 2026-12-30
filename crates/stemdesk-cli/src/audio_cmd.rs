use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use serde::Serialize;
use serde_json::{Value, json};
use stemdesk_analyze::ref_diff::{WindowRankMetric, compare_reference_by_bar_detailed};
use stemdesk_analyze::{
    analyze_audio, compare_reference, loudness_integrated, slice_buffer, true_peak_linear,
};
use stemdesk_clap::inspect::inspect_plugin;
use stemdesk_clap::preset::PresetSource;
use stemdesk_clap::scanner::scan_plugins;
use stemdesk_dsp::io::{probe_audio, read_audio, write_wav_pcm24};
use stemdesk_schema::{
    ALLOWED_SAMPLE_RATES, BarRange, DEFAULT_SAMPLE_RATE, DitherMode, MasterSpec, MasterV1, Param,
    ProjectDocument, ProjectV1, ProjectV2, StereoBuffer, TempoMap, TimeSig, TrackSpec, TrackV1,
    db_to_amp, parse_bar_range, posix_relative_path,
};

use crate::diagnostic::failure;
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
            fx_chains: BTreeMap::new(),
            macros: BTreeMap::new(),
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

fn read_audio_native(path: &Path) -> Result<StereoBuffer> {
    let meta = probe_audio(path)?;
    Ok(read_audio(path, meta.sample_rate)?)
}

fn validate_nonneg_sec(val: f64, flag: &str) -> Result<f64> {
    if !val.is_finite() || val < 0.0 {
        bail!("{flag} must be a finite non-negative number of seconds, got {val}");
    }
    Ok(val)
}

fn validate_pos_sec(val: f64, flag: &str) -> Result<f64> {
    if !val.is_finite() || val <= 0.0 {
        bail!("{flag} must be a finite positive number of seconds, got {val}");
    }
    Ok(val)
}

fn slice_sec_window(
    buf: &StereoBuffer,
    start_sec: f64,
    duration_sec: Option<f64>,
    require_full_duration: bool,
    label: &str,
) -> Result<StereoBuffer> {
    let sr = buf.sample_rate as f64;
    let start_frame = (start_sec * sr).round() as usize;
    if start_frame >= buf.len() {
        bail!(
            "{label}: start offset {start_sec:.3}s (frame {start_frame}) exceeds audio length ({:.3}s, {} frames)",
            (buf.len() as f64) / sr,
            buf.len()
        );
    }
    let end_frame = match duration_sec {
        Some(dur) => {
            let want_frames = (dur * sr).round() as usize;
            if want_frames == 0 {
                bail!("{label}: duration {dur}s is too short (< 1 frame)");
            }
            let target_end = start_frame.saturating_add(want_frames);
            if require_full_duration && target_end > buf.len() {
                bail!(
                    "{label}: requested {dur:.3}s from {start_sec:.3}s exceeds audio length ({:.3}s)",
                    (buf.len() as f64) / sr
                );
            }
            target_end.min(buf.len())
        }
        None => buf.len(),
    };
    Ok(slice_buffer(buf, start_frame, end_frame)?)
}

pub fn run_analyze(
    audio_path: &Path,
    bpm: Option<f64>,
    bars_spec: Option<&str>,
    start_sec: Option<f64>,
    duration_sec: Option<f64>,
    detailed_bars: bool,
) -> Result<Value> {
    if bars_spec.is_some() && (start_sec.is_some() || duration_sec.is_some()) {
        bail!("Specify either --bars or --start-sec/--duration-sec, not both");
    }
    if let Some(s) = start_sec {
        validate_nonneg_sec(s, "--start-sec")?;
    }
    if let Some(d) = duration_sec {
        validate_pos_sec(d, "--duration-sec")?;
    }

    let full_buf = read_audio_native(audio_path)?;
    let sr = full_buf.sample_rate;
    let tempo = match bpm {
        Some(b) => Some(TempoMap::constant(b, TimeSig::default())?),
        None => None,
    };

    let (buf, bar_range) = match (&tempo, bars_spec) {
        (Some(tm), Some(spec)) => {
            let br = parse_bar_range(spec, 4096)?;
            let start_frame = tm.bar_to_frame(br.start_bar, sr) as usize;
            let raw_end = tm.bar_to_frame(br.end_bar, sr) as usize;
            if start_frame >= full_buf.len() {
                bail!(
                    "--bars {spec} starts at frame {start_frame} ({:.3}s), past end of audio ({} frames / {:.3}s)",
                    (start_frame as f64) / (sr as f64),
                    full_buf.len(),
                    (full_buf.len() as f64) / (sr as f64)
                );
            }
            let end_frame = raw_end.min(full_buf.len());
            if end_frame <= start_frame {
                bail!("--bars {spec} produced an empty audio window");
            }
            (slice_buffer(&full_buf, start_frame, end_frame)?, Some(br))
        }
        (None, Some(_)) => bail!("--bars requires --bpm when analyzing a standalone audio file"),
        (Some(tm), None) if start_sec.is_none() && duration_sec.is_none() => {
            let secs = (full_buf.len() as f64) / (sr as f64);
            let beats = tm.seconds_to_beat(secs);
            let n_bars = (beats / tm.beats_per_bar()).ceil().max(1.0) as u32;
            (full_buf, Some(BarRange::full(n_bars)))
        }
        (_, None) => {
            let sliced = if start_sec.is_some() || duration_sec.is_some() {
                slice_sec_window(
                    &full_buf,
                    start_sec.unwrap_or(0.0),
                    duration_sec,
                    false,
                    "analyze",
                )?
            } else {
                full_buf
            };
            let br = tempo.as_ref().map(|tm| {
                let secs = (sliced.len() as f64) / (sr as f64);
                let beats = tm.seconds_to_beat(secs);
                let n_bars = (beats / tm.beats_per_bar()).ceil().max(1.0) as u32;
                BarRange::full(n_bars)
            });
            (sliced, br)
        }
    };

    let analysis = analyze_audio(&buf, tempo.as_ref(), bar_range, None, detailed_bars)?;
    Ok(serde_json::to_value(analysis)?)
}

pub struct RefDiffOptions<'a> {
    pub mix_start: Option<f64>,
    pub ref_start: Option<f64>,
    pub seconds: Option<f64>,
    pub bpm: Option<f64>,
    pub bars: Option<&'a str>,
    pub by_bar: bool,
    pub top: Option<usize>,
    pub metric: WindowRankMetric,
    pub out: Option<&'a Path>,
}

struct PairWindow {
    a_start: f64,
    b_start: f64,
    duration: Option<f64>,
    tempo_start: Option<(TempoMap, u32)>,
}

fn resolve_pair_windows(
    a_start: Option<f64>,
    b_start: Option<f64>,
    seconds: Option<f64>,
    bpm: Option<f64>,
    bars: Option<&str>,
    a_flag: &str,
    b_flag: &str,
) -> Result<PairWindow> {
    if bars.is_some() && seconds.is_some() {
        bail!("Specify either --bars or --seconds, not both");
    }
    let a0 = match a_start {
        Some(v) => validate_nonneg_sec(v, a_flag)?,
        None => 0.0,
    };
    let b0 = match b_start {
        Some(v) => validate_nonneg_sec(v, b_flag)?,
        None => 0.0,
    };
    let sec_dur = match seconds {
        Some(v) => Some(validate_pos_sec(v, "--seconds")?),
        None => None,
    };
    let tempo = match bpm {
        Some(b) => Some(TempoMap::constant(b, TimeSig::default())?),
        None => None,
    };

    if let Some(spec) = bars {
        let tm = tempo
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("--bars requires --bpm"))?;
        let br = parse_bar_range(spec, 4096)?;
        let bar_offset_sec = tm.beat_to_seconds((br.start_bar - 1) as f64 * tm.beats_per_bar());
        let bar_dur_sec =
            tm.beat_to_seconds((br.end_bar - 1) as f64 * tm.beats_per_bar()) - bar_offset_sec;
        Ok(PairWindow {
            a_start: a0 + bar_offset_sec,
            b_start: b0 + bar_offset_sec,
            duration: Some(bar_dur_sec),
            tempo_start: Some((tm.clone(), br.start_bar)),
        })
    } else {
        Ok(PairWindow {
            a_start: a0,
            b_start: b0,
            duration: sec_dur,
            tempo_start: tempo.map(|tm| (tm, 1)),
        })
    }
}

fn canonical_or_parent_resolved(path: &Path) -> Option<PathBuf> {
    if let Ok(c) = fs::canonicalize(path) {
        return Some(c);
    }
    let name = path.file_name()?;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::canonicalize(parent).ok().map(|p| p.join(name))
}

#[cfg(unix)]
fn same_inode(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (fs::metadata(a), fs::metadata(b)) {
        (Ok(ma), Ok(mb)) => ma.dev() == mb.dev() && ma.ino() == mb.ino(),
        _ => false,
    }
}

#[cfg(not(unix))]
fn same_inode(_a: &Path, _b: &Path) -> bool {
    false
}

fn path_aliases_file(dest: &Path, input: &Path) -> bool {
    if dest == input || same_inode(dest, input) {
        return true;
    }
    if let (Some(dc), Some(ic)) = (
        canonical_or_parent_resolved(dest),
        canonical_or_parent_resolved(input),
    ) && dc == ic
    {
        return true;
    }
    false
}

fn validate_ref_diff_output(dest: &Path, mix_path: &Path, ref_path: &Path) -> Result<()> {
    if path_aliases_file(dest, mix_path) {
        return Err(failure(
            "OUTPUT_CONFLICTS_WITH_INPUT",
            json!({"out": dest.display().to_string(), "input": "mix"}),
            format!(
                "Refusing to overwrite mix audio input with -o {}",
                dest.display()
            ),
        ));
    }
    if path_aliases_file(dest, ref_path) {
        return Err(failure(
            "OUTPUT_CONFLICTS_WITH_INPUT",
            json!({"out": dest.display().to_string(), "input": "reference"}),
            format!(
                "Refusing to overwrite reference audio input with -o {}",
                dest.display()
            ),
        ));
    }
    if dest.try_exists()? || dest.is_symlink() {
        return Err(failure(
            "OUTPUT_ALREADY_EXISTS",
            json!({"out": dest.display().to_string()}),
            format!(
                "Ref-diff output already exists: {}; choose a fresh path",
                dest.display()
            ),
        ));
    }
    Ok(())
}

pub fn run_ref_diff(mix_path: &Path, ref_path: &Path, opts: RefDiffOptions<'_>) -> Result<Value> {
    if opts.by_bar && opts.bpm.is_none() {
        bail!("--by-bar requires --bpm");
    }
    if opts.top.is_some() && !opts.by_bar {
        bail!("--top requires --by-bar");
    }
    if let Some(0) = opts.top {
        bail!("--top must be >= 1");
    }
    if let Some(dest) = opts.out {
        validate_ref_diff_output(dest, mix_path, ref_path)?;
    }
    let window = resolve_pair_windows(
        opts.mix_start,
        opts.ref_start,
        opts.seconds,
        opts.bpm,
        opts.bars,
        "--mix-start",
        "--ref-start",
    )?;

    let mix_meta = probe_audio(mix_path)?;
    let target_sr = mix_meta.sample_rate;
    let mix_full = read_audio(mix_path, target_sr)?;
    let ref_full = read_audio(ref_path, target_sr)?;

    let need_slice =
        opts.mix_start.is_some() || opts.ref_start.is_some() || window.duration.is_some();
    let mix_buf = if need_slice {
        slice_sec_window(
            &mix_full,
            window.a_start,
            window.duration,
            window.duration.is_some(),
            "mix",
        )?
    } else {
        mix_full
    };
    let ref_buf = if need_slice {
        slice_sec_window(
            &ref_full,
            window.b_start,
            window.duration,
            window.duration.is_some(),
            "reference",
        )?
    } else {
        ref_full
    };

    let (diff, details) = if opts.by_bar {
        let (tm, start_bar) = window.tempo_start.expect("validated --bpm");
        let (rep, det) = compare_reference_by_bar_detailed(&mix_buf, &ref_buf, &tm, start_bar)?;
        (rep, Some(det))
    } else {
        let mix_a = analyze_audio(&mix_buf, None, None, None, false)?;
        let ref_a = analyze_audio(&ref_buf, None, None, None, false)?;
        (compare_reference(&mix_a, &ref_a), None)
    };

    if let Some(dest) = opts.out {
        validate_ref_diff_output(dest, mix_path, ref_path)?;
        if let Some(parent) = dest.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        let mut full_json = serde_json::to_string_pretty(&diff)?;
        full_json.push('\n');
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(dest)
            .map_err(|e| {
                if e.kind() == std::io::ErrorKind::AlreadyExists {
                    if path_aliases_file(dest, mix_path) || path_aliases_file(dest, ref_path) {
                        failure(
                            "OUTPUT_CONFLICTS_WITH_INPUT",
                            json!({"out": dest.display().to_string()}),
                            format!(
                                "Refusing to overwrite audio input with -o {}",
                                dest.display()
                            ),
                        )
                    } else {
                        failure(
                            "OUTPUT_ALREADY_EXISTS",
                            json!({"out": dest.display().to_string()}),
                            format!(
                                "Ref-diff output already exists: {}; choose a fresh path",
                                dest.display()
                            ),
                        )
                    }
                } else {
                    e.into()
                }
            })?;
        file.write_all(full_json.as_bytes())?;
        file.flush()?;
    }

    let mut val = serde_json::to_value(&diff)?;
    if let (Some(k), Some(det), Some(windows)) = (opts.top, details, diff.windows.as_ref()) {
        let total_windows = windows.len();
        let mut ranked: Vec<(usize, f64)> = windows
            .iter()
            .zip(det.iter())
            .enumerate()
            .map(|(i, (w, d))| (i, d.score(w, opts.metric)))
            .collect();
        // Deterministic descending score, then ascending bar/window index tie-breaker.
        ranked.sort_by(|&(ia, sa), &(ib, sb)| {
            sb.total_cmp(&sa)
                .then_with(|| {
                    windows[ia]
                        .bar
                        .unwrap_or(windows[ia].index)
                        .cmp(&windows[ib].bar.unwrap_or(windows[ib].index))
                })
                .then_with(|| windows[ia].index.cmp(&windows[ib].index))
        });
        ranked.truncate(k);

        let top_windows: Vec<Value> = ranked
            .into_iter()
            .map(|(i, score)| {
                let w = &windows[i];
                let d = &det[i];
                let mut entry = serde_json::to_value(w).unwrap();
                if let Some(obj) = entry.as_object_mut() {
                    obj.insert("rms_delta".into(), json!(d.rms_delta));
                    obj.insert("metric".into(), json!(opts.metric.as_str()));
                    obj.insert("score".into(), json!((score * 1000.0).round() / 1000.0));
                    obj.insert("worst_band".into(), json!(d.worst_band));
                    obj.insert("worst_band_delta_db".into(), json!(d.worst_band_delta_db));
                    if opts.metric == WindowRankMetric::Width {
                        obj.insert("worst_width_band".into(), json!(d.worst_width_band));
                        obj.insert("worst_width_delta".into(), json!(d.worst_width_delta));
                    }
                }
                entry
            })
            .collect();

        if let Some(obj) = val.as_object_mut() {
            obj.insert("total_windows".into(), json!(total_windows));
            obj.insert("top_k".into(), json!(k));
            obj.insert("metric".into(), json!(opts.metric.as_str()));
            obj.insert("windows".into(), Value::Array(top_windows));
        }
    }
    if let Some(dest) = opts.out
        && let Some(obj) = val.as_object_mut()
    {
        obj.insert("full_report".into(), json!(dest.display().to_string()));
    }
    Ok(val)
}

pub struct AbOptions<'a> {
    pub a_start: Option<f64>,
    pub b_start: Option<f64>,
    pub seconds: Option<f64>,
    pub bpm: Option<f64>,
    pub bars: Option<&'a str>,
}

pub fn run_ab(a_path: &Path, b_path: &Path, dest: &Path, opts: AbOptions<'_>) -> Result<AbResult> {
    let has_window = opts.a_start.is_some()
        || opts.b_start.is_some()
        || opts.seconds.is_some()
        || opts.bars.is_some();
    if !has_window {
        return AbReference::load(a_path)?.write_pair(b_path, dest);
    }
    let window = resolve_pair_windows(
        opts.a_start,
        opts.b_start,
        opts.seconds,
        opts.bpm,
        opts.bars,
        "--a-start",
        "--b-start",
    )?;
    let a_full = read_audio_native(a_path)?;
    let target_sr = a_full.sample_rate;
    let b_full = read_audio(b_path, target_sr)?;
    let a_buf = slice_sec_window(
        &a_full,
        window.a_start,
        window.duration,
        window.duration.is_some(),
        "input A",
    )?;
    let b_buf = slice_sec_window(
        &b_full,
        window.b_start,
        window.duration,
        window.duration.is_some(),
        "input B",
    )?;
    AbReference::from_buffer(a_buf)?.write_pair_buffer(b_buf, dest)
}

pub struct AbReference {
    audio: StereoBuffer,
    loudness: f64,
}

impl AbReference {
    pub fn load(a_path: &Path) -> Result<Self> {
        let audio = read_audio_native(a_path)?;
        Self::from_buffer(audio)
    }

    pub fn from_buffer(audio: StereoBuffer) -> Result<Self> {
        let loudness = loudness_integrated(&audio)
            .ok_or_else(|| anyhow::anyhow!("Cannot match silence (input A)"))?;
        Ok(Self { audio, loudness })
    }

    pub fn write_pair(&self, b_path: &Path, dest: &Path) -> Result<AbResult> {
        let b = read_audio(b_path, self.audio.sample_rate)?;
        self.write_pair_buffer(b, dest)
    }

    pub fn write_pair_buffer(&self, mut b: StereoBuffer, dest: &Path) -> Result<AbResult> {
        if dest.exists() {
            bail!("A/B output exists: {}", dest.display());
        }
        let sr = self.audio.sample_rate;
        let mut a = self.audio.clone();
        if a.len() != b.len() {
            bail!(
                "A/B requires equal lengths ({} vs {} frames); pass --seconds or --bars to slice aligned excerpts",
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

        let pause = (sr / 2) as usize;
        let total = a.len() + pause + b.len();
        let mut left = Vec::with_capacity(total);
        let mut right = Vec::with_capacity(total);
        left.extend_from_slice(&a.left);
        left.resize(a.len() + pause, 0.0);
        left.extend_from_slice(&b.left);
        right.extend_from_slice(&a.right);
        right.resize(a.len() + pause, 0.0);
        right.extend_from_slice(&b.right);

        let mut both = StereoBuffer::from_vecs(left, right, sr);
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
            b_start: (a.len() as f64) / (sr as f64) + 0.5,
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
