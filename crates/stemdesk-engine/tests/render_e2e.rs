use std::path::Path;

use stemdesk_dsp::io::read_audio;
use stemdesk_engine::{compile_and_validate, freeze_project, render_project};
use stemdesk_schema::{
    BarRange, FreezeOptions, MaskingStatus, RenderMode, RenderOptions, StereoBuffer,
};

#[test]
fn test_e2e_examples_tone_v1_render_cache_loop_and_settings_roundtrip() {
    let tmp = tempfile::tempdir().unwrap();
    let project_path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("examples")
        .join("tone.json");

    let (doc, ir) = compile_and_validate(&project_path).unwrap();
    let cache_dir = tmp.path().join(".cache");

    // 1. Cold render
    let out1 = tmp.path().join("take1");
    let mut opts1 = RenderOptions::new(out1.clone());
    opts1.cache_dir = Some(cache_dir.clone());
    let rep1 = render_project(&project_path, &doc, &ir, &opts1).unwrap();
    assert!(out1.join("mix.wav").is_file());
    assert!(out1.join("tracks/Tone.wav").is_file());
    assert!(out1.join("buses/Room.wav").is_file());
    assert!(out1.join("report.json").is_file());
    assert!(out1.join("settings.json").is_file());
    assert_eq!(rep1.cache.source_misses, 1);
    assert!(rep1.mix.true_peak_dbtp <= -0.99);
    assert!(rep1.mix.lufs_i.is_some());

    // Re-rendering to existing directory MUST fail cleanly
    assert!(render_project(&project_path, &doc, &ir, &opts1).is_err());

    // 2. Warm cached render: bit-identical mix.wav & full cache hits!
    let out2 = tmp.path().join("take2");
    let mut opts2 = RenderOptions::new(out2.clone());
    opts2.cache_dir = Some(cache_dir.clone());
    let rep2 = render_project(&project_path, &doc, &ir, &opts2).unwrap();
    assert!(
        rep2.cache.node_hits >= 2,
        "expected cached track+bus+master hits, got {:?}",
        rep2.cache
    );
    assert_eq!(
        std::fs::read(out1.join("mix.wav")).unwrap(),
        std::fs::read(out2.join("mix.wav")).unwrap(),
        "cached render must be byte-identical to cold render"
    );

    // 3. Re-open settings.json from output dir and re-render with --loop & --mix-only
    let settings_path = out1.join("settings.json");
    let (doc_s, ir_s) = compile_and_validate(&settings_path).unwrap();
    let out3 = tmp.path().join("loop_mix_only");
    let mut opts3 = RenderOptions::new(out3.clone());
    opts3.loop_render = true;
    opts3.export_stems = false;
    opts3.cache_dir = Some(cache_dir);
    let rep3 = render_project(&settings_path, &doc_s, &ir_s, &opts3).unwrap();
    assert!(rep3.loop_render);
    assert_eq!(rep3.mix.frames, ir_s.bar_frames as usize);
    assert!(!out3.join("tracks").exists());
    assert!(rep3.tracks.contains_key("Tone"));
}

