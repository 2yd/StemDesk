use std::collections::{HashMap, VecDeque};
use std::fs;
use std::path::Path;

use midly::{MidiMessage, Smf, Timing, TrackEventKind};
use stemdesk_schema::RawMidiNote;

use crate::DspError;

/// Parses beat-based Standard MIDI File (`.mid`) into sorted `RawMidiNote`s
/// using per-(channel, key) FIFO matching identical to the Python baseline.
pub fn read_midi_notes(
    path: &Path,
    track_index: Option<usize>,
) -> Result<Vec<RawMidiNote>, DspError> {
    let bytes = fs::read(path)?;
    let smf = Smf::parse(&bytes)
        .map_err(|e| DspError::Message(format!("Invalid MIDI file {}: {e}", path.display())))?;

    let tpb = match smf.header.timing {
        Timing::Metrical(t) => t.as_int() as f64,
        Timing::Timecode(_, _) => {
            return Err(DspError::Message(format!(
                "Expected beat-based metrical MIDI timing in {}",
                path.display()
            )));
        }
    };
    if tpb <= 0.0 {
        return Err(DspError::Message("Invalid ticks_per_beat in MIDI".into()));
    }

    if let Some(idx) = track_index
        && idx >= smf.tracks.len()
    {
        return Err(DspError::Message(format!(
            "midi_track {idx} out of range ({} tracks in {})",
            smf.tracks.len(),
            path.display()
        )));
    }

    let mut notes = Vec::new();
    for (ti, track) in smf.tracks.iter().enumerate() {
        if let Some(target) = track_index
            && ti != target
        {
            continue;
        }
        let mut tick: u64 = 0;
        let mut held: HashMap<(u8, u8), VecDeque<(u64, u8)>> = HashMap::new();

        for ev in track {
            tick += u64::from(ev.delta.as_int());
            if let TrackEventKind::Midi { channel, message } = ev.kind {
                let ch = channel.as_int();
                match message {
                    MidiMessage::NoteOn { key, vel } if vel.as_int() > 0 => {
                        held.entry((ch, key.as_int()))
                            .or_default()
                            .push_back((tick, vel.as_int()));
                    }
                    MidiMessage::NoteOff { key, .. } | MidiMessage::NoteOn { key, .. } => {
                        let k = key.as_int();
                        if let Some(q) = held.get_mut(&(ch, k))
                            && let Some((start_tick, vel)) = q.pop_front()
                            && tick > start_tick
                        {
                            notes.push(RawMidiNote {
                                beat: (start_tick as f64) / tpb,
                                duration_beats: ((tick - start_tick) as f64) / tpb,
                                key: k,
                                velocity: (vel as f64) / 127.0,
                                channel: ch,
                            });
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    notes.sort_by(|a, b| {
        a.beat
            .total_cmp(&b.beat)
            .then_with(|| a.duration_beats.total_cmp(&b.duration_beats))
            .then_with(|| a.key.cmp(&b.key))
            .then_with(|| a.channel.cmp(&b.channel))
    });
    Ok(notes)
}
