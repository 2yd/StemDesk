use std::collections::BTreeMap;
use std::path::Path;

use stemdesk_engine::cache::{
    CacheStore, ClapLatencyMeta, HashWriter, LayerBEntry, compute_source_key, hash_file_bytes,
};
use stemdesk_engine::clap_bridge::{
    open_and_activate_clap, process_clap_fx, render_clap_instrument,
};
use stemdesk_engine::dag::compile_dag;
use stemdesk_engine::pdc::{NodeLatencies, solve_pdc_with_sr};
use stemdesk_engine::range::compute_render_window;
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
        .join("v1/a")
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
    std::os::unix::fs::symlink(outside.path().join("v1"), root.path().join("v1")).unwrap();
    assert_eq!(prune(root.path(), 0, true).unwrap().selected.files, 0);
    assert_eq!(stats(outside.path()).unwrap().total.files, 1);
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
