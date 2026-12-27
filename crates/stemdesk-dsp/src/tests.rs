use std::collections::BTreeMap;
use std::f64::consts::TAU;
use std::sync::Arc;

use stemdesk_schema::{
    AudioProcessor, AudioSource, BandshapePoint, BlockNoteEvent, Breakpoint, CanonicalAudioClip,
    CanonicalFx, CanonicalFxKind, CanonicalNoteBend, CanonicalSampler, CanonicalSamplerZone,
    CanonicalSource, CanonicalStack, CurveKind, DetectorMode, DitherMode, EnvCurveMode, EqBandSpec,
    FormantBand, FormantMode, ImagePhase, LfoRate, LfoShape, MathOp, ModularNodeSpec, ModularSpec,
    NoteBendPoint, NoteBendTimeUnit, NoteEventKind, OscWave, Param, PolyphonyMode, ProcessContext,
    RoomMode, SaturateMode, SignalOrParam, StereoBlockRef, StereoBuffer, StretchMode, SvfMode,
    TempoMap, TimeSig, ZoneAdsrSpec, ZoneMode, db_to_amp,
};
use tempfile::tempdir;

use crate::dsp_core::{Lr4Crossover3, Oversampler, StreamingTruePeak};
use crate::fx::build_processor;
use crate::fx::room::PartitionedConvolver;
use crate::inst::{AssetBank, build_source};
use crate::io::{probe_audio, read_audio, write_wav_f32, write_wav_pcm24};
use crate::midi::read_midi_notes;

fn const_tm(bpm: f64) -> TempoMap {
    TempoMap::constant(bpm, TimeSig::default()).unwrap()
}

fn run_fx(
    proc: &mut dyn AudioProcessor,
    input: &StereoBuffer,
    sc: Option<&StereoBuffer>,
    tm: &TempoMap,
    block_size: usize,
) -> StereoBuffer {
    let mut out = input.clone();
    let n = out.len();
    let mut pos = 0usize;
    while pos < n {
        let len = (n - pos).min(block_size);
        let sidechain = sc.map(|s| StereoBlockRef {
            left: &s.left[pos..pos + len],
            right: &s.right[pos..pos + len],
        });
        let ctx = ProcessContext {
            sample_rate: input.sample_rate,
            musical_start_frame: pos as i64,
            block_len: len,
            tempo_map: tm,
            sidechain,
        };
        let mut blk = out.slice_mut(pos, pos + len);
        proc.process(&mut blk, &ctx);
        pos += len;
    }
    out
}

fn sine_buf(freq: f64, amp: f64, frames: usize, sr: u32) -> StereoBuffer {
    let mut buf = StereoBuffer::zeros(frames, sr);
    for i in 0..frames {
        let v = amp * (TAU * freq * (i as f64) / (sr as f64)).sin();
        buf.left[i] = v;
        buf.right[i] = v;
    }
    buf
}

#[test]
fn wav_io_roundtrip_resampling_and_deterministic_dither() {
    let dir = tempdir().unwrap();
    let sr = 48_000;
    let src = sine_buf(1000.0, 0.4 * db_to_amp(-6.0), 4800, sr);

    let p24_a = dir.path().join("a24.wav");
    let p24_b = dir.path().join("b24.wav");
    let pf32 = dir.path().join("f32.wav");
    write_wav_pcm24(&p24_a, &src, DitherMode::Tpdf).unwrap();
    write_wav_pcm24(&p24_b, &src, DitherMode::Tpdf).unwrap();
    write_wav_f32(&pf32, &src).unwrap();

    assert_eq!(
        std::fs::read(&p24_a).unwrap(),
        std::fs::read(&p24_b).unwrap()
    );

    let meta = probe_audio(&p24_a).unwrap();
    assert_eq!(meta.channels, 2);
    assert_eq!(meta.frames, 4800);
    assert_eq!(meta.sample_rate, 48_000);

    let back24 = read_audio(&p24_a, 48_000).unwrap();
    let back32 = read_audio(&pf32, 48_000).unwrap();
    for i in 0..src.len() {
        assert!((back24.left[i] - src.left[i]).abs() < 1e-6);
        assert!((back32.left[i] - src.left[i]).abs() < 1e-6);
    }

    let p44 = dir.path().join("s44.wav");
    let s44 = sine_buf(1000.0, 0.5, 44_100, 44_100);
    write_wav_f32(&p44, &s44).unwrap();
    let resamp = read_audio(&p44, 48_000).unwrap();
    assert_eq!(resamp.sample_rate, 48_000);
    assert!((resamp.len() as isize - 48_000).abs() <= 2);
    let peak = resamp.left[4000..44_000]
        .iter()
        .map(|v| v.abs())
        .fold(0.0_f64, f64::max);
    assert!((peak - 0.5).abs() < 0.01, "resampled peak={peak}");
}

#[test]
fn midi_parser_matches_python_baseline() {
    use midly::{Format, Header, MidiMessage, Smf, Timing, TrackEvent, TrackEventKind};
    let dir = tempdir().unwrap();
    let path = dir.path().join("note.mid");
    let smf = Smf {
        header: Header::new(Format::SingleTrack, Timing::Metrical(480.into())),
        tracks: vec![vec![
            TrackEvent {
                delta: 0.into(),
                kind: TrackEventKind::Midi {
                    channel: 0.into(),
                    message: MidiMessage::NoteOn {
                        key: 60.into(),
                        vel: 127.into(),
                    },
                },
            },
            TrackEvent {
                delta: 240.into(),
                kind: TrackEventKind::Midi {
                    channel: 0.into(),
                    message: MidiMessage::NoteOff {
                        key: 60.into(),
                        vel: 0.into(),
                    },
                },
            },
        ]],
    };
    smf.save(&path).unwrap();
    let notes = read_midi_notes(&path, Some(0)).unwrap();
    assert_eq!(notes.len(), 1);
    assert!((notes[0].beat - 0.0).abs() < 1e-9);
    assert!((notes[0].duration_beats - 0.5).abs() < 1e-9);
    assert_eq!(notes[0].key, 60);
    assert!((notes[0].velocity - 1.0).abs() < 1e-9);
}

#[test]
fn oversampler_and_wetmix_have_exact_integer_impulse_latency() {
    for (factor, expected_lat) in [(1u8, 0usize), (2, 15), (4, 23)] {
        let mut os = Oversampler::new(factor);
        assert_eq!(os.latency_samples(), expected_lat);
        let mut out = vec![0.0_f64; 64];
        for (i, slot) in out.iter_mut().enumerate() {
            let x = if i == 0 { 1.0 } else { 0.0 };
            *slot = os.process_sample(x, |s| s);
        }
        let (peak_idx, peak_val) = out
            .iter()
            .enumerate()
            .max_by(|(_, a), (_, b)| a.abs().total_cmp(&b.abs()))
            .unwrap();
        assert_eq!(
            peak_idx, expected_lat,
            "factor={factor} impulse peak mismatch"
        );
        let dc_sum: f64 = out.iter().sum();
        assert!(
            (dc_sum - 1.0).abs() < 1e-6,
            "factor={factor} dc_sum={dc_sum}"
        );
        assert!(
            *peak_val > 0.85 && *peak_val <= 1.001,
            "factor={factor} peak={peak_val}"
        );

        os.reset();
        let mut max_sine = 0.0_f64;
        for i in 0..2048 {
            let x = (TAU * 1000.0 * (i as f64) / 48_000.0).sin();
            let y = os.process_sample(x, |s| s);
            if i > 128 {
                max_sine = max_sine.max(y.abs());
            }
        }
        assert!(
            (max_sine - 1.0).abs() < 1e-4,
            "factor={factor} 1kHz gain={max_sine}"
        );
    }

    let tm = const_tm(120.0);
    let assets = AssetBank::new();
    let fx = CanonicalFx {
        id: "sat".into(),
        fx_type: "saturate".into(),
        bypass: false,
        wet: Param::Scalar(0.5),
        sidechain: None,
        kind: CanonicalFxKind::Saturate {
            drive: Param::Scalar(0.0),
            trim: Param::Scalar(0.0),
            mode: SaturateMode::HardClip,
            oversample: 2,
        },
    };
    let mut proc = build_processor(&fx, 48_000, 128, &assets).unwrap();
    assert_eq!(proc.latency_samples(), 15);
    let mut imp = StereoBuffer::zeros(64, 48_000);
    imp.left[0] = 0.5;
    imp.right[0] = 0.5;
    let out = run_fx(proc.as_mut(), &imp, None, &tm, 128);
    assert!(out.left[0].abs() < 1e-9);
    assert!(
        (out.left[15] - 0.483).abs() < 0.01,
        "aligned peak={}",
        out.left[15]
    );
    assert!((out.left.iter().sum::<f64>() - 0.5).abs() < 1e-6);
}

#[test]
fn partitioned_convolver_matches_direct_convolution_zero_latency() {
    let mut ir = vec![0.0_f64; 600];
    ir[0] = 0.5;
    ir[37] = -0.25;
    ir[300] = 0.3;
    ir[555] = 0.15;

    let mut conv = PartitionedConvolver::new(&ir, 256);
    let x: Vec<f64> = (0..1024).map(|i| ((i as f64) * 0.13).sin()).collect();
    for (n, &xn) in x.iter().enumerate() {
        let y = conv.process_sample(xn);
        let mut expected = 0.0;
        for (k, &hk) in ir.iter().enumerate() {
            if n >= k {
                expected += x[n - k] * hk;
            }
        }
        assert!(
            (y - expected).abs() < 1e-11,
            "n={n}: got {y}, expected {expected}"
        );
    }
}

