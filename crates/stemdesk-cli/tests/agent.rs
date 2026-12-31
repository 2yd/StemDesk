use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    path::Path,
    process::{Command, Stdio},
};

const SAMPLE: &str = r#"{
  "format": 2, "bpm": 120, "bars": 1,
  "tracks": {
    "Bass": {
      "stack": {"voices": [[0, 0.2, 0]], "harmonics": [1, 0.5]},
      "notes": [[0, 1, 48, 0.9]], "gain": -2,
      "fx": [{"type":"hp","hz":35},{"type":"gain","id":"trim","db":-1}]
    }
  }
}"#;

fn invoke(dir: &Path, args: &[&str], input: &str, code: i32) -> Value {
    let mut child = Command::new(env!("CARGO_BIN_EXE_desk"))
        .current_dir(dir)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(code), "{args:?}: {out:?}");
    let (data, other) = if code == 0 {
        (&out.stdout, &out.stderr)
    } else {
        (&out.stderr, &out.stdout)
    };
    assert!(other.is_empty(), "{out:?}");
    let doc: Value = serde_json::from_slice(data).unwrap();
    assert_eq!(doc["ok"], code == 0);
    if code == 0 {
        doc["result"].clone()
    } else {
        doc
    }
}

fn run(dir: &Path, args: &[&str]) -> Value {
    invoke(dir, args, "", 0)
}
fn project() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("p.json"), SAMPLE).unwrap();
    dir
}

