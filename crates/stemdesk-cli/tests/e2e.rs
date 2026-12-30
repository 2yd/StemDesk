use std::f64::consts::TAU;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;
use stemdesk_dsp::io::write_wav_f32;
use stemdesk_schema::StereoBuffer;

fn desk_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_desk"))
}

fn run_desk(args: &[&str]) -> Value {
    let out = Command::new(desk_bin())
        .args(args)
        .output()
        .expect("failed to spawn desk");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "desk {:?} failed (code {:?})\nstdout: {}\nstderr: {}",
        args,
        out.status.code(),
        stdout,
        stderr
    );
    let parsed: Value = serde_json::from_str(&stdout).unwrap_or_else(|e| {
        panic!("invalid JSON from desk {:?}: {e}\nraw: {stdout}", args);
    });
    assert_eq!(
        parsed["ok"],
        Value::Bool(true),
        "expected ok=true: {parsed}"
    );
    parsed["result"].clone()
}

fn write_synth_wav(path: &Path, freq: f64, dur_secs: f64, amp: f64, decay: f64) {
    let sr = 48_000u32;
    let n = (sr as f64 * dur_secs).round() as usize;
    let mut left = Vec::with_capacity(n);
    let mut right = Vec::with_capacity(n);
    for i in 0..n {
        let t = i as f64 / sr as f64;
        let env = (-t * decay).exp();
        let s = amp * env * (TAU * freq * t).sin();
        left.push(s);
        right.push(s);
    }
    let buf = StereoBuffer::from_vecs(left, right, sr);
    write_wav_f32(path, &buf).unwrap();
}

#[test]
fn test_e2e_format1_tone_render_analyze_freeze_ab_and_ref_diff() {
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap();
    let tone_src = repo_root.join("examples/tone.json");
    assert!(tone_src.is_file(), "missing examples/tone.json");

    let tmp = tempfile::tempdir().unwrap();
    let tone = tmp.path().join("tone.json");
    fs::copy(&tone_src, &tone).unwrap();

    // check + show
    let check = run_desk(&["check", tone.to_str().unwrap()]);
    assert_eq!(check["format"], 1);
    assert_eq!(check["frames"], 120_000);

    // render #1
    let out1 = tmp.path().join("take1");
    let r1 = run_desk(&[
        "render",
        "--full",
        tone.to_str().unwrap(),
        "-o",
        out1.to_str().unwrap(),
    ]);
    assert_eq!(r1["sample_rate"], 48_000);
    assert_eq!(r1["loop"], Value::Bool(false));
    assert!(out1.join("mix.wav").is_file());
    assert!(out1.join("report.json").is_file());
    assert!(out1.join("settings.json").is_file());
    assert!(out1.join("tracks/Tone.wav").is_file());
    assert!(out1.join("buses/Room.wav").is_file());
    assert!(r1["mix"]["true_peak_dbtp"].as_f64().unwrap() <= -0.99);

    // analyze standalone mix.wav
    let mix1 = out1.join("mix.wav");
    let anal = run_desk(&["analyze", "--full", mix1.to_str().unwrap(), "--bpm", "120"]);
    assert_eq!(anal["frames"], 120_000);
    assert!(anal["bands"]["mid"]["rms_dbfs"].as_f64().unwrap() > -80.0);

    // save -> set -> diff by tag -> render #2 -> ab -> ref-diff -> restore by tag
    let saved = run_desk(&["save", tone.to_str().unwrap(), "dry"]);
    assert!(saved["revision"].as_str().unwrap().ends_with("-dry"));

    run_desk(&["set", tone.to_str().unwrap(), "tracks.Tone.gain", "-4"]);
    let diff = run_desk(&["diff", tone.to_str().unwrap(), "dry"]);
    assert!(!diff["changes"].as_array().unwrap().is_empty());

    let out2 = tmp.path().join("take2");
    run_desk(&[
        "render",
        "--full",
        tone.to_str().unwrap(),
        "-o",
        out2.to_str().unwrap(),
    ]);
    let mix2 = out2.join("mix.wav");

    let ab_wav = tmp.path().join("ab.wav");
    let ab = run_desk(&[
        "ab",
        mix1.to_str().unwrap(),
        mix2.to_str().unwrap(),
        "-o",
        ab_wav.to_str().unwrap(),
    ]);
    assert!(ab_wav.is_file());
    let la = ab["a_lufs"].as_f64().unwrap();
    let lb = ab["b_lufs"].as_f64().unwrap();
    assert!((la - lb).abs() < 0.2, "A/B loudness mismatch: {la} vs {lb}");

    let rd = run_desk(&["ref-diff", mix1.to_str().unwrap(), mix2.to_str().unwrap()]);
    assert!(rd["bands"].as_array().unwrap().len() == 7);

    // restore by short tag "dry"
    run_desk(&["restore", tone.to_str().unwrap(), "dry"]);
    let hist = run_desk(&["history", tone.to_str().unwrap()]);
    assert!(hist["snapshots"].as_array().unwrap().len() >= 3);

    // freeze + deterministic byte-identical repeated renders
    let frozen_dir = tmp.path().join("frozen");
    let fr = run_desk(&[
        "freeze",
        tone.to_str().unwrap(),
        "-o",
        frozen_dir.to_str().unwrap(),
    ]);
    let frozen_proj = fr["project"].as_str().unwrap();
    let fa = tmp.path().join("fa");
    let fb = tmp.path().join("fb");
    run_desk(&[
        "render",
        "--full",
        frozen_proj,
        "-o",
        fa.to_str().unwrap(),
        "--no-cache",
    ]);
    run_desk(&[
        "render",
        "--full",
        frozen_proj,
        "-o",
        fb.to_str().unwrap(),
        "--no-cache",
    ]);
    assert_eq!(
        fs::read(fa.join("mix.wav")).unwrap(),
        fs::read(fb.join("mix.wav")).unwrap()
    );
}

