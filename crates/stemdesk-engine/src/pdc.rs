//! Exact multi-tap Plugin Delay Compensation (PDC) solver across parallel chains,
//! nested buses, pre/post-fader sends, and dry/post-FX/post-fader sidechains.

use std::collections::BTreeMap;

use stemdesk_schema::{DEFAULT_SAMPLE_RATE, NodeId, PdcEdgeReport, PdcReport, TapKind};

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