#[test]
fn test_e2e_v2_pdc_alignment_sidechain_range_preroll_cache_and_freeze() {
    let tmp = tempfile::tempdir().unwrap();
    let project_path = tmp.path().join("song.json");
    let cache_dir = tmp.path().join(".cache");

    // 4-bar v2 project:
    // - Muted Kick (dry sidechain key)
    // - Pad track with 4-bar note + linear-phase FIR image (512 samples latency) -> MusicBus
    // - Lead track with 0-latency gain -> MusicBus (PDC MUST delay Lead by 512 samples!)
    // - MusicBus with pre-fader send to VerbBus (room) + Master lookahead limiter (240 samples latency)
    let json = r#"{
        "format": 2,
        "bpm": 120,
        "bars": 4,
        "tail": 0.5,
        "tracks": {
            "Kick": {
                "mute": true,
                "stack": {"voices": [[0, 0.7, 0]], "harmonics": [1], "seed": 7, "release": 50},
                "notes": [[0, 0.25, 36, 1.0], [1, 0.25, 36, 1.0], [2, 0.25, 36, 1.0], [3, 0.25, 36, 1.0],
                          [4, 0.25, 36, 1.0], [5, 0.25, 36, 1.0], [6, 0.25, 36, 1.0], [7, 0.25, 36, 1.0],
                          [8, 0.25, 36, 1.0], [9, 0.25, 36, 1.0], [10, 0.25, 36, 1.0], [11, 0.25, 36, 1.0]]
            },
            "Pad": {
                "stack": {"voices": [[0, 0.2, 0], [12, 0.12, -0.7], [-12, 0.12, 0.7]], "harmonics": [1, 0.5, 0.3], "seed": 11},
                "notes": [[0, 14.0, 57, 0.85]],
                "output": "MusicBus",
                "sends": {"VerbBus": {"gain": -12, "tap": "pre_fader"}},
                "fx": [
                    {"id": "img_lin", "type": "image", "hz": 200, "low": 0.0, "high": 1.2, "phase": "linear"},
                    {"id": "duck_k", "type": "duck", "sidechain": {"source": "Kick", "tap": "dry"}, "threshold": -30, "depth": 6}
                ]
            },
            "Lead": {
                "stack": {"voices": [[0, 0.18, 0]], "harmonics": [1, 0.35], "seed": 22},
                "notes": [[4, 2.0, 69, 0.9], [8, 2.0, 72, 0.9]],
                "output": "MusicBus",
                "fx": [
                    {"id": "trim", "type": "gain", "db": -3},
                    {"id": "bypassed_lim", "type": "limit", "bypass": true}
                ]
            }
        },
        "buses": {
            "MusicBus": {"output": "master", "fx": [{"id": "bus_comp", "type": "compress", "threshold": -18, "ratio": 3}]},
            "VerbBus": {"output": "master", "fx": [{"id": "verb", "type": "room", "seconds": 0.6, "wet": 1.0}]}
        },
        "master": {
            "fx": [{"id": "master_lim", "type": "limit", "ceiling_dbtp": -1.0, "lookahead_ms": 5.0}]
        }
    }"#;
    std::fs::write(&project_path, json).unwrap();
    let (doc, ir) = compile_and_validate(&project_path).unwrap();

    // 1. Full render -> verify PDC (512 image + 240 master limit = 752 samples), bypassed_lim = 0 lat
    let full_out = tmp.path().join("full");
    let mut opts = RenderOptions::new(full_out.clone());
    opts.cache_dir = Some(cache_dir.clone());
    let rep = render_project(&project_path, &doc, &ir, &opts).unwrap();
    assert_eq!(rep.pdc.total_samples, 512 + 240);
    assert!(
        !rep.tracks.contains_key("Kick"),
        "muted sidechain key must not appear as audible track stem"
    );
    assert!(rep.tracks.contains_key("Pad"));
    assert!(rep.tracks.contains_key("Lead"));
    assert!(rep.mix.true_peak_dbtp <= -0.95);
    let pad_tele = &rep.fx_telemetry["Pad"];
    assert!(
        pad_tele
            .iter()
            .any(|t| t.fx_id == "duck_k" && t.max_gr_db.unwrap_or(0.0) > 1.0)
    );
    let lead_tele = &rep.fx_telemetry["Lead"];
    assert!(
        lead_tele
            .iter()
            .any(|t| t.fx_id == "bypassed_lim" && t.bypassed && t.latency_samples == 0)
    );

    // 2. Range render (--bars 2..4 = bars 2 & 3) -> automatic pre-roll pulls back to beat 0 for overlapping Pad note!
    let range_out = tmp.path().join("range_2_4");
    let mut ropts = RenderOptions::new(range_out.clone());
    ropts.bar_range = Some(BarRange {
        start_bar: 2,
        end_bar: 4,
    });
    ropts.cache_dir = Some(cache_dir.clone());
    let rrep = render_project(&project_path, &doc, &ir, &ropts).unwrap();
    assert_eq!(rrep.bars, 2);
    assert_eq!(rrep.render_range.start_bar, 2);
    assert_eq!(rrep.render_range.end_bar, 4);
    assert!(rrep.render_range.preroll_frames > 0);
    assert_eq!(
        rrep.mix.per_bar.iter().map(|b| b.bar).collect::<Vec<_>>(),
        vec![2, 3]
    );
    assert!(
        rrep.mix.peak_dbfs > -40.0,
        "Pad sustaining from bar 1 must be audible in bars 2..4!"
    );

    // 3. Partial freeze (--tracks Pad) + re-render twice -> byte-identical mix!
    let freeze_dir = tmp.path().join("frozen_partial");
    let mut fopts = FreezeOptions::default_enabled();
    fopts.tracks = Some(vec!["Pad".into()]);
    fopts.cache_dir = Some(cache_dir.clone());
    let fres = freeze_project(&project_path, &doc, &ir, &freeze_dir, &fopts).unwrap();
    assert_eq!(fres.tracks, vec!["Pad".to_owned()]);
    assert!(freeze_dir.join("audio/Pad.wav").is_file());
    assert!(!freeze_dir.join("audio/Lead.wav").exists());

    let frozen_proj = freeze_dir.join("frozen.json");
    let (fdoc, fir) = compile_and_validate(&frozen_proj).unwrap();
    let fa = tmp.path().join("fa");
    let fb = tmp.path().join("fb");
    let mut oa = RenderOptions::new(fa.clone());
    oa.use_cache = false;
    let mut ob = RenderOptions::new(fb.clone());
    ob.use_cache = false;
    render_project(&frozen_proj, &fdoc, &fir, &oa).unwrap();
    render_project(&frozen_proj, &fdoc, &fir, &ob).unwrap();
    assert_eq!(
        std::fs::read(fa.join("mix.wav")).unwrap(),
        std::fs::read(fb.join("mix.wav")).unwrap(),
        "frozen project must render byte-identically"
    );
}

