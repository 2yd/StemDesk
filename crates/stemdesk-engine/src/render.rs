//! Atomic staged rendering, PDC trimming, loop wrap, tail fade, safety ceiling,
//! stem diagnostics, masking analysis, and portable `settings.json` generation.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use rayon::prelude::*;
use stemdesk_schema::{
    AudioAnalysis, CanonicalProject, ChannelInventory, MaskingStatus, NodeId, OutputFormat,
    ProjectDocument, RenderCoverage, RenderMode, RenderOptions, RenderReport, StereoBuffer,
    amp_to_db, db_to_amp, rewrite_project_paths,
};

use crate::EngineError;
use crate::cache::CacheStore;
use crate::dag::compile_dag;
use crate::executor::{BatchReuse, execute_with_reuse};

static STAGE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// RAII staging directory guard: creates a hidden sibling temp directory and removes it
/// automatically on drop unless `commit(target)` succeeds.
pub(crate) struct StagingDir {
    path: PathBuf,
    committed: bool,
}

impl StagingDir {
    pub(crate) fn create(target: &Path, prefix: &str) -> Result<Self, EngineError> {
        if target.exists() {
            return Err(EngineError::Message(format!(
                "Choose a new output directory: {}",
                target.display()
            )));
        }
        let parent = target.parent().unwrap_or_else(|| Path::new("."));
        fs::create_dir_all(parent)?;

        let pid = std::process::id();
        for _ in 0..64 {
            let seq = STAGE_COUNTER.fetch_add(1, Ordering::Relaxed);
            let candidate = parent.join(format!(".{prefix}-{pid}-{seq}"));
            match fs::create_dir(&candidate) {
                Ok(()) => {
                    return Ok(Self {
                        path: candidate,
                        committed: false,
                    });
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e.into()),
            }
        }
        Err(EngineError::Message(
            "Failed to create unique staging directory".into(),
        ))
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn commit(mut self, target: &Path) -> Result<(), EngineError> {
        if target.exists() {
            return Err(EngineError::Message(format!(
                "Output directory appeared during operation: {}",
                target.display()
            )));
        }
        fs::rename(&self.path, target)?;
        self.committed = true;
        Ok(())
    }
}

impl Drop for StagingDir {
    fn drop(&mut self) {
        if !self.committed && self.path.exists() {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

/// Trims a node buffer to `[preroll + node_delay .. preroll + node_delay + out_len]`
/// and optionally folds trailing audio onto `0..bar_frames` when `loop_render` is enabled.
fn trim_and_loop(
    raw: &StereoBuffer,
    preroll: usize,
    node_delay: usize,
    out_len: usize,
    loop_render: bool,
    bar_frames: usize,
) -> StereoBuffer {
    let start = (preroll + node_delay).min(raw.len());
    let end = (start + out_len).min(raw.len());
    let mut trimmed = StereoBuffer::zeros(out_len, raw.sample_rate);
    let copy_n = end - start;
    if copy_n > 0 {
        trimmed.left[..copy_n].copy_from_slice(&raw.left[start..end]);
        trimmed.right[..copy_n].copy_from_slice(&raw.right[start..end]);
    }

    if !loop_render || bar_frames == 0 || out_len <= bar_frames {
        return trimmed;
    }

    let mut wrapped = StereoBuffer::zeros(bar_frames, raw.sample_rate);
    wrapped.left.copy_from_slice(&trimmed.left[..bar_frames]);
    wrapped.right.copy_from_slice(&trimmed.right[..bar_frames]);
    let mut offset = bar_frames;
    while offset < out_len {
        let chunk = bar_frames.min(out_len - offset);
        for i in 0..chunk {
            wrapped.left[i] += trimmed.left[offset + i];
            wrapped.right[i] += trimmed.right[offset + i];
        }
        offset += bar_frames;
    }
    wrapped
}

fn trim_and_loop_owned(
    raw: Arc<StereoBuffer>,
    preroll: usize,
    node_delay: usize,
    out_len: usize,
    loop_render: bool,
    bar_frames: usize,
) -> StereoBuffer {
    if preroll == 0
        && node_delay == 0
        && raw.len() == out_len
        && (!loop_render || bar_frames == 0 || out_len <= bar_frames)
    {
        return Arc::try_unwrap(raw).unwrap_or_else(|arc| (*arc).clone());
    }
    trim_and_loop(&raw, preroll, node_delay, out_len, loop_render, bar_frames)
}

/// Renders `ir` into an atomic staged output directory containing `mix.wav`,
/// optional `tracks/*.wav` + `buses/*.wav`, `report.json`, and portable `settings.json`.
pub fn render_project(
    project_path: &Path,
    doc: &ProjectDocument,
    ir: &CanonicalProject,
    opts: &RenderOptions,
) -> Result<RenderReport, EngineError> {
    render_with_reuse(project_path, doc, ir, opts, &mut BatchReuse::default())
}

pub fn render_with_reuse(
    project_path: &Path,
    doc: &ProjectDocument,
    ir: &CanonicalProject,
    opts: &RenderOptions,
    reuse: &mut BatchReuse,
) -> Result<RenderReport, EngineError> {
    if opts.output_dir.exists() {
        return Err(EngineError::Message(format!(
            "Choose a new output directory: {}",
            opts.output_dir.display()
        )));
    }
    if opts.block_size == 0 {
        return Err(EngineError::Message("block_size must be > 0".into()));
    }

    let dag = compile_dag(ir, opts.solo.as_deref())?;
    let project_base = project_path.parent().unwrap_or_else(|| Path::new("."));
    let cache_root = opts
        .cache_dir
        .clone()
        .unwrap_or_else(|| project_base.join(".stemdesk-cache"));
    let cache = CacheStore::with_budget(cache_root, opts.use_cache, opts.cache_mib);

    let exec = execute_with_reuse(ir, &dag, opts, &cache, reuse);
    let finish_start = std::time::Instant::now();
    let maintenance = cache.enforce_limit();
    let exec = exec?;
    let preroll = (exec.window.render_start - exec.window.sim_start) as usize;
    let out_len = exec.window.out_len;
    let bar_frames = ir.bar_frames as usize;
    let sr = ir.sample_rate;

    let stage = StagingDir::create(&opts.output_dir, "desk")?;

    // 1. Trim (& optionally loop-wrap) all audible tracks, buses, and master,
    //    consuming raw Arcs one by one so peak RAM stays ~1x instead of ~2x.
    let mut track_stems: BTreeMap<String, StereoBuffer> = BTreeMap::new();
    for (id, raw) in exec.track_stems_raw {
        let d = exec
            .pdc
            .node_plan(&NodeId::Track(id.clone()))
            .postfader_delay;
        let trimmed = trim_and_loop_owned(raw, preroll, d, out_len, opts.loop_render, bar_frames);
        track_stems.insert(id, trimmed);
    }

    let mut bus_stems: BTreeMap<String, StereoBuffer> = BTreeMap::new();
    for (id, raw) in exec.bus_stems_raw {
        let d = exec.pdc.node_plan(&NodeId::Bus(id.clone())).postfader_delay;
        let trimmed = trim_and_loop_owned(raw, preroll, d, out_len, opts.loop_render, bar_frames);
        bus_stems.insert(id, trimmed);
    }

    let master_delay = exec.pdc.node_plan(&NodeId::Master).postfader_delay;
    let mut mix = if preroll == 0
        && master_delay == 0
        && exec.master_raw.len() == out_len
        && (!opts.loop_render || bar_frames == 0 || out_len <= bar_frames)
    {
        exec.master_raw
    } else {
        trim_and_loop(
            &exec.master_raw,
            preroll,
            master_delay,
            out_len,
            opts.loop_render,
            bar_frames,
        )
    };

    // Linear anti-click tail fade on full non-loop render with tail > 0 (matches engine.py)
    if !opts.loop_render && exec.window.is_full_render && ir.tail_secs > 0.0 {
        let tail_frames = (ir.tail_secs * sr as f64).round() as usize;
        let max_fade = (0.08 * sr as f64).round() as usize;
        let fade = tail_frames.min(max_fade).min(mix.len());
        if fade > 1 {
            let start = mix.len() - fade;
            let denom = (fade - 1) as f64;
            for i in 0..fade {
                let g = 1.0 - (i as f64) / denom;
                mix.left[start + i] *= g;
                mix.right[start + i] *= g;
            }
        }
    }

    if !mix.is_all_finite() {
        return Err(EngineError::Message(
            "Master mix contains non-finite audio".into(),
        ));
    }

    let (peak_lin, _) = stemdesk_analyze::true_peak_linear(&mix);
    if !peak_lin.is_finite() || peak_lin <= 1e-8 {
        return Err(EngineError::Message("Silent master".into()));
    }

    let ceiling_gain = if let Some(ceil_db) = ir.master.safety_ceiling_dbtp {
        let ceil_lin = db_to_amp(ceil_db);
        (ceil_lin / peak_lin).min(1.0)
    } else {
        1.0
    };
    let safety_gain_lin = if let Some(db) = opts.safety_gain_db {
        if !(-120.0..=0.0).contains(&db) {
            return Err(EngineError::Message(
                "Safety gain must be -120..0 dB".into(),
            ));
        }
        db_to_amp(db).min(ceiling_gain)
    } else {
        ceiling_gain
    };
    if (safety_gain_lin - 1.0).abs() > 1e-12 {
        for i in 0..mix.len() {
            mix.left[i] *= safety_gain_lin;
            mix.right[i] *= safety_gain_lin;
        }
    }
    let safety_gain_db = if (safety_gain_lin - 1.0).abs() <= 1e-12 {
        0.0
    } else {
        (amp_to_db(safety_gain_lin) * 10_000.0).round() / 10_000.0
    };

    // 2. Write audio files into staging directory
    let encode_start = std::time::Instant::now();
    let mix_stage_path = stage.path().join("mix.wav");
    match opts.output_format {
        OutputFormat::Pcm24 => {
            stemdesk_dsp::io::write_wav_pcm24(&mix_stage_path, &mix, opts.dither)?;
        }
        OutputFormat::F32 => {
            stemdesk_dsp::io::write_wav_f32(&mix_stage_path, &mix)?;
        }
    }

    if opts.export_stems && !opts.preview {
        let tracks_dir = stage.path().join("tracks");
        let buses_dir = stage.path().join("buses");
        fs::create_dir(&tracks_dir)?;
        fs::create_dir(&buses_dir)?;
        let stem_writes: Vec<(PathBuf, &StereoBuffer)> = track_stems
            .iter()
            .map(|(id, stem)| (tracks_dir.join(format!("{id}.wav")), stem))
            .chain(
                bus_stems
                    .iter()
                    .map(|(id, stem)| (buses_dir.join(format!("{id}.wav")), stem)),
            )
            .collect();
        stem_writes
            .into_par_iter()
            .try_for_each(|(path, stem)| stemdesk_dsp::io::write_wav_f32(&path, stem))?;
    }

    // 3. Read back quantized mix.wav and run full psychoacoustic + masking analysis
    //    (trimmed track stems remain retained until analysis finishes even under --mix-only, #9 #1)
    let analysis_start = std::time::Instant::now();
    let mix_readback = stemdesk_dsp::io::read_audio(&mix_stage_path, sr)?;
    let stem_refs: Vec<(&str, &StereoBuffer)> =
        track_stems.iter().map(|(k, v)| (k.as_str(), v)).collect();

    let mix_analysis = stemdesk_analyze::analyze_audio(
        &mix_readback,
        Some(&ir.tempo_map),
        Some(exec.window.bar_range),
        (!opts.preview).then_some(stem_refs.as_slice()),
        !opts.preview,
    )?;

    let mut warnings: Vec<String> = Vec::new();
    if let Err(e) = maintenance {
        warnings.push(format!("Cache maintenance: {e}"));
    }

    let track_items: Vec<(&String, &StereoBuffer)> = track_stems.iter().collect();
    let track_results: Vec<Result<(String, AudioAnalysis), EngineError>> = track_items
        .into_par_iter()
        .map(|(id, stem)| {
            let analysis = stemdesk_analyze::analyze_audio(
                stem,
                Some(&ir.tempo_map),
                Some(exec.window.bar_range),
                None,
                opts.verbose_report,
            )?;
            Ok((id.clone(), analysis))
        })
        .collect();
    let mut track_reports: BTreeMap<String, AudioAnalysis> = BTreeMap::new();
    for res in track_results {
        let (id, analysis) = res?;
        track_reports.insert(id, analysis);
    }
    for (id, analysis) in &track_reports {
        if analysis.peak_dbfs < -100.0 {
            warnings.push(format!("{id}: silent"));
        }
    }

    let bus_items: Vec<(&String, &StereoBuffer)> = bus_stems.iter().collect();
    let bus_results: Vec<Result<(String, AudioAnalysis), EngineError>> = bus_items
        .into_par_iter()
        .map(|(id, stem)| {
            let analysis = stemdesk_analyze::analyze_audio(
                stem,
                Some(&ir.tempo_map),
                Some(exec.window.bar_range),
                None,
                opts.verbose_report,
            )?;
            Ok((id.clone(), analysis))
        })
        .collect();
    let mut bus_reports: BTreeMap<String, AudioAnalysis> = BTreeMap::new();
    for res in bus_results {
        let (id, analysis) = res?;
        bus_reports.insert(id, analysis);
    }
    for (id, analysis) in &bus_reports {
        if analysis.peak_dbfs < -100.0 {
            warnings.push(format!("{id}: silent"));
        }
    }

    let masking_clashes = if opts.preview {
        Vec::new()
    } else {
        stemdesk_analyze::detect_masking(&stem_refs, &ir.tempo_map, exec.window.bar_range)
    };
    drop(track_stems);
    drop(bus_stems);

    for w in &mix_analysis.warnings {
        if !warnings.contains(w) {
            warnings.push(w.clone());
        }
    }

    let final_mix_path = opts.output_dir.join("mix.wav");
    let final_report_path = opts.output_dir.join("report.json");
    let render_mode = if opts.preview {
        RenderMode::Preview
    } else if opts.export_stems {
        RenderMode::Full
    } else {
        RenderMode::MixOnly
    };
    let masking_status = if opts.preview {
        MaskingStatus::SkippedInPreview
    } else {
        MaskingStatus::Measured
    };
    let channel_inventory = ChannelInventory {
        tracks: ir.tracks.keys().cloned().collect(),
        buses: ir.buses.keys().cloned().collect(),
        rendered_tracks: track_reports.keys().cloned().collect(),
        rendered_buses: bus_reports.keys().cloned().collect(),
        muted_tracks: ir
            .tracks
            .keys()
            .filter(|id| !dag.audible_nodes.contains(&NodeId::Track((*id).clone())))
            .cloned()
            .collect(),
        muted_buses: ir
            .buses
            .keys()
            .filter(|id| !dag.audible_nodes.contains(&NodeId::Bus((*id).clone())))
            .cloned()
            .collect(),
        skipped_tracks: ir
            .tracks
            .keys()
            .filter(|id| {
                dag.audible_nodes.contains(&NodeId::Track((*id).clone()))
                    && !track_reports.contains_key(*id)
            })
            .cloned()
            .collect(),
        skipped_buses: ir
            .buses
            .keys()
            .filter(|id| {
                dag.audible_nodes.contains(&NodeId::Bus((*id).clone()))
                    && !bus_reports.contains_key(*id)
            })
            .cloned()
            .collect(),
    };
    let coverage = Some(RenderCoverage {
        render_mode,
        masking_status,
        stems_exported: opts.export_stems && !opts.preview,
        mix_per_bar: !opts.preview,
        channel_per_bar: !opts.preview && opts.verbose_report,
        peak_attribution: !opts.preview,
        verbose_report: opts.verbose_report,
        bar_range: opts.bar_range.map(|r| (r.start_bar, r.end_bar)),
        solo: opts.solo.clone(),
        focused_channels: opts.focused_channels.clone(),
        channel_inventory,
    });
    let report = RenderReport {
        preview: opts.preview,
        coverage,
        path: final_mix_path.to_string_lossy().into_owned(),
        report: final_report_path.to_string_lossy().into_owned(),
        bpm: ir.tempo_map.initial_bpm(),
        bars: exec.window.bar_range.len_bars(),
        loop_render: opts.loop_render,
        sample_rate: sr,
        render_range: exec.window.to_report(),
        timing_ms: BTreeMap::from([
            ("asset_decode".into(), exec.asset_load_ms),
            (
                "graph_and_cache".into(),
                exec.cache_report
                    .elapsed_ms
                    .saturating_sub(exec.asset_load_ms),
            ),
            (
                "trim_peak_eviction".into(),
                encode_start.duration_since(finish_start).as_millis() as u64,
            ),
            (
                "encode".into(),
                analysis_start.duration_since(encode_start).as_millis() as u64,
            ),
            (
                "readback_analysis".into(),
                analysis_start.elapsed().as_millis() as u64,
            ),
        ]),
        safety_gain_db,
        mix: mix_analysis,
        tracks: track_reports,
        buses: bus_reports,
        fx_telemetry: exec.fx_telemetry,
        masking_clashes,
        pdc: exec.pdc.report,
        cache: exec.cache_report,
        warnings,
    };

    let report_json = serde_json::to_string_pretty(&report)
        .map_err(|e| EngineError::Message(format!("Failed to serialize report.json: {e}")))?;
    fs::write(stage.path().join("report.json"), format!("{report_json}\n"))?;

    // 4. Write portable settings.json with ALL v1/v2 relative asset paths rewritten to POSIX '/'
    let mut portable_doc = doc.clone();
    rewrite_project_paths(
        &mut portable_doc,
        project_base,
        // The final path cannot be canonicalized before commit. The staging
        // directory is an existing sibling, so external relative paths match.
        stage.path(),
        &BTreeSet::new(),
    );
    let settings_json = serde_json::to_string_pretty(&portable_doc)
        .map_err(|e| EngineError::Message(format!("Failed to serialize settings.json: {e}")))?;
    fs::write(
        stage.path().join("settings.json"),
        format!("{settings_json}\n"),
    )?;

    stage.commit(&opts.output_dir)?;
    Ok(report)
}