#[test]
fn edit_preserves_source_and_snapshots_and_rejects_stale_revisions() {
    let tmp = project();
    let dir = tmp.path();
    let file = dir.join("p.json");
    let rev = run(
        dir,
        &[
            "get",
            "p.json",
            "tracks.Bass.gain",
            "tracks.Bass.fx.trim.db",
        ],
    );
    let rev = rev["rev"].as_str().unwrap();
    let batch = r#"{"tracks.Bass.gain":-4,"tracks.Bass.fx.trim.db":-3}"#;
    let changed = invoke(
        dir,
        &["edit", "p.json", "--file", "-", "--if-rev", rev],
        batch,
        0,
    );
    assert_eq!(changed["operations"], 2);
    assert_ne!(changed["rev"], rev);
    let expected = SAMPLE
        .replace("gain\": -2", "gain\": -4")
        .replace("db\":-1", "db\":-3");
    assert_eq!(fs::read_to_string(&file).unwrap(), expected);
    let stale = invoke(
        dir,
        &["set", "p.json", "tracks.Bass.gain", "-5", "--if-rev", rev],
        "",
        1,
    );
    assert_eq!(stale["code"], "REV_CONFLICT");
    let invalid = invoke(
        dir,
        &[
            "edit",
            "p.json",
            "--ops",
            r#"{"tracks.Bass.gain":-6,"tracks.Bass.pan":9}"#,
        ],
        "",
        1,
    );
    assert_eq!(invalid["code"], "PARAM_OUT_OF_RANGE");
    assert_eq!(fs::read_to_string(&file).unwrap(), expected);
    assert_eq!(
        run(dir, &["history", "p.json"])["snapshots"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    run(
        dir,
        &["restore", "p.json", changed["backup"].as_str().unwrap()],
    );
    assert_eq!(fs::read_to_string(file).unwrap(), SAMPLE);
}

#[test]
fn generated_fx_ids_survive_a_named_edit_and_reorder() {
    let tmp = project();
    let d = tmp.path();
    let ir = run(d, &["show", "p.json", "--ir", "--track", "Bass"]);
    assert_eq!(ir["fx"][0]["id"], "hp_0");
    let path = "tracks.Bass.fx.hp_0.hz";
    assert_eq!(run(d, &["get", "p.json", path])["values"][path], 35);
    run(d, &["set", "p.json", path, "45"]);
    run(
        d,
        &[
            "patch",
            "p.json",
            "--ops",
            r#"[{"op":"move","from":"/tracks/Bass/fx/0","path":"/tracks/Bass/fx/1"}]"#,
        ],
    );
    assert_eq!(run(d, &["get", "p.json", path])["values"][path], 45);
    let raw = run(d, &["show", "p.json", "--track", "Bass"]);
    assert!(raw.get("pan").is_none());
    assert_eq!(raw["fx"][1]["id"], "hp_0");
}

#[test]
fn query_broken_projects_and_recover_with_structured_errors() {
    let tmp = project();
    let d = tmp.path();
    let mut broken: Value = serde_json::from_str(SAMPLE).unwrap();
    broken["tracks"]["Other"] = json!({"file":"missing.wav"});
    fs::write(d.join("broken.json"), broken.to_string()).unwrap();
    assert_eq!(
        run(d, &["show", "broken.json", "--track", "Bass"])["gain"],
        -2
    );
    assert_eq!(
        run(d, &["get", "broken.json", "tracks.Other.file"])["values"]["tracks.Other.file"],
        "missing.wav"
    );
    assert!(
        !invoke(d, &["check", "broken.json"], "", 1)["ok"]
            .as_bool()
            .unwrap()
    );
    let bad = invoke(d, &["set", "p.json", "tracks.Bass.pan", "3"], "", 1);
    assert_eq!(bad["code"], "PARAM_OUT_OF_RANGE");
    assert_eq!(bad["path"], "tracks.Bass.pan");
    assert_eq!(bad["expected"], json!([-1.0, 1.0]));
    assert_eq!(bad["actual"], 3.0);
    assert_eq!(
        invoke(d, &["show", "--unknown"], "", 2)["code"],
        "INVALID_ARGUMENT"
    );
    assert_eq!(
        invoke(d, &["get", "p.json", "tracks.X"], "", 1)["code"],
        "PATH_NOT_FOUND"
    );
    let patch = invoke(
        d,
        &[
            "patch",
            "p.json",
            "--ops",
            r#"[{"op":"replace","path":"/missing","value":1}]"#,
        ],
        "",
        1,
    );
    assert_eq!(patch["code"], "PATCH_FAILED");
    assert_eq!(patch["operation"], 0);
}

#[test]
fn schema_is_disjoint_and_fx_queries_are_scoped() {
    let tmp = project();
    let d = tmp.path();
    let schema = run(d, &["schema"]);
    for v in [1, 2] {
        let fmt = &schema["$defs"][format!("ProjectV{v}")]["properties"]["format"];
        assert_eq!(fmt["minimum"].as_f64(), Some(v as f64));
        assert_eq!(fmt["maximum"].as_f64(), Some(v as f64));
    }
    let fx = run(d, &["schema", "--type", "duck"]);
    assert_eq!(fx["properties"]["type"]["const"], "duck");
    assert!(fx["$defs"]["Param"].is_object());
    assert!(fx["$defs"].get("ProjectV2").is_none());

    // Modular node and prefixed schema queries also resolve cleanly.
    let node = run(d, &["schema", "--type", "fm_osc"]);
    assert_eq!(node["properties"]["type"]["const"], "fm_osc");
    assert!(node["$defs"]["SignalOrParam"].is_object());
    let node_w = run(d, &["schema", "--type", "node.width"]);
    assert_eq!(node_w["properties"]["type"]["const"], "width");
    assert!(node_w["properties"].get("low_hz").is_some());
    let fx_w = run(d, &["schema", "--type", "fx.width"]);
    assert_eq!(fx_w["properties"]["type"]["const"], "width");
    assert!(fx_w["properties"].get("low_hz").is_none());
    let inst = run(d, &["schema", "--type", "instrument.drum_rack"]);
    assert!(inst["properties"].get("pads").is_some());

    // Verify hints match validator for node.width.low_hz and note bend types stay compact.
    assert_eq!(
        run(d, &["describe", "node.width", "low_hz"])["limits"],
        "20..4000 Hz"
    );
    for ty in [
        "RichNoteSpec",
        "NoteBendInput",
        "NoteBendDetailedSpec",
        "FxChainSpec",
        "FxBranchSpec",
        "DynamicEqBandSpec",
        "MacroSpec",
        "MacroBindingSpec",
    ] {
        let info = run(d, &["describe", ty]);
        assert!(info.to_string().len() < 1200, "{ty} exceeded 1200B");
        assert!(info.get("use").is_some(), "{ty} missing tip");
    }
    for fx_name in [
        "fx_chain",
        "parallel",
        "multiband_split",
        "mid_side",
        "dynamic_eq",
        "eq",
    ] {
        let info = run(d, &["describe", &format!("fx.{fx_name}")]);
        assert!(
            info.to_string().len() < 1200,
            "fx.{fx_name} exceeded 1200B: {}",
            info.to_string().len()
        );
        assert!(info.get("use").is_some(), "fx.{fx_name} missing tip");
    }
    assert_eq!(run(d, &["describe", "eq", "oversample"])["limits"], "1|2");
    assert_eq!(
        run(d, &["describe", "dynamic_eq", "oversample"])["limits"],
        "1|2"
    );
}

#[test]
fn preview_has_identical_audio_with_scoped_telemetry_and_compact_stdout() {
    let tmp = project();
    let d = tmp.path();
    let normal = run(
        d,
        &[
            "render",
            "p.json",
            "-o",
            "a",
            "--mix-only",
            "--focus",
            "Bass",
        ],
    );
    let preview = run(
        d,
        &[
            "render",
            "p.json",
            "-o",
            "b",
            "--preview",
            "--focus",
            "Bass",
        ],
    );
    assert!(normal.to_string().len() < 1100);
    assert!(normal.get("tracks").is_none());
    assert_eq!(normal["mix"], preview["mix"]);
    assert_eq!(normal["fx_telemetry"], preview["fx_telemetry"]);
    assert_eq!(
        fs::read(d.join("a/mix.wav")).unwrap(),
        fs::read(d.join("b/mix.wav")).unwrap()
    );
    assert_eq!(
        run(d, &["report", "b", "--track", "Bass", "--fx", "trim"])["fx_id"],
        "trim"
    );
    let report: Value =
        serde_json::from_slice(&fs::read(d.join("b/report.json")).unwrap()).unwrap();
    assert_eq!(report["preview"], true);
    assert_eq!(report["tracks"], json!({}));
    assert!(
        run(d, &["report", "a/report.json", "--track", "Bass"])["analysis"]["bands"].is_object()
    );
    assert!(!d.join("b/tracks").exists());
}

#[test]
fn batch_resolves_aliases_before_mutation_and_keeps_unrelated_text() {
    let tmp = project();
    let dir = tmp.path();
    let alias = invoke(
        dir,
        &[
            "edit",
            "p.json",
            "--ops",
            r#"{"tracks.Bass.fx.1.db":-6,"tracks.Bass.fx.trim.db":-5}"#,
        ],
        "",
        1,
    );
    assert_eq!(alias["code"], "OVERLAPPING_PATHS");
    let parent = invoke(
        dir,
        &[
            "edit",
            "p.json",
            "--ops",
            r#"{"tracks.Bass.fx.1":{},"tracks.Bass.fx.trim.db":-5}"#,
        ],
        "",
        1,
    );
    assert_eq!(parent["code"], "OVERLAPPING_PATHS");
    run(
        dir,
        &[
            "edit",
            "p.json",
            "--ops",
            r#"{"tracks.Bass.fx.trim.id":"new_id","tracks.Bass.fx.trim.db":-2,"tracks.Bass.pan":0.25}"#,
        ],
    );
    let path = "tracks.Bass.fx.new_id.db";
    assert_eq!(run(dir, &["get", "p.json", path])["values"][path], -2);
    assert!(
        fs::read_to_string(dir.join("p.json"))
            .unwrap()
            .contains(r#""notes": [[0, 1, 48, 0.9]]"#)
    );
}

#[test]
fn concurrent_writers_with_same_rev_only_commit_once() {
    let tmp = project();
    let dir = tmp.path();
    let current = run(dir, &["get", "p.json", "bpm"]);
    let rev = current["rev"].as_str().unwrap();
    let spawn = |value: &str| {
        Command::new(env!("CARGO_BIN_EXE_desk"))
            .current_dir(dir)
            .args(["set", "p.json", "bpm", value, "--if-rev", rev])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    };
    let a = spawn("111");
    let b = spawn("122");
    let a = a.wait_with_output().unwrap();
    let b = b.wait_with_output().unwrap();
    assert_ne!(a.status.success(), b.status.success());
    let fail = if a.status.success() { b } else { a };
    let error: Value = serde_json::from_slice(&fail.stderr).unwrap();
    assert_eq!(error["code"], "REV_CONFLICT");
    assert_eq!(
        run(dir, &["history", "p.json"])["snapshots"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn init_in_current_directory_accepts_bare_filename() {
    let tmp = project();
    let dir = tmp.path();
    run(dir, &["render", "p.json", "--preview", "-o", "raw"]);
    for format in ["1", "2"] {
        let target = format!("song{format}.json");
        run(
            dir,
            &[
                "init",
                &target,
                "raw/mix.wav",
                "--bpm",
                "120",
                "--format",
                format,
            ],
        );
        run(dir, &["check", &target]);
        let doc: Value = serde_json::from_slice(&fs::read(dir.join(&target)).unwrap()).unwrap();
        assert_eq!(doc["tracks"]["mix"]["file"], "raw/mix.wav");
    }
}

#[test]
fn rendered_settings_survive_moving_project_with_relative_output() {
    let tmp = project();
    let dir = tmp.path();
    run(dir, &["render", "p.json", "--preview", "-o", "assets"]);
    run(
        dir,
        &[
            "init",
            "session/song.json",
            "assets/mix.wav",
            "--bpm",
            "120",
        ],
    );
    run(
        dir,
        &[
            "render",
            "session/song.json",
            "--preview",
            "-o",
            "takes/first",
        ],
    );
    let doc: Value =
        serde_json::from_slice(&fs::read(dir.join("takes/first/settings.json")).unwrap()).unwrap();
    assert_eq!(doc["tracks"]["mix"]["file"], "../../assets/mix.wav");
    let moved = tempfile::tempdir().unwrap();
    for name in ["assets", "takes"] {
        fs::rename(dir.join(name), moved.path().join(name)).unwrap();
    }
    run(moved.path(), &["check", "takes/first/settings.json"]);
}

#[test]
fn partial_freeze_keeps_unfrozen_assets_relative() {
    let tmp = project();
    let dir = tmp.path();
    run(dir, &["render", "p.json", "--preview", "-o", "assets"]);
    let mut doc: Value = serde_json::from_str(SAMPLE).unwrap();
    doc["tracks"]["Dry"] = json!({"file":"assets/mix.wav"});
    fs::write(dir.join("two.json"), doc.to_string()).unwrap();
    run(
        dir,
        &["freeze", "two.json", "--tracks", "Bass", "-o", "print"],
    );
    let frozen: Value =
        serde_json::from_slice(&fs::read(dir.join("print/frozen.json")).unwrap()).unwrap();
    assert_eq!(frozen["tracks"]["Dry"]["file"], "../assets/mix.wav");
    assert_eq!(frozen["tracks"]["Bass"]["file"], "audio/Bass.wav");
    run(dir, &["check", "print/frozen.json"]);
}

#[test]
fn guide_is_bounded_and_every_recipe_renders_without_the_repository() {
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();
    assert!(run(d, &["guide"]).to_string().len() < 1024);
    let names = run(d, &["list", "examples"]);
    for name in names.as_array().unwrap() {
        let id = name.as_str().unwrap();
        let file = format!("{id}.json");
        run(d, &["examples", id, "-o", &file]);
        let expected = fs::read(d.join(&file)).unwrap();
        invoke(d, &["examples", id, "-o", &file], "", 1);
        assert_eq!(fs::read(d.join(&file)).unwrap(), expected);
        run(d, &["check", &file]);
        run(d, &["render", &file, "--preview", "--no-cache", "-o", id]);
        let t = run(d, &["report", id, "--timing"]);
        assert!(t["timing_ms"]["asset_decode"].is_number());
        assert!(t["range"]["sim_frames"].as_u64().unwrap() > 0);
    }
    assert!(!d.join(".stemdesk-cache").exists());
}

#[test]
fn compact_descriptions_cover_schema_and_resolve_collisions() {
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();
    for (group, prefix) in [
        ("nodes", "node"),
        ("instruments", "instrument"),
        ("fx", "fx"),
    ] {
        let list = run(d, &["list", group]);
        assert!(!list.as_array().unwrap().is_empty());
        for id in list.as_array().unwrap() {
            let name = format!("{prefix}.{}", id.as_str().unwrap());
            let info = run(d, &["describe", &name]);
            assert!(info["fields"].is_object(), "{name}");
            assert_eq!(info["kind"], prefix);
            assert!(info.to_string().len() < 1200, "{name}");
            if prefix == "fx"
                && let Some(fx) = info.get("example")
            {
                let mut p: Value = serde_json::from_str(SAMPLE).unwrap();
                p["tracks"]["Bass"]["fx"] = json!([fx]);
                if id == "duck" {
                    p["tracks"]["Kick"] = json!({"notes":[[0,1,36,1]],"stack":{"voices":[[0,0.2,0]],"harmonics":[1]}});
                }
                fs::write(d.join("demo.json"), p.to_string()).unwrap();
                run(d, &["check", "demo.json"]);
            }
        }
    }
    let single = run(d, &["describe", "compressor", "attack"]);
    assert_eq!(single["default"], 5.0);
    assert_eq!(single["automatable"], true);
    assert!(single.to_string().len() < 300);
    assert_eq!(run(d, &["describe", "room", "wet"])["default"], 0.18);
    assert_eq!(
        invoke(d, &["describe", "room", "bogus"], "", 1)["code"],
        "UNKNOWN_FIELD"
    );
}

#[test]
fn cache_budget_dry_run_and_non_cache_files() {
    let tmp = project();
    let d = tmp.path();
    run(
        d,
        &[
            "render",
            "p.json",
            "-o",
            "off",
            "--preview",
            "--cache-mib",
            "0",
        ],
    );
    assert!(!d.join(".stemdesk-cache").exists());
    run(
        d,
        &[
            "render",
            "p.json",
            "-o",
            "cold",
            "--preview",
            "--cache-mib",
            "2",
        ],
    );
    let usage = run(d, &["cache", "stats", "p.json"]);
    let size = usage["total"]["bytes"].as_u64().unwrap();
    assert!(size > 0 && size <= 2 << 20);
    let dir = d.join(format!(
        ".stemdesk-cache/v{}/a/ab",
        stemdesk_engine::cache::ENGINE_CACHE_VERSION
    ));
    fs::create_dir_all(&dir).unwrap();
    let fake = dir.join(format!("ab{}.sdcache", "0".repeat(62)));
    fs::write(&fake, b"this is unrelated").unwrap();
    let keep = dir.join("song.wav");
    fs::write(&keep, b"audio").unwrap();
    let args = ["cache", "prune", "p.json", "--max-mib", "0"];
    let plan = run(d, &args);
    assert_eq!(plan["selected"]["bytes"], size);
    assert_eq!(plan["skipped"], 1);
    assert_eq!(run(d, &args), plan);
    let actual = run(
        d,
        &["cache", "prune", "p.json", "--max-mib", "0", "--apply"],
    );
    assert_eq!(plan["selected"], actual["selected"]);
    assert_eq!(run(d, &args)["selected"]["bytes"], 0);
    assert!(fake.exists() && keep.exists());
    assert_eq!(
        fs::read(d.join("off/mix.wav")).unwrap(),
        fs::read(d.join("cold/mix.wav")).unwrap()
    );
}

#[test]
fn migrate_checks_equivalence_and_view_filters_audition_channels() {
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();
    let raw = include_str!("../../../examples/tone.json");
    fs::write(d.join("tone.json"), raw).unwrap();
    let plan = run(d, &["migrate", "tone.json", "--dry-run"]);
    assert_eq!(plan["room_conv"], 1);
    assert_eq!(fs::read_dir(d).unwrap().count(), 1);
    run(d, &["migrate", "tone.json", "-o", "v2.json"]);
    let v2: Value = serde_json::from_slice(&fs::read(d.join("v2.json")).unwrap()).unwrap();
    assert_eq!(v2["buses"]["Room"]["fx"][0]["mode"], "conv");
    invoke(d, &["migrate", "tone.json", "-o", "tone.json"], "", 1);
    assert_eq!(fs::read_to_string(d.join("tone.json")).unwrap(), raw);
    let subset = run(d, &["view", "v2.json", "--only", "Tone", "--single-file"]);
    assert_eq!(subset["buses"], 0);
    assert_eq!(subset["audio_channels"], 2);
    let html = fs::read_to_string(d.join("v2.html")).unwrap();
    assert_eq!(html.matches("type=\"audio/flac\"").count(), 2);
    invoke(d, &["view", "v2.json", "--only", "absent"], "", 1);
}

#[test]
fn explain_distinguishes_dry_sidechains_from_post_fx() {
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();
    run(d, &["examples", "sidechain", "-o", "p.json"]);
    let args = ["explain-cache", "p.json", "--changed", "Pulse"];
    assert_eq!(run(d, &args)["affected"], json!(["Pulse", "master"]));
    let mut source = args.to_vec();
    source.push("--source");
    assert_eq!(
        run(d, &source)["affected"],
        json!(["Air", "Pad", "Pulse", "master"])
    );
}

#[test]
fn iterate_commits_only_after_render_and_delta_matches_saved_reports() {
    let dir = project();
    let d = dir.path();
    run(d, &["render", "p.json", "--preview", "-o", "a"]);
    let old = run(d, &["get", "p.json", "tracks.Bass.gain"]);
    let rev = old["rev"].as_str().unwrap();
    let edit = r#"{"tracks.Bass.fx.trim.db":-5}"#;
    let result = invoke(
        d,
        &[
            "iterate",
            "p.json",
            "--file",
            "-",
            "--if-rev",
            rev,
            "--compare",
            "a",
            "--focus",
            "Bass",
            "-o",
            "b",
        ],
        edit,
        0,
    );
    assert_ne!(result["rev"], rev);
    assert_eq!(result["path"], "b/mix.wav");
    let diff = run(d, &["report", "b", "--compare", "a", "--track", "Bass"]);
    assert_eq!(diff, result["delta"]);
    assert_eq!(diff["fx"]["trim"]["output_rms_dbfs"], -4.0);
    assert!(diff["fx"].get("hp_0").is_none());
    assert_eq!(run(d, &["report", "a", "--compare", "a"]), json!({}));
    let stale = invoke(
        d,
        &[
            "iterate", "p.json", "--edit", edit, "--if-rev", rev, "-o", "failed",
        ],
        "",
        1,
    );
    assert_eq!(stale["code"], "REV_CONFLICT");
    assert!(!d.join("failed").exists());
    run(
        d,
        &["restore", "p.json", result["backup"].as_str().unwrap()],
    );
    assert_eq!(fs::read_to_string(d.join("p.json")).unwrap(), SAMPLE);
    let previous = run(
        d,
        &[
            "iterate",
            "p.json",
            "--edit",
            edit,
            "--preview",
            "--compare",
            "previous",
            "--focus",
            "Bass",
            "-o",
            "c",
        ],
    );
    assert_eq!(previous["delta"], diff);
    assert_eq!(
        fs::read(d.join("b/mix.wav")).unwrap(),
        fs::read(d.join("c/mix.wav")).unwrap()
    );
}

#[test]
fn failed_iteration_preserves_project_and_rejects_incompatible_comparisons() {
    let dir = project();
    let d = dir.path();
    run(d, &["render", "p.json", "--preview", "-o", "base"]);
    let bad = invoke(
        d,
        &[
            "iterate",
            "p.json",
            "--edit",
            r#"{"bpm":140}"#,
            "--compare",
            "base",
            "-o",
            "bad",
        ],
        "",
        1,
    );
    assert_eq!(bad["code"], "RANGE_MISMATCH");
    for edit in [
        r#"{"tracks.Bass.fx.0.hz":900000}"#,
        r#"{"master.gain":-120,"tracks.Bass.mute":true}"#,
        r#"{"tracks.Bass.fx":[],"tracks.Bass.fx.trim.db":-2}"#,
    ] {
        invoke(
            d,
            &["iterate", "p.json", "--edit", edit, "-o", "bad"],
            "",
            1,
        );
    }
    assert!(!d.join("bad").exists());
    assert_eq!(fs::read_to_string(d.join("p.json")).unwrap(), SAMPLE);
}

#[test]
fn batch_is_read_only_independent_and_exactly_matches_individual_ab() {
    let dir = project();
    let d = dir.path();
    let variants = r#"[{"tracks.Bass.gain":-3},{"tracks.Bass.fx.trim.db":-6}]"#;
    let batch = run(
        d,
        &[
            "batch-ab",
            "p.json",
            "--variants",
            variants,
            "-o",
            "sweep",
            "--focus",
            "Bass",
        ],
    );
    assert_eq!(fs::read_to_string(d.join("p.json")).unwrap(), SAMPLE);
    assert!(!d.join(".history").exists());
    assert_eq!(batch["pairs"][1]["ab"], "v2.wav");
    assert_eq!(
        run(d, &["get", "sweep/v2/settings.json", "tracks.Bass.gain"])["values"]["tracks.Bass.gain"],
        -2.0
    );
    let fresh = run(d, &["report", "sweep/v2"]);
    assert_eq!(
        Path::new(fresh["path"].as_str().unwrap()),
        Path::new("sweep/v2/mix.wav")
    );
    let delta = run(
        d,
        &[
            "report",
            "sweep/v2",
            "--compare",
            "sweep/base",
            "--track",
            "Bass",
            "--fx",
            "trim",
        ],
    );
    assert_eq!(delta, batch["pairs"][1]["delta"]);
    run(
        d,
        &[
            "ab",
            "sweep/base/mix.wav",
            "sweep/v2/mix.wav",
            "-o",
            "pair.wav",
        ],
    );
    assert_eq!(
        fs::read(d.join("pair.wav")).unwrap(),
        fs::read(d.join("sweep/v2.wav")).unwrap()
    );
    run(
        d,
        &[
            "batch-ab",
            "p.json",
            "--variants",
            variants,
            "-o",
            "fresh",
            "--no-cache",
        ],
    );
    for n in [
        "v1.wav",
        "v2.wav",
        "base/mix.wav",
        "v1/mix.wav",
        "v2/mix.wav",
    ] {
        assert_eq!(
            fs::read(d.join("sweep").join(n)).unwrap(),
            fs::read(d.join("fresh").join(n)).unwrap()
        );
    }
    invoke(
        d,
        &["batch-ab", "p.json", "--variants", variants, "-o", "sweep"],
        "",
        1,
    );
}

#[test]
fn invalid_variant_does_not_publish_partial_batch() {
    let dir = project();
    let d = dir.path();
    invoke(
        d,
        &["batch-ab", "p.json", "--file", "-", "-o", "ab"],
        r#"[{"tracks.Bass.gain":-6},{"bars":2}]"#,
        1,
    );
    assert!(!d.join("ab").exists());
    assert_eq!(fs::read_to_string(d.join("p.json")).unwrap(), SAMPLE);
    assert!(!fs::read_dir(d).unwrap().any(|e| {
        e.unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".batch-")
    }));
}

#[test]
fn check_topology_undo_and_edit_dry_run_delete() {
    let tmp = project();
    let d = tmp.path();
    let file = d.join("p.json");

    let check = run(d, &["check", "p.json"]);
    let get = run(d, &["get", "p.json", "bpm"]);
    assert_eq!(check["rev"], get["rev"]);
    assert_eq!(check["track_details"]["Bass"]["source"], "stack");
    assert_eq!(check["track_details"]["Bass"]["output"], "master");
    assert_eq!(
        check["track_details"]["Bass"]["fx"],
        json!(["hp_0", "trim"])
    );

    // Dry-run edit validates and diffs without writing or snapshotting.
    let dry = run(
        d,
        &[
            "edit",
            "p.json",
            "--ops",
            r#"{"tracks.Bass.gain":-6}"#,
            "--delete",
            "tracks.Bass.fx.trim",
            "--dry-run",
            "--if-rev",
            check["rev"].as_str().unwrap(),
        ],
    );
    assert_eq!(dry["dry_run"], true);
    assert_eq!(dry["valid"], true);
    assert_eq!(dry["operations"], 2);
    assert!(!dry["changes"].as_array().unwrap().is_empty());
    assert_eq!(fs::read_to_string(&file).unwrap(), SAMPLE);
    assert!(!d.join(".history").exists());

    // Real edit with --delete removes named FX slot; desk save does not break desk undo.
    let applied = run(
        d,
        &[
            "edit",
            "p.json",
            "--ops",
            r#"{"tracks.Bass.gain":-6}"#,
            "--delete",
            "tracks.Bass.fx.trim",
        ],
    );
    assert_eq!(applied["deleted"], 1);
    let after = run(d, &["check", "p.json"]);
    assert_eq!(after["track_details"]["Bass"]["fx"], json!(["hp_0"]));

    run(d, &["save", "p.json", "checkpoint"]);
    let undone = run(d, &["undo", "p.json"]);
    assert!(
        undone["restored"]
            .as_str()
            .unwrap()
            .ends_with("-before_edit")
    );
    assert_eq!(fs::read_to_string(&file).unwrap(), SAMPLE);
}

#[test]
fn analyze_bars_slices_audio_and_preserves_native_sample_rate_for_ref_diff_and_ab() {
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();

    // 4-bar 44.1 kHz project: bar 1 quiet (C3), bar 3 loud (C4), bars 2 & 4 silent.
    let proj = json!({
        "format": 2,
        "sample_rate": 44100,
        "bpm": 120,
        "bars": 4,
        "tracks": {
            "Lead": {
                "gain": -3,
                "stack": {"voices": [[0, 0.25, 0]], "harmonics": [1.0]},
                "notes": [
                    [0.0, 3.5, 48, 0.25],
                    [8.0, 3.5, 60, 0.95]
                ]
            },
            "Pad": {
                "gain": -6,
                "stack": {"voices": [[0, 0.25, 0]], "harmonics": [1.0]},
                "notes": [
                    [0.0, 3.5, 48, 0.25],
                    [8.0, 3.5, 60, 0.90]
                ]
            }
        }
    });
    fs::write(d.join("sr44.json"), proj.to_string()).unwrap();
    run(d, &["render", "sr44.json", "--mix-only", "-o", "full"]);

    // Compact report sub-queries avoid loading raw report.json.
    let masking = run(d, &["report", "full", "--masking"]);
    assert!(masking["masking_clashes"].is_array());
    let peaks = run(d, &["report", "full", "--peaks"]);
    assert_eq!(peaks["peak_location"]["bar"], 3);
    assert!(peaks["channels"]["Lead"].is_object());
    let bars = run(d, &["report", "full", "--bars"]);
    assert_eq!(bars["per_bar"].as_array().unwrap().len(), 4);
    let summary = run(d, &["report", "full", "--tracks-summary"]);
    assert!(summary["tracks"]["Lead"]["lufs_i"].is_number());
    assert!(summary["master"]["lufs_i"].is_number());

    // Native 44.1 kHz preserved (4 bars @ 120 BPM = 8.0s = 352,800 frames; NOT 384,000 @ 48 kHz).
    let whole = run(d, &["analyze", "full/mix.wav", "--bpm", "120", "--full"]);
    assert_eq!(whole["frames"], 352_800);
    assert!(whole["bands"]["bass"]["mono_loss_db"].is_number());

    // --bars 3..4 MUST slice ONLY bar 3 (88,200 frames), report bar 3 peak, and be louder than bar 1..2!
    let bar1 = run(
        d,
        &[
            "analyze",
            "full/mix.wav",
            "--bpm",
            "120",
            "--bars",
            "1..2",
            "--detailed-bars",
        ],
    );
    let bar3 = run(
        d,
        &[
            "analyze",
            "full/mix.wav",
            "--bpm",
            "120",
            "--bars",
            "3..4",
            "--detailed-bars",
        ],
    );
    assert_eq!(bar1["frames"], 88_200);
    assert_eq!(bar3["frames"], 88_200);
    assert_eq!(bar3["peak_location"]["bar"], 3);
    assert_eq!(bar3["per_bar"][0]["bar"], 3);
    assert!(
        bar3["lufs_i"].as_f64().unwrap() > bar1["lufs_i"].as_f64().unwrap() + 6.0,
        "bar 3 must be much louder than bar 1: bar3={bar3} bar1={bar1}"
    );

    // --start-sec / --duration-sec slicing works natively without FFmpeg.
    let sec_slice = run(
        d,
        &[
            "analyze",
            "full/mix.wav",
            "--start-sec",
            "4.0",
            "--duration-sec",
            "2.0",
        ],
    );
    assert_eq!(sec_slice["frames"], 88_200);
    assert_eq!(sec_slice["lufs_i"], bar3["lufs_i"]);

    // Render a 2-bar excerpt and compare/AB against the 4-bar file via aligned offsets!
    run(
        d,
        &[
            "render",
            "sr44.json",
            "--preview",
            "--bars",
            "3..5",
            "-o",
            "drop",
        ],
    );
    let rd = run(
        d,
        &[
            "ref-diff",
            "drop/mix.wav",
            "full/mix.wav",
            "--mix-start",
            "0",
            "--ref-start",
            "4.0",
            "--seconds",
            "2.0",
            "--bpm",
            "120",
            "--by-bar",
        ],
    );
    assert!(rd["lufs_delta"].as_f64().unwrap().abs() < 0.2);
    assert_eq!(rd["windows"].as_array().unwrap().len(), 1);
    assert!(rd["diagnostics"].as_array().unwrap().is_empty());

    let ab = run(
        d,
        &[
            "ab",
            "full/mix.wav",
            "drop/mix.wav",
            "--a-start",
            "4.0",
            "--b-start",
            "0",
            "--seconds",
            "2.0",
            "-o",
            "aligned-ab.wav",
        ],
    );
    assert!((ab["b_start"].as_f64().unwrap() - 2.5).abs() < 0.01);
    // Verify aligned-ab.wav stayed at 44.1 kHz (2.0 + 0.5 + 2.0 = 4.5s = 198,450 frames).
    let ab_info = run(d, &["analyze", "aligned-ab.wav"]);
    assert_eq!(ab_info["frames"], 198_450);
}

#[test]
fn phase2_containers_macros_ghost_output_check_and_branch_edits() {
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();

    let proj = json!({
        "format": 2,
        "bpm": 128,
        "bars": 2,
        "fx_chains": {
            "grit": {
                "params": { "drive": "sat.drive" },
                "fx": [
                    { "id": "hp", "type": "hp", "hz": 140 },
                    { "id": "sat", "type": "saturate", "drive": 6 }
                ]
            }
        },
        "macros": {
            "energy": {
                "value": 0.4,
                "bindings": [
                    { "target": "tracks.Bass.fx.rack.branches.dirt.gain", "min": -18, "max": -6 }
                ]
            }
        },
        "tracks": {
            "GhostKey": {
                "output": "none",
                "stack": { "voices": [[0, 0.5, 0]], "harmonics": [1] },
                "notes": [[0, 0.25, 36, 1], [2, 0.25, 36, 1]]
            },
            "Bass": {
                "gain": -3,
                "stack": { "voices": [[0, 0.35, 0]], "harmonics": [1, 0.5] },
                "notes": [[0, 4, 38, 0.9]],
                "macros": {
                    "tilt": {
                        "value": 0.5,
                        "bindings": [
                            { "target": "tracks.Bass.fx.ms.side.gain", "min": -3, "max": 3 }
                        ]
                    }
                },
                "fx": [
                    {
                        "id": "sc_deq",
                        "type": "dynamic_eq",
                        "key": "GhostKey",
                        "oversample": 2,
                        "bands": [{ "hz": 90, "q": 1.4, "threshold_db": -28, "range_db": -8 }]
                    },
                    {
                        "id": "rack",
                        "type": "parallel",
                        "dry_db": 0,
                        "branches": [
                            { "id": "dirt", "gain": -12, "fx": [{ "type": "fx_chain", "name": "grit", "params": { "drive": 8 } }] },
                            { "gain": -15, "fx": [{ "type": "saturate", "drive": 3 }] }
                        ]
                    },
                    {
                        "id": "ms",
                        "type": "mid_side",
                        "side": { "gain": 0, "fx": [{ "type": "hp", "hz": 160 }] }
                    }
                ]
            }
        }
    });
    // Track-scoped macro target uses relative path "fx.ms.side.gain".
    let mut proj = proj;
    proj["tracks"]["Bass"]["macros"]["tilt"]["bindings"][0]["target"] = json!("fx.ms.side.gain");
    fs::write(
        d.join("p2.json"),
        serde_json::to_string_pretty(&proj).unwrap(),
    )
    .unwrap();

    let check = run(d, &["check", "p2.json"]);
    assert_eq!(check["track_details"]["GhostKey"]["output"], "none");
    assert_eq!(check["track_details"]["Bass"]["output"], "master");
    assert_eq!(check["track_details"]["Bass"]["macros"], json!(["tilt"]));
    assert_eq!(check["fx_chains"], json!(["grit"]));
    assert_eq!(check["macros"], json!(["energy"]));

    // Read & edit named branch, synthesized branch_1 + inner saturate_0, fx_chain, and macros!
    let got = run(
        d,
        &[
            "get",
            "p2.json",
            "macros.energy.value",
            "tracks.Bass.fx.rack.branches.dirt.gain",
            "tracks.Bass.fx.rack.branches.branch_1.fx.saturate_0.drive",
            "fx_chains.grit.fx.sat.drive",
        ],
    );
    assert_eq!(got["values"]["macros.energy.value"], 0.4);
    assert_eq!(got["values"]["tracks.Bass.fx.rack.branches.dirt.gain"], -12);
    assert_eq!(
        got["values"]["tracks.Bass.fx.rack.branches.branch_1.fx.saturate_0.drive"],
        3
    );
    assert_eq!(got["values"]["fx_chains.grit.fx.sat.drive"], 6);

    run(
        d,
        &[
            "edit",
            "p2.json",
            "--if-rev",
            got["rev"].as_str().unwrap(),
            "--ops",
            r#"{"macros.energy.value":0.8,"tracks.Bass.fx.rack.branches.branch_1.fx.saturate_0.drive":5,"fx_chains.grit.fx.sat.drive":9}"#,
        ],
    );
    let after = run(
        d,
        &[
            "get",
            "p2.json",
            "macros.energy.value",
            "tracks.Bass.fx.rack.branches.branch_1.id",
            "tracks.Bass.fx.rack.branches.branch_1.fx.saturate_0.id",
            "tracks.Bass.fx.rack.branches.branch_1.fx.saturate_0.drive",
            "fx_chains.grit.fx.sat.drive",
        ],
    );
    assert_eq!(after["values"]["macros.energy.value"], 0.8);
    assert_eq!(
        after["values"]["tracks.Bass.fx.rack.branches.branch_1.id"],
        "branch_1"
    );
    assert_eq!(
        after["values"]["tracks.Bass.fx.rack.branches.branch_1.fx.saturate_0.id"],
        "saturate_0"
    );
    assert_eq!(
        after["values"]["tracks.Bass.fx.rack.branches.branch_1.fx.saturate_0.drive"],
        5
    );
    assert_eq!(after["values"]["fx_chains.grit.fx.sat.drive"], 9);

    // Render preview end-to-end (ghost output + dynamic_eq + parallel + fx_chain + mid_side + macros)!
    let rendered = run(
        d,
        &[
            "render",
            "p2.json",
            "--preview",
            "--focus",
            "Bass",
            "-o",
            "out",
        ],
    );
    assert!(rendered["mix"]["lufs_i"].as_f64().is_some());
    assert!(rendered["fx_telemetry"].is_array());
}

#[test]
fn report_coverage_distinguishes_preview_skipped_from_measured_empty_and_unknown_channel() {
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();
    let proj = json!({
        "format": 2,
        "bpm": 120,
        "bars": 2,
        "tracks": {
            "Bass": {
                "gain": -3,
                "stack": {"voices": [[0, 0.25, 0]], "harmonics": [1.0]},
                "notes": [[0.0, 2.0, 48, 0.9], [4.0, 2.0, 50, 0.9]],
                "fx": [{"id": "trim", "type": "gain", "db": -1}]
            },
            "MutedPad": {
                "mute": true,
                "stack": {"voices": [[0, 0.2, 0]], "harmonics": [1.0]},
                "notes": [[0.0, 4.0, 60, 0.8]]
            }
        }
    });
    fs::write(d.join("cov.json"), proj.to_string()).unwrap();

    // 1. Preview render on bars 1..2 with --focus Bass
    run(
        d,
        &[
            "render",
            "cov.json",
            "--preview",
            "--bars",
            "1..2",
            "--focus",
            "Bass",
            "-o",
            "prev",
        ],
    );
    let mask_prev = run(d, &["report", "prev", "--masking"]);
    assert_eq!(mask_prev["status"], "skipped_in_preview");
    assert_eq!(mask_prev["masking_clashes"], json!([]));
    assert!(mask_prev["hint"].as_str().unwrap().contains("--bars 1..2"));

    // Valid track skipped in preview -> MEASUREMENT_UNAVAILABLE (not TRACK_NOT_FOUND!)
    let unavail = invoke(d, &["report", "prev", "--track", "Bass"], "", 1);
    assert_eq!(unavail["code"], "MEASUREMENT_UNAVAILABLE");
    assert!(unavail["hint"].as_str().unwrap().contains("--bars 1..2"));

    // Muted track -> MEASUREMENT_UNAVAILABLE
    let muted_err = invoke(d, &["report", "prev", "--track", "MutedPad"], "", 1);
    assert_eq!(muted_err["code"], "MEASUREMENT_UNAVAILABLE");

    // Genuinely unknown channel -> TRACK_NOT_FOUND
    let unknown = invoke(d, &["report", "prev", "--track", "NoSuchTrack"], "", 1);
    assert_eq!(unknown["code"], "TRACK_NOT_FOUND");

    // --track Bass --fx trim still succeeds in preview!
    let fx_tel = run(d, &["report", "prev", "--track", "Bass", "--fx", "trim"]);
    assert_eq!(fx_tel["fx_id"], "trim");

    let bars_prev = run(d, &["report", "prev", "--bars"]);
    assert_eq!(bars_prev["status"], "skipped_in_preview");
    assert!(bars_prev["hint"].as_str().unwrap().contains("--bars 1..2"));

    let sum_prev = run(d, &["report", "prev", "--tracks-summary"]);
    assert_eq!(sum_prev["status"], "skipped_in_preview");
    assert_eq!(sum_prev["skipped_tracks"], json!(["Bass"]));

    // 2. Measured silent mix -> status == "measured_empty" (not skipped!)
    let silent = json!({
        "format": 2,
        "bpm": 120,
        "bars": 1,
        "tracks": {
            "A": {
                "gain": -120,
                "stack": {"voices": [[0, 0.2, 0]], "harmonics": [1.0]},
                "notes": [[0.0, 1.0, 48, 0.5]]
            },
            "B": {
                "gain": -120,
                "stack": {"voices": [[0, 0.2, 0]], "harmonics": [1.0]},
                "notes": [[0.0, 1.0, 60, 0.5]]
            }
        }
    });
    fs::write(d.join("silent.json"), silent.to_string()).unwrap();
    run(d, &["render", "silent.json", "--mix-only", "-o", "sil"]);
    let mask_sil = run(d, &["report", "sil", "--masking"]);
    assert_eq!(mask_sil["status"], "measured_empty");
    assert_eq!(mask_sil["masking_clashes"], json!([]));

    // Non-verbose per-track --bars gives skipped_non_verbose + --verbose-report hint
    let track_bars = run(d, &["report", "sil", "--track", "A", "--bars"]);
    assert_eq!(track_bars["status"], "skipped_non_verbose");
    assert!(
        track_bars["hint"]
            .as_str()
            .unwrap()
            .contains("--verbose-report")
    );
}

#[test]
fn macro_ownership_warnings_get_effective_and_pcm_check() {
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();

    // Exact sidechain-macro repro: shared macro controls BOTH tracks.Pad.fx.pump.depth and tracks.Pad.fx.open.hz
    let proj = json!({
        "format": 2,
        "bpm": 120,
        "bars": 2,
        "macros": {
            "energy": {
                "value": [[0.0, 0.2], [4.0, 0.8]],
                "bindings": [
                    {"target": "tracks.Pad.fx.pump.depth", "min": 2.0, "max": 12.0},
                    {"target": "tracks.Pad.fx.open.hz", "min": 400.0, "max": 2400.0}
                ]
            }
        },
        "tracks": {
            "Pulse": {
                "output": "none",
                "stack": {"voices": [[0, 0.5, 0]], "harmonics": [1.0]},
                "notes": [[0.0, 0.25, 36, 1.0], [1.0, 0.25, 36, 1.0], [2.0, 0.25, 36, 1.0], [3.0, 0.25, 36, 1.0]]
            },
            "Pad": {
                "gain": -3,
                "stack": {"voices": [[0, 0.3, 0]], "harmonics": [1.0, 0.6, 0.3]},
                "notes": [[0.0, 8.0, 60, 0.9]],
                "fx": [
                    {"id": "pump", "type": "duck", "key": "Pulse", "depth": 4.0, "threshold": -30},
                    {"id": "open", "type": "lp", "hz": 800.0}
                ]
            }
        }
    });
    fs::write(
        d.join("m.json"),
        serde_json::to_string_pretty(&proj).unwrap(),
    )
    .unwrap();

    // get --effective --beat 2.0 on macro-bound param, omitted default, and invalid path
    let eff = run(
        d,
        &[
            "get",
            "m.json",
            "--effective",
            "--beat",
            "2.0",
            "tracks.Pad.fx.pump.depth",
            "tracks.Pad.pan",
            "tracks.Pad.fx.pump.wet",
        ],
    );
    let depth = &eff["values"]["tracks.Pad.fx.pump.depth"];
    assert_eq!(depth["source"], "macro");
    assert_eq!(depth["authored"], 4.0);
    assert_eq!(depth["controlled_by"], "macros.energy");
    assert_eq!(depth["other_targets"], 1);
    assert!((depth["value_at_beat"].as_f64().unwrap() - 7.0).abs() < 0.05);

    let pan = &eff["values"]["tracks.Pad.pan"];
    assert_eq!(pan["source"], "default");
    assert_eq!(pan["authored"], Value::Null);
    assert_eq!(pan["effective"], 0.0);

    let wet = &eff["values"]["tracks.Pad.fx.pump.wet"];
    assert_eq!(wet["source"], "default");
    assert_eq!(wet["effective"], 1.0);

    let bad = invoke(
        d,
        &["get", "m.json", "--effective", "tracks.Pad.fx.pump.bogus"],
        "",
        1,
    );
    assert_eq!(bad["code"], "UNKNOWN_PATH");

    // set & edit --dry-run emit OVERRIDDEN_BY_MACRO while keeping authored writes legal & macro untouched
    let set_res = run(d, &["set", "m.json", "tracks.Pad.fx.pump.depth", "9.0"]);
    assert_eq!(set_res["warnings"][0]["code"], "OVERRIDDEN_BY_MACRO");
    assert_eq!(set_res["warnings"][0]["controlled_by"], "macros.energy");
    assert_eq!(set_res["warnings"][0]["other_targets"], 1);
    assert_eq!(
        run(d, &["get", "m.json", "tracks.Pad.fx.pump.depth"])["values"]["tracks.Pad.fx.pump.depth"],
        9.0
    );

    let dry_res = run(
        d,
        &[
            "edit",
            "m.json",
            "--dry-run",
            "--ops",
            r#"{"tracks.Pad.fx.open.hz":1200}"#,
        ],
    );
    assert_eq!(dry_res["warnings"][0]["code"], "OVERRIDDEN_BY_MACRO");

    // iterate --compare previous --pcm-check on macro-bound param: warns AND proves audio_identical == true!
    let iter_noop = run(
        d,
        &[
            "iterate",
            "m.json",
            "--edit",
            r#"{"tracks.Pad.fx.pump.depth":11.0}"#,
            "--compare",
            "previous",
            "--pcm-check",
            "--focus",
            "Pad",
            "-o",
            "it_macro",
        ],
    );
    assert_eq!(iter_noop["delta"]["audio_identical"], true);
    assert!(
        iter_noop["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["code"] == "OVERRIDDEN_BY_MACRO")
    );

    // Editing the controlling macro actually changes audio -> audio_identical == false!
    let iter_real = run(
        d,
        &[
            "iterate",
            "m.json",
            "--edit",
            r#"{"macros.energy.value":0.95}"#,
            "--compare",
            "it_macro",
            "--pcm-check",
            "-o",
            "it_real",
        ],
    );
    assert_eq!(iter_real["delta"]["audio_identical"], false);
    assert!(iter_real["delta"]["pcm_diff_frames"].as_u64().unwrap() > 0);

    // Standalone report --compare --pcm-check agrees!
    let rep_cmp = run(
        d,
        &["report", "it_real", "--compare", "it_macro", "--pcm-check"],
    );
    assert_eq!(rep_cmp["audio_identical"], false);

    // batch-ab also emits per-pair OVERRIDDEN_BY_MACRO warnings and supports --pcm-check
    let batch_res = run(
        d,
        &[
            "batch-ab",
            "m.json",
            "--pcm-check",
            "--variants",
            r#"[{"tracks.Pad.fx.pump.depth":3.0},{"macros.energy.value":0.1}]"#,
            "-o",
            "b_macro",
        ],
    );
    assert_eq!(
        batch_res["pairs"][0]["warnings"][0]["code"],
        "OVERRIDDEN_BY_MACRO"
    );
    assert_eq!(batch_res["pairs"][0]["delta"]["audio_identical"], true);
    assert!(batch_res["pairs"][1].get("warnings").is_none());
    assert_eq!(batch_res["pairs"][1]["delta"]["audio_identical"], false);
}

#[test]
fn ref_diff_by_bar_top_k_metrics_and_iterate_from_batch_promotion() {
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();

    // 4-bar ref vs mix where bar 2 has a loud bass mismatch and bar 4 has a high-band mismatch.
    let ref_proj = json!({
        "format": 2,
        "bpm": 120,
        "bars": 4,
        "tracks": {
            "Tone": {
                "gain": -6,
                "stack": {"voices": [[0, 0.3, 0]], "harmonics": [1.0, 0.3]},
                "notes": [
                    [0.0, 3.8, 60, 0.8],
                    [4.0, 3.8, 60, 0.8],
                    [8.0, 3.8, 60, 0.8],
                    [12.0, 3.8, 60, 0.8]
                ]
            }
        }
    });
    let mix_proj = json!({
        "format": 2,
        "bpm": 120,
        "bars": 4,
        "tracks": {
            "Tone": {
                "gain": -6,
                "stack": {"voices": [[0, 0.3, 0]], "harmonics": [1.0, 0.3]},
                "notes": [
                    [0.0, 3.8, 60, 0.8],
                    [4.0, 3.8, 45, 0.95],
                    [8.0, 3.8, 60, 0.8],
                    [12.0, 3.8, 84, 0.95]
                ]
            }
        }
    });
    fs::write(d.join("ref.json"), ref_proj.to_string()).unwrap();
    fs::write(d.join("mix.json"), mix_proj.to_string()).unwrap();
    run(d, &["render", "ref.json", "--preview", "-o", "r_out"]);
    run(d, &["render", "mix.json", "--preview", "-o", "m_out"]);

    let top2 = run(
        d,
        &[
            "ref-diff",
            "m_out/mix.wav",
            "r_out/mix.wav",
            "--by-bar",
            "--bpm",
            "120",
            "--top",
            "2",
            "--metric",
            "max_band_abs",
            "-o",
            "full_rd.json",
        ],
    );
    assert_eq!(top2["total_windows"], 4);
    assert_eq!(top2["top_k"], 2);
    assert_eq!(top2["metric"], "max_band_abs");
    assert_eq!(top2["windows"].as_array().unwrap().len(), 2);
    assert_eq!(top2["full_report"], "full_rd.json");
    // Top 2 worst bars must be bars 2 and 4 (bars 1 and 3 match ref!).
    let bars_found: Vec<u64> = top2["windows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| w["bar"].as_u64().unwrap())
        .collect();
    assert!(
        bars_found.contains(&2) && bars_found.contains(&4),
        "got {bars_found:?}"
    );
    // Full report file retains all 4 windows untruncated.
    let full_doc: Value =
        serde_json::from_slice(&fs::read(d.join("full_rd.json")).unwrap()).unwrap();
    assert_eq!(full_doc["windows"].as_array().unwrap().len(), 4);

    // Deterministic tie-breaking on identical mix vs mix: returns bars 1, 2 in order.
    let ties = run(
        d,
        &[
            "ref-diff",
            "r_out/mix.wav",
            "r_out/mix.wav",
            "--by-bar",
            "--bpm",
            "120",
            "--top",
            "2",
            "--metric",
            "lufs",
        ],
    );
    assert_eq!(ties["windows"][0]["bar"], 1);
    assert_eq!(ties["windows"][1]["bar"], 2);

    // batch-ab manifest + iterate --from-batch --variant v2 promotion!
    fs::write(d.join("p.json"), SAMPLE).unwrap();
    let b = run(
        d,
        &[
            "batch-ab",
            "p.json",
            "--bars",
            "1..2",
            "--focus",
            "Bass",
            "--variants",
            r#"[{"tracks.Bass.gain":-4},{"tracks.Bass.fx.trim.db":-6}]"#,
            "-o",
            "sweep",
        ],
    );
    let manifest: Value =
        serde_json::from_slice(&fs::read(d.join("sweep/batch.json")).unwrap()).unwrap();
    assert_eq!(manifest["base_rev"], b["rev"]);
    assert_eq!(manifest["selection"]["bars"], "1..2");
    assert_eq!(manifest["render_flags"]["focus"], "Bass");
    assert_eq!(
        manifest["named_variants"]["v2"],
        json!({"tracks.Bass.fx.trim.db": -6})
    );

    // Promote v2: commits edit and renders unpaired mix byte-identical to sweep/v2/mix.wav!
    let promoted = run(
        d,
        &[
            "iterate",
            "p.json",
            "--from-batch",
            "sweep",
            "--variant",
            "v2",
            "--compare",
            "sweep/base",
            "--pcm-check",
            "-o",
            "promoted",
        ],
    );
    assert_eq!(promoted["from_batch"]["variant"], "v2");
    assert_eq!(promoted["delta"]["audio_identical"], false);
    assert_eq!(
        fs::read(d.join("promoted/mix.wav")).unwrap(),
        fs::read(d.join("sweep/v2/mix.wav")).unwrap()
    );
    assert_ne!(
        fs::read(d.join("promoted/mix.wav")).unwrap(),
        fs::read(d.join("sweep/v2.wav")).unwrap()
    );
    assert_eq!(
        run(d, &["get", "p.json", "tracks.Bass.fx.trim.db"])["values"]["tracks.Bass.fx.trim.db"],
        -6
    );

    // Retrying --from-batch on now-modified p.json cleanly fails with REV_CONFLICT!
    let stale = invoke(
        d,
        &[
            "iterate",
            "p.json",
            "--from-batch",
            "sweep",
            "--variant",
            "v1",
            "-o",
            "stale_out",
        ],
        "",
        1,
    );
    assert_eq!(stale["code"], "REV_CONFLICT");
    assert!(!d.join("stale_out").exists());
}

#[test]
fn get_bars_scoped_notes_overlap_and_automation_anchors() {
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();

    let proj = json!({
        "format": 2,
        "bpm": 120,
        "bars": 3,
        "patterns": {
            "pat": { "length_beats": 4, "notes": [[0.0, 1.0, 60, 0.8]] }
        },
        "tracks": {
            "Lead": {
                "stack": {"voices": [[0, 0.25, 0]], "harmonics": [1.0]},
                "notes": [
                    [0.0, 1.0, 60, 0.8],
                    [3.0, 2.0, 62, 0.7],
                    {"beat": 4.0, "dur": 1.5, "key": "E4", "vel": 0.9, "slide": true, "bend": [[0.0, 0.0], [0.1, 100.0]]},
                    [6.5, 1.0, 67, 0.85],
                    [8.0, 2.0, 69, 0.8]
                ],
                "fx": [
                    {
                        "id": "open",
                        "type": "lp",
                        "hz": {
                            "points": [
                                {"beat": 0.0, "value": 200.0, "curve": "linear"},
                                {"beat": 6.0, "value": 1400.0, "curve": "linear"},
                                {"beat": 10.0, "value": 600.0, "curve": "step"}
                            ]
                        }
                    }
                ]
            },
            "ClipTrack": {
                "stack": {"voices": [[0, 0.25, 0]], "harmonics": [1.0]},
                "clips": [{"pattern": "pat", "start_beat": 0.0, "repeat": 2}]
            }
        }
    });
    fs::write(d.join("scoped.json"), proj.to_string()).unwrap();

    // Bar 2..3 covers beats [4.0, 8.0): note index 1 (beat 3..5) overlaps; indices 2 & 3 start in window.
    let res = run(
        d,
        &[
            "get",
            "scoped.json",
            "--bars",
            "2..3",
            "tracks.Lead.notes",
            "tracks.Lead.fx.open.hz",
        ],
    );
    let notes = &res["values"]["tracks.Lead.notes"];
    assert_eq!(notes["beat_range"], json!([4.0, 8.0]));
    assert_eq!(notes["total_notes"], 5);
    assert_eq!(notes["matched"], 2);
    assert_eq!(notes["overlapping_count"], 1);
    assert_eq!(notes["notes"][0]["index"], 2);
    assert_eq!(notes["notes"][0]["slide"], true);
    assert!(notes["notes"][0]["bend"].is_array());
    assert_eq!(notes["notes"][1]["index"], 3);

    // With --include-overlapping: index 1 is included!
    let with_ov = run(
        d,
        &[
            "get",
            "scoped.json",
            "--bars",
            "2..3",
            "--include-overlapping",
            "tracks.Lead.notes",
        ],
    );
    let ov_notes = &with_ov["values"]["tracks.Lead.notes"];
    assert_eq!(ov_notes["matched"], 3);
    assert_eq!(ov_notes["notes"][0]["index"], 1);
    assert_eq!(ov_notes["notes"][0]["overlapping"], true);

    // Automation curve: prev_anchor beat 0 (200), in-window point beat 6 (1400), next_anchor beat 10 (600)
    // At beat 4.0: 200 + (4/6)*(1400-200) = 1000.0; at beat 8.0: 1400 + (2/4)*(600-1400) = 1000.0
    let auto = &res["values"]["tracks.Lead.fx.open.hz"];
    assert_eq!(auto["total_points"], 3);
    assert_eq!(auto["prev_anchor"]["index"], 0);
    assert_eq!(auto["prev_anchor"]["beat"], 0.0);
    assert_eq!(auto["next_anchor"]["index"], 2);
    assert_eq!(auto["next_anchor"]["beat"], 10.0);
    assert_eq!(auto["points"].as_array().unwrap().len(), 1);
    assert_eq!(auto["points"][0]["index"], 1);
    assert!((auto["boundary_values"][0].as_f64().unwrap() - 1000.0).abs() < 1e-3);
    assert!((auto["boundary_values"][1].as_f64().unwrap() - 1000.0).abs() < 1e-3);
    assert_eq!(auto["interpolation"], "linear");

    // Targeting clips with --bars returns pattern repeat attribution & detach_hint.
    let clip_res = run(
        d,
        &[
            "get",
            "scoped.json",
            "--bars",
            "1..2",
            "tracks.ClipTrack.clips",
        ],
    );
    let clips = &clip_res["values"]["tracks.ClipTrack.clips"];
    assert_eq!(clips["kind"], "clips");
    assert_eq!(clips["beat_range"], json!([0.0, 4.0]));
    assert_eq!(clips["total_clips"], 1);
    let occs = clips["occurrences"].as_array().unwrap();
    assert_eq!(occs.len(), 1);
    assert_eq!(occs[0]["clip_index"], 0);
    assert_eq!(occs[0]["pattern"], "pat");
    assert_eq!(occs[0]["repeat_index"], 0);
    assert_eq!(occs[0]["total_repeats"], 2);
    assert_eq!(occs[0]["affected_uses"], 2);
    assert_eq!(occs[0]["affected_clips"], 1);
    assert!(occs[0]["detach_hint"].as_str().unwrap().contains("$detach"));

    // Non-scoped paths still fail clearly with UNSUPPORTED_SCOPED_TARGET.
    let bad_err = invoke(
        d,
        &[
            "get",
            "scoped.json",
            "--bars",
            "1..2",
            "tracks.ClipTrack.stack",
        ],
        "",
        1,
    );
    assert_eq!(bad_err["code"], "UNSUPPORTED_SCOPED_TARGET");
}

#[test]
fn ref_diff_out_protects_audio_inputs_aliases_and_existing_files() {
    let tmp = project();
    let d = tmp.path();
    run(d, &["render", "p.json", "--preview", "-o", "mix_take"]);
    run(d, &["set", "p.json", "tracks.Bass.gain", "-6"]);
    run(d, &["render", "p.json", "--preview", "-o", "ref_take"]);

    let mix_path = d.join("mix_take/mix.wav");
    let ref_path = d.join("ref_take/mix.wav");
    let mix_bytes = fs::read(&mix_path).unwrap();
    let ref_bytes = fs::read(&ref_path).unwrap();

    // (a) Direct collision with mix input
    let err_mix = invoke(
        d,
        &[
            "ref-diff",
            "mix_take/mix.wav",
            "ref_take/mix.wav",
            "-o",
            "mix_take/mix.wav",
        ],
        "",
        1,
    );
    assert_eq!(err_mix["code"], "OUTPUT_CONFLICTS_WITH_INPUT");

    // (b) Direct collision with ref input (via relative alias)
    let err_ref = invoke(
        d,
        &[
            "ref-diff",
            "mix_take/mix.wav",
            "ref_take/mix.wav",
            "-o",
            "ref_take/../ref_take/mix.wav",
        ],
        "",
        1,
    );
    assert_eq!(err_ref["code"], "OUTPUT_CONFLICTS_WITH_INPUT");

    // (c) Symlink and hardlink aliases to inputs
    #[cfg(unix)]
    {
        let sym = d.join("mix_alias.wav");
        std::os::unix::fs::symlink(&mix_path, &sym).unwrap();
        let err_sym = invoke(
            d,
            &[
                "ref-diff",
                "mix_take/mix.wav",
                "ref_take/mix.wav",
                "-o",
                "mix_alias.wav",
            ],
            "",
            1,
        );
        assert_eq!(err_sym["code"], "OUTPUT_CONFLICTS_WITH_INPUT");

        let hard = d.join("ref_hard.wav");
        fs::hard_link(&ref_path, &hard).unwrap();
        let err_hard = invoke(
            d,
            &[
                "ref-diff",
                "mix_take/mix.wav",
                "ref_take/mix.wav",
                "-o",
                "ref_hard.wav",
            ],
            "",
            1,
        );
        assert_eq!(err_hard["code"], "OUTPUT_CONFLICTS_WITH_INPUT");
    }

    // (d) Unrelated existing file is protected by exclusive creation
    let existing = d.join("existing.json");
    let existing_bytes = b"{\"sentinel\":true}\n";
    fs::write(&existing, existing_bytes).unwrap();
    let err_exist = invoke(
        d,
        &[
            "ref-diff",
            "mix_take/mix.wav",
            "ref_take/mix.wav",
            "-o",
            "existing.json",
        ],
        "",
        1,
    );
    assert_eq!(err_exist["code"], "OUTPUT_ALREADY_EXISTS");

    // Both audio inputs and existing file survive byte-for-byte unchanged
    assert_eq!(fs::read(&mix_path).unwrap(), mix_bytes);
    assert_eq!(fs::read(&ref_path).unwrap(), ref_bytes);
    assert_eq!(fs::read(&existing).unwrap(), existing_bytes);
}

#[test]
fn get_bars_accounts_for_track_start_and_shifted_overlap() {
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();

    // Exact Codex repro: 3-bar copy of sidechain with Pad.start = 4 and both notes at local beat 0
    run(d, &["examples", "sidechain", "-o", "sc.json"]);
    run(
        d,
        &[
            "edit",
            "sc.json",
            "--ops",
            r#"{"bars":3,"tracks.Pad.start":4}"#,
        ],
    );

    // Bar 1..2 (beats [0, 4)): Pad starts at project beat 4 -> zero matches
    let bar1 = run(d, &["get", "sc.json", "--bars", "1..2", "tracks.Pad.notes"]);
    let b1 = &bar1["values"]["tracks.Pad.notes"];
    assert_eq!(b1["matched"], 0);
    assert_eq!(b1["overlapping_count"], 0);
    assert_eq!(b1["track_start"], 4.0);

    // Bar 2..3 (beats [4, 8)): both local-beat-0 notes start at project beat 4 -> both match!
    let bar2 = run(d, &["get", "sc.json", "--bars", "2..3", "tracks.Pad.notes"]);
    let b2 = &bar2["values"]["tracks.Pad.notes"];
    assert_eq!(b2["matched"], 2);
    assert_eq!(b2["track_start"], 4.0);
    assert_eq!(b2["notes"][0]["index"], 0);
    assert_eq!(b2["notes"][0]["beat"], 0.0);
    assert_eq!(b2["notes"][0]["project_beat"], 4.0);
    assert_eq!(b2["notes"][1]["index"], 1);
    assert_eq!(b2["notes"][1]["beat"], 0.0);
    assert_eq!(b2["notes"][1]["project_beat"], 4.0);

    // Shifted sustain crossing left boundary: add note at local beat 2, dur 3 (project [6, 9))
    // Bar 3..4 covers project beats [8, 12) -> crosses bar 3 start (beat 8)!
    let proj_shifted = json!({
        "format": 2,
        "bpm": 120,
        "bars": 4,
        "tracks": {
            "Pad": {
                "start": 4.0,
                "stack": {"voices": [[0, 0.25, 0]], "harmonics": [1.0]},
                "notes": [
                    [0.0, 2.0, 60, 0.8],
                    [2.0, 3.0, 64, 0.85]
                ],
                "fx": [
                    {"id": "open", "type": "lp", "hz": [[0.0, 200.0], [8.0, 1000.0]]}
                ]
            }
        }
    });
    fs::write(d.join("shift.json"), proj_shifted.to_string()).unwrap();

    // Without --include-overlapping: bar 3..4 ([8, 12)) has 0 onsets, 1 overlapping note;
    // automation on Pad.fx.open.hz is NOT shifted by Pad.start (at beat 8.0 it's 1000.0).
    let bar3 = run(
        d,
        &[
            "get",
            "shift.json",
            "--bars",
            "3..4",
            "tracks.Pad.notes",
            "tracks.Pad.fx.open.hz",
        ],
    );
    let n3 = &bar3["values"]["tracks.Pad.notes"];
    assert_eq!(n3["matched"], 0);
    assert_eq!(n3["overlapping_count"], 1);
    let a3 = &bar3["values"]["tracks.Pad.fx.open.hz"];
    assert!((a3["boundary_values"][0].as_f64().unwrap() - 1000.0).abs() < 1e-3);

    // With --include-overlapping: returns the shifted note preserving authored beat=2 and index=1
    let bar3_ov = run(
        d,
        &[
            "get",
            "shift.json",
            "--bars",
            "3..4",
            "--include-overlapping",
            "tracks.Pad.notes",
        ],
    );
    let n3_ov = &bar3_ov["values"]["tracks.Pad.notes"];
    assert_eq!(n3_ov["matched"], 1);
    assert_eq!(n3_ov["notes"][0]["index"], 1);
    assert_eq!(n3_ov["notes"][0]["beat"], 2.0);
    assert_eq!(n3_ov["notes"][0]["project_beat"], 6.0);
    assert_eq!(n3_ov["notes"][0]["overlapping"], true);
}

#[test]
fn iterate_from_batch_enforces_mandatory_valid_revision() {
    let tmp = project();
    let d = tmp.path();
    let proj_path = d.join("p.json");

    run(
        d,
        &[
            "batch-ab",
            "p.json",
            "--variants",
            r#"[{"tracks.Bass.gain":-4},{"tracks.Bass.fx.trim.db":-6}]"#,
            "-o",
            "sweep",
        ],
    );
    let manifest_path = d.join("sweep/batch.json");
    let orig_manifest: Value = serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    let orig_proj_bytes = fs::read(&proj_path).unwrap();

    // 1. Remove BOTH base_rev and summary.rev -> must fail closed (MISSING_REVISION) before rendering/writing
    let mut no_rev = orig_manifest.clone();
    no_rev.as_object_mut().unwrap().remove("base_rev");
    no_rev["summary"].as_object_mut().unwrap().remove("rev");
    fs::write(&manifest_path, serde_json::to_vec_pretty(&no_rev).unwrap()).unwrap();
    let err_missing = invoke(
        d,
        &[
            "iterate",
            "p.json",
            "--from-batch",
            "sweep",
            "--variant",
            "v1",
            "-o",
            "out_missing",
        ],
        "",
        1,
    );
    assert_eq!(err_missing["code"], "MISSING_REVISION");
    assert!(!d.join("out_missing").exists());
    assert_eq!(fs::read(&proj_path).unwrap(), orig_proj_bytes);

    // 2. Empty / whitespace / malformed base_rev -> must fail closed (INVALID_REVISION)
    for bad_rev in ["", "   ", "not-a-valid-rev"] {
        let mut bad = orig_manifest.clone();
        bad["base_rev"] = json!(bad_rev);
        fs::write(&manifest_path, serde_json::to_vec_pretty(&bad).unwrap()).unwrap();
        let err_bad = invoke(
            d,
            &[
                "iterate",
                "p.json",
                "--from-batch",
                "sweep",
                "--variant",
                "v1",
                "-o",
                "out_bad",
            ],
            "",
            1,
        );
        assert_eq!(err_bad["code"], "INVALID_REVISION", "rev={bad_rev:?}");
        assert!(!d.join("out_bad").exists());
        assert_eq!(fs::read(&proj_path).unwrap(), orig_proj_bytes);
    }

    // 3. Legacy summary.rev-only manifest still enforces revision matching:
    //    succeeds when project matches, then fails REV_CONFLICT after project changes.
    let mut legacy = orig_manifest;
    legacy.as_object_mut().unwrap().remove("base_rev");
    fs::write(&manifest_path, serde_json::to_vec_pretty(&legacy).unwrap()).unwrap();

    let ok_legacy = run(
        d,
        &[
            "iterate",
            "p.json",
            "--from-batch",
            "sweep",
            "--variant",
            "v1",
            "-o",
            "out_legacy_ok",
        ],
    );
    assert_eq!(ok_legacy["from_batch"]["variant"], "v1");

    // p.json has now changed; re-promoting from the legacy manifest must fail REV_CONFLICT
    let after_ok_bytes = fs::read(&proj_path).unwrap();
    let err_stale = invoke(
        d,
        &[
            "iterate",
            "p.json",
            "--from-batch",
            "sweep",
            "--variant",
            "v2",
            "-o",
            "out_legacy_stale",
        ],
        "",
        1,
    );
    assert_eq!(err_stale["code"], "REV_CONFLICT");
    assert!(!d.join("out_legacy_stale").exists());
    assert_eq!(fs::read(&proj_path).unwrap(), after_ok_bytes);
}

#[test]
fn macro_automation_subpath_edits_warn_and_preserve_sibling_isolation() {
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();

    // Exact Codex repro: macro controls tracks.Pad.fx.pump.depth authored as [[0, 8], [4, 10]]
    let proj = json!({
        "format": 2,
        "bpm": 120,
        "bars": 2,
        "macros": {
            "energy": {
                "value": 0.5,
                "bindings": [
                    {"target": "tracks.Pad.fx.pump.depth", "min": 2.0, "max": 12.0}
                ]
            }
        },
        "tracks": {
            "Pulse": {
                "output": "none",
                "stack": {"voices": [[0, 0.5, 0]], "harmonics": [1.0]},
                "notes": [[0.0, 0.25, 36, 1.0], [1.0, 0.25, 36, 1.0], [2.0, 0.25, 36, 1.0], [3.0, 0.25, 36, 1.0]]
            },
            "Pad": {
                "gain": -3,
                "stack": {"voices": [[0, 0.3, 0]], "harmonics": [1.0, 0.6]},
                "notes": [[0.0, 8.0, 60, 0.9]],
                "fx": [
                    {
                        "id": "pump",
                        "type": "duck",
                        "key": "Pulse",
                        "depth": [[0.0, 8.0], [4.0, 10.0]],
                        "release": 80.0,
                        "threshold": -30.0
                    }
                ]
            }
        }
    });
    fs::write(
        d.join("sub.json"),
        serde_json::to_string_pretty(&proj).unwrap(),
    )
    .unwrap();

    // get --effective on nested automation sub-path resolves owning macro cleanly
    let eff = run(
        d,
        &[
            "get",
            "sub.json",
            "--effective",
            "tracks.Pad.fx.pump.depth.0.1",
        ],
    );
    let sub_eff = &eff["values"]["tracks.Pad.fx.pump.depth.0.1"];
    assert_eq!(sub_eff["source"], "macro");
    assert_eq!(sub_eff["canonical_path"], "tracks.Pad.fx.pump.depth");
    assert_eq!(sub_eff["authored"], 8.0);
    assert_eq!(sub_eff["controlled_by"], "macros.energy");

    // batch-ab --pcm-check: v1 edits depth.0.1, v2 replaces depth, v3 edits non-macro sibling release
    let b = run(
        d,
        &[
            "batch-ab",
            "sub.json",
            "--pcm-check",
            "--variants",
            r#"[{"tracks.Pad.fx.pump.depth.0.1":9.0},{"tracks.Pad.fx.pump.depth":11.0},{"tracks.Pad.fx.pump.release":140.0}]"#,
            "-o",
            "b_sub",
        ],
    );
    for idx in [0, 1] {
        assert_eq!(b["pairs"][idx]["delta"]["audio_identical"], true);
        let warn = &b["pairs"][idx]["warnings"][0];
        assert_eq!(warn["code"], "OVERRIDDEN_BY_MACRO");
        assert_eq!(warn["target"], "tracks.Pad.fx.pump.depth");
        assert_eq!(warn["controlled_by"], "macros.energy");
    }
    assert!(b["pairs"][2].get("warnings").is_none());

    // set and iterate on depth.0.1 also emit OVERRIDDEN_BY_MACRO citing owning parameter depth
    let set_w = run(
        d,
        &["set", "sub.json", "tracks.Pad.fx.pump.depth.0.1", "9.5"],
    );
    assert_eq!(set_w["warnings"][0]["code"], "OVERRIDDEN_BY_MACRO");
    assert_eq!(set_w["warnings"][0]["target"], "tracks.Pad.fx.pump.depth");

    let iter_w = run(
        d,
        &[
            "iterate",
            "sub.json",
            "--edit",
            r#"{"tracks.Pad.fx.pump.depth.1.1":12.0}"#,
            "--compare",
            "previous",
            "--pcm-check",
            "-o",
            "it_sub",
        ],
    );
    assert_eq!(iter_w["delta"]["audio_identical"], true);
    let warn = iter_w["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|w| w["code"] == "OVERRIDDEN_BY_MACRO")
        .expect("expected OVERRIDDEN_BY_MACRO warning");
    assert_eq!(warn["target"], "tracks.Pad.fx.pump.depth");
}

#[test]
fn report_channel_bars_on_preview_gives_one_step_verbose_rerender_hint() {
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();
    run(d, &["examples", "sidechain", "-o", "sc.json"]);

    // 1. Preview render on bars 1..2
    run(
        d,
        &[
            "render",
            "sc.json",
            "--preview",
            "--bars",
            "1..2",
            "-o",
            "prev",
        ],
    );
    for (flag, ch) in [("--track", "Pad"), ("--bus", "Air")] {
        let err = invoke(d, &["report", "prev", flag, ch, "--bars"], "", 1);
        assert_eq!(err["code"], "MEASUREMENT_UNAVAILABLE");
        let hint = err["hint"].as_str().unwrap();
        assert!(hint.contains("--mix-only"), "missing --mix-only: {hint}");
        assert!(
            hint.contains("--verbose-report"),
            "missing --verbose-report: {hint}"
        );
        assert!(hint.contains("--bars 1..2"), "missing --bars 1..2: {hint}");
    }

    // 2. Execute the exact one-step hinted rerender -> immediately returns per-bar data!
    run(
        d,
        &[
            "render",
            "sc.json",
            "--bars",
            "1..2",
            "--mix-only",
            "--verbose-report",
            "-o",
            "one_step",
        ],
    );
    for (flag, ch) in [("--track", "Pad"), ("--bus", "Air")] {
        let bars = run(d, &["report", "one_step", flag, ch, "--bars"]);
        assert_eq!(bars["status"], "measured");
        assert_eq!(bars["per_bar"].as_array().unwrap().len(), 1);
        assert_eq!(bars["per_bar"][0]["bar"], 1);
    }

    // 3. Non-preview --mix-only without --verbose-report preserves --bars in its hint too
    run(
        d,
        &[
            "render",
            "sc.json",
            "--bars",
            "1..2",
            "--mix-only",
            "-o",
            "non_verbose",
        ],
    );
    let nv = run(d, &["report", "non_verbose", "--track", "Pad", "--bars"]);
    assert_eq!(nv["status"], "skipped_non_verbose");
    let nv_hint = nv["hint"].as_str().unwrap();
    assert!(nv_hint.contains("--bars 1..2"), "missing --bars: {nv_hint}");
    assert!(
        nv_hint.contains("--verbose-report"),
        "missing --verbose-report: {nv_hint}"
    );
}

#[test]
fn get_effective_on_same_structure_macro_and_target_curve_subpath_reports_macro() {
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();

    let proj = json!({
        "format": 2,
        "bpm": 120,
        "bars": 2,
        "macros": {
            "energy": {
                "value": {
                    "points": [
                        {"beat": 0.0, "value": 0.1},
                        {"beat": 4.0, "value": 0.9}
                    ]
                },
                "bindings": [
                    {"target": "tracks.Pad.fx.pump.depth", "min": 2.0, "max": 12.0}
                ]
            }
        },
        "tracks": {
            "Pulse": {
                "output": "none",
                "stack": {"voices": [[0, 0.5, 0]], "harmonics": [1.0]},
                "notes": [[0.0, 0.25, 36, 1.0]]
            },
            "Pad": {
                "stack": {"voices": [[0, 0.3, 0]], "harmonics": [1.0]},
                "notes": [[0.0, 8.0, 60, 0.9]],
                "fx": [
                    {
                        "id": "pump",
                        "type": "duck",
                        "key": "Pulse",
                        "depth": {
                            "points": [
                                {"beat": 0.0, "value": 8.0},
                                {"beat": 4.0, "value": 10.0}
                            ]
                        }
                    }
                ]
            }
        }
    });
    fs::write(
        d.join("curve.json"),
        serde_json::to_string_pretty(&proj).unwrap(),
    )
    .unwrap();

    // Without --beat
    let eff = run(
        d,
        &[
            "get",
            "curve.json",
            "--effective",
            "tracks.Pad.fx.pump.depth.points.0.value",
        ],
    );
    let item = &eff["values"]["tracks.Pad.fx.pump.depth.points.0.value"];
    assert_eq!(item["source"], "macro");
    assert_eq!(item["controlled_by"], "macros.energy");
    assert_eq!(item["canonical_path"], "tracks.Pad.fx.pump.depth");
    assert_eq!(item["authored"], 8.0);
    assert_eq!(item["effective"]["points"][0]["value"], 3.0);

    // With --beat 0 -> evaluates macro curve at beat 0 (3.0)
    let eff_b0 = run(
        d,
        &[
            "get",
            "curve.json",
            "--effective",
            "--beat",
            "0",
            "tracks.Pad.fx.pump.depth.points.0.value",
        ],
    );
    let item_b0 = &eff_b0["values"]["tracks.Pad.fx.pump.depth.points.0.value"];
    assert_eq!(item_b0["source"], "macro");
    assert_eq!(item_b0["controlled_by"], "macros.energy");
    assert!((item_b0["value_at_beat"].as_f64().unwrap() - 3.0).abs() < 1e-9);

    // Out-of-bounds point index still returns UNKNOWN_PATH
    let bad = invoke(
        d,
        &[
            "get",
            "curve.json",
            "--effective",
            "tracks.Pad.fx.pump.depth.points.99.value",
        ],
        "",
        1,
    );
    assert_eq!(bad["code"], "UNKNOWN_PATH");
}

#[test]
fn scoped_note_transform_dry_run_clamping_track_start_and_rejections() {
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();
    let proj = json!({
        "format": 2,
        "bpm": 120,
        "bars": 4,
        "patterns": {
            "pat": {
                "length_beats": 4.0,
                "notes": [[0.0, 1.0, 60, 0.8], [2.0, 1.0, 64, 0.8]]
            }
        },
        "tracks": {
            "Lead": {
                "stack": {"voices": [[0, 0.2, 0]], "harmonics": [1.0, 0.4]},
                "start": 4.0,
                "notes": [
                    [0.0, 6.0, 60, 0.8],
                    {
                        "beat": 4.0,
                        "dur": 1.0,
                        "key": "C4",
                        "vel": 0.9,
                        "slide": true,
                        "bend": [[0.0, 0.0], [0.5, 200.0]]
                    },
                    [5.0, 1.0, 126, 0.95],
                    [8.0, 1.0, 64, 0.5]
                ]
            },
            "ClipTrack": {
                "stack": {"voices": [[0, 0.2, 0]], "harmonics": [1.0]},
                "clips": [{"pattern": "pat", "start_beat": 0.0, "repeat": 2}]
            },
            "InlineRepeat": {
                "stack": {"voices": [[0, 0.2, 0]], "harmonics": [1.0]},
                "clips": [{"notes": [[0.0, 1.0, 60, 0.8]], "start_beat": 0.0, "repeat": 2}]
            }
        }
    });
    let file = d.join("notes.json");
    let orig_text = serde_json::to_string_pretty(&proj).unwrap();
    fs::write(&file, &orig_text).unwrap();
    let orig_rev = run(d, &["get", "notes.json", "bpm"])["rev"]
        .as_str()
        .unwrap()
        .to_owned();

    // Dry-run returns compact transform summary + candidate_rev without dumping full notes array.
    let ops =
        r#"{"tracks.Lead.notes":{"$transform":{"bars":[3,4],"scale_vel":1.5,"transpose":5}}}"#;
    let dry = run(d, &["edit", "notes.json", "--ops", ops, "--dry-run"]);
    assert_eq!(dry["dry_run"], true);
    assert_eq!(dry["valid"], true);
    assert!(dry.get("changes").is_none());
    let cand_rev = dry["candidate_rev"].as_str().unwrap().to_owned();
    assert_eq!(cand_rev.len(), 24);
    assert_ne!(cand_rev, orig_rev);
    let tf = &dry["transforms"][0];
    assert_eq!(tf["path"], "tracks.Lead.notes");
    assert_eq!(tf["kind"], "notes");
    assert_eq!(tf["bars"], "3..4");
    assert_eq!(tf["beat_range"], json!([8.0, 12.0]));
    assert_eq!(tf["matched"], 2);
    assert_eq!(tf["changed"], 2);
    assert_eq!(tf["clamped"], 3); // rich vel 1.35->1.0, tuple vel 1.425->1.0, tuple key 131->127
    assert_eq!(tf["key_range_before"], json!([60, 126]));
    assert_eq!(tf["key_range_after"], json!([65, 127]));
    assert_eq!(fs::read_to_string(&file).unwrap(), orig_text);
    assert!(!d.join(".history").exists());

    // Real commit matches candidate_rev and mutates ONLY bar 3 onsets (project beats [8, 12)).
    let applied = run(
        d,
        &["edit", "notes.json", "--if-rev", &orig_rev, "--ops", ops],
    );
    assert_eq!(applied["rev"], cand_rev);
    assert_eq!(applied["transforms"][0]["matched"], 2);

    let after: Value = serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
    let notes = after["tracks"]["Lead"]["notes"].as_array().unwrap();
    // Note 0 starts at project beat 4.0 and rings to 10.0 -> NOT mutated!
    assert_eq!(notes[0], json!([0.0, 6.0, 60, 0.8]));
    // Note 1 (rich note with "C4", slide, bend) transposed +5 -> "F4", vel clamped to 1.0, fields preserved.
    assert_eq!(notes[1]["key"], "F4");
    assert_eq!(notes[1]["vel"], 1.0);
    assert_eq!(notes[1]["slide"], true);
    assert_eq!(notes[1]["bend"], json!([[0.0, 0.0], [0.5, 200.0]]));
    // Note 2 clamped to MIDI 127 & vel 1.0.
    assert_eq!(notes[2], json!([5.0, 1.0, 127, 1.0]));
    // Note 3 (project beat 12.0 = bar 4) untouched.
    assert_eq!(notes[3], json!([8.0, 1.0, 64, 0.5]));

    // Rejections: shared patterns, clips array, pattern-backed clip, repeating inline clip, invalid params.
    let err_pat = invoke(
        d,
        &[
            "edit",
            "notes.json",
            "--ops",
            r#"{"patterns.pat.notes":{"$transform":{"bars":"1..2","scale_vel":0.8}}}"#,
        ],
        "",
        1,
    );
    assert_eq!(err_pat["code"], "PATTERN_SHARED_SOURCE");

    let err_clips = invoke(
        d,
        &[
            "edit",
            "notes.json",
            "--ops",
            r#"{"tracks.ClipTrack.clips":{"$transform":{"bars":"1..2","scale_vel":0.8}}}"#,
        ],
        "",
        1,
    );
    assert_eq!(err_clips["code"], "UNSUPPORTED_SCOPED_TARGET");

    let err_pat_clip = invoke(
        d,
        &[
            "edit",
            "notes.json",
            "--ops",
            r#"{"tracks.ClipTrack.clips.0.notes":{"$transform":{"bars":"1..2","scale_vel":0.8}}}"#,
        ],
        "",
        1,
    );
    assert_eq!(err_pat_clip["code"], "PATTERN_SHARED_SOURCE");

    let err_rep_inline = invoke(
        d,
        &[
            "edit",
            "notes.json",
            "--ops",
            r#"{"tracks.InlineRepeat.clips.0.notes":{"$transform":{"bars":"1..2","scale_vel":0.8}}}"#,
        ],
        "",
        1,
    );
    assert_eq!(err_rep_inline["code"], "UNSUPPORTED_SCOPED_TARGET");

    let err_unknown_key = invoke(
        d,
        &[
            "edit",
            "notes.json",
            "--ops",
            r#"{"tracks.Lead.notes":{"$transform":{"bars":[1,2],"scale_vel":0.8,"bogus":1}}}"#,
        ],
        "",
        1,
    );
    assert_eq!(err_unknown_key["code"], "INVALID_TRANSFORM");

    let err_zero_vel = invoke(
        d,
        &[
            "edit",
            "notes.json",
            "--ops",
            r#"{"tracks.Lead.notes":{"$transform":{"bars":[1,2],"scale_vel":0.0}}}"#,
        ],
        "",
        1,
    );
    assert_eq!(err_zero_vel["code"], "INVALID_TRANSFORM");

    // Undo cleanly restores original revision.
    let undone = run(d, &["undo", "notes.json"]);
    assert_eq!(undone["rev"], orig_rev);
}

#[test]
fn local_linear_automation_ramp_preserves_outside_macro_warning_and_rejects_unsupported() {
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();
    let proj = json!({
        "format": 2,
        "bpm": 120,
        "bars": 8,
        "macros": {
            "bright": {
                "value": 0.5,
                "bindings": [
                    {"target": "tracks.Pad.fx.lpf.hz", "min": 400.0, "max": 2400.0}
                ]
            },
            "wobble": {
                "value": {"lfo": {"rate": {"hz": 1.0}, "depth": 0.4, "center": 0.5}},
                "bindings": [
                    {"target": "tracks.MacroPad.gain", "min": -12.0, "max": 0.0}
                ]
            }
        },
        "tracks": {
            "MacroPad": {
                "stack": {"voices": [[0, 0.2, 0]], "harmonics": [1.0]},
                "notes": [[0.0, 32.0, 48, 0.8]]
            },
            "Pad": {
                "stack": {"voices": [[0, 0.2, 0]], "harmonics": [1.0, 0.5]},
                "notes": [[0.0, 32.0, 48, 0.8]],
                "gain": {
                    "points": [
                        {"beat": 0.0, "value": -12.0, "curve": "linear"},
                        {"beat": 8.0, "value": -4.0, "curve": "linear"},
                        {"beat": 16.0, "value": -4.0, "curve": "linear"},
                        {"beat": 20.0, "value": -2.0, "curve": "linear"},
                        {"beat": 24.0, "value": -6.0, "curve": "linear"},
                        {"beat": 32.0, "value": -10.0, "curve": "linear"}
                    ]
                },
                "fx": [
                    {"id": "lpf", "type": "lp", "hz": 1000.0},
                    {"id": "lfo_eq", "type": "bell", "hz": 800.0, "db": {"lfo": {"rate": {"hz": 1.0}, "depth": 3.0, "center": 0.0}}},
                    {
                        "id": "curve_lfo_eq",
                        "type": "bell",
                        "hz": 1200.0,
                        "db": {
                            "points": [
                                {"beat": 0.0, "value": 0.0},
                                {"beat": 32.0, "value": 2.0}
                            ],
                            "lfo": {"rate": {"hz": 1.0}, "depth": 1.0}
                        }
                    },
                    {
                        "id": "exp_eq",
                        "type": "bell",
                        "hz": 2000.0,
                        "db": {
                            "points": [
                                {"beat": 0.0, "value": 0.0, "curve": "exp"},
                                {"beat": 32.0, "value": 6.0}
                            ]
                        }
                    }
                ]
            }
        }
    });
    fs::write(
        d.join("ramp.json"),
        serde_json::to_string_pretty(&proj).unwrap(),
    )
    .unwrap();

    // Ramp Pad.gain on bars 5..7 (beats 16..24) from -9.0 to -1.0 (discontinuous at both boundaries).
    let ramp_ops =
        r#"{"tracks.Pad.gain":{"$transform":{"bars":[5,7],"ramp":{"from":-9.0,"to":-1.0}}}}"#;
    let dry = run(d, &["edit", "ramp.json", "--ops", ramp_ops, "--dry-run"]);
    assert_eq!(dry["transforms"][0]["kind"], "automation_ramp");
    assert_eq!(dry["transforms"][0]["discontinuous_start"], true);
    assert_eq!(dry["transforms"][0]["discontinuous_end"], true);
    assert_eq!(dry["transforms"][0]["beat_range"], json!([16.0, 24.0]));

    let applied = run(d, &["edit", "ramp.json", "--ops", ramp_ops]);
    assert_eq!(applied["rev"], dry["candidate_rev"]);

    // Verify exact evaluated values outside and inside [16, 24):
    // Before 16: beat 0 -> -12.0, beat 8 -> -4.0, beat 15.5 -> -4.0
    // Inside [16, 24): beat 16 -> -9.0, beat 20 -> -5.0, beat 23 -> -2.0
    // At/after 24: beat 24 -> -6.0 (restored!), beat 28 -> -8.0, beat 32 -> -10.0
    for (beat, expected) in [
        ("0", -12.0),
        ("8", -4.0),
        ("15.5", -4.0),
        ("16", -9.0),
        ("20", -5.0),
        ("23", -2.0),
        ("24", -6.0),
        ("28", -8.0),
        ("32", -10.0),
    ] {
        let g = run(
            d,
            &[
                "get",
                "ramp.json",
                "--effective",
                "--beat",
                beat,
                "tracks.Pad.gain",
            ],
        );
        let actual = g["values"]["tracks.Pad.gain"]["value_at_beat"]
            .as_f64()
            .unwrap();
        assert!(
            (actual - expected).abs() < 1e-6,
            "beat {beat}: expected {expected}, got {actual}"
        );
    }

    // Ramp an omitted optional Param (`tracks.Pad.pan`, defaults to 0.0) omitting `from`.
    let pan_res = run(
        d,
        &[
            "edit",
            "ramp.json",
            "--ops",
            r#"{"tracks.Pad.pan":{"$transform":{"bars":"2..3","ramp":{"to":0.5}}}}"#,
        ],
    );
    assert_eq!(pan_res["transforms"][0]["from"], 0.0);
    assert_eq!(pan_res["transforms"][0]["to"], 0.5);
    let pan_mid = run(
        d,
        &[
            "get",
            "ramp.json",
            "--effective",
            "--beat",
            "6",
            "tracks.Pad.pan",
        ],
    );
    assert!(
        (pan_mid["values"]["tracks.Pad.pan"]["value_at_beat"]
            .as_f64()
            .unwrap()
            - 0.25)
            .abs()
            < 1e-6
    );
    let pan_after = run(
        d,
        &[
            "get",
            "ramp.json",
            "--effective",
            "--beat",
            "8",
            "tracks.Pad.pan",
        ],
    );
    assert!(
        pan_after["values"]["tracks.Pad.pan"]["value_at_beat"]
            .as_f64()
            .unwrap()
            .abs()
            < 1e-6
    );

    // Macro-controlled param ramp stays legal and preserves OVERRIDDEN_BY_MACRO warning.
    let macro_res = run(
        d,
        &[
            "edit",
            "ramp.json",
            "--ops",
            r#"{"tracks.Pad.fx.lpf.hz":{"$transform":{"bars":[1,3],"ramp":{"from":600.0,"to":1800.0}}}}"#,
        ],
    );
    let warns = macro_res["warnings"].as_array().unwrap();
    assert!(
        warns
            .iter()
            .any(|w| w["code"] == "OVERRIDDEN_BY_MACRO" && w["controlled_by"] == "macros.bright")
    );

    // Ramping an omitted optional Param (`tracks.MacroPad.gain`) controlled by an LFO macro
    // resolves the authored schema default (0.0) instead of failing on the macro's LFO, while
    // still emitting OVERRIDDEN_BY_MACRO!
    let omitted_lfo_macro = run(
        d,
        &[
            "edit",
            "ramp.json",
            "--ops",
            r#"{"tracks.MacroPad.gain":{"$transform":{"bars":[2,4],"ramp":{"to":-4.0}}}}"#,
        ],
    );
    assert_eq!(omitted_lfo_macro["transforms"][0]["from"], 0.0);
    assert_eq!(omitted_lfo_macro["transforms"][0]["to"], -4.0);
    let om_warns = omitted_lfo_macro["warnings"].as_array().unwrap();
    assert!(
        om_warns
            .iter()
            .any(|w| w["code"] == "OVERRIDDEN_BY_MACRO" && w["controlled_by"] == "macros.wobble")
    );

    // Explicit UNSUPPORTED_AUTOMATION_TRANSFORM rejections for LfoOnly, Curve+LFO, and touching Exp segment.
    for path in [
        "tracks.Pad.fx.lfo_eq.db",
        "tracks.Pad.fx.curve_lfo_eq.db",
        "tracks.Pad.fx.exp_eq.db",
    ] {
        let ops = json!({path: {"$transform": {"bars": [2, 4], "ramp": {"to": 1.0}}}}).to_string();
        let err = invoke(d, &["edit", "ramp.json", "--ops", &ops], "", 1);
        assert_eq!(
            err["code"], "UNSUPPORTED_AUTOMATION_TRANSFORM",
            "expected UNSUPPORTED_AUTOMATION_TRANSFORM for {path}, got {err}"
        );
    }
}

#[test]
fn pattern_repeat_attribution_detach_pcm_proof_and_rng_warning() {
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();
    let proj = json!({
        "format": 2,
        "bpm": 120,
        "bars": 4,
        "patterns": {
            "riff": {
                "length_beats": 4.0,
                "notes": [
                    [0.0, 0.75, 60, 0.8],
                    [1.0, 0.75, 64, 0.8],
                    [2.0, 0.75, 67, 0.8],
                    [3.0, 0.75, 72, 0.8]
                ]
            }
        },
        "tracks": {
            "Lead": {
                "stack": {"voices": [[0, 0.2, 0]], "harmonics": [1.0, 0.4]},
                "clips": [{"pattern": "riff", "start_beat": 0.0, "repeat": 4}]
            },
            "Double": {
                "stack": {"voices": [[0, 0.2, 0]], "harmonics": [1.0]},
                "gain": -12.0,
                "clips": [{"pattern": "riff", "start_beat": 0.0, "repeat": 2}]
            },
            "HumanLead": {
                "stack": {"voices": [[0, 0.2, 0]], "harmonics": [1.0]},
                "mute": true,
                "clips": [{
                    "pattern": "riff",
                    "start_beat": 0.0,
                    "repeat": 4,
                    "humanize": {"timing_ms": 8.0, "velocity": 0.1, "seed": 42}
                }]
            }
        }
    });
    fs::write(
        d.join("pat.json"),
        serde_json::to_string_pretty(&proj).unwrap(),
    )
    .unwrap();
    let orig_rev = run(d, &["get", "pat.json", "bpm"])["rev"]
        .as_str()
        .unwrap()
        .to_owned();

    // Baseline renders: bars 1..3 (earlier repeats) and bars 4..5 (last repeat).
    run(
        d,
        &[
            "render",
            "pat.json",
            "--preview",
            "--bars",
            "1..3",
            "-o",
            "base_1_3",
        ],
    );
    run(
        d,
        &[
            "render",
            "pat.json",
            "--preview",
            "--bars",
            "4..5",
            "-o",
            "base_4_5",
        ],
    );

    // 1. Attribution via `get ... clips --bars 4..5`
    let attr = run(
        d,
        &["get", "pat.json", "--bars", "4..5", "tracks.Lead.clips"],
    );
    let occ = &attr["values"]["tracks.Lead.clips"]["occurrences"][0];
    assert_eq!(occ["clip_index"], 0);
    assert_eq!(occ["repeat_index"], 3);
    assert_eq!(occ["total_repeats"], 4);
    assert_eq!(occ["loop_beats"], 4.0);
    assert_eq!(occ["occurrence_beat_range"], json!([12.0, 16.0]));
    assert_eq!(occ["affected_clips"], 3); // Lead + Double + HumanLead all reference "riff"
    assert_eq!(occ["affected_uses"], 10); // 4 + 2 + 4

    // 2. Ambiguous `{bars}` selector returns AMBIGUOUS_DETACH.
    let ambig = invoke(
        d,
        &[
            "edit",
            "pat.json",
            "--ops",
            r#"{"tracks.Lead.clips":{"$detach":{"bars":[1,3]}}}"#,
        ],
        "",
        1,
    );
    assert_eq!(ambig["code"], "AMBIGUOUS_DETACH");
    assert_eq!(ambig["matches"].as_array().unwrap().len(), 2);

    // 3. Detach last repeat (repeat 3, bars 4..5) using `{bars}` selector.
    let det = run(
        d,
        &[
            "edit",
            "pat.json",
            "--ops",
            r#"{"tracks.Lead.clips":{"$detach":{"bars":[4,5]}}}"#,
        ],
    );
    let det_backup = det["backup"].as_str().unwrap().to_owned();
    let tf = &det["transforms"][0];
    assert_eq!(tf["kind"], "detach");
    assert_eq!(tf["clip_index"], 0);
    assert_eq!(tf["repeat_index"], 3);
    assert_eq!(tf["detached_clip_index"], 1);
    assert_eq!(tf["detached_notes_path"], "tracks.Lead.clips.1.notes");
    assert!(det.get("warnings").is_none());

    // Scoped `get --bars 4..5` works on the detached inline clip!
    let det_get = run(
        d,
        &[
            "get",
            "pat.json",
            "--bars",
            "4..5",
            "tracks.Lead.clips.1.notes",
        ],
    );
    assert_eq!(det_get["values"]["tracks.Lead.clips.1.notes"]["matched"], 4);

    // 4. Scoped `$transform` on the detached bar-4 clip -> proves bars 1..3 stay PCM byte-identical!
    run(
        d,
        &[
            "edit",
            "pat.json",
            "--ops",
            r#"{"tracks.Lead.clips.1.notes":{"$transform":{"bars":[4,5],"scale_vel":0.4,"transpose":7}}}"#,
        ],
    );
    run(
        d,
        &[
            "render",
            "pat.json",
            "--preview",
            "--bars",
            "1..3",
            "-o",
            "after_1_3",
        ],
    );
    run(
        d,
        &[
            "render",
            "pat.json",
            "--preview",
            "--bars",
            "4..5",
            "-o",
            "after_4_5",
        ],
    );

    let cmp_early = run(
        d,
        &[
            "report",
            "after_1_3",
            "--compare",
            "base_1_3",
            "--pcm-check",
        ],
    );
    assert_eq!(cmp_early["audio_identical"], true);

    let cmp_late = run(
        d,
        &[
            "report",
            "after_4_5",
            "--compare",
            "base_4_5",
            "--pcm-check",
        ],
    );
    assert_eq!(cmp_late["audio_identical"], false);

    // 5. Splitting a non-last repeat with active humanize is rejected by default
    //    (NON_PRESERVING_DETACH) and succeeds with `allow_reroll: true` (emitting
    //    SUFFIX_RNG_STREAM_CHANGED + materializing the detached repeat).
    let pre_mid_rev = run(d, &["get", "pat.json", "bpm"])["rev"]
        .as_str()
        .unwrap()
        .to_owned();
    let mid_err = invoke(
        d,
        &[
            "edit",
            "pat.json",
            "--ops",
            r#"{"tracks.HumanLead.clips":{"$detach":{"clip":0,"repeat":1}}}"#,
        ],
        "",
        1,
    );
    assert_eq!(mid_err["code"], "NON_PRESERVING_DETACH");

    let mid_det = run(
        d,
        &[
            "edit",
            "pat.json",
            "--ops",
            r#"{"tracks.HumanLead.clips":{"$detach":{"clip":0,"repeat":1,"allow_reroll":true}}}"#,
        ],
    );
    assert_eq!(mid_det["transforms"][0]["detached_clip_index"], 1);
    assert_eq!(mid_det["transforms"][0]["suffix_clip_index"], 2);
    assert_eq!(mid_det["transforms"][0]["materialized"], true);
    let warns = mid_det["warnings"].as_array().unwrap();
    assert!(
        warns
            .iter()
            .any(|w| w["code"] == "SUFFIX_RNG_STREAM_CHANGED")
    );

    let doc_after: Value =
        serde_json::from_str(&fs::read_to_string(d.join("pat.json")).unwrap()).unwrap();
    let hclips = doc_after["tracks"]["HumanLead"]["clips"]
        .as_array()
        .unwrap();
    assert_eq!(hclips.len(), 3);
    assert_eq!(hclips[0]["repeat"], 1);
    assert_eq!(hclips[0]["loop_beats"], 4.0);
    let det_start = hclips[1]["start_beat"].as_f64().unwrap();
    assert!((3.9..=4.0).contains(&det_start), "det_start={det_start}");
    assert_eq!(hclips[1]["repeat"], 1);
    assert!(hclips[1]["notes"].is_array());
    assert_eq!(hclips[2]["start_beat"], 8.0);
    assert_eq!(hclips[2]["repeat"], 2);
    assert_eq!(hclips[2]["loop_beats"], 4.0);

    // Undo reverts the latest detach; restore by first backup returns to original rev.
    let undone = run(d, &["undo", "pat.json"]);
    assert_eq!(undone["rev"], pre_mid_rev);
    let restored = run(d, &["restore", "pat.json", &det_backup]);
    assert_eq!(restored["rev"], orig_rev);
}

#[test]
fn receipt_inspects_take_batch_staleness_legacy_and_missing() {
    let tmp = project();
    let d = tmp.path();

    // 1. Render writes take.json alongside report.json
    let rev0 = run(d, &["get", "p.json", "bpm"])["rev"]
        .as_str()
        .unwrap()
        .to_owned();
    run(
        d,
        &[
            "render",
            "p.json",
            "--preview",
            "--bars",
            "1..2",
            "-o",
            "take_render",
        ],
    );
    assert!(d.join("take_render/take.json").is_file());
    let rec_render = run(d, &["receipt", "take_render"]);
    assert_eq!(rec_render["kind"], "take");
    assert_eq!(rec_render["command"], "render");
    assert_eq!(rec_render["base_rev"], rev0);
    assert_eq!(rec_render["current_rev"], rev0);
    assert_eq!(rec_render["disk_rev"], rev0);
    assert_eq!(rec_render["stale"], false);
    assert_eq!(rec_render["bar_range"], json!([1, 2]));
    assert_eq!(rec_render["render_mode"], "preview");
    assert!(Path::new(rec_render["playable"]["mix"].as_str().unwrap()).is_file());

    // 2. Iterate with a `$transform` writes take.json with edits + base_rev/current_rev
    let iter = run(
        d,
        &[
            "iterate",
            "p.json",
            "--bars",
            "1..2",
            "--edit",
            r#"{"tracks.Bass.gain":{"$transform":{"bars":[1,2],"ramp":{"from":-3.0,"to":-6.0}}}}"#,
            "--compare",
            "take_render",
            "-o",
            "take_iter",
        ],
    );
    let rev1 = iter["rev"].as_str().unwrap().to_owned();
    assert_eq!(iter["transforms"][0]["kind"], "automation_ramp");
    let rec_iter = run(d, &["receipt", "take_iter"]);
    assert_eq!(rec_iter["kind"], "take");
    assert_eq!(rec_iter["command"], "iterate");
    assert_eq!(rec_iter["base_rev"], rev0);
    assert_eq!(rec_iter["current_rev"], rev1);
    assert_eq!(rec_iter["stale"], false);
    assert!(rec_iter["edits"].is_object());
    assert!(Path::new(rec_iter["playable"]["mix"].as_str().unwrap()).is_file());

    // Earlier render is now stale relative to disk!
    let rec_render_stale = run(d, &["receipt", "take_render"]);
    assert_eq!(rec_render_stale["stale"], true);
    assert_eq!(rec_render_stale["disk_rev"], rev1);

    // 3. Batch-ab with `$transform` variant -> receipt reports batch metadata, playable pairs & promote_hint
    let batch = run(
        d,
        &[
            "batch-ab",
            "p.json",
            "--bars",
            "1..2",
            "--variants",
            r#"[{"tracks.Bass.fx.trim.db":-3},{"tracks.Bass.notes":{"$transform":{"bars":[1,2],"scale_vel":0.5}}}]"#,
            "-o",
            "sweep",
        ],
    );
    assert_eq!(batch["pairs"][1]["transforms"][0]["kind"], "notes");
    let rec_batch = run(d, &["receipt", "sweep"]);
    assert_eq!(rec_batch["kind"], "batch");
    assert_eq!(rec_batch["base_rev"], rev1);
    assert_eq!(rec_batch["stale"], false);
    assert_eq!(rec_batch["bar_range"], json!([1, 2]));
    assert_eq!(rec_batch["variants"].as_array().unwrap().len(), 2);
    assert_eq!(
        rec_batch["playable"]["ab_pairs"].as_array().unwrap().len(),
        2
    );
    assert!(Path::new(rec_batch["playable"]["base_mix"].as_str().unwrap()).is_file());
    assert!(
        rec_batch["promote_hint"]
            .as_str()
            .unwrap()
            .contains("--from-batch")
    );

    // Mutating project marks batch receipt stale
    run(d, &["set", "p.json", "bpm", "124"]);
    let rec_batch_stale = run(d, &["receipt", "sweep"]);
    assert_eq!(rec_batch_stale["stale"], true);

    // 4. Legacy take dir without take.json still works gracefully via report.json
    fs::remove_file(d.join("take_render/take.json")).unwrap();
    let rec_legacy = run(d, &["receipt", "take_render"]);
    assert_eq!(rec_legacy["kind"], "take");
    assert_eq!(rec_legacy["bar_range"], json!([1, 2]));
    assert!(Path::new(rec_legacy["playable"]["mix"].as_str().unwrap()).is_file());

    // 5. Missing / invalid dir returns RECEIPT_NOT_FOUND
    let err = invoke(d, &["receipt", "does_not_exist"], "", 1);
    assert_eq!(err["code"], "RECEIPT_NOT_FOUND");
}

#[test]
fn scoped_clip_swing_compiled_timing_and_stochastic_rejection() {
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();
    let proj = json!({
        "format": 2,
        "bpm": 120,
        "bars": 4,
        "tracks": {
            "Pulse": {
                "stack": {"voices": [[0, 0.25, 0]], "harmonics": [1.0]},
                "clips": [{
                    "start_beat": 3.4,
                    "notes": [[0.5, 0.2, 36, 1.0]],
                    "swing": 0.5,
                    "swing_grid_beats": 0.5
                }]
            },
            "Jitter": {
                "stack": {"voices": [[0, 0.25, 0]], "harmonics": [1.0]},
                "clips": [{
                    "start_beat": 0.0,
                    "notes": [[0.0, 0.5, 60, 0.8]],
                    "humanize": {"timing_ms": 8.0, "seed": 7}
                }]
            }
        }
    });
    fs::write(
        d.join("swing.json"),
        serde_json::to_string_pretty(&proj).unwrap(),
    )
    .unwrap();

    // Swung note compiles to 3.4 + (0.5 + 0.5*0.5) = 4.15 (Bar 2!), NOT 3.9 (Bar 1).
    let g1 = run(
        d,
        &[
            "get",
            "swing.json",
            "--bars",
            "1..2",
            "tracks.Pulse.clips.0.notes",
        ],
    );
    assert_eq!(g1["values"]["tracks.Pulse.clips.0.notes"]["matched"], 0);

    let g2 = run(
        d,
        &[
            "get",
            "swing.json",
            "--bars",
            "2..3",
            "tracks.Pulse.clips.0.notes",
        ],
    );
    let bar2 = &g2["values"]["tracks.Pulse.clips.0.notes"];
    assert_eq!(bar2["matched"], 1);
    assert_eq!(bar2["notes"][0]["index"], 0);
    assert_eq!(bar2["notes"][0]["beat"], 0.5);
    assert!((bar2["notes"][0]["project_beat"].as_f64().unwrap() - 4.15).abs() < 1e-6);

    // `$transform` on Bar 1 matches 0 notes -> key remains 36.
    let tf1 = run(
        d,
        &[
            "edit",
            "swing.json",
            "--ops",
            r#"{"tracks.Pulse.clips.0.notes":{"$transform":{"bars":[1,2],"transpose":2}}}"#,
        ],
    );
    assert_eq!(tf1["transforms"][0]["matched"], 0);
    let after1: Value =
        serde_json::from_str(&fs::read_to_string(d.join("swing.json")).unwrap()).unwrap();
    assert_eq!(after1["tracks"]["Pulse"]["clips"][0]["notes"][0][2], 36);

    // `$transform` on Bar 2 matches 1 note -> key becomes 38.
    let tf2 = run(
        d,
        &[
            "edit",
            "swing.json",
            "--ops",
            r#"{"tracks.Pulse.clips.0.notes":{"$transform":{"bars":[2,3],"transpose":2}}}"#,
        ],
    );
    assert_eq!(tf2["transforms"][0]["matched"], 1);
    let after2: Value =
        serde_json::from_str(&fs::read_to_string(d.join("swing.json")).unwrap()).unwrap();
    assert_eq!(after2["tracks"]["Pulse"]["clips"][0]["notes"][0][2], 38);

    // Stochastic timing (`humanize.timing_ms > 0`) rejects bar-scoped `$transform`.
    let err = invoke(
        d,
        &[
            "edit",
            "swing.json",
            "--ops",
            r#"{"tracks.Jitter.clips.0.notes":{"$transform":{"bars":[1,2],"scale_vel":0.5}}}"#,
        ],
        "",
        1,
    );
    assert_eq!(err["code"], "UNSUPPORTED_SCOPED_TIMING");
}

#[test]
fn stochastic_detach_preserves_compiled_ir_and_guards_reroll() {
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();
    let proj = json!({
        "format": 2,
        "bpm": 128,
        "bars": 4,
        "patterns": {
            "beat": {
                "length_beats": 4.0,
                "notes": [
                    {"beat": 0.0, "dur": 0.2, "key": 36, "vel": 0.8, "probability": 0.5},
                    {"beat": 1.0, "dur": 0.2, "key": 36, "vel": 0.8, "probability": 0.5},
                    {"beat": 2.0, "dur": 0.2, "key": 36, "vel": 0.8, "probability": 0.5},
                    {"beat": 3.0, "dur": 0.2, "key": 36, "vel": 0.8, "probability": 0.5}
                ]
            }
        },
        "tracks": {
            "Pulse": {
                "stack": {"voices": [[0, 0.25, 0]], "harmonics": [1.0]},
                "clips": [{
                    "pattern": "beat",
                    "repeat": 3,
                    "humanize": {"timing_ms": 8.0, "velocity": 0.1, "seed": 42}
                }]
            }
        }
    });
    let file = d.join("stoch.json");
    let orig_text = serde_json::to_string_pretty(&proj).unwrap();
    fs::write(&file, &orig_text).unwrap();
    let orig_rev = run(d, &["get", "stoch.json", "bpm"])["rev"]
        .as_str()
        .unwrap()
        .to_owned();

    // Capture full compiled track IR BEFORE detaching repeat 2 (last repeat).
    let ir_before = run(d, &["show", "stoch.json", "--ir", "--track", "Pulse"]);

    let det = run(
        d,
        &[
            "edit",
            "stoch.json",
            "--ops",
            r#"{"tracks.Pulse.clips":{"$detach":{"clip":0,"repeat":2}}}"#,
        ],
    );
    assert_eq!(det["transforms"][0]["materialized"], true);
    assert_eq!(det["transforms"][0]["detached_clip_index"], 1);
    assert!(det.get("warnings").is_none());

    // Capture full compiled track IR AFTER detaching repeat 2 -> identical note count & fields
    // (within 1e-12 float ULP from `start_beat + local_beat` decomposition).
    let ir_after = run(d, &["show", "stoch.json", "--ir", "--track", "Pulse"]);
    let notes_before = ir_before["source"]["notes"].as_array().unwrap();
    let notes_after = ir_after["source"]["notes"].as_array().unwrap();
    assert_eq!(notes_after.len(), notes_before.len());
    for (a, b) in notes_after.iter().zip(notes_before.iter()) {
        assert!(
            (a["beat"].as_f64().unwrap() - b["beat"].as_f64().unwrap()).abs() < 1e-12,
            "beat mismatch: {a} vs {b}"
        );
        assert!(
            (a["velocity"].as_f64().unwrap() - b["velocity"].as_f64().unwrap()).abs() < 1e-12,
            "vel mismatch: {a} vs {b}"
        );
        assert_eq!(a["duration_beats"], b["duration_beats"]);
        assert_eq!(a["key"], b["key"]);
        assert_eq!(a["pitch_offset_cents"], b["pitch_offset_cents"]);
        assert_eq!(a["pan"], b["pan"]);
        assert_eq!(a["channel"], b["channel"]);
        assert_eq!(a["slide"], b["slide"]);
        assert_eq!(a["bend"], b["bend"]);
    }

    // Undo restores exact original project & rev.
    let undone = run(d, &["undo", "stoch.json"]);
    assert_eq!(undone["rev"], orig_rev);
    assert_eq!(fs::read_to_string(&file).unwrap(), orig_text);

    // Middle repeat (repeat 1) rejected by default (NON_PRESERVING_DETACH), file unchanged.
    let err = invoke(
        d,
        &[
            "edit",
            "stoch.json",
            "--ops",
            r#"{"tracks.Pulse.clips":{"$detach":{"clip":0,"repeat":1}}}"#,
        ],
        "",
        1,
    );
    assert_eq!(err["code"], "NON_PRESERVING_DETACH");
    assert_eq!(fs::read_to_string(&file).unwrap(), orig_text);

    // Opting in with `allow_reroll: true` succeeds with SUFFIX_RNG_STREAM_CHANGED + materialized.
    let reroll = run(
        d,
        &[
            "edit",
            "stoch.json",
            "--ops",
            r#"{"tracks.Pulse.clips":{"$detach":{"clip":0,"repeat":1,"allow_reroll":true}}}"#,
        ],
    );
    assert_eq!(reroll["transforms"][0]["materialized"], true);
    assert!(
        reroll["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["code"] == "SUFFIX_RNG_STREAM_CHANGED")
    );
}

#[test]
fn mixed_dry_run_includes_transforms_assignments_and_deletes() {
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();
    let proj = json!({
        "format": 2,
        "bpm": 120,
        "bars": 2,
        "tracks": {
            "Lead": {
                "stack": {"voices": [[0, 0.2, 0]], "harmonics": [1.0]},
                "notes": [[0.0, 1.0, 60, 0.8], [2.0, 1.0, 64, 0.8]]
            },
            "Pad": {
                "stack": {"voices": [[0, 0.2, 0]], "harmonics": [1.0]},
                "notes": [[0.0, 4.0, 48, 0.6]],
                "fx": [
                    {"id": "cut", "type": "hp", "hz": 80.0}
                ]
            }
        }
    });
    let file = d.join("mix.json");
    let orig = serde_json::to_string_pretty(&proj).unwrap();
    fs::write(&file, &orig).unwrap();

    // Exact 3-op mixed dry-run: `$transform` + scalar assignment + `--delete`
    let dry = run(
        d,
        &[
            "edit",
            "mix.json",
            "--ops",
            r#"{"tracks.Lead.notes":{"$transform":{"bars":[1,2],"scale_vel":0.8}},"tracks.Pad.mute":true}"#,
            "--delete",
            "tracks.Pad.fx.0",
            "--dry-run",
        ],
    );
    assert_eq!(dry["dry_run"], true);
    assert_eq!(dry["valid"], true);
    assert_eq!(dry["operations"], 3);
    assert!(dry["candidate_rev"].as_str().unwrap().len() == 24);
    assert_eq!(dry["transforms"].as_array().unwrap().len(), 1);
    assert_eq!(dry["transforms"][0]["path"], "tracks.Lead.notes");
    assert_eq!(
        dry["assignments"],
        json!([{"path": "tracks.Pad.mute", "value": true}])
    );
    assert_eq!(dry["deletes"], json!(["tracks.Pad.fx.0"]));
    assert_eq!(fs::read_to_string(&file).unwrap(), orig);
}

#[test]
fn check_track_onsets_returns_exact_compiled_ir_onsets() {
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();
    let proj = json!({
        "format": 2,
        "bpm": 120,
        "bars": 4,
        "tracks": {
            "Pulse": {
                "stack": {"voices": [[0, 0.25, 0]], "harmonics": [1.0]},
                "clips": [{"notes": [[0.0, 1.5, 36, 1.0]], "repeat": 3}]
            },
            "ProbKick": {
                "stack": {"voices": [[0, 0.25, 0]], "harmonics": [1.0]},
                "notes": [
                    {"beat": 0.0, "dur": 0.25, "key": 36, "vel": 0.9, "probability": 1.0},
                    {"beat": 1.0, "dur": 0.25, "key": 36, "vel": 0.9, "probability": 0.0},
                    {"beat": 2.0, "dur": 0.25, "key": 36, "vel": 0.9, "probability": 1.0},
                    {"beat": 3.0, "dur": 0.25, "key": 36, "vel": 0.9, "probability": 1.0}
                ]
            }
        }
    });
    fs::write(
        d.join("onsets.json"),
        serde_json::to_string_pretty(&proj).unwrap(),
    )
    .unwrap();

    let c1 = run(d, &["check", "onsets.json", "--track-onsets", "Pulse"]);
    assert_eq!(c1["track_onsets"]["track"], "Pulse");
    assert_eq!(c1["track_onsets"]["onsets_beats"], json!([0.0, 1.5, 3.0]));

    let c2 = run(d, &["check", "onsets.json", "--track-onsets", "ProbKick"]);
    assert_eq!(c2["track_onsets"]["track"], "ProbKick");
    assert_eq!(c2["track_onsets"]["onsets_beats"], json!([0.0, 2.0, 3.0]));

    let bad = invoke(
        d,
        &["check", "onsets.json", "--track-onsets", "Missing"],
        "",
        1,
    );
    assert_eq!(bad["code"], "TRACK_NOT_FOUND");
}

#[test]
fn receipt_bounds_large_edits_by_default_and_supports_full_edits() {
    let tmp = project();
    let d = tmp.path();

    // Build a 244-note array payload fitting inside the 1-bar (4-beat) project
    let big_notes: Vec<Value> = (0..244)
        .map(|i| json!([(i as f64) * 0.015, 0.01, 48 + (i % 12), 0.7]))
        .collect();
    let edit_obj = json!({"tracks.Bass.notes": big_notes});
    let edit_path = d.join("big_edit.json");
    fs::write(&edit_path, edit_obj.to_string()).unwrap();

    // 1. Iterate with large 244-note edit -> default receipt bounded, --full-edits untruncated.
    run(
        d,
        &[
            "iterate",
            "p.json",
            "--bars",
            "1..2",
            "--file",
            "big_edit.json",
            "-o",
            "big_take",
        ],
    );
    let rec = run(d, &["receipt", "big_take"]);
    assert!(
        rec.to_string().len() < 2500,
        "default take receipt too large: {} bytes",
        rec.to_string().len()
    );
    assert_eq!(
        rec["edits"]["tracks.Bass.notes"],
        json!({"type": "array", "count": 244, "truncated": true})
    );
    assert!(
        rec["manifest_path"]
            .as_str()
            .unwrap()
            .ends_with("take.json")
    );
    let rec_full = run(d, &["receipt", "big_take", "--full-edits"]);
    assert_eq!(
        rec_full["edits"]["tracks.Bass.notes"]
            .as_array()
            .unwrap()
            .len(),
        244
    );

    // 2. Batch-ab with large 244-note variant -> default receipt bounded, --full-edits untruncated.
    let batch_vars_path = d.join("big_variants.json");
    fs::write(&batch_vars_path, json!([edit_obj]).to_string()).unwrap();
    run(
        d,
        &[
            "batch-ab",
            "p.json",
            "--bars",
            "1..2",
            "--file",
            "big_variants.json",
            "-o",
            "big_batch",
        ],
    );
    let brec = run(d, &["receipt", "big_batch"]);
    assert!(
        brec.to_string().len() < 2500,
        "default batch receipt too large: {} bytes",
        brec.to_string().len()
    );
    assert_eq!(
        brec["variants"][0]["edits"]["tracks.Bass.notes"],
        json!({"type": "array", "count": 244, "truncated": true})
    );
    assert!(
        brec["manifest_path"]
            .as_str()
            .unwrap()
            .ends_with("batch.json")
    );
    let brec_full = run(d, &["receipt", "big_batch", "--full-edits"]);
    assert_eq!(
        brec_full["variants"][0]["edits"]["tracks.Bass.notes"]
            .as_array()
            .unwrap()
            .len(),
        244
    );
}

#[test]
fn detach_keeps_coincident_mono_voices_and_unrelated_random_streams_in_order() {
    let mut song: Value =
        serde_json::from_str(include_str!("../../../examples/cookbook/neuro-bass.json")).unwrap();
    let bass = song["tracks"]["Bass"].as_object_mut().unwrap();
    bass.remove("notes");
    bass.insert(
        "clips".into(),
        json!([
            {"notes":[[0,0.5,36,0.15]],"repeat":2,"loop_beats":4},
            {"notes":[[0,0.5,36,1]],"start_beat":4}
        ]),
    );
    // Cover moving the suffix alone, the detached repeat alone, and both.
    for (repeat, count, random_source, random_neighbor) in [
        (0, 2, false, false),
        (1, 2, false, false),
        (1, 3, false, false),
        (1, 2, true, false),
        (1, 2, true, true),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path();
        let mut p = song.clone();
        p["bars"] = json!(count);
        let clips = &mut p["tracks"]["Bass"]["clips"];
        clips[0]["repeat"] = json!(count);
        if random_source {
            clips[0]["humanize"] = json!({"timing_ms":0,"velocity":0.01,"seed":42});
        }
        if random_neighbor {
            clips[1]["humanize"] = json!({"timing_ms":0,"velocity":0.1,"seed":7});
            clips[1]["notes"][0][2] = json!(37);
        }
        fs::write(d.join("p.json"), p.to_string()).unwrap();
        let ir = || run(d, &["show", "p.json", "--ir", "--track", "Bass"]);
        let before = ir();
        let ops = json!({"tracks.Bass.clips":{"$detach":{"clip":0,"repeat":repeat}}});
        let result = run(
            d,
            &[
                "iterate",
                "p.json",
                "--edit",
                &ops.to_string(),
                "--compare",
                "previous",
                "--no-cache",
                "--pcm-check",
                "-o",
                "det",
            ],
        );
        assert_eq!(result["delta"]["audio_identical"], true);
        assert_eq!(before["source"]["notes"], ir()["source"]["notes"]);
    }

    // A later randomized voice tied on all sort keys cannot be moved or crossed.
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();
    let file = d.join("p.json");
    song["tracks"]["Bass"]["clips"][1]["humanize"] = json!({"timing_ms":0,"velocity":0.1,"seed":7});
    let original = song.to_string();
    fs::write(&file, &original).unwrap();
    let err = invoke(
        d,
        &[
            "edit",
            "p.json",
            "--ops",
            r#"{"tracks.Bass.clips":{"$detach":{"clip":0,"repeat":1,"allow_reroll":true}}}"#,
        ],
        "",
        1,
    );
    assert_eq!(err["code"], "NON_PRESERVING_DETACH");
    assert_eq!(fs::read_to_string(file).unwrap(), original);
}

#[test]
fn unison_and_ott_controls_validate_and_describe() {
    let dir = project();
    let d = dir.path();
    let base = json!({"format":2,"bpm":120,"bars":1,"tracks":{"Lead":{
        "modular":{"nodes":{"o":{"type":"osc","freq":220,"wave":"super_saw","voices":7,
            "unison":{"detune_curve":1.6,"center_db":2.0,"free_run":true}}},"output":"o"},
        "notes":[[0,1,60,1]],"fx":[{"type":"ott","bands":{"mid":{"attack_ms":5,"up_threshold_db":-29}}}]
    }}});
    fs::write(d.join("p.json"), base.to_string()).unwrap();
    run(d, &["check", "p.json"]);
    for (name, field) in [("node.osc", "unison"), ("ott", "bands")] {
        assert_eq!(run(d, &["describe", name, field])["field"], field);
    }
    for (path, bad) in [
        ("/modular/nodes/o/voices", json!(6)),
        ("/modular/nodes/o/unison/detune_curve", json!(0)),
        ("/modular/nodes/o/wave", json!("saw")),
        ("/fx/0/bands/mid/up_threshold_db", json!(-12)),
        ("/fx/0/bands/mid/attack_ms", json!(-1)),
    ] {
        let mut doc = base.clone();
        *doc["tracks"]["Lead"].pointer_mut(path).unwrap() = bad;
        fs::write(d.join("p.json"), doc.to_string()).unwrap();
        invoke(d, &["check", "p.json"], "", 1);
    }
}
