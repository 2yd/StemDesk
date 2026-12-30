//! Level-parallel (`rayon`) streaming DAG executor with two-layer BLAKE3 caching,
//! main-thread CLAP preparation, and consumer-refcounted buffer release.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use rayon::prelude::*;
use stemdesk_clap::session::{ClapAudioProcessor, ClapMainHandle};
use stemdesk_dsp::inst::AssetBank;
use stemdesk_schema::{
    CacheReport, CanonicalFx, CanonicalFxKind, CanonicalProject, CanonicalSource, NodeId, Param,
    ProcessorTelemetry, RenderOptions, StereoBuffer, TapKind,
};

use crate::EngineError;
use crate::cache::{
    CacheStore, ClapLatencyMeta, LayerBEntry, SidechainKeyInput, UpstreamEdgeKey,
    compute_bus_dry_key, compute_clap_latency_key, compute_node_key, compute_source_key,
};
use crate::clap_bridge::{
    ActivatedClap, AutomatedClapParam, open_and_activate_clap, process_clap_fx,
    render_clap_instrument, resolve_clap_spec_with_scan,
};
use crate::dag::AudioDag;
use crate::pdc::{
    NodeLatencies, PdcPlan, fx_spec_latency_samples, solve_pdc_with_sr, source_spec_latency_samples,
};
use crate::range::{RenderWindow, compute_render_window_with_assets};
use crate::strip::{
    NodeOutputs, add_audio_edge, apply_gain_pan, delay_buffer_in_place, make_delayed_copy,
    render_builtin_source, run_builtin_fx_slot, sum_incoming_edges,
};

pub struct ExecutionOutput {
    pub master_raw: StereoBuffer,
    pub track_stems_raw: BTreeMap<String, Arc<StereoBuffer>>,
    pub bus_stems_raw: BTreeMap<String, Arc<StereoBuffer>>,
    pub fx_telemetry: BTreeMap<String, Vec<ProcessorTelemetry>>,
    pub pdc: PdcPlan,
    pub window: RenderWindow,
    pub cache_report: CacheReport,
    pub asset_load_ms: u64,
}

#[derive(Default)]
struct CacheCounters {
    source_hits: AtomicUsize,
    source_misses: AtomicUsize,
    node_hits: AtomicUsize,
    node_misses: AtomicUsize,
}

impl CacheCounters {
    fn snapshot(&self, elapsed_ms: u64) -> CacheReport {
        CacheReport {
            source_hits: self.source_hits.load(Ordering::Relaxed),
            source_misses: self.source_misses.load(Ordering::Relaxed),
            node_hits: self.node_hits.load(Ordering::Relaxed),
            node_misses: self.node_misses.load(Ordering::Relaxed),
            elapsed_ms,
        }
    }
}

/// Pre-loads all external WAV/FLAC audio & IR assets referenced by active DAG nodes into `AssetBank`.
pub fn load_project_assets(
    ir: &CanonicalProject,
    dag: &AudioDag,
) -> Result<AssetBank, EngineError> {
    preload(ir, dag, true)
}