#[test]
fn test_e2e_real_surge_xt_and_surge_effects_project_with_cache() {
    let surge_path = Path::new("/usr/lib/clap/Surge XT.clap");
    let fx_path = Path::new("/usr/lib/clap/Surge XT Effects.clap");
    let fxp_path =
        Path::new("/usr/share/surge-xt/patches_3rdparty/Kyurumi/Leads/Road To Ascend.fxp");
    if !surge_path.exists() || !fx_path.exists() || !fxp_path.exists() {
        eprintln!("Skipping real Surge XT e2e test");
        return;
    }

    let tmp = tempfile::tempdir().unwrap();
    let project_path = tmp.path().join("surge_song.json");
    let cache_dir = tmp.path().join(".cache");

    let json = format!(
        r#"{{
            "format": 2,
            "bpm": 120,
            "bars": 1,
            "tail": 0.5,
            "tracks": {{
                "Synth": {{
                    "clap": {{
                        "plugin": "org.surge-synth-team.surge-xt",
                        "preset": {{"surge_fxp": "{}"}},
                        "macros": {{"Reverb": 0.15, "Color": 0.6}},
                        "params": {{
                            "A Filter 1 Cutoff": [[0, 0.25], [2, 0.85]]
                        }}
                    }},
                    "notes": [[0, 1.5, 60, 0.9], [2, 1.5, 67, 0.85]],
                    "fx": [
                        {{
                            "id": "surge_fx",
                            "type": "clap",
                            "plugin": "org.surge-synth-team.surge-xt-fx",
                            "params": {{"FX Type": 0.05}},
                            "wet": 0.4
                        }}
                    ]
                }}
            }},
            "master": {{
                "fx": [{{"id": "lim", "type": "limit", "ceiling_dbtp": -1.0}}]
            }}
        }}"#,
        fxp_path.display()
    );
    std::fs::write(&project_path, &json).unwrap();
    let (doc, ir) = compile_and_validate(&project_path).unwrap();

    // Cold render with Surge XT + Surge XT Effects
    let out1 = tmp.path().join("surge_take1");
    let mut o1 = RenderOptions::new(out1.clone());
    o1.cache_dir = Some(cache_dir.clone());
    let r1 = render_project(&project_path, &doc, &ir, &o1).unwrap();
    assert!(r1.mix.peak_dbfs > -30.0);
    assert!(r1.mix.true_peak_dbtp <= -0.95);
    assert_eq!(r1.cache.source_misses, 1);

    // Warm render: Surge XT is cached (bit-identical even though Surge XT oscillators are non-deterministic!)
    let out2 = tmp.path().join("surge_take2");
    let mut o2 = RenderOptions::new(out2.clone());
    o2.cache_dir = Some(cache_dir.clone());
    let r2 = render_project(&project_path, &doc, &ir, &o2).unwrap();
    assert!(r2.cache.node_hits >= 1);
    assert_eq!(
        read_audio(&out1.join("mix.wav"), 48_000).unwrap(),
        read_audio(&out2.join("mix.wav"), 48_000).unwrap()
    );

    // Tweaking ONLY master gain keeps Synth Layer A & B cached (source_hits/node_hits > 0)!
    let json_master_edit = json.replace(r#""master": {"#, r#""master": { "gain": -3.0,"#);
    std::fs::write(&project_path, &json_master_edit).unwrap();
    let (doc3, ir3) = compile_and_validate(&project_path).unwrap();
    let out3 = tmp.path().join("surge_take3");
    let mut o3 = RenderOptions::new(out3.clone());
    o3.cache_dir = Some(cache_dir);
    let r3 = render_project(&project_path, &doc3, &ir3, &o3).unwrap();
    assert!(
        r3.cache.node_hits >= 1,
        "Synth node must remain cached on master-only edit: {:?}",
        r3.cache
    );
    assert!(r3.mix.rms_dbfs < r1.mix.rms_dbfs);
}

