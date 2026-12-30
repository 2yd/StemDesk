use std::collections::BTreeMap;
use std::path::Path;

use stemdesk_engine::cache::{
    CacheStore, ClapLatencyMeta, ENGINE_CACHE_VERSION, HashWriter, LayerBEntry,
    compute_clap_latency_key, compute_source_key, hash_file_bytes,
};
use stemdesk_engine::clap_bridge::{
    open_and_activate_clap, process_clap_fx, render_clap_instrument,
};
use stemdesk_engine::dag::compile_dag;
use stemdesk_engine::executor::BatchReuse;
use stemdesk_engine::pdc::{
    NodeLatencies, fx_spec_latency_samples, solve_pdc_with_sr, source_spec_latency_samples,
};
use stemdesk_engine::range::compute_render_window;
use stemdesk_engine::render::{render_project, render_with_reuse};
use stemdesk_schema::{
    BarRange, CanonicalNoteEvent, CanonicalPreset, CanonicalSource, NodeId, Param,
    ProcessorTelemetry, RenderOptions, StereoBuffer, TempoMap, TimeSig, compile_project,
    parse_project,
};

#[test]
fn test_dag_nested_buses_sends_and_muted_sidechain_key() {
    let json = r#"{
        "format": 2,
        "bpm": 120,
        "bars": 4,
        "tracks": {
            "Kick": {
                "stack": {"voices": [[0, 0.5, 0]], "harmonics": [1]},
                "notes": [[0, 0.5, 36, 1.0]],
                "mute": true,
                "output": "Drums"
            },
            "Bass": {
                "stack": {"voices": [[0, 0.4, 0]], "harmonics": [1]},
                "notes": [[0, 4.0, 36, 0.9]],
                "output": "SubBus",
                "sends": {
                    "Verb": {"gain": -6, "tap": "pre_fader"}
                },
                "fx": [
                    {"id": "duck_kick", "type": "duck", "sidechain": {"source": "Kick", "tap": "dry"}}
                ]
            }
        },
        "buses": {
            "Drums": {"output": "master"},
            "SubBus": {"output": "MixBus"},
            "Verb": {"output": "MixBus"},
            "MixBus": {"output": "master"}
        }
    }"#;

    let doc = parse_project(json).unwrap();
    let ir = compile_project(&doc, Path::new("."), None).unwrap();
    let dag = compile_dag(&ir, Some(&["Bass".to_owned()])).unwrap();

    // Bass is audible; Kick is muted & not soloed, yet activated ONLY for Dry sidechain tap!
    assert!(dag.audible_nodes.contains(&NodeId::Track("Bass".into())));
    assert!(!dag.audible_nodes.contains(&NodeId::Track("Kick".into())));
    assert!(dag.needs_dry(&NodeId::Track("Kick".into())));
    assert!(!dag.needs_fx_chain(&NodeId::Track("Kick".into())));
    assert!(dag.needs_prefader(&NodeId::Track("Bass".into())));
    assert!(dag.needs_postfader(&NodeId::Track("Bass".into())));

    // Topological ordering: Kick before Bass; Bass before SubBus & Verb; SubBus & Verb before MixBus; MixBus before Master
    let pos = |n: &NodeId| dag.topo_order.iter().position(|x| x == n).unwrap();
    assert!(pos(&NodeId::Track("Kick".into())) < pos(&NodeId::Track("Bass".into())));
    assert!(pos(&NodeId::Track("Bass".into())) < pos(&NodeId::Bus("SubBus".into())));
    assert!(pos(&NodeId::Track("Bass".into())) < pos(&NodeId::Bus("Verb".into())));
    assert!(pos(&NodeId::Bus("SubBus".into())) < pos(&NodeId::Bus("MixBus".into())));
    assert!(pos(&NodeId::Bus("Verb".into())) < pos(&NodeId::Bus("MixBus".into())));
    assert!(pos(&NodeId::Bus("MixBus".into())) < pos(&NodeId::Master));
}

#[test]
fn test_pdc_parallel_paths_sends_empty_bus_and_both_sidechain_cases() {
    // Topology:
    // - TrackA (src=0, fx=[240]) -> BusA (fx=[64]) -> Master
    // - TrackB (src=10, fx=[0, sc_from=BusA(post_fader), lat=16]) -> Master
    //   Case 2: BusA arrives at 304 > TrackB cur(10) -> pre_slot_delay = 294!
    //   TrackB postfader = 304 + 16 = 320.
    // - EmptyBus (0 inputs, fx=[0]) -> Master: D_dry(EmptyBus) = 0 (#9 #3d)
    // - Master receives BusA (304), TrackB (320), EmptyBus (0):
    //   D_dry(Master) = 320; edge comps: BusA=16, TrackB=0, EmptyBus=320!
    let json = r#"{
        "format": 2,
        "bpm": 120,
        "bars": 2,
        "tracks": {
            "TrackA": {
                "stack": {"voices": [[0, 0.3, 0]], "harmonics": [1]},
                "notes": [[0, 1, 60, 0.8]],
                "output": "BusA",
                "fx": [{"id": "lim_a", "type": "limit"}]
            },
            "TrackB": {
                "stack": {"voices": [[0, 0.3, 0]], "harmonics": [1]},
                "notes": [[0, 1, 64, 0.8]],
                "output": "master",
                "fx": [
                    {"id": "eq_b", "type": "hp", "hz": 80},
                    {"id": "duck_b", "type": "duck", "sidechain": {"source": "BusA", "tap": "post_fader"}}
                ]
            }
        },
        "buses": {
            "BusA": {"output": "master", "fx": [{"id": "sat_bus", "type": "saturate"}]},
            "EmptyBus": {"output": "master"}
        }
    }"#;

    let doc = parse_project(json).unwrap();
    let ir = compile_project(&doc, Path::new("."), None).unwrap();
    let dag = compile_dag(&ir, None).unwrap();

    let mut lats = NodeLatencies::default();
    lats.source_latency
        .insert(NodeId::Track("TrackA".into()), 0);
    lats.source_latency
        .insert(NodeId::Track("TrackB".into()), 10);
    lats.fx_latencies
        .insert(NodeId::Track("TrackA".into()), vec![240]);
    lats.fx_latencies
        .insert(NodeId::Bus("BusA".into()), vec![64]);
    lats.fx_latencies
        .insert(NodeId::Track("TrackB".into()), vec![0, 16]);
    lats.fx_latencies
        .insert(NodeId::Bus("EmptyBus".into()), vec![]);
    lats.fx_latencies.insert(NodeId::Master, vec![]);

    let pdc = solve_pdc_with_sr(&dag, &lats, 48_000);

    assert_eq!(pdc.node_plan(&NodeId::Bus("EmptyBus".into())).dry_delay, 0);
    assert_eq!(
        pdc.node_plan(&NodeId::Bus("BusA".into())).postfader_delay,
        304
    );

    let tb = pdc.node_plan(&NodeId::Track("TrackB".into()));
    assert_eq!(tb.slots[1].pre_slot_delay, 294);
    assert_eq!(tb.slots[1].sidechain_delay, 0);
    assert_eq!(tb.slots[1].input_cumulative_delay, 304);
    assert_eq!(tb.postfader_delay, 320);

    assert_eq!(pdc.total_samples, 320);
    assert_eq!(pdc.node_plan(&NodeId::Master).dry_delay, 320);

    // Every edge into Master satisfies tap_delay(from) + comp(edge) == D_dry(Master)
    for (idx, edge) in dag.incoming_audio_edges(&NodeId::Master) {
        let arr = pdc.tap_delay(&edge.from, edge.from_tap) + pdc.audio_edge_delays[idx];
        assert_eq!(arr, 320, "misaligned edge from {:?}", edge.from);
    }
}

