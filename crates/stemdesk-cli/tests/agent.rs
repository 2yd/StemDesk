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