#[test]
fn clip_seeking_respects_reverse_fades_pitch_and_cache_invalidation() {
    use stemdesk_dsp::io::write_wav_f32;
    use stemdesk_engine::cache::maintenance::stats;
    use stemdesk_schema::{OutputFormat, StereoBuffer};
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let file = root.join("project.json");
    let wav = root.join("clip.wav");
    let data: Vec<_> = (0..300000)
        .map(|i| (i as f64 * 0.014).sin() * 0.25)
        .collect();
    let mut buf = StereoBuffer::from_vecs(data.clone(), data, 48000);
    write_wav_f32(&wav, &buf).unwrap();
    let raw = r#"{"format":2,"bpm":120,"bars":2,"tracks":{"A":{"clips":[
        {"file":"clip.wav","reverse":true,"offset_sec":0.17,"pitch_semitones":2,"length_sec":3.8,"fade_out_ms":500}
    ]}}}"#;
    std::fs::write(&file, raw).unwrap();
    let (doc, ir) = compile_and_validate(&file).unwrap();
    let mut opts = RenderOptions::new(root.join("full"));
    opts.output_format = OutputFormat::F32;
    opts.preview = true;
    render_project(&file, &doc, &ir, &opts).unwrap();
    let full = read_audio(&opts.output_dir.join("mix.wav"), 48000).unwrap();
    opts.output_dir = root.join("tail");
    opts.bar_range = Some(BarRange {
        start_bar: 2,
        end_bar: 3,
    });
    let tail = render_project(&file, &doc, &ir, &opts).unwrap();
    assert_eq!(tail.render_range.preroll_frames, 0);
    let slice = read_audio(&opts.output_dir.join("mix.wav"), 48000).unwrap();
    assert_eq!(slice.left, full.left[96000..]);
    assert_eq!(stats(&root.join(".stemdesk-cache")).unwrap().dry.files, 0);
    opts.output_dir = root.join("warm");
    let warm = render_project(&file, &doc, &ir, &opts).unwrap();
    assert_eq!(warm.cache.node_hits, 2);
    buf.left.iter_mut().for_each(|v| *v *= 0.5);
    write_wav_f32(&wav, &buf).unwrap();
    opts.output_dir = root.join("changed");
    let changed = render_project(&file, &doc, &ir, &opts).unwrap();
    assert_eq!(changed.cache.node_hits, 0);
    let new = read_audio(&opts.output_dir.join("mix.wav"), 48000).unwrap();
    assert_ne!(new.left, slice.left);
}

#[test]
fn test_e2e_phase2_containers_macros_output_none_dynamic_eq_and_freeze() {
    let tmp = tempfile::tempdir().unwrap();
    let project_path = tmp.path().join("phase2.json");
    let cache_dir = tmp.path().join(".cache");

    let json = r#"{
        "format": 2,
        "bpm": 120,
        "bars": 2,
        "tail": 0.25,
        "fx_chains": {
            "warmth": {
                "params": {"drive": "sat.drive"},
                "fx": [
                    {"id": "sat", "type": "saturate", "drive": 3.0, "oversample": 2}
                ]
            }
        },
        "macros": {
            "intensity": {
                "value": 0.6,
                "bindings": [
                    {"target": "tracks.Bass.macros.grit.value", "min": 0.2, "max": 1.0}
                ]
            }
        },
        "tracks": {
            "GhostKick": {
                "stack": {"voices": [[0, 0.95, 0]], "harmonics": [1.0], "release": 30},
                "notes": [[0, 0.25, 36, 1.0], [1, 0.25, 36, 1.0], [2, 0.25, 36, 1.0], [3, 0.25, 36, 1.0],
                          [4, 0.25, 36, 1.0], [5, 0.25, 36, 1.0], [6, 0.25, 36, 1.0], [7, 0.25, 36, 1.0]],
                "output": "none"
            },
            "Bass": {
                "notes": [[0, 7.5, 36, 0.9]],
                "output": "MixBus",
                "modular": {
                    "nodes": {
                        "p": {"type": "pitch"},
                        "o": {"type": "osc", "wave": "saw", "freq": "p"},
                        "f": {"type": "svf", "input": "o", "mode": "lp", "hz": 300}
                    },
                    "output": "f"
                },
                "fx": [
                    {"id": "w", "type": "fx_chain", "name": "warmth", "params": {"drive": 4.0}},
                    {
                        "id": "deq",
                        "type": "dynamic_eq",
                        "key": "GhostKick",
                        "lookahead_ms": 2.0,
                        "oversample": 2,
                        "bands": [
                            {"mode": "bell", "hz": 65, "q": 1.2, "threshold_db": -30, "range_db": -10, "ratio": 6, "attack_ms": 2, "release_ms": 80}
                        ]
                    },
                    {
                        "id": "par",
                        "type": "parallel",
                        "dry_db": -3.0,
                        "branches": [
                            {"id": "drive", "gain": -6.0, "fx": [{"type": "clipper", "oversample": 2}]}
                        ]
                    },
                    {
                        "id": "mb",
                        "type": "multiband_split",
                        "wet": 0.5,
                        "low": {"fx": [{"type": "duck", "key": "GhostKick", "threshold": -30, "depth": 8}]},
                        "mid": {"fx": [{"type": "saturate", "drive": 4, "oversample": 2}]},
                        "high": {"fx": [{"type": "eq", "oversample": 2, "bands": [{"mode": "high_shelf", "hz": 12000, "db": 2}]}]}
                    },
                    {
                        "id": "ms",
                        "type": "mid_side",
                        "mid": {"fx": [{"type": "eq", "oversample": 2, "bands": [{"mode": "bell", "hz": 120, "db": 1}]}]},
                        "side": {"fx": [{"type": "hp", "hz": 180}]}
                    }
                ],
                "macros": {
                    "grit": {
                        "value": 0.0,
                        "bindings": [
                            {"target": "modular.nodes.f.hz", "min": 200, "max": 2000, "curve": "exp"},
                            {"target": "fx.w__sat.drive", "min": 2.0, "max": 10.0}
                        ]
                    }
                }
            }
        },
        "buses": {
            "MixBus": {"output": "master"}
        }
    }"#;
    std::fs::write(&project_path, json).unwrap();
    let (doc, ir) = compile_and_validate(&project_path).unwrap();

    // 1. Cold render
    let out1 = tmp.path().join("p2_cold");
    let mut o1 = RenderOptions::new(out1.clone());
    o1.cache_dir = Some(cache_dir.clone());
    let rep1 = render_project(&project_path, &doc, &ir, &o1).unwrap();
    assert!(out1.join("mix.wav").is_file());
    assert!(out1.join("tracks/GhostKick.wav").is_file());
    assert!(out1.join("tracks/Bass.wav").is_file());
    // Exact Bass PDC: w__sat(15) + deq(96+15=111) + par(15) + mb(15) + ms(15) = 171 samples
    assert_eq!(rep1.pdc.total_samples, 15 + (96 + 15) + 15 + 15 + 15);
    let deq_tele = rep1.fx_telemetry["Bass"]
        .iter()
        .find(|t| t.fx_id == "deq")
        .expect("DynamicEq telemetry present");
    assert!(
        deq_tele.max_gr_db.unwrap_or(0.0) > 0.5,
        "expected DynamicEq sidechain attenuation > 0.5 dB, got {deq_tele:?}"
    );

    // 2. Warm cached render is byte-identical
    let out2 = tmp.path().join("p2_warm");
    let mut o2 = RenderOptions::new(out2.clone());
    o2.cache_dir = Some(cache_dir.clone());
    let rep2 = render_project(&project_path, &doc, &ir, &o2).unwrap();
    assert!(rep2.cache.node_hits >= 2);
    assert_eq!(
        std::fs::read(out1.join("mix.wav")).unwrap(),
        std::fs::read(out2.join("mix.wav")).unwrap()
    );

    // 3. Partial freeze of macro-driven modular Bass track preserves FX macro & validates cleanly
    let freeze_dir = tmp.path().join("p2_frozen");
    let mut fopts = FreezeOptions::default_enabled();
    fopts.tracks = Some(vec!["Bass".into()]);
    fopts.cache_dir = Some(cache_dir);
    freeze_project(&project_path, &doc, &ir, &freeze_dir, &fopts).unwrap();
    assert!(freeze_dir.join("audio/Bass.wav").is_file());
    let (fdoc, fir) = compile_and_validate(&freeze_dir.join("frozen.json")).unwrap();
    assert!(
        fir.tracks["Bass"].macros.contains_key("grit"),
        "FX-targeting native macro must survive track freeze"
    );
    let mut o3 = RenderOptions::new(tmp.path().join("p2_from_frozen"));
    o3.use_cache = false;
    render_project(&freeze_dir.join("frozen.json"), &fdoc, &fir, &o3).unwrap();
}