#[test]
fn test_range_preroll_honors_overlapping_notes_and_rejects_loop() {
    let json = r#"{
        "format": 2,
        "bpm": 120,
        "bars": 8,
        "tracks": {
            "Pad": {
                "stack": {"voices": [[0, 0.3, 0]], "harmonics": [1], "release": 100},
                "notes": [[8.0, 12.0, 60, 0.8]]
            }
        }
    }"#;
    let doc = parse_project(json).unwrap();
    let ir = compile_project(&doc, Path::new("."), None).unwrap();
    let dag = compile_dag(&ir, None).unwrap();

    // Bar 5 starts at beat 16.0; Pad note starts at beat 8.0 (bar 3) and lasts until beat 20.0 (bar 6).
    // Even with explicit preroll_bars = Some(1), preroll_notes MUST reach back to bar 3 (beat 8.0)!
    let mut opts = RenderOptions::new("/tmp/unused".into());
    opts.bar_range = Some(BarRange {
        start_bar: 5,
        end_bar: 7,
    });
    opts.preroll_bars = Some(1);

    let win = compute_render_window(&ir, &dag, &opts, &BTreeMap::new()).unwrap();
    assert_eq!(win.render_start, ir.tempo_map.bar_to_frame(5, 48_000));
    assert_eq!(win.sim_start, ir.tempo_map.bar_to_frame(3, 48_000));
    assert_eq!(win.preroll_frames, win.render_start - win.sim_start);

    // --bars + --loop rejected
    opts.loop_render = true;
    assert!(compute_render_window(&ir, &dag, &opts, &BTreeMap::new()).is_err());
}

#[test]
fn test_blake3_cache_layer_a_layer_b_prefader_upgrade_and_asset_invalidation() {
    let tmp = tempfile::tempdir().unwrap();
    let cache = CacheStore::new(tmp.path().join(".stemdesk-cache"), true);

    // 1. Canonical -0.0 == 0.0
    let mut h1 = HashWriter::new();
    h1.f64(0.0);
    let mut h2 = HashWriter::new();
    h2.f64(-0.0);
    assert_eq!(h1.finalize(), h2.finalize());

    // 2. Direct asset byte hashing detects in-place edit even at identical byte size
    let asset_path = tmp.path().join("sample.bin");
    std::fs::write(&asset_path, b"ABCD1234").unwrap();
    let ha = hash_file_bytes(&asset_path).unwrap();
    std::fs::write(&asset_path, b"ABCE1234").unwrap();
    let hb = hash_file_bytes(&asset_path).unwrap();
    assert_ne!(ha, hb);

    // 3. Layer A bit-exact f64 round-trip
    let buf_a = StereoBuffer::from_vecs(vec![0.123456789012345, -0.5], vec![0.25, -0.75], 48_000);
    let key_a = blake3::hash(b"test_layer_a");
    cache.store_layer_a(&key_a, &buf_a, 16);
    let loaded_a = cache.load_layer_a(&key_a, 2, 48_000).expect("Layer A hit");
    assert_eq!(loaded_a, buf_a);

    // 4. Layer B PreFader upgrade soundness (#9 #3)
    let key_b = blake3::hash(b"test_layer_b");
    let entry_no_pre = LayerBEntry {
        post_fader: buf_a.clone(),
        pre_fader: None,
        telemetry: vec![ProcessorTelemetry {
            fx_id: "comp".into(),
            fx_type: "compress".into(),
            max_gr_db: Some(3.5),
            ..ProcessorTelemetry::default()
        }],
    };
    cache.store_layer_b(&key_b, &entry_no_pre);
    // Hit when PreFader not needed
    let hit1 = cache
        .load_layer_b(&key_b, 2, 48_000, false)
        .expect("hit without prefader");
    assert!(hit1.pre_fader.is_none());
    // Miss when PreFader IS needed!
    assert!(cache.load_layer_b(&key_b, 2, 48_000, true).is_none());

    // Atomic upgrade with PreFader populated -> now hits with both buffers!
    let pre_buf = StereoBuffer::from_vecs(vec![0.9, -0.8], vec![0.7, -0.6], 48_000);
    let entry_with_pre = LayerBEntry {
        post_fader: buf_a.clone(),
        pre_fader: Some(pre_buf.clone()),
        telemetry: entry_no_pre.telemetry.clone(),
    };
    cache.store_layer_b(&key_b, &entry_with_pre);
    let hit2 = cache
        .load_layer_b(&key_b, 2, 48_000, true)
        .expect("hit after upgrade");
    assert_eq!(hit2.pre_fader.as_ref().unwrap(), &pre_buf);
    assert_eq!(hit2.post_fader, buf_a);

    // 5. CLAP latency cache round-trip
    let lat_key = blake3::hash(b"test_lat");
    cache.store_clap_latency(
        &lat_key,
        ClapLatencyMeta {
            latency_samples: 128,
            tail_samples: Some(96_000),
        },
    );
    let loaded_lat = cache.load_clap_latency(&lat_key).unwrap();
    assert_eq!(loaded_lat.latency_samples, 128);
    assert_eq!(loaded_lat.tail_samples, Some(96_000));

    // 6. Source key reflects source spec cleanly
    let json = r#"{
        "format": 2, "bpm": 120, "bars": 2,
        "tracks": {"T": {"stack": {"voices": [[0, 0.2, 0]], "harmonics": [1]}, "notes": [[0, 1, 60, 0.8]]}}
    }"#;
    let ir = compile_project(&parse_project(json).unwrap(), Path::new("."), None).unwrap();
    let k1 = compute_source_key(
        &ir,
        128,
        0,
        ir.total_frames,
        0,
        &ir.tracks["T"].source,
        None,
    )
    .unwrap();
    let k2 = compute_source_key(
        &ir,
        128,
        0,
        ir.total_frames,
        16,
        &ir.tracks["T"].source,
        None,
    )
    .unwrap();
    assert_ne!(k1, k2);
}