#[test]
fn dynamics_fixes_transient_release_collapse_and_matches_sidechain_test() {
    let tm = const_tm(120.0);
    let assets = AssetBank::new();

    let fx_comp = CanonicalFx {
        id: "comp".into(),
        fx_type: "compress".into(),
        bypass: false,
        wet: Param::Scalar(1.0),
        sidechain: None,
        kind: CanonicalFxKind::Compress {
            threshold: Param::Scalar(-24.0),
            attack: Param::Scalar(2.0),
            release: Param::Scalar(120.0),
            ratio: Param::Scalar(10.0),
            depth: Param::Scalar(24.0),
            makeup_db: Param::Scalar(0.0),
            knee: 0.0,
            detector: DetectorMode::Peak,
            sc_hp_hz: None,
            lookahead_ms: 0.0,
        },
    };
    let mut comp = build_processor(&fx_comp, 48_000, 128, &assets).unwrap();
    let mut sig = StereoBuffer::zeros(12_000, 48_000);
    for i in 0..144 {
        sig.left[i] = 0.9;
        sig.right[i] = 0.9;
    }
    for i in 144..12_000 {
        sig.left[i] = 0.03;
        sig.right[i] = 0.03;
    }
    let out = run_fx(comp.as_mut(), &sig, None, &tm, 128);
    let ratio_at_20ms = out.left[1104] / sig.left[1104];
    assert!(
        ratio_at_20ms < 0.4,
        "transient release collapsed! ratio={ratio_at_20ms}"
    );
    assert!(comp.telemetry().max_gr_db.unwrap() > 10.0);

    let tone = sine_buf(1000.0, 0.4, 48_000, 48_000);
    let fx_duck = CanonicalFx {
        id: "duck".into(),
        fx_type: "duck".into(),
        bypass: false,
        wet: Param::Scalar(1.0),
        sidechain: None,
        kind: CanonicalFxKind::Duck {
            threshold: Param::Scalar(-32.0),
            attack: Param::Scalar(5.0),
            release: Param::Scalar(110.0),
            ratio: Param::Scalar(4.0),
            depth: Param::Scalar(6.0),
            makeup_db: Param::Scalar(0.0),
            knee: 0.0,
            detector: DetectorMode::Peak,
            sc_hp_hz: None,
            lookahead_ms: 0.0,
        },
    };
    let mut duck = build_processor(&fx_duck, 48_000, 128, &assets).unwrap();
    let out_duck = run_fx(duck.as_mut(), &tone, Some(&tone), &tm, 128);
    let peak = out_duck.left[30_000..40_000]
        .iter()
        .map(|v| v.abs())
        .fold(0.0_f64, f64::max);
    let expected = 0.4 * db_to_amp(-6.0);
    assert!(
        (peak - expected).abs() < 0.002,
        "duck peak={peak} vs expected={expected}"
    );
}

#[test]
fn limiter_is_isp_safe_and_reports_exact_lookahead_latency() {
    let tm = const_tm(120.0);
    let assets = AssetBank::new();
    let fx = CanonicalFx {
        id: "lim".into(),
        fx_type: "limit".into(),
        bypass: false,
        wet: Param::Scalar(1.0),
        sidechain: None,
        kind: CanonicalFxKind::Limit {
            ceiling_dbtp: Param::Scalar(-1.0),
            drive_db: Param::Scalar(9.0),
            lookahead_ms: 5.0,
            release_ms: 80.0,
            true_peak: true,
            link: true,
        },
    };
    let mut lim = build_processor(&fx, 48_000, 128, &assets).unwrap();
    assert_eq!(lim.latency_samples(), 240);

    let mut sig = StereoBuffer::zeros(24_000, 48_000);
    for i in 0..sig.len() {
        let v = 0.8 * (TAU * 0.25 * (i as f64) + std::f64::consts::FRAC_PI_4).sin();
        sig.left[i] = v;
        sig.right[i] = v;
    }
    let out = run_fx(lim.as_mut(), &sig, None, &tm, 128);
    let mut tp = StreamingTruePeak::new();
    let mut max_tp = 0.0_f64;
    for &s in &out.left {
        max_tp = max_tp.max(tp.process(s));
    }
    let max_dbtp = 20.0 * max_tp.max(1e-9).log10();
    assert!(
        max_dbtp <= -0.95,
        "ISP limiter exceeded -1.0 dBTP: {max_dbtp:.3}"
    );
    let tel = lim.telemetry();
    assert!(tel.max_gr_db.unwrap() > 6.0);
    assert!(tel.ceiling_hits.unwrap() > 100);
    assert!(tel.output_true_peak_dbtp.unwrap() <= -0.95);
}

#[test]
fn image_preserves_mid_and_sweep_passes_python_baseline() {
    let tm = const_tm(120.0);
    let assets = AssetBank::new();

    let mut x = sine_buf(1000.0, 0.4, 48_000, 48_000);
    for r in &mut x.right {
        *r *= -0.4;
    }
    let fx_img = CanonicalFx {
        id: "img".into(),
        fx_type: "image".into(),
        bypass: false,
        wet: Param::Scalar(1.0),
        sidechain: None,
        kind: CanonicalFxKind::Image {
            hz: 3000.0,
            low: Param::Scalar(1.6),
            high: Param::Scalar(0.5),
            phase: ImagePhase::Linear,
        },
    };
    let mut img = build_processor(&fx_img, 48_000, 128, &assets).unwrap();
    let lat = img.latency_samples();
    assert_eq!(lat, 512);
    let y = run_fx(img.as_mut(), &x, None, &tm, 128);
    for i in lat..x.len() {
        let mid_in = 0.5 * (x.left[i - lat] + x.right[i - lat]);
        let mid_out = 0.5 * (y.left[i] + y.right[i]);
        assert!((mid_in - mid_out).abs() < 1e-12, "mid drift at {i}");
    }
    let std_in = (x.left[2000..40_000].iter().map(|v| v * v).sum::<f64>() / 38_000.0).sqrt();
    let std_out = (y.left[2000..40_000].iter().map(|v| v * v).sum::<f64>() / 38_000.0).sqrt();
    assert!(
        std_out > std_in * 1.35,
        "std_out={std_out} vs std_in={std_in}"
    );

    let tone = sine_buf(1000.0, 0.4, 48_000, 48_000);
    let fx_sw = CanonicalFx {
        id: "sw".into(),
        fx_type: "sweep".into(),
        bypass: false,
        wet: Param::Scalar(1.0),
        sidechain: None,
        kind: CanonicalFxKind::Sweep {
            hz: Param::LegacyPoints(vec![[0.0, 5000.0], [0.5, 5000.0], [1.0, 200.0]]),
            q: Param::LegacyPoints(vec![[0.0, 0.75], [1.0, 1.5]]),
        },
    };
    let mut sw = build_processor(&fx_sw, 48_000, 128, &assets).unwrap();
    let sy = run_fx(sw.as_mut(), &tone, None, &tm, 128);
    let early = (sy.left[6000..12_000].iter().map(|v| v * v).sum::<f64>() / 6000.0).sqrt();
    let late = (sy.left[42_000..48_000].iter().map(|v| v * v).sum::<f64>() / 6000.0).sqrt();
    assert!(
        late < early * 0.01,
        "sweep failed: late={late}, early={early}"
    );

    for freq in [80.0, 1000.0, 8000.0] {
        let mut xo = Lr4Crossover3::new(165.0, 2600.0, 48_000.0);
        let mut e_in = 0.0;
        let mut e_out = 0.0;
        for i in 0..24_000 {
            let s = (TAU * freq * (i as f64) / 48_000.0).sin();
            let (lo, mid, hi) = xo.split(s);
            let sum = lo + mid + hi;
            if i >= 4000 {
                e_in += s * s;
                e_out += sum * sum;
            }
        }
        let ratio = (e_out / e_in).sqrt();
        assert!((ratio - 1.0).abs() < 0.02, "LR4 freq={freq} ratio={ratio}");
    }
}

#[test]
fn all_builtin_fx_variants_smoke_finite_with_wet_automation() {
    let tm = const_tm(135.0);
    let assets = AssetBank::new();
    let tone = sine_buf(440.0, 0.3, 12_000, 48_000);
    let wet = Param::LegacyPoints(vec![[0.0, 0.0], [1.0, 1.0]]);

    let kinds: Vec<(&str, CanonicalFxKind)> = vec![
        (
            "hp",
            CanonicalFxKind::Hp {
                hz: Param::Scalar(400.0),
                q: Param::Scalar(0.707),
                slope_db: 24,
            },
        ),
        (
            "lp",
            CanonicalFxKind::Lp {
                hz: Param::Scalar(2000.0),
                q: Param::Scalar(0.707),
                slope_db: 12,
            },
        ),
        (
            "bp",
            CanonicalFxKind::Bp {
                hz: Param::Scalar(1000.0),
                q: Param::Scalar(1.2),
                slope_db: 12,
            },
        ),
        (
            "notch",
            CanonicalFxKind::Notch {
                hz: Param::Scalar(440.0),
                q: Param::Scalar(2.0),
            },
        ),
        (
            "bell",
            CanonicalFxKind::Bell {
                hz: Param::Scalar(1000.0),
                q: Param::Scalar(1.0),
                db: Param::Scalar(4.0),
            },
        ),
        (
            "low_shelf",
            CanonicalFxKind::LowShelf {
                hz: Param::Scalar(200.0),
                q: Param::Scalar(0.707),
                db: Param::Scalar(3.0),
            },
        ),
        (
            "high_shelf",
            CanonicalFxKind::HighShelf {
                hz: Param::Scalar(5000.0),
                q: Param::Scalar(0.707),
                db: Param::Scalar(-3.0),
            },
        ),
        (
            "allpass",
            CanonicalFxKind::Allpass {
                hz: Param::Scalar(1000.0),
                q: Param::Scalar(0.707),
            },
        ),
        (
            "eq",
            CanonicalFxKind::Eq {
                bands: vec![EqBandSpec {
                    mode: SvfMode::Bell,
                    hz: Param::Scalar(440.0),
                    q: Param::Scalar(1.0),
                    db: Param::Scalar(-6.0),
                    slope_db: 12,
                }],
            },
        ),
        (
            "gain",
            CanonicalFxKind::Gain {
                db: Param::Scalar(-3.0),
            },
        ),
        (
            "width",
            CanonicalFxKind::Width {
                amount: Param::Scalar(1.5),
            },
        ),
        ("dc_block", CanonicalFxKind::DcBlock { hz: 20.0 }),
        (
            "saturate",
            CanonicalFxKind::Saturate {
                drive: Param::Scalar(6.0),
                trim: Param::Scalar(-2.0),
                mode: SaturateMode::Tube,
                oversample: 2,
            },
        ),
        (
            "multiband_drive",
            CanonicalFxKind::MultibandDrive {
                low_hz: 165.0,
                high_hz: 2600.0,
                drive: [Param::Scalar(1.1), Param::Scalar(2.8), Param::Scalar(1.7)],
                gain: [Param::Scalar(1.0), Param::Scalar(1.0), Param::Scalar(1.0)],
                mode: SaturateMode::Tanh,
                oversample: 2,
            },
        ),
        (
            "delay",
            CanonicalFxKind::Delay {
                beats: Param::Scalar(0.25),
                ms: None,
                feedback: Param::Scalar(0.35),
                pingpong: true,
                damping_hz: Param::Scalar(8000.0),
                hp_hz: Param::Scalar(100.0),
                mod_rate_hz: Param::Scalar(0.5),
                mod_depth_ms: Param::Scalar(1.0),
                max_delay_ms: 2000.0,
            },
        ),
        (
            "room_fdn",
            CanonicalFxKind::Room {
                mode: RoomMode::Fdn,
                seconds: 0.8,
                pre_delay_ms: 10.0,
                ir_file: None,
                hp_hz: 170.0,
                lp_hz: 9000.0,
                damping_hz: Param::Scalar(6000.0),
                width: Param::Scalar(1.0),
                seed: 57,
            },
        ),
        (
            "room_conv",
            CanonicalFxKind::Room {
                mode: RoomMode::Conv,
                seconds: 0.45,
                pre_delay_ms: 9.0,
                ir_file: None,
                hp_hz: 170.0,
                lp_hz: 9000.0,
                damping_hz: Param::Scalar(6500.0),
                width: Param::Scalar(1.0),
                seed: 57,
            },
        ),
        (
            "image_zl",
            CanonicalFxKind::Image {
                hz: 1200.0,
                low: Param::Scalar(0.5),
                high: Param::Scalar(1.5),
                phase: ImagePhase::ZeroLatency,
            },
        ),
    ];

    for (name, kind) in kinds {
        let fx = CanonicalFx {
            id: name.into(),
            fx_type: name.into(),
            bypass: false,
            wet: wet.clone(),
            sidechain: None,
            kind,
        };
        let mut proc = build_processor(&fx, 48_000, 128, &assets).unwrap();
        let out = run_fx(proc.as_mut(), &tone, Some(&tone), &tm, 128);
        assert!(out.is_all_finite(), "non-finite output on {name}");
        assert_eq!(out.len(), tone.len());
    }
}