#[test]
fn test_e2e_range_matches_full_for_bitcrush_tube_saturate_and_asym_clipper() {
    let tmp = tempfile::tempdir().unwrap();
    let sr = 48_000u32;
    let total_frames = sr as usize * 6; // 3 bars @ 120 BPM 4/4
    let mut sine = StereoBuffer::zeros(total_frames, sr);
    for i in 0..total_frames {
        let s = 0.1 * (std::f64::consts::TAU * 997.0 * (i as f64) / (sr as f64)).sin();
        sine.left[i] = s;
        sine.right[i] = s;
    }
    stemdesk_dsp::io::write_wav_f32(&tmp.path().join("sine997.wav"), &sine).unwrap();

    let cases = [
        (
            "bitcrush",
            r#"{"type": "bitcrush", "bits": 16, "rate_hz": 11025.25}"#,
        ),
        (
            "tube_2x",
            r#"{"type": "saturate", "mode": "tube", "drive": 12.0, "oversample": 2}"#,
        ),
        (
            "asym_clipper_2x",
            r#"{"type": "clipper", "drive_db": 12.0, "ceiling_db": -6.0, "asymmetry": 0.3, "oversample": 2}"#,
        ),
    ];

    for (label, fx_json) in cases {
        let project_path = tmp.path().join(format!("{label}.json"));
        let json = format!(
            r#"{{
                "format": 2,
                "bpm": 120,
                "bars": 3,
                "tail": 0.0,
                "tracks": {{
                    "Tone": {{
                        "file": "sine997.wav",
                        "fx": [{fx_json}]
                    }}
                }}
            }}"#
        );
        std::fs::write(&project_path, json).unwrap();
        let (doc, ir) = compile_and_validate(&project_path).unwrap();

        let full_dir = tmp.path().join(format!("{label}_full"));
        let mut o_full = RenderOptions::new(full_dir.clone());
        o_full.use_cache = false;
        render_project(&project_path, &doc, &ir, &o_full).unwrap();

        let range_dir = tmp.path().join(format!("{label}_bar2"));
        let mut o_range = RenderOptions::new(range_dir.clone());
        o_range.use_cache = false;
        o_range.bar_range = Some(BarRange {
            start_bar: 2,
            end_bar: 3,
        });
        render_project(&project_path, &doc, &ir, &o_range).unwrap();

        let full_mix = read_audio(&full_dir.join("mix.wav"), sr).unwrap();
        let range_mix = read_audio(&range_dir.join("mix.wav"), sr).unwrap();
        let bar2_start = ir.tempo_map.bar_to_frame(2, sr) as usize;
        let bar2_end = ir.tempo_map.bar_to_frame(3, sr) as usize;
        assert_eq!(range_mix.len(), bar2_end - bar2_start);

        let mut max_diff = 0.0_f64;
        for i in 0..range_mix.len() {
            max_diff = max_diff
                .max((full_mix.left[bar2_start + i] - range_mix.left[i]).abs())
                .max((full_mix.right[bar2_start + i] - range_mix.right[i]).abs());
        }
        assert!(
            max_diff < 1e-6,
            "{label}: bar 2 range render diverged from full render (max_diff={max_diff})"
        );
    }
}