#[test]
fn test_clap_bridge_live_surge_instrument_and_effects() {
    let surge_path = Path::new("/usr/lib/clap/Surge XT.clap");
    let fx_path = Path::new("/usr/lib/clap/Surge XT Effects.clap");
    let fxp_path =
        Path::new("/usr/share/surge-xt/patches_3rdparty/Kyurumi/Leads/Road To Ascend.fxp");
    if !surge_path.exists() || !fx_path.exists() || !fxp_path.exists() {
        eprintln!("Skipping live CLAP bridge test (Surge XT not present)");
        return;
    }

    let sr = 48_000u32;
    let block_size = 128usize;
    let tempo = TempoMap::constant(120.0, TimeSig::default()).unwrap();

    // 1. Instrument via clap_bridge
    let preset = CanonicalPreset::SurgeFxp {
        path: fxp_path.to_path_buf(),
        macros: BTreeMap::from([("Reverb".into(), 0.2)]),
    };
    let mut act = open_and_activate_clap(
        surge_path,
        "org.surge-synth-team.surge-xt",
        &preset,
        &BTreeMap::new(),
        sr,
        block_size,
    )
    .unwrap();
    let notes = vec![CanonicalNoteEvent {
        beat: 0.0,
        duration_beats: 1.0,
        key: 60,
        velocity: 0.9,
        pitch_offset_cents: 0.0,
        pan: 0.0,
        channel: 0,
        slide: false,
        bend: None,
    }];
    let mut rendered = render_clap_instrument(
        &mut act.processor,
        &mut act.automated_params,
        &notes,
        0,
        24_000,
        sr,
        &tempo,
    )
    .unwrap();
    act.main_handle.deactivate(act.processor);
    assert!(rendered.is_all_finite());
    let inst_peak = rendered.left.iter().map(|v| v.abs()).fold(0.0f64, f64::max);
    assert!(inst_peak > 0.05);

    // 2. Effect via clap_bridge (Reverb 1, wet=0.5, sub-window telemetry [4000..20000))
    let fx_params = BTreeMap::from([("FX Type".to_owned(), Param::scalar(0.05))]);
    let mut act_fx = open_and_activate_clap(
        fx_path,
        "org.surge-synth-team.surge-xt-fx",
        &CanonicalPreset::Default,
        &fx_params,
        sr,
        block_size,
    )
    .unwrap();
    let tele = process_clap_fx(
        &mut act_fx.processor,
        &mut act_fx.automated_params,
        "surge_verb",
        &Param::scalar(0.5),
        &mut rendered,
        None,
        0,
        0,
        4_000,
        20_000,
        sr,
        &tempo,
    )
    .unwrap();
    act_fx.main_handle.deactivate(act_fx.processor);

    assert!(rendered.is_all_finite());
    assert_eq!(tele.fx_id, "surge_verb");
    assert_eq!(tele.fx_type, "clap");
    assert!(!tele.bypassed);
    assert!(tele.input_rms_dbfs.unwrap() > -60.0);
    assert!(tele.output_rms_dbfs.unwrap() > -60.0);

    // Suppress unused import warning on CanonicalSource
    let _ = std::mem::size_of::<CanonicalSource>();
}

#[test]
fn budget_limits_writes_and_retains_recent_hits() {
    use stemdesk_engine::cache::maintenance::{prune, stats};
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let store = CacheStore::with_budget(root.into(), true, Some(2));
    let buf = StereoBuffer::zeros(42000, 48000);
    let keys = ["first", "second", "third", "overflow"].map(|s| blake3::hash(s.as_bytes()));
    for key in &keys {
        store.store_layer_a(key, &buf, 0)
    }
    assert_eq!(stats(root).unwrap().total.files, 3);
    let hex = keys[0].to_hex();
    let path = root
        .join(format!("v{ENGINE_CACHE_VERSION}/a"))
        .join(&hex[..2])
        .join(format!("{hex}.sdcache"));
    std::fs::File::open(path)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH)
        .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(25));
    assert!(store.load_layer_a(&keys[0], 42000, 48000).is_some());
    assert_eq!(prune(root, 1, true).unwrap().selected.files, 2);
    assert!(store.load_layer_a(&keys[0], 42000, 48000).is_some());
    assert!(store.load_layer_a(&keys[2], 42000, 48000).is_none());
}