#[test]
fn stack_sampler_choke_clips_and_modular_neuro_synth() {
    let tm = const_tm(120.0);
    let sr = 48_000;

    let stack_src = CanonicalSource::Stack {
        spec: CanonicalStack {
            voices: vec![[0.0, 0.13, 0.0], [21.0, 0.07, 0.7]],
            harmonics: vec![1.0, 0.25, 0.33],
            seed: 42,
            attack: 5.0,
            decay: 120.0,
            sustain: 0.82,
            release: 65.0,
            glide: 19.0,
            bend: 0.0,
            drift: 2.0,
            spread: Param::LegacyPoints(vec![[0.0, 0.4], [2.0, 1.5]]),
            filter: None,
        },
        notes: vec![],
    };
    let assets = AssetBank::new();
    let mut stack = build_source(&stack_src, sr, 128, &assets).unwrap();
    let render_stack = |src: &mut dyn AudioSource| -> StereoBuffer {
        let mut out = StereoBuffer::zeros(48_000, sr);
        for pos in (0..48_000).step_by(128) {
            let len = (48_000 - pos).min(128);
            let mut evs = Vec::new();
            if pos == 0 {
                evs.push(BlockNoteEvent {
                    sample_offset: 0,
                    kind: NoteEventKind::NoteOn {
                        key: 60,
                        velocity: 0.9,
                        channel: 0,
                        duration_frames: 14_000,
                        pitch_offset_cents: 0.0,
                        pan: 0.0,
                        slide: false,
                        bend: None,
                    },
                });
            }
            if pos == 12_032 {
                evs.push(BlockNoteEvent {
                    sample_offset: 0,
                    kind: NoteEventKind::NoteOn {
                        key: 64,
                        velocity: 1.0,
                        channel: 0,
                        duration_frames: 12_000,
                        pitch_offset_cents: 0.0,
                        pan: 0.0,
                        slide: false,
                        bend: None,
                    },
                });
            }
            let ctx = ProcessContext {
                sample_rate: sr,
                musical_start_frame: pos as i64,
                block_len: len,
                tempo_map: &tm,
                sidechain: None,
            };
            let mut blk = out.slice_mut(pos, pos + len);
            src.render_block(&mut blk, &evs, &ctx);
        }
        out
    };
    let s1 = render_stack(stack.as_mut());
    stack.reset(sr, 128);
    let s2 = render_stack(stack.as_mut());
    assert_eq!(s1.left, s2.left);
    let rms = (s1.left.iter().map(|v| v * v).sum::<f64>() / (s1.len() as f64)).sqrt();
    assert!(rms > 0.01, "stack rms={rms}");

    let mut bank = AssetBank::new();
    let sample_path = std::path::PathBuf::from("hat.wav");
    bank.buffers.insert(
        sample_path.clone(),
        Arc::new(sine_buf(6000.0, 0.5, 24_000, sr)),
    );

    let sampler_src = CanonicalSource::Sampler {
        spec: CanonicalSampler {
            zones: vec![
                CanonicalSamplerZone {
                    name: Some("open_hat".into()),
                    file: sample_path.clone(),
                    key_lo: 46,
                    key_hi: 46,
                    root_key: 46,
                    vel_lo: 0.0,
                    vel_hi: 1.0,
                    mode: ZoneMode::OneShot,
                    choke_group: Some("hats".into()),
                    gain_db: 0.0,
                    pan: 0.0,
                    tune_cents: 0.0,
                    trim_start_sec: None,
                    trim_end_sec: None,
                    reverse: false,
                    loop_sample: false,
                    amp_env: None,
                    pitch_env: None,
                    filter: None,
                },
                CanonicalSamplerZone {
                    name: Some("closed_hat".into()),
                    file: sample_path.clone(),
                    key_lo: 42,
                    key_hi: 42,
                    root_key: 42,
                    vel_lo: 0.0,
                    vel_hi: 1.0,
                    mode: ZoneMode::OneShot,
                    choke_group: Some("hats".into()),
                    gain_db: 0.0,
                    pan: 0.0,
                    tune_cents: 0.0,
                    trim_start_sec: None,
                    trim_end_sec: Some(0.01),
                    reverse: false,
                    loop_sample: false,
                    amp_env: Some(ZoneAdsrSpec {
                        attack_ms: 0.5,
                        decay_ms: 5.0,
                        sustain: 1.0,
                        release_ms: 5.0,
                    }),
                    pitch_env: None,
                    filter: None,
                },
            ],
        },
        notes: vec![],
    };
    let mut sampler = build_source(&sampler_src, sr, 128, &bank).unwrap();
    let mut out_samp = StereoBuffer::zeros(12_000, sr);
    for pos in (0..12_000).step_by(128) {
        let len = (12_000 - pos).min(128);
        let mut evs = Vec::new();
        if pos == 0 {
            evs.push(BlockNoteEvent {
                sample_offset: 0,
                kind: NoteEventKind::NoteOn {
                    key: 46,
                    velocity: 1.0,
                    channel: 0,
                    duration_frames: 1000,
                    pitch_offset_cents: 0.0,
                    pan: 0.0,
                    slide: false,
                    bend: None,
                },
            });
        }
        if pos == 2048 {
            evs.push(BlockNoteEvent {
                sample_offset: 0,
                kind: NoteEventKind::NoteOn {
                    key: 42,
                    velocity: 1.0,
                    channel: 0,
                    duration_frames: 500,
                    pitch_offset_cents: 0.0,
                    pan: 0.0,
                    slide: false,
                    bend: None,
                },
            });
        }
        let ctx = ProcessContext {
            sample_rate: sr,
            musical_start_frame: pos as i64,
            block_len: len,
            tempo_map: &tm,
            sidechain: None,
        };
        let mut blk = out_samp.slice_mut(pos, pos + len);
        sampler.render_block(&mut blk, &evs, &ctx);
    }
    let before_choke = out_samp.left[1000..1500]
        .iter()
        .map(|v| v.abs())
        .fold(0.0_f64, f64::max);
    let after_choke = out_samp.left[5000..10_000]
        .iter()
        .map(|v| v.abs())
        .fold(0.0_f64, f64::max);
    assert!(before_choke > 0.3);
    assert!(after_choke < 1e-6, "choke failed: {after_choke}");

    let clip_src = CanonicalSource::AudioClips {
        clips: vec![CanonicalAudioClip {
            file: sample_path,
            start_beat: 0.0,
            offset_sec: 0.0,
            length_beats: Some(0.5),
            length_sec: None,
            gain_db: 0.0,
            fade_in_ms: 0.0,
            fade_out_ms: 0.0,
            pitch_semitones: 0.0,
            reverse: false,
            stretch_mode: StretchMode::None,
        }],
    };
    let mut clips = build_source(&clip_src, sr, 128, &bank).unwrap();
    let mut cbuf = StereoBuffer::zeros(12_000, sr);
    for pos in (0..12_000).step_by(128) {
        let len = (12_000 - pos).min(128);
        let ctx = ProcessContext {
            sample_rate: sr,
            musical_start_frame: pos as i64,
            block_len: len,
            tempo_map: &tm,
            sidechain: None,
        };
        let mut blk = cbuf.slice_mut(pos, pos + len);
        clips.render_block(&mut blk, &[], &ctx);
    }
    assert!(cbuf.left[100].abs() > 0.0);

    let mut nodes = BTreeMap::new();
    nodes.insert(
        "pitch".into(),
        ModularNodeSpec::Pitch {
            octave: 0,
            semitones: 0.0,
            cents: 0.0,
            mod_in: None,
            mod_semitones: 0.0,
        },
    );
    nodes.insert(
        "env".into(),
        ModularNodeSpec::Adsr {
            attack_ms: 5.0,
            decay_ms: 120.0,
            sustain: 0.85,
            release_ms: 80.0,
            curve: 1.0,
        },
    );
    nodes.insert(
        "lfo".into(),
        ModularNodeSpec::Lfo {
            shape: LfoShape::Sine,
            rate: LfoRate::Beats { beats: 1.0 },
            center: 1.0,
            depth: 0.6,
            phase: 0.0,
            retrigger: false,
            seed: 0,
        },
    );
    nodes.insert(
        "fm".into(),
        ModularNodeSpec::FmOsc {
            freq: SignalOrParam::NodeRef("pitch".into()),
            index: SignalOrParam::NodeRef("lfo".into()),
            ratio: SignalOrParam::scalar(2.0),
            warp: SignalOrParam::scalar(0.3),
            drive: 2.25,
            phase: 0.0,
            oversample: 2,
        },
    );
    nodes.insert(
        "formant".into(),
        ModularNodeSpec::FormantSweep {
            input: "fm".into(),
            mode: FormantMode::Stft,
            bands: vec![FormantBand {
                hz: SignalOrParam::Param(Param::LegacyPoints(vec![[0.0, 700.0], [1.0, 1800.0]])),
                width_oct: SignalOrParam::scalar(0.5),
                db: SignalOrParam::scalar(6.0),
            }],
            fft_size: 512,
            hop_size: 128,
        },
    );
    nodes.insert(
        "comb".into(),
        ModularNodeSpec::Comb {
            input: "formant".into(),
            delay_ms: SignalOrParam::scalar(2.0),
            depth: SignalOrParam::scalar(0.75),
            feedback: SignalOrParam::scalar(0.2),
            damping_hz: SignalOrParam::scalar(12_000.0),
            stereo_detune: 0.022,
            max_delay_ms: 30.0,
        },
    );
    nodes.insert(
        "drive".into(),
        ModularNodeSpec::SplitDrive {
            input: "comb".into(),
            low_hz: 165.0,
            high_hz: 2600.0,
            drive: [
                SignalOrParam::scalar(1.1),
                SignalOrParam::scalar(2.8),
                SignalOrParam::scalar(1.7),
            ],
            gain: [
                SignalOrParam::scalar(1.0),
                SignalOrParam::scalar(1.0),
                SignalOrParam::scalar(1.0),
            ],
            mode: SaturateMode::Tanh,
            oversample: 2,
        },
    );
    nodes.insert(
        "wide".into(),
        ModularNodeSpec::Width {
            input: "drive".into(),
            amount: SignalOrParam::scalar(0.6),
            low_hz: 300.0,
            rms_match: true,
        },
    );
    nodes.insert(
        "out".into(),
        ModularNodeSpec::Math {
            op: MathOp::Mul,
            a: SignalOrParam::NodeRef("wide".into()),
            b: Some(SignalOrParam::NodeRef("env".into())),
            scale: 1.0,
            offset: 0.0,
            min: -1e6,
            max: 1e6,
        },
    );

    let mod_src = CanonicalSource::Modular {
        spec: ModularSpec {
            polyphony: PolyphonyMode::Mono,
            max_voices: 1,
            glide_ms: 20.0,
            slide_only: false,
            nodes,
            output: "out".into(),
        },
        notes: vec![],
    };
    let mut modular = build_source(&mod_src, sr, 128, &bank).unwrap();
    assert_eq!(modular.latency_samples(), 15 + 512 + 15);
    let mut mbuf = StereoBuffer::zeros(16_384, sr);
    for pos in (0..16_384).step_by(128) {
        let len = (16_384 - pos).min(128);
        let mut evs = Vec::new();
        if pos == 0 {
            evs.push(BlockNoteEvent {
                sample_offset: 0,
                kind: NoteEventKind::NoteOn {
                    key: 41,
                    velocity: 0.95,
                    channel: 0,
                    duration_frames: 12_000,
                    pitch_offset_cents: 0.0,
                    pan: 0.0,
                    slide: false,
                    bend: None,
                },
            });
        }
        let ctx = ProcessContext {
            sample_rate: sr,
            musical_start_frame: pos as i64,
            block_len: len,
            tempo_map: &tm,
            sidechain: None,
        };
        let mut blk = mbuf.slice_mut(pos, pos + len);
        modular.render_block(&mut blk, &evs, &ctx);
    }
    assert!(mbuf.is_all_finite());
    let m_rms = (mbuf.left[2000..12_000].iter().map(|v| v * v).sum::<f64>() / 10_000.0).sqrt();
    assert!(m_rms > 0.02, "modular neuro bass rms={m_rms}");

    let mut n2 = BTreeMap::new();
    n2.insert(
        "saw".into(),
        ModularNodeSpec::Osc {
            wave: OscWave::SuperSaw,
            freq: SignalOrParam::scalar(110.0),
            phase: 0.0,
            pulse_width: SignalOrParam::scalar(0.5),
            retrigger: false,
            sync_in: None,
            detune_cents: 15.0,
            voices: 5,
            spread: 0.8,
            seed: 1,
        },
    );
    n2.insert(
        "noise".into(),
        ModularNodeSpec::Osc {
            wave: OscWave::PinkNoise,
            freq: SignalOrParam::scalar(100.0),
            phase: 0.0,
            pulse_width: SignalOrParam::scalar(0.5),
            retrigger: false,
            sync_in: None,
            detune_cents: 0.0,
            voices: 1,
            spread: 0.0,
            seed: 2,
        },
    );
    n2.insert(
        "pair".into(),
        ModularNodeSpec::StereoPair {
            mid: SignalOrParam::NodeRef("saw".into()),
            side: SignalOrParam::NodeRef("noise".into()),
            width: SignalOrParam::scalar(0.2),
        },
    );
    n2.insert(
        "curve".into(),
        ModularNodeSpec::EnvCurve {
            points: vec![
                Breakpoint {
                    beat: 0.0,
                    value: 400.0,
                    curve: CurveKind::Linear,
                    tension: None,
                },
                Breakpoint {
                    beat: 0.2,
                    value: 2400.0,
                    curve: CurveKind::Linear,
                    tension: None,
                },
            ],
            mode: EnvCurveMode::NoteTime,
        },
    );
    n2.insert(
        "flt".into(),
        ModularNodeSpec::Svf {
            input: "pair".into(),
            mode: SvfMode::Lp,
            hz: SignalOrParam::NodeRef("curve".into()),
            q: SignalOrParam::scalar(1.5),
            db: SignalOrParam::scalar(0.0),
            slope_db: 24,
        },
    );
    n2.insert(
        "bs".into(),
        ModularNodeSpec::Bandshape {
            input: "flt".into(),
            bands: vec![
                BandshapePoint {
                    low_hz: None,
                    high_hz: Some(300.0),
                    amp: 0.5,
                },
                BandshapePoint {
                    low_hz: Some(300.0),
                    high_hz: Some(3000.0),
                    amp: 0.5,
                },
            ],
            order: 4,
        },
    );
    let mod2_src = CanonicalSource::Modular {
        spec: ModularSpec {
            polyphony: PolyphonyMode::Drone,
            max_voices: 1,
            glide_ms: 0.0,
            slide_only: false,
            nodes: n2,
            output: "bs".into(),
        },
        notes: vec![],
    };
    let mut mod2 = build_source(&mod2_src, sr, 128, &bank).unwrap();
    let mut mbuf2 = StereoBuffer::zeros(4096, sr);
    for pos in (0..4096).step_by(128) {
        let ctx = ProcessContext {
            sample_rate: sr,
            musical_start_frame: pos as i64,
            block_len: 128,
            tempo_map: &tm,
            sidechain: None,
        };
        let mut blk = mbuf2.slice_mut(pos, pos + 128);
        mod2.render_block(&mut blk, &[], &ctx);
    }
    assert!(mbuf2.is_all_finite());
    let m2_rms = (mbuf2.left[512..4096].iter().map(|v| v * v).sum::<f64>() / 3584.0).sqrt();
    assert!(m2_rms > 0.02, "drone modular rms={m2_rms}");
}