#[test]
fn test_e2e_v2_sampler_modular_range_preroll_cache_and_init() {
    let tmp = tempfile::tempdir().unwrap();
    let kick_wav = tmp.path().join("kick.wav");
    let snare_wav = tmp.path().join("snare.wav");
    let hat_wav = tmp.path().join("hat.wav");
    write_synth_wav(&kick_wav, 65.0, 0.25, 0.85, 16.0);
    write_synth_wav(&snare_wav, 220.0, 0.20, 0.65, 22.0);
    write_synth_wav(&hat_wav, 5500.0, 0.12, 0.35, 35.0);

    // Test `desk init` with POSIX relative paths
    let init_proj = tmp.path().join("init.json");
    let init_res = run_desk(&[
        "init",
        init_proj.to_str().unwrap(),
        kick_wav.to_str().unwrap(),
        snare_wav.to_str().unwrap(),
        "--bpm",
        "128",
        "--bars",
        "2",
    ]);
    assert_eq!(init_res["format"], 2);
    assert_eq!(init_res["tracks"].as_array().unwrap().len(), 2);

    // Full v2 project with Sampler + Choke + Modular + AudioClip + Nested Bus + Limiter
    let proj = tmp.path().join("v2.json");
    fs::write(
        &proj,
        r#"{
          "format": 2,
          "bpm": 140,
          "sections": [
            { "name": "a", "bars": 2 },
            { "name": "b", "bars": 2 }
          ],
          "patterns": {
            "kit": {
              "length_beats": 4,
              "steps": {
                "step_beats": 0.25,
                "lanes": {
                  "kick":  "X... | .... | X... | ....",
                  "snare": ".... | X... | .... | X...",
                  "hat":   "x.o. | x.o. | x.o. | x.o."
                }
              }
            },
            "bass": {
              "length_beats": 4,
              "notes": [
                { "beat": 0.0, "dur": 2.0, "key": "F1", "vel": 0.9 },
                { "beat": 2.0, "dur": 2.0, "key": "G1", "vel": 0.85 }
              ]
            }
          },
          "tracks": {
            "Drums": {
              "sampler": {
                "zones": [
                  { "name": "kick",  "file": "kick.wav",  "key": 36, "mode": "one_shot" },
                  { "name": "snare", "file": "snare.wav", "key": 38, "mode": "one_shot" },
                  { "name": "hat",   "file": "hat.wav",   "key": 42, "mode": "one_shot", "choke_group": "hats" }
                ]
              },
              "clips": [{ "pattern": "kit", "start_beat": 0, "repeat": 4 }],
              "output": "DrumBus"
            },
            "Bass": {
              "modular": {
                "polyphony": "mono",
                "glide_ms": 20,
                "nodes": {
                  "p":   { "type": "pitch" },
                  "env": { "type": "adsr", "attack_ms": 4, "decay_ms": 100, "sustain": 0.8, "release_ms": 60 },
                  "fm":  { "type": "fm_osc", "freq": "p", "index": 1.1, "ratio": 2.0 },
                  "out": { "type": "math", "op": "mul", "a": "fm", "b": "env" }
                },
                "output": "out"
              },
              "clips": [{ "pattern": "bass", "start_beat": 0, "repeat": 4 }],
              "fx": [
                { "id": "sub_mono", "type": "image", "hz": 140, "low": 0.0, "high": 1.1 },
                { "id": "sc_duck",  "type": "duck", "sidechain": { "source": "DrumBus", "tap": "post_fader" }, "threshold": -24, "ratio": 6, "depth": 8 }
              ]
            },
            "Accent": {
              "clips": [{ "file": "snare.wav", "start_beat": 4.0, "gain_db": -6.0, "pitch_semitones": 3.0 }],
              "sends": { "Room": { "gain": -10, "tap": "pre_fader" } }
            }
          },
          "buses": {
            "DrumBus": { "fx": [{ "id": "glue", "type": "compress", "threshold": -14, "ratio": 3 }] },
            "Room":    { "fx": [{ "id": "fdn",  "type": "room", "mode": "fdn", "seconds": 0.9, "wet": 1.0 }] }
          },
          "master": {
            "fx": [{ "id": "master_lim", "type": "limit", "ceiling_dbtp": -1.0, "lookahead_ms": 5.0 }]
          }
        }"#,
    )
    .unwrap();

    // Render 1 (cold cache)
    let out1 = tmp.path().join("r1");
    let r1 = run_desk(&[
        "render",
        "--full",
        proj.to_str().unwrap(),
        "-o",
        out1.to_str().unwrap(),
    ]);
    assert!(r1["pdc"]["total_samples"].as_u64().unwrap() >= 752);
    assert!(r1["fx_telemetry"]["master"][0]["fx_id"] == "master_lim");
    assert!(r1["mix"]["sub_mono_safe"].as_bool().unwrap());
    assert!(r1["mix"]["peak_location"]["bar_beat"].is_string());

    // Render 2 with --mix-only (must hit BLAKE3 cache AND still compute peak attribution!)
    let out2 = tmp.path().join("r2");
    let r2 = run_desk(&[
        "render",
        "--full",
        proj.to_str().unwrap(),
        "-o",
        out2.to_str().unwrap(),
        "--mix-only",
    ]);
    assert!(r2["cache"]["node_hits"].as_u64().unwrap() >= 1);
    assert!(!out2.join("tracks").exists());
    assert!(
        !r2["mix"]["peak_location"]["top_contributors"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    // Render 3: --section b (= bars 3..5) with automatic pre-roll
    let out3 = tmp.path().join("r3_sec_b");
    let r3 = run_desk(&[
        "render",
        "--full",
        proj.to_str().unwrap(),
        "-o",
        out3.to_str().unwrap(),
        "--section",
        "b",
    ]);
    assert_eq!(r3["render_range"]["start_bar"], 3);
    assert_eq!(r3["render_range"]["end_bar"], 5);
    assert!(r3["render_range"]["preroll_frames"].as_u64().unwrap() > 0);
    assert_eq!(r3["mix"]["per_bar"][0]["bar"], 3);
    assert_eq!(r3["mix"]["per_bar"][1]["bar"], 4);

    // Named FX edit via `desk set` + RFC 6902 `desk patch`
    run_desk(&[
        "set",
        proj.to_str().unwrap(),
        "tracks.Bass.fx.sub_mono.high",
        "1.25",
    ]);
    run_desk(&[
        "patch",
        proj.to_str().unwrap(),
        "--ops",
        // Omitted defaults stay omitted after a set. RFC 6902 requires add here.
        r#"[{"op":"add","path":"/master/fx/0/release_ms","value":100.0}]"#,
    ]);

    assert_eq!(
        run_desk(&[
            "get",
            proj.to_str().unwrap(),
            "master.fx.master_lim.release_ms"
        ])["values"]["master.fx.master_lim.release_ms"],
        100.0
    );

    // Modifying kick.wav in-place must invalidate cache cleanly
    write_synth_wav(&kick_wav, 55.0, 0.25, 0.90, 14.0);
    let out4 = tmp.path().join("r4_invalidated");
    let r4 = run_desk(&[
        "render",
        "--full",
        proj.to_str().unwrap(),
        "-o",
        out4.to_str().unwrap(),
    ]);
    assert!(r4["cache"]["source_misses"].as_u64().unwrap() >= 1);
    assert_ne!(
        fs::read(out1.join("mix.wav")).unwrap(),
        fs::read(out4.join("mix.wav")).unwrap()
    );
}

#[test]
fn test_e2e_v2_showcase_with_real_surge_xt_and_fx() {
    if !Path::new("/usr/lib/clap/Surge XT.clap").exists()
        || !Path::new("/usr/lib/clap/Surge XT Effects.clap").exists()
    {
        return;
    }
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap();
    let showcase = repo_root.join("examples/showcase-v2.json");
    assert!(showcase.is_file(), "missing examples/showcase-v2.json");

    let tmp = tempfile::tempdir().unwrap();
    let out = tmp.path().join("showcase");
    let rep = run_desk(&[
        "render",
        "--full",
        showcase.to_str().unwrap(),
        "-o",
        out.to_str().unwrap(),
        "--section",
        "drop",
    ]);
    assert!(out.join("mix.wav").is_file());
    assert_eq!(rep["render_range"]["start_bar"], 3);
    assert_eq!(rep["render_range"]["end_bar"], 7);
    assert!(rep["mix"]["true_peak_dbtp"].as_f64().unwrap() <= -0.99);
    assert!(rep["mix"]["lufs_i"].as_f64().unwrap() > -30.0);
    assert!(rep["pdc"]["total_samples"].as_u64().unwrap() >= 752);
}
fn view_data(html: &str) -> Value {
    let raw = html
        .split_once(r#"id="data">"#)
        .unwrap()
        .1
        .split_once("</script>")
        .unwrap()
        .0;
    serde_json::from_str(raw).unwrap()
}

#[test]
fn view_embeds_rendered_mix_and_stems_and_preserves_existing_files() {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("tone.json");
    let project = include_str!("../../../examples/tone.json");
    fs::write(&file, project).unwrap();
    let path = file.to_str().unwrap();

    // Default mode: lightweight directory bundle (<stem>-view/index.html + audio/*.js)
    let bundle_dir = tmp.path().join("tone-view");
    let index_path = bundle_dir.join("index.html");
    let result = run_desk(&["view", path, "--no-cache"]);
    assert_eq!(result["mode"], "bundle");
    assert_eq!(result["path"], index_path.to_str().unwrap());
    assert_eq!(result["bundle_dir"], bundle_dir.to_str().unwrap());
    assert_eq!(result["tracks"], 1);
    assert_eq!(result["buses"], 1);
    assert_eq!(result["audio_channels"], 3);
    assert!(result["html_bytes"].as_u64().unwrap() < result["bytes"].as_u64().unwrap());

    let html = fs::read_to_string(&index_path).unwrap();
    let data = view_data(&html);
    assert_eq!(data["duration"], 2.5);
    assert_eq!(data["tracks"]["Tone"]["source"]["kind"], "stack");
    assert_eq!(data["audio"].as_object().unwrap().len(), 3);
    assert!(!html.contains("只读"));
    assert!(!html.contains("<b>StemDesk</b>"));
    assert!(!html.contains("<title>StemDesk</title>"));

    let reference = tmp.path().join("reference");
    run_desk(&[
        "render",
        path,
        "--no-cache",
        "-o",
        reference.to_str().unwrap(),
    ]);
    for (id, channel) in data["audio"].as_object().unwrap() {
        let rel = channel["src"].as_str().unwrap();
        let js = fs::read_to_string(bundle_dir.join(rel)).unwrap();
        let encoded = js
            .split_once(r#""audio/flac",""#)
            .unwrap()
            .1
            .split_once(r#"");"#)
            .unwrap()
            .0;
        let bytes = STANDARD.decode(encoded).unwrap();
        let flac = tmp.path().join(format!("{id}.flac"));
        fs::write(&flac, bytes).unwrap();
        let decoded = stemdesk_dsp::io::read_audio(&flac, 48000).unwrap();
        let offset_frames = (channel["offset"].as_f64().unwrap_or(0.0) * 48000.0).round() as usize;
        let wav_path = if id == "master" {
            reference.join("mix.wav")
        } else {
            let folder = if id == "Tone" { "tracks" } else { "buses" };
            reference.join(folder).join(format!("{id}.wav"))
        };
        let wav = stemdesk_dsp::io::read_audio(&wav_path, 48000).unwrap();
        if id == "master" {
            assert_eq!(offset_frames, 0);
            assert_eq!(decoded.len(), 120000);
        } else {
            assert!(offset_frames + decoded.len() <= 120000);
        }
        for (i, &x) in decoded.left.iter().enumerate() {
            let y = wav.left[offset_frames + i];
            assert!((x - y).abs() <= 2. / 32768.);
        }
    }

    // Re-running bundle export safely updates existing bundle directory.
    run_desk(&["view", path, "--no-cache"]);
    assert_eq!(fs::read_to_string(&file).unwrap(), project);

    // Refuses to overwrite unrelated directory or single HTML file.
    let unrelated_dir = tmp.path().join("other-dir");
    fs::create_dir_all(&unrelated_dir).unwrap();
    fs::write(unrelated_dir.join("index.html"), "unrelated page").unwrap();
    let html_path = file.with_extension("html");
    fs::write(&html_path, "unrelated page").unwrap();
    for args in [
        vec!["view", path, "-o", unrelated_dir.to_str().unwrap()],
        vec!["view", path, "--single-file"],
        vec!["view", path, "-o", path],
    ] {
        let output = Command::new(desk_bin()).args(args).output().unwrap();
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
    }
    assert_eq!(fs::read_to_string(&html_path).unwrap(), "unrelated page");
    assert_eq!(fs::read_to_string(&file).unwrap(), project);

    // --mix-only packages only master audio while keeping track waveforms & metadata.
    let mix_dir = tmp.path().join("mix-only-view");
    let mix_res = run_desk(&[
        "view",
        path,
        "--mix-only",
        "--no-cache",
        "-o",
        mix_dir.to_str().unwrap(),
    ]);
    assert_eq!(mix_res["audio_channels"], 1);
    assert_eq!(mix_res["tracks"], 1);

    // Embedded telemetry & honest wavePeak metadata exist in v2 view output.
    assert!(data["telemetry"]["peakLocation"]["seconds"].is_number());
    assert!(data["telemetry"]["perBar"].is_array());
    assert!(data["telemetry"]["subMonoSafe"].is_boolean());
    assert!(data["telemetry"]["pdc"]["samples"].is_number());
    assert!(data["audio"]["master"]["wavePeak"].is_number());
    assert!(html.contains("base-uri 'none'"));

    // Atomic bundle export: a failing `--only` export on a muted/unknown track must NOT wipe existing audio/.
    let audio0_before = fs::read(bundle_dir.join("audio/0.js")).unwrap();
    let fail_out = Command::new(desk_bin())
        .args([
            "view",
            path,
            "--only",
            "NoSuchTrack",
            "-o",
            bundle_dir.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(!fail_out.status.success());
    assert_eq!(
        fs::read(bundle_dir.join("audio/0.js")).unwrap(),
        audio0_before
    );
}

#[test]
fn view_compiles_patterns_tempo_and_clips_and_escapes_project_strings() {
    let tmp = tempfile::tempdir().unwrap();
    write_synth_wav(&tmp.path().join("tone.wav"), 440., 0.15, 0.5, 5.);
    let file = tmp.path().join("mixed.json");
    let out = tmp.path().join("views/mixed.html");
    let project = serde_json::json!({
        "format":2,"bpm":110,"sample_rate":44100,"time_sig":[7,8],"tail":0.25,
        "tempo_map":[{"beat":0,"bpm":110,"curve":"linear"},{"beat":3.5,"bpm":160}],
        "sections":[{"name":"A","bars":2,"comment":"</script><script>bad()</script>"}],
        "patterns":{"pulse":{"length_beats":1,"notes":[[0,0.25,60,0.7]]}},
        "tracks":{
            "Note":{"clips":[{"pattern":"pulse","start_beat":1,"repeat":5}],
                "stack":{"voices":[[0,0.2,0]],"harmonics":[1]},"output":"Sub"},
            "Audio":{"clips":[{"file":"tone.wav","start_beat":2}],"sends":{"Room":-12}},
            "Muted":{"file":"tone.wav","mute":true}
        },
        "buses":{"Sub":{"output":"Room"},"Room":{}}
    });
    fs::write(&file, project.to_string()).unwrap();
    run_desk(&["view", file.to_str().unwrap(), "-o", out.to_str().unwrap()]);
    let html = fs::read_to_string(&out).unwrap();
    let data = view_data(&html);
    assert!(!html.contains("</script><script>bad()"));
    assert_eq!(
        data["sections"][0]["comment"],
        project["sections"][0]["comment"]
    );
    assert_eq!(
        data["tracks"]["Audio"]["source"]["clips"][0]["file"],
        "tone.wav"
    );
    assert_eq!(data["tracks"]["Note"]["source"]["notes"][4]["beat"], 5.0);
    assert_eq!(data["tempo"]["time_sig"]["num"], 7);
    assert_eq!(data["tempo"]["segments"][0]["curve"], "linear");
    assert_eq!(data["buses"]["Sub"]["output"]["id"], "Room");
    assert_eq!(data["tracks"]["Muted"]["mute"], true);
    assert!(data["audio"].get("Muted").is_none());
    assert_eq!(data["audio"].as_object().unwrap().len(), 5);
}

#[test]
fn view_exports_all_automation_and_per_note_bend_types_and_tolerates_future_schema() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("auto_kitchen_sink.json");
    let out = tmp.path().join("auto_view.html");
    let project = serde_json::json!({
        "format": 2,
        "bpm": 120,
        "bars": 2,
        "sample_rate": 44100,
        "tempo_map": [
            {"beat": 0.0, "bpm": 120.0, "curve": "linear"},
            {"beat": 4.0, "bpm": 140.0}
        ],
        "subgraphs": {
            "voice_core": {
                "inputs": ["freq"],
                "nodes": {
                    "o": {"type": "osc", "wave": "saw", "freq": "$freq"},
                    "f": {"type": "svf", "input": "o", "mode": "lp", "hz": 1800.0, "q": 0.8}
                },
                "output": "f"
            }
        },
        "fx_chains": {
            "warm_chain": {
                "params": {"drive": "sat.drive"},
                "fx": [
                    {"id": "sat", "type": "saturate", "drive": 4.0, "trim": -1.5}
                ]
            }
        },
        "macros": {
            "energy": {
                "value": [[0.0, 0.2], [4.0, 0.9]],
                "bindings": [
                    {"target": "tracks.Pad.gain", "min": -9.0, "max": -1.0, "curve": "exp"}
                ]
            }
        },
        "buses": {
            "SubBus": {
                "gain": [[0.0, -6.0], [4.0, 0.0]],
                "fx": [
                    {"id": "bus_comp", "type": "compress", "threshold": -18.0, "ratio": 3.0}
                ]
            }
        },
        "master": {
            "gain": {"points": [{"beat": 0.0, "value": 0.0, "curve": "s_curve"}, {"beat": 8.0, "value": -2.0}]},
            "fx": [
                {"id": "lim", "type": "limit", "ceiling_dbtp": -1.0, "lookahead_ms": 5.0}
            ]
        },
        "tracks": {
            "Lead_Main": {
                "output": "SubBus",
                "gain": {"points": [{"beat": 0.0, "value": -3.0, "curve": "exp", "tension": 2.5}, {"beat": 4.0, "value": 0.0}]},
                "pan": [[0.0, -0.5], [4.0, 0.5]],
                "modular": {
                    "polyphony": "poly",
                    "max_voices": 4,
                    "nodes": {
                        "p": {"type": "pitch"},
                        "vib": {"type": "lfo", "shape": "triangle", "rate": {"beats": 0.5}, "depth": 0.3},
                        "sg1": {"type": "subgraph", "name": "voice_core", "inputs": {"freq": "p"}},
                        "lfo_idx": {"type": "fm_osc", "freq": "p", "ratio": 2.0, "index": {"lfo": {"shape": "sine", "rate": {"beats": 1.0}, "center": 2.0, "depth": 1.5}}},
                        "env_t": {"type": "env_curve", "mode": "beat_time", "points": [{"beat": 0.0, "value": 0.2}, {"beat": 4.0, "value": 1.0}]},
                        "env_n": {"type": "env_curve", "mode": "note_time", "points": [{"beat": 0.0, "value": 1.0}, {"beat": 0.1, "value": 0.2}]},
                        "sum": {"type": "mix", "inputs": [{"signal": "sg1", "gain": 0.5}, {"signal": "lfo_idx", "gain": 0.5}]},
                        "vca": {"type": "math", "op": "mul", "a": "sum", "b": "env_t"}
                    },
                    "output": "vca"
                },
                "macros": {
                    "bite": {
                        "value": 0.65,
                        "bindings": [
                            {"target": "fx.diff.spread", "min": 0.2, "max": 0.9, "curve": "s_curve"}
                        ]
                    }
                },
                "fx": [
                    {"id": "filt", "type": "lp", "hz": {"points": [{"beat": 0.0, "value": 600.0}, {"beat": 4.0, "value": 4000.0}], "lfo": {"shape": "triangle", "rate": {"hz": 2.0}, "center": 0.0, "depth": 200.0}}, "wet": [[0.0, 0.4], [4.0, 1.0]]},
                    {"id": "diff", "type": "diffuser", "stages": 4, "low_hz": 200.0, "freq_hz": 1800.0, "spread": 0.7, "haas_ms": 6.0},
                    {"id": "tone_eq", "type": "eq", "oversample": 2, "bands": [{"mode": "hp", "hz": 80.0}, {"mode": "bell", "hz": 2400.0, "db": 3.0, "q": 1.2}]},
                    {"id": "dyn_carve", "type": "dynamic_eq", "key": "GhostKey", "lookahead_ms": 3.0, "oversample": 2, "bands": [{"mode": "bell", "hz": 300.0, "q": 1.4, "threshold_db": -24.0, "range_db": -6.0, "ratio": 4.0}]},
                    {"id": "par_rack", "type": "parallel", "dry_db": -6.0, "branches": [
                        {"id": "warm", "gain": -3.0, "fx": [{"id": "c1", "type": "fx_chain", "name": "warm_chain", "params": {"drive": 7.5}}]},
                        {"id": "air", "gain": -9.0, "phase_invert": true, "fx": [{"id": "hp1", "type": "hp", "hz": 2000.0}]}
                    ]},
                    {"id": "mb_rack", "type": "multiband_split", "low_hz": 165.0, "high_hz": 2600.0, "low": {"gain": 0.5, "fx": []}, "mid": {"fx": []}, "high": {"gain": 1.0, "fx": []}},
                    {"id": "ms_rack", "type": "mid_side", "mid": {"gain": 0.0, "fx": []}, "side": {"gain": 1.5, "fx": []}}
                ],
                "notes": [
                    {"beat": 0.0, "dur": 1.5, "key": "C4", "vel": 0.9, "bend": [[0.0, -200.0], [0.08, 0.0]]},
                    {"beat": 2.0, "dur": 1.5, "key": "E4", "vel": 0.8, "slide": true, "bend": {"unit": "beats", "points": [{"time": 0.0, "cents": 0.0, "curve": "log"}, {"time": 1.0, "cents": 1200.0}]}}
                ]
            },
            "Pad": {
                "stack": {
                    "voices": [[0.0, 0.5, 0.0]],
                    "harmonics": [1.0, 0.4],
                    "spread": {"points": [{"beat": 0.0, "value": 0.1}, {"beat": 4.0, "value": 1.2}]}
                },
                "notes": [[0.0, 2.0, 60, 0.7]]
            },
            "Kit": {
                "drum_rack": {
                    "pads": [{
                        "name": "Kick",
                        "key": 36,
                        "choke_group": "kick",
                        "modular": {
                            "nodes": {
                                "p": {"type": "pitch"},
                                "o": {"type": "osc", "wave": "sine", "freq": "p"},
                                "f": {"type": "svf", "input": "o", "mode": "lp", "hz": {"points": [{"beat": 0.0, "value": 180.0}, {"beat": 4.0, "value": 900.0}]}}
                            },
                            "output": "f"
                        }
                    }]
                },
                "notes": [[0.0, 0.5, 36, 0.9]]
            },
            "GhostKey": {
                "output": "none",
                "sends": {"SubBus": -12.0},
                "stack": {"voices": [[0.0, 0.6, 0.0]], "harmonics": [1.0, 0.5]},
                "notes": [[0.0, 0.5, 48, 0.9], [2.0, 0.5, 48, 0.9]]
            },
            "MutedTrack": {
                "mute": true,
                "stack": {"voices": [[0.0, 0.5, 0.0]], "harmonics": [1.0]},
                "notes": [[0.0, 1.0, 60, 0.8]]
            }
        }
    });
    fs::write(&file, project.to_string()).unwrap();
    run_desk(&[
        "view",
        file.to_str().unwrap(),
        "--single-file",
        "--no-cache",
        "-o",
        out.to_str().unwrap(),
    ]);
    let html = fs::read_to_string(&out).unwrap();
    let data = view_data(&html);

    // Verify all automation, bend, and telemetry payloads are intact in the embedded IR
    assert!(data["tracks"]["Lead_Main"]["source"]["notes"][0]["bend"].is_object());
    assert_eq!(
        data["tracks"]["Lead_Main"]["source"]["notes"][1]["bend"]["unit"],
        "beats"
    );
    assert!(data["buses"]["SubBus"]["gain"].is_array());
    assert!(data["master"]["gain"]["points"].is_array());
    assert!(
        data["tracks"]["Kit"]["source"]["spec"]["pads"][0]["modular"]["nodes"]["f"]["hz"]["points"]
            .is_array()
    );
    assert!(data["telemetry"]["fx"]["master"].is_array());
    assert!(data["telemetry"]["pdc"]["samples"].as_u64().unwrap() > 0);
    assert!(data["tracks"]["GhostKey"]["output"].is_null());
    assert!(data["macros"]["energy"]["bindings"].is_array());
    assert!(data["tracks"]["Lead_Main"]["macros"]["bite"]["bindings"].is_array());

    // Export a `--only Lead_Main` bundle (pruning parent SubBus) and verify muted `--only` fails cleanly without touching bundle.
    let only_dir = tmp.path().join("only-lead-view");
    run_desk(&[
        "view",
        file.to_str().unwrap(),
        "--only",
        "Lead_Main",
        "--no-cache",
        "-o",
        only_dir.to_str().unwrap(),
    ]);
    let only_audio0 = fs::read(only_dir.join("audio/0.js")).unwrap();
    let muted_only_fail = Command::new(desk_bin())
        .args([
            "view",
            file.to_str().unwrap(),
            "--only",
            "MutedTrack",
            "-o",
            only_dir.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(!muted_only_fail.status.success());
    assert_eq!(fs::read(only_dir.join("audio/0.js")).unwrap(), only_audio0);

    // Run headless Node.js smoke tests against BOTH full single-file export and `--only` bundle when `node` is installed.
    let smoke_script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/view_js_smoke.mjs");
    if let Ok(ver) = Command::new("node").arg("--version").output()
        && ver.status.success()
    {
        for args in [
            vec![smoke_script.to_str().unwrap(), out.to_str().unwrap()],
            vec![
                smoke_script.to_str().unwrap(),
                only_dir.join("index.html").to_str().unwrap(),
                "--expect-only-bus=SubBus",
            ],
        ] {
            let res = Command::new("node").args(&args).output().unwrap();
            assert!(
                res.status.success(),
                "view_js_smoke.mjs failed for {:?}\nstdout: {}\nstderr: {}",
                args,
                String::from_utf8_lossy(&res.stdout),
                String::from_utf8_lossy(&res.stderr)
            );
        }
    }
}