#[cfg(unix)]
#[test]
fn pruning_ignores_links_to_another_cache() {
    use stemdesk_engine::cache::maintenance::{prune, stats};
    let outside = tempfile::tempdir().unwrap();
    let store = CacheStore::new(outside.path().into(), true);
    store.store_layer_a(
        &blake3::hash(b"linked"),
        &StereoBuffer::zeros(128, 48000),
        0,
    );
    let root = tempfile::tempdir().unwrap();
    let vdir = format!("v{ENGINE_CACHE_VERSION}");
    std::os::unix::fs::symlink(outside.path().join(&vdir), root.path().join(&vdir)).unwrap();
    assert_eq!(prune(root.path(), 0, true).unwrap().selected.files, 0);
    assert_eq!(stats(outside.path()).unwrap().total.files, 1);
}

#[test]
fn test_clap_latency_key_changes_when_params_change() {
    let tmp = tempfile::tempdir().unwrap();
    let fake_bin = tmp.path().join("fake.clap");
    std::fs::write(&fake_bin, b"fake-clap-binary").unwrap();

    let mut p1 = BTreeMap::new();
    p1.insert("Oversampling".to_owned(), Param::scalar(0.0));
    let mut p2 = BTreeMap::new();
    p2.insert("Oversampling".to_owned(), Param::scalar(1.0));

    let k1 = compute_clap_latency_key(
        &fake_bin,
        "org.example.fx",
        &CanonicalPreset::Default,
        &p1,
        48_000,
        128,
    )
    .unwrap();
    let k2 = compute_clap_latency_key(
        &fake_bin,
        "org.example.fx",
        &CanonicalPreset::Default,
        &p2,
        48_000,
        128,
    )
    .unwrap();
    assert_ne!(k1, k2, "CLAP latency cache key must include params");
}

#[test]
fn test_cache_rejects_oversize_tele_len_and_non_finite_pcm() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join(".cache");
    let store = CacheStore::new(root.clone(), true);

    // 1. Non-finite Layer A PCM rejected on load
    let key_a = blake3::hash(b"nan_layer_a");
    let nan_buf = StereoBuffer::from_vecs(vec![0.5, f64::NAN], vec![0.1, 0.2], 48_000);
    store.store_layer_a(&key_a, &nan_buf, 0);
    assert!(
        store.load_layer_a(&key_a, 2, 48_000).is_none(),
        "load_layer_a must reject non-finite cached audio"
    );

    // 2. Non-finite Layer B PCM rejected on load
    let key_b = blake3::hash(b"nan_layer_b");
    let entry = LayerBEntry {
        post_fader: StereoBuffer::from_vecs(vec![f64::INFINITY, 0.0], vec![0.0, 0.0], 48_000),
        pre_fader: None,
        telemetry: Vec::new(),
    };
    store.store_layer_b(&key_b, &entry);
    assert!(
        store.load_layer_b(&key_b, 2, 48_000, false).is_none(),
        "load_layer_b must reject non-finite cached audio"
    );

    // 3. Corrupted Layer B header with tele_len = u32::MAX cleanly returns None (no OOM)
    let key_corrupt = blake3::hash(b"corrupt_tele_len");
    let hex = key_corrupt.to_hex();
    let path = root
        .join(format!("v{ENGINE_CACHE_VERSION}/b"))
        .join(&hex[..2])
        .join(format!("{hex}.sdcache"));
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut raw = Vec::new();
    raw.extend_from_slice(b"SDCB");
    raw.extend_from_slice(&ENGINE_CACHE_VERSION.to_le_bytes());
    raw.extend_from_slice(&48_000u32.to_le_bytes());
    raw.extend_from_slice(&[0u8; 4]); // flags
    raw.extend_from_slice(&2u64.to_le_bytes()); // frames
    raw.extend_from_slice(&u32::MAX.to_le_bytes()); // absurd tele_len
    std::fs::write(&path, &raw).unwrap();
    assert!(store.load_layer_b(&key_corrupt, 2, 48_000, false).is_none());
}

#[test]
fn test_solo_prunes_unrelated_buses_and_preserves_bus_sidechain() {
    let json = r#"{
        "format": 2,
        "bpm": 120,
        "bars": 2,
        "tracks": {
            "Kick": {
                "stack": {"voices": [[0, 0.8, 0]], "harmonics": [1]},
                "notes": [[0, 0.25, 36, 1.0], [1, 0.25, 36, 1.0]],
                "output": "DrumBus"
            },
            "Pad": {
                "stack": {"voices": [[0, 0.4, 0]], "harmonics": [1]},
                "notes": [[0, 4.0, 60, 0.8]],
                "output": "VerbBus"
            },
            "Bass": {
                "stack": {"voices": [[0, 0.5, 0]], "harmonics": [1]},
                "notes": [[0, 4.0, 36, 0.9]],
                "output": "master",
                "fx": [
                    {"id": "duck_drums", "type": "duck", "sidechain": {"source": "DrumBus", "tap": "post_fader"}}
                ]
            }
        },
        "buses": {
            "DrumBus": {"output": "master"},
            "VerbBus": {"output": "master"}
        }
    }"#;

    let doc = parse_project(json).unwrap();
    let ir = compile_project(&doc, Path::new("."), None).unwrap();
    let dag = compile_dag(&ir, Some(&["Bass".to_owned()])).unwrap();

    // Unrelated VerbBus must be completely pruned under --solo Bass
    assert!(!dag.audible_nodes.contains(&NodeId::Bus("VerbBus".into())));
    assert!(!dag.active_buses.contains(&"VerbBus".to_owned()));
    assert!(!dag.topo_order.contains(&NodeId::Bus("VerbBus".into())));

    // DrumBus is NOT audible (not routed to master), yet pulled in with Kick -> DrumBus for sidechain!
    assert!(!dag.audible_nodes.contains(&NodeId::Bus("DrumBus".into())));
    assert!(dag.needs_postfader(&NodeId::Bus("DrumBus".into())));
    assert!(dag.needs_postfader(&NodeId::Track("Kick".into())));
    assert!(
        dag.audio_edges.iter().any(
            |e| e.from == NodeId::Track("Kick".into()) && e.to == NodeId::Bus("DrumBus".into())
        )
    );
    assert!(
        !dag.audio_edges
            .iter()
            .any(|e| e.from == NodeId::Bus("DrumBus".into()) && e.to == NodeId::Master)
    );
}

