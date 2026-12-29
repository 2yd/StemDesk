use stemdesk_schema::{
    AudioSource, BlockNoteEvent, CanonicalDrumRack, CanonicalDrumRackPad, NoteEventKind,
    ProcessContext, StereoBlockMut, StereoBuffer, db_to_amp,
};

use crate::DspError;
use crate::dsp_core::StereoIntDelay;
use crate::inst::modular::ModularSource;

struct CompiledDrumPad {
    spec: CanonicalDrumRackPad,
    source: ModularSource,
    pdc_delay_len: usize,
    pdc_delay: StereoIntDelay,
    gain_lin: f64,
    pan_l: f64,
    pan_r: f64,
    choking: bool,
    choke_gain: f64,
    choke_step: f64,
    active_tail_frames: usize,
    events_buf: Vec<BlockNoteEvent>,
    render_buf: StereoBuffer,
}

impl CompiledDrumPad {
    #[inline]
    fn map_key(&self, key: u8) -> u8 {
        ((key as i16) + (self.spec.root_key as i16 - self.spec.key_lo as i16)).clamp(0, 127) as u8
    }
}

pub struct DrumRackSource {
    pads: Vec<CompiledDrumPad>,
    matched_pads: Vec<usize>,
    total_latency: usize,
    sr: u32,
    max_block_size: usize,
}

impl DrumRackSource {
    pub fn new(spec: &CanonicalDrumRack, sr: u32, max_block_size: usize) -> Result<Self, DspError> {
        let mbs = max_block_size.max(1);
        let mut sources = Vec::with_capacity(spec.pads.len());
        let mut total_latency = 0usize;
        for pad in &spec.pads {
            let src = ModularSource::new(pad.modular.clone(), sr, mbs)?;
            total_latency = total_latency.max(src.latency_samples());
            sources.push(src);
        }

        let pads = spec
            .pads
            .iter()
            .zip(sources)
            .map(|(p, src)| {
                let pdc_delay_len = total_latency.saturating_sub(src.latency_samples());
                let pan = p.pan.clamp(-1.0, 1.0);
                CompiledDrumPad {
                    spec: p.clone(),
                    source: src,
                    pdc_delay_len,
                    pdc_delay: StereoIntDelay::new(pdc_delay_len),
                    gain_lin: db_to_amp(p.gain_db),
                    pan_l: (1.0 - pan).max(0.0).sqrt(),
                    pan_r: (1.0 + pan).max(0.0).sqrt(),
                    choking: false,
                    choke_gain: 1.0,
                    choke_step: 0.0,
                    active_tail_frames: 0,
                    events_buf: Vec::with_capacity(8),
                    render_buf: StereoBuffer::zeros(mbs, sr),
                }
            })
            .collect();

        Ok(Self {
            pads,
            matched_pads: Vec::with_capacity(4),
            total_latency,
            sr,
            max_block_size: mbs,
        })
    }
}

impl AudioSource for DrumRackSource {
    fn reset(&mut self, sample_rate: u32, max_block_size: usize) {
        self.sr = sample_rate;
        self.max_block_size = max_block_size.max(1);
        self.total_latency = 0;
        for pad in &mut self.pads {
            pad.source.reset(sample_rate, self.max_block_size);
            self.total_latency = self.total_latency.max(pad.source.latency_samples());
        }
        for pad in &mut self.pads {
            pad.pdc_delay_len = self
                .total_latency
                .saturating_sub(pad.source.latency_samples());
            pad.pdc_delay = StereoIntDelay::new(pad.pdc_delay_len);
            pad.choking = false;
            pad.choke_gain = 1.0;
            pad.choke_step = 0.0;
            pad.active_tail_frames = 0;
            pad.events_buf.clear();
            pad.render_buf = StereoBuffer::zeros(self.max_block_size, sample_rate);
        }
    }

    fn latency_samples(&self) -> usize {
        self.total_latency
    }

