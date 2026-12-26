//! Listening notes and cross-field constraints not represented by serde defaults.
//! Numeric hints mirror stemdesk-schema validation. 'check' is authoritative.
use serde_json::{Value, json};

pub fn bounds(kind: &str, name: &str, k: &str) -> &'static str {
    match (kind, name, k) {
        ("fx", _, "wet") => "0..1",
        ("fx", "sweep", "hz") => "40..20500 Hz",
        ("fx", "sweep", "q") => "0.4..5",
        ("fx", "dc_block", "hz") => "2..120 Hz",
        ("fx", "gain", "db") => "-120..36 dB",
        ("fx", "limit", "lookahead_ms") => "0.5..20 ms",
        ("fx", "limit", "release_ms") => "5..2000 ms",
        ("fx", "limit", "ceiling_dbtp") => "-24..0 dBTP",
        ("fx", "room", "seconds") => "0.08..15 s",
        ("fx", "room", "lp_hz") => "hp_hz+50..22000 Hz",
        ("fx", "room", "pre_delay_ms") => "0..250 ms",
        ("fx", "room", "width") => "0..2",
        ("fx", "delay", "beats") => "0.01..64 beats",
        ("fx", "delay", "ms") => "0.5..max_delay_ms ms",
        ("fx", "delay", "feedback") => "0..0.98",
        ("fx", "delay", "max_delay_ms") => "10..20000 ms",
        ("fx", "delay", "mod_rate_hz") => "0..20 Hz",
        ("fx", "delay", "mod_depth_ms") => "0..25 ms",
        ("fx", "compress" | "duck", "attack") => "0.1..1000 ms",
        ("fx", "compress" | "duck", "release") => "0.1..5000 ms",
        ("fx", "compress" | "duck", "ratio") => "1..100",
        ("fx", "compress" | "duck", "threshold") => "-100..12 dB",
        ("fx", "compress" | "duck", "depth") => "0..96 dB",
        ("fx", "compress" | "duck", "knee") => "0..24 dB",
        ("fx", _, "lookahead_ms") => "0..20 ms",
        ("fx", _, "sc_hp_hz" | "hp_hz") => "10..5000 Hz",
        ("fx", _, "low" | "high" | "amount") => "0..3",
        ("node", "adsr", "attack_ms") => "0..10000 ms",
        ("node", "adsr", "decay_ms" | "release_ms") => "0.1..10000 ms",
        ("node", "adsr", "curve") => "0.1..10",
        ("node", "pitch", "semitones" | "mod_semitones") => "-120..120 st",
        ("node", "pitch", "cents") => "-1200..1200 ct",
        ("node", "osc", "detune_cents") => "0..200 ct",
        ("node", "osc", "voices") => "1..16",
        ("node", "osc", "spread") => "0..1",
        ("node", "fm_osc", "index") => "0..64",
        ("node", "fm_osc", "ratio") => "0.01..32",
        ("node", "fm_osc", "warp") => "-16..16",
        ("node", "fm_osc", "drive") => "0.01..24",
        ("node", "comb", "feedback") => "-0.98..0.98",
        ("node", "comb", "delay_ms") => "0.05..max_delay_ms ms",
        ("node", "comb", "max_delay_ms") => "1..500 ms",
        ("node", "comb", "depth") => "-2..2",
        ("node", "comb", "stereo_detune") => "-0.5..0.5",
        ("node", _, "amount" | "width") => "0..4",
        ("node", _, "freq") => "0.01..24000 Hz",
        (_, "stack" | "StackSpec", "attack") => "0.1..5000 ms",
        (_, "stack" | "StackSpec", "decay") => "1..10000 ms",
        (_, "stack" | "StackSpec", "release") => "0.1..10000 ms",
        (_, "stack" | "StackSpec", "drift") => "0..100 ct",
        (_, "stack" | "StackSpec", "bend") => "-1200..1200 ct",
        (_, "stack" | "StackSpec", "glide") => "0..500 ms",
        (_, "stack" | "StackSpec", "spread") => "0..3",
        (_, "modular" | "ModularSpec", "max_voices") => "1..32",
        (_, "modular" | "ModularSpec", "glide_ms") => "0..2000 ms",
        (_, "multiband_drive" | "split_drive", "drive") => "0.05..32 linear",
        (_, "multiband_drive" | "split_drive", "gain") => "0..8 linear",
        (_, "multiband_drive" | "split_drive", "high_hz") => "low_hz+10..20000 Hz",
        (_, "multiband_drive" | "split_drive" | "width", "low_hz") => "20..10000 Hz",
        (_, "saturate", "drive" | "drive_db") | ("fx", _, "makeup_db" | "drive_db") => "-24..36 dB",
        (_, "saturate", "trim" | "trim_db") => "-96..24 dB",
        (_, _, "oversample") => "1|2|4",
        (_, _, "slope_db") => "12|24|36|48 dB/oct",
        (_, _, "sustain") => "0..1",
        ("node" | "fx", _, "hz") => "10..22000 Hz",
        ("node" | "fx", _, "q") => "0.05..30",
        ("node" | "fx", _, "db") => "-96..36 dB",
        ("node" | "fx", _, "damping_hz") => "200..22000 Hz",
        _ => "",
    }
}

