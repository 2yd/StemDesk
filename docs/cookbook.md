# Plugin-Free Cookbook

The first three recipes are embedded in the `desk` binary (no repository checkout or external plugins required). Always render into a fresh output directory; `desk examples -o` refuses to overwrite existing files. All examples use Format 2: bars are 1-based (`start..end`, end exclusive), while note beats and automation beats start at `0`. On existing projects, read current values first with `get` and guard writes with `--if-rev`.

## 1. Shaping FM Bass Grit

```sh
desk examples neuro-bass -o bass.json
desk describe node.fm_osc index
desk get bass.json tracks.Bass.modular.nodes.fm.index
desk render bass.json --preview -o bass-a
desk edit bass.json --ops '{"tracks.Bass.modular.nodes.fm.index.lfo.depth":0.35,"tracks.Bass.fx.grit.drive":3}'
desk render bass.json --preview --focus Bass -o bass-b
desk ab bass-a/mix.wav bass-b/mix.wav -o bass-ab.wav
```

FM `index` controls sideband intensity; lowering `lfo.depth` narrows brightness movement. Editing `tracks.Bass.modular.nodes.teeth.delay_ms` alone moves the comb-filter notch spacing (shorter delays widen notch spacing). Check `desk describe comb` for feedback bounds, and split edits across separate runs when isolating one variable.

## 2. Sub-Safe Parallel Distortion

```sh
desk examples parallel-distortion -o dirt.json
desk explain-cache dirt.json --changed Dirt
desk render dirt.json --preview -o grit-a
desk set dirt.json buses.Dirt.gain -18
desk render dirt.json --preview -o grit-b
desk view dirt.json --only Clean,Dirt
```

`Clean` routes straight to `master` and also sends to bus `Dirt`, which applies high-pass (`130 Hz`), `fold` saturation (4x oversampled), and low-pass (`5400 Hz`). Balance grit with `buses.Dirt.gain`. If the sub feels thinned out, audition `Clean` solo, raise `buses.Dirt.fx.keep_sub_clean.hz`, and verify `sub_mono_safe` on `master`.

## 3. Sidechain Ducking and Filter Automation

```sh
desk examples sidechain -o pump.json
desk describe duck
desk get pump.json tracks.Pad.fx.pump tracks.Pad.fx.open.hz
desk edit pump.json --ops '{"tracks.Pad.fx.pump.release":95,"tracks.Pad.fx.open.hz":[[0,300],[2,1800],[3.9,600]]}'
desk render pump.json --preview --focus Pad -o pump-a
desk report pump-a --track Pad --fx pump
```

`Pulse`'s dry output keys `Pad`'s `duck` processor. Shortening `release` brings the pad back earlier. To change trigger strength, adjust `threshold` or `Pulse`'s source—changing `Pulse`'s fader does not affect a dry sidechain key. Bus `Air` runs a 100%-wet FDN reverb controlled by `Pad`'s send level.

For richer automation, inspect `desk describe AutomationCurve`, `desk describe Breakpoint`, and `desk describe LfoSpec`. Replacing a filter `hz` value with `{"lfo":{"shape":"sine","rate":{"beats":2},"center":800,"depth":300}}` sweeps continuously between 500 and 1100 Hz.

## 4. Reusable Subgraphs, Expressive Lead (`slide`, `bend`, `diffuser`), and Pure-Synthesis DrumRack

Combine top-level `subgraphs` (expanded at compile time), expressive modular nodes (`velocity`, `key_track`, `Osc.sync_in`, per-note `slide` with `slide_only`, per-note `bend` curves), mono-safe stereo phase widening (`diffuser`), and a multi-pad `drum_rack` with cross-pad `choke_group` and named step-grid lanes:

