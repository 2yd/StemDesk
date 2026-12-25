use std::fs::File;
use std::path::Path;

use audioadapter_buffers::direct::SequentialSliceOfVecs;
use hound::{SampleFormat, WavSpec, WavWriter};
use rand::RngExt;
use rand::SeedableRng;
use rand_chacha::ChaCha8Rng;
use rubato::{Fft, FixedSync, Indexing, Resampler};
use stemdesk_schema::{AudioFileMeta, DitherMode, StereoBuffer, TPDF_DITHER_SEED};
use symphonia::core::codecs::CodecParameters;
use symphonia::core::codecs::audio::AudioDecoderOptions;
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;

use crate::DspError;

fn open_format(path: &Path) -> Result<Box<dyn symphonia::core::formats::FormatReader>, DspError> {
    let file = File::open(path)?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }
    symphonia::default::get_probe()
        .probe(
            &hint,
            mss,
            FormatOptions::default(),
            MetadataOptions::default(),
        )
        .map_err(|e| DspError::Message(format!("Failed to probe audio {}: {e}", path.display())))
}

/// Probes audio file metadata without decoding the entire file when container metadata is present.
pub fn probe_audio(path: &Path) -> Result<AudioFileMeta, DspError> {
    let mut format = open_format(path)?;
    let track = format
        .default_track(TrackType::Audio)
        .ok_or_else(|| DspError::Message(format!("No audio track in {}", path.display())))?;
    let track_id = track.id;
    let audio_params = match &track.codec_params {
        Some(CodecParameters::Audio(p)) => p.clone(),
        _ => {
            return Err(DspError::Message(format!(
                "Missing audio codec parameters in {}",
                path.display()
            )));
        }
    };

    let sample_rate = audio_params
        .sample_rate
        .ok_or_else(|| DspError::Message(format!("Unknown sample rate in {}", path.display())))?;
    let mut channels = audio_params.channels.as_ref().map(|c| c.count() as u16);
    let mut frames = track.num_frames;

    if frames.is_none() || channels.is_none() {
        // Fallback: count decoded frames for formats without header frame count (e.g., OGG/MP3)
        let mut decoder = symphonia::default::get_codecs()
            .make_audio_decoder(&audio_params, &AudioDecoderOptions::default())
            .map_err(|e| {
                DspError::Message(format!("Decoder init failed {}: {e}", path.display()))
            })?;
        let mut total_frames = 0u64;
        while let Some(packet) = format
            .next_packet()
            .map_err(|e| DspError::Message(format!("Packet read error {}: {e}", path.display())))?
        {
            if packet.track_id != track_id {
                continue;
            }
            match decoder.decode(&packet) {
                Ok(decoded) => {
                    if channels.is_none() {
                        channels = Some(decoded.spec().channels().count() as u16);
                    }
                    total_frames += decoded.frames() as u64;
                }
                Err(SymphoniaError::DecodeError(_)) => continue,
                Err(e) => {
                    return Err(DspError::Message(format!(
                        "Decode error probing {}: {e}",
                        path.display()
                    )));
                }
            }
        }
        frames = Some(total_frames);
    }

    let channels = channels.unwrap_or(0);
    let frames = frames.unwrap_or(0);
    if channels == 0 || channels > 2 || frames == 0 || sample_rate == 0 {
        return Err(DspError::Message(format!(
            "Expected non-empty mono/stereo audio in {} (ch={channels}, frames={frames}, sr={sample_rate})",
            path.display()
        )));
    }

    Ok(AudioFileMeta {
        channels,
        frames,
        sample_rate,
        duration_secs: (frames as f64) / (sample_rate as f64),
    })
}

