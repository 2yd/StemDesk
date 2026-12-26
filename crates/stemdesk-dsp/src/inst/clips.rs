use std::sync::Arc;

use stemdesk_schema::{
    AudioSource, BlockNoteEvent, CanonicalAudioClip, ProcessContext, StereoBlockMut, StereoBuffer,
    db_to_amp,
};

struct PreparedClip {
    buf: Arc<StereoBuffer>,
    start_beat: f64,
    offset_sec: f64,
    length_beats: Option<f64>,
    length_sec: Option<f64>,
    gain_lin: f64,
    fade_in_ms: f64,
    fade_out_ms: f64,
    pitch_semitones: f64,
    pitch_ratio: f64,
    reverse: bool,
}

pub struct AudioClipSource {
    clips: Vec<PreparedClip>,
    sr: u32,
}

impl AudioClipSource {
    pub fn new(specs: &[CanonicalAudioClip], buffers: Vec<Arc<StereoBuffer>>, sr: u32) -> Self {
        let clips = specs
            .iter()
            .zip(buffers)
            .map(|(c, buf)| PreparedClip {
                buf,
                start_beat: c.start_beat,
                offset_sec: c.offset_sec.max(0.0),
                length_beats: c.length_beats,
                length_sec: c.length_sec,
                gain_lin: db_to_amp(c.gain_db),
                fade_in_ms: c.fade_in_ms.max(0.0),
                fade_out_ms: c.fade_out_ms.max(0.0),
                pitch_semitones: c.pitch_semitones,
                pitch_ratio: 2.0_f64.powf(c.pitch_semitones / 12.0),
                reverse: c.reverse,
            })
            .collect();
        Self { clips, sr }
    }
}

#[inline]
fn cubic_read(data: &[f64], pos: f64) -> f64 {
    let n = data.len();
    if n == 0 || pos < 0.0 || pos >= (n as f64) {
        return 0.0;
    }
    let i0 = pos.floor() as usize;
    let frac = pos - (i0 as f64);
    let get = |idx: isize| -> f64 {
        if idx < 0 || (idx as usize) >= n {
            0.0
        } else {
            data[idx as usize]
        }
    };
    let ym1 = get(i0 as isize - 1);
    let y0 = get(i0 as isize);
    let y1 = get(i0 as isize + 1);
    let y2 = get(i0 as isize + 2);
    let c0 = y0;
    let c1 = 0.5 * (y1 - ym1);
    let c2 = ym1 - 2.5 * y0 + 2.0 * y1 - 0.5 * y2;
    let c3 = 0.5 * (y2 - ym1) + 1.5 * (y0 - y1);
    ((c3 * frac + c2) * frac + c1) * frac + c0
}

impl AudioSource for AudioClipSource {
    fn reset(&mut self, sample_rate: u32, _max_block_size: usize) {
        self.sr = sample_rate;
    }

    fn render_block(
        &mut self,
        out: &mut StereoBlockMut<'_>,
        _events: &[BlockNoteEvent],
        ctx: &ProcessContext<'_>,
    ) {
        out.fill_zero();
        let n = ctx.block_len;
        if n == 0 {
            return;
        }
        let sr = ctx.sample_rate;
        let sr_f = sr as f64;
        let blk_start = ctx.musical_start_frame;
        let blk_end = blk_start + n as i64;

        for clip in &self.clips {
            let src_len = clip.buf.len();
            if src_len == 0 {
                continue;
            }
            let clip_start = ctx.tempo_map.beat_to_frame(clip.start_beat, sr) as i64;
            let src_offset_frames = (clip.offset_sec * sr_f).round().max(0.0) as usize;
            if src_offset_frames >= src_len {
                continue;
            }
            let avail_src = src_len - src_offset_frames;
            let max_out_len = ((avail_src as f64) / clip.pitch_ratio).floor().max(0.0) as u64;

            let req_out_len = if let Some(lb) = clip.length_beats {
                let end_f = ctx.tempo_map.beat_to_frame(clip.start_beat + lb, sr);
                end_f.saturating_sub(clip_start as u64)
            } else if let Some(ls) = clip.length_sec {
                (ls * sr_f).round().max(0.0) as u64
            } else {
                max_out_len
            };
            let out_len = req_out_len.min(max_out_len);
            if out_len == 0 {
                continue;
            }
            let clip_end = clip_start + out_len as i64;
            if clip_end <= blk_start || clip_start >= blk_end {
                continue;
            }

            let fade_in = ((clip.fade_in_ms * sr_f) / 1000.0).round() as u64;
            let fade_out = ((clip.fade_out_ms * sr_f) / 1000.0).round() as u64;
            let unity_pitch = clip.pitch_semitones.abs() < 1e-9;
            let rev_end = (src_offset_frames
                + ((out_len as f64 * clip.pitch_ratio).round() as usize))
                .min(src_len);

            let overlap_start = blk_start.max(clip_start);
            let overlap_end = blk_end.min(clip_end);

            for global_f in overlap_start..overlap_end {
                let i = (global_f - blk_start) as usize;
                let local = (global_f - clip_start) as u64;

                let mut env = clip.gain_lin;
                if fade_in > 0 && local < fade_in {
                    env *= (local as f64) / (fade_in as f64);
                }
                let rem = out_len.saturating_sub(1 + local);
                if fade_out > 0 && rem < fade_out {
                    env *= (rem as f64) / (fade_out as f64);
                }

                let (sl, sr_s) = if unity_pitch {
                    let src_idx = if clip.reverse {
                        rev_end.saturating_sub(1 + local as usize)
                    } else {
                        src_offset_frames + local as usize
                    };
                    if src_idx < src_len {
                        (clip.buf.left[src_idx], clip.buf.right[src_idx])
                    } else {
                        (0.0, 0.0)
                    }
                } else {
                    let pos = if clip.reverse {
                        ((rev_end.saturating_sub(1)) as f64) - (local as f64) * clip.pitch_ratio
                    } else {
                        (src_offset_frames as f64) + (local as f64) * clip.pitch_ratio
                    };
                    (
                        cubic_read(&clip.buf.left, pos),
                        cubic_read(&clip.buf.right, pos),
                    )
                };

                out.left[i] += sl * env;
                out.right[i] += sr_s * env;
            }
        }
    }
}