```json
{
  "format": 2,
  "bpm": 140,
  "bars": 2,
  "subgraphs": {
    "sync_core": {
      "inputs": ["pitch_in", "amp_in"],
      "params": { "cutoff": 2400, "sync_ratio": 2.5 },
      "nodes": {
        "master": { "type": "osc", "wave": "saw", "freq": "$pitch_in", "retrigger": true },
        "sf": { "type": "math", "op": "mul", "a": "$pitch_in", "b": "$sync_ratio" },
        "slave": { "type": "osc", "wave": "saw", "freq": "sf", "sync_in": "master", "retrigger": true },
        "flt": { "type": "svf", "input": "slave", "mode": "lp", "hz": "$cutoff", "q": 1.3 },
        "vca": { "type": "math", "op": "mul", "a": "flt", "b": "$amp_in" }
      },
      "output": "vca"
    }
  },
  "patterns": {
    "kit": {
      "length_beats": 4,
      "steps": {
        "step_beats": 0.5,
        "lanes": {
          "kick": "X...x...",
          "open_hat": "..x.....",
          "closed_hat": "....X.x."
        }
      }
    }
  },
  "tracks": {
    "Lead": {
      "gain": -6,
      "modular": {
        "polyphony": "mono",
        "glide_ms": 60,
        "slide_only": true,
        "nodes": {
          "p": { "type": "pitch" },
          "env": { "type": "adsr", "attack_ms": 3, "decay_ms": 140, "sustain": 0.7, "release_ms": 80 },
          "vel": { "type": "velocity", "curve": 1.0, "min": 0.25, "max": 1.0 },
          "v_env": { "type": "math", "op": "mul", "a": "env", "b": "vel" },
          "kt": { "type": "key_track", "root_midi": 60, "scale": 1000, "offset": 2000 },
          "body": {
            "type": "subgraph",
            "name": "sync_core",
            "inputs": { "pitch_in": "p", "amp_in": "v_env" },
            "params": { "cutoff": "kt" }
          }
        },
        "output": "body"
      },
      "notes": [
        { "beat": 0, "dur": 1, "key": "D4", "vel": 0.7 },
        { "beat": 1, "dur": 1, "key": "F4", "vel": 0.85, "bend": [[0, -120], [0.06, 0]] },
        { "beat": 2, "dur": 2, "key": "A4", "vel": 1.0, "slide": true }
      ],
      "fx": [
        { "id": "spread", "type": "diffuser", "stages": 6, "low_hz": 180, "freq_hz": 1200, "spread": 0.65 }
      ]
    },
    "Kit": {
      "gain": -4,
      "drum_rack": {
        "pads": [
          {
            "name": "kick",
            "key": "C1",
            "root_key": "C2",
            "modular": {
              "polyphony": "mono",
              "nodes": {
                "pe": { "type": "adsr", "attack_ms": 0.5, "decay_ms": 38, "sustain": 0, "release_ms": 10, "curve": 2.2 },
                "p": { "type": "pitch", "mod_in": "pe", "mod_semitones": 28 },
                "o": { "type": "osc", "wave": "sine", "freq": "p", "retrigger": true },
                "ae": { "type": "adsr", "attack_ms": 1, "decay_ms": 180, "sustain": 0, "release_ms": 30 },
                "out": { "type": "math", "op": "mul", "a": "o", "b": "ae" }
              },
              "output": "out"
            }
          },
          {
            "name": "open_hat",
            "key": "A#1",
            "choke_group": "hats",
            "choke_fade_ms": 4,
            "gain_db": -6,
            "modular": {
              "nodes": {
                "n": { "type": "osc", "wave": "white_noise", "freq": 1000, "seed": 11 },
                "hp": { "type": "svf", "input": "n", "mode": "hp", "hz": 7500, "q": 0.9 },
                "e": { "type": "adsr", "attack_ms": 1, "decay_ms": 340, "sustain": 0, "release_ms": 100 },
                "out": { "type": "math", "op": "mul", "a": "hp", "b": "e" }
              },
              "output": "out"
            }
          },
          {
            "name": "closed_hat",
            "key": "F#1",
            "choke_group": "hats",
            "choke_fade_ms": 3,
            "gain_db": -5,
            "modular": {
              "nodes": {
                "n": { "type": "osc", "wave": "white_noise", "freq": 1000, "seed": 22 },
                "hp": { "type": "svf", "input": "n", "mode": "hp", "hz": 8500, "q": 1.0 },
                "e": { "type": "adsr", "attack_ms": 0.5, "decay_ms": 32, "sustain": 0, "release_ms": 12 },
                "out": { "type": "math", "op": "mul", "a": "hp", "b": "e" }
              },
              "output": "out"
            }
          }
        ]
      },
      "clips": [{ "pattern": "kit", "start_beat": 0, "repeat": 2 }]
    }
  }
}
```

