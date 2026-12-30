use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use stemdesk_clap::inspect::inspect_plugin;
use stemdesk_clap::preset::{PresetSource, inspect_surge_fxp, patch_surge_fxp};
use stemdesk_clap::scanner::{
    default_search_paths, fingerprint_binary_path, resolve_plugin_bundle, scan_plugins,
};
use stemdesk_clap::session::{
    ClapAudioProcessor, ClapBlockEvent, ClapEventKind, ClapHostConfig, ClapRuntimeMode,
    ClapSession, ParamSelector, TransportBlock,
};

fn assert_send<T: Send>() {}

fn build_synthetic_fxp(xml: &str, tail: &[u8]) -> Vec<u8> {
    let xml_bytes = xml.as_bytes();
    let mut out = vec![0u8; 92];
    out[0..4].copy_from_slice(b"CcnK");
    out[60..64].copy_from_slice(b"sub3");
    out[64..68].copy_from_slice(&(xml_bytes.len() as u32).to_le_bytes());
    out.extend_from_slice(xml_bytes);
    out.extend_from_slice(tail);
    let chunk_size = (out.len() - 60) as u32;
    out[56..60].copy_from_slice(&chunk_size.to_be_bytes());
    out
}

#[test]
fn test_clap_audio_processor_is_send() {
    assert_send::<ClapAudioProcessor>();
}

#[test]
fn test_synthetic_fxp_macro_patching_and_wavetable_tail() {
    let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<patch revision="20">
  <meta name="Test Patch">extra</meta>
  <customcontroller>
    <entry i="0" bipolar="0" v="0.25" label="Cutoff"/>
    <entry i="1" bipolar="1" v="0.0" label="Detune"/>
    <entry i="2" bipolar="0" v="0.0" label="-"/>
  </customcontroller>
</patch>"#;
    let wavetable_tail = b"WTBL_BINARY_PAYLOAD_1234567890";
    let fxp = build_synthetic_fxp(xml, wavetable_tail);

    // Unipolar + bipolar in v2 mode (allow_bipolar = true)
    let mut macros = BTreeMap::new();
    macros.insert("Cutoff".into(), 0.75);
    macros.insert("Detune".into(), -0.5);
    let (state, info) = patch_surge_fxp(&fxp, &macros, true).expect("patch v2");
    assert_eq!(info.name.as_deref(), Some("Test Patch"));
    assert!((info.macros["Cutoff"] - 0.75).abs() < 1e-12);
    assert!((info.macros["Detune"] - (-0.5)).abs() < 1e-12);
    assert!(!info.bipolar_macros["Cutoff"]);
    assert!(info.bipolar_macros["Detune"]);
    assert_eq!(&state[0..4], b"sub3");
    assert!(state.ends_with(wavetable_tail));

    // Bipolar negative rejected when allow_bipolar = false (format: 1 compat)
    assert!(patch_surge_fxp(&fxp, &macros, false).is_err());

    // Unknown macro rejected
    let mut bad = BTreeMap::new();
    bad.insert("DoesNotExist".into(), 0.5);
    assert!(patch_surge_fxp(&fxp, &bad, true).is_err());
}

#[test]
fn test_macos_bundle_fingerprint_binary_resolution() {
    let tmp = tempfile::tempdir().unwrap();
    let bundle = tmp.path().join("FakeSynth.clap");
    let macos = bundle.join("Contents").join("MacOS");
    std::fs::create_dir_all(&macos).unwrap();
    let exec = macos.join("FakeSynthBin");
    std::fs::write(&exec, b"fake-macho-binary").unwrap();
    std::fs::write(
        bundle.join("Contents").join("Info.plist"),
        r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
  <key>CFBundleExecutable</key>
  <string>FakeSynthBin</string>
</dict></plist>"#,
    )
    .unwrap();

    let resolved = fingerprint_binary_path(&bundle);
    assert_eq!(
        resolved.canonicalize().unwrap(),
        exec.canonicalize().unwrap()
    );
}

#[test]
fn test_default_search_paths_includes_extra() {
    let extra = vec![PathBuf::from("/tmp/custom-clap-dir")];
    let paths = default_search_paths(&extra);
    assert!(paths.iter().any(|p| p == Path::new("/tmp/custom-clap-dir")));
}

