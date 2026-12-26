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
    let dir = d.join(".stemdesk-cache/v1/a/ab");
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
    let subset = run(d, &["view", "v2.json", "--only", "Tone"]);
    assert_eq!(subset["buses"], 0);
    let html = fs::read_to_string(d.join("v2.html")).unwrap();
    assert_eq!(html.matches("type=\"audio/flac\"").count(), 1);
    assert_eq!(html.matches("type=\"audio/wav\"").count(), 1);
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