    fn render_block(
        &mut self,
        out: &mut StereoBlockMut<'_>,
        events: &[BlockNoteEvent],
        ctx: &ProcessContext<'_>,
    ) {
        out.fill_zero();
        let n = ctx.block_len;
        if n == 0 || self.pads.is_empty() {
            return;
        }
        let sr_f = ctx.sample_rate as f64;
        let mut cursor = 0usize;
        let mut ev_idx = 0usize;

        while cursor < n {
            for pad in &mut self.pads {
                pad.events_buf.clear();
            }

            while ev_idx < events.len() && (events[ev_idx].sample_offset as usize) <= cursor {
                match &events[ev_idx].kind {
                    NoteEventKind::NoteOn {
                        key,
                        velocity,
                        channel,
                        duration_frames,
                        pitch_offset_cents,
                        pan,
                        slide,
                        bend,
                    } => {
                        let key = *key;
                        let velocity = *velocity;
                        let channel = *channel;
                        let duration_frames = *duration_frames;
                        let pitch_offset_cents = *pitch_offset_cents;
                        let pan = *pan;
                        let slide = *slide;
                        self.matched_pads.clear();
                        for (pi, pad) in self.pads.iter().enumerate() {
                            if key >= pad.spec.key_lo
                                && key <= pad.spec.key_hi
                                && velocity >= pad.spec.vel_lo
                                && velocity <= pad.spec.vel_hi
                            {
                                self.matched_pads.push(pi);
                            }
                        }

                        // Pass 1: trigger smooth cross-pad choke fade on other pads in same group
                        for m_idx in 0..self.matched_pads.len() {
                            let pi = self.matched_pads[m_idx];
                            if self.pads[pi].spec.choke_group.is_some() {
                                for oj in 0..self.pads.len() {
                                    if oj != pi
                                        && self.pads[oj].spec.choke_group
                                            == self.pads[pi].spec.choke_group
                                        && (self.pads[oj].source.has_active_voices()
                                            || self.pads[oj].active_tail_frames > 0)
                                    {
                                        let other = &mut self.pads[oj];
                                        other.choking = true;
                                        other.choke_step = 1.0
                                            / ((other.spec.choke_fade_ms * 0.001 * sr_f).max(4.0));
                                    }
                                }
                            }
                        }

                        // Pass 2: wake triggered pads and enqueue NoteOn at slice offset 0
                        for m_idx in 0..self.matched_pads.len() {
                            let pi = self.matched_pads[m_idx];
                            let pad = &mut self.pads[pi];
                            pad.choking = false;
                            pad.choke_gain = 1.0;
                            pad.choke_step = 0.0;
                            let mapped_key = pad.map_key(key);
                            pad.events_buf.push(BlockNoteEvent {
                                sample_offset: 0,
                                kind: NoteEventKind::NoteOn {
                                    key: mapped_key,
                                    velocity,
                                    channel,
                                    duration_frames,
                                    pitch_offset_cents,
                                    pan,
                                    slide,
                                    bend: bend.clone(),
                                },
                            });
                        }
                    }
                    NoteEventKind::NoteOff { key, channel } => {
                        let key = *key;
                        let channel = *channel;
                        for pad in &mut self.pads {
                            if key >= pad.spec.key_lo && key <= pad.spec.key_hi {
                                let mapped_key = pad.map_key(key);
                                pad.events_buf.push(BlockNoteEvent {
                                    sample_offset: 0,
                                    kind: NoteEventKind::NoteOff {
                                        key: mapped_key,
                                        channel,
                                    },
                                });
                            }
                        }
                    }
                }
                ev_idx += 1;
            }

            let next_ev = if ev_idx < events.len() {
                (events[ev_idx].sample_offset as usize).min(n)
            } else {
                n
            };
            let slice_len = next_ev.saturating_sub(cursor);
            if slice_len == 0 {
                break;
            }

            let sub_ctx = ProcessContext {
                sample_rate: ctx.sample_rate,
                musical_start_frame: ctx.musical_start_frame + cursor as i64,
                block_len: slice_len,
                tempo_map: ctx.tempo_map,
                sidechain: None,
            };

            for pad in &mut self.pads {
                if pad.events_buf.is_empty()
                    && !pad.source.has_active_voices()
                    && pad.active_tail_frames == 0
                {
                    continue;
                }
                if pad.render_buf.len() < slice_len {
                    pad.render_buf = StereoBuffer::zeros(slice_len, ctx.sample_rate);
                }
                let mut pad_slice = pad.render_buf.slice_mut(0, slice_len);
                pad.source
                    .render_block(&mut pad_slice, &pad.events_buf, &sub_ctx);

                if pad.source.has_active_voices() {
                    pad.active_tail_frames = pad.pdc_delay_len;
                } else {
                    pad.active_tail_frames = pad.active_tail_frames.saturating_sub(slice_len);
                }

                let gl = pad.gain_lin * pad.pan_l;
                let gr = pad.gain_lin * pad.pan_r;
                for i in 0..slice_len {
                    let (dl, dr) = pad
                        .pdc_delay
                        .push_pop(pad.render_buf.left[i], pad.render_buf.right[i]);
                    let cg = if pad.choking {
                        let cur = pad.choke_gain;
                        pad.choke_gain = (pad.choke_gain - pad.choke_step).max(0.0);
                        cur
                    } else {
                        pad.choke_gain
                    };
                    out.left[cursor + i] += dl * gl * cg;
                    out.right[cursor + i] += dr * gr * cg;
                }

                if pad.choking && pad.choke_gain <= 0.0 {
                    pad.source.silence();
                    pad.pdc_delay.reset();
                    pad.active_tail_frames = 0;
                    pad.choking = false;
                }
            }

            cursor = next_ev;
        }
    }
}