#[test]
fn test_muted_bus_dry_sidechain_invalidates_cache_on_upstream_edit() {
    let tmp = tempfile::tempdir().unwrap();
    let cache_dir = tmp.path().join(".cache");
    let proj_path = tmp.path().join("sc_bus.json");

    let make_json = |kick_gain: f64| {
        format!(
            r#"{{
                "format": 2,
                "bpm": 120,
                "bars": 1,
                "tracks": {{
                    "Kick": {{
                        "gain": {kick_gain},
                        "stack": {{"voices": [[0, 0.9, 0]], "harmonics": [1], "release": 30}},
                        "notes": [[0, 0.5, 36, 1.0], [1, 0.5, 36, 1.0], [2, 0.5, 36, 1.0], [3, 0.5, 36, 1.0]],
                        "output": "ScBus"
                    }},
                    "Bass": {{
                        "stack": {{"voices": [[0, 0.5, 0]], "harmonics": [1]}},
                        "notes": [[0, 4.0, 48, 0.9]],
                        "output": "master",
                        "fx": [
                            {{"id": "duck_sc", "type": "duck", "sidechain": {{"source": "ScBus", "tap": "dry"}}, "threshold": -30, "ratio": 10, "depth": 24}}
                        ]
                    }}
                }},
                "buses": {{
                    "ScBus": {{"mute": true, "output": "master"}}
                }}
            }}"#
        )
    };

    // 1. Cold render with loud Kick (-0 dB) feeding muted ScBus tapped Dry
    let j1 = make_json(0.0);
    std::fs::write(&proj_path, &j1).unwrap();
    let d1 = parse_project(&j1).unwrap();
    let ir1 = compile_project(&d1, tmp.path(), None).unwrap();
    let mut o1 = RenderOptions::new(tmp.path().join("t1"));
    o1.cache_dir = Some(cache_dir.clone());
    let r1 = render_project(&proj_path, &d1, &ir1, &o1).unwrap();
    let gr1 = r1.fx_telemetry["Bass"][0].max_gr_db.unwrap_or(0.0);
    assert!(
        gr1 > 6.0,
        "expected strong ducking from ScBus dry tap, got {gr1}"
    );

    // 2. Drop Kick gain to -60 dB: muted ScBus dry_key MUST change and invalidate Bass cache!
    let j2 = make_json(-60.0);
    std::fs::write(&proj_path, &j2).unwrap();
    let d2 = parse_project(&j2).unwrap();
    let ir2 = compile_project(&d2, tmp.path(), None).unwrap();
    let mut o2 = RenderOptions::new(tmp.path().join("t2"));
    o2.cache_dir = Some(cache_dir);
    let r2 = render_project(&proj_path, &d2, &ir2, &o2).unwrap();
    let gr2 = r2.fx_telemetry["Bass"][0].max_gr_db.unwrap_or(0.0);
    assert!(
        gr2 < 0.5,
        "Bass cache must invalidate when upstream Kick feeding muted ScBus changes (got gr={gr2}, cache={:?})",
        r2.cache
    );
}

#[test]
fn test_range_preroll_stateless_fx_and_long_modular_release() {
    let tmp = tempfile::tempdir().unwrap();
    let wav = tmp.path().join("stem.wav");
    stemdesk_dsp::io::write_wav_f32(&wav, &StereoBuffer::zeros(96_000, 48_000)).unwrap();

    // 1. AudioClips with only stateless FX (gain + width) -> zero preroll on --bars 2..3
    let json_stateless = r#"{
        "format": 2, "bpm": 120, "bars": 4,
        "tracks": {
            "Stem": {
                "file": "stem.wav",
                "fx": [{"type": "gain", "db": -3}]
            }
        },
        "master": {"fx": [{"type": "width", "amount": 1.1}]}
    }"#;
    let ir_s = compile_project(&parse_project(json_stateless).unwrap(), tmp.path(), None).unwrap();
    let dag_s = compile_dag(&ir_s, None).unwrap();
    let mut opts = RenderOptions::new(tmp.path().join("unused"));
    opts.bar_range = Some(BarRange {
        start_bar: 2,
        end_bar: 3,
    });
    let win_s = compute_render_window(&ir_s, &dag_s, &opts, &BTreeMap::new()).unwrap();
    assert_eq!(
        win_s.preroll_frames, 0,
        "stateless FX must not rewind seekable AudioClips"
    );

    // 2. Modular track with 3000ms ADSR release triggered at beat 1.0 (1.5s before bar 2 at 120 BPM)
    let json_long_rel = r#"{
        "format": 2, "bpm": 120, "bars": 4,
        "tracks": {
            "Pad": {
                "notes": [[1.0, 0.25, 60, 0.9]],
                "modular": {
                    "nodes": {
                        "p": {"type": "pitch"},
                        "osc": {"type": "osc", "wave": "sine", "freq": "p"},
                        "env": {"type": "adsr", "attack_ms": 5, "decay_ms": 50, "sustain": 0.8, "release_ms": 3000},
                        "out": {"type": "math", "op": "mul", "a": "osc", "b": "env"}
                    },
                    "output": "out"
                }
            }
        }
    }"#;
    let ir_m = compile_project(&parse_project(json_long_rel).unwrap(), tmp.path(), None).unwrap();
    let dag_m = compile_dag(&ir_m, None).unwrap();
    let win_m = compute_render_window(&ir_m, &dag_m, &opts, &BTreeMap::new()).unwrap();
    assert!(
        win_m.sim_start <= ir_m.tempo_map.beat_to_frame(1.0, 48_000),
        "long Modular ADSR release tail must be honored in preroll (sim_start={})",
        win_m.sim_start
    );
}

