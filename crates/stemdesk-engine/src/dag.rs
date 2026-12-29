//! Audio and control DAG compilation with solo/mute semantics, sidechain-only tap closure,
//! cycle rejection, and deterministic level-parallel topological ordering.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use stemdesk_schema::{AudioEdge, CanonicalProject, NodeId, SidechainEdge, TapKind};

use crate::EngineError;

#[derive(Debug, Clone)]
pub struct AudioDag {
    pub topo_order: Vec<NodeId>,
    pub levels: Vec<Vec<NodeId>>,
    pub audio_edges: Vec<AudioEdge>,
    pub sidechain_edges: Vec<SidechainEdge>,
    pub audible_nodes: BTreeSet<NodeId>,
    pub required_taps: BTreeMap<NodeId, BTreeSet<TapKind>>,
    pub enabled_tracks: Vec<String>,
    pub active_buses: Vec<String>,
    pub fx_counts: BTreeMap<NodeId, usize>,
}

impl AudioDag {
    pub fn needs_fx_chain(&self, node: &NodeId) -> bool {
        self.required_taps.get(node).is_some_and(|taps| {
            taps.contains(&TapKind::PreFader) || taps.contains(&TapKind::PostFader)
        })
    }

    pub fn needs_prefader(&self, node: &NodeId) -> bool {
        self.required_taps
            .get(node)
            .is_some_and(|taps| taps.contains(&TapKind::PreFader))
    }

    pub fn needs_postfader(&self, node: &NodeId) -> bool {
        self.required_taps
            .get(node)
            .is_some_and(|taps| taps.contains(&TapKind::PostFader))
    }

    pub fn needs_dry(&self, node: &NodeId) -> bool {
        self.required_taps
            .get(node)
            .is_some_and(|taps| taps.contains(&TapKind::Dry))
    }

    pub fn incoming_audio_edges<'a>(
        &'a self,
        to: &'a NodeId,
    ) -> impl Iterator<Item = (usize, &'a AudioEdge)> + 'a {
        self.audio_edges
            .iter()
            .enumerate()
            .filter(move |(_, e)| &e.to == to)
    }

    pub fn incoming_sidechain_edges<'a>(
        &'a self,
        to: &'a NodeId,
    ) -> impl Iterator<Item = &'a SidechainEdge> + 'a {
        self.sidechain_edges.iter().filter(move |e| &e.to == to)
    }
}