pub fn tip(kind: &str, name: &str) -> &'static str {
    match (kind, name) {
        (_, "stack") => {
            "voices [cents,linear gain,pan] per layer. harmonics starts at fundamental. Add notes on the track."
        }
        (_, "modular") => {
            "Connect nodes by ID. Route an oscillator through math mul with an ADSR. See examples neuro-bass."
        }
        (_, "file") => {
            "Use tracks.ID.file for a single file. These fields describe placed audio in tracks.ID.clips[]."
        }
        (_, "sampler") => "Map local files to note keys. See describe SamplerZoneSpec.",
        (_, "compress") => {
            "Above threshold, ratio sets compression and depth caps reduction. Start at 2:1 for a bus. Use makeup_db to match loudness."
        }
        (_, "duck") => {
            "Choose exactly one of key (dry source ID) or sidechain. Short attack clears space for a kick. See examples sidechain."
        }
        (_, "limit") => {
            "Raise drive_db into the ceiling. Check report DIR --track master and true peak after rendering."
        }
        (_, "room") => {
            "fdn gives a diffuse feedback tail. conv uses an impulse response (seeded or ir_file). Use wet=1 on returns. Format 1 used conv."
        }
        (_, "delay") => {
            "ms overrides beat sync. Raise feedback for longer repeats. Set wet=1 on sends."
        }
        (_, "saturate") => {
            "Add harmonics before trimming level. Try fold for metallic overtones or tanh for softer edges."
        }
        (_, "fm_osc") => {
            "ratio sets modulator tuning. Automate index for changing brightness, then tame peaks."
        }
        (_, "comb") => {
            "Short modulated delays create metallic notches. Keep feedback small while sweeping."
        }
        (_, "osc") => {
            "Connect freq to a pitch node to follow MIDI. Detune multiple voices for width."
        }
        (_, "clap") => {
            "Inspect trusted installed plugins with desk plugin list and desk plugin inspect ID --filter TEXT."
        }
        (_, "width") => "Start at unity. Check sub_mono_safe after widening.",
        _ => "",
    }
}

pub fn example(kind: &str, name: &str) -> Option<Value> {
    Some(match (kind, name) {
        ("instrument", "stack") => json!({"voices":[[0,0.2,0]],"harmonics":[1,0.4]}),
        ("instrument", "file") => json!({"file":"audio.wav","start_beat":0}),
        ("instrument", "sampler") => json!({"zones":[{"key":36,"file":"kick.wav"}]}),
        ("instrument", "modular") => {
            json!({"nodes":{"p":{"type":"pitch"},"o":{"type":"osc","freq":"p","wave":"sine"}},"output":"o"})
        }
        ("node", "osc") => json!({"type":"osc","freq":220,"wave":"sine"}),
        ("node", "fm_osc") => json!({"type":"fm_osc","freq":110,"index":[[0,0.4],[2,2.5]]}),
        ("fx", "compress") => {
            json!({"type":name,"id":"glue","threshold":-16,"attack":18,"ratio":2})
        }
        ("fx", "duck") => json!({"type":name,"key":"Kick","depth":6}),
        ("fx", "room") => json!({"type":name,"seconds":0.6,"wet":1}),
        (
            "fx",
            "hp" | "lp" | "bp" | "sweep" | "bell" | "low_shelf" | "high_shelf" | "notch"
            | "allpass" | "image",
        ) => json!({"type":name,"hz":320}),
        ("fx", "eq" | "clap") => return None,
        ("fx", _) => json!({"type":name}),
        _ => return None,
    })
}