#[test]
fn super_pulse_ott_and_transient_shaper_work() {
    use crate::fx::build_processor;
    use crate::inst::{AssetBank, build_source};
    use std::collections::BTreeMap;
    use stemdesk_schema::{
        CanonicalFx, CanonicalFxKind, CanonicalSource, ModularNodeSpec, ModularSpec, OscWave,
        Param, PolyphonyMode, SignalOrParam,
    };

    let sr = 48_000;
    let tm = TempoMap::constant(185.0, TimeSig::default()).unwrap();
    let bank = AssetBank::default();

    let mut nodes = BTreeMap::new();
    nodes.insert(
        "sp".into(),
        ModularNodeSpec::Osc {
            wave: OscWave::SuperPulse,
            freq: SignalOrParam::scalar(440.0),
            phase: 0.0,
            pulse_width: SignalOrParam::scalar(0.25),
            retrigger: false,
            sync_in: None,
            detune_cents: 18.0,
            voices: 5,
            spread: 0.85,
            seed: 42,
        },
    );
    let src_spec = CanonicalSource::Modular {
        spec: ModularSpec {
            polyphony: PolyphonyMode::Drone,
            max_voices: 1,
            glide_ms: 0.0,
            slide_only: false,
            nodes,
            output: "sp".into(),
        },
        notes: vec![],
    };
    let mut src = build_source(&src_spec, sr, 256, &bank).unwrap();
    let mut buf = StereoBuffer::zeros(4096, sr);
    for pos in (0..4096).step_by(256) {
        let ctx = ProcessContext {
            sample_rate: sr,
            musical_start_frame: pos as i64,
            block_len: 256,
            tempo_map: &tm,
            sidechain: None,
        };
        let mut blk = buf.slice_mut(pos, pos + 256);
        src.render_block(&mut blk, &[], &ctx);
    }
    let diff_sq: f64 = buf
        .left
        .iter()
        .zip(buf.right.iter())
        .map(|(l, r)| (l - r) * (l - r))
        .sum();
    assert!(diff_sq > 1.0, "SuperPulse should be genuinely stereo");

    let mut ott = build_processor(
        &CanonicalFx {
            id: "ott".into(),
            fx_type: "ott".into(),
            bypass: false,
            wet: Param::Scalar(1.0),
            sidechain: None,
            kind: CanonicalFxKind::Ott {
                low_hz: 140.0,
                high_hz: 2500.0,
                depth: Param::Scalar(0.6),
                time: 1.0,
                in_gain_db: Param::Scalar(0.0),
                out_gain_db: Param::Scalar(0.0),
                band_gains_db: [0.0, 0.0, 2.0],
                upward_ratio: 4.0,
                downward_ratio: 8.0,
                max_up_db: 15.0,
            },
        },
        sr,
        256,
        &bank,
    )
    .unwrap();
    let mut tr = build_processor(
        &CanonicalFx {
            id: "tr".into(),
            fx_type: "transient".into(),
            bypass: false,
            wet: Param::Scalar(1.0),
            sidechain: None,
            kind: CanonicalFxKind::Transient {
                attack_db: Param::Scalar(4.0),
                sustain_db: Param::Scalar(-2.0),
                speed: 1.0,
            },
        },
        sr,
        256,
        &bank,
    )
    .unwrap();
    for pos in (0..4096).step_by(256) {
        let ctx = ProcessContext {
            sample_rate: sr,
            musical_start_frame: pos as i64,
            block_len: 256,
            tempo_map: &tm,
            sidechain: None,
        };
        let mut blk = buf.slice_mut(pos, pos + 256);
        ott.process(&mut blk, &ctx);
        tr.process(&mut blk, &ctx);
    }
    assert!(buf.is_all_finite());
}