/// Compiles the active execution DAG for a project and optional `--solo` track list.
///
/// Rules:
/// - Rejects muted master, unknown solo track IDs, or zero enabled audible tracks.
/// - Muted or non-soloed nodes are excluded from audio routing, EXCEPT when reachable
///   upstream of an active (non-bypassed) `SidechainEdge`, in which case they evaluate
///   only up to the required `TapKind` (`Dry`, `PreFader`, or `PostFader`).
/// - Rejects any cycle across main routes, sends, and sidechain edges.
pub fn compile_dag(
    ir: &CanonicalProject,
    solo: Option<&[String]>,
) -> Result<AudioDag, EngineError> {
    if ir.master.mute {
        return Err(EngineError::Message("Master muted".into()));
    }

    let solo_set: Option<BTreeSet<&str>> = match solo {
        Some(list) if !list.is_empty() => {
            let mut set = BTreeSet::new();
            for id in list {
                if !ir.tracks.contains_key(id) {
                    return Err(EngineError::Message(format!("Unknown solo track: {id}")));
                }
                set.insert(id.as_str());
            }
            Some(set)
        }
        _ => None,
    };

    let mut audible_nodes = BTreeSet::new();
    let mut enabled_tracks = Vec::new();
    for (id, track) in &ir.tracks {
        let is_chosen = solo_set
            .as_ref()
            .is_none_or(|set| set.contains(id.as_str()));
        if is_chosen && !track.mute {
            enabled_tracks.push(id.clone());
            audible_nodes.insert(NodeId::Track(id.clone()));
        }
    }
    if enabled_tracks.is_empty() {
        return Err(EngineError::Message("No enabled track".into()));
    }

    let mut active_buses = Vec::new();
    if solo_set.is_some() {
        // Under --solo, only activate non-muted buses reachable downstream from soloed tracks.
        // Unrelated buses are pruned, while bus-keyed sidechains are pulled in below via the
        // backward closure with their non-muted inputs intact.
        let mut reachable_buses = BTreeSet::new();
        let mut queue: VecDeque<NodeId> = enabled_tracks
            .iter()
            .map(|id| NodeId::Track(id.clone()))
            .collect();
        while let Some(u) = queue.pop_front() {
            for edge in &ir.dag.audio_edges {
                if edge.from == u
                    && let NodeId::Bus(bus_id) = &edge.to
                    && ir.buses.get(bus_id).is_some_and(|b| !b.mute)
                    && reachable_buses.insert(bus_id.clone())
                {
                    queue.push_back(edge.to.clone());
                }
            }
        }
        for id in reachable_buses {
            active_buses.push(id.clone());
            audible_nodes.insert(NodeId::Bus(id));
        }
    } else {
        for (id, bus) in &ir.buses {
            if !bus.mute {
                active_buses.push(id.clone());
                audible_nodes.insert(NodeId::Bus(id.clone()));
            }
        }
    }
    audible_nodes.insert(NodeId::Master);

    let mut required_taps: BTreeMap<NodeId, BTreeSet<TapKind>> = BTreeMap::new();
    for n in &audible_nodes {
        required_taps
            .entry(n.clone())
            .or_default()
            .insert(TapKind::PostFader);
    }

    // Active audio edges connecting audible nodes
    let mut active_audio_edges: Vec<AudioEdge> = Vec::new();
    let mut included_audio_edge_indices: BTreeSet<usize> = BTreeSet::new();
    for (idx, edge) in ir.dag.audio_edges.iter().enumerate() {
        if audible_nodes.contains(&edge.from) && audible_nodes.contains(&edge.to) {
            included_audio_edge_indices.insert(idx);
            active_audio_edges.push(edge.clone());
            required_taps
                .entry(edge.from.clone())
                .or_default()
                .insert(edge.from_tap);
        }
    }

    // Fixed-point backward closure for sidechain edges (including muted/unsoloed keys and buses)
    let mut active_sc_edges: Vec<SidechainEdge> = Vec::new();
    let mut included_sc_indices: BTreeSet<usize> = BTreeSet::new();

    loop {
        let mut changed = false;

        // 1. Activate any non-bypassed sidechain edge whose consumer runs its FX chain
        for (idx, sc) in ir.dag.sidechain_edges.iter().enumerate() {
            if included_sc_indices.contains(&idx) {
                continue;
            }
            let consumer_runs_fx = required_taps.get(&sc.to).is_some_and(|taps| {
                taps.contains(&TapKind::PreFader) || taps.contains(&TapKind::PostFader)
            });
            if !consumer_runs_fx {
                continue;
            }
            let fx_bypassed = ir
                .node_fx(&sc.to)
                .get(sc.fx_index)
                .is_none_or(|fx| fx.bypass);
            if fx_bypassed {
                continue;
            }
            included_sc_indices.insert(idx);
            active_sc_edges.push(sc.clone());
            if required_taps
                .entry(sc.from.clone())
                .or_default()
                .insert(sc.from_tap)
            {
                changed = true;
            }
        }

        // 2. If any required bus (e.g. a muted bus tapped as a sidechain key) needs audio inputs,
        // pull in its incoming edges (from non-muted sources or tracks) so its dry bus sum is valid.
        let required_buses: Vec<NodeId> = required_taps
            .keys()
            .filter(|n| matches!(n, NodeId::Bus(_)))
            .cloned()
            .collect();
        for bus_node in required_buses {
            for (idx, edge) in ir.dag.audio_edges.iter().enumerate() {
                if edge.to != bus_node || included_audio_edge_indices.contains(&idx) {
                    continue;
                }
                // Include incoming edge if source is not muted (or is an audible node)
                let src_allowed = if audible_nodes.contains(&bus_node) {
                    audible_nodes.contains(&edge.from)
                } else {
                    match &edge.from {
                        NodeId::Track(id) => ir.tracks.get(id).is_some_and(|t| !t.mute),
                        NodeId::Bus(id) => ir.buses.get(id).is_some_and(|b| !b.mute),
                        NodeId::Master => false,
                    }
                };
                if src_allowed {
                    included_audio_edge_indices.insert(idx);
                    active_audio_edges.push(edge.clone());
                    if required_taps
                        .entry(edge.from.clone())
                        .or_default()
                        .insert(edge.from_tap)
                    {
                        changed = true;
                    }
                }
            }
        }

        if !changed {
            break;
        }
    }

    // Kahn's topological sort + level partitioning over all required nodes
    let required_nodes: BTreeSet<NodeId> = required_taps.keys().cloned().collect();
    let mut in_degree: BTreeMap<NodeId, usize> =
        required_nodes.iter().map(|n| (n.clone(), 0usize)).collect();
    let mut adj: BTreeMap<NodeId, BTreeSet<NodeId>> = required_nodes
        .iter()
        .map(|n| (n.clone(), BTreeSet::new()))
        .collect();

    for e in &active_audio_edges {
        if adj.entry(e.from.clone()).or_default().insert(e.to.clone()) {
            *in_degree.entry(e.to.clone()).or_default() += 1;
        }
    }
    for e in &active_sc_edges {
        if adj.entry(e.from.clone()).or_default().insert(e.to.clone()) {
            *in_degree.entry(e.to.clone()).or_default() += 1;
        }
    }

    let mut current_level: Vec<NodeId> = in_degree
        .iter()
        .filter_map(|(n, &deg)| if deg == 0 { Some(n.clone()) } else { None })
        .collect();
    current_level.sort();

    let mut topo_order = Vec::with_capacity(required_nodes.len());
    let mut levels = Vec::new();

    while !current_level.is_empty() {
        let mut next_level = Vec::new();
        for u in &current_level {
            topo_order.push(u.clone());
            if let Some(neighbors) = adj.get(u) {
                for v in neighbors {
                    if let Some(deg) = in_degree.get_mut(v) {
                        *deg -= 1;
                        if *deg == 0 {
                            next_level.push(v.clone());
                        }
                    }
                }
            }
        }
        levels.push(current_level);
        next_level.sort();
        current_level = next_level;
    }

    if topo_order.len() != required_nodes.len() {
        let cycle_path = find_cycle_path(&adj, &in_degree);
        return Err(EngineError::Message(format!(
            "Routing/sidechain cycle detected: {}",
            cycle_path.join(" -> ")
        )));
    }

    let mut fx_counts = BTreeMap::new();
    for n in &required_nodes {
        fx_counts.insert(n.clone(), ir.node_fx(n).len());
    }

    Ok(AudioDag {
        topo_order,
        levels,
        audio_edges: active_audio_edges,
        sidechain_edges: active_sc_edges,
        audible_nodes,
        required_taps,
        enabled_tracks,
        active_buses,
        fx_counts,
    })
}

