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
        ("fx", "bitcrush", "bits") => "1..24",
        ("fx", "bitcrush", "rate_hz") => "200..96000 Hz",
        ("fx", "ott", "bands") => "low/mid/high overrides, see OttBandSpec",
        ("node", "osc", "unison") => "super_saw/super_pulse only, see UnisonSpec",
        ("fx", "ott", "low_hz") => "30..4000 Hz",
        ("fx", "ott", "high_hz") => "low_hz+50..16000 Hz",
        ("fx", "ott", "depth") => "0..1",
        ("fx", "ott", "time") => "0.1..8",
        ("fx", "ott", "in_gain_db" | "out_gain_db" | "band_gains_db") => "-24..24 dB",
        ("fx", "ott", "upward_ratio") => "1..20",
        ("fx", "ott", "downward_ratio") => "1..50",
        ("fx", "ott", "max_up_db") => "0..30 dB",
        ("fx", "transient", "attack_db" | "sustain_db") => "-24..24 dB",
        ("fx", "transient", "speed") => "0.2..5",
        ("fx", "clipper", "ceiling_db") => "-36..0 dB",
        ("fx", "clipper", "drive_db") => "-12..36 dB",
        ("fx", "clipper", "knee_db") => "0..18 dB",
        ("fx", "clipper", "asymmetry") => "-0.5..0.5",
        ("fx", "clipper", "tone_hz") => "500..22000 Hz",
        ("fx", "chorus", "rate_hz") => "0.05..12 Hz",
        ("fx", "chorus", "depth_ms") => "0..20 ms",
        ("fx", "chorus", "delay_ms") => "1..40 ms",
        ("fx", "chorus", "feedback") => "-0.85..0.85",
        ("fx", "chorus", "hp_hz") => "20..12000 Hz",
        ("fx", "chorus", "lp_hz") => "500..22000 Hz",
        ("fx", "chorus", "width") => "0..2.5",
        ("fx", "phaser", "stages") => "2..12",
        ("fx", "phaser", "rate_hz") => "0.02..20 Hz",
        ("fx", "phaser", "min_hz") => "40..12000 Hz",
        ("fx", "phaser", "max_hz") => "min_hz+10..18000 Hz",
        ("fx", "phaser", "feedback") => "-0.92..0.92",
        ("fx", "phaser", "stereo_phase") => "0..1",
        ("fx", "diffuser", "stages") => "2..12",
        ("fx", "diffuser", "low_hz") => "20..4000 Hz",
        ("fx", "diffuser", "freq_hz") => "120..14000 Hz",
        ("fx", "diffuser", "spread") => "0..1",
        ("fx", "diffuser", "haas_ms") => "0..12 ms",
        ("fx", _, "lookahead_ms") => "0..20 ms",
        ("fx", _, "sc_hp_hz" | "hp_hz") => "10..5000 Hz",
        ("fx", _, "low" | "high" | "amount") => "0..3",
        ("node", "adsr", "attack_ms") => "0..10000 ms",
        ("node", "adsr", "decay_ms" | "release_ms") => "0.1..10000 ms",
        ("node", "adsr", "curve") => "0.1..10",
        ("node", "pitch", "semitones" | "mod_semitones") => "-120..120 st",
        ("node", "pitch", "cents") => "-1200..1200 ct",
        ("node", "osc", "pulse_width") => "0.05..0.95",
        ("node", "osc", "detune_cents") => "0..200 ct",
        ("node", "osc", "voices") => "1..16",
        ("node", "osc", "spread") => "0..1",
        ("node", "modal_bank", "freq") => "20..12000 Hz",
        ("node", "velocity", "curve") => "0.1..10",
        ("node", "key_track", "root_midi") => "0..127",
        (_, "DrumRackPadSpec", "choke_fade_ms") => "0.2..200 ms",
        (_, "DrumRackPadSpec", "gain_db") => "-120..36 dB",
        (_, "DrumRackPadSpec", "pan") => "-1..1",
        (_, "NoteBendPoint", "time") => "0..1e6 (strictly increasing)",
        (_, "NoteBendPoint", "cents") => "-4800..4800 ct",
        (_, "NoteBendPoint", "tension") => "0.25..16",
        (_, "RichNoteSpec", "beat") => "0..1e6",
        (_, "RichNoteSpec", "dur") => "1e-5..1e6",
        (_, "RichNoteSpec", "vel") => "1e-5..1",
        (_, "RichNoteSpec", "pitch_cents") => "-1200..1200 ct",
        (_, "RichNoteSpec", "pan") => "-1..1",
        (_, "RichNoteSpec", "probability") => "0..1",
        (_, "RichNoteSpec", "channel") => "0..15",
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
        ("fx", "eq" | "dynamic_eq", "oversample") => "1|2",
        ("fx", "parallel", "dry_db") => "-120..24 dB",
        ("fx", "parallel", "branches") => "1..16",
        ("fx", "multiband_split", "low_hz") => "20..10000 Hz",
        ("fx", "multiband_split", "high_hz") => "low_hz+20..20000 Hz",
        (_, "FxBranchSpec" | "MultibandSplitBand" | "MidSideChannelSpec", "gain") => "-120..24 dB",
        (_, "FxBranchSpec" | "MultibandSplitBand", "pan") => "-1..1",
        (_, "DynamicEqBandSpec", "hz" | "sc_hz") => "10..22000 Hz",
        (_, "DynamicEqBandSpec", "q") => "0.1..20",
        (_, "DynamicEqBandSpec", "sc_q") => "0.3..12",
        (_, "DynamicEqBandSpec", "gain_db" | "range_db") => "-24..24 dB",
        (_, "DynamicEqBandSpec", "threshold_db") => "-80..12 dB",
        (_, "DynamicEqBandSpec", "ratio") => "1..20",
        (_, "DynamicEqBandSpec", "knee_db") => "0..24 dB",
        (_, "DynamicEqBandSpec", "attack_ms") => "0.5..500 ms",
        (_, "DynamicEqBandSpec", "release_ms") => "5..2000 ms",
        (_, "MacroSpec", "value") => "0..1",
        (_, "MacroSpec", "bindings") => "1..32",
        (_, "MacroBindingSpec", "tension") => "0.25..16",
        (_, "multiband_drive" | "split_drive", "drive") => "0.05..32 linear",
        (_, "multiband_drive" | "split_drive", "gain") => "0..8 linear",
        (_, "multiband_drive" | "split_drive", "high_hz") => "low_hz+10..20000 Hz",
        (_, "multiband_drive" | "split_drive", "low_hz") => "20..10000 Hz",
        ("node", "width", "low_hz") => "20..4000 Hz",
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
            "voices [cents,linear gain,pan] per layer. harmonics starts at fundamental. Notes support per-note bend curves. ADS latch at note-on and release at note-off."
        }
        (_, "modular") => {
            "Connect nodes by ID. Supports slide_only per-note glide, per-note MPE bend curves (note.bend), and reusable project subgraphs. See examples neuro-bass."
        }
        (_, "drum_rack") => {
            "Multi-pad pure-synthesis drum kit with per-pad modular graphs, choke_group, per-note bend curves, and step-grid pad lanes. See describe DrumRackPadSpec."
        }
        (_, "file") => {
            "Use tracks.ID.file for a single file. These fields describe placed audio in tracks.ID.clips[]."
        }
        (_, "sampler") => {
            "Map local files to note keys with per-note bend curves. See describe SamplerZoneSpec."
        }
        (_, "RichNoteSpec") => {
            "Expressive note event supporting key names, pitch_cents, pan, probability, slide (with modular slide_only), and per-note bend curves."
        }
        (_, "NoteBendInput") => {
            "Compact [[seconds,cents],...] or {unit:'seconds'|'beats',points:[{time,cents,curve?,tension?}]} (1..=256 pts, cents -4800..4800)."
        }
        (_, "NoteBendDetailedSpec") => {
            "Per-note pitch bend curve relative to note onset (unit: seconds or beats, 1..=256 strictly increasing points)."
        }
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
        (_, "bitcrush") => {
            "Quantizes bit depth and holds samples at rate_hz for lo-fi/aliasing texture."
        }
        (_, "ott") => {
            "Three-band upward and downward compression. Override thresholds, ratios and timing in bands.low, bands.mid or bands.high."
        }
        (_, "transient") => "Shapes attack punch and sustain tail independently in dB.",
        (_, "clipper") => {
            "Oversampled soft/hard ceiling clipper with knee, asymmetry, and post-clip tone filter."
        }
        (_, "chorus") => "Stereo modulated delay ensemble with feedback and wet band-limiting.",
        (_, "phaser") => {
            "Multi-stage swept allpass notch filter with feedback and stereo LFO phase offset."
        }
        (_, "eq") => {
            "Multi-band parametric EQ. Set oversample=2 for Nyquist-decramped high frequencies (15-sample PDC)."
        }
        (_, "dynamic_eq") => {
            "1..8 band internal or sidechained dynamic EQ (cut when range_db<0, boost when >0). oversample=2 decramps highs. See describe DynamicEqBandSpec."
        }
        (_, "DynamicEqBandSpec") => {
            "One dynamic EQ band (bell|low_shelf|high_shelf). range_db<0 ducks above threshold_db; sc_hz/sc_q tune detector independently."
        }
        (_, "fx_chain") => {
            "Instantiates a reusable top-level fx_chains entry with param alias overrides. Splices flat at wet=1; PDC-aligned parallel wet when <1."
        }
        (_, "FxChainSpec") => {
            "Reusable FX chain definition under top-level fx_chains. Map param aliases to inner paths like 'sat.drive' or ['hp.hz','lp.hz']."
        }
        (_, "parallel") => {
            "Inline parallel FX rack (1..16 branches + optional dry_db) with automatic internal branch PDC alignment. Address branches by id or branch_N."
        }
        (_, "FxBranchSpec") => {
            "One branch inside a parallel FX container (gain, pan, mute, phase_invert, and serial fx list)."
        }
        (_, "multiband_split") => {
            "3-band LR4 crossover FX rack (low/mid/high) with internal branch PDC and phase-matched dry/wet blend."
        }
        (_, "mid_side") => {
            "Mid/Side FX container (M=0.5*(L+R), S=0.5*(L-R)) with independent mid/side chains and internal PDC alignment."
        }
        (_, "MacroSpec") => {
            "0..1 macro control on project, track, or bus mapped onto 1..32 modular/FX targets via linear|exp|log|s_curve. Edit macros.NAME.value."
        }
        (_, "MacroBindingSpec") => {
            "Binds a 0..1 macro to a target dot-path across [min, max] (min>max inverts)."
        }
        (_, "diffuser") => {
            "Static stereo allpass phase diffuser with LR4 low-band mono protection and optional Haas micro-delay."
        }
        (_, "fm_osc") => {
            "ratio sets modulator tuning. Automate index for changing brightness, then tame peaks."
        }
        (_, "comb") => {
            "Short modulated delays create metallic notches. Keep feedback small while sweeping."
        }
        (_, "adsr") => {
            "Attack, decay and sustain latch at trigger. Release latches at note-off. Times are in ms."
        }
        (_, "osc") => {
            "Connect freq to pitch. Automate detune_cents and spread on super_saw and super_pulse. Use odd voices for unison.center_db. See UnisonSpec."
        }
        (_, "modal_bank") => {
            "Parallel damped resonant modes excited by input (noise/impulse) for metallic or acoustic bodies."
        }
        (_, "velocity") => {
            "Maps note velocity (0..1) via curve into [min, max] for expressive per-note modulation."
        }
        (_, "key_track") => {
            "Outputs ((midi - root_midi) / 12) * scale + offset for note-dependent filter or timbre tracking."
        }
        (_, "subgraph") => {
            "Instantiates a reusable project-level subgraph from top-level subgraphs with $input and $param substitution."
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
        ("instrument", "drum_rack") => {
            json!({"pads":[{"name":"kick","key":"C1","modular":{"nodes":{"o":{"type":"osc","wave":"sine","freq":55}},"output":"o"}}]})
        }
        ("node", "osc") => {
            json!({"type":"osc","freq":220,"wave":"super_saw","voices":7,"unison":{"detune_curve":1.5,"center_db":2,"free_run":true}})
        }
        ("node", "fm_osc") => json!({"type":"fm_osc","freq":110,"index":[[0,0.4],[2,2.5]]}),
        ("node", "velocity") => json!({"type":"velocity","curve":1.2,"min":0.2,"max":1.0}),
        ("node", "key_track") => {
            json!({"type":"key_track","root_midi":60,"scale":1000,"offset":2000})
        }
        ("node", "modal_bank") => {
            json!({"type":"modal_bank","input":"nz","freq":220,"modes":[{"ratio":1.0,"decay_ms":45}]})
        }
        ("node", "subgraph") => {
            json!({"type":"subgraph","name":"my_voice","inputs":{"pitch_in":"p"},"params":{"cutoff":2400}})
        }
        ("fx", "compress") => {
            json!({"type":name,"id":"glue","threshold":-16,"attack":18,"ratio":2})
        }
        ("fx", "duck") => json!({"type":name,"key":"Kick","depth":6}),
        ("fx", "room") => json!({"type":name,"seconds":0.6,"wet":1}),
        ("fx", "bitcrush") => json!({"type":name,"bits":8,"rate_hz":12000}),
        ("fx", "ott") => {
            json!({"type":name,"depth":0.5,"bands":{"mid":{"up_threshold_db":-30,"attack_ms":12,"max_up_db":4}}})
        }
        ("fx", "transient") => json!({"type":name,"attack_db":3,"sustain_db":-2}),
        ("fx", "clipper") => json!({"type":name,"ceiling_db":-1,"drive_db":3}),
        ("fx", "chorus") => json!({"type":name,"rate_hz":0.8,"depth_ms":2.4,"wet":0.4}),
        ("fx", "phaser") => json!({"type":name,"stages":6,"rate_hz":0.5,"wet":0.5}),
        ("fx", "diffuser") => {
            json!({"type":name,"stages":6,"low_hz":180,"freq_hz":1200,"spread":0.65})
        }
        ("fx", "dynamic_eq") => {
            json!({"type":name,"bands":[{"hz":250,"q":1.8,"threshold_db":-20,"range_db":-6}]})
        }
        ("fx", "parallel") => {
            json!({"type":name,"dry_db":0,"branches":[{"id":"grit","gain":-9,"fx":[{"type":"saturate","drive":6}]}]})
        }
        ("fx", "multiband_split") => {
            json!({"type":name,"low_hz":165,"high_hz":2600,"mid":{"fx":[{"type":"saturate","drive":3}]}})
        }
        ("fx", "mid_side") => {
            json!({"type":name,"side":{"gain":2,"fx":[{"type":"hp","hz":180}]}})
        }
        (
            "fx",
            "hp" | "lp" | "bp" | "sweep" | "bell" | "low_shelf" | "high_shelf" | "notch"
            | "allpass" | "image",
        ) => json!({"type":name,"hz":320}),
        ("fx", "eq" | "clap" | "fx_chain") => return None,
        ("type", "FxChainSpec") => {
            json!({"params":{"drive":"sat.drive"},"fx":[{"id":"sat","type":"saturate","drive":4}]})
        }
        ("type", "DynamicEqBandSpec") => {
            json!({"mode":"bell","hz":250,"q":1.8,"threshold_db":-20,"range_db":-6,"ratio":3})
        }
        ("type", "MacroSpec") => {
            json!({"value":0.5,"bindings":[{"target":"fx.sat.drive","min":0,"max":12}]})
        }
        ("type", "RichNoteSpec") => {
            json!({"beat":0,"dur":1,"key":"A3","vel":0.9,"bend":[[0,0],[0.08,150],[0.25,0]]})
        }
        ("type", "NoteBendInput") => {
            json!({"unit":"beats","points":[{"time":0,"cents":0},{"time":0.5,"cents":-200,"curve":"exp"}]})
        }
        ("type", "NoteBendDetailedSpec") => {
            json!({"unit":"seconds","points":[{"time":0,"cents":0},{"time":0.1,"cents":100}]})
        }
        ("fx", _) => json!({"type":name}),
        _ => return None,
    })
}