#[test]
fn chorus_phaser_clipper_and_modal_bank_work() {
    use crate::fx::build_processor;
    use crate::inst::{AssetBank, build_source};
    use std::collections::BTreeMap;
    use stemdesk_schema::{
        CanonicalFx, CanonicalFxKind, CanonicalSource, ModalModeSpec, ModularNodeSpec, ModularSpec,
        OscWave, Param, PolyphonyMode, SignalOrParam,
    };

    let sr = 48_000;
    let tm = TempoMap::constant(185.0, TimeSig::default()).unwrap();
    let bank = AssetBank::default();

    let mut nodes = BTreeMap::new();
    nodes.insert(
        "nz".into(),
        ModularNodeSpec::Osc {
            wave: OscWave::WhiteNoise,
            freq: SignalOrParam::scalar(1000.0),
            phase: 0.0,
            pulse_width: SignalOrParam::scalar(0.5),
            retrigger: false,
            sync_in: None,
            detune_cents: 0.0,
            voices: 1,
            spread: 0.0,
            seed: 7,
        },
    );
    nodes.insert(
        "mb".into(),
        ModularNodeSpec::ModalBank {
            input: "nz".into(),
            freq: SignalOrParam::scalar(220.0),
            modes: vec![
                ModalModeSpec {
                    ratio: 1.0,
                    decay_ms: 45.0,
                    gain: 1.0,
                    pan: -0.2,
                },
                ModalModeSpec {
                    ratio: 1.62,
                    decay_ms: 30.0,
                    gain: 0.7,
                    pan: 0.2,
                },
            ],
        },
    );
    let src_spec = CanonicalSource::Modular {
        spec: ModularSpec {
            polyphony: PolyphonyMode::Drone,
            max_voices: 1,
            glide_ms: 0.0,
            slide_only: false,
            nodes,
            output: "mb".into(),
        },
        notes: vec![],
    };
    let mut src = build_source(&src_spec, sr, 256, &bank).unwrap();
    let mut buf = StereoBuffer::zeros(4096, sr);
    for pos in (0..4096).step_by(256) {
        let ctx = ProcessContext {
            sample_rate: sr,
            musical_start_frame: pos as i64,
            block_len: 256,
            tempo_map: &tm,
            sidechain: None,
        };
        let mut blk = buf.slice_mut(pos, pos + 256);
        src.render_block(&mut blk, &[], &ctx);
    }
    let rms = (buf.left.iter().map(|v| v * v).sum::<f64>() / buf.left.len() as f64).sqrt();
    assert!(
        rms > 0.005,
        "ModalBank should resonate with noise input, rms={rms}"
    );

    let mut chorus = build_processor(
        &CanonicalFx {
            id: "ch".into(),
            fx_type: "chorus".into(),
            bypass: false,
            wet: Param::Scalar(0.5),
            sidechain: None,
            kind: CanonicalFxKind::Chorus {
                rate_hz: Param::Scalar(1.2),
                depth_ms: Param::Scalar(3.0),
                delay_ms: 9.0,
                feedback: Param::Scalar(0.15),
                hp_hz: 200.0,
                lp_hz: 12000.0,
                width: Param::Scalar(1.3),
            },
        },
        sr,
        256,
        &bank,
    )
    .unwrap();
    let mut phaser = build_processor(
        &CanonicalFx {
            id: "ph".into(),
            fx_type: "phaser".into(),
            bypass: false,
            wet: Param::Scalar(0.8),
            sidechain: None,
            kind: CanonicalFxKind::Phaser {
                stages: 6,
                rate_hz: Param::Scalar(0.9),
                min_hz: 300.0,
                max_hz: 4500.0,
                feedback: Param::Scalar(0.5),
                stereo_phase: 0.25,
            },
        },
        sr,
        256,
        &bank,
    )
    .unwrap();
    let mut clipper = build_processor(
        &CanonicalFx {
            id: "cl".into(),
            fx_type: "clipper".into(),
            bypass: false,
            wet: Param::Scalar(1.0),
            sidechain: None,
            kind: CanonicalFxKind::Clipper {
                ceiling_db: Param::Scalar(-3.0),
                drive_db: Param::Scalar(12.0),
                knee_db: 3.0,
                asymmetry: 0.15,
                tone_hz: 8000.0,
                oversample: 2,
            },
        },
        sr,
        256,
        &bank,
    )
    .unwrap();

    for pos in (0..4096).step_by(256) {
        let ctx = ProcessContext {
            sample_rate: sr,
            musical_start_frame: pos as i64,
            block_len: 256,
            tempo_map: &tm,
            sidechain: None,
        };
        let mut blk = buf.slice_mut(pos, pos + 256);
        chorus.process(&mut blk, &ctx);
        phaser.process(&mut blk, &ctx);
        clipper.process(&mut blk, &ctx);
    }
    assert!(buf.is_all_finite());
    let peak = buf
        .left
        .iter()
        .chain(buf.right.iter())
        .fold(0.0_f64, |acc, &v| acc.max(v.abs()));
    assert!(
        peak <= 0.95,
        "Clipper should limit peak cleanly, peak={peak}"
    );
}

#[test]
fn diffuser_widens_highs_and_keeps_low_band_mono() {
    use crate::inst::AssetBank;
    let sr = 48_000;
    let tm = TempoMap::constant(120.0, TimeSig::default()).unwrap();
    let bank = AssetBank::default();
    let fx_spec = CanonicalFx {
        id: "df".into(),
        fx_type: "diffuser".into(),
        bypass: false,
        wet: Param::Scalar(1.0),
        sidechain: None,
        kind: CanonicalFxKind::Diffuser {
            stages: 6,
            low_hz: 180.0,
            freq_hz: Param::Scalar(1200.0),
            spread: Param::Scalar(0.75),
            haas_ms: 0.0,
        },
    };

    // High-band mono sine (1 kHz) should gain strong stereo side energy with unity per-channel RMS.
    let mut hi_fx = build_processor(&fx_spec, sr, 256, &bank).unwrap();
    assert_eq!(hi_fx.latency_samples(), 0);
    let mut hi_buf = StereoBuffer::zeros(4096, sr);
    for i in 0..4096 {
        let s = (std::f64::consts::TAU * 1000.0 * (i as f64) / (sr as f64)).sin() * 0.5;
        hi_buf.left[i] = s;
        hi_buf.right[i] = s;
    }
    for pos in (0..4096).step_by(256) {
        let ctx = ProcessContext {
            sample_rate: sr,
            musical_start_frame: pos as i64,
            block_len: 256,
            tempo_map: &tm,
            sidechain: None,
        };
        let mut blk = hi_buf.slice_mut(pos, pos + 256);
        hi_fx.process(&mut blk, &ctx);
    }
    assert!(hi_buf.is_all_finite());
    let (mut side_sq, mut l_sq, mut r_sq) = (0.0, 0.0, 0.0);
    for i in 1024..4096 {
        let l = hi_buf.left[i];
        let r = hi_buf.right[i];
        let s = 0.5 * (l - r);
        side_sq += s * s;
        l_sq += l * l;
        r_sq += r * r;
    }
    let n = (4096 - 1024) as f64;
    let side_rms = (side_sq / n).sqrt();
    let l_rms = (l_sq / n).sqrt();
    let r_rms = (r_sq / n).sqrt();
    assert!(
        side_rms > 0.10,
        "Diffuser should decorrelate 1 kHz mono into stereo side, side_rms={side_rms}"
    );
    assert!(
        (l_rms - 0.3535).abs() < 0.03 && (r_rms - 0.3535).abs() < 0.03,
        "Diffuser should preserve per-channel energy, l_rms={l_rms} r_rms={r_rms}"
    );

    // Low-band mono sine (60 Hz < low_hz=180 Hz) must stay strictly mono.
    let mut lo_fx = build_processor(&fx_spec, sr, 256, &bank).unwrap();
    let mut lo_buf = StereoBuffer::zeros(8192, sr);
    for i in 0..8192 {
        let s = (std::f64::consts::TAU * 60.0 * (i as f64) / (sr as f64)).sin() * 0.5;
        lo_buf.left[i] = s;
        lo_buf.right[i] = s;
    }
    for pos in (0..8192).step_by(256) {
        let ctx = ProcessContext {
            sample_rate: sr,
            musical_start_frame: pos as i64,
            block_len: 256,
            tempo_map: &tm,
            sidechain: None,
        };
        let mut blk = lo_buf.slice_mut(pos, pos + 256);
        lo_fx.process(&mut blk, &ctx);
    }
    assert!(lo_buf.is_all_finite());
    let max_lo_diff = (2048..8192)
        .map(|i| (lo_buf.left[i] - lo_buf.right[i]).abs())
        .fold(0.0_f64, f64::max);
    assert!(
        max_lo_diff < 2e-3,
        "Diffuser must preserve mono below low_hz, max_lo_diff={max_lo_diff}"
    );
}