#[test]
fn test_e2e_muted_conv_branch_in_containers_cold_render() {
    let tmp = tempfile::tempdir().unwrap();
    let mut ir_buf = StereoBuffer::zeros(1024, 48_000);
    ir_buf.left[0] = 1.0;
    ir_buf.right[0] = 1.0;
    stemdesk_dsp::io::write_wav_f32(&tmp.path().join("hall.wav"), &ir_buf).unwrap();

    let project_path = tmp.path().join("muted_conv.json");
    let json = r#"{
        "format": 2,
        "bpm": 120,
        "bars": 1,
        "tracks": {
            "Lead": {
                "stack": {"voices": [[0, 0.5, 0]], "harmonics": [1.0]},
                "notes": [[0, 2, 60, 0.8]],
                "fx": [
                    {
                        "id": "par",
                        "type": "parallel",
                        "branches": [
                            {"id": "live", "fx": []},
                            {"id": "muted_hall", "mute": true, "fx": [{"type": "room", "mode": "conv", "ir_file": "hall.wav", "wet": 1.0}]}
                        ]
                    },
                    {
                        "id": "mb",
                        "type": "multiband_split",
                        "low": {"fx": []},
                        "mid": {"mute": true, "fx": [{"type": "room", "mode": "conv", "ir_file": "hall.wav", "wet": 1.0}]},
                        "high": {"fx": []}
                    },
                    {
                        "id": "ms",
                        "type": "mid_side",
                        "mid": {"fx": []},
                        "side": {"mute": true, "fx": [{"type": "room", "mode": "conv", "ir_file": "hall.wav", "wet": 1.0}]}
                    }
                ]
            }
        }
    }"#;
    std::fs::write(&project_path, json).unwrap();
    let (doc, ir) = compile_and_validate(&project_path).unwrap();

    let out_dir = tmp.path().join("cold_take");
    let mut opts = RenderOptions::new(out_dir.clone());
    opts.use_cache = false;
    render_project(&project_path, &doc, &ir, &opts).unwrap();
    assert!(out_dir.join("mix.wav").is_file());
}

#[test]
fn test_e2e_fx_chain_ir_override_settings_and_freeze() {
    let tmp = tempfile::tempdir().unwrap();
    let mut ir_buf = StereoBuffer::zeros(1024, 48_000);
    ir_buf.left[0] = 0.8;
    ir_buf.right[0] = 0.8;
    stemdesk_dsp::io::write_wav_f32(&tmp.path().join("default_ir.wav"), &ir_buf).unwrap();
    ir_buf.left[1] = 0.4;
    ir_buf.right[1] = 0.4;
    stemdesk_dsp::io::write_wav_f32(&tmp.path().join("hall.wav"), &ir_buf).unwrap();

    let project_path = tmp.path().join("chain_ir.json");
    let json = r#"{
        "format": 2,
        "bpm": 120,
        "bars": 1,
        "fx_chains": {
            "space": {
                "params": {"ir": "hall.ir_file"},
                "fx": [
                    {"id": "hall", "type": "room", "mode": "conv", "ir_file": "default_ir.wav", "wet": 0.5}
                ]
            }
        },
        "tracks": {
            "Synth": {
                "stack": {"voices": [[0, 0.5, 0]], "harmonics": [1.0]},
                "notes": [[0, 2, 60, 0.8]],
                "fx": [
                    {"id": "sp", "type": "fx_chain", "name": "space", "params": {"ir": "hall.wav"}}
                ]
            }
        }
    }"#;
    std::fs::write(&project_path, json).unwrap();
    let (doc, ir) = compile_and_validate(&project_path).unwrap();

    // 1. Exported <take>/settings.json must validate cleanly with DefaultAssetValidator
    let take_dir = tmp.path().join("take1");
    let mut opts = RenderOptions::new(take_dir.clone());
    opts.use_cache = false;
    render_project(&project_path, &doc, &ir, &opts).unwrap();
    let settings_path = take_dir.join("settings.json");
    let (_, settings_ir) = compile_and_validate(&settings_path).unwrap();
    assert!(!settings_ir.tracks["Synth"].fx.is_empty());

    // 2. Freeze must also rewrite fx_chain params override cleanly and render from frozen.json
    let freeze_dir = tmp.path().join("frozen1");
    let mut fopts = FreezeOptions::default_enabled();
    fopts.use_cache = false;
    freeze_project(&project_path, &doc, &ir, &freeze_dir, &fopts).unwrap();
    let frozen_path = freeze_dir.join("frozen.json");
    let (fdoc, fir) = compile_and_validate(&frozen_path).unwrap();
    let mut f_render = RenderOptions::new(tmp.path().join("from_frozen"));
    f_render.use_cache = false;
    render_project(&frozen_path, &fdoc, &fir, &f_render).unwrap();
}