/// Decodes WAV/FLAC/OGG/Vorbis/MP3 into finite stereo `f64` planar audio at `target_sr`.
pub fn read_audio(path: &Path, target_sr: u32) -> Result<StereoBuffer, DspError> {
    if target_sr == 0 {
        return Err(DspError::Message("target_sr must be > 0".into()));
    }
    let mut format = open_format(path)?;
    let track = format
        .default_track(TrackType::Audio)
        .ok_or_else(|| DspError::Message(format!("No audio track in {}", path.display())))?;
    let track_id = track.id;
    let audio_params = match &track.codec_params {
        Some(CodecParameters::Audio(p)) => p.clone(),
        _ => {
            return Err(DspError::Message(format!(
                "Missing audio codec parameters in {}",
                path.display()
            )));
        }
    };
    let src_sr = audio_params
        .sample_rate
        .ok_or_else(|| DspError::Message(format!("Unknown sample rate in {}", path.display())))?;
    let est_frames = track.num_frames.unwrap_or(0) as usize;

    let mut decoder = symphonia::default::get_codecs()
        .make_audio_decoder(&audio_params, &AudioDecoderOptions::default())
        .map_err(|e| DspError::Message(format!("Decoder init failed {}: {e}", path.display())))?;

    let mut left = Vec::with_capacity(est_frames);
    let mut right = Vec::with_capacity(est_frames);
    let mut planes: Vec<Vec<f64>> = Vec::new();

    while let Some(packet) = format
        .next_packet()
        .map_err(|e| DspError::Message(format!("Packet read error {}: {e}", path.display())))?
    {
        if packet.track_id != track_id {
            continue;
        }
        let decoded = match decoder.decode(&packet) {
            Ok(d) => d,
            Err(SymphoniaError::DecodeError(_)) => continue,
            Err(e) => {
                return Err(DspError::Message(format!(
                    "Decode error {}: {e}",
                    path.display()
                )));
            }
        };
        let ch = decoded.spec().channels().count();
        if ch != 1 && ch != 2 {
            return Err(DspError::Message(format!(
                "Expected mono/stereo audio in {}, got {ch} channels",
                path.display()
            )));
        }
        let n_frames = decoded.frames();
        if n_frames == 0 {
            continue;
        }
        decoded.copy_to_vecs_planar(&mut planes);
        if ch == 1 {
            left.extend_from_slice(&planes[0][..n_frames]);
            right.extend_from_slice(&planes[0][..n_frames]);
        } else {
            left.extend_from_slice(&planes[0][..n_frames]);
            right.extend_from_slice(&planes[1][..n_frames]);
        }
    }

    if left.is_empty() {
        return Err(DspError::Message(format!(
            "Audio file {} decoded to 0 frames",
            path.display()
        )));
    }
    if !left.iter().all(|v| v.is_finite()) || !right.iter().all(|v| v.is_finite()) {
        return Err(DspError::Message(format!(
            "Non-finite audio sample in {}",
            path.display()
        )));
    }

    if src_sr == target_sr {
        return Ok(StereoBuffer::from_vecs(left, right, target_sr));
    }

    resample_stereo(&left, &right, src_sr, target_sr)
}

/// High-quality `f64` synchronous FFT resampling from `src_sr` to `target_sr`.
pub fn resample_stereo(
    left: &[f64],
    right: &[f64],
    src_sr: u32,
    target_sr: u32,
) -> Result<StereoBuffer, DspError> {
    let in_len = left.len().min(right.len());
    if in_len == 0 {
        return Ok(StereoBuffer::zeros(0, target_sr));
    }
    if src_sr == target_sr {
        return Ok(StereoBuffer::from_vecs(
            left[..in_len].to_vec(),
            right[..in_len].to_vec(),
            target_sr,
        ));
    }

    let chunk_size = 1024usize;
    let mut resampler = Fft::<f64>::new(
        src_sr as usize,
        target_sr as usize,
        chunk_size,
        2,
        FixedSync::Input,
    )
    .map_err(|e| {
        DspError::Message(format!(
            "Resampler init failed ({src_sr}->{target_sr}): {e}"
        ))
    })?;

    let delay = resampler.output_delay();
    let expected_out = (((in_len as f64) * (target_sr as f64)) / (src_sr as f64))
        .round()
        .max(1.0) as usize;

    let mut out_l = Vec::with_capacity(expected_out + delay + chunk_size * 2);
    let mut out_r = Vec::with_capacity(expected_out + delay + chunk_size * 2);

    let max_in = resampler.input_frames_max();
    let max_out = resampler.output_frames_max();
    let mut in_buf = vec![vec![0.0_f64; max_in]; 2];
    let mut out_buf = vec![vec![0.0_f64; max_out]; 2];

    let mut pos = 0usize;
    while pos < in_len {
        let needed = resampler.input_frames_next();
        let avail = (in_len - pos).min(needed);
        in_buf[0][..avail].copy_from_slice(&left[pos..pos + avail]);
        in_buf[1][..avail].copy_from_slice(&right[pos..pos + avail]);
        if avail < needed {
            in_buf[0][avail..needed].fill(0.0);
            in_buf[1][avail..needed].fill(0.0);
        }
        let in_adapter = SequentialSliceOfVecs::new(&in_buf, 2, needed)
            .map_err(|e| DspError::Message(format!("Resampler input adapter: {e}")))?;
        let out_cap = resampler.output_frames_next();
        let mut out_adapter = SequentialSliceOfVecs::new_mut(&mut out_buf, 2, out_cap)
            .map_err(|e| DspError::Message(format!("Resampler output adapter: {e}")))?;
        let indexing = if avail < needed {
            Some(Indexing {
                partial_len: Some(avail),
                ..Default::default()
            })
        } else {
            None
        };
        let (_, written) = resampler
            .process_into_buffer(&in_adapter, &mut out_adapter, indexing.as_ref())
            .map_err(|e| DspError::Message(format!("Resampler process error: {e}")))?;
        out_l.extend_from_slice(&out_buf[0][..written]);
        out_r.extend_from_slice(&out_buf[1][..written]);
        pos += avail;
    }

    // Flush resampler delay until we have at least delay + expected_out samples
    in_buf[0].fill(0.0);
    in_buf[1].fill(0.0);
    while out_l.len() < delay + expected_out {
        let needed = resampler.input_frames_next();
        let out_cap = resampler.output_frames_next();
        let in_adapter = SequentialSliceOfVecs::new(&in_buf, 2, needed)
            .map_err(|e| DspError::Message(format!("Resampler flush input: {e}")))?;
        let mut out_adapter = SequentialSliceOfVecs::new_mut(&mut out_buf, 2, out_cap)
            .map_err(|e| DspError::Message(format!("Resampler flush output: {e}")))?;
        let indexing = Indexing {
            partial_len: Some(0),
            ..Default::default()
        };
        let (_, written) = resampler
            .process_into_buffer(&in_adapter, &mut out_adapter, Some(&indexing))
            .map_err(|e| DspError::Message(format!("Resampler flush error: {e}")))?;
        if written == 0 {
            break;
        }
        out_l.extend_from_slice(&out_buf[0][..written]);
        out_r.extend_from_slice(&out_buf[1][..written]);
    }

    let start = delay.min(out_l.len());
    let end = (start + expected_out).min(out_l.len());
    Ok(StereoBuffer::from_vecs(
        out_l[start..end].to_vec(),
        out_r[start..end].to_vec(),
        target_sr,
    ))
}