fn preload_fx_assets(
    fx_list: &[CanonicalFx],
    bank: &mut AssetBank,
    sr: u32,
) -> Result<(), EngineError> {
    for fx in fx_list {
        if fx.bypass {
            continue;
        }
        match &fx.kind {
            CanonicalFxKind::Room {
                ir_file: Some(path),
                ..
            } => {
                bank.load_or_get(path, sr)?;
            }
            CanonicalFxKind::Parallel { branches, .. } => {
                for b in branches {
                    if !b.mute {
                        preload_fx_assets(&b.fx, bank, sr)?;
                    }
                }
            }
            CanonicalFxKind::MultibandSplit { low, mid, high, .. } => {
                for b in [low, mid, high] {
                    if !b.mute {
                        preload_fx_assets(&b.fx, bank, sr)?;
                    }
                }
            }
            CanonicalFxKind::MidSide { mid, side } => {
                for ch in [mid, side] {
                    if !ch.mute {
                        preload_fx_assets(&ch.fx, bank, sr)?;
                    }
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn preload(
    ir: &CanonicalProject,
    dag: &AudioDag,
    include_clips: bool,
) -> Result<AssetBank, EngineError> {
    let mut bank = AssetBank::new();
    let sr = ir.sample_rate;

    for node in &dag.topo_order {
        if let NodeId::Track(id) = node
            && let Some(track) = ir.tracks.get(id)
        {
            match &track.source {
                CanonicalSource::AudioClips { clips } if include_clips => {
                    for clip in clips {
                        bank.load_or_get(&clip.file, sr)?;
                    }
                }
                CanonicalSource::Sampler { spec, .. } => {
                    for zone in &spec.zones {
                        bank.load_or_get(&zone.file, sr)?;
                    }
                }
                _ => {}
            }
        }
        if dag.needs_fx_chain(node) {
            preload_fx_assets(ir.node_fx(node), &mut bank, sr)?;
        }
    }

    Ok(bank)
}

/// Retain only shared, immutable post-FX buffers within one batch. Reuse the
/// same content keys and pre-fader checks as disk, without copying PCM.
#[derive(Clone)]
struct SharedNode {
    post: Arc<StereoBuffer>,
    pre: Option<Arc<StereoBuffer>>,
    telemetry: Vec<ProcessorTelemetry>,
}
impl From<LayerBEntry> for SharedNode {
    fn from(entry: LayerBEntry) -> Self {
        Self {
            post: Arc::new(entry.post_fader),
            pre: entry.pre_fader.map(Arc::new),
            telemetry: entry.telemetry,
        }
    }
}

#[derive(Default)]
pub struct BatchReuse {
    sources: HashMap<blake3::Hash, Arc<StereoBuffer>>,
    nodes: HashMap<blake3::Hash, SharedNode>,
    remaining: usize,
}

impl BatchReuse {
    pub fn new(bytes: usize) -> Self {
        Self {
            remaining: bytes,
            ..Self::default()
        }
    }

    fn remember_source(&mut self, key: blake3::Hash, buf: &Arc<StereoBuffer>) {
        let bytes = buf.len().saturating_mul(16);
        if bytes <= self.remaining && !self.sources.contains_key(&key) {
            self.remaining -= bytes;
            self.sources.insert(key, Arc::clone(buf));
        }
    }

    fn remember(&mut self, out: &NodeOutputs) {
        let (Some(key), Some(post)) = (out.node_key, &out.post_fader) else {
            return;
        };
        let bytes = (post.len() + out.pre_fader.as_ref().map_or(0, |p| p.len())).saturating_mul(16);
        if bytes <= self.remaining && !self.nodes.contains_key(&key) {
            self.remaining -= bytes;
            self.nodes.insert(
                key,
                SharedNode {
                    post: post.clone(),
                    pre: out.pre_fader.clone(),
                    telemetry: out.telemetry.clone(),
                },
            );
        }
    }
}

// Target the in-flight post-fader audio, not a hard limit on process RSS.
// Dry taps, sidechains, latency and processor state can require additional memory.
fn preview_batch_size(frames: usize) -> usize {
    const TARGET: usize = 768 * 1024 * 1024;
    (TARGET / frames.saturating_mul(size_of::<[f64; 2]>()).max(1)).clamp(1, 16)
}

// PendingMix drains only the ready prefix of a bus. Processing a whole
// level first can strand all subsequent tracks behind a single sidechain.
// Visit sources in mix order and pull their dependencies forward. Only
// execution order changes, not edge summation or upstream cache keys.
fn preview_batches(dag: &AudioDag, limit: usize) -> Vec<Vec<NodeId>> {
    let mut inputs: HashMap<&NodeId, Vec<&NodeId>> = HashMap::new();
    for edge in &dag.audio_edges {
        inputs.entry(&edge.to).or_default().push(&edge.from);
    }
    for edge in &dag.sidechain_edges {
        inputs.entry(&edge.to).or_default().push(&edge.from);
    }

    let mut batches = Vec::new();
    let mut batch = Vec::new();
    let mut scheduled: HashMap<&NodeId, usize> = HashMap::new();
    let mut stack = Vec::new();
    // The graph is already cycle checked. Use a stack for deep routes.
    for source in dag
        .audio_edges
        .iter()
        .map(|e| &e.from)
        .chain(&dag.topo_order)
    {
        stack.push((source, false));
        while let Some((node, expanded)) = stack.pop() {
            if scheduled.contains_key(node) {
                continue;
            }
            let deps = inputs.get(node).map(Vec::as_slice).unwrap_or_default();
            if !expanded && !deps.is_empty() {
                stack.push((node, true));
                stack.extend(deps.iter().rev().map(|&dep| (dep, false)));
                continue;
            }
            // Tasks in a batch execute in parallel, so inputs must be in earlier batches.
            if batch.len() == limit || deps.iter().any(|dep| scheduled[*dep] == batches.len()) {
                batches.push(std::mem::take(&mut batch));
            }
            scheduled.insert(node, batches.len());
            batch.push(node.clone());
        }
    }
    if !batch.is_empty() {
        batches.push(batch);
    }
    batches
}

#[derive(Default)]
struct PendingMix {
    edges: VecDeque<usize>,
    sum: Option<StereoBuffer>,
}

impl PendingMix {
    // Only consume the contiguous ready prefix. Sidechains can cause a source
    // to run in a later level than its neighbours in canonical summation order.
    fn advance(
        &mut self,
        dag: &AudioDag,
        pdc: &PdcPlan,
        window: &RenderWindow,
        ir: &CanonicalProject,
        outputs: &mut HashMap<NodeId, NodeOutputs>,
        refs: &mut HashMap<(NodeId, TapKind), usize>,
    ) {
        while let Some(&idx) = self.edges.front() {
            let edge = &dag.audio_edges[idx];
            let Some(up) = outputs.get(&edge.from) else {
                break;
            };
            let sum = self.sum.get_or_insert_with(|| {
                StereoBuffer::zeros(
                    window.sim_len + pdc.node_plan(&edge.to).dry_delay,
                    ir.sample_rate,
                )
            });
            add_audio_edge(sum, idx, edge, up, pdc, window.sim_start, &ir.tempo_map);
            self.edges.pop_front();
            // Keep keys for cache lookups, but release the PCM at the last tap.
            release_tap_if_unused(refs, outputs, &edge.from, edge.from_tap);
        }
    }
}

struct LevelTask {
    input_sum: Option<StereoBuffer>,
    node: NodeId,
    layer_a_key: Option<blake3::Hash>,
    cached_dry: Option<Arc<StereoBuffer>>,
    layer_b_key: Option<blake3::Hash>,
    cached_node: Option<SharedNode>,
    need_fx: bool,
    need_prefader: bool,
    retain_source_for_reuse: bool,
    clap_source: Option<(ClapAudioProcessor, Vec<AutomatedClapParam>)>,
    clap_fx: HashMap<usize, (ClapAudioProcessor, Vec<AutomatedClapParam>)>,
}

type ReuseSource = (blake3::Hash, Arc<StereoBuffer>);

struct LevelWorkerOutput {
    node: NodeId,
    result: Result<(NodeOutputs, Option<ReuseSource>), EngineError>,
    returned_src_clap: Option<ClapAudioProcessor>,
    returned_fx_clap: Vec<(usize, ClapAudioProcessor)>,
}

/// Executes the full audio/control DAG for `ir` and returns untrimmed PDC-aligned buffers
/// plus exact `PdcPlan`, `RenderWindow`, telemetry, and cache stats.
pub fn execute_dag(
    ir: &CanonicalProject,
    dag: &AudioDag,
    opts: &RenderOptions,
    cache: &CacheStore,
) -> Result<ExecutionOutput, EngineError> {
    execute_with_reuse(ir, dag, opts, cache, &mut BatchReuse::default())
}

pub(crate) fn execute_with_reuse(
    ir: &CanonicalProject,
    dag: &AudioDag,
    opts: &RenderOptions,
    cache: &CacheStore,
    reuse: &mut BatchReuse,
) -> Result<ExecutionOutput, EngineError> {
    let started_at = std::time::Instant::now();
    let sr = ir.sample_rate;
    let block_size = opts.block_size;
    let mut assets = preload(ir, dag, false)?;
    let mut asset_load = started_at.elapsed();

    let mut resolved_clap_sources: BTreeMap<NodeId, (PathBuf, String)> = BTreeMap::new();
    let mut resolved_clap_fx: BTreeMap<NodeId, Vec<(usize, PathBuf, String)>> = BTreeMap::new();
    let mut latencies = NodeLatencies::default();
    let mut clap_tails: BTreeMap<NodeId, u32> = BTreeMap::new();
    let mut clap_scan_cache = None;

    let mut preopened_clap_sources: HashMap<NodeId, ActivatedClap> = HashMap::new();
    let mut preopened_clap_fx: HashMap<(NodeId, usize), ActivatedClap> = HashMap::new();

    let probe_result = (|| -> Result<(), EngineError> {
        for node in &dag.topo_order {
            if let NodeId::Track(id) = node
                && let Some(track) = ir.tracks.get(id)
            {
                match &track.source {
                    CanonicalSource::Clap { spec, .. } => {
                        let (bundle, pid) = resolve_clap_spec_with_scan(
                            &spec.plugin,
                            spec.plugin_path.as_deref(),
                            &opts.extra_clap_paths,
                            &mut clap_scan_cache,
                        )?;
                        resolved_clap_sources.insert(node.clone(), (bundle.clone(), pid.clone()));

                        let lat_key = compute_clap_latency_key(
                            &bundle,
                            &pid,
                            &spec.preset,
                            &spec.params,
                            sr,
                            block_size,
                        )?;
                        let meta = if let Some(cached) = cache.load_clap_latency(&lat_key) {
                            cached
                        } else {
                            let act = open_and_activate_clap(
                                &bundle,
                                &pid,
                                &spec.preset,
                                &spec.params,
                                sr,
                                block_size,
                            )?;
                            let meta = ClapLatencyMeta {
                                latency_samples: act.latency_samples as u32,
                                tail_samples: act.tail_samples,
                            };
                            cache.store_clap_latency(&lat_key, meta);
                            preopened_clap_sources.insert(node.clone(), act);
                            meta
                        };
                        latencies
                            .source_latency
                            .insert(node.clone(), meta.latency_samples as usize);
                        if let Some(t) = meta.tail_samples {
                            clap_tails
                                .entry(node.clone())
                                .and_modify(|v| *v = (*v).max(t))
                                .or_insert(t);
                        }
                    }
                    src => {
                        latencies
                            .source_latency
                            .insert(node.clone(), source_spec_latency_samples(src));
                    }
                }
            }

            if dag.needs_fx_chain(node) {
                let fx_list = ir.node_fx(node);
                let mut node_fx_lats = Vec::with_capacity(fx_list.len());
                let mut clap_fx_entries = Vec::new();
                for (k, fx) in fx_list.iter().enumerate() {
                    if fx.bypass {
                        node_fx_lats.push(0);
                        continue;
                    }
                    match &fx.kind {
                        CanonicalFxKind::Clap {
                            plugin,
                            plugin_path,
                            preset,
                            params,
                        } => {
                            let (bundle, pid) = resolve_clap_spec_with_scan(
                                plugin,
                                plugin_path.as_deref(),
                                &opts.extra_clap_paths,
                                &mut clap_scan_cache,
                            )?;
                            clap_fx_entries.push((k, bundle.clone(), pid.clone()));
                            let lat_key = compute_clap_latency_key(
                                &bundle, &pid, preset, params, sr, block_size,
                            )?;
                            let meta = if let Some(cached) = cache.load_clap_latency(&lat_key) {
                                cached
                            } else {
                                let act = open_and_activate_clap(
                                    &bundle, &pid, preset, params, sr, block_size,
                                )?;
                                let meta = ClapLatencyMeta {
                                    latency_samples: act.latency_samples as u32,
                                    tail_samples: act.tail_samples,
                                };
                                cache.store_clap_latency(&lat_key, meta);
                                preopened_clap_fx.insert((node.clone(), k), act);
                                meta
                            };
                            if let Some(t) = meta.tail_samples {
                                clap_tails
                                    .entry(node.clone())
                                    .and_modify(|v| *v = (*v).max(t))
                                    .or_insert(t);
                            }
                            node_fx_lats.push(meta.latency_samples as usize);
                        }
                        _ => {
                            node_fx_lats.push(fx_spec_latency_samples(fx, sr));
                        }
                    }
                }
                if !clap_fx_entries.is_empty() {
                    resolved_clap_fx.insert(node.clone(), clap_fx_entries);
                }
                latencies.fx_latencies.insert(node.clone(), node_fx_lats);
            }
        }
        Ok(())
    })();

    if let Err(err) = probe_result {
        for (_, act) in preopened_clap_sources {
            act.main_handle.deactivate(act.processor);
        }
        for (_, act) in preopened_clap_fx {
            act.main_handle.deactivate(act.processor);
        }
        return Err(err);
    }

    let pdc = solve_pdc_with_sr(dag, &latencies, sr);
    // Size range postroll by the maximum cumulative post-fader latency across master and all
    // audible nodes so unrouted (`output: "none"`) stems and telemetry with lookahead/FIR FX
    // still see real post-boundary audio while leaving reported master `pdc.total_samples` intact.
    let postroll_samples = dag
        .audible_nodes
        .iter()
        .map(|n| pdc.node_plan(n).postfader_delay)
        .max()
        .unwrap_or(0)
        .max(pdc.total_samples);
    let window = match compute_render_window_with_assets(
        ir,
        dag,
        opts,
        &clap_tails,
        Some(&assets),
        postroll_samples as u64,
    ) {
        Ok(w) => w,
        Err(err) => {
            for (_, act) in preopened_clap_sources {
                act.main_handle.deactivate(act.processor);
            }
            for (_, act) in preopened_clap_fx {
                act.main_handle.deactivate(act.processor);
            }
            return Err(err);
        }
    };

    // Hash distinct track assets concurrently. CLAP initialization remains
    // on the main thread. Collect in topological order for stable errors.
    let keys: Vec<Result<_, EngineError>> = dag
        .topo_order
        .par_iter()
        .filter_map(|node| {
            let NodeId::Track(id) = node else { return None };
            let clap_pair = resolved_clap_sources
                .get(node)
                .map(|(p, pid)| (p.as_path(), pid.as_str()));
            Some(
                compute_source_key(
                    ir,
                    block_size,
                    window.sim_start,
                    window.sim_end,
                    pdc.node_plan(node).dry_delay,
                    &ir.tracks[id].source,
                    clap_pair,
                )
                .map(|key| (node.clone(), key)),
            )
        })
        .collect();
    let source_keys = match keys.into_iter().collect::<Result<HashMap<_, _>, _>>() {
        Ok(m) => m,
        Err(err) => {
            for (_, act) in preopened_clap_sources {
                act.main_handle.deactivate(act.processor);
            }
            for (_, act) in preopened_clap_fx {
                act.main_handle.deactivate(act.processor);
            }
            return Err(err);
        }
    };

    let mut consumer_refs: HashMap<(NodeId, TapKind), usize> = HashMap::new();
    for e in &dag.audio_edges {
        *consumer_refs
            .entry((e.from.clone(), e.from_tap))
            .or_default() += 1;
    }
    for sc in &dag.sidechain_edges {
        *consumer_refs
            .entry((sc.from.clone(), sc.from_tap))
            .or_default() += 1;
    }

    let counters = CacheCounters::default();
    let mut node_outputs: HashMap<NodeId, NodeOutputs> = HashMap::new();
    let mut track_stems_raw: BTreeMap<String, Arc<StereoBuffer>> = BTreeMap::new();
    let mut bus_stems_raw: BTreeMap<String, Arc<StereoBuffer>> = BTreeMap::new();
    let mut fx_telemetry: BTreeMap<String, Vec<ProcessorTelemetry>> = BTreeMap::new();

    // Chunk before cache lookup, otherwise even a warm cache loads an entire level.
    // Full analysis needs all stems, so keep its existing parallel scheduling.
    let batch_size = if opts.preview {
        preview_batch_size(window.sim_len)
    } else {
        usize::MAX
    };
    let incremental = opts.preview && dag.topo_order.len() > batch_size;
    let preview;
    let batches = if incremental {
        preview = preview_batches(dag, batch_size);
        &preview
    } else {
        &dag.levels
    };
    let mut pending = HashMap::<NodeId, PendingMix>::new();
    if incremental {
        for (idx, edge) in dag.audio_edges.iter().enumerate() {
            pending
                .entry(edge.to.clone())
                .or_default()
                .edges
                .push_back(idx);
        }
    }

    let exec_result = (|| -> Result<(), EngineError> {
        for level in batches {
            let mut main_handles_source: Vec<(NodeId, ClapMainHandle)> = Vec::new();
            let mut main_handles_fx: Vec<((NodeId, usize), ClapMainHandle)> = Vec::new();
            let mut tasks: Vec<LevelTask> = Vec::with_capacity(level.len());

            let setup_result = (|| -> Result<(), EngineError> {
                for node in level {
                    let node_pdc = pdc.node_plan(node);
                    let need_fx = dag.needs_fx_chain(node);
                    let need_prefader = dag.needs_prefader(node);
                    let need_dry = dag.needs_dry(node);

                    let mut upstream_keys = Vec::new();
                    if (need_fx || need_dry) && !matches!(node, NodeId::Track(_)) {
                        for (edge_idx, edge) in dag.incoming_audio_edges(node) {
                            let up_out = &node_outputs[&edge.from];
                            let up_key = match edge.from_tap {
                                TapKind::Dry => {
                                    up_out.dry_key.or(up_out.node_key).unwrap_or_else(|| {
                                        blake3::hash(edge.from.display_name().as_bytes())
                                    })
                                }
                                TapKind::PreFader | TapKind::PostFader => {
                                    up_out.node_key.unwrap_or_else(|| {
                                        blake3::hash(edge.from.display_name().as_bytes())
                                    })
                                }
                            };
                            upstream_keys.push(UpstreamEdgeKey {
                                edge,
                                upstream_key: up_key,
                                edge_pdc_delay: pdc.audio_edge_delays[edge_idx],
                            });
                        }
                    }

                    let layer_a_key = match node {
                        NodeId::Track(_) => source_keys.get(node).copied(),
                        NodeId::Bus(_) if need_dry || need_fx => Some(compute_bus_dry_key(
                            ir,
                            block_size,
                            window.sim_start,
                            window.sim_end,
                            node,
                            node_pdc.dry_delay,
                            &upstream_keys,
                        )?),
                        _ => None,
                    };

                    let (layer_b_key, cached_node) = if need_fx {
                        let mut sc_keys = Vec::new();
                        for sc in dag.incoming_sidechain_edges(node) {
                            let up_out = &node_outputs[&sc.from];
                            let sc_key = match sc.from_tap {
                                TapKind::Dry => {
                                    up_out.dry_key.or(up_out.node_key).unwrap_or_else(|| {
                                        blake3::hash(sc.from.display_name().as_bytes())
                                    })
                                }
                                TapKind::PreFader | TapKind::PostFader => {
                                    up_out.node_key.unwrap_or_else(|| {
                                        blake3::hash(sc.from.display_name().as_bytes())
                                    })
                                }
                            };
                            let slot = node_pdc.slots.get(sc.fx_index).copied().unwrap_or_default();
                            sc_keys.push(SidechainKeyInput {
                                fx_index: sc.fx_index,
                                tap: sc.from_tap,
                                source_key: sc_key,
                                pre_slot_delay: slot.pre_slot_delay,
                                sidechain_delay: slot.sidechain_delay,
                            });
                        }
                        sc_keys.sort_by_key(|s| s.fx_index);

                        let (fx_list, gain, pan) = node_strip_spec(ir, node);
                        let clap_fx_list =
                            resolved_clap_fx.get(node).map(Vec::as_slice).unwrap_or(&[]);

                        let key = compute_node_key(
                            ir,
                            block_size,
                            window.sim_start,
                            window.render_start,
                            window.render_end,
                            node,
                            node_pdc,
                            layer_a_key,
                            &upstream_keys,
                            &sc_keys,
                            fx_list,
                            gain,
                            pan,
                            clap_fx_list,
                        )?;
                        let expected_len = window.sim_len + node_pdc.postfader_delay;
                        let hit = if cache.is_enabled() {
                            reuse
                                .nodes
                                .get(&key)
                                .filter(|n| {
                                    n.post.len() == expected_len
                                        && n.post.sample_rate == sr
                                        && (!need_prefader || n.pre.is_some())
                                })
                                .cloned()
                                .or_else(|| {
                                    cache
                                        .load_layer_b(&key, expected_len, sr, need_prefader)
                                        .map(SharedNode::from)
                                })
                        } else {
                            None
                        };
                        (Some(key), hit)
                    } else {
                        (None, None)
                    };

                    let needs_source = matches!(node, NodeId::Track(_))
                        && (need_dry || (need_fx && cached_node.is_none()));
                    let expected_dry_len = window.sim_len + node_pdc.dry_delay;
                    let cached_dry = if needs_source
                        && let (NodeId::Track(id), Some(key)) = (node, layer_a_key)
                        && !matches!(ir.tracks[id].source, CanonicalSource::AudioClips { .. })
                    {
                        if cache.is_enabled() {
                            reuse
                                .sources
                                .get(&key)
                                .filter(|b| b.len() == expected_dry_len && b.sample_rate == sr)
                                .cloned()
                                .or_else(|| {
                                    cache.load_layer_a(&key, expected_dry_len, sr).map(Arc::new)
                                })
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    let need_dry_compute = needs_source && cached_dry.is_none();

                    if need_dry_compute
                        && let NodeId::Track(id) = node
                        && let CanonicalSource::AudioClips { clips } = &ir.tracks[id].source
                    {
                        let timer = std::time::Instant::now();
                        for clip in clips {
                            assets.load_or_get(&clip.file, sr)?;
                        }
                        asset_load += timer.elapsed();
                    }
                    let clap_source = if need_dry_compute
                        && let NodeId::Track(id) = node
                        && let CanonicalSource::Clap { spec, .. } = &ir.tracks[id].source
                    {
                        let act = if let Some(pre) = preopened_clap_sources.remove(node) {
                            pre
                        } else {
                            let (bundle, pid) = &resolved_clap_sources[node];
                            open_and_activate_clap(
                                bundle,
                                pid,
                                &spec.preset,
                                &spec.params,
                                sr,
                                block_size,
                            )?
                        };
                        main_handles_source.push((node.clone(), act.main_handle));
                        Some((act.processor, act.automated_params))
                    } else {
                        None
                    };

                    let mut clap_fx = HashMap::new();
                    if need_fx && cached_node.is_none() {
                        for (k, fx) in ir.node_fx(node).iter().enumerate() {
                            if fx.bypass {
                                continue;
                            }
                            if let CanonicalFxKind::Clap { preset, params, .. } = &fx.kind {
                                let act = if let Some(pre) =
                                    preopened_clap_fx.remove(&(node.clone(), k))
                                {
                                    pre
                                } else {
                                    let (_, bundle, pid) = resolved_clap_fx[node]
                                        .iter()
                                        .find(|(idx, _, _)| *idx == k)
                                        .expect("resolved CLAP FX entry");
                                    open_and_activate_clap(
                                        bundle, pid, preset, params, sr, block_size,
                                    )?
                                };
                                main_handles_fx.push(((node.clone(), k), act.main_handle));
                                clap_fx.insert(k, (act.processor, act.automated_params));
                            }
                        }
                    }

                    let retain_source_for_reuse = cache.is_enabled()
                        && reuse.remaining > 0
                        && matches!(node, NodeId::Track(id) if !matches!(ir.tracks[id].source, CanonicalSource::AudioClips { .. }));
                    let input_sum = pending.remove(node).and_then(|mix| {
                        debug_assert!(mix.edges.is_empty());
                        mix.sum
                    });

                    tasks.push(LevelTask {
                        input_sum,
                        node: node.clone(),
                        layer_a_key,
                        cached_dry,
                        layer_b_key,
                        cached_node,
                        need_fx,
                        need_prefader,
                        retain_source_for_reuse,
                        clap_source,
                        clap_fx,
                    });
                }
                Ok(())
            })();

            if let Err(err) = setup_result {
                let mut src_procs: HashMap<NodeId, ClapAudioProcessor> = HashMap::new();
                let mut fx_procs: HashMap<(NodeId, usize), ClapAudioProcessor> = HashMap::new();
                for mut t in tasks {
                    if let Some((p, _)) = t.clap_source.take() {
                        src_procs.insert(t.node.clone(), p);
                    }
                    for (k, (p, _)) in t.clap_fx.drain() {
                        fx_procs.insert((t.node.clone(), k), p);
                    }
                }
                for (node, handle) in main_handles_source {
                    if let Some(proc) = src_procs.remove(&node) {
                        handle.deactivate(proc);
                    }
                }
                for (key, handle) in main_handles_fx {
                    if let Some(proc) = fx_procs.remove(&key) {
                        handle.deactivate(proc);
                    }
                }
                return Err(err);
            }

            let level_results: Vec<LevelWorkerOutput> = tasks
                .into_par_iter()
                .map(|task| {
                    execute_node_task(
                        task,
                        ir,
                        dag,
                        &pdc,
                        &window,
                        &assets,
                        cache,
                        &counters,
                        &node_outputs,
                        block_size,
                    )
                })
                .collect();

            let mut returned_src_map = HashMap::new();
            let mut returned_fx_map = HashMap::new();
            let mut first_err: Option<EngineError> = None;
            let mut ok_entries = Vec::with_capacity(level_results.len());

            for item in level_results {
                if let Some(p) = item.returned_src_clap {
                    returned_src_map.insert(item.node.clone(), p);
                }
                for (k, p) in item.returned_fx_clap {
                    returned_fx_map.insert((item.node.clone(), k), p);
                }
                match item.result {
                    Ok((out, reuse_src)) => ok_entries.push((item.node, out, reuse_src)),
                    Err(e) => {
                        if first_err.is_none() {
                            first_err = Some(e);
                        }
                    }
                }
            }

            for (node, handle) in main_handles_source {
                if let Some(proc) = returned_src_map.remove(&node) {
                    handle.deactivate(proc);
                }
            }
            for (key, handle) in main_handles_fx {
                if let Some(proc) = returned_fx_map.remove(&key) {
                    handle.deactivate(proc);
                }
            }

            if let Some(err) = first_err {
                return Err(err);
            }

            for (node, out, reuse_src) in ok_entries {
                if cache.is_enabled() && reuse.remaining > 0 {
                    if let Some((src_key, src_buf)) = reuse_src {
                        reuse.remember_source(src_key, &src_buf);
                    }
                    reuse.remember(&out);
                }
                if opts.preview || !out.telemetry.is_empty() {
                    fx_telemetry.insert(node.display_name().to_owned(), out.telemetry.clone());
                }
                if !opts.preview && dag.audible_nodes.contains(&node) {
                    match &node {
                        NodeId::Track(id) => {
                            if let Some(pf) = &out.post_fader {
                                track_stems_raw.insert(id.clone(), Arc::clone(pf));
                            }
                        }
                        NodeId::Bus(id) => {
                            if let Some(pf) = &out.post_fader {
                                bus_stems_raw.insert(id.clone(), Arc::clone(pf));
                            }
                        }
                        NodeId::Master => {}
                    }
                }

                if !incremental {
                    for (_, edge) in dag.incoming_audio_edges(&node) {
                        release_tap_if_unused(
                            &mut consumer_refs,
                            &mut node_outputs,
                            &edge.from,
                            edge.from_tap,
                        );
                    }
                }
                for sc in dag.incoming_sidechain_edges(&node) {
                    release_tap_if_unused(
                        &mut consumer_refs,
                        &mut node_outputs,
                        &sc.from,
                        sc.from_tap,
                    );
                }

                node_outputs.insert(node, out);
            }
            for mix in pending.values_mut() {
                mix.advance(
                    dag,
                    &pdc,
                    &window,
                    ir,
                    &mut node_outputs,
                    &mut consumer_refs,
                );
            }
        }
        Ok(())
    })();

    for (_, act) in preopened_clap_sources {
        act.main_handle.deactivate(act.processor);
    }
    for (_, act) in preopened_clap_fx {
        act.main_handle.deactivate(act.processor);
    }

    exec_result?;

    let master_raw = node_outputs
        .remove(&NodeId::Master)
        .and_then(|o| o.post_fader)
        .map(|arc| Arc::try_unwrap(arc).unwrap_or_else(|a| (*a).clone()))
        .ok_or_else(|| EngineError::Message("Master output missing after DAG execution".into()))?;

    let elapsed_ms = started_at.elapsed().as_millis() as u64;
    Ok(ExecutionOutput {
        master_raw,
        track_stems_raw,
        bus_stems_raw,
        fx_telemetry,
        pdc,
        window,
        cache_report: counters.snapshot(elapsed_ms),
        asset_load_ms: asset_load.as_millis() as u64,
    })
}

#[allow(clippy::too_many_arguments)]
fn execute_node_task(
    mut task: LevelTask,
    ir: &CanonicalProject,
    dag: &AudioDag,
    pdc: &PdcPlan,
    window: &RenderWindow,
    assets: &AssetBank,
    cache: &CacheStore,
    counters: &CacheCounters,
    node_outputs: &HashMap<NodeId, NodeOutputs>,
    block_size: usize,
) -> LevelWorkerOutput {
    let sr = ir.sample_rate;
    let node = task.node.clone();
    let node_pdc = pdc.node_plan(&node);
    let mut returned_src_clap = None;
    let mut returned_fx_clap = Vec::new();

    let result = (|| -> Result<(NodeOutputs, Option<ReuseSource>), EngineError> {
        let mut dry_buf: Option<Arc<StereoBuffer>> = match &node {
            NodeId::Track(id) => {
                let need_dry_buf =
                    dag.needs_dry(&node) || (task.need_fx && task.cached_node.is_none());
                if !need_dry_buf {
                    None
                } else if let Some(hit) = task.cached_dry.take() {
                    counters.source_hits.fetch_add(1, Ordering::Relaxed);
                    Some(hit)
                } else {
                    counters.source_misses.fetch_add(1, Ordering::Relaxed);
                    let track = &ir.tracks[id];
                    let dry_len = window.sim_len + node_pdc.dry_delay;
                    let rendered = match &track.source {
                        CanonicalSource::Clap { notes, .. } => {
                            let (mut proc, mut auto) = task
                                .clap_source
                                .take()
                                .expect("CLAP source prepared on main thread");
                            let res = render_clap_instrument(
                                &mut proc,
                                &mut auto,
                                notes,
                                window.sim_start,
                                dry_len,
                                sr,
                                &ir.tempo_map,
                            );
                            returned_src_clap = Some(proc);
                            res?
                        }
                        src => render_builtin_source(
                            src,
                            assets,
                            window.sim_start,
                            dry_len,
                            sr,
                            block_size,
                            &ir.tempo_map,
                        )?,
                    };
                    if !rendered.is_all_finite() {
                        return Err(EngineError::Message(format!(
                            "Track '{id}' source produced non-finite samples"
                        )));
                    }
                    if let Some(key) = task.layer_a_key
                        && !matches!(track.source, CanonicalSource::AudioClips { .. })
                    {
                        cache.store_layer_a(&key, &rendered, node_pdc.dry_delay as u32);
                    }
                    Some(Arc::new(rendered))
                }
            }
            NodeId::Bus(_) | NodeId::Master => {
                let need_sum = dag.needs_dry(&node) || (task.need_fx && task.cached_node.is_none());
                if need_sum {
                    let sum = task.input_sum.take().unwrap_or_else(|| {
                        sum_incoming_edges(
                            dag,
                            pdc,
                            &node,
                            node_outputs,
                            window.sim_start,
                            window.sim_len + node_pdc.dry_delay,
                            sr,
                            &ir.tempo_map,
                        )
                    });
                    Some(Arc::new(sum))
                } else {
                    None
                }
            }
        };

        let reuse_src = if task.retain_source_for_reuse
            && let (Some(key), Some(buf)) = (task.layer_a_key, &dry_buf)
        {
            Some((key, Arc::clone(buf)))
        } else {
            None
        };

        let (pre_fader, post_fader, telemetry) = if !task.need_fx {
            (None, None, Vec::new())
        } else if let Some(hit) = task.cached_node.take() {
            counters.node_hits.fetch_add(1, Ordering::Relaxed);
            (hit.pre, Some(hit.post), hit.telemetry)
        } else {
            counters.node_misses.fetch_add(1, Ordering::Relaxed);
            let (fx_list, gain, pan) = node_strip_spec(ir, &node);
            let target_len = window.sim_len + node_pdc.postfader_delay;
            let mut buf = if !dag.needs_dry(&node)
                && let Some(dry_arc) = dry_buf.take()
            {
                match Arc::try_unwrap(dry_arc) {
                    Ok(mut owned) => {
                        owned.resize_zeros(target_len);
                        owned
                    }
                    Err(shared) => {
                        let mut b = StereoBuffer::zeros(target_len, sr);
                        let copy_n = shared.len().min(target_len);
                        b.left[..copy_n].copy_from_slice(&shared.left[..copy_n]);
                        b.right[..copy_n].copy_from_slice(&shared.right[..copy_n]);
                        b
                    }
                }
            } else {
                let mut b = StereoBuffer::zeros(target_len, sr);
                if let Some(dry) = &dry_buf {
                    let copy_n = dry.len().min(target_len);
                    b.left[..copy_n].copy_from_slice(&dry.left[..copy_n]);
                    b.right[..copy_n].copy_from_slice(&dry.right[..copy_n]);
                }
                b
            };

            let mut tele_list = Vec::with_capacity(fx_list.len());
            let preroll = (window.render_start - window.sim_start) as usize;

            for (k, fx) in fx_list.iter().enumerate() {
                if fx.bypass {
                    tele_list.push(ProcessorTelemetry {
                        fx_id: fx.id.clone(),
                        fx_type: fx.fx_type.clone(),
                        bypassed: true,
                        latency_samples: 0,
                        ..ProcessorTelemetry::default()
                    });
                    continue;
                }

                let slot_plan = node_pdc.slots.get(k).copied().unwrap_or_default();
                if slot_plan.pre_slot_delay > 0 {
                    delay_buffer_in_place(&mut buf, slot_plan.pre_slot_delay);
                }

                let sc_aligned: Option<StereoBuffer> = dag
                    .incoming_sidechain_edges(&node)
                    .find(|e| e.fx_index == k)
                    .and_then(|sc_edge| {
                        let up = node_outputs.get(&sc_edge.from)?;
                        let src_buf = match sc_edge.from_tap {
                            TapKind::Dry => up.dry.as_ref()?,
                            TapKind::PreFader => up.pre_fader.as_ref()?,
                            TapKind::PostFader => up.post_fader.as_ref()?,
                        };
                        Some(make_delayed_copy(
                            src_buf,
                            slot_plan.sidechain_delay,
                            target_len,
                        ))
                    });

                let win_start = preroll + slot_plan.input_cumulative_delay + slot_plan.fx_latency;
                let win_end = win_start + window.out_len;

                let tele = match &fx.kind {
                    CanonicalFxKind::Clap { .. } => {
                        let (mut proc, mut auto) = task
                            .clap_fx
                            .remove(&k)
                            .expect("CLAP FX prepared on main thread");
                        let res = process_clap_fx(
                            &mut proc,
                            &mut auto,
                            &fx.id,
                            &fx.wet,
                            &mut buf,
                            sc_aligned.as_ref(),
                            window.sim_start,
                            slot_plan.input_cumulative_delay,
                            win_start,
                            win_end,
                            sr,
                            &ir.tempo_map,
                        );
                        returned_fx_clap.push((k, proc));
                        res?
                    }
                    _ => {
                        let mut proc =
                            stemdesk_dsp::fx::build_processor(fx, sr, block_size, assets)?;
                        run_builtin_fx_slot(
                            proc.as_mut(),
                            fx,
                            &mut buf,
                            sc_aligned.as_ref(),
                            window.sim_start,
                            slot_plan.input_cumulative_delay,
                            win_start,
                            win_end,
                            sr,
                            block_size,
                            &ir.tempo_map,
                        )?
                    }
                };

                if !buf.is_all_finite() {
                    return Err(EngineError::Message(format!(
                        "FX '{}' on '{}' produced non-finite audio",
                        fx.id,
                        node.display_name()
                    )));
                }
                tele_list.push(tele);
            }

            let pre_fader_buf = if task.need_prefader {
                Some(buf.clone())
            } else {
                None
            };

            apply_gain_pan(
                &mut buf,
                gain,
                pan,
                window.sim_start,
                node_pdc.postfader_delay,
                sr,
                &ir.tempo_map,
            );

            if !buf.is_all_finite() {
                return Err(EngineError::Message(format!(
                    "Node '{}' produced non-finite audio after fader/pan",
                    node.display_name()
                )));
            }

            if let Some(key) = task.layer_b_key {
                cache.store_layer_b_ref(&key, &buf, pre_fader_buf.as_ref(), &tele_list);
            }

            (pre_fader_buf.map(Arc::new), Some(Arc::new(buf)), tele_list)
        };

        let out = NodeOutputs {
            dry: if dag.needs_dry(&node) { dry_buf } else { None },
            dry_key: task.layer_a_key,
            pre_fader,
            post_fader,
            node_key: task.layer_b_key,
            telemetry,
        };
        Ok((out, reuse_src))
    })();

    if let Some((p, _)) = task.clap_source.take() {
        returned_src_clap = Some(p);
    }
    for (k, (p, _)) in task.clap_fx.drain() {
        returned_fx_clap.push((k, p));
    }

    LevelWorkerOutput {
        node,
        result,
        returned_src_clap,
        returned_fx_clap,
    }
}

fn release_tap_if_unused(
    consumer_refs: &mut HashMap<(NodeId, TapKind), usize>,
    outputs: &mut HashMap<NodeId, NodeOutputs>,
    from: &NodeId,
    tap: TapKind,
) {
    let key = (from.clone(), tap);
    if let Some(count) = consumer_refs.get_mut(&key) {
        *count = count.saturating_sub(1);
        if *count == 0
            && let Some(out) = outputs.get_mut(from)
        {
            match tap {
                TapKind::Dry => out.dry = None,
                TapKind::PreFader => out.pre_fader = None,
                TapKind::PostFader => {
                    if *from != NodeId::Master {
                        out.post_fader = None;
                    }
                }
            }
        }
    }
}

fn node_strip_spec<'a>(
    ir: &'a CanonicalProject,
    node: &NodeId,
) -> (&'a [CanonicalFx], &'a Param, &'a Param) {
    match node {
        NodeId::Track(id) => {
            let t = &ir.tracks[id];
            (&t.fx, &t.gain, &t.pan)
        }
        NodeId::Bus(id) => {
            let b = &ir.buses[id];
            (&b.fx, &b.gain, &b.pan)
        }
        NodeId::Master => (&ir.master.fx, &ir.master.gain, &ir.master.pan),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use stemdesk_schema::{compile_project, parse_project};

    #[test]
    fn preview_prioritizes_a_blocked_mix_prefix() {
        let mut project = json!({"format":2,"bars":1,"bpm":150,"tracks":{}});
        for i in 0..48 {
            project["tracks"][format!("T{i:02}")] = json!({
                "stack":{"voices":[[0,0.2,0]],"harmonics":[1]},
                "notes":[[0,0.5,48,0.5]]
            });
        }
        for (target, source) in [("T00", "T46"), ("T46", "T47")] {
            project["tracks"][target]["fx"] = json!([{
                "type":"duck", "id":"duck", "sidechain":{"source":source,"tap":"dry"}
            }]);
        }
        let doc = parse_project(&project.to_string()).unwrap();
        let ir = compile_project(&doc, std::path::Path::new("."), None).unwrap();
        let dag = crate::dag::compile_dag(&ir, None).unwrap();
        for limit in [1, 4, 16] {
            let batches = preview_batches(&dag, limit);
            let mut positions = HashMap::new();
            for (idx, batch) in batches.iter().enumerate() {
                assert!(!batch.is_empty() && batch.len() <= limit);
                for node in batch {
                    assert!(positions.insert(node, idx).is_none());
                }
            }
            assert_eq!(positions.len(), dag.topo_order.len());
            assert!(positions[&NodeId::Track("T00".into())] <= 2);
            for edge in &dag.audio_edges {
                assert!(positions[&edge.from] < positions[&edge.to]);
            }
            for edge in &dag.sidechain_edges {
                assert!(positions[&edge.from] < positions[&edge.to]);
            }
        }
    }
}
