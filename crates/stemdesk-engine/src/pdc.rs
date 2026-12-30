//! Exact multi-tap Plugin Delay Compensation (PDC) solver across parallel chains,
//! nested buses, pre/post-fader sends, and dry/post-FX/post-fader sidechains.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

use stemdesk_schema::{
    CanonicalFx, CanonicalFxKind, CanonicalSource, DEFAULT_SAMPLE_RATE, FormantMode, ImagePhase,
    ModularNodeSpec, ModularSpec, NodeId, PdcEdgeReport, PdcReport, SignalOrParam, TapKind,
};

use crate::dag::AudioDag;

#[derive(Debug, Clone, Default)]
pub struct NodeLatencies {
    pub source_latency: BTreeMap<NodeId, usize>,
    pub fx_latencies: BTreeMap<NodeId, Vec<usize>>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SlotPdcPlan {
    /// Delay inserted on the main path immediately before FX slot `k` when a sidechain
    /// tap arrives later than the main path (`D(sc) > cur_k`).
    pub pre_slot_delay: usize,
    /// Delay inserted on the sidechain key before entering FX slot `k` (`cur_k - D(sc)`).
    pub sidechain_delay: usize,
    /// Exact cumulative latency entering FX slot `k` (after `pre_slot_delay`).
    pub input_cumulative_delay: usize,
    /// Intrinsic processing latency `L_k` of FX slot `k` (`0` when `bypass: true`).
    pub fx_latency: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NodePdcPlan {
    pub dry_delay: usize,
    pub slots: Vec<SlotPdcPlan>,
    pub prefader_delay: usize,
    pub postfader_delay: usize,
}

impl NodePdcPlan {
    pub fn tap_delay(&self, tap: TapKind) -> usize {
        match tap {
            TapKind::Dry => self.dry_delay,
            TapKind::PreFader => self.prefader_delay,
            TapKind::PostFader => self.postfader_delay,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct PdcPlan {
    pub nodes: BTreeMap<NodeId, NodePdcPlan>,
    /// Per-edge alignment delay `comp(e) = D_dry(to) - D(e.from_tap)` aligned with `dag.audio_edges`.
    pub audio_edge_delays: Vec<usize>,
    pub total_samples: usize,
    pub report: PdcReport,
}

impl PdcPlan {
    pub fn tap_delay(&self, node: &NodeId, tap: TapKind) -> usize {
        self.nodes.get(node).map_or(0, |p| p.tap_delay(tap))
    }

    pub fn node_plan(&self, node: &NodeId) -> &NodePdcPlan {
        self.nodes
            .get(node)
            .expect("all DAG nodes present in PdcPlan")
    }
}

/// Solves exact sample-level PDC for `dag` using default 48 kHz for `report.total_ms`.
pub fn solve_pdc(dag: &AudioDag, latencies: &NodeLatencies) -> PdcPlan {
    solve_pdc_with_sr(dag, latencies, DEFAULT_SAMPLE_RATE)
}

/// Solves exact sample-level PDC for `dag` at the given `sample_rate`.
pub fn solve_pdc_with_sr(dag: &AudioDag, latencies: &NodeLatencies, sample_rate: u32) -> PdcPlan {
    let mut nodes: BTreeMap<NodeId, NodePdcPlan> = BTreeMap::new();
    let mut audio_edge_delays = vec![0usize; dag.audio_edges.len()];
    let mut edge_compensations = Vec::new();

    for node in &dag.topo_order {
        let dry_delay = match node {
            NodeId::Track(_) => latencies.source_latency.get(node).copied().unwrap_or(0),
            NodeId::Bus(_) | NodeId::Master => {
                let incoming: Vec<(usize, usize)> = dag
                    .incoming_audio_edges(node)
                    .map(|(idx, e)| {
                        let arr = nodes.get(&e.from).map_or(0, |p| p.tap_delay(e.from_tap));
                        (idx, arr)
                    })
                    .collect();

                // D_dry(bus) = 0 when a bus has zero active incoming edges (#9 #3d).
                let max_arr = incoming.iter().map(|&(_, arr)| arr).max().unwrap_or(0);
                for (edge_idx, arr) in incoming {
                    let comp = max_arr - arr;
                    audio_edge_delays[edge_idx] = comp;
                    if comp > 0 {
                        let e = &dag.audio_edges[edge_idx];
                        edge_compensations.push(PdcEdgeReport {
                            from: e.from.display_name().to_owned(),
                            to: e.to.display_name().to_owned(),
                            samples: comp,
                        });
                    }
                }
                max_arr
            }
        };

        let mut cur = dry_delay;
        let fx_count = dag
            .fx_counts
            .get(node)
            .copied()
            .unwrap_or_else(|| latencies.fx_latencies.get(node).map_or(0, Vec::len));
        let mut slots = Vec::with_capacity(fx_count);

        if dag.needs_fx_chain(node) {
            let fx_lats = latencies.fx_latencies.get(node);
            for k in 0..fx_count {
                let fx_latency = fx_lats.and_then(|v| v.get(k)).copied().unwrap_or(0);
                let sc_edge = dag.incoming_sidechain_edges(node).find(|e| e.fx_index == k);

                let (pre_slot_delay, sidechain_delay) = if let Some(sc) = sc_edge {
                    let d_sc = nodes.get(&sc.from).map_or(0, |p| p.tap_delay(sc.from_tap));
                    if d_sc > cur {
                        let delta = d_sc - cur;
                        cur = d_sc;
                        (delta, 0)
                    } else {
                        (0, cur - d_sc)
                    }
                } else {
                    (0, 0)
                };

                slots.push(SlotPdcPlan {
                    pre_slot_delay,
                    sidechain_delay,
                    input_cumulative_delay: cur,
                    fx_latency,
                });
                cur += fx_latency;
            }
        }

        nodes.insert(
            node.clone(),
            NodePdcPlan {
                dry_delay,
                slots,
                prefader_delay: cur,
                postfader_delay: cur,
            },
        );
    }

    let total_samples = nodes.get(&NodeId::Master).map_or(0, |p| p.postfader_delay);
    let total_ms = if sample_rate > 0 {
        ((total_samples as f64) * 1000.0 / (sample_rate as f64) * 1000.0).round() / 1000.0
    } else {
        0.0
    };

    let mut node_latencies = BTreeMap::new();
    for (node, plan) in &nodes {
        let intrinsic = plan.postfader_delay.saturating_sub(plan.dry_delay)
            + match node {
                NodeId::Track(_) => plan.dry_delay,
                _ => 0,
            };
        node_latencies.insert(node.display_name().to_owned(), intrinsic);
    }

    let report = PdcReport {
        total_samples,
        total_ms,
        node_latencies,
        edge_compensations,
    };

    PdcPlan {
        nodes,
        audio_edge_delays,
        total_samples,
        report,
    }
}

/// Halfband linear-phase oversampler latency at 1x rate (matches `stemdesk_dsp::dsp_core::Oversampler`).
#[inline]
pub fn oversampler_latency_samples(oversample: u8) -> usize {
    match oversample {
        1 => 0,
        2 => 15,
        4 => 23,
        _ => 15,
    }
}

/// Downsample-only latency for `ModularNodeSpec::FmOsc` (synthesized natively at Nx, downsampled only).
#[inline]
pub fn fm_osc_latency_samples(oversample: u8) -> usize {
    match oversample {
        1 => 0,
        2 => 7,
        4 => 11,
        _ => 7,
    }
}

#[inline]
fn modular_node_self_latency(spec: &ModularNodeSpec) -> usize {
    match spec {
        ModularNodeSpec::FmOsc { oversample, .. } => fm_osc_latency_samples(*oversample),
        ModularNodeSpec::SplitDrive { oversample, .. }
        | ModularNodeSpec::Saturate { oversample, .. } => oversampler_latency_samples(*oversample),
        ModularNodeSpec::FormantSweep {
            mode: FormantMode::Stft,
            fft_size,
            ..
        } => (*fft_size).clamp(128, 8192).next_power_of_two(),
        _ => 0,
    }
}

fn push_sop_dep(deps: &mut Vec<String>, sop: &SignalOrParam) {
    if let SignalOrParam::NodeRef(id) = sop {
        deps.push(id.clone());
    }
}

fn modular_node_deps(spec: &ModularNodeSpec) -> Vec<String> {
    let mut deps = Vec::new();
    match spec {
        ModularNodeSpec::Pitch { mod_in, .. } => {
            if let Some(m) = mod_in {
                deps.push(m.clone());
            }
        }
        ModularNodeSpec::Osc {
            freq,
            pulse_width,
            sync_in,
            ..
        } => {
            push_sop_dep(&mut deps, freq);
            push_sop_dep(&mut deps, pulse_width);
            if let Some(si) = sync_in {
                deps.push(si.clone());
            }
        }
        ModularNodeSpec::FmOsc {
            freq,
            index,
            ratio,
            warp,
            ..
        } => {
            push_sop_dep(&mut deps, freq);
            push_sop_dep(&mut deps, index);
            push_sop_dep(&mut deps, ratio);
            push_sop_dep(&mut deps, warp);
        }
        ModularNodeSpec::Adsr { .. }
        | ModularNodeSpec::EnvCurve { .. }
        | ModularNodeSpec::Lfo { .. }
        | ModularNodeSpec::Velocity { .. }
        | ModularNodeSpec::KeyTrack { .. }
        | ModularNodeSpec::Subgraph { .. } => {}
        ModularNodeSpec::Math { a, b, .. } => {
            push_sop_dep(&mut deps, a);
            if let Some(bi) = b {
                push_sop_dep(&mut deps, bi);
            }
        }
        ModularNodeSpec::Mix { inputs } => {
            for inp in inputs {
                deps.push(inp.signal.clone());
                push_sop_dep(&mut deps, &inp.gain);
            }
        }
        ModularNodeSpec::StereoPair { mid, side, width } => {
            push_sop_dep(&mut deps, mid);
            push_sop_dep(&mut deps, side);
            push_sop_dep(&mut deps, width);
        }
        ModularNodeSpec::Svf {
            input, hz, q, db, ..
        } => {
            deps.push(input.clone());
            push_sop_dep(&mut deps, hz);
            push_sop_dep(&mut deps, q);
            push_sop_dep(&mut deps, db);
        }
        ModularNodeSpec::FormantSweep { input, bands, .. } => {
            deps.push(input.clone());
            for b in bands {
                push_sop_dep(&mut deps, &b.hz);
                push_sop_dep(&mut deps, &b.width_oct);
                push_sop_dep(&mut deps, &b.db);
            }
        }
        ModularNodeSpec::Comb {
            input,
            delay_ms,
            depth,
            feedback,
            damping_hz,
            ..
        } => {
            deps.push(input.clone());
            push_sop_dep(&mut deps, delay_ms);
            push_sop_dep(&mut deps, depth);
            push_sop_dep(&mut deps, feedback);
            push_sop_dep(&mut deps, damping_hz);
        }
        ModularNodeSpec::Bandshape { input, .. } => deps.push(input.clone()),
        ModularNodeSpec::SplitDrive {
            input, drive, gain, ..
        } => {
            deps.push(input.clone());
            for d in drive {
                push_sop_dep(&mut deps, d);
            }
            for g in gain {
                push_sop_dep(&mut deps, g);
            }
        }
        ModularNodeSpec::Saturate {
            input,
            drive_db,
            trim_db,
            ..
        } => {
            deps.push(input.clone());
            push_sop_dep(&mut deps, drive_db);
            push_sop_dep(&mut deps, trim_db);
        }
        ModularNodeSpec::Width { input, amount, .. } => {
            deps.push(input.clone());
            push_sop_dep(&mut deps, amount);
        }
        ModularNodeSpec::ModalBank { input, freq, .. } => {
            deps.push(input.clone());
            push_sop_dep(&mut deps, freq);
        }
    }
    deps
}

/// Pure, allocation-light latency calculation for a compiled `ModularSpec` graph,
/// matching `stemdesk_dsp::inst::modular::CompiledGraphPlan`.
pub fn modular_latency_samples(spec: &ModularSpec) -> usize {
    let mut indegree: HashMap<&str, usize> = HashMap::with_capacity(spec.nodes.len());
    let mut adj: HashMap<&str, Vec<&str>> = HashMap::with_capacity(spec.nodes.len());
    let mut deps_by_node: HashMap<&str, Vec<String>> = HashMap::with_capacity(spec.nodes.len());
    for id in spec.nodes.keys() {
        indegree.insert(id.as_str(), 0);
        adj.insert(id.as_str(), Vec::new());
    }
    for (id, node) in &spec.nodes {
        let mut seen = HashSet::new();
        let deps = modular_node_deps(node);
        for dep in &deps {
            if let Some(list) = adj.get_mut(dep.as_str())
                && seen.insert(dep.as_str())
            {
                list.push(id.as_str());
                if let Some(d) = indegree.get_mut(id.as_str()) {
                    *d += 1;
                }
            }
        }
        deps_by_node.insert(id.as_str(), deps);
    }

    let mut q: VecDeque<&str> = indegree
        .iter()
        .filter_map(|(&k, &d)| (d == 0).then_some(k))
        .collect();
    let mut out_lat: HashMap<&str, usize> = HashMap::with_capacity(spec.nodes.len());
    while let Some(u) = q.pop_front() {
        let max_pred = deps_by_node
            .get(u)
            .into_iter()
            .flatten()
            .filter_map(|d| out_lat.get(d.as_str()).copied())
            .max()
            .unwrap_or(0);
        let self_lat = spec.nodes.get(u).map_or(0, modular_node_self_latency);
        out_lat.insert(u, max_pred + self_lat);
        if let Some(nexts) = adj.get(u) {
            for &v in nexts {
                if let Some(d) = indegree.get_mut(v) {
                    *d -= 1;
                    if *d == 0 {
                        q.push_back(v);
                    }
                }
            }
        }
    }
    out_lat.get(spec.output.as_str()).copied().unwrap_or(0)
}

/// Pure built-in source latency computation without instantiating DSP processors.
pub fn source_spec_latency_samples(src: &CanonicalSource) -> usize {
    match src {
        CanonicalSource::AudioClips { .. }
        | CanonicalSource::Stack { .. }
        | CanonicalSource::Sampler { .. }
        | CanonicalSource::Clap { .. } => 0,
        CanonicalSource::Modular { spec, .. } => modular_latency_samples(spec),
        CanonicalSource::DrumRack { spec, .. } => spec
            .pads
            .iter()
            .map(|p| modular_latency_samples(&p.modular))
            .max()
            .unwrap_or(0),
    }
}

/// Pure built-in FX latency computation without instantiating DSP processors/IRs/FFTs.
pub fn fx_spec_latency_samples(fx: &CanonicalFx, sample_rate: u32) -> usize {
    if fx.bypass {
        return 0;
    }
    let sr = sample_rate as f64;
    let chain_latency = |list: &[CanonicalFx]| -> usize {
        list.iter()
            .filter(|child| !child.bypass)
            .map(|child| fx_spec_latency_samples(child, sample_rate))
            .sum()
    };
    match &fx.kind {
        CanonicalFxKind::Image {
            phase: ImagePhase::Linear,
            ..
        } => 512,
        CanonicalFxKind::Eq { oversample, .. } => oversampler_latency_samples(*oversample),
        CanonicalFxKind::DynamicEq {
            lookahead_ms,
            oversample,
            ..
        } => {
            ((lookahead_ms * sr) / 1000.0).round() as usize
                + oversampler_latency_samples(*oversample)
        }
        CanonicalFxKind::Saturate { oversample, .. }
        | CanonicalFxKind::MultibandDrive { oversample, .. }
        | CanonicalFxKind::Clipper { oversample, .. } => oversampler_latency_samples(*oversample),
        CanonicalFxKind::Compress { lookahead_ms, .. }
        | CanonicalFxKind::Duck { lookahead_ms, .. } => {
            ((lookahead_ms * sr) / 1000.0).round() as usize
        }
        CanonicalFxKind::Limit {
            lookahead_ms,
            true_peak,
            ..
        } => {
            let fir_delay = if *true_peak { 8 } else { 0 };
            let requested = ((lookahead_ms * sr) / 1000.0).round() as usize;
            requested.max(fir_delay + 4)
        }
        CanonicalFxKind::Parallel { branches, .. } => branches
            .iter()
            .filter(|b| !b.mute)
            .map(|b| chain_latency(&b.fx))
            .max()
            .unwrap_or(0),
        CanonicalFxKind::MultibandSplit { low, mid, high, .. } => [low, mid, high]
            .into_iter()
            .filter(|b| !b.mute)
            .map(|b| chain_latency(&b.fx))
            .max()
            .unwrap_or(0),
        CanonicalFxKind::MidSide { mid, side } => [mid, side]
            .into_iter()
            .filter(|ch| !ch.mute)
            .map(|ch| chain_latency(&ch.fx))
            .max()
            .unwrap_or(0),
        _ => 0,
    }
}