#[test]
fn test_spec_latency_samples_matches_builtin_dsp_processors_and_sources() {
    let json = r#"{
        "format": 2, "bpm": 120, "bars": 1,
        "tracks": {
            "Mod": {
                "notes": [[0, 1, 60, 0.8]],
                "modular": {
                    "nodes": {
                        "p": {"type": "pitch"},
                        "o": {"type": "osc", "wave": "saw", "freq": "p"},
                        "sat": {"type": "saturate", "input": "o", "oversample": 4},
                        "sd": {"type": "split_drive", "input": "sat", "drive": [1, 1, 1], "oversample": 2},
                        "fs": {"type": "formant_sweep", "input": "sd", "mode": "stft", "fft_size": 512, "hop_size": 128, "bands": [{"hz": 600}]}
                    },
                    "output": "fs"
                },
                "fx": [
                    {"type": "image", "hz": 200, "phase": "linear"},
                    {"type": "image", "hz": 200, "phase": "zero_latency"},
                    {"type": "saturate", "oversample": 1},
                    {"type": "saturate", "oversample": 2},
                    {"type": "saturate", "oversample": 4},
                    {"type": "multiband_drive", "oversample": 2},
                    {"type": "clipper", "oversample": 4},
                    {"type": "compress", "lookahead_ms": 3.5},
                    {"type": "limit", "lookahead_ms": 5.0, "true_peak": true},
                    {"type": "limit", "lookahead_ms": 0.5, "true_peak": false},
                    {"type": "room", "mode": "fdn"},
                    {"type": "ott"},
                    {"type": "diffuser"}
                ]
            },
            "Fm2x": {
                "notes": [[0, 1, 60, 0.8]],
                "modular": {
                    "nodes": {
                        "p": {"type": "pitch"},
                        "fm": {"type": "fm_osc", "freq": "p", "index": 2.0, "oversample": 2}
                    },
                    "output": "fm"
                }
            },
            "Fm4x": {
                "notes": [[0, 1, 60, 0.8]],
                "modular": {
                    "nodes": {
                        "p": {"type": "pitch"},
                        "fm": {"type": "fm_osc", "freq": "p", "index": 2.0, "oversample": 4}
                    },
                    "output": "fm"
                }
            },
            "Drums": {
                "notes": [[0, 0.5, 36, 1.0]],
                "drum_rack": {
                    "pads": [
                        {
                            "name": "kick",
                            "key": 36,
                            "modular": {
                                "nodes": {
                                    "p": {"type": "pitch"},
                                    "o": {"type": "osc", "wave": "sine", "freq": "p"},
                                    "sat": {"type": "saturate", "input": "o", "oversample": 2}
                                },
                                "output": "sat"
                            }
                        }
                    ]
                }
            }
        }
    }"#;
    let ir = compile_project(&parse_project(json).unwrap(), Path::new("."), None).unwrap();
    let assets = stemdesk_dsp::inst::AssetBank::new();
    let sr = ir.sample_rate;

    for track in ir.tracks.values() {
        let built = stemdesk_dsp::inst::build_source(&track.source, sr, 128, &assets).unwrap();
        assert_eq!(
            source_spec_latency_samples(&track.source),
            built.latency_samples(),
            "source_spec_latency_samples mismatch on track {}",
            track.id
        );
        for fx in &track.fx {
            let proc = stemdesk_dsp::fx::build_processor(fx, sr, 128, &assets).unwrap();
            assert_eq!(
                fx_spec_latency_samples(fx, sr),
                proc.latency_samples(),
                "fx_spec_latency_samples mismatch on fx {} ({})",
                fx.id,
                fx.fx_type
            );
        }
    }
    // Verify FmOsc downsample-only latency constants (coordinated with stemdesk-dsp Phase 1)
    assert_eq!(stemdesk_engine::pdc::fm_osc_latency_samples(1), 0);
    assert_eq!(stemdesk_engine::pdc::fm_osc_latency_samples(2), 7);
    assert_eq!(stemdesk_engine::pdc::fm_osc_latency_samples(4), 11);
}

#[test]
fn test_batch_reuse_retains_layer_a_across_fx_sweeps() {
    let tmp = tempfile::tempdir().unwrap();
    let proj_path = tmp.path().join("sweep.json");
    let cache_dir = tmp.path().join(".cache");
    let make_json = |fx_db: f64| {
        format!(
            r#"{{
                "format": 2, "bpm": 120, "bars": 1,
                "tracks": {{
                    "Lead": {{
                        "stack": {{"voices": [[0, 0.4, 0]], "harmonics": [1, 0.5]}},
                        "notes": [[0, 2, 60, 0.9]],
                        "fx": [{{"id": "trim", "type": "gain", "db": {fx_db}}}]
                    }}
                }}
            }}"#
        )
    };

    let mut reuse = BatchReuse::new(64 << 20);

    let j1 = make_json(0.0);
    std::fs::write(&proj_path, &j1).unwrap();
    let d1 = parse_project(&j1).unwrap();
    let ir1 = compile_project(&d1, tmp.path(), None).unwrap();
    let mut o1 = RenderOptions::new(tmp.path().join("v1"));
    o1.cache_dir = Some(cache_dir.clone());
    let r1 = render_with_reuse(&proj_path, &d1, &ir1, &o1, &mut reuse).unwrap();
    assert_eq!(r1.cache.source_misses, 1);

    // Wipe disk Layer A directory completely; BatchReuse must still serve Layer A from RAM!
    let layer_a_dir = cache_dir.join(format!("v{ENGINE_CACHE_VERSION}/a"));
    if layer_a_dir.exists() {
        std::fs::remove_dir_all(&layer_a_dir).unwrap();
    }

    let j2 = make_json(-3.0);
    std::fs::write(&proj_path, &j2).unwrap();
    let d2 = parse_project(&j2).unwrap();
    let ir2 = compile_project(&d2, tmp.path(), None).unwrap();
    let mut o2 = RenderOptions::new(tmp.path().join("v2"));
    o2.cache_dir = Some(cache_dir);
    let r2 = render_with_reuse(&proj_path, &d2, &ir2, &o2, &mut reuse).unwrap();
    assert_eq!(
        r2.cache.source_hits, 1,
        "expected Layer A hit from in-memory BatchReuse after FX-only change, got {:?}",
        r2.cache
    );
    assert_eq!(r2.cache.source_misses, 0);
}

