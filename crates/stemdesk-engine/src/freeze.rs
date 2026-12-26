//! Deterministic full or partial (`--tracks`) track source freezing into a self-contained
//! audio bundle, reusing the Layer A BLAKE3 cache and rewriting all remaining asset paths.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use stemdesk_dsp::inst::AssetBank;
use stemdesk_schema::{
    CanonicalProject, CanonicalSource, DEFAULT_BLOCK_SIZE, FreezeOptions, ProjectDocument,
    StereoBuffer, rewrite_project_paths,
};

use crate::cache::{CacheStore, compute_source_key};
use crate::clap_bridge::{open_and_activate_clap, render_clap_instrument, resolve_clap_spec};
use crate::render::StagingDir;
use crate::strip::render_builtin_source;
use crate::{DefaultAssetValidator, EngineError};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FreezeResult {
    pub project: String,
    pub tracks: Vec<String>,
}

/// Freezes selected (or all) track dry sources to 32-bit float WAVs under `output_dir/audio/`,
/// emits validated `frozen.json` with remaining faders/routing/FX editable and all unfrozen
/// relative asset paths rewritten to POSIX `/`, and atomically commits `output_dir`.
pub fn freeze_project(
    project_path: &Path,
    doc: &ProjectDocument,
    ir: &CanonicalProject,
    output_dir: &Path,
    opts: &FreezeOptions,
) -> Result<FreezeResult, EngineError> {
    if output_dir.exists() {
        return Err(EngineError::Message(format!(
            "Choose a new freeze directory: {}",
            output_dir.display()
        )));
    }

    let selected_tracks: Vec<String> = match &opts.tracks {
        Some(list) if !list.is_empty() => {
            let mut out = Vec::new();
            let mut seen = BTreeSet::new();
            for id in list {
                if !ir.tracks.contains_key(id) {
                    return Err(EngineError::Message(format!(
                        "Unknown track to freeze: {id}"
                    )));
                }
                if seen.insert(id.clone()) {
                    out.push(id.clone());
                }
            }
            out
        }
        _ => ir.tracks.keys().cloned().collect(),
    };

    let sr = ir.sample_rate;
    let block_size = if opts.block_size == 0 {
        DEFAULT_BLOCK_SIZE
    } else {
        opts.block_size
    };
    let total_frames = ir.total_frames as usize;
    let project_base = project_path.parent().unwrap_or_else(|| Path::new("."));
    let cache_root = opts
        .cache_dir
        .clone()
        .unwrap_or_else(|| project_base.join(".stemdesk-cache"));
    let cache = CacheStore::with_budget(cache_root, opts.use_cache, opts.cache_mib);

    // Preload audio/sampler assets for selected tracks
    let mut assets = AssetBank::new();
    for id in &selected_tracks {
        match &ir.tracks[id].source {
            CanonicalSource::AudioClips { clips } => {
                for c in clips {
                    assets.load_or_get(&c.file, sr)?;
                }
            }
            CanonicalSource::Sampler { spec, .. } => {
                for z in &spec.zones {
                    assets.load_or_get(&z.file, sr)?;
                }
            }
            _ => {}
        }
    }

    // Prepare CLAP instruments strictly on main thread
    struct FreezeTask {
        id: String,
        d_dry: usize,
        cache_key: blake3::Hash,
        cached: Option<StereoBuffer>,
        clap: Option<(
            stemdesk_clap::session::ClapAudioProcessor,
            Vec<crate::clap_bridge::AutomatedClapParam>,
        )>,
    }

    let mut main_handles = Vec::new();
    let mut tasks = Vec::with_capacity(selected_tracks.len());

    for id in &selected_tracks {
        let track = &ir.tracks[id];
        match &track.source {
            CanonicalSource::Clap { spec, .. } => {
                let (bundle, pid) = resolve_clap_spec(
                    &spec.plugin,
                    spec.plugin_path.as_deref(),
                    &opts.extra_clap_paths,
                )?;
                let act = open_and_activate_clap(
                    &bundle,
                    &pid,
                    &spec.preset,
                    &spec.params,
                    sr,
                    block_size,
                )?;
                let d_dry = act.latency_samples;
                let key = compute_source_key(
                    ir,
                    block_size,
                    0,
                    ir.total_frames,
                    d_dry,
                    &track.source,
                    Some((&bundle, &pid)),
                )?;
                let cached = cache.load_layer_a(&key, total_frames + d_dry, sr);
                if cached.is_some() {
                    act.main_handle.deactivate(act.processor);
                    tasks.push(FreezeTask {
                        id: id.clone(),
                        d_dry,
                        cache_key: key,
                        cached,
                        clap: None,
                    });
                } else {
                    main_handles.push((id.clone(), act.main_handle));
                    tasks.push(FreezeTask {
                        id: id.clone(),
                        d_dry,
                        cache_key: key,
                        cached: None,
                        clap: Some((act.processor, act.automated_params)),
                    });
                }
            }
            src => {
                let built = stemdesk_dsp::inst::build_source(src, sr, block_size, &assets)?;
                let d_dry = built.latency_samples();
                let key = compute_source_key(ir, block_size, 0, ir.total_frames, d_dry, src, None)?;
                let cached = if matches!(src, CanonicalSource::AudioClips { .. }) {
                    None
                } else {
                    cache.load_layer_a(&key, total_frames + d_dry, sr)
                };
                tasks.push(FreezeTask {
                    id: id.clone(),
                    d_dry,
                    cache_key: key,
                    cached,
                    clap: None,
                });
            }
        }
    }

    // Render all uncached frozen sources in parallel via rayon
    type FreezeWorkerResult = Result<
        (
            String,
            StereoBuffer,
            Option<stemdesk_clap::session::ClapAudioProcessor>,
        ),
        EngineError,
    >;
    let results: Vec<FreezeWorkerResult> = tasks
        .into_par_iter()
        .map(|mut t| {
            let mut returned_clap = None;
            let raw = if let Some(hit) = t.cached.take() {
                hit
            } else {
                let track = &ir.tracks[&t.id];
                let raw_len = total_frames + t.d_dry;
                let buf = match &track.source {
                    CanonicalSource::Clap { notes, .. } => {
                        let (mut proc, mut auto) = t.clap.take().expect("prepared CLAP");
                        let r = render_clap_instrument(
                            &mut proc,
                            &mut auto,
                            notes,
                            0,
                            raw_len,
                            sr,
                            &ir.tempo_map,
                        );
                        returned_clap = Some(proc);
                        r?
                    }
                    src => render_builtin_source(
                        src,
                        &assets,
                        0,
                        raw_len,
                        sr,
                        block_size,
                        &ir.tempo_map,
                    )?,
                };
                if !matches!(track.source, CanonicalSource::AudioClips { .. }) {
                    cache.store_layer_a(&t.cache_key, &buf, t.d_dry as u32);
                }
                buf
            };
            // Trim source latency [d_dry .. d_dry + total_frames]
            let trimmed = raw.slice_owned(
                t.d_dry.min(raw.len()),
                (t.d_dry + total_frames).min(raw.len()),
            );
            Ok((t.id, trimmed, returned_clap))
        })
        .collect();

    let _ = cache.enforce_limit();
    let mut rendered_map: BTreeMap<String, StereoBuffer> = BTreeMap::new();
    let mut returned_claps: BTreeMap<String, stemdesk_clap::session::ClapAudioProcessor> =
        BTreeMap::new();
    let mut first_err: Option<EngineError> = None;

    for r in results {
        match r {
            Ok((id, buf, clap_p)) => {
                if let Some(p) = clap_p {
                    returned_claps.insert(id.clone(), p);
                }
                rendered_map.insert(id, buf);
            }
            Err(e) => {
                if first_err.is_none() {
                    first_err = Some(e);
                }
            }
        }
    }

    for (id, handle) in main_handles {
        if let Some(proc) = returned_claps.remove(&id) {
            handle.deactivate(proc);
        }
    }
    if let Some(err) = first_err {
        return Err(err);
    }

    let stage = StagingDir::create(output_dir, "freeze")?;
    let audio_dir = stage.path().join("audio");
    fs::create_dir(&audio_dir)?;

    let frozen_set: BTreeSet<String> = selected_tracks.iter().cloned().collect();
    for id in &selected_tracks {
        let buf = &rendered_map[id];
        stemdesk_dsp::io::write_wav_f32(&audio_dir.join(format!("{id}.wav")), buf)?;
    }

    // Build frozen ProjectDocument: replace frozen track sources with `file: "audio/<id>.wav"`
    // and rewrite ALL remaining relative asset paths (unfrozen tracks + all FX) to POSIX `/`
    let mut frozen_doc = doc.clone();
    match &mut frozen_doc {
        ProjectDocument::V1(p) => {
            for id in &selected_tracks {
                if let Some(t) = p.tracks.get_mut(id) {
                    t.stack = None;
                    t.patch = None;
                    t.midi = None;
                    t.midi_track = None;
                    t.notes = None;
                    t.start = 0.0;
                    t.macros.clear();
                    t.file = Some(format!("audio/{id}.wav"));
                }
            }
        }
        ProjectDocument::V2(p) => {
            for id in &selected_tracks {
                if let Some(t) = p.tracks.get_mut(id) {
                    t.clips = None;
                    t.stack = None;
                    t.sampler = None;
                    t.modular = None;
                    t.drum_rack = None;
                    t.clap = None;
                    t.patch = None;
                    t.macros.clear();
                    t.midi = None;
                    t.midi_track = None;
                    t.notes = None;
                    t.start = 0.0;
                    t.file = Some(format!("audio/{id}.wav"));
                }
            }
        }
    }

    // Resolve external assets against the existing sibling before the rename.
    rewrite_project_paths(&mut frozen_doc, project_base, stage.path(), &frozen_set);

    let frozen_json_path = stage.path().join("frozen.json");
    let frozen_json = serde_json::to_string_pretty(&frozen_doc)
        .map_err(|e| EngineError::Message(format!("Failed to serialize frozen.json: {e}")))?;
    fs::write(&frozen_json_path, format!("{frozen_json}\n"))?;

    stemdesk_schema::load_and_compile(&frozen_json_path, Some(&DefaultAssetValidator))?;

    stage.commit(output_dir)?;

    Ok(FreezeResult {
        project: output_dir
            .join("frozen.json")
            .to_string_lossy()
            .into_owned(),
        tracks: selected_tracks,
    })
}
