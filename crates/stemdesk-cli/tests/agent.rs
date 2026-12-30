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