#[test]
fn test_phase2_container_and_dynamic_eq_spec_latency_and_preroll() {
    let json = r#"{
        "format": 2, "bpm": 120, "bars": 4,
        "tracks": {
            "Kick": {
                "stack": {"voices": [[0, 0.8, 0]], "harmonics": [1]},
                "notes": [[0, 0.25, 36, 1.0]],
                "output": "none"
            },
            "Lead": {
                "stack": {"voices": [[0, 0.4, 0]], "harmonics": [1]},
                "notes": [[0, 8, 60, 0.9]],
                "fx": [
                    {"id": "eq1", "type": "eq", "oversample": 1, "bands": [{"mode": "bell", "hz": 1000, "db": 2}]},
                    {"id": "eq2", "type": "eq", "oversample": 2, "bands": [{"mode": "high_shelf", "hz": 14000, "db": 3}]},
                    {"id": "deq1", "type": "dynamic_eq", "bands": [{"hz": 200}]},
                    {"id": "deq2", "type": "dynamic_eq", "key": "Kick", "lookahead_ms": 2.0, "oversample": 2, "bands": [{"hz": 80, "release_ms": 400}]},
                    {
                        "id": "par",
                        "type": "parallel",
                        "dry_db": 0,
                        "branches": [
                            {"id": "a", "fx": [{"type": "saturate", "oversample": 2}, {"type": "saturate", "oversample": 4}]},
                            {"id": "b", "fx": [{"type": "image", "hz": 200, "phase": "linear"}]},
                            {"id": "muted_big", "mute": true, "fx": [{"type": "limit", "lookahead_ms": 20.0}]}
                        ]
                    },
                    {
                        "id": "mb",
                        "type": "multiband_split",
                        "wet": 0.5,
                        "low": {"fx": [{"type": "limit", "lookahead_ms": 5.0, "true_peak": true}]},
                        "mid": {"fx": [{"type": "saturate", "oversample": 2}]},
                        "high": {"fx": [{"type": "eq", "oversample": 2, "bands": [{"mode": "high_shelf", "hz": 12000, "db": 2}]}]}
                    },
                    {
                        "id": "ms",
                        "type": "mid_side",
                        "mid": {"fx": [{"type": "dynamic_eq", "lookahead_ms": 2.0, "oversample": 2, "bands": [{"hz": 250}]}]},
                        "side": {"fx": [{"type": "room", "seconds": 1.5}]}
                    }
                ]
            }
        }
    }"#;
    let ir = compile_project(&parse_project(json).unwrap(), Path::new("."), None).unwrap();
    let sr = ir.sample_rate;
    let fx = &ir.tracks["Lead"].fx;
    let assets = stemdesk_dsp::inst::AssetBank::new();

    assert_eq!(fx_spec_latency_samples(&fx[0], sr), 0);
    assert_eq!(fx_spec_latency_samples(&fx[1], sr), 15);
    assert_eq!(fx_spec_latency_samples(&fx[2], sr), 0);
    assert_eq!(fx_spec_latency_samples(&fx[3], sr), 96 + 15);
    assert_eq!(fx_spec_latency_samples(&fx[4], sr), 512);
    assert_eq!(fx_spec_latency_samples(&fx[5], sr), 240);
    assert_eq!(fx_spec_latency_samples(&fx[6], sr), 96 + 15);

    // Exact parity against live stemdesk-dsp processors
    for slot in fx {
        let proc = stemdesk_dsp::fx::build_processor(slot, sr, 128, &assets).unwrap();
        assert_eq!(
            fx_spec_latency_samples(slot, sr),
            proc.latency_samples(),
            "latency mismatch on slot {} ({})",
            slot.id,
            slot.fx_type
        );
    }

    // Recursive preroll picks up Room inside MidSide & DynamicEq release
    let dag = compile_dag(&ir, None).unwrap();
    let mut opts = RenderOptions::new("/tmp/unused".into());
    opts.bar_range = Some(BarRange {
        start_bar: 3,
        end_bar: 4,
    });
    opts.fast_range = true;
    let win = compute_render_window(&ir, &dag, &opts, &BTreeMap::new()).unwrap();
    assert!(
        win.preroll_frames >= (1.5 * sr as f64).round() as u64,
        "expected recursive Room(1.5s) preroll inside MidSide, got {}",
        win.preroll_frames
    );
}