#[test]
fn test_e2e_range_output_none_stem_with_lookahead_matches_full_render() {
    let tmp = tempfile::tempdir().unwrap();
    let sr = 48_000u32;
    let bar_frames = sr as usize * 2; // 120 BPM 4/4 -> 2s/bar = 96,000 samples
    let total_frames = bar_frames * 3; // 3 bars
    let bar3_start = bar_frames * 2; // 192,000
    let spike_len = (0.020 * sr as f64).round() as usize; // 20 ms = 960 samples

    let mut sine = StereoBuffer::zeros(total_frames, sr);
    for i in 0..total_frames {
        let amp = if i >= bar3_start && i < bar3_start + spike_len {
            0.9
        } else {
            0.1
        };
        let s = amp * (std::f64::consts::TAU * 997.0 * (i as f64) / (sr as f64)).sin();
        sine.left[i] = s;
        sine.right[i] = s;
    }
    stemdesk_dsp::io::write_wav_f32(&tmp.path().join("sine_spike.wav"), &sine).unwrap();

    let project_path = tmp.path().join("dry_key_stem.json");
    let json = r#"{
        "format": 2,
        "bpm": 120,
        "bars": 3,
        "tail": 0.0,
        "tracks": {
            "A": {
                "file": "sine_spike.wav",
                "output": "none",
                "fx": [
                    {"id": "lim", "type": "limit", "ceiling_dbtp": -10.0, "lookahead_ms": 15.0}
                ]
            },
            "B": {
                "file": "sine_spike.wav",
                "gain": -12.0,
                "fx": [
                    {"id": "duck", "type": "duck", "sidechain": {"source": "A", "tap": "dry"}}
                ]
            }
        }
    }"#;
    std::fs::write(&project_path, json).unwrap();
    let (doc, ir) = compile_and_validate(&project_path).unwrap();

    let full_dir = tmp.path().join("full");
    let mut o_full = RenderOptions::new(full_dir.clone());
    o_full.use_cache = false;
    let rep_full = render_project(&project_path, &doc, &ir, &o_full).unwrap();
    assert_eq!(rep_full.pdc.total_samples, 0);
    assert_eq!(rep_full.pdc.node_latencies["A"], 720);

    let range_dir = tmp.path().join("bar2");
    let mut o_range = RenderOptions::new(range_dir.clone());
    o_range.use_cache = false;
    o_range.bar_range = Some(BarRange {
        start_bar: 2,
        end_bar: 3,
    });
    let rep_range = render_project(&project_path, &doc, &ir, &o_range).unwrap();
    // Reported master PDC latency stays 0 while Track A stem sees full 720-sample lookahead
    assert_eq!(rep_range.pdc.total_samples, 0);
    assert_eq!(rep_range.pdc.node_latencies["A"], 720);

    let bar2_start = ir.tempo_map.bar_to_frame(2, sr) as usize;
    let bar2_end = ir.tempo_map.bar_to_frame(3, sr) as usize;

    for (rel, tol) in [("tracks/A.wav", 0.0), ("mix.wav", 5e-7)] {
        let full_buf = read_audio(&full_dir.join(rel), sr).unwrap();
        let range_buf = read_audio(&range_dir.join(rel), sr).unwrap();
        assert_eq!(range_buf.len(), bar2_end - bar2_start);

        let mut max_diff = 0.0_f64;
        for i in 0..range_buf.len() {
            max_diff = max_diff
                .max((full_buf.left[bar2_start + i] - range_buf.left[i]).abs())
                .max((full_buf.right[bar2_start + i] - range_buf.right[i]).abs());
        }
        assert!(
            max_diff <= tol,
            "{rel}: bar 2 range render diverged from full render (max_diff={max_diff}, tol={tol})"
        );
    }
}