#[test]
fn velocity_keytrack_slide_only_and_hard_sync_work() {
    use crate::inst::{AssetBank, build_source};
    use std::collections::BTreeMap;
    use stemdesk_schema::{
        CanonicalSource, MathOp, ModularNodeSpec, ModularSpec, OscWave, PolyphonyMode,
        SignalOrParam,
    };

    let sr = 48_000;
    let tm = TempoMap::constant(120.0, TimeSig::default()).unwrap();
    let bank = AssetBank::default();

    // 1) Velocity + KeyTrack direct numerical accuracy
    let mut nodes = BTreeMap::new();
    nodes.insert(
        "vel".into(),
        ModularNodeSpec::Velocity {
            curve: 1.0,
            min: 0.1,
            max: 1.0,
        },
    );
    nodes.insert(
        "kt".into(),
        ModularNodeSpec::KeyTrack {
            root_midi: 60.0,
            scale: 1.0,
            offset: 1.0,
        },
    );
    nodes.insert(
        "prod".into(),
        ModularNodeSpec::Math {
            op: MathOp::Mul,
            a: SignalOrParam::NodeRef("vel".into()),
            b: Some(SignalOrParam::NodeRef("kt".into())),
            scale: 1.0,
            offset: 0.0,
            min: -1e6,
            max: 1e6,
        },
    );
    let vk_src = CanonicalSource::Modular {
        spec: ModularSpec {
            polyphony: PolyphonyMode::Mono,
            max_voices: 1,
            glide_ms: 0.0,
            slide_only: false,
            nodes,
            output: "prod".into(),
        },
        notes: vec![],
    };
    let mut vk = build_source(&vk_src, sr, 128, &bank).unwrap();
    let mut buf = StereoBuffer::zeros(256, sr);
    let ctx0 = ProcessContext {
        sample_rate: sr,
        musical_start_frame: 0,
        block_len: 128,
        tempo_map: &tm,
        sidechain: None,
    };
    // Key 60 (kt=1.0), vel 0.2 (vel=0.1 + 0.9*0.2 = 0.28) => 0.28
    vk.render_block(
        &mut buf.slice_mut(0, 128),
        &[BlockNoteEvent {
            sample_offset: 0,
            kind: NoteEventKind::NoteOn {
                key: 60,
                velocity: 0.2,
                channel: 0,
                duration_frames: 128,
                pitch_offset_cents: 0.0,
                pan: 0.0,
                slide: false,
                bend: None,
            },
        }],
        &ctx0,
    );
    assert!((buf.left[10] - 0.28).abs() < 1e-6, "got {}", buf.left[10]);

    // Key 72 (kt=2.0), vel 1.0 (vel=1.0) => 2.0
    vk.render_block(
        &mut buf.slice_mut(128, 256),
        &[BlockNoteEvent {
            sample_offset: 0,
            kind: NoteEventKind::NoteOn {
                key: 72,
                velocity: 1.0,
                channel: 0,
                duration_frames: 128,
                pitch_offset_cents: 0.0,
                pan: 0.0,
                slide: false,
                bend: None,
            },
        }],
        &ctx0,
    );
    assert!((buf.left[138] - 2.0).abs() < 1e-6, "got {}", buf.left[138]);

    // 2) Per-note slide with slide_only=true: Pitch outputs exact Hz so we can inspect glide directly
    let mut slide_nodes = BTreeMap::new();
    slide_nodes.insert(
        "p".into(),
        ModularNodeSpec::Pitch {
            octave: 0,
            semitones: 0.0,
            cents: 0.0,
            mod_in: None,
            mod_semitones: 0.0,
        },
    );
    let slide_src = CanonicalSource::Modular {
        spec: ModularSpec {
            polyphony: PolyphonyMode::Mono,
            max_voices: 1,
            glide_ms: 80.0,
            slide_only: true,
            nodes: slide_nodes,
            output: "p".into(),
        },
        notes: vec![],
    };
    let mut sl = build_source(&slide_src, sr, 128, &bank).unwrap();
    let mut sbuf = StereoBuffer::zeros(20_480, sr);
    for pos in (0..20_480).step_by(128) {
        let mut evs = Vec::new();
        if pos == 0 {
            evs.push(BlockNoteEvent {
                sample_offset: 0,
                kind: NoteEventKind::NoteOn {
                    key: 48, // C3 ~ 130.81 Hz
                    velocity: 0.9,
                    channel: 0,
                    duration_frames: 1024,
                    pitch_offset_cents: 0.0,
                    pan: 0.0,
                    slide: false,
                    bend: None,
                },
            });
        } else if pos == 1024 {
            // Non-slide note: must snap IMMEDIATELY to C4 (~261.63 Hz) despite slide_only=true & glide_ms=80
            evs.push(BlockNoteEvent {
                sample_offset: 0,
                kind: NoteEventKind::NoteOff {
                    key: 48,
                    channel: 0,
                },
            });
            evs.push(BlockNoteEvent {
                sample_offset: 0,
                kind: NoteEventKind::NoteOn {
                    key: 60,
                    velocity: 0.9,
                    channel: 0,
                    duration_frames: 1024,
                    pitch_offset_cents: 0.0,
                    pan: 0.0,
                    slide: false,
                    bend: None,
                },
            });
        } else if pos == 2048 {
            // Slide note: must glide smoothly from C4 (~261.63 Hz) up to C5 (~523.25 Hz)
            evs.push(BlockNoteEvent {
                sample_offset: 0,
                kind: NoteEventKind::NoteOff {
                    key: 60,
                    channel: 0,
                },
            });
            evs.push(BlockNoteEvent {
                sample_offset: 0,
                kind: NoteEventKind::NoteOn {
                    key: 72,
                    velocity: 0.9,
                    channel: 0,
                    duration_frames: 18_000,
                    pitch_offset_cents: 0.0,
                    pan: 0.0,
                    slide: true,
                    bend: None,
                },
            });
        }
        let ctx = ProcessContext {
            sample_rate: sr,
            musical_start_frame: pos as i64,
            block_len: 128,
            tempo_map: &tm,
            sidechain: None,
        };
        sl.render_block(&mut sbuf.slice_mut(pos, pos + 128), &evs, &ctx);
    }
    let hz_c4 = 261.625_565_3;
    let hz_c5 = 523.251_130_6;
    assert!(
        (sbuf.left[1024] - hz_c4).abs() < 0.2,
        "non-slide note should snap immediately, got {}",
        sbuf.left[1024]
    );
    assert!(
        sbuf.left[2048] > hz_c4 + 2.0 && sbuf.left[2048] < hz_c5 - 100.0,
        "slide note should glide gradually from C4, got {}",
        sbuf.left[2048]
    );
    assert!(
        (sbuf.left[19_000] - hz_c5).abs() < 5.0,
        "slide note should converge to C5, got {}",
        sbuf.left[19_000]
    );

    // 3) Hard Sync (Osc.sync_in) measurably resets slave waveform on master rising zero-crossings
    let make_sync = |use_sync: bool| -> StereoBuffer {
        let mut sn = BTreeMap::new();
        sn.insert(
            "master".into(),
            ModularNodeSpec::Osc {
                wave: OscWave::Saw,
                freq: SignalOrParam::scalar(110.0),
                phase: 0.0,
                pulse_width: SignalOrParam::scalar(0.5),
                retrigger: true,
                sync_in: None,
                detune_cents: 0.0,
                voices: 1,
                spread: 0.0,
                seed: 1,
            },
        );
        sn.insert(
            "slave".into(),
            ModularNodeSpec::Osc {
                wave: OscWave::Saw,
                freq: SignalOrParam::scalar(370.0),
                phase: 0.0,
                pulse_width: SignalOrParam::scalar(0.5),
                retrigger: true,
                sync_in: use_sync.then(|| "master".into()),
                detune_cents: 0.0,
                voices: 1,
                spread: 0.0,
                seed: 2,
            },
        );
        let spec = CanonicalSource::Modular {
            spec: ModularSpec {
                polyphony: PolyphonyMode::Drone,
                max_voices: 1,
                glide_ms: 0.0,
                slide_only: false,
                nodes: sn,
                output: "slave".into(),
            },
            notes: vec![],
        };
        let mut src = build_source(&spec, sr, 256, &bank).unwrap();
        let mut out = StereoBuffer::zeros(4096, sr);
        for pos in (0..4096).step_by(256) {
            let ctx = ProcessContext {
                sample_rate: sr,
                musical_start_frame: pos as i64,
                block_len: 256,
                tempo_map: &tm,
                sidechain: None,
            };
            src.render_block(&mut out.slice_mut(pos, pos + 256), &[], &ctx);
        }
        out
    };
    let unsynced = make_sync(false);
    let synced = make_sync(true);
    assert!(synced.is_all_finite());
    let rms_diff = (unsynced
        .left
        .iter()
        .zip(synced.left.iter())
        .map(|(a, b)| (a - b) * (a - b))
        .sum::<f64>()
        / 4096.0)
        .sqrt();
    assert!(
        rms_diff > 0.3,
        "Hard sync should strongly reshape slave waveform, rms_diff={rms_diff}"
    );
}