fn find_cycle_path(
    adj: &BTreeMap<NodeId, BTreeSet<NodeId>>,
    in_degree: &BTreeMap<NodeId, usize>,
) -> Vec<String> {
    let remaining: BTreeSet<&NodeId> = in_degree
        .iter()
        .filter_map(|(k, &d)| if d > 0 { Some(k) } else { None })
        .collect();
    let mut state: BTreeMap<&NodeId, u8> = BTreeMap::new(); // 0=unvisited, 1=visiting, 2=done
    let mut stack: Vec<&NodeId> = Vec::new();

    fn dfs<'a>(
        u: &'a NodeId,
        remaining: &BTreeSet<&'a NodeId>,
        adj: &'a BTreeMap<NodeId, BTreeSet<NodeId>>,
        state: &mut BTreeMap<&'a NodeId, u8>,
        stack: &mut Vec<&'a NodeId>,
    ) -> Option<Vec<String>> {
        state.insert(u, 1);
        stack.push(u);
        if let Some(nbrs) = adj.get(u) {
            for v in nbrs {
                if !remaining.contains(v) {
                    continue;
                }
                match state.get(v).copied().unwrap_or(0) {
                    1 => {
                        let start = stack.iter().position(|&x| x == v).unwrap_or(0);
                        let mut cycle: Vec<String> = stack[start..]
                            .iter()
                            .map(|n| n.display_name().to_owned())
                            .collect();
                        cycle.push(v.display_name().to_owned());
                        return Some(cycle);
                    }
                    0 => {
                        if let Some(found) = dfs(v, remaining, adj, state, stack) {
                            return Some(found);
                        }
                    }
                    _ => {}
                }
            }
        }
        stack.pop();
        state.insert(u, 2);
        None
    }

    for &node in &remaining {
        if state.get(node).copied().unwrap_or(0) == 0
            && let Some(cycle) = dfs(node, &remaining, adj, &mut state, &mut stack)
        {
            return cycle;
        }
    }

    remaining
        .into_iter()
        .map(|n| n.display_name().to_owned())
        .collect()
}
