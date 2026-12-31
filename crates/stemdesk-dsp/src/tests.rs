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
                oversample: 1,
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
        spec: Box::new(CanonicalStack {
            voices: vec![[0.0, 0.13, 0.0], [21.0, 0.07, 0.7]],
            harmonics: vec![1.0, 0.25, 0.33],
            seed: 42,
            attack: Param::Scalar(5.0),
            decay: Param::Scalar(120.0),
            sustain: Param::Scalar(0.82),
            release: Param::Scalar(65.0),
            glide: 19.0,
            bend: 0.0,
            drift: 2.0,
            spread: Param::LegacyPoints(vec![[0.0, 0.4], [2.0, 1.5]]),
            filter: None,
        }),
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
            attack_ms: Param::Scalar(5.0),
            decay_ms: Param::Scalar(120.0),
            sustain: Param::Scalar(0.85),
            release_ms: Param::Scalar(80.0),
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
    // FmOsc(2x) downsample-only latency is 7 + STFT(512) + SplitDrive(2x) full latency 15
    assert_eq!(modular.latency_samples(), 7 + 512 + 15);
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
            unison: None,
            wave: OscWave::SuperSaw,
            freq: SignalOrParam::scalar(110.0),
            phase: 0.0,
            pulse_width: SignalOrParam::scalar(0.5),
            retrigger: false,
            sync_in: None,
            detune_cents: Param::Scalar(15.0),
            voices: 5,
            spread: Param::Scalar(0.8),
            seed: 1,
        },
    );
    n2.insert(
        "noise".into(),
        ModularNodeSpec::Osc {
            unison: None,
            wave: OscWave::PinkNoise,
            freq: SignalOrParam::scalar(100.0),
            phase: 0.0,
            pulse_width: SignalOrParam::scalar(0.5),
            retrigger: false,
            sync_in: None,
            detune_cents: Param::Scalar(0.0),
            voices: 1,
            spread: Param::Scalar(0.0),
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
            unison: None,
            wave: OscWave::SuperPulse,
            freq: SignalOrParam::scalar(440.0),
            phase: 0.0,
            pulse_width: SignalOrParam::scalar(0.25),
            retrigger: false,
            sync_in: None,
            detune_cents: Param::Scalar(18.0),
            voices: 5,
            spread: Param::Scalar(0.85),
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
                bands: None,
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
            unison: None,
            wave: OscWave::WhiteNoise,
            freq: SignalOrParam::scalar(1000.0),
            phase: 0.0,
            pulse_width: SignalOrParam::scalar(0.5),
            retrigger: false,
            sync_in: None,
            detune_cents: Param::Scalar(0.0),
            voices: 1,
            spread: Param::Scalar(0.0),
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
    // Per-sample smooth glide: starts smoothly at C4 (no 1-block premature jump), climbs every sample
    assert!(
        (sbuf.left[2048] - hz_c4).abs() < 0.5,
        "slide note should begin smoothly at C4, got {}",
        sbuf.left[2048]
    );
    assert!(
        sbuf.left[2049] > sbuf.left[2048]
            && sbuf.left[2176] > hz_c4 + 2.0
            && sbuf.left[2176] < hz_c5 - 100.0,
        "slide note should glide smoothly per-sample from C4, got [2048]={} [2049]={} [2176]={}",
        sbuf.left[2048],
        sbuf.left[2049],
        sbuf.left[2176]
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
                unison: None,
                wave: OscWave::Saw,
                freq: SignalOrParam::scalar(110.0),
                phase: 0.0,
                pulse_width: SignalOrParam::scalar(0.5),
                retrigger: true,
                sync_in: None,
                detune_cents: Param::Scalar(0.0),
                voices: 1,
                spread: Param::Scalar(0.0),
                seed: 1,
            },
        );
        sn.insert(
            "slave".into(),
            ModularNodeSpec::Osc {
                unison: None,
                wave: OscWave::Saw,
                freq: SignalOrParam::scalar(370.0),
                phase: 0.0,
                pulse_width: SignalOrParam::scalar(0.5),
                retrigger: true,
                sync_in: use_sync.then(|| "master".into()),
                detune_cents: Param::Scalar(0.0),
                voices: 1,
                spread: Param::Scalar(0.0),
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
            unison: None,
            wave: OscWave::Sine,
            freq: SignalOrParam::scalar(65.0),
            phase: 0.0,
            pulse_width: SignalOrParam::scalar(0.5),
            retrigger: true,
            sync_in: None,
            detune_cents: Param::Scalar(0.0),
            voices: 1,
            spread: Param::Scalar(0.0),
            seed: 1,
        },
    );
    kick_nodes.insert(
        "e".into(),
        ModularNodeSpec::Adsr {
            attack_ms: Param::Scalar(1.0),
            decay_ms: Param::Scalar(80.0),
            sustain: Param::Scalar(0.0),
            release_ms: Param::Scalar(20.0),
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
            unison: None,
            wave: OscWave::WhiteNoise,
            freq: SignalOrParam::scalar(1000.0),
            phase: 0.0,
            pulse_width: SignalOrParam::scalar(0.5),
            retrigger: false,
            sync_in: None,
            detune_cents: Param::Scalar(0.0),
            voices: 1,
            spread: Param::Scalar(0.0),
            seed: 11,
        },
    );
    oh_nodes.insert(
        "e".into(),
        ModularNodeSpec::Adsr {
            attack_ms: Param::Scalar(1.0),
            decay_ms: Param::Scalar(800.0),
            sustain: Param::Scalar(0.8),
            release_ms: Param::Scalar(400.0),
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
            unison: None,
            wave: OscWave::WhiteNoise,
            freq: SignalOrParam::scalar(1000.0),
            phase: 0.0,
            pulse_width: SignalOrParam::scalar(0.5),
            retrigger: false,
            sync_in: None,
            detune_cents: Param::Scalar(0.0),
            voices: 1,
            spread: Param::Scalar(0.0),
            seed: 22,
        },
    );
    ch_nodes.insert(
        "e".into(),
        ModularNodeSpec::Adsr {
            attack_ms: Param::Scalar(0.5),
            decay_ms: Param::Scalar(6.0),
            sustain: Param::Scalar(0.0),
            release_ms: Param::Scalar(4.0),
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
            unison: None,
            wave: OscWave::Saw,
            freq: SignalOrParam::NodeRef("p".into()),
            pulse_width: SignalOrParam::scalar(0.5),
            voices: 1,
            detune_cents: Param::Scalar(0.0),
            spread: Param::Scalar(0.0),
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
        spec: Box::new(CanonicalStack {
            voices: vec![[0.0, 1.0, 0.0]],
            harmonics: vec![1.0],
            seed: 7,
            attack: Param::Scalar(1.0),
            decay: Param::Scalar(50.0),
            sustain: Param::Scalar(1.0),
            release: Param::Scalar(20.0),
            glide: 0.0,
            bend: 0.0,
            drift: 0.0,
            spread: Param::scalar(0.0),
            filter: None,
        }),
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

#[test]
fn fold_waveshaper_is_odd_symmetric_and_zero_dc_at_silence() {
    use crate::dsp_core::waveshape;

    assert_eq!(waveshape(0.0, SaturateMode::Fold), 0.0);
    for &x in &[-0.95, -0.5, -0.1, -0.01, 0.01, 0.1, 0.5, 0.95, 1.0, -1.0] {
        let y = waveshape(x, SaturateMode::Fold);
        assert!(
            (y - x).abs() < 1e-12,
            "Fold must be linear unity in [-1,1]: x={x} y={y}"
        );
    }
    for i in 1..=50 {
        let x = (i as f64) * 0.1;
        let yp = waveshape(x, SaturateMode::Fold);
        let ym = waveshape(-x, SaturateMode::Fold);
        assert!((-1.0..=1.0).contains(&yp) && (-1.0..=1.0).contains(&ym));
        assert!(
            (yp + ym).abs() < 1e-12,
            "Fold must be odd-symmetric: f({x})={yp}, f(-{x})={ym}"
        );
    }

    // Silence through SaturateFx(Fold) must stay strictly 0.0 (no -1.0 DC rail)
    let tm = const_tm(120.0);
    let assets = AssetBank::new();
    let fx = CanonicalFx {
        id: "fold".into(),
        fx_type: "saturate".into(),
        bypass: false,
        wet: Param::Scalar(1.0),
        sidechain: None,
        kind: CanonicalFxKind::Saturate {
            drive: Param::Scalar(12.0),
            trim: Param::Scalar(0.0),
            mode: SaturateMode::Fold,
            oversample: 2,
        },
    };
    let mut proc = build_processor(&fx, 48_000, 128, &assets).unwrap();
    let silence = StereoBuffer::zeros(1024, 48_000);
    let out = run_fx(proc.as_mut(), &silence, None, &tm, 128);
    let max_dc = out.left.iter().map(|v| v.abs()).fold(0.0_f64, f64::max);
    assert!(max_dc < 1e-15, "Fold on silence emitted DC={max_dc}");
}

#[test]
fn fm_osc_non_integer_ratio_is_click_free_and_reports_exact_pdc() {
    let sr = 48_000u32;
    let tm = const_tm(120.0);
    let bank = AssetBank::new();

    // 1) Verify Oversampler::synthesize_sample exact downsample-only latency (0 / 7 / 11)
    for (factor, expected_lat) in [(1u8, 0usize), (2, 7), (4, 11)] {
        let mut os = Oversampler::new(factor);
        assert_eq!(os.synth_latency_samples(), expected_lat);
        let mut step = 0usize;
        let mut out = vec![0.0_f64; 32];
        for slot in &mut out {
            *slot = os.synthesize_sample(|| {
                let v = if step == 0 { 1.0 } else { 0.0 };
                step += 1;
                v
            });
        }
        let (peak_idx, _) = out
            .iter()
            .enumerate()
            .max_by(|(_, a), (_, b)| a.abs().total_cmp(&b.abs()))
            .unwrap();
        assert_eq!(
            peak_idx, expected_lat,
            "synth_latency_samples mismatch for factor={factor}"
        );
    }

    // 2) Verify FmOsc PDC latency (7 @ 2x, 11 @ 4x) & click-free non-integer ratio (1.5)
    for (os_fac, expected_lat) in [(2u8, 7usize), (4u8, 11usize)] {
        let mut nodes = BTreeMap::new();
        nodes.insert(
            "fm".into(),
            ModularNodeSpec::FmOsc {
                freq: SignalOrParam::scalar(200.0),
                index: SignalOrParam::scalar(1.2),
                ratio: SignalOrParam::scalar(1.5),
                warp: SignalOrParam::scalar(0.0),
                drive: 1.0,
                phase: 0.0,
                oversample: os_fac,
            },
        );
        let spec = CanonicalSource::Modular {
            spec: ModularSpec {
                polyphony: PolyphonyMode::Drone,
                max_voices: 1,
                glide_ms: 0.0,
                slide_only: false,
                nodes,
                output: "fm".into(),
            },
            notes: vec![],
        };
        let mut src = build_source(&spec, sr, 128, &bank).unwrap();
        assert_eq!(src.latency_samples(), expected_lat);

        let mut buf = StereoBuffer::zeros(4096, sr);
        for pos in (0..4096).step_by(128) {
            let ctx = ProcessContext {
                sample_rate: sr,
                musical_start_frame: pos as i64,
                block_len: 128,
                tempo_map: &tm,
                sidechain: None,
            };
            src.render_block(&mut buf.slice_mut(pos, pos + 128), &[], &ctx);
        }
        // Analytic smooth 2nd difference bound for f_c=200, f_m=300, idx=1.2 is ~0.104;
        // a discontinuous carrier-wrap phase reset spikes max_d2 > 1.0.
        let max_d2 = buf.left[256..4094]
            .windows(3)
            .map(|w| (w[2] - 2.0 * w[1] + w[0]).abs())
            .fold(0.0_f64, f64::max);
        assert!(
            max_d2 < 0.15,
            "FmOsc non-integer ratio=1.5 clicked (os={os_fac}, max_d2={max_d2})"
        );
    }

    // 3) Verify actual signal onset of FmOsc(2x) matches reported latency = 7 samples
    let mut onset_nodes = BTreeMap::new();
    onset_nodes.insert(
        "fm".into(),
        ModularNodeSpec::FmOsc {
            freq: SignalOrParam::scalar(4000.0),
            index: SignalOrParam::scalar(0.0),
            ratio: SignalOrParam::scalar(1.0),
            warp: SignalOrParam::scalar(0.0),
            drive: 1.0,
            phase: 0.25, // starts at sin(pi/2) = +1.0 for crisp onset detection
            oversample: 2,
        },
    );
    let onset_spec = CanonicalSource::Modular {
        spec: ModularSpec {
            polyphony: PolyphonyMode::Drone,
            max_voices: 1,
            glide_ms: 0.0,
            slide_only: false,
            nodes: onset_nodes,
            output: "fm".into(),
        },
        notes: vec![],
    };
    let mut onset_src = build_source(&onset_spec, sr, 128, &bank).unwrap();
    assert_eq!(onset_src.latency_samples(), 7);
    let mut obuf = StereoBuffer::zeros(128, sr);
    let ctx = ProcessContext {
        sample_rate: sr,
        musical_start_frame: 0,
        block_len: 128,
        tempo_map: &tm,
        sidechain: None,
    };
    onset_src.render_block(&mut obuf.slice_mut(0, 128), &[], &ctx);
    assert!(
        obuf.left[7].abs() > 0.5 && obuf.left[0].abs() < 0.05,
        "FmOsc(2x) onset should land at sample 7, got [0]={} [7]={}",
        obuf.left[0],
        obuf.left[7]
    );
}

#[test]
fn crossover_phase_coherence_image_ott_and_diffuser() {
    let sr = 48_000u32;
    let tm = const_tm(120.0);
    let bank = AssetBank::new();

    // 1) ImageFx(ZeroLatency) unity pass-through at crossover hz=1200 Hz: zero L/R channel swap!
    let mut hard_left = StereoBuffer::zeros(8192, sr);
    for i in 0..8192 {
        hard_left.left[i] = 0.5 * (TAU * 1200.0 * (i as f64) / (sr as f64)).sin();
        hard_left.right[i] = 0.0;
    }
    let img_fx = CanonicalFx {
        id: "img_zl".into(),
        fx_type: "image".into(),
        bypass: false,
        wet: Param::Scalar(1.0),
        sidechain: None,
        kind: CanonicalFxKind::Image {
            hz: 1200.0,
            low: Param::Scalar(1.0),
            high: Param::Scalar(1.0),
            phase: ImagePhase::ZeroLatency,
        },
    };
    let mut img = build_processor(&img_fx, sr, 128, &bank).unwrap();
    let img_out = run_fx(img.as_mut(), &hard_left, None, &tm, 128);
    let right_leak = img_out.right[1024..]
        .iter()
        .map(|v| v.abs())
        .fold(0.0_f64, f64::max);
    let left_rms =
        (img_out.left[2048..].iter().map(|v| v * v).sum::<f64>() / (8192 - 2048) as f64).sqrt();
    assert!(
        right_leak < 1e-11,
        "ImageFx ZeroLatency leaked/swapped L->R at crossover hz: {right_leak}"
    );
    assert!(
        (left_rms - 0.5 / 2.0_f64.sqrt()).abs() < 1e-3,
        "ImageFx ZeroLatency unity left_rms={left_rms}"
    );

    // 2) OttFx depth=0.5 phase-matched dry/wet at low_hz=140 Hz & high_hz=2500 Hz (no notch)
    for freq in [140.0, 2500.0] {
        let tone = sine_buf(freq, 0.25, 16_384, sr);
        let ott_fx = CanonicalFx {
            id: "ott_flat".into(),
            fx_type: "ott".into(),
            bypass: false,
            wet: Param::Scalar(1.0),
            sidechain: None,
            kind: CanonicalFxKind::Ott {
                bands: None,
                low_hz: 140.0,
                high_hz: 2500.0,
                depth: Param::Scalar(0.5),
                time: 1.0,
                in_gain_db: Param::Scalar(0.0),
                out_gain_db: Param::Scalar(0.0),
                band_gains_db: [-4.0, -4.5, -5.5], // cancel BASE_MAKEUP for exact unity check
                upward_ratio: 1.0,
                downward_ratio: 1.0,
                max_up_db: 0.0,
            },
        };
        let mut ott = build_processor(&ott_fx, sr, 128, &bank).unwrap();
        let out = run_fx(ott.as_mut(), &tone, None, &tm, 128);
        let in_rms = 0.25 / 2.0_f64.sqrt();
        let out_rms =
            (out.left[4096..].iter().map(|v| v * v).sum::<f64>() / (16_384 - 4096) as f64).sqrt();
        let ratio = out_rms / in_rms;
        assert!(
            (ratio - 1.0).abs() < 0.02,
            "OttFx depth=0.5 notched at crossover {freq} Hz: ratio={ratio}"
        );
    }

    // 3) DiffuserFx at spread=1.0 across stages=[2, 6, 12]: mono-sum never hits -inf nulls
    //    (inter-channel |delta_phi| < 120 deg => mono_rms / in_rms > 0.50 everywhere)
    //    AND lo+hi crossover at low_hz has no amplitude comb notch.
    for stages in [2u8, 6, 12] {
        let fx = CanonicalFx {
            id: "diff".into(),
            fx_type: "diffuser".into(),
            bypass: false,
            wet: Param::Scalar(1.0),
            sidechain: None,
            kind: CanonicalFxKind::Diffuser {
                stages,
                low_hz: 200.0,
                freq_hz: Param::Scalar(1200.0),
                spread: Param::Scalar(1.0),
                haas_ms: 0.0,
            },
        };
        let mut worst_mono_ratio = f64::INFINITY;
        let mut worst_ch_dip = f64::INFINITY;
        for step in 0..48 {
            // Log-spaced sweep from 80 Hz to 14 kHz, explicitly hitting low_hz=200 Hz and stages
            let freq = 80.0 * (14_000.0_f64 / 80.0).powf((step as f64) / 47.0);
            let mut proc = build_processor(&fx, sr, 256, &bank).unwrap();
            let sig = sine_buf(freq, 0.5, 6144, sr);
            let out = run_fx(proc.as_mut(), &sig, None, &tm, 256);
            let in_rms = 0.5 / 2.0_f64.sqrt();
            let n = (6144 - 2048) as f64;
            let mono_rms = (out.left[2048..]
                .iter()
                .zip(&out.right[2048..])
                .map(|(l, r)| {
                    let m = 0.5 * (l + r);
                    m * m
                })
                .sum::<f64>()
                / n)
                .sqrt();
            let l_rms = (out.left[2048..].iter().map(|v| v * v).sum::<f64>() / n).sqrt();
            worst_mono_ratio = worst_mono_ratio.min(mono_rms / in_rms);
            worst_ch_dip = worst_ch_dip.min(l_rms / in_rms);
        }
        assert!(
            worst_mono_ratio > 0.50,
            "Diffuser stages={stages} spread=1.0 mono-sum dipped below -6 dB: {worst_mono_ratio}"
        );
        assert!(
            worst_ch_dip > 0.85,
            "Diffuser stages={stages} crossover lo+hi notched per-channel gain: {worst_ch_dip}"
        );
    }
}

#[test]
fn clipper_zero_dc_step_and_strict_ceiling_with_asymmetry_and_oversampling() {
    let sr = 48_000u32;
    let tm = const_tm(120.0);
    let bank = AssetBank::new();

    // 1) Silence with max asymmetry=0.5, knee=0 must output exact 0.0 (zero DC thump)
    let fx_asym = CanonicalFx {
        id: "clip_asym".into(),
        fx_type: "clipper".into(),
        bypass: false,
        wet: Param::Scalar(1.0),
        sidechain: None,
        kind: CanonicalFxKind::Clipper {
            ceiling_db: Param::Scalar(-3.0),
            drive_db: Param::Scalar(18.0),
            knee_db: 0.0,
            asymmetry: 0.5,
            tone_hz: 20_000.0,
            oversample: 4,
        },
    };
    let mut clip_sil = build_processor(&fx_asym, sr, 128, &bank).unwrap();
    let silence = StereoBuffer::zeros(1024, sr);
    let sil_out = run_fx(clip_sil.as_mut(), &silence, None, &tm, 128);
    let sil_peak = sil_out.left.iter().map(|v| v.abs()).fold(0.0_f64, f64::max);
    assert!(
        sil_peak < 1e-14,
        "Clipper asymmetry emitted DC step on silence: {sil_peak}"
    );

    // 2) Hot driven sine must strictly obey ceiling_db (zero +1.94 dB or Gibbs overshoot)
    let mut clip_hot = build_processor(&fx_asym, sr, 128, &bank).unwrap();
    let hot = sine_buf(1000.0, 0.9, 8192, sr);
    let hot_out = run_fx(clip_hot.as_mut(), &hot, None, &tm, 128);
    let ceil = db_to_amp(-3.0);
    let peak = hot_out
        .left
        .iter()
        .chain(&hot_out.right)
        .map(|v| v.abs())
        .fold(0.0_f64, f64::max);
    assert!(
        peak <= ceil + 1e-12,
        "Clipper exceeded ceiling {ceil}: got {peak}"
    );
    // Soft-knee moderate drive with asymmetry must generate strong 2nd harmonic vs sym=0
    let measure_h2 = |asymmetry: f64| -> f64 {
        let fx = CanonicalFx {
            id: "clip_h2".into(),
            fx_type: "clipper".into(),
            bypass: false,
            wet: Param::Scalar(1.0),
            sidechain: None,
            kind: CanonicalFxKind::Clipper {
                ceiling_db: Param::Scalar(-3.0),
                drive_db: Param::Scalar(6.0),
                knee_db: 4.0,
                asymmetry,
                tone_hz: 20_000.0,
                oversample: 4,
            },
        };
        let mut p = build_processor(&fx, sr, 128, &bank).unwrap();
        let o = run_fx(p.as_mut(), &hot, None, &tm, 128);
        let (mut c2, mut s2) = (0.0, 0.0);
        // 4800 samples = exact 100 cycles of 1 kHz / 200 cycles of 2 kHz at 48 kHz (zero leakage)
        for (i, &s) in o.left[2048..6848].iter().enumerate() {
            let ph = TAU * 2000.0 * (i as f64) / (sr as f64);
            c2 += s * ph.cos();
            s2 += s * ph.sin();
        }
        (c2 * c2 + s2 * s2).sqrt() / 4800.0
    };
    let h2_sym = measure_h2(0.0);
    let h2_asym = measure_h2(0.4);
    assert!(
        h2_sym < 1e-5 && h2_asym > 0.02,
        "Clipper asymmetry should add strong 2nd harmonic: sym={h2_sym} asym={h2_asym}"
    );
}

#[test]
fn modular_legato_bend_age_param_pdc_poly_pool_and_split_drive_safety() {
    let sr = 48_000u32;
    let tm = const_tm(120.0);
    let bank = AssetBank::new();

    // 1) Mono legato return preserves note_age_samples (Seconds == Beats parity after overlapping note)
    let make_legato_pitch = |unit: NoteBendTimeUnit| -> StereoBuffer {
        let mut nodes = BTreeMap::new();
        nodes.insert(
            "p".into(),
            ModularNodeSpec::Pitch {
                octave: 0,
                semitones: 0.0,
                cents: 0.0,
                mod_in: None,
                mod_semitones: 0.0,
            },
        );
        let src_spec = CanonicalSource::Modular {
            spec: ModularSpec {
                polyphony: PolyphonyMode::Mono,
                max_voices: 1,
                glide_ms: 0.0,
                slide_only: false,
                nodes,
                output: "p".into(),
            },
            notes: vec![],
        };
        let end_time = match unit {
            NoteBendTimeUnit::Seconds => 0.2, // 9600 samples at 48kHz
            NoteBendTimeUnit::Beats => 0.4,   // 0.4 beats = 0.2 s at 120 BPM
        };
        let bend_a = Arc::new(CanonicalNoteBend {
            unit,
            points: vec![
                NoteBendPoint {
                    time: 0.0,
                    cents: 0.0,
                    curve: CurveKind::Linear,
                    tension: None,
                },
                NoteBendPoint {
                    time: end_time,
                    cents: 1200.0,
                    curve: CurveKind::Linear,
                    tension: None,
                },
            ],
        });
        let mut src = build_source(&src_spec, sr, 128, &bank).unwrap();
        let mut out = StereoBuffer::zeros(12_032, sr);
        for pos in (0..12_032).step_by(128) {
            let mut evs = Vec::new();
            if pos == 0 {
                // Note A starts at frame 0 with 0->+1200ct bend over 0.2s (9600 frames)
                evs.push(BlockNoteEvent {
                    sample_offset: 0,
                    kind: NoteEventKind::NoteOn {
                        key: 69, // A4 = 440 Hz
                        velocity: 1.0,
                        channel: 0,
                        duration_frames: 12_000,
                        pitch_offset_cents: 0.0,
                        pan: 0.0,
                        slide: false,
                        bend: Some(bend_a.clone()),
                    },
                });
            } else if pos == 2432 {
                // Overlapping Note B pressed
                evs.push(BlockNoteEvent {
                    sample_offset: 0,
                    kind: NoteEventKind::NoteOn {
                        key: 76,
                        velocity: 1.0,
                        channel: 0,
                        duration_frames: 2368,
                        pitch_offset_cents: 0.0,
                        pan: 0.0,
                        slide: false,
                        bend: None,
                    },
                });
            } else if pos == 4736 {
                // Note B released at exact t=0.10s (frame 4800 = 4736 + 64): Note A resumes at +600ct!
                evs.push(BlockNoteEvent {
                    sample_offset: 64,
                    kind: NoteEventKind::NoteOff {
                        key: 76,
                        channel: 0,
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
            src.render_block(&mut out.slice_mut(pos, pos + 128), &evs, &ctx);
        }
        out
    };
    let sec_out = make_legato_pitch(NoteBendTimeUnit::Seconds);
    let beat_out = make_legato_pitch(NoteBendTimeUnit::Beats);
    let expected_mid_hz = 440.0 * 2.0_f64.powf(0.5); // +600 cents at t = 0.10s
    assert!(
        (sec_out.left[4800] - expected_mid_hz).abs() < 0.1,
        "Mono legato Seconds bend reset to t=0! got {} expected {}",
        sec_out.left[4800],
        expected_mid_hz
    );
    let max_parity_err = sec_out.left[4800..10_000]
        .iter()
        .zip(&beat_out.left[4800..10_000])
        .map(|(a, b)| (a - b).abs())
        .fold(0.0_f64, f64::max);
    assert!(
        max_parity_err < 1e-6,
        "Mono legato Seconds vs Beats parity diverged: {max_parity_err}"
    );

    // 2) CompiledInput::Param PDC offset aligns automated gain step with upstream Saturate(4x, lat=23)
    let mut pdc_nodes = BTreeMap::new();
    pdc_nodes.insert(
        "dc".into(),
        ModularNodeSpec::Osc {
            unison: None,
            wave: OscWave::Sine,
            freq: SignalOrParam::scalar(100.0),
            phase: 0.25,
            pulse_width: SignalOrParam::scalar(0.5),
            retrigger: true,
            sync_in: None,
            detune_cents: Param::Scalar(0.0),
            voices: 1,
            spread: Param::Scalar(0.0),
            seed: 1,
        },
    );
    pdc_nodes.insert(
        "sat".into(),
        ModularNodeSpec::Saturate {
            input: "dc".into(),
            drive_db: SignalOrParam::scalar(0.0),
            trim_db: SignalOrParam::scalar(0.0),
            mode: SaturateMode::HardClip,
            oversample: 4, // 23 samples latency
        },
    );
    // Step param flips from 0.0 -> 1.0 at beat 0.01 (frame 240 at 120 BPM, 48 kHz)
    let step_param = Param::Curve(stemdesk_schema::AutomationCurve {
        points: vec![
            Breakpoint {
                beat: 0.0,
                value: 0.0,
                curve: CurveKind::Step,
                tension: None,
            },
            Breakpoint {
                beat: 0.01,
                value: 1.0,
                curve: CurveKind::Step,
                tension: None,
            },
        ],
        lfo: None,
    });
    pdc_nodes.insert(
        "out".into(),
        ModularNodeSpec::Math {
            op: MathOp::Mul,
            a: SignalOrParam::NodeRef("sat".into()),
            b: Some(SignalOrParam::Param(step_param)),
            scale: 1.0,
            offset: 0.0,
            min: -1e6,
            max: 1e6,
        },
    );
    let pdc_spec = CanonicalSource::Modular {
        spec: ModularSpec {
            polyphony: PolyphonyMode::Drone,
            max_voices: 1,
            glide_ms: 0.0,
            slide_only: false,
            nodes: pdc_nodes,
            output: "out".into(),
        },
        notes: vec![],
    };
    let mut pdc_src = build_source(&pdc_spec, sr, 128, &bank).unwrap();
    assert_eq!(pdc_src.latency_samples(), 23);
    let mut pbuf = StereoBuffer::zeros(512, sr);
    for pos in (0..512).step_by(128) {
        let ctx = ProcessContext {
            sample_rate: sr,
            musical_start_frame: pos as i64,
            block_len: 128,
            tempo_map: &tm,
            sidechain: None,
        };
        pdc_src.render_block(&mut pbuf.slice_mut(pos, pos + 128), &[], &ctx);
    }
    // At frame 240 + 22 = 262, step has NOT fired yet; at 240 + 23 = 263, step fires!
    assert_eq!(pbuf.left[262], 0.0);
    assert!(
        pbuf.left[263].abs() > 0.1,
        "Param step should align at 240+23=263, got {}",
        pbuf.left[263]
    );

    // 3) MultibandDriveFx automated drive step has NO 7/15-sample gain spike (inv_k inside oversampler)
    let drv_step = Param::Curve(stemdesk_schema::AutomationCurve {
        points: vec![
            Breakpoint {
                beat: 0.0,
                value: 20.0,
                curve: CurveKind::Step,
                tension: None,
            },
            Breakpoint {
                beat: 0.05,
                value: 1.0,
                curve: CurveKind::Step,
                tension: None,
            },
        ],
        lfo: None,
    });
    let mb_fx = CanonicalFx {
        id: "mbd".into(),
        fx_type: "multiband_drive".into(),
        bypass: false,
        wet: Param::Scalar(1.0),
        sidechain: None,
        kind: CanonicalFxKind::MultibandDrive {
            low_hz: 200.0,
            high_hz: 2500.0,
            drive: [drv_step.clone(), drv_step.clone(), drv_step],
            gain: [Param::Scalar(1.0), Param::Scalar(1.0), Param::Scalar(1.0)],
            mode: SaturateMode::Tanh,
            oversample: 4,
        },
    };
    let mut mb = build_processor(&mb_fx, sr, 128, &bank).unwrap();
    let tone = sine_buf(800.0, 0.2, 4096, sr);
    let mb_out = run_fx(mb.as_mut(), &tone, None, &tm, 128);
    let mb_peak = mb_out.left.iter().map(|v| v.abs()).fold(0.0_f64, f64::max);
    assert!(
        mb_peak < 0.35,
        "MultibandDriveFx drive step spiked output (inv_k outside oversampler): peak={mb_peak}"
    );

    // 4) Poly voice pooling & stealing determinism with stateful STFT + Comb graph
    let mut poly_nodes = BTreeMap::new();
    poly_nodes.insert(
        "p".into(),
        ModularNodeSpec::Pitch {
            octave: 0,
            semitones: 0.0,
            cents: 0.0,
            mod_in: None,
            mod_semitones: 0.0,
        },
    );
    poly_nodes.insert(
        "o".into(),
        ModularNodeSpec::Osc {
            unison: None,
            wave: OscWave::Saw,
            freq: SignalOrParam::NodeRef("p".into()),
            phase: 0.0,
            pulse_width: SignalOrParam::scalar(0.5),
            retrigger: true,
            sync_in: None,
            detune_cents: Param::Scalar(0.0),
            voices: 1,
            spread: Param::Scalar(0.0),
            seed: 9,
        },
    );
    poly_nodes.insert(
        "e".into(),
        ModularNodeSpec::Adsr {
            attack_ms: Param::Scalar(2.0),
            decay_ms: Param::Scalar(40.0),
            sustain: Param::Scalar(0.5),
            release_ms: Param::Scalar(40.0),
            curve: 1.0,
        },
    );
    poly_nodes.insert(
        "out".into(),
        ModularNodeSpec::Math {
            op: MathOp::Mul,
            a: SignalOrParam::NodeRef("o".into()),
            b: Some(SignalOrParam::NodeRef("e".into())),
            scale: 1.0,
            offset: 0.0,
            min: -1e6,
            max: 1e6,
        },
    );
    let poly_spec = CanonicalSource::Modular {
        spec: ModularSpec {
            polyphony: PolyphonyMode::Poly,
            max_voices: 2,
            glide_ms: 0.0,
            slide_only: false,
            nodes: poly_nodes,
            output: "out".into(),
        },
        notes: vec![],
    };
    let mut poly = build_source(&poly_spec, sr, 128, &bank).unwrap();
    let render_poly = |src: &mut dyn AudioSource| -> StereoBuffer {
        let mut buf = StereoBuffer::zeros(4096, sr);
        for pos in (0..4096).step_by(128) {
            let mut evs = Vec::new();
            if pos % 512 == 0 {
                let k = 60 + ((pos / 512) as u8 % 5);
                evs.push(BlockNoteEvent {
                    sample_offset: 0,
                    kind: NoteEventKind::NoteOn {
                        key: k,
                        velocity: 0.8,
                        channel: 0,
                        duration_frames: 1500,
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
            src.render_block(&mut buf.slice_mut(pos, pos + 128), &evs, &ctx);
        }
        buf
    };
    let p1 = render_poly(poly.as_mut());
    poly.reset(sr, 128);
    let p2 = render_poly(poly.as_mut());
    assert!(p1.is_all_finite());
    assert_eq!(
        p1.left, p2.left,
        "Pooled poly voice reset must be bit-exact"
    );
}

#[test]
fn p1_dsp_wins_tri_blamp_pingpong_chorus_sampler_choke_modal_tail_and_stack_mipmap() {
    use crate::dsp_core::{DcBlocker, TptSvf};
    use stemdesk_schema::ModalModeSpec;

    let sr = 48_000u32;
    let tm = const_tm(120.0);
    let bank = AssetBank::new();

    // 1) OscWave::Tri (PolyBLAMP) on C1 (32.7 Hz): full unity peak, zero startup clip, zero DC
    let mut tri_nodes = BTreeMap::new();
    tri_nodes.insert(
        "t".into(),
        ModularNodeSpec::Osc {
            unison: None,
            wave: OscWave::Tri,
            freq: SignalOrParam::scalar(32.703),
            phase: 0.0,
            pulse_width: SignalOrParam::scalar(0.5),
            retrigger: true,
            sync_in: None,
            detune_cents: Param::Scalar(0.0),
            voices: 1,
            spread: Param::Scalar(0.0),
            seed: 1,
        },
    );
    let tri_spec = CanonicalSource::Modular {
        spec: ModularSpec {
            polyphony: PolyphonyMode::Drone,
            max_voices: 1,
            glide_ms: 0.0,
            slide_only: false,
            nodes: tri_nodes,
            output: "t".into(),
        },
        notes: vec![],
    };
    let mut tri_src = build_source(&tri_spec, sr, 256, &bank).unwrap();
    let mut tri_buf = StereoBuffer::zeros(4096, sr);
    for pos in (0..4096).step_by(256) {
        let ctx = ProcessContext {
            sample_rate: sr,
            musical_start_frame: pos as i64,
            block_len: 256,
            tempo_map: &tm,
            sidechain: None,
        };
        tri_src.render_block(&mut tri_buf.slice_mut(pos, pos + 256), &[], &ctx);
    }
    assert!(
        tri_buf.left[0].abs() < 1e-6,
        "Tri should start cleanly at 0"
    );
    let tri_pos_peak = tri_buf.left[..2000].iter().copied().fold(0.0_f64, f64::max);
    let tri_neg_peak = tri_buf.left[..2000].iter().copied().fold(0.0_f64, f64::min);
    assert!(
        tri_pos_peak > 0.99 && tri_neg_peak < -0.99,
        "PolyBLAMP Tri on C1 must reach full ±1 peak: [{tri_neg_peak}, {tri_pos_peak}]"
    );

    // 2) DelayFx true ping-pong bounces L -> R -> L on a 100% MONO impulse
    let pp_fx = CanonicalFx {
        id: "pp".into(),
        fx_type: "delay".into(),
        bypass: false,
        wet: Param::Scalar(1.0),
        sidechain: None,
        kind: CanonicalFxKind::Delay {
            beats: Param::Scalar(0.25),
            ms: Some(Param::Scalar(10.0)), // 480 samples
            feedback: Param::Scalar(0.5),
            pingpong: true,
            damping_hz: Param::Scalar(20_000.0),
            hp_hz: Param::Scalar(20.0),
            mod_rate_hz: Param::Scalar(0.0),
            mod_depth_ms: Param::Scalar(0.0),
            max_delay_ms: 100.0,
        },
    };
    let mut pp = build_processor(&pp_fx, sr, 128, &bank).unwrap();
    let mut imp = StereoBuffer::zeros(2048, sr);
    imp.left[0] = 1.0;
    imp.right[0] = 1.0; // mono input
    let pp_out = run_fx(pp.as_mut(), &imp, None, &tm, 128);
    assert!(
        pp_out.left[480] > 0.9 && pp_out.right[480].abs() < 1e-9,
        "Ping-pong 1st echo must be Left-only on mono input: L={} R={}",
        pp_out.left[480],
        pp_out.right[480]
    );
    assert!(
        pp_out.right[960] > 0.45 && pp_out.left[960].abs() < 1e-9,
        "Ping-pong 2nd echo must bounce to Right-only: L={} R={}",
        pp_out.left[960],
        pp_out.right[960]
    );
    assert!(
        pp_out.left[1440] > 0.20 && pp_out.right[1440].abs() < 1e-9,
        "Ping-pong 3rd echo must bounce back to Left-only: L={} R={}",
        pp_out.left[1440],
        pp_out.right[1440]
    );

    // 3) ChorusFx at max delay_ms=40, depth_ms=20 must stay finite & un-clamped
    let ch_fx = CanonicalFx {
        id: "ch_max".into(),
        fx_type: "chorus".into(),
        bypass: false,
        wet: Param::Scalar(1.0),
        sidechain: None,
        kind: CanonicalFxKind::Chorus {
            rate_hz: Param::Scalar(2.0),
            depth_ms: Param::Scalar(20.0),
            delay_ms: 40.0,
            feedback: Param::Scalar(0.2),
            hp_hz: 100.0,
            lp_hz: 12_000.0,
            width: Param::Scalar(1.0),
        },
    };
    let mut ch = build_processor(&ch_fx, sr, 256, &bank).unwrap();
    let ch_out = run_fx(ch.as_mut(), &sine_buf(440.0, 0.5, 8192, sr), None, &tm, 256);
    assert!(ch_out.is_all_finite());

    // 4) SamplerSource two-pass choke: layered zones sharing choke_group don't self-choke
    let mut sbank = AssetBank::new();
    let p_a = std::path::PathBuf::from("layer_a.wav");
    let p_b = std::path::PathBuf::from("layer_b.wav");
    sbank
        .buffers
        .insert(p_a.clone(), Arc::new(sine_buf(500.0, 0.4, 8000, sr)));
    sbank
        .buffers
        .insert(p_b.clone(), Arc::new(sine_buf(500.0, 0.4, 8000, sr)));
    let make_zone = |name: &str, file: std::path::PathBuf| CanonicalSamplerZone {
        name: Some(name.into()),
        file,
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
        trim_end_sec: None,
        reverse: false,
        loop_sample: false,
        amp_env: None,
        pitch_env: None,
        filter: None,
    };
    let layered_src = CanonicalSource::Sampler {
        spec: CanonicalSampler {
            zones: vec![make_zone("a", p_a), make_zone("b", p_b)],
        },
        notes: vec![],
    };
    let mut smp = build_source(&layered_src, sr, 128, &sbank).unwrap();
    let mut s_out = StereoBuffer::zeros(4096, sr);
    for pos in (0..4096).step_by(128) {
        let evs = if pos == 0 {
            vec![BlockNoteEvent {
                sample_offset: 0,
                kind: NoteEventKind::NoteOn {
                    key: 42,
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
        let ctx = ProcessContext {
            sample_rate: sr,
            musical_start_frame: pos as i64,
            block_len: 128,
            tempo_map: &tm,
            sidechain: None,
        };
        smp.render_block(&mut s_out.slice_mut(pos, pos + 128), &evs, &ctx);
    }
    // Both 0.4-amplitude layers must survive past the 4ms (192-sample) choke window => peak ~0.8
    let layered_peak = s_out.left[1000..2000]
        .iter()
        .map(|v| v.abs())
        .fold(0.0_f64, f64::max);
    assert!(
        layered_peak > 0.7,
        "Layered sampler zones in same choke_group self-choked! peak={layered_peak}"
    );

    // 5) Modular ModalBank tail rings smoothly past 400 ms (no premature 250 ms cutoff!)
    let mut mb_nodes = BTreeMap::new();
    mb_nodes.insert(
        "nz".into(),
        ModularNodeSpec::Osc {
            unison: None,
            wave: OscWave::WhiteNoise,
            freq: SignalOrParam::scalar(1000.0),
            phase: 0.0,
            pulse_width: SignalOrParam::scalar(0.5),
            retrigger: false,
            sync_in: None,
            detune_cents: Param::Scalar(0.0),
            voices: 1,
            spread: Param::Scalar(0.0),
            seed: 5,
        },
    );
    mb_nodes.insert(
        "e".into(),
        ModularNodeSpec::Adsr {
            attack_ms: Param::Scalar(0.5),
            decay_ms: Param::Scalar(5.0),
            sustain: Param::Scalar(0.0),
            release_ms: Param::Scalar(5.0),
            curve: 1.0,
        },
    );
    mb_nodes.insert(
        "exc".into(),
        ModularNodeSpec::Math {
            op: MathOp::Mul,
            a: SignalOrParam::NodeRef("nz".into()),
            b: Some(SignalOrParam::NodeRef("e".into())),
            scale: 1.0,
            offset: 0.0,
            min: -1e6,
            max: 1e6,
        },
    );
    mb_nodes.insert(
        "mb".into(),
        ModularNodeSpec::ModalBank {
            input: "exc".into(),
            freq: SignalOrParam::scalar(440.0),
            modes: vec![ModalModeSpec {
                ratio: 1.0,
                decay_ms: 800.0,
                gain: 4.0,
                pan: 0.0,
            }],
        },
    );
    let mb_spec = CanonicalSource::Modular {
        spec: ModularSpec {
            polyphony: PolyphonyMode::Poly,
            max_voices: 2,
            glide_ms: 0.0,
            slide_only: false,
            nodes: mb_nodes,
            output: "mb".into(),
        },
        notes: vec![],
    };
    let mut mb_src = build_source(&mb_spec, sr, 256, &bank).unwrap();
    let mut mb_buf = StereoBuffer::zeros(24_576, sr);
    for pos in (0..24_576).step_by(256) {
        let mut evs = Vec::new();
        if pos == 0 {
            evs.push(BlockNoteEvent {
                sample_offset: 0,
                kind: NoteEventKind::NoteOn {
                    key: 69,
                    velocity: 1.0,
                    channel: 0,
                    duration_frames: 256,
                    pitch_offset_cents: 0.0,
                    pan: 0.0,
                    slide: false,
                    bend: None,
                },
            });
        } else if pos == 256 {
            evs.push(BlockNoteEvent {
                sample_offset: 0,
                kind: NoteEventKind::NoteOff {
                    key: 69,
                    channel: 0,
                },
            });
        }
        let ctx = ProcessContext {
            sample_rate: sr,
            musical_start_frame: pos as i64,
            block_len: 256,
            tempo_map: &tm,
            sidechain: None,
        };
        mb_src.render_block(&mut mb_buf.slice_mut(pos, pos + 256), &evs, &ctx);
    }
    // 400 ms = 19,200 samples (well beyond the old 250 ms = 12,000-sample hard cutoff, which
    // would have produced exact 0.0 here; an 800ms RT60 decays by -30 dB at 400ms).
    let tail_rms = (mb_buf.left[18_000..21_000]
        .iter()
        .map(|v| v * v)
        .sum::<f64>()
        / 3000.0)
        .sqrt();
    assert!(
        tail_rms > 1e-4,
        "ModalBank 800ms tail was prematurely cut off at 250ms: tail_rms={tail_rms}"
    );

    // 6) StackSource mipmapped pitch bend: smooth sweep across 3 octaves without table-switch clicks
    let harmonics: Vec<f64> = (1..=32).map(|h| 1.0 / (h as f64)).collect();
    let st_spec = CanonicalSource::Stack {
        spec: Box::new(CanonicalStack {
            voices: vec![[0.0, 0.5, 0.0]],
            harmonics,
            seed: 1,
            attack: Param::Scalar(2.0),
            decay: Param::Scalar(50.0),
            sustain: Param::Scalar(1.0),
            release: Param::Scalar(20.0),
            glide: 0.0,
            bend: 0.0,
            drift: 0.0,
            spread: Param::scalar(0.0),
            filter: None,
        }),
        notes: vec![],
    };
    let sweep_bend = Arc::new(CanonicalNoteBend {
        unit: NoteBendTimeUnit::Seconds,
        points: vec![
            NoteBendPoint {
                time: 0.0,
                cents: 0.0,
                curve: CurveKind::Linear,
                tension: None,
            },
            NoteBendPoint {
                time: 0.25,
                cents: 3600.0,
                curve: CurveKind::Linear,
                tension: None,
            },
        ],
    });
    let mut st = build_source(&st_spec, sr, 128, &bank).unwrap();
    let mut st_buf = StereoBuffer::zeros(12_032, sr);
    for pos in (0..12_032).step_by(128) {
        let evs = if pos == 0 {
            vec![BlockNoteEvent {
                sample_offset: 0,
                kind: NoteEventKind::NoteOn {
                    key: 60,
                    velocity: 1.0,
                    channel: 0,
                    duration_frames: 12_000,
                    pitch_offset_cents: 0.0,
                    pan: 0.0,
                    slide: false,
                    bend: Some(sweep_bend.clone()),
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
        st.render_block(&mut st_buf.slice_mut(pos, pos + 128), &evs, &ctx);
    }
    assert!(st_buf.is_all_finite());
    let st_rms = (st_buf.left[1000..11_000].iter().map(|v| v * v).sum::<f64>() / 10_000.0).sqrt();
    assert!(st_rms > 0.1, "Mipmapped stack sweep rms={st_rms}");

    // 7) Denormal & NaN resilience in TptSvf & DcBlocker
    let mut svf = TptSvf::new();
    svf.set_params(SvfMode::Lp, f64::NAN, f64::NAN, f64::NAN, sr as f64);
    let y_nan = svf.process(f64::NAN);
    assert!(y_nan.is_finite());
    svf.set_params(SvfMode::Lp, 1000.0, 0.707, 0.0, sr as f64);
    let mut y_sub = 0.0;
    for _ in 0..32 {
        y_sub = svf.process(1e-320);
    }
    assert_eq!(y_sub, 0.0, "TptSvf should flush subnormals to 0.0");

    let mut dc = DcBlocker::new(10.0, sr as f64);
    assert_eq!(dc.process(f64::NAN), 0.0);
    assert_eq!(dc.process(1e-320), 0.0);
}

#[test]
fn parallel_container_asymmetric_pdc_dry_db_and_sidechain_alignment() {
    use stemdesk_schema::{CanonicalFxBranch, CanonicalSidechain, NodeId, SidechainTap};

    let sr = 48_000u32;
    let tm = const_tm(120.0);
    let assets = AssetBank::new();

    // Branch A: 4x Saturate(HardClip, 0 dB drive) => 23 samples latency
    // Branch B: 0-latency Gain(0 dB) => 0 samples latency
    // Plus dry_db: 0 dB => all three paths must align to exact sample 23!
    let fx_par = CanonicalFx {
        id: "par".into(),
        fx_type: "parallel".into(),
        bypass: false,
        wet: Param::Scalar(1.0),
        sidechain: None,
        kind: CanonicalFxKind::Parallel {
            dry_db: Some(Param::Scalar(0.0)),
            branches: vec![
                CanonicalFxBranch {
                    id: "sat_4x".into(),
                    gain: Param::Scalar(0.0),
                    pan: Param::Scalar(0.0),
                    mute: false,
                    phase_invert: false,
                    fx: vec![CanonicalFx {
                        id: "sat".into(),
                        fx_type: "saturate".into(),
                        bypass: false,
                        wet: Param::Scalar(1.0),
                        sidechain: None,
                        kind: CanonicalFxKind::Saturate {
                            drive: Param::Scalar(0.0),
                            trim: Param::Scalar(0.0),
                            mode: SaturateMode::HardClip,
                            oversample: 4,
                        },
                    }],
                },
                CanonicalFxBranch {
                    id: "clean".into(),
                    gain: Param::Scalar(0.0),
                    pan: Param::Scalar(0.0),
                    mute: false,
                    phase_invert: false,
                    fx: vec![CanonicalFx {
                        id: "g".into(),
                        fx_type: "gain".into(),
                        bypass: false,
                        wet: Param::Scalar(1.0),
                        sidechain: None,
                        kind: CanonicalFxKind::Gain {
                            db: Param::Scalar(0.0),
                        },
                    }],
                },
            ],
        },
    };
    let mut proc = build_processor(&fx_par, sr, 128, &assets).unwrap();
    assert_eq!(proc.latency_samples(), 23);

    let mut imp = StereoBuffer::zeros(128, sr);
    imp.left[0] = 0.25;
    imp.right[0] = 0.25;
    let out = run_fx(proc.as_mut(), &imp, None, &tm, 128);
    // Nothing leaks at sample 0; all 3 paths (dry + sat_4x + clean) sum cleanly at sample 23
    assert!(
        out.left[0].abs() < 1e-12,
        "unaligned leak at sample 0: {}",
        out.left[0]
    );
    let (peak_idx, peak_val) = out
        .left
        .iter()
        .enumerate()
        .max_by(|(_, a), (_, b)| a.abs().total_cmp(&b.abs()))
        .unwrap();
    assert_eq!(peak_idx, 23, "parallel PDC peak landed at {peak_idx}");
    assert!(
        (*peak_val - 0.75).abs() < 0.03,
        "all 3 paths should sum to ~0.75 at sample 23, got {peak_val}"
    );
    assert!(
        (out.left.iter().sum::<f64>() - 0.75).abs() < 1e-6,
        "DC sum of 3 unity parallel paths must equal 0.75"
    );

    // Phase-invert null check between two 0-latency unity branches
    let fx_null = CanonicalFx {
        id: "par_null".into(),
        fx_type: "parallel".into(),
        bypass: false,
        wet: Param::Scalar(1.0),
        sidechain: None,
        kind: CanonicalFxKind::Parallel {
            dry_db: None,
            branches: vec![
                CanonicalFxBranch {
                    id: "pos".into(),
                    gain: Param::Scalar(0.0),
                    pan: Param::Scalar(0.0),
                    mute: false,
                    phase_invert: false,
                    fx: vec![],
                },
                CanonicalFxBranch {
                    id: "neg".into(),
                    gain: Param::Scalar(0.0),
                    pan: Param::Scalar(0.0),
                    mute: false,
                    phase_invert: true,
                    fx: vec![],
                },
            ],
        },
    };
    let mut null_proc = build_processor(&fx_null, sr, 128, &assets).unwrap();
    let tone = sine_buf(440.0, 0.5, 2048, sr);
    let null_out = run_fx(null_proc.as_mut(), &tone, None, &tm, 128);
    let max_res = null_out
        .left
        .iter()
        .map(|v| v.abs())
        .fold(0.0_f64, f64::max);
    assert!(
        max_res < 1e-14,
        "phase_invert parallel branches must null: {max_res}"
    );

    // Hoisted external sidechain delay alignment: Saturate(2x, 15) -> Duck(SC) inside a branch
    let sc_spec = Some(CanonicalSidechain {
        source: NodeId::Track("Kick".into()),
        tap: SidechainTap::Dry,
    });
    let fx_sc_par = CanonicalFx {
        id: "par_sc".into(),
        fx_type: "parallel".into(),
        bypass: false,
        wet: Param::Scalar(1.0),
        sidechain: sc_spec.clone(),
        kind: CanonicalFxKind::Parallel {
            dry_db: None,
            branches: vec![CanonicalFxBranch {
                id: "ducked".into(),
                gain: Param::Scalar(0.0),
                pan: Param::Scalar(0.0),
                mute: false,
                phase_invert: false,
                fx: vec![
                    CanonicalFx {
                        id: "sat".into(),
                        fx_type: "saturate".into(),
                        bypass: false,
                        wet: Param::Scalar(1.0),
                        sidechain: None,
                        kind: CanonicalFxKind::Saturate {
                            drive: Param::Scalar(0.0),
                            trim: Param::Scalar(0.0),
                            mode: SaturateMode::HardClip,
                            oversample: 2,
                        },
                    },
                    CanonicalFx {
                        id: "dk".into(),
                        fx_type: "duck".into(),
                        bypass: false,
                        wet: Param::Scalar(1.0),
                        sidechain: sc_spec,
                        kind: CanonicalFxKind::Duck {
                            threshold: Param::Scalar(-30.0),
                            attack: Param::Scalar(1.0),
                            release: Param::Scalar(60.0),
                            ratio: Param::Scalar(8.0),
                            depth: Param::Scalar(12.0),
                            makeup_db: Param::Scalar(0.0),
                            knee: 0.0,
                            detector: DetectorMode::Peak,
                            sc_hp_hz: None,
                            lookahead_ms: 0.0,
                        },
                    },
                ],
            }],
        },
    };
    let mut sc_proc = build_processor(&fx_sc_par, sr, 128, &assets).unwrap();
    assert_eq!(sc_proc.latency_samples(), 15);
    let sc_tone = sine_buf(1000.0, 0.6, 8192, sr);
    let sc_out = run_fx(sc_proc.as_mut(), &sc_tone, Some(&sc_tone), &tm, 128);
    let rms_in = (sc_tone.left[4096..].iter().map(|v| v * v).sum::<f64>() / 4096.0).sqrt();
    let rms_out = (sc_out.left[4096..].iter().map(|v| v * v).sum::<f64>() / 4096.0).sqrt();
    assert!(
        rms_out < rms_in * 0.4,
        "hoisted sidechain inside parallel branch must duck cleanly: in={rms_in} out={rms_out}"
    );
}

#[test]
fn multiband_split_asymmetric_pdc_and_phase_matched_wet() {
    use stemdesk_schema::CanonicalFxBranch;

    let sr = 48_000u32;
    let tm = const_tm(120.0);
    let assets = AssetBank::new();

    let empty_band = |id: &str, mute: bool| CanonicalFxBranch {
        id: id.into(),
        gain: Param::Scalar(0.0),
        pan: Param::Scalar(0.0),
        mute,
        phase_invert: false,
        fx: vec![],
    };

    // 1) Asymmetric latency across bands: low=15 (2x), mid=23 (4x), high=0 => container lat=23
    let mut low_b = empty_band("low", false);
    low_b.fx.push(CanonicalFx {
        id: "sat2".into(),
        fx_type: "saturate".into(),
        bypass: false,
        wet: Param::Scalar(1.0),
        sidechain: None,
        kind: CanonicalFxKind::Saturate {
            drive: Param::Scalar(0.0),
            trim: Param::Scalar(0.0),
            mode: SaturateMode::HardClip,
            oversample: 2,
        },
    });
    let mut mid_b = empty_band("mid", false);
    mid_b.fx.push(CanonicalFx {
        id: "sat4".into(),
        fx_type: "saturate".into(),
        bypass: false,
        wet: Param::Scalar(1.0),
        sidechain: None,
        kind: CanonicalFxKind::Saturate {
            drive: Param::Scalar(0.0),
            trim: Param::Scalar(0.0),
            mode: SaturateMode::HardClip,
            oversample: 4,
        },
    });
    let high_b = empty_band("high", false);

    let fx_mb = CanonicalFx {
        id: "mbs".into(),
        fx_type: "multiband_split".into(),
        bypass: false,
        wet: Param::Scalar(1.0),
        sidechain: None,
        kind: CanonicalFxKind::MultibandSplit {
            low_hz: 165.0,
            high_hz: 2600.0,
            low: low_b,
            mid: mid_b,
            high: high_b,
            wet: Param::Scalar(0.5),
        },
    };
    let mut mb = build_processor(&fx_mb, sr, 128, &assets).unwrap();
    assert_eq!(mb.latency_samples(), 23);

    // Flat magnitude across crossovers (165 Hz, 2600 Hz) & passbands at wet=0.5 (zero LR4 notches)
    for freq in [80.0, 165.0, 1000.0, 2600.0, 8000.0] {
        mb.reset(sr, 128);
        let sig = sine_buf(freq, 0.3, 16_384, sr);
        let out = run_fx(mb.as_mut(), &sig, None, &tm, 128);
        let in_rms = 0.3 / 2.0_f64.sqrt();
        let out_rms =
            (out.left[4096..].iter().map(|v| v * v).sum::<f64>() / (16_384 - 4096) as f64).sqrt();
        let ratio = out_rms / in_rms;
        assert!(
            (ratio - 1.0).abs() < 0.03,
            "MultibandSplit wet=0.5 notched/drifted at {freq} Hz: ratio={ratio}"
        );
    }

    // 2) Muting low band removes 60 Hz while preserving 6000 Hz
    let fx_mute_lo = CanonicalFx {
        id: "mbs_mute".into(),
        fx_type: "multiband_split".into(),
        bypass: false,
        wet: Param::Scalar(1.0),
        sidechain: None,
        kind: CanonicalFxKind::MultibandSplit {
            low_hz: 200.0,
            high_hz: 2600.0,
            low: empty_band("low", true),
            mid: empty_band("mid", false),
            high: empty_band("high", false),
            wet: Param::Scalar(1.0),
        },
    };
    let mut m_lo = build_processor(&fx_mute_lo, sr, 128, &assets).unwrap();
    let lo_out = run_fx(
        m_lo.as_mut(),
        &sine_buf(60.0, 0.5, 16_384, sr),
        None,
        &tm,
        128,
    );
    let lo_rms =
        (lo_out.left[4096..].iter().map(|v| v * v).sum::<f64>() / (16_384 - 4096) as f64).sqrt();
    m_lo.reset(sr, 128);
    let hi_out = run_fx(
        m_lo.as_mut(),
        &sine_buf(6000.0, 0.5, 16_384, sr),
        None,
        &tm,
        128,
    );
    let hi_rms =
        (hi_out.left[4096..].iter().map(|v| v * v).sum::<f64>() / (16_384 - 4096) as f64).sqrt();
    assert!(
        lo_rms < 0.02,
        "muted low band should strongly cut 60 Hz: {lo_rms}"
    );
    assert!(
        (hi_rms - 0.5 / 2.0_f64.sqrt()).abs() < 0.02,
        "muted low band must preserve 6 kHz: {hi_rms}"
    );
}

#[test]
fn mid_side_container_unity_null_asymmetric_pdc_and_channel_isolation() {
    use stemdesk_schema::CanonicalMidSideChannel;

    let sr = 48_000u32;
    let tm = const_tm(120.0);
    let assets = AssetBank::new();

    // 1) Unity Mid/Side null test: arbitrary stereo signal passes bit-accurately (<1e-14 error)
    let fx_unity = CanonicalFx {
        id: "ms_unity".into(),
        fx_type: "mid_side".into(),
        bypass: false,
        wet: Param::Scalar(1.0),
        sidechain: None,
        kind: CanonicalFxKind::MidSide {
            mid: CanonicalMidSideChannel {
                gain: Param::Scalar(0.0),
                mute: false,
                fx: vec![],
            },
            side: CanonicalMidSideChannel {
                gain: Param::Scalar(0.0),
                mute: false,
                fx: vec![],
            },
        },
    };
    let mut ms_u = build_processor(&fx_unity, sr, 128, &assets).unwrap();
    assert_eq!(ms_u.latency_samples(), 0);
    let mut stereo = StereoBuffer::zeros(2048, sr);
    for i in 0..2048 {
        stereo.left[i] = 0.6 * (TAU * 440.0 * (i as f64) / (sr as f64)).sin();
        stereo.right[i] = 0.4 * (TAU * 1100.0 * (i as f64) / (sr as f64)).cos();
    }
    let out_u = run_fx(ms_u.as_mut(), &stereo, None, &tm, 128);
    let max_err = stereo
        .left
        .iter()
        .zip(&out_u.left)
        .chain(stereo.right.iter().zip(&out_u.right))
        .map(|(a, b)| (a - b).abs())
        .fold(0.0_f64, f64::max);
    assert!(
        max_err < 1e-14,
        "MidSide unity null failed: max_err={max_err}"
    );

    // 2) Asymmetric PDC: Mid has Saturate(4x, 23 samples), Side has 0 latency
    // Hard-panned Left impulse must stay cleanly on Left at exact sample 23 (no L/R split!)
    let fx_asym = CanonicalFx {
        id: "ms_asym".into(),
        fx_type: "mid_side".into(),
        bypass: false,
        wet: Param::Scalar(1.0),
        sidechain: None,
        kind: CanonicalFxKind::MidSide {
            mid: CanonicalMidSideChannel {
                gain: Param::Scalar(0.0),
                mute: false,
                fx: vec![CanonicalFx {
                    id: "msat".into(),
                    fx_type: "saturate".into(),
                    bypass: false,
                    wet: Param::Scalar(1.0),
                    sidechain: None,
                    kind: CanonicalFxKind::Saturate {
                        drive: Param::Scalar(0.0),
                        trim: Param::Scalar(0.0),
                        mode: SaturateMode::HardClip,
                        oversample: 4,
                    },
                }],
            },
            side: CanonicalMidSideChannel {
                gain: Param::Scalar(0.0),
                mute: false,
                fx: vec![],
            },
        },
    };
    let mut ms_a = build_processor(&fx_asym, sr, 128, &assets).unwrap();
    assert_eq!(ms_a.latency_samples(), 23);
    let mut hard_l = StereoBuffer::zeros(128, sr);
    hard_l.left[0] = 0.5;
    hard_l.right[0] = 0.0;
    let out_a = run_fx(ms_a.as_mut(), &hard_l, None, &tm, 128);
    assert!(out_a.left[0].abs() < 1e-12 && out_a.right[0].abs() < 1e-12);
    assert!(
        (out_a.left[23] - 0.5).abs() < 0.03,
        "MidSide asymmetric PDC left peak at 23: {}",
        out_a.left[23]
    );
    assert!(
        out_a.right[23].abs() < 0.03,
        "MidSide asymmetric PDC should not bleed into Right at 23: {}",
        out_a.right[23]
    );

    // 3) Side mute collapses stereo to mono (L == R)
    let fx_mono = CanonicalFx {
        id: "ms_mono".into(),
        fx_type: "mid_side".into(),
        bypass: false,
        wet: Param::Scalar(1.0),
        sidechain: None,
        kind: CanonicalFxKind::MidSide {
            mid: CanonicalMidSideChannel {
                gain: Param::Scalar(0.0),
                mute: false,
                fx: vec![],
            },
            side: CanonicalMidSideChannel {
                gain: Param::Scalar(0.0),
                mute: true,
                fx: vec![],
            },
        },
    };
    let mut ms_m = build_processor(&fx_mono, sr, 128, &assets).unwrap();
    let out_m = run_fx(ms_m.as_mut(), &stereo, None, &tm, 128);
    let max_diff = out_m
        .left
        .iter()
        .zip(&out_m.right)
        .map(|(l, r)| (l - r).abs())
        .fold(0.0_f64, f64::max);
    assert!(
        max_diff < 1e-14,
        "MidSide muted side must output pure mono: {max_diff}"
    );
}

#[test]
fn eq_2x_oversampling_decramping_and_pdc() {
    let sr = 48_000u32;
    let tm = const_tm(120.0);
    let assets = AssetBank::new();

    let make_eq = |oversample: u8, db: f64| CanonicalFx {
        id: format!("eq_{oversample}x"),
        fx_type: "eq".into(),
        bypass: false,
        wet: Param::Scalar(1.0),
        sidechain: None,
        kind: CanonicalFxKind::Eq {
            bands: vec![EqBandSpec {
                mode: SvfMode::Bell,
                hz: Param::Scalar(14_000.0),
                q: Param::Scalar(2.0),
                db: Param::Scalar(db),
                slope_db: 12,
            }],
            oversample,
        },
    };

    // 1) Exact PDC latency: 0 @ 1x, 15 @ 2x
    let eq_1x_flat = build_processor(&make_eq(1, 0.0), sr, 128, &assets).unwrap();
    let mut eq_2x_flat = build_processor(&make_eq(2, 0.0), sr, 128, &assets).unwrap();
    assert_eq!(eq_1x_flat.latency_samples(), 0);
    assert_eq!(eq_2x_flat.latency_samples(), 15);
    let mut imp = StereoBuffer::zeros(64, sr);
    imp.left[0] = 1.0;
    imp.right[0] = 1.0;
    let imp_out = run_fx(eq_2x_flat.as_mut(), &imp, None, &tm, 64);
    let (pk_idx, _) = imp_out
        .left
        .iter()
        .enumerate()
        .max_by(|(_, a), (_, b)| a.abs().total_cmp(&b.abs()))
        .unwrap();
    assert_eq!(pk_idx, 15, "Eq 2x impulse peak must land at sample 15");

    // 2) Nyquist decramping check: +12 dB Bell at 14 kHz (Q=2) measured at 16 kHz upper skirt.
    // Analog prototype gain at f=16 kHz:
    // H(jw) = (1 - u^2 + j*A*u/Q) / (1 - u^2 + j*u/(A*Q)), u = f/fc, A = 10^(db/40)
    let fc = 14_000.0_f64;
    let f_test = 16_000.0_f64;
    let q = 2.0_f64;
    let a = 10.0_f64.powf(12.0 / 40.0);
    let u = f_test / fc;
    let re = 1.0 - u * u;
    let analog_gain = ((re * re + (a * u / q).powi(2)) / (re * re + (u / (a * q)).powi(2))).sqrt();
    let analog_db = 20.0 * analog_gain.log10();

    let probe = sine_buf(f_test, 0.2, 8192, sr);
    let in_rms = 0.2 / 2.0_f64.sqrt();
    let mut eq1 = build_processor(&make_eq(1, 12.0), sr, 128, &assets).unwrap();
    let mut eq2 = build_processor(&make_eq(2, 12.0), sr, 128, &assets).unwrap();
    let o1 = run_fx(eq1.as_mut(), &probe, None, &tm, 128);
    let o2 = run_fx(eq2.as_mut(), &probe, None, &tm, 128);
    let rms1 = (o1.left[2048..].iter().map(|v| v * v).sum::<f64>() / 6144.0).sqrt();
    let rms2 = (o2.left[2048..].iter().map(|v| v * v).sum::<f64>() / 6144.0).sqrt();
    let db1 = 20.0 * (rms1 / in_rms).log10();
    let db2 = 20.0 * (rms2 / in_rms).log10();
    let err1 = (db1 - analog_db).abs();
    let err2 = (db2 - analog_db).abs();
    assert!(
        err2 < err1 * 0.35 && err2 < 0.8,
        "Eq 2x must decramp 16 kHz skirt vs 1x: analog={analog_db:.2} dB, 1x={db1:.2} dB (err {err1:.2}), 2x={db2:.2} dB (err {err2:.2})"
    );
}

#[test]
fn dynamic_eq_internal_external_cut_boost_lookahead_and_2x_pdc() {
    use stemdesk_schema::{DynamicEqBandMode, DynamicEqBandSpec};

    let sr = 48_000u32;
    let tm = const_tm(120.0);
    let assets = AssetBank::new();

    let make_band = |hz: f64, range_db: f64| DynamicEqBandSpec {
        mode: DynamicEqBandMode::Bell,
        hz: Param::Scalar(hz),
        q: Param::Scalar(2.0),
        gain_db: Param::Scalar(0.0),
        threshold_db: Param::Scalar(-18.0),
        range_db: Param::Scalar(range_db),
        ratio: Param::Scalar(4.0),
        knee_db: 4.0,
        attack_ms: Param::Scalar(4.0),
        release_ms: Param::Scalar(60.0),
        sc_hz: None,
        sc_q: None,
        bypass: false,
    };

    // 1) Exact PDC latency across (lookahead_ms, oversample)
    for (look_ms, os, expected) in [
        (0.0, 1u8, 0usize),
        (0.0, 2, 15),
        (5.0, 1, 240),
        (5.0, 2, 255),
    ] {
        let fx = CanonicalFx {
            id: "deq_lat".into(),
            fx_type: "dynamic_eq".into(),
            bypass: false,
            wet: Param::Scalar(1.0),
            sidechain: None,
            kind: CanonicalFxKind::DynamicEq {
                bands: vec![make_band(1000.0, -6.0)],
                detector: DetectorMode::Rms,
                lookahead_ms: look_ms,
                oversample: os,
            },
        };
        let p = build_processor(&fx, sr, 128, &assets).unwrap();
        assert_eq!(
            p.latency_samples(),
            expected,
            "DynamicEq latency mismatch for look={look_ms}, os={os}"
        );
    }

    // 2) Internal dynamic cut: loud 1 kHz (-6 dBFS) gets attenuated, out-of-band 4 kHz untouched
    let fx_cut = CanonicalFx {
        id: "deq_cut".into(),
        fx_type: "dynamic_eq".into(),
        bypass: false,
        wet: Param::Scalar(1.0),
        sidechain: None,
        kind: CanonicalFxKind::DynamicEq {
            bands: vec![make_band(1000.0, -12.0)],
            detector: DetectorMode::Rms,
            lookahead_ms: 0.0,
            oversample: 1,
        },
    };
    let mut deq_cut = build_processor(&fx_cut, sr, 128, &assets).unwrap();
    let loud_1k = sine_buf(1000.0, 0.5, 16_384, sr); // -9 dBFS RMS (> -18 dB thresh)
    let out_1k = run_fx(deq_cut.as_mut(), &loud_1k, None, &tm, 128);
    let in_rms_1k = 0.5 / 2.0_f64.sqrt();
    let out_rms_1k =
        (out_1k.left[6000..].iter().map(|v| v * v).sum::<f64>() / (16_384 - 6000) as f64).sqrt();
    let cut_db = 20.0 * (out_rms_1k / in_rms_1k).log10();
    assert!(
        cut_db < -4.0,
        "DynamicEq should cut loud 1 kHz: {cut_db:.2} dB"
    );
    let tel = deq_cut.telemetry();
    assert!(
        tel.max_gr_db.unwrap_or(0.0) > 4.0,
        "DynamicEq telemetry max_gr_db missing: {:?}",
        tel.max_gr_db
    );

    deq_cut.reset(sr, 128);
    let loud_4k = sine_buf(4000.0, 0.5, 16_384, sr);
    let out_4k = run_fx(deq_cut.as_mut(), &loud_4k, None, &tm, 128);
    let out_rms_4k =
        (out_4k.left[6000..].iter().map(|v| v * v).sum::<f64>() / (16_384 - 6000) as f64).sqrt();
    let err_4k_db = 20.0 * (out_rms_4k / in_rms_1k).log10();
    assert!(
        err_4k_db.abs() < 0.5,
        "DynamicEq 1 kHz band should leave 4 kHz untouched: {err_4k_db:.2} dB"
    );

    // 3) Internal dynamic boost (range_db = +6 dB)
    let fx_boost = CanonicalFx {
        id: "deq_boost".into(),
        fx_type: "dynamic_eq".into(),
        bypass: false,
        wet: Param::Scalar(1.0),
        sidechain: None,
        kind: CanonicalFxKind::DynamicEq {
            bands: vec![make_band(1000.0, 6.0)],
            detector: DetectorMode::Rms,
            lookahead_ms: 0.0,
            oversample: 1,
        },
    };
    let mut deq_boost = build_processor(&fx_boost, sr, 128, &assets).unwrap();
    let out_boost = run_fx(deq_boost.as_mut(), &loud_1k, None, &tm, 128);
    let boost_rms =
        (out_boost.left[6000..].iter().map(|v| v * v).sum::<f64>() / (16_384 - 6000) as f64).sqrt();
    let boost_db = 20.0 * (boost_rms / in_rms_1k).log10();
    assert!(
        boost_db > 3.0,
        "DynamicEq positive range should boost: {boost_db:.2} dB"
    );

    // 4) External sidechain dynamic ducking: quiet 1 kHz (-32 dBFS) ducks ONLY when SC has 1 kHz
    let mut deq_sc = build_processor(&fx_cut, sr, 128, &assets).unwrap();
    let quiet_1k = sine_buf(1000.0, 0.03, 16_384, sr); // -33.5 dBFS RMS (< -18 thresh)
    let quiet_rms = 0.03 / 2.0_f64.sqrt();
    let out_sc_1k = run_fx(deq_sc.as_mut(), &quiet_1k, Some(&loud_1k), &tm, 128);
    let rms_sc_1k =
        (out_sc_1k.left[6000..].iter().map(|v| v * v).sum::<f64>() / (16_384 - 6000) as f64).sqrt();
    let sc_cut_db = 20.0 * (rms_sc_1k / quiet_rms).log10();
    assert!(
        sc_cut_db < -4.0,
        "External 1 kHz sidechain should duck quiet 1 kHz audio: {sc_cut_db:.2} dB"
    );

    deq_sc.reset(sr, 128);
    let loud_6k = sine_buf(6000.0, 0.5, 16_384, sr);
    let out_sc_6k = run_fx(deq_sc.as_mut(), &quiet_1k, Some(&loud_6k), &tm, 128);
    let rms_sc_6k =
        (out_sc_6k.left[6000..].iter().map(|v| v * v).sum::<f64>() / (16_384 - 6000) as f64).sqrt();
    let sc_6k_db = 20.0 * (rms_sc_6k / quiet_rms).log10();
    assert!(
        sc_6k_db.abs() < 0.5,
        "Out-of-band 6 kHz sidechain should not duck 1 kHz band: {sc_6k_db:.2} dB"
    );

    // 5) 2x oversampled decramped DynamicEq at 16 kHz (finite, exact 15-sample PDC, effective cut)
    let fx_2x = CanonicalFx {
        id: "deq_2x".into(),
        fx_type: "dynamic_eq".into(),
        bypass: false,
        wet: Param::Scalar(1.0),
        sidechain: None,
        kind: CanonicalFxKind::DynamicEq {
            bands: vec![make_band(16_000.0, -10.0)],
            detector: DetectorMode::Peak,
            lookahead_ms: 0.0,
            oversample: 2,
        },
    };
    let mut deq_2x = build_processor(&fx_2x, sr, 128, &assets).unwrap();
    assert_eq!(deq_2x.latency_samples(), 15);
    let loud_16k = sine_buf(16_000.0, 0.5, 16_384, sr);
    let out_16k = run_fx(deq_2x.as_mut(), &loud_16k, None, &tm, 128);
    assert!(out_16k.is_all_finite());
    let rms_16k =
        (out_16k.left[6000..].iter().map(|v| v * v).sum::<f64>() / (16_384 - 6000) as f64).sqrt();
    let cut_16k_db = 20.0 * (rms_16k / in_rms_1k).log10();
    assert!(
        cut_16k_db < -4.0,
        "2x DynamicEq should cleanly cut 16 kHz: {cut_16k_db:.2} dB"
    );
}

#[test]
fn muted_container_branches_skip_building_processors_and_ir_assets() {
    use std::path::PathBuf;
    use stemdesk_schema::{CanonicalFxBranch, CanonicalMidSideChannel};

    let sr = 48_000u32;
    let tm = const_tm(120.0);
    // Empty AssetBank: any attempt to instantiate the muted convolution room must fail!
    let empty_assets = AssetBank::new();

    let missing_conv_room = CanonicalFx {
        id: "muted_conv".into(),
        fx_type: "room".into(),
        bypass: false,
        wet: Param::Scalar(1.0),
        sidechain: None,
        kind: CanonicalFxKind::Room {
            mode: RoomMode::Conv,
            seconds: 1.5,
            pre_delay_ms: 0.0,
            ir_file: Some(PathBuf::from("missing_muted_ir.wav")),
            hp_hz: 80.0,
            lp_hz: 12_000.0,
            damping_hz: Param::Scalar(8_000.0),
            width: Param::Scalar(1.0),
            seed: 1,
        },
    };
    let muted_sat_4x = CanonicalFx {
        id: "muted_sat".into(),
        fx_type: "saturate".into(),
        bypass: false,
        wet: Param::Scalar(1.0),
        sidechain: None,
        kind: CanonicalFxKind::Saturate {
            drive: Param::Scalar(6.0),
            trim: Param::Scalar(0.0),
            mode: SaturateMode::Tanh,
            oversample: 4, // 23 samples if built; muted branch must contribute 0 latency
        },
    };

    let tone = sine_buf(440.0, 0.5, 2048, sr);

    // 1) Parallel: live unity branch + muted branch with missing IR & 4x saturate
    let fx_par = CanonicalFx {
        id: "par_muted".into(),
        fx_type: "parallel".into(),
        bypass: false,
        wet: Param::Scalar(1.0),
        sidechain: None,
        kind: CanonicalFxKind::Parallel {
            dry_db: None,
            branches: vec![
                CanonicalFxBranch {
                    id: "live".into(),
                    gain: Param::Scalar(0.0),
                    pan: Param::Scalar(0.0),
                    mute: false,
                    phase_invert: false,
                    fx: vec![],
                },
                CanonicalFxBranch {
                    id: "muted_conv_branch".into(),
                    gain: Param::Scalar(0.0),
                    pan: Param::Scalar(0.0),
                    mute: true,
                    phase_invert: false,
                    fx: vec![missing_conv_room.clone(), muted_sat_4x.clone()],
                },
            ],
        },
    };
    let mut par = build_processor(&fx_par, sr, 128, &empty_assets)
        .expect("Parallel must skip building muted branch processors");
    assert_eq!(par.latency_samples(), 0);
    let par_out = run_fx(par.as_mut(), &tone, None, &tm, 128);
    assert!(par_out.is_all_finite());
    let par_err = tone
        .left
        .iter()
        .zip(&par_out.left)
        .map(|(a, b)| (a - b).abs())
        .fold(0.0_f64, f64::max);
    assert!(par_err < 1e-14, "Parallel live unity mismatch: {par_err}");

    // 2) MultibandSplit: muted high band with missing IR & 4x saturate
    let fx_mb = CanonicalFx {
        id: "mb_muted".into(),
        fx_type: "multiband_split".into(),
        bypass: false,
        wet: Param::Scalar(1.0),
        sidechain: None,
        kind: CanonicalFxKind::MultibandSplit {
            low_hz: 180.0,
            high_hz: 2400.0,
            low: CanonicalFxBranch {
                id: "low".into(),
                gain: Param::Scalar(0.0),
                pan: Param::Scalar(0.0),
                mute: false,
                phase_invert: false,
                fx: vec![],
            },
            mid: CanonicalFxBranch {
                id: "mid".into(),
                gain: Param::Scalar(0.0),
                pan: Param::Scalar(0.0),
                mute: false,
                phase_invert: false,
                fx: vec![],
            },
            high: CanonicalFxBranch {
                id: "high".into(),
                gain: Param::Scalar(0.0),
                pan: Param::Scalar(0.0),
                mute: true,
                phase_invert: false,
                fx: vec![missing_conv_room.clone(), muted_sat_4x.clone()],
            },
            wet: Param::Scalar(1.0),
        },
    };
    let mut mb = build_processor(&fx_mb, sr, 128, &empty_assets)
        .expect("MultibandSplit must skip building muted band processors");
    assert_eq!(mb.latency_samples(), 0);
    let mb_out = run_fx(mb.as_mut(), &tone, None, &tm, 128);
    assert!(mb_out.is_all_finite());
    mb.reset(sr, 128);
    assert_eq!(mb.latency_samples(), 0);

    // 3) MidSide: muted side channel with missing IR & 4x saturate
    let fx_ms = CanonicalFx {
        id: "ms_muted".into(),
        fx_type: "mid_side".into(),
        bypass: false,
        wet: Param::Scalar(1.0),
        sidechain: None,
        kind: CanonicalFxKind::MidSide {
            mid: CanonicalMidSideChannel {
                gain: Param::Scalar(0.0),
                mute: false,
                fx: vec![],
            },
            side: CanonicalMidSideChannel {
                gain: Param::Scalar(0.0),
                mute: true,
                fx: vec![missing_conv_room, muted_sat_4x],
            },
        },
    };
    let mut ms = build_processor(&fx_ms, sr, 128, &empty_assets)
        .expect("MidSide must skip building muted channel processors");
    assert_eq!(ms.latency_samples(), 0);
    let ms_out = run_fx(ms.as_mut(), &tone, None, &tm, 128);
    assert!(ms_out.is_all_finite());
    let ms_err = tone
        .left
        .iter()
        .zip(&ms_out.left)
        .map(|(a, b)| (a - b).abs())
        .fold(0.0_f64, f64::max);
    assert!(
        ms_err < 1e-14,
        "MidSide mono pass-through mismatch: {ms_err}"
    );
}

#[test]
fn local_linear_ramp_same_beat_step_pairs_evaluate_cleanly_in_dsp() {
    use crate::param::ParamEvaluator;
    use stemdesk_schema::apply_linear_local_ramp;

    let sr = 48_000u32;
    let tm = const_tm(120.0); // 0.5 s/beat -> 24,000 samples/beat
    let base = Param::Scalar(-6.0);
    // Discontinuous local ramp on bar 2 [4.0, 8.0) from -12.0 dB to 0.0 dB
    let ramp = apply_linear_local_ramp(&base, 4.0, 8.0, Some(-12.0), 0.0).unwrap();

    // 1. ParamEvaluator::eval_block + step_transition_offsets across bar boundaries
    let mut ev = ParamEvaluator::new(256);
    let b2_start = tm.beat_to_frame(4.0, sr) as i64; // 96,000
    let b3_start = tm.beat_to_frame(8.0, sr) as i64; // 192,000

    let ctx_b2 = ProcessContext {
        sample_rate: sr,
        musical_start_frame: b2_start - 16,
        block_len: 32,
        tempo_map: &tm,
        sidechain: None,
    };
    let steps_b2 = ParamEvaluator::step_transition_offsets(&ramp.param, &ctx_b2);
    assert_eq!(steps_b2.len(), 1);
    assert_eq!(steps_b2[0].0, 16);
    assert!((steps_b2[0].1 - (-12.0)).abs() < 1e-9);
    let blk_b2 = ev.eval_block(&ramp.param, &ctx_b2, (-96.0, 24.0));
    assert!((blk_b2.at(15) - (-6.0)).abs() < 1e-9);
    assert!((blk_b2.at(16) - (-12.0)).abs() < 1e-9);

    let ctx_b3 = ProcessContext {
        sample_rate: sr,
        musical_start_frame: b3_start - 16,
        block_len: 32,
        tempo_map: &tm,
        sidechain: None,
    };
    let steps_b3 = ParamEvaluator::step_transition_offsets(&ramp.param, &ctx_b3);
    assert_eq!(steps_b3.len(), 1);
    assert_eq!(steps_b3[0].0, 16);
    assert!((steps_b3[0].1 - (-6.0)).abs() < 1e-9);
    let blk_b3 = ev.eval_block(&ramp.param, &ctx_b3, (-96.0, 24.0));
    assert!(blk_b3.at(15) > -0.01 && blk_b3.at(15) <= 0.0);
    assert!((blk_b3.at(16) - (-6.0)).abs() < 1e-9);

    // 2. Live Gain processor driven by the local ramp preserves exact audio outside [4, 8)
    let total_frames = tm.beat_to_frame(12.0, sr) as usize; // 3 bars
    let mut dc_in = StereoBuffer::zeros(total_frames, sr);
    dc_in.left.fill(1.0);
    dc_in.right.fill(1.0);

    let fx_gain = CanonicalFx {
        id: "g".into(),
        fx_type: "gain".into(),
        bypass: false,
        wet: Param::Scalar(1.0),
        sidechain: None,
        kind: CanonicalFxKind::Gain {
            db: ramp.param.clone(),
        },
    };
    let assets = AssetBank::new();
    let mut proc = build_processor(&fx_gain, sr, 128, &assets).unwrap();
    let out = run_fx(proc.as_mut(), &dc_in, None, &tm, 128);
    assert!(out.is_all_finite());

    let amp_m6 = db_to_amp(-6.0);
    let amp_m12 = db_to_amp(-12.0);
    let amp_0 = db_to_amp(0.0);
    // Bar 1 [0..96000) == -6 dB exactly
    assert!((out.left[0] - amp_m6).abs() < 1e-12);
    assert!((out.left[b2_start as usize - 1] - amp_m6).abs() < 1e-12);
    // Bar 2 start == -12 dB, midpoint == -6 dB, end^- == ~0 dB
    assert!((out.left[b2_start as usize] - amp_m12).abs() < 1e-12);
    let mid_b2 = (b2_start as usize + b3_start as usize) / 2;
    assert!((out.left[mid_b2] - amp_m6).abs() < 1e-9);
    assert!((out.left[b3_start as usize - 1] - amp_0).abs() < 1e-3);
    // Bar 3 [192000..288000) == -6 dB exactly
    assert!((out.left[b3_start as usize] - amp_m6).abs() < 1e-12);
    assert!((out.left[total_frames - 1] - amp_m6).abs() < 1e-12);
}

#[test]
fn unison_free_run_uses_the_idle_gap_and_remains_block_independent() {
    use stemdesk_schema::UnisonSpec;
    let render = |bs: usize, free_run: bool, second: bool, curve: f64, center_db: f64| {
        let source = CanonicalSource::Modular {
            spec: ModularSpec {
                polyphony: PolyphonyMode::Poly,
                max_voices: 1,
                glide_ms: 0.,
                slide_only: false,
                nodes: BTreeMap::from([(
                    "o".into(),
                    ModularNodeSpec::Osc {
                        wave: OscWave::SuperSaw,
                        freq: SignalOrParam::scalar(443.),
                        phase: 0.12,
                        pulse_width: SignalOrParam::scalar(0.5),
                        retrigger: false,
                        sync_in: None,
                        unison: Some(UnisonSpec {
                            free_run,
                            detune_curve: curve,
                            center_db,
                        }),
                        detune_cents: Param::Scalar(17.),
                        voices: 7,
                        spread: Param::Scalar(0.9),
                        seed: 55,
                    },
                )]),
                output: "o".into(),
            },
            notes: vec![],
        };
        let mut src = build_source(&source, 48000, bs, &AssetBank::default()).unwrap();
        let tm = const_tm(120.);
        let mut buf = StereoBuffer::zeros(18000, 48000);
        for pos in (0..buf.len()).step_by(bs) {
            let end = (pos + bs).min(buf.len());
            let mut events = vec![];
            for at in [0, 512, 16384] {
                if (pos..end).contains(&at) && (second || at == 0) {
                    events.push(BlockNoteEvent {
                        sample_offset: (at - pos) as u32,
                        kind: if at == 512 {
                            NoteEventKind::NoteOff {
                                key: 60,
                                channel: 0,
                            }
                        } else {
                            NoteEventKind::NoteOn {
                                key: 60,
                                channel: 0,
                                velocity: 1.,
                                duration_frames: 24000,
                                pitch_offset_cents: 0.,
                                pan: 0.,
                                slide: false,
                                bend: None,
                            }
                        },
                    });
                }
            }
            src.render_block(
                &mut buf.slice_mut(pos, end),
                &events,
                &ProcessContext {
                    sample_rate: 48000,
                    musical_start_frame: pos as i64,
                    block_len: end - pos,
                    tempo_map: &tm,
                    sidechain: None,
                },
            );
        }
        buf.left
    };
    let held = render(128, true, false, 1.7, 3.);
    let idle = render(128, true, true, 1.7, 3.);
    let other = render(256, true, true, 1.7, 3.);
    assert_eq!(idle[15000], 0.);
    for i in 16384..18000 {
        assert!((held[i] - idle[i]).abs() < 1e-8);
        assert!((other[i] - idle[i]).abs() < 1e-8);
    }
    let reset = render(128, false, true, 1.7, 3.);
    assert_eq!(reset[..256], reset[16384..16640]);
    assert_ne!(idle[..256], idle[16384..16640]);
    assert_ne!(held, render(128, true, false, 1., 3.));
    assert_ne!(held, render(128, true, false, 1.7, 0.));
}

#[test]
fn ott_only_lifts_and_limits_the_selected_band() {
    use stemdesk_schema::{OttBandSpec, OttBands};
    let gain = |freq, amp| {
        let bands = OttBands {
            mid: OttBandSpec {
                up_threshold_db: Some(-28.),
                down_threshold_db: Some(-18.),
                upward_ratio: Some(3.),
                downward_ratio: Some(4.),
                max_up_db: Some(5.),
                attack_ms: Some(2.),
                release_ms: Some(28.),
            },
            ..Default::default()
        };
        let spec = CanonicalFx {
            id: "d".into(),
            fx_type: "ott".into(),
            bypass: false,
            wet: Param::Scalar(1.),
            sidechain: None,
            kind: CanonicalFxKind::Ott {
                bands: Some(Box::new(bands)),
                low_hz: 160.,
                high_hz: 4200.,
                depth: Param::Scalar(1.),
                time: 1.,
                in_gain_db: Param::Scalar(0.),
                out_gain_db: Param::Scalar(0.),
                band_gains_db: [-4., -4.5, -5.5],
                upward_ratio: 1.,
                downward_ratio: 1.,
                max_up_db: 0.,
            },
        };
        let mut proc = build_processor(&spec, 48000, 128, &AssetBank::default()).unwrap();
        let x = sine_buf(freq, amp, 24000, 48000);
        let y = run_fx(proc.as_mut(), &x, None, &const_tm(120.), 128);
        let power = |v: &[f64]| v[12000..].iter().map(|x| x * x).sum::<f64>();
        10. * (power(&y.left) / power(&x.left)).log10()
    };
    assert!((4.8..5.1).contains(&gain(1000., 0.01)));
    assert!(gain(1000., 0.6) < -6.);
    assert!(gain(40., 0.6).abs() < 0.1);
    assert!(gain(16000., 0.01).abs() < 0.1);
}

fn synth_automation_render(source: CanonicalSource, bs: usize) -> StereoBuffer {
    let tm = const_tm(120.);
    let mut src = build_source(&source, 48000, bs, &AssetBank::default()).unwrap();
    let mut out = StereoBuffer::zeros(12000, 48000);
    for start in (0..out.len()).step_by(bs) {
        let end = (start + bs).min(out.len());
        let mut events = Vec::new();
        for frame in [0, 3600, 6000, 9600] {
            if (start..end).contains(&frame) {
                events.push(BlockNoteEvent {
                    sample_offset: (frame - start) as u32,
                    kind: if frame % 6000 == 0 {
                        NoteEventKind::NoteOn {
                            key: 60,
                            channel: 0,
                            velocity: 1.,
                            duration_frames: 3600,
                            pitch_offset_cents: 0.,
                            pan: 0.,
                            slide: false,
                            bend: None,
                        }
                    } else {
                        NoteEventKind::NoteOff {
                            key: 60,
                            channel: 0,
                        }
                    },
                });
            }
        }
        src.render_block(
            &mut out.slice_mut(start, end),
            &events,
            &ProcessContext {
                sample_rate: 48000,
                musical_start_frame: start as i64,
                block_len: end - start,
                tempo_map: &tm,
                sidechain: None,
            },
        );
    }
    out
}

fn automated_node(node: ModularNodeSpec) -> CanonicalSource {
    CanonicalSource::Modular {
        spec: ModularSpec {
            polyphony: PolyphonyMode::Poly,
            max_voices: 2,
            glide_ms: 0.,
            slide_only: false,
            nodes: BTreeMap::from([("voice".into(), node)]),
            output: "voice".into(),
        },
        notes: vec![],
    }
}

#[test]
fn automated_unison_moves_inside_notes_without_block_boundaries() {
    for wave in [OscWave::SuperSaw, OscWave::SuperPulse] {
        let render = |bs, detune_cents| {
            synth_automation_render(
                automated_node(ModularNodeSpec::Osc {
                    wave,
                    freq: SignalOrParam::scalar(440.),
                    pulse_width: SignalOrParam::scalar(0.4),
                    phase: 0.,
                    seed: 82,
                    retrigger: false,
                    unison: Some(stemdesk_schema::UnisonSpec {
                        free_run: true,
                        detune_curve: 1.2,
                        center_db: 1.,
                    }),
                    sync_in: None,
                    voices: 5,
                    detune_cents,
                    spread: Param::LegacyPoints(vec![[0., 0.], [0.05, 0.], [0.1, 1.]]),
                }),
                bs,
            )
        };
        let motion = Param::LegacyPoints(vec![[0., 0.], [0.05, 0.], [0.11, 23.]]);
        let a = render(37, motion.clone());
        let b = render(512, motion);
        let fixed = render(37, Param::Scalar(0.));
        assert_eq!(a.left, b.left);
        assert_eq!(a.right, b.right);
        assert_eq!(a.left[..1200], a.right[..1200]);
        assert_eq!(a.left[..1200], fixed.left[..1200]);
        assert_ne!(a.left[2400..3400], a.right[2400..3400]);
        assert_ne!(a.left[2400..3400], fixed.left[2400..3400]);
    }
}

#[test]
fn envelopes_latch_each_note_and_release_independently() {
    let attack = Param::LegacyPoints(vec![[0., 10.], [0.005, 30.]]);
    let decay = Param::LegacyPoints(vec![[0., 10.], [0.25, 20.]]);
    let sustain = Param::LegacyPoints(vec![[0., 0.5], [0.25, 0.8]]);
    let release = Param::LegacyPoints(vec![[0., 40.], [0.15, 10.], [0.151, 40.]]);
    for stack in [false, true] {
        let source = if stack {
            CanonicalSource::Stack {
                spec: Box::new(CanonicalStack {
                    attack: attack.clone(),
                    decay: decay.clone(),
                    sustain: sustain.clone(),
                    release: release.clone(),
                    voices: vec![[0., 1., 0.]],
                    harmonics: vec![1.],
                    seed: 1,
                    drift: 0.,
                    glide: 0.,
                    bend: 0.,
                    spread: Param::Scalar(1.),
                    filter: None,
                }),
                notes: vec![],
            }
        } else {
            automated_node(ModularNodeSpec::Adsr {
                attack_ms: attack.clone(),
                decay_ms: decay.clone(),
                sustain: sustain.clone(),
                release_ms: release.clone(),
                curve: 1.,
            })
        };
        let a = synth_automation_render(source.clone(), 71).left;
        let b = synth_automation_render(source, 512).left;
        assert_eq!(a, b);
        assert!(a[4100..5900].iter().all(|x| x.abs() < 1e-10));
        assert!(a[10400..10800].iter().any(|x| x.abs() > 0.01));
        if !stack {
            for (i, want) in [
                (239, 0.5),
                (959, 0.5),
                (6719, 0.5),
                (9000, 0.8),
                (3839, 0.25),
                (10559, 0.4),
            ] {
                assert!((a[i] - want).abs() < 1e-8, "{i}: {}", a[i]);
            }
        }
    }
}