/// Writes 24-bit integer stereo WAV with optional deterministic seeded TPDF dither.
pub fn write_wav_pcm24(
    path: &Path,
    buf: &StereoBuffer,
    dither: DitherMode,
) -> Result<(), DspError> {
    if !buf.is_all_finite() {
        return Err(DspError::Message(
            "Cannot write non-finite audio to WAV".into(),
        ));
    }
    let spec = WavSpec {
        channels: 2,
        sample_rate: buf.sample_rate,
        bits_per_sample: 24,
        sample_format: SampleFormat::Int,
    };
    let mut writer = WavWriter::create(path, spec)
        .map_err(|e| DspError::Message(format!("Failed to create WAV {}: {e}", path.display())))?;

    const SCALE: f64 = 8_388_608.0; // 2^23
    const INV_SCALE: f64 = 1.0 / SCALE;
    const MIN_I24: f64 = -8_388_608.0;
    const MAX_I24: f64 = 8_388_607.0;

    let mut rng = ChaCha8Rng::seed_from_u64(TPDF_DITHER_SEED);
    for i in 0..buf.len() {
        for s in [buf.left[i], buf.right[i]] {
            let v = match dither {
                DitherMode::Tpdf => {
                    let u1: f64 = rng.random();
                    let u2: f64 = rng.random();
                    s + (u1 - u2) * INV_SCALE
                }
                DitherMode::None => s,
            };
            let q = (v * SCALE).round().clamp(MIN_I24, MAX_I24) as i32;
            writer
                .write_sample(q)
                .map_err(|e| DspError::Message(format!("WAV write error: {e}")))?;
        }
    }
    writer
        .finalize()
        .map_err(|e| DspError::Message(format!("WAV finalize error: {e}")))?;
    Ok(())
}

/// Writes 32-bit IEEE float stereo WAV.
pub fn write_wav_f32(path: &Path, buf: &StereoBuffer) -> Result<(), DspError> {
    if !buf.is_all_finite() {
        return Err(DspError::Message(
            "Cannot write non-finite audio to WAV".into(),
        ));
    }
    let spec = WavSpec {
        channels: 2,
        sample_rate: buf.sample_rate,
        bits_per_sample: 32,
        sample_format: SampleFormat::Float,
    };
    let mut writer = WavWriter::create(path, spec)
        .map_err(|e| DspError::Message(format!("Failed to create WAV {}: {e}", path.display())))?;
    for i in 0..buf.len() {
        writer
            .write_sample(buf.left[i] as f32)
            .map_err(|e| DspError::Message(format!("WAV write error: {e}")))?;
        writer
            .write_sample(buf.right[i] as f32)
            .map_err(|e| DspError::Message(format!("WAV write error: {e}")))?;
    }
    writer
        .finalize()
        .map_err(|e| DspError::Message(format!("WAV finalize error: {e}")))?;
    Ok(())
}