#[cfg(unix)]
#[test]
fn test_scan_plugins_handles_symlink_cycles_without_overflow() {
    let tmp = tempfile::tempdir().unwrap();
    let dir_a = tmp.path().join("a");
    let dir_b = dir_a.join("b");
    std::fs::create_dir_all(&dir_b).unwrap();
    std::os::unix::fs::symlink(&dir_a, dir_b.join("loop_to_a")).unwrap();

    let scan = scan_plugins(&[dir_a]);
    assert!(
        scan.warnings
            .iter()
            .any(|w| w.contains("already-visited") || w.contains("cyclic")),
        "expected cycle warning, got {:?}",
        scan.warnings
    );
}

#[test]
fn test_real_surge_xt_scan_inspect_and_render() {
    let surge_bundle = Path::new("/usr/lib/clap/Surge XT.clap");
    let fx_bundle = Path::new("/usr/lib/clap/Surge XT Effects.clap");
    let fxp_path =
        Path::new("/usr/share/surge-xt/patches_3rdparty/Kyurumi/Leads/Road To Ascend.fxp");
    if !surge_bundle.exists() || !fxp_path.exists() {
        eprintln!("Skipping real Surge XT test: plugin or preset not installed");
        return;
    }

    // 1. Scanner discovers Surge XT & Surge XT Effects
    let scan = scan_plugins(&[]);
    assert!(
        scan.plugins
            .iter()
            .any(|p| p.id == "org.surge-synth-team.surge-xt")
    );
    assert!(
        scan.plugins
            .iter()
            .any(|p| p.id == "org.surge-synth-team.surge-xt-fx")
    );

    let (resolved_path, resolved_id) =
        resolve_plugin_bundle("org.surge-synth-team.surge-xt", &[]).unwrap();
    assert_eq!(resolved_id, "org.surge-synth-team.surge-xt");
    assert!(resolved_path.is_file());

    // 2. Pure-Rust FXP inspection without plugin loading
    let patch_info = inspect_surge_fxp(fxp_path).unwrap();
    assert_eq!(patch_info.name.as_deref(), Some("Road To Ascend"));
    assert!(patch_info.macros.contains_key("Reverb"));
    assert!(patch_info.macros.contains_key("Color"));

    // 3. Plugin inspection WITH preset + post-activate latency probe
    let preset = PresetSource::SurgeFxp {
        path: fxp_path.to_path_buf(),
        macros: BTreeMap::from([("Reverb".into(), 0.25)]),
    };
    let info = inspect_plugin("org.surge-synth-team.surge-xt", Some(&preset), true, &[]).unwrap();
    assert_eq!(info.id, "org.surge-synth-team.surge-xt");
    assert_eq!(info.audio_outputs.len(), 3);
    assert_eq!(info.note_inputs.len(), 1);
    assert_eq!(info.latency_samples, Some(0));
    assert!(info.params.len() > 500);
    assert!(info.params.iter().any(|p| p.name.contains("Reverb")));

    // 4. Full main-thread open/activate -> worker-thread render -> main-thread deactivate
    let session = ClapSession::open(
        &resolved_path,
        &resolved_id,
        &preset,
        &[(ParamSelector::Name("Color".into()), 0.5)],
    )
    .unwrap();
    let cutoff = session
        .resolve_param(&ParamSelector::Name("A Filter 1 Cutoff".into()))
        .unwrap();
    let macro_reverb = session
        .resolve_param(&ParamSelector::Name("Reverb".into()))
        .unwrap();
    assert_ne!(cutoff.id, macro_reverb.id);

    let block_size = 128usize;
    let sr = 48_000.0;
    let (main_handle, mut proc) = session
        .activate(ClapHostConfig {
            sample_rate: sr,
            block_size,
            mode: ClapRuntimeMode::InProcess,
        })
        .unwrap();
    assert_eq!(proc.latency_samples(), 0);

    // Move `proc` to a separate audio worker thread to prove Send + HostThreadCheck compliance
    let (proc, out_l, out_r) = std::thread::spawn(move || {
        proc.start().unwrap();
        let total = 24_000usize; // 0.5s
        let mut l = vec![0.0f64; total];
        let mut r = vec![0.0f64; total];
        let mut pos = 0usize;
        while pos < total {
            let n = (total - pos).min(block_size);
            let mut evs = Vec::new();
            if pos == 0 {
                evs.push(ClapBlockEvent {
                    sample_offset: 0,
                    kind: ClapEventKind::NoteOn {
                        key: 60,
                        channel: 0,
                        velocity: 0.9,
                    },
                });
            }
            if pos <= 12_000 && pos + n > 12_000 {
                evs.push(ClapBlockEvent {
                    sample_offset: (12_000 - pos) as u32,
                    kind: ClapEventKind::NoteOff {
                        key: 60,
                        channel: 0,
                        velocity: 0.0,
                    },
                });
            }
            let frac = pos as f64 / total as f64;
            evs.push(ClapBlockEvent {
                sample_offset: 0,
                kind: ClapEventKind::ParamValue {
                    param_id: cutoff.id,
                    value: cutoff.min + (cutoff.max - cutoff.min) * (0.2 + 0.7 * frac),
                },
            });
            let tr = TransportBlock {
                steady_time: pos as i64,
                song_pos_beats: (pos as f64 / sr) * 2.0,
                song_pos_seconds: pos as f64 / sr,
                tempo: 120.0,
                tempo_inc: 0.0,
                bar_start_beats: 0.0,
                bar_number: 0,
                tsig_num: 4,
                tsig_den: 4,
            };
            proc.process_block(
                None,
                None,
                (&mut l[pos..pos + n], &mut r[pos..pos + n]),
                &evs,
                &tr,
            )
            .unwrap();
            pos += n;
        }
        proc.stop();
        (proc, l, r)
    })
    .join()
    .unwrap();
    main_handle.deactivate(proc);

    assert!(out_l.iter().all(|v| v.is_finite()));
    assert!(out_r.iter().all(|v| v.is_finite()));
    let peak = out_l
        .iter()
        .chain(&out_r)
        .map(|v| v.abs())
        .fold(0.0f64, f64::max);
    assert!(
        peak > 0.05,
        "expected audible Surge XT render, got peak={peak}"
    );

    // 5. Real Surge XT Effects.clap deterministic reverb effect test
    if fx_bundle.exists() {
        let fx_sess = ClapSession::open(
            fx_bundle,
            "org.surge-synth-team.surge-xt-fx",
            &PresetSource::Default,
            &[(ParamSelector::Name("FX Type".into()), 0.05)], // Reverb 1
        )
        .unwrap();
        let (fx_main, mut fx_proc) = fx_sess
            .activate(ClapHostConfig {
                sample_rate: sr,
                block_size: 128,
                mode: ClapRuntimeMode::InProcess,
            })
            .unwrap();
        fx_proc.start().unwrap();
        let total = 24_000usize;
        let mut in_l = vec![0.0f64; total];
        let mut in_r = vec![0.0f64; total];
        for i in 0..9600 {
            let t = i as f64 / sr;
            let s = (2.0 * std::f64::consts::PI * 220.0 * t).sin() * 0.4;
            in_l[i] = s;
            in_r[i] = s;
        }
        let mut out_l = vec![0.0f64; total];
        let mut out_r = vec![0.0f64; total];
        let mut pos = 0usize;
        while pos < total {
            let n = (total - pos).min(128);
            let tr = TransportBlock {
                steady_time: pos as i64,
                song_pos_beats: (pos as f64 / sr) * 2.0,
                song_pos_seconds: pos as f64 / sr,
                tempo: 120.0,
                tempo_inc: 0.0,
                bar_start_beats: 0.0,
                bar_number: 0,
                tsig_num: 4,
                tsig_den: 4,
            };
            fx_proc
                .process_block(
                    Some((&in_l[pos..pos + n], &in_r[pos..pos + n])),
                    None,
                    (&mut out_l[pos..pos + n], &mut out_r[pos..pos + n]),
                    &[],
                    &tr,
                )
                .unwrap();
            pos += n;
        }
        fx_proc.stop();
        fx_main.deactivate(fx_proc);

        assert!(out_l.iter().all(|v| v.is_finite()));
        let tail_peak = out_l[14_000..]
            .iter()
            .map(|v| v.abs())
            .fold(0.0f64, f64::max);
        assert!(
            tail_peak > 0.005,
            "expected Surge XT Effects Reverb 1 tail, got {tail_peak}"
        );
    }
}