#[test]
fn test_e2e_issue3_render_coverage_preview_mix_only_full_and_measured_empty_masking() {
    let tmp = tempfile::tempdir().unwrap();
    let project_path = tmp.path().join("coverage.json");
    let json = r#"{
        "format": 2,
        "bpm": 120,
        "bars": 2,
        "tail": 0.0,
        "tracks": {
            "Lead": {
                "stack": {"voices": [[0, 0.5, 0]], "harmonics": [1.0]},
                "notes": [[0, 4, 60, 0.8]],
                "output": "MainBus"
            },
            "MutedPad": {
                "stack": {"voices": [[0, 0.5, 0]], "harmonics": [1.0]},
                "notes": [[0, 4, 64, 0.8]],
                "mute": true,
                "output": "MainBus"
            }
        },
        "buses": {
            "MainBus": {"output": "master"}
        }
    }"#;
    std::fs::write(&project_path, json).unwrap();
    let (doc, ir) = compile_and_validate(&project_path).unwrap();

    // 1. Preview render with --bars 1..2 and focused_channels
    let mut o_prev = RenderOptions::new(tmp.path().join("preview_take"));
    o_prev.use_cache = false;
    o_prev.preview = true;
    o_prev.export_stems = false;
    o_prev.bar_range = Some(BarRange {
        start_bar: 1,
        end_bar: 2,
    });
    o_prev.focused_channels = vec!["Lead".into()];
    let r_prev = render_project(&project_path, &doc, &ir, &o_prev).unwrap();
    let c_prev = r_prev.coverage.as_ref().expect("preview coverage present");
    assert_eq!(c_prev.render_mode, RenderMode::Preview);
    assert_eq!(c_prev.masking_status, MaskingStatus::SkippedInPreview);
    assert!(!c_prev.stems_exported);
    assert!(!c_prev.mix_per_bar);
    assert!(!c_prev.channel_per_bar);
    assert!(!c_prev.peak_attribution);
    assert!(!c_prev.verbose_report);
    assert_eq!(c_prev.bar_range, Some((1, 2)));
    assert_eq!(c_prev.focused_channels, vec!["Lead"]);
    assert_eq!(c_prev.channel_inventory.tracks, vec!["Lead", "MutedPad"]);
    assert_eq!(c_prev.channel_inventory.buses, vec!["MainBus"]);
    assert!(c_prev.channel_inventory.rendered_tracks.is_empty());
    assert_eq!(c_prev.channel_inventory.skipped_tracks, vec!["Lead"]);
    assert_eq!(c_prev.channel_inventory.muted_tracks, vec!["MutedPad"]);
    assert_eq!(c_prev.channel_inventory.skipped_buses, vec!["MainBus"]);

    // 2. Mix-only render with --bars 1..2 and --verbose-report (masking is measured, 0 clashes)
    let mut o_mix = RenderOptions::new(tmp.path().join("mix_only_take"));
    o_mix.use_cache = false;
    o_mix.preview = false;
    o_mix.export_stems = false;
    o_mix.verbose_report = true;
    o_mix.bar_range = Some(BarRange {
        start_bar: 1,
        end_bar: 2,
    });
    let r_mix = render_project(&project_path, &doc, &ir, &o_mix).unwrap();
    let c_mix = r_mix.coverage.as_ref().expect("mix_only coverage present");
    assert_eq!(c_mix.render_mode, RenderMode::MixOnly);
    assert_eq!(c_mix.masking_status, MaskingStatus::Measured);
    assert!(!c_mix.stems_exported);
    assert!(c_mix.mix_per_bar);
    assert!(c_mix.channel_per_bar);
    assert!(c_mix.peak_attribution);
    assert!(c_mix.verbose_report);
    assert_eq!(c_mix.bar_range, Some((1, 2)));
    assert_eq!(c_mix.channel_inventory.rendered_tracks, vec!["Lead"]);
    assert_eq!(c_mix.channel_inventory.rendered_buses, vec!["MainBus"]);
    assert!(c_mix.channel_inventory.skipped_tracks.is_empty());
    assert_eq!(c_mix.channel_inventory.muted_tracks, vec!["MutedPad"]);
    assert!(r_mix.masking_clashes.is_empty());

    // 3. Full render (no bar_range, stems exported, channel_per_bar = false)
    let full_dir = tmp.path().join("full_take");
    let mut o_full = RenderOptions::new(full_dir.clone());
    o_full.use_cache = false;
    let r_full = render_project(&project_path, &doc, &ir, &o_full).unwrap();
    let c_full = r_full.coverage.as_ref().expect("full coverage present");
    assert_eq!(c_full.render_mode, RenderMode::Full);
    assert_eq!(c_full.masking_status, MaskingStatus::Measured);
    assert!(c_full.stems_exported);
    assert!(c_full.mix_per_bar);
    assert!(!c_full.channel_per_bar);
    assert!(c_full.peak_attribution);
    assert_eq!(c_full.bar_range, None);
    assert_eq!(c_full.channel_inventory.rendered_tracks, vec!["Lead"]);
    assert_eq!(c_full.channel_inventory.rendered_buses, vec!["MainBus"]);
    assert!(full_dir.join("tracks/Lead.wav").is_file());
    assert!(full_dir.join("buses/MainBus.wav").is_file());
}