#[test]
fn drum_rack_multi_pad_choke_and_pdc_work() {
    use crate::inst::{AssetBank, build_source};
    use std::collections::BTreeMap;
    use stemdesk_schema::{
        CanonicalDrumRack, CanonicalDrumRackPad, CanonicalSource, MathOp, ModularNodeSpec,
        ModularSpec, OscWave, PolyphonyMode, SaturateMode, SignalOrParam,
    };

    let sr = 48_000;
    let tm = TempoMap::constant(120.0, TimeSig::default()).unwrap();
    let bank = AssetBank::default();

    // Pad 0: Kick with 2x oversampled Saturate (15 samples latency)
    let mut kick_nodes = BTreeMap::new();
    kick_nodes.insert(
        "o".into(),
        ModularNodeSpec::Osc {
            wave: OscWave::Sine,
            freq: SignalOrParam::scalar(65.0),
            phase: 0.0,
            pulse_width: SignalOrParam::scalar(0.5),
            retrigger: true,
            sync_in: None,
            detune_cents: 0.0,
            voices: 1,
            spread: 0.0,
            seed: 1,
        },
    );
    kick_nodes.insert(
        "e".into(),
        ModularNodeSpec::Adsr {
            attack_ms: 1.0,
            decay_ms: 80.0,
            sustain: 0.0,
            release_ms: 20.0,
            curve: 1.0,
        },
    );
    kick_nodes.insert(
        "s".into(),
        ModularNodeSpec::Saturate {
            input: "o".into(),
            drive_db: SignalOrParam::scalar(6.0),
            trim_db: SignalOrParam::scalar(0.0),
            mode: SaturateMode::Tanh,
            oversample: 2,
        },
    );
    kick_nodes.insert(
        "out".into(),
        ModularNodeSpec::Math {
            op: MathOp::Mul,
            a: SignalOrParam::NodeRef("s".into()),
            b: Some(SignalOrParam::NodeRef("e".into())),
            scale: 1.0,
            offset: 0.0,
            min: -1e6,
            max: 1e6,
        },
    );

    // Pad 1: Open Hat (0 latency, long sustain, choke_group="hats")
    let mut oh_nodes = BTreeMap::new();
    oh_nodes.insert(
        "n".into(),
        ModularNodeSpec::Osc {
            wave: OscWave::WhiteNoise,
            freq: SignalOrParam::scalar(1000.0),
            phase: 0.0,
            pulse_width: SignalOrParam::scalar(0.5),
            retrigger: false,
            sync_in: None,
            detune_cents: 0.0,
            voices: 1,
            spread: 0.0,
            seed: 11,
        },
    );
    oh_nodes.insert(
        "e".into(),
        ModularNodeSpec::Adsr {
            attack_ms: 1.0,
            decay_ms: 800.0,
            sustain: 0.8,
            release_ms: 400.0,
            curve: 1.0,
        },
    );
    oh_nodes.insert(
        "out".into(),
        ModularNodeSpec::Math {
            op: MathOp::Mul,
            a: SignalOrParam::NodeRef("n".into()),
            b: Some(SignalOrParam::NodeRef("e".into())),
            scale: 1.0,
            offset: 0.0,
            min: -1e6,
            max: 1e6,
        },
    );

    // Pad 2: Closed Hat (0 latency, super short 6ms burst, choke_group="hats")
    let mut ch_nodes = BTreeMap::new();
    ch_nodes.insert(
        "n".into(),
        ModularNodeSpec::Osc {
            wave: OscWave::WhiteNoise,
            freq: SignalOrParam::scalar(1000.0),
            phase: 0.0,
            pulse_width: SignalOrParam::scalar(0.5),
            retrigger: false,
            sync_in: None,
            detune_cents: 0.0,
            voices: 1,
            spread: 0.0,
            seed: 22,
        },
    );
    ch_nodes.insert(
        "e".into(),
        ModularNodeSpec::Adsr {
            attack_ms: 0.5,
            decay_ms: 6.0,
            sustain: 0.0,
            release_ms: 4.0,
            curve: 1.0,
        },
    );
    ch_nodes.insert(
        "out".into(),
        ModularNodeSpec::Math {
            op: MathOp::Mul,
            a: SignalOrParam::NodeRef("n".into()),
            b: Some(SignalOrParam::NodeRef("e".into())),
            scale: 1.0,
            offset: 0.0,
            min: -1e6,
            max: 1e6,
        },
    );

    let dr_src = CanonicalSource::DrumRack {
        spec: CanonicalDrumRack {
            pads: vec![
                CanonicalDrumRackPad {
                    name: Some("kick".into()),
                    key_lo: 36,
                    key_hi: 36,
                    root_key: 36,
                    vel_lo: 0.0,
                    vel_hi: 1.0,
                    choke_group: None,
                    choke_fade_ms: 3.0,
                    gain_db: 0.0,
                    pan: 0.0,
                    modular: ModularSpec {
                        polyphony: PolyphonyMode::Mono,
                        max_voices: 1,
                        glide_ms: 0.0,
                        slide_only: false,
                        nodes: kick_nodes,
                        output: "out".into(),
                    },
                },
                CanonicalDrumRackPad {
                    name: Some("open_hat".into()),
                    key_lo: 46,
                    key_hi: 46,
                    root_key: 46,
                    vel_lo: 0.0,
                    vel_hi: 1.0,
                    choke_group: Some("hats".into()),
                    choke_fade_ms: 3.0,
                    gain_db: 0.0,
                    pan: 0.0,
                    modular: ModularSpec {
                        polyphony: PolyphonyMode::Poly,
                        max_voices: 4,
                        glide_ms: 0.0,
                        slide_only: false,
                        nodes: oh_nodes,
                        output: "out".into(),
                    },
                },
                CanonicalDrumRackPad {
                    name: Some("closed_hat".into()),
                    key_lo: 42,
                    key_hi: 42,
                    root_key: 42,
                    vel_lo: 0.0,
                    vel_hi: 1.0,
                    choke_group: Some("hats".into()),
                    choke_fade_ms: 3.0,
                    gain_db: 0.0,
                    pan: 0.0,
                    modular: ModularSpec {
                        polyphony: PolyphonyMode::Poly,
                        max_voices: 4,
                        glide_ms: 0.0,
                        slide_only: false,
                        nodes: ch_nodes,
                        output: "out".into(),
                    },
                },
            ],
        },
        notes: vec![],
    };

    let mut rack = build_source(&dr_src, sr, 128, &bank).unwrap();
    assert_eq!(rack.latency_samples(), 15);

    let mut out = StereoBuffer::zeros(12_032, sr);
    for pos in (0..12_032).step_by(128) {
        let mut evs = Vec::new();
        if pos == 0 {
            evs.push(BlockNoteEvent {
                sample_offset: 0,
                kind: NoteEventKind::NoteOn {
                    key: 46, // open_hat
                    velocity: 1.0,
                    channel: 0,
                    duration_frames: 8000,
                    pitch_offset_cents: 0.0,
                    pan: 0.0,
                    slide: false,
                    bend: None,
                },
            });
        } else if pos == 2048 {
            evs.push(BlockNoteEvent {
                sample_offset: 0,
                kind: NoteEventKind::NoteOn {
                    key: 42, // closed_hat chokes open_hat
                    velocity: 1.0,
                    channel: 0,
                    duration_frames: 300,
                    pitch_offset_cents: 0.0,
                    pan: 0.0,
                    slide: false,
                    bend: None,
                },
            });
        } else if pos == 2432 {
            evs.push(BlockNoteEvent {
                sample_offset: 0,
                kind: NoteEventKind::NoteOff {
                    key: 42,
                    channel: 0,
                },
            });
        } else if pos == 8192 {
            evs.push(BlockNoteEvent {
                sample_offset: 0,
                kind: NoteEventKind::NoteOn {
                    key: 36, // kick unaffected
                    velocity: 1.0,
                    channel: 0,
                    duration_frames: 2000,
                    pitch_offset_cents: 0.0,
                    pan: 0.0,
                    slide: false,
                    bend: None,
                },
            });
        }
        let ctx = ProcessContext {
            sample_rate: sr,
            musical_start_frame: pos as i64,
            block_len: 128,
            tempo_map: &tm,
            sidechain: None,
        };
        rack.render_block(&mut out.slice_mut(pos, pos + 128), &evs, &ctx);
    }

    assert!(out.is_all_finite());
    let oh_ring = out.left[500..1800]
        .iter()
        .map(|v| v.abs())
        .fold(0.0_f64, f64::max);
    let after_choke = out.left[4000..7500]
        .iter()
        .map(|v| v.abs())
        .fold(0.0_f64, f64::max);
    let kick_hit = out.left[8300..9500]
        .iter()
        .map(|v| v.abs())
        .fold(0.0_f64, f64::max);
    assert!(oh_ring > 0.3, "open_hat should ring strongly: {oh_ring}");
    assert!(
        after_choke < 1e-4,
        "closed_hat should completely choke open_hat: {after_choke}"
    );
    assert!(kick_hit > 0.3, "kick pad should hit cleanly: {kick_hit}");
}