Inspect individual node, FX, note bend, and pad fields at any time with `desk describe node.velocity`, `desk describe node.key_track`, `desk describe node.subgraph`, `desk describe diffuser`, `desk describe NoteBendInput`, and `desk describe DrumRackPadSpec`.

## 5. Composable Mixing (`fx_chains`, `parallel`, `mid_side`), Native `macros`, Ghost `output: "none"`, and Sidechain `dynamic_eq`

Combine reusable `fx_chains`, inline `parallel` / `mid_side` FX racks (automatic branch PDC), a sends/sidechain-only ghost trigger (`"output": "none"`), sidechained `dynamic_eq` (with 2x Nyquist decramping), and native `macros` swept in one command via `batch-ab`:

```json
{
  "format": 2,
  "bpm": 128,
  "bars": 2,
  "fx_chains": {
    "grit": {
      "params": { "drive": "sat.drive" },
      "fx": [
        { "id": "hp", "type": "hp", "hz": 140 },
        { "id": "sat", "type": "saturate", "mode": "fold", "drive": 6, "oversample": 4 }
      ]
    }
  },
  "macros": {
    "energy": {
      "value": 0.4,
      "bindings": [
        { "target": "tracks.Bass.fx.rack.branches.dirt.gain", "min": -18, "max": -6, "curve": "linear" },
        { "target": "tracks.Bass.fx.ms.side.gain", "min": -3, "max": 3, "curve": "s_curve" }
      ]
    }
  },
  "tracks": {
    "GhostKey": {
      "output": "none",
      "stack": { "voices": [[0, 0.5, 0]], "harmonics": [1] },
      "notes": [[0, 0.25, 36, 1], [1, 0.25, 36, 1], [2, 0.25, 36, 1], [3, 0.25, 36, 1]]
    },
    "Bass": {
      "gain": -3,
      "stack": { "voices": [[0, 0.35, 0], [-6, 0.25, -0.3], [6, 0.25, 0.3]], "harmonics": [1, 0.7, 0.45, 0.3] },
      "notes": [[0, 4, 38, 0.9], [4, 4, 41, 0.9]],
      "fx": [
        {
          "id": "sc_deq",
          "type": "dynamic_eq",
          "key": "GhostKey",
          "oversample": 2,
          "bands": [{ "mode": "bell", "hz": 90, "q": 1.4, "threshold_db": -28, "range_db": -8, "ratio": 4 }]
        },
        {
          "id": "rack",
          "type": "parallel",
          "dry_db": 0,
          "branches": [
            { "id": "dirt", "gain": -12, "fx": [{ "type": "fx_chain", "name": "grit", "params": { "drive": 8 } }] }
          ]
        },
        {
          "id": "ms",
          "type": "mid_side",
          "side": { "gain": 0, "fx": [{ "id": "side_hp", "type": "hp", "hz": 160 }] }
        }
      ]
    }
  }
}
```

Sweep macros or parallel branch levels cleanly with `batch-ab` and `edit`:

```sh
desk check mix.json
desk batch-ab mix.json --variants '[{"macros.energy.value":0.2},{"macros.energy.value":0.85}]' --focus Bass -o takes/energy
desk edit mix.json --ops '{"tracks.Bass.fx.rack.branches.dirt.gain":-9,"fx_chains.grit.fx.sat.drive":10}'
```

Inspect definitions with `desk describe dynamic_eq`, `desk describe DynamicEqBandSpec`, `desk describe parallel`, `desk describe multiband_split`, `desk describe mid_side`, `desk describe fx_chain`, and `desk describe MacroSpec`.

### Unison and envelope automation

On a multi-voice `super_saw` or `super_pulse`, animate `detune_cents` (0–200) and `spread` (0–1) continuously. For example, use `"detune_cents":[[0,7],[3.5,16],[4,8]]` and `"spread":[[0,0.55],[4,0.95]]`. Phase stays continuous. Free-running voices hold the last tuning through idle gaps and use onset tuning before the first trigger.

A modular `adsr` reads `attack_ms`, `decay_ms` and `sustain` at each trigger and `release_ms` at note-off. The corresponding stack fields are `attack`, `decay`, `sustain` and `release`. Both accept scalar values, points, curves and LFOs. Times are milliseconds and sustain is a 0–1 level. For movement within a held note, automate gain or filter cutoff.