#[test]
fn test_phase2_output_none_dag_and_solo_sends() {
    let json = r#"{
        "format": 2, "bpm": 120, "bars": 2,
        "tracks": {
            "GhostKick": {
                "stack": {"voices": [[0, 0.8, 0]], "harmonics": [1]},
                "notes": [[0, 0.25, 36, 1.0]],
                "output": "none"
            },
            "SendOnly": {
                "stack": {"voices": [[0, 0.5, 0]], "harmonics": [1]},
                "notes": [[0, 2, 60, 0.9]],
                "output": "none",
                "sends": {"Verb": 0.0}
            },
            "Pad": {
                "stack": {"voices": [[0, 0.4, 0]], "harmonics": [1]},
                "notes": [[0, 2, 64, 0.8]],
                "output": "OtherBus"
            }
        },
        "buses": {
            "Verb": {"output": "master"},
            "OtherBus": {"output": "master"}
        }
    }"#;
    let ir = compile_project(&parse_project(json).unwrap(), Path::new("."), None).unwrap();

    // Full DAG: GhostKick & SendOnly are audible (stems exported), neither has MainRoute to master
    let dag_full = compile_dag(&ir, None).unwrap();
    assert!(
        dag_full
            .audible_nodes
            .contains(&NodeId::Track("GhostKick".into()))
    );
    assert!(
        dag_full
            .audible_nodes
            .contains(&NodeId::Track("SendOnly".into()))
    );
    assert!(
        !dag_full
            .audio_edges
            .iter()
            .any(|e| e.from == NodeId::Track("GhostKick".into()))
    );

    // Solo SendOnly: Verb is reachable via Send edge and stays active; OtherBus is pruned
    let dag_solo = compile_dag(&ir, Some(&["SendOnly".to_owned()])).unwrap();
    assert!(dag_solo.audible_nodes.contains(&NodeId::Bus("Verb".into())));
    assert!(
        !dag_solo
            .audible_nodes
            .contains(&NodeId::Bus("OtherBus".into()))
    );
}

#[test]
fn test_phase2_container_ir_asset_hash_invalidates_cache() {
    use stemdesk_engine::cache::compute_node_key;

    let tmp = tempfile::tempdir().unwrap();
    let ir_path = tmp.path().join("hall.wav");
    stemdesk_dsp::io::write_wav_f32(&ir_path, &StereoBuffer::zeros(1024, 48_000)).unwrap();

    let json = r#"{
        "format": 2, "bpm": 120, "bars": 1,
        "tracks": {
            "T": {
                "stack": {"voices": [[0, 0.4, 0]], "harmonics": [1]},
                "notes": [[0, 1, 60, 0.8]],
                "fx": [{
                    "id": "par",
                    "type": "parallel",
                    "branches": [{
                        "id": "wet",
                        "fx": [{"type": "room", "mode": "conv", "ir_file": "hall.wav", "wet": 1.0}]
                    }]
                }]
            }
        }
    }"#;
    let ir = compile_project(&parse_project(json).unwrap(), tmp.path(), None).unwrap();
    let node = NodeId::Track("T".into());
    let pdc_plan = stemdesk_engine::pdc::NodePdcPlan::default();
    let t = &ir.tracks["T"];

    let k1 = compute_node_key(
        &ir,
        128,
        0,
        0,
        ir.total_frames,
        &node,
        &pdc_plan,
        None,
        &[],
        &[],
        &t.fx,
        &t.gain,
        &t.pan,
        &[],
    )
    .unwrap();

    // Mutate hall.wav bytes on disk -> container recursive asset hash MUST change node key
    let mut changed = StereoBuffer::zeros(1024, 48_000);
    changed.left[0] = 0.75;
    stemdesk_dsp::io::write_wav_f32(&ir_path, &changed).unwrap();

    let k2 = compute_node_key(
        &ir,
        128,
        0,
        0,
        ir.total_frames,
        &node,
        &pdc_plan,
        None,
        &[],
        &[],
        &t.fx,
        &t.gain,
        &t.pan,
        &[],
    )
    .unwrap();
    assert_ne!(
        k1, k2,
        "editing IR inside parallel container must invalidate Layer B cache key"
    );
}

#[test]
fn wide_preview_matches_stems_with_delayed_sends_and_sidechains() {
    use serde_json::json;
    use stemdesk_engine::executor::execute_dag;
    let mut project = json!({
        "format":2,"bars":1,"bpm":150,"tail":0.1,"tracks":{},
        "buses":{"Group":{"output":"master"},"Room":{"output":"master"}},
        "master":{"fx":[{"id":"lim","type":"limit","lookahead_ms":3}]}
    });
    for i in 0..24 {
        project["tracks"][format!("T{i:02}")] = json!({
            "stack":{"voices":[[0,0.2,0]],"harmonics":[1,0.25],"seed":i+1},
            "notes":[[0,0.6,48+i,0.62]],"output":"Group"
        });
    }
    let tracks = &mut project["tracks"];
    tracks["T00"]["output"] = json!("master");
    tracks["T01"]["sends"] = json!({"Room":{"gain":-12,"tap":"pre_fader"}});
    tracks["T01"]["fx"] =
        json!([{"type":"image","id":"wide","hz":200,"phase":"linear","low":0.0,"high":1.2}]);
    // T04 delays the rest of Group's ordered mix until the second level.
    tracks["T04"]["fx"] =
        json!([{"type":"duck","id":"duck","sidechain":{"source":"T01","tap":"dry"}}]);
    tracks["T19"]["fx"] =
        json!([{"type":"duck","id":"pump","sidechain":{"source":"T00","tap":"post_fader"}}]);
    let doc = parse_project(&project.to_string()).unwrap();
    let ir = compile_project(&doc, Path::new("."), None).unwrap();
    let dag = compile_dag(&ir, None).unwrap();
    assert!(dag.levels[0].len() > 16);
    let tmp = tempfile::tempdir().unwrap();
    let mut opts = RenderOptions::new(tmp.path().join("out"));
    let off = CacheStore::new(tmp.path().join("off"), false);
    let reference = execute_dag(&ir, &dag, &opts, &off).unwrap();
    assert_eq!(reference.track_stems_raw.len(), 24);
    assert!(reference.master_raw.left.iter().any(|v| v.abs() > 0.01));
    opts.preview = true;
    let cache = CacheStore::new(tmp.path().join("cache"), true);
    for (store, warm) in [(&off, false), (&cache, false), (&cache, true)] {
        let result = execute_dag(&ir, &dag, &opts, store).unwrap();
        assert_eq!(result.cache_report.node_hits > 0, warm);
        assert!(result.track_stems_raw.is_empty() && result.bus_stems_raw.is_empty());
        assert!(reference.master_raw.left == result.master_raw.left);
        assert!(reference.master_raw.right == result.master_raw.right);
    }
}