#[test]
fn per_note_bend_parity_modular_stack_and_sampler() {
    let sr = 48_000u32;
    let tm = const_tm(120.0);
    let bank = AssetBank::new();

    // 1) Modular per-note bend vs env_curve(note_time) -> pitch(mod_semitones=1) must match to <1e-12
    let mut legacy_nodes = BTreeMap::new();
    legacy_nodes.insert(
        "bend".into(),
        ModularNodeSpec::EnvCurve {
            mode: EnvCurveMode::NoteTime,
            points: vec![
                Breakpoint {
                    beat: 0.0,
                    value: -2.04,
                    curve: CurveKind::Linear,
                    tension: None,
                },
                Breakpoint {
                    beat: 0.0405,
                    value: -2.04,
                    curve: CurveKind::Linear,
                    tension: None,
                },
                Breakpoint {
                    beat: 0.082,
                    value: -0.044,
                    curve: CurveKind::Linear,
                    tension: None,
                },
            ],
        },
    );
    legacy_nodes.insert(
        "p".into(),
        ModularNodeSpec::Pitch {
            octave: 0,
            semitones: 0.0,
            cents: 0.0,
            mod_in: Some("bend".into()),
            mod_semitones: 1.0,
        },
    );
    legacy_nodes.insert(
        "osc".into(),
        ModularNodeSpec::Osc {
            wave: OscWave::Saw,
            freq: SignalOrParam::NodeRef("p".into()),
            pulse_width: SignalOrParam::scalar(0.5),
            voices: 1,
            detune_cents: 0.0,
            spread: 0.0,
            phase: 0.0,
            retrigger: true,
            sync_in: None,
            seed: 1,
        },
    );

    let mut per_note_nodes = BTreeMap::new();
    per_note_nodes.insert(
        "p".into(),
        ModularNodeSpec::Pitch {
            octave: 0,
            semitones: 0.0,
            cents: -4.0,
            mod_in: None,
            mod_semitones: 0.0,
        },
    );
    per_note_nodes.insert("osc".into(), legacy_nodes["osc"].clone());

    let legacy_src = CanonicalSource::Modular {
        spec: ModularSpec {
            polyphony: PolyphonyMode::Poly,
            max_voices: 4,
            glide_ms: 0.0,
            slide_only: false,
            nodes: legacy_nodes,
            output: "osc".into(),
        },
        notes: vec![],
    };
    let per_note_src = CanonicalSource::Modular {
        spec: ModularSpec {
            polyphony: PolyphonyMode::Poly,
            max_voices: 4,
            glide_ms: 0.0,
            slide_only: false,
            nodes: per_note_nodes,
            output: "osc".into(),
        },
        notes: vec![],
    };

    let scoop_bend = Arc::new(CanonicalNoteBend {
        unit: NoteBendTimeUnit::Seconds,
        points: vec![
            NoteBendPoint {
                time: 0.0,
                cents: -200.0,
                curve: CurveKind::Linear,
                tension: None,
            },
            NoteBendPoint {
                time: 0.0405,
                cents: -200.0,
                curve: CurveKind::Linear,
                tension: None,
            },
            NoteBendPoint {
                time: 0.082,
                cents: -0.4,
                curve: CurveKind::Linear,
                tension: None,
            },
        ],
    });

    let mut leg = build_source(&legacy_src, sr, 128, &bank).unwrap();
    let mut pn = build_source(&per_note_src, sr, 128, &bank).unwrap();
    let mut out_leg = StereoBuffer::zeros(9600, sr);
    let mut out_pn = StereoBuffer::zeros(9600, sr);
    for pos in (0..9600).step_by(128) {
        let len = (9600 - pos).min(128);
        let mut ev_leg = Vec::new();
        let mut ev_pn = Vec::new();
        if pos == 0 {
            ev_leg.push(BlockNoteEvent {
                sample_offset: 0,
                kind: NoteEventKind::NoteOn {
                    key: 69,
                    velocity: 0.9,
                    channel: 0,
                    duration_frames: 8000,
                    pitch_offset_cents: 0.0,
                    pan: 0.0,
                    slide: false,
                    bend: None,
                },
            });
            ev_pn.push(BlockNoteEvent {
                sample_offset: 0,
                kind: NoteEventKind::NoteOn {
                    key: 69,
                    velocity: 0.9,
                    channel: 0,
                    duration_frames: 8000,
                    pitch_offset_cents: 0.0,
                    pan: 0.0,
                    slide: false,
                    bend: Some(scoop_bend.clone()),
                },
            });
        }
        let ctx = ProcessContext {
            sample_rate: sr,
            musical_start_frame: pos as i64,
            block_len: len,
            tempo_map: &tm,
            sidechain: None,
        };
        leg.render_block(&mut out_leg.slice_mut(pos, pos + len), &ev_leg, &ctx);
        pn.render_block(&mut out_pn.slice_mut(pos, pos + len), &ev_pn, &ctx);
    }
    let max_diff = out_leg
        .left
        .iter()
        .zip(&out_pn.left)
        .map(|(a, b)| (a - b).abs())
        .fold(0.0_f64, f64::max);
    assert!(
        max_diff < 1e-12,
        "modular per-note bend must match env_curve(note_time), max_diff={max_diff}"
    );

    // 2) Modular Beats-unit bend outputs exact target Hz (A4 440Hz -> A5 880Hz over 0.5 beat = 0.25s at 120 BPM)
    let mut hz_nodes = BTreeMap::new();
    hz_nodes.insert(
        "p".into(),
        ModularNodeSpec::Pitch {
            octave: 0,
            semitones: 0.0,
            cents: 0.0,
            mod_in: None,
            mod_semitones: 0.0,
        },
    );
    let hz_src = CanonicalSource::Modular {
        spec: ModularSpec {
            polyphony: PolyphonyMode::Mono,
            max_voices: 1,
            glide_ms: 0.0,
            slide_only: false,
            nodes: hz_nodes,
            output: "p".into(),
        },
        notes: vec![],
    };
    let beat_bend = Arc::new(CanonicalNoteBend {
        unit: NoteBendTimeUnit::Beats,
        points: vec![
            NoteBendPoint {
                time: 0.0,
                cents: 0.0,
                curve: CurveKind::Linear,
                tension: None,
            },
            NoteBendPoint {
                time: 0.5,
                cents: 1200.0,
                curve: CurveKind::Linear,
                tension: None,
            },
        ],
    });
    let mut hz_mod = build_source(&hz_src, sr, 128, &bank).unwrap();
    let mut hz_out = StereoBuffer::zeros(16_384, sr);
    for pos in (0..16_384).step_by(128) {
        let mut evs = Vec::new();
        if pos == 0 {
            evs.push(BlockNoteEvent {
                sample_offset: 0,
                kind: NoteEventKind::NoteOn {
                    key: 69,
                    velocity: 1.0,
                    channel: 0,
                    duration_frames: 16_000,
                    pitch_offset_cents: 0.0,
                    pan: 0.0,
                    slide: false,
                    bend: Some(beat_bend.clone()),
                },
            });
        }
        let ctx = ProcessContext {
            sample_rate: sr,
            musical_start_frame: pos as i64,
            block_len: 128,
            tempo_map: &tm,
            sidechain: None,
        };
        hz_mod.render_block(&mut hz_out.slice_mut(pos, pos + 128), &evs, &ctx);
    }
    assert!((hz_out.left[0] - 440.0).abs() < 1e-6);
    assert!((hz_out.left[12_000] - 880.0).abs() < 0.05);

    // 3) Stack per-note bend shifts waveform frequency vs unbent note
    let stack_src = CanonicalSource::Stack {
        spec: CanonicalStack {
            voices: vec![[0.0, 1.0, 0.0]],
            harmonics: vec![1.0],
            seed: 7,
            attack: 1.0,
            decay: 50.0,
            sustain: 1.0,
            release: 20.0,
            glide: 0.0,
            bend: 0.0,
            drift: 0.0,
            spread: Param::scalar(0.0),
            filter: None,
        },
        notes: vec![],
    };
    let mut st_flat = build_source(&stack_src, sr, 128, &bank).unwrap();
    let mut st_bent = build_source(&stack_src, sr, 128, &bank).unwrap();
    let mut b_flat = StereoBuffer::zeros(4096, sr);
    let mut b_bent = StereoBuffer::zeros(4096, sr);
    let oct_up = Arc::new(CanonicalNoteBend {
        unit: NoteBendTimeUnit::Seconds,
        points: vec![NoteBendPoint {
            time: 0.0,
            cents: 1200.0,
            curve: CurveKind::Linear,
            tension: None,
        }],
    });
    for pos in (0..4096).step_by(128) {
        let ev_f = if pos == 0 {
            vec![BlockNoteEvent {
                sample_offset: 0,
                kind: NoteEventKind::NoteOn {
                    key: 72,
                    velocity: 1.0,
                    channel: 0,
                    duration_frames: 4000,
                    pitch_offset_cents: 0.0,
                    pan: 0.0,
                    slide: false,
                    bend: None,
                },
            }]
        } else {
            vec![]
        };
        let ev_b = if pos == 0 {
            vec![BlockNoteEvent {
                sample_offset: 0,
                kind: NoteEventKind::NoteOn {
                    key: 60,
                    velocity: 1.0,
                    channel: 0,
                    duration_frames: 4000,
                    pitch_offset_cents: 0.0,
                    pan: 0.0,
                    slide: false,
                    bend: Some(oct_up.clone()),
                },
            }]
        } else {
            vec![]
        };
        let ctx = ProcessContext {
            sample_rate: sr,
            musical_start_frame: pos as i64,
            block_len: 128,
            tempo_map: &tm,
            sidechain: None,
        };
        st_flat.render_block(&mut b_flat.slice_mut(pos, pos + 128), &ev_f, &ctx);
        st_bent.render_block(&mut b_bent.slice_mut(pos, pos + 128), &ev_b, &ctx);
    }
    let stack_diff = b_flat
        .left
        .iter()
        .zip(&b_bent.left)
        .map(|(a, b)| (a - b).abs())
        .fold(0.0_f64, f64::max);
    assert!(
        stack_diff < 1e-11,
        "stack key 60 +1200ct bend must equal key 72, diff={stack_diff}"
    );

    // 4) Sampler per-note bend shifts playback speed identically to root_key +12
    let mut sbank = AssetBank::new();
    let spath = std::path::PathBuf::from("tone.wav");
    sbank
        .buffers
        .insert(spath.clone(), Arc::new(sine_buf(440.0, 0.8, 12_000, sr)));
    let samp_src = CanonicalSource::Sampler {
        spec: CanonicalSampler {
            zones: vec![CanonicalSamplerZone {
                name: Some("tone".into()),
                file: spath,
                key_lo: 0,
                key_hi: 127,
                root_key: 60,
                vel_lo: 0.0,
                vel_hi: 1.0,
                mode: ZoneMode::OneShot,
                choke_group: None,
                gain_db: 0.0,
                pan: 0.0,
                tune_cents: 0.0,
                trim_start_sec: None,
                trim_end_sec: None,
                reverse: false,
                loop_sample: false,
                amp_env: None,
                pitch_env: None,
                filter: None,
            }],
        },
        notes: vec![],
    };
    let mut smp_a = build_source(&samp_src, sr, 128, &sbank).unwrap();
    let mut smp_b = build_source(&samp_src, sr, 128, &sbank).unwrap();
    let mut so_a = StereoBuffer::zeros(2048, sr);
    let mut so_b = StereoBuffer::zeros(2048, sr);
    for pos in (0..2048).step_by(128) {
        let ea = if pos == 0 {
            vec![BlockNoteEvent {
                sample_offset: 0,
                kind: NoteEventKind::NoteOn {
                    key: 72,
                    velocity: 1.0,
                    channel: 0,
                    duration_frames: 2000,
                    pitch_offset_cents: 0.0,
                    pan: 0.0,
                    slide: false,
                    bend: None,
                },
            }]
        } else {
            vec![]
        };
        let eb = if pos == 0 {
            vec![BlockNoteEvent {
                sample_offset: 0,
                kind: NoteEventKind::NoteOn {
                    key: 60,
                    velocity: 1.0,
                    channel: 0,
                    duration_frames: 2000,
                    pitch_offset_cents: 0.0,
                    pan: 0.0,
                    slide: false,
                    bend: Some(oct_up.clone()),
                },
            }]
        } else {
            vec![]
        };
        let ctx = ProcessContext {
            sample_rate: sr,
            musical_start_frame: pos as i64,
            block_len: 128,
            tempo_map: &tm,
            sidechain: None,
        };
        smp_a.render_block(&mut so_a.slice_mut(pos, pos + 128), &ea, &ctx);
        smp_b.render_block(&mut so_b.slice_mut(pos, pos + 128), &eb, &ctx);
    }
    let samp_diff = so_a
        .left
        .iter()
        .zip(&so_b.left)
        .map(|(a, b)| (a - b).abs())
        .fold(0.0_f64, f64::max);
    assert!(
        samp_diff < 1e-11,
        "sampler key 60 +1200ct bend must equal key 72, diff={samp_diff}"
    );
}
