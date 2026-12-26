# StemDesk

An offline, agent-native CLI DAW. Projects are declarative JSON files; the Rust engine handles validation, compilation, incremental rendering, DSP synthesis/mixing, and audio analysis. By default, every command emits one compact JSON line to stdout and writes full render outputs to the target directory.

## Quick Start

Install Rust and Cargo (edition 2024; verified with Rust 1.93) on Linux, macOS, or WSL2, then run the following from the repository root. Built-in instrument examples require no external plugins.

```sh
./setup
./desk check examples/tone.json
./desk view examples/tone.json
./desk render examples/tone.json --preview -o takes/first
./desk report takes/first --track master
```

`./setup` builds the release binary; `./desk` invokes the Rust CLI via Cargo. For frequent calls, run the compiled binary directly at `target/release/desk`. On Windows, build with `cargo build --locked --release -p stemdesk-cli` and run `target\release\desk.exe`. Always pass a fresh output directory for each render. The legacy Python prototype under `src/` is not part of the build.

## Using the Binary Standalone

Below, `desk` refers to the compiled executable. Agents should start with [AGENTS.md](AGENTS.md) or `desk guide`, querying only the fields they need instead of loading full schemas, projects, or viewer HTML into context.

```sh
desk guide
desk list fx
desk list instruments
desk list nodes
desk describe compress attack
desk describe node.fm_osc
desk describe instrument.drum_rack
desk examples
desk examples neuro-bass -o bass.json
desk render bass.json --preview --focus Bass -o takes/bass
desk report takes/bass --timing
```

`describe NAME [FIELD]` inspects Format 2 fields, types, defaults, and parameter bounds. `Param` fields are automatable (scalar, `[[beat, value], ...]`, `AutomationCurve`, or `LfoOnlySpec`); `SignalOrParam` fields also accept a modular node ID. Disambiguate colliding names with prefixes such as `fx.width`, `node.width`, or `instrument.clap`. Cross-field constraints are enforced authoritatively by `desk check`. Use `desk list types`, then `desk describe LfoSpec` or `desk schema --type LfoSpec` for nested types.

See [docs/cookbook.md](docs/cookbook.md) for runnable plugin-free synthesis and mixing recipes (FM bass, parallel distortion, sidechain + filter automation, and modular `subgraphs` / `drum_rack` / expressive control).

## Engine Capabilities

All built-in synthesis and processing primitives are aesthetic-neutral and white-box:

- **Instruments (`desk list instruments`)**:
  - `file` / `clips`: audio stem and clip placement with trim, fades, pitch, reverse, and varispeed.
  - `stack`: multi-voice harmonic/wavetable synth stack with detune, spread, glide, and filter.
  - `sampler`: multi-zone sample instrument with velocity layers, choke groups, envelopes, and filter.
  - `modular`: audio-rate modular synth DAG (`poly`, `mono`, `drone`) with per-note `slide` (`slide_only` opt-in), internal PDC alignment, and reusable project-level `subgraphs`.
  - `drum_rack`: multi-pad pure-synthesis drum kit where each pad hosts its own `modular` graph, with automatic cross-pad PDC alignment, anti-click `choke_group` fading, and named step-grid lanes.
  - `clap`: headless cross-platform CLAP plugin host (including Surge XT `.fxp` preset support).
- **Modular Nodes (`desk list nodes`)**: `pitch`, `osc` (`sine`, `saw`, `square`, `tri`, `super_saw`, `super_pulse`, `white_noise`, `pink_noise`, `pulse_width`, `retrigger`, and `sync_in` hard sync), `fm_osc`, `adsr`, `env_curve`, `lfo`, `velocity`, `key_track`, `math`, `mix`, `stereo_pair`, `svf`, `formant_sweep`, `comb`, `bandshape`, `split_drive`, `saturate`, `width`, `modal_bank`, and `subgraph`.
- **Built-in FX (`desk list fx`)**: `hp`, `lp`, `bp`, `notch`, `bell`, `low_shelf`, `high_shelf`, `allpass`, `eq`, `sweep`, `gain`, `width`, `image`, `dc_block`, `saturate`, `bitcrush`, `ott`, `transient`, `clipper`, `chorus`, `phaser`, `diffuser`, `multiband_drive`, `compress`, `duck`, `limit`, `delay`, `room`, and `clap`.
- **Reusable `subgraphs`**: define top-level `"subgraphs": { "<name>": { "inputs": [...], "params": {...}, "nodes": {...}, "output": "..." } }` and instantiate them with `{"type": "subgraph", "name": "...", "inputs": {...}, "params": {...}}` in any `modular` track or `drum_rack` pad. Subgraphs expand recursively at compile time with cycle detection and zero runtime overhead, and `params` overrides accept scalars, automation curves, LFOs, or audio-rate node IDs.

## Interactive Project View

`./desk view song.json` renders the project and writes a self-contained `song.html` next to it. Open it in a browser to audition the master and individual tracks/buses offline, switch between note roll and waveform views, and inspect sources, FX chains, and routing. Shortcuts: `Space` play/pause, `L` loop, `Esc` return to master.

Use `desk view song.json --only Lead,Room` to embed only selected tracks/buses alongside the full master (`--only master` embeds master only). Routing is still rendered in full. Use `-o views/song.html` to choose the output path. Re-running updates an existing StemDesk viewer file while refusing to overwrite unrelated HTML files. Supports `--no-cache`, `--cache-mib`, and `--clap-path`. Viewing requires no StemDesk installation; note that files embed a 24-bit master WAV plus 16-bit FLAC stems, so large projects produce larger HTML files. If a soloed stem exceeds 0 dBTP, its audition trim is displayed in the channel details.

## Fast Iteration and Batch A/B

```sh
desk examples sidechain -o song.json
desk render song.json --preview -o takes/a
desk iterate song.json --edit '{"tracks.Pad.fx.pump.depth":6}' --focus Pad --compare takes/a -o takes/b
desk report takes/b --compare takes/a --track Pad --fx pump
desk batch-ab song.json --variants '[{"tracks.Pad.fx.pump.depth":4},{"tracks.Pad.fx.pump.release":95}]' --focus Pad -o takes/ab
```

`iterate` mutates the project only after validation and preview rendering succeed, returning a restorable backup ID and new `rev`. Pass an existing take directory to `--compare`, or `--compare previous` to render the pre-edit project on the fly. `batch-ab` leaves the project untouched and renders loudness-matched `v1.wav`, `v2.wav`, ... pairs, each playing the shared baseline first. See [docs/iteration.md](docs/iteration.md) for delta reports, cache reuse, and failure behavior.

## Agent Workflow

Start with `check` for project topology and duration, then `get` only the paths you need. Batch changes with `edit`, inspect deltas, and restore if needed. The examples below operate on temporary copies.

```sh
cp examples/tone.json session.json
./desk save session.json dry
./desk get session.json bpm tracks.Tone.sends.Room
./desk edit session.json --ops '{"tracks.Tone.gain":-3,"tracks.Tone.sends.Room":-12}'
./desk render session.json --preview --focus Room -o takes/test
./desk diff session.json dry
./desk restore session.json dry
```

For Format 2 projects, give FX slots explicit, stable `id` values. The example below uses Surge XT, Surge XT Effects, and local presets referenced in [examples/showcase-v2.json](examples/showcase-v2.json) (load only trusted plugins and presets; `show` and `get` still work without them installed).

```sh
cp examples/showcase-v2.json song.json
./desk check song.json
./desk get song.json tracks.NeuroBass.gain tracks.NeuroBass.fx.sc_duck
./desk render song.json --section drop --mix-only --focus NeuroBass -o takes/before
./desk set song.json tracks.NeuroBass.fx.sc_duck.depth 6
./desk render song.json --section drop --mix-only --focus NeuroBass -o takes/after
./desk report takes/after --track NeuroBass --fx sc_duck
```

### Reading and Editing

| Command | Behavior |
|---|---|
| `check FILE` | Validate project schema, assets, and DAG acyclicity; return tracks, buses, sections, and duration |
| `get FILE PATH...` | Return `result.values` and content revision `result.rev` for paths present in the file |
| `show FILE [--track ID \| --bus ID]` | Print authoring JSON, or compiled canonical IR with `--ir` |
| `schema --type duck` | Emit JSON Schema for one FX type or schema definition (e.g. `TrackSpec`, `DrumRackSpec`); use `schema -o project.schema.json` for the full schema |
| `set FILE PATH VALUE` | Update a single path with a JSON value (keep quotes for strings); can create leaf keys |
| `edit FILE --ops JSON` | Apply a JSON object of dot-path assignments atomically; targets resolve against pre-edit state and overlapping paths are rejected |
| `patch FILE --ops JSON` | Apply RFC 6902 JSON Patch (JSON Pointer + array indices), or RFC 7396 Merge Patch with `--merge` |
| `save / history / diff / restore` | Save immutable snapshots, list history, view unified diffs, or restore by tag or snapshot ID |

- `edit` and `patch` also accept `--file edits.json` or `--file -` (stdin), recommended for complex strings or nested JSON.
- Dot paths support numeric array indices and named FX IDs. Format 2 FX slots without an explicit `id` can be addressed by their compiler-generated name (e.g. `hp_0`); the first edit writes that ID into the file. Use JSON Patch when a key contains literal dots.
- `set`, `edit`, `patch`, `iterate`, `batch-ab`, and `restore` accept `--if-rev REV` from `get` to prevent stale overwrites. Concurrent `desk` writers coordinate via a project lock (external editors do not).
- Every mutation validates the entire project before writing; failed edits leave the file untouched. Successful writes return `result.backup` (pre-write snapshot ID) and the new `result.rev`.

### Rendering and Diagnostics

| Option / Command | Purpose |
|---|---|
| `render FILE -o DIR` (default) | Writes `mix.wav`, track/bus stems, `report.json`, and `settings.json`; stdout returns output path, integrated LUFS, true peak, `sub_mono_safe`, `safety_gain_db`, warnings, and cache stats |
| `--preview` | Fast audition with identical mix audio and FX telemetry, skipping stem export, per-channel analysis, masking, per-bar stats, and peak attribution (`preview: true` in report) |
| `--mix-only` | Omit stem WAVs while keeping full analysis |
| `--focus ID` | Include FX telemetry for one track, bus, or `master` in stdout summary |
| `--section NAME` / `--bars START..END` | Render a bar range (1-based, end exclusive, e.g. `3..5` renders bars 3 and 4) |
| `--full` / `--verbose-report` | `--full` prints the complete report to stdout; `--verbose-report` adds per-channel per-bar stats to `report.json` |
| `--no-cache` | Bypass cache reads, writes, and eviction (use `freeze` for deterministic third-party plugins) |
| `report DIR [--track ID] [--fx FX_ID]` | Read saved summary, channel analysis, single FX telemetry, `--timing`, or `--compare DIR` deltas |
| `analyze FILE [--full]` | Standalone BS.1770-4 loudness, 4x true peak, 7-band spectrum, stereo width, and warnings |
| `ref-diff MIX REF` / `ab A B -o OUT` | Loudness-matched reference comparison and A/B WAV export |
| `freeze FILE -o DIR` | Bounce selected or all track sources to portable F32 WAVs plus `frozen.json` |
| `plugin list` / `plugin inspect` / `doctor` | Inspect installed CLAP plugins, parameters, and host environment |

### Cache and Migration

- `desk cache stats song.json` inspects `.stemdesk-cache` usage. Sibling projects share a default 1024 MiB LRU budget (override per run with `--cache-mib N`). Audio clips skip dry caching; instruments and processed nodes cache full `f64` precision.
- `desk cache prune song.json --max-mib 512` runs as a dry run by default; pass `--apply` to delete entries. Use `desk explain-cache song.json --changed Lead` (add `--source` for source/note changes) to predict downstream invalidation.
- `--fast-range` speeds up excerpt previews by estimating FX warmup (may alter stateful tails). `--safety-gain-db` reuses full-mix attenuation while still honoring the safety ceiling. See [docs/cache.md](docs/cache.md).
- `desk migrate old.json --dry-run` validates a Format 1 to Format 2 conversion; `desk migrate old.json -o new.json` writes a new sibling file only when both compile equivalently on the current engine.

### Programmatic Interface

Exit code `0` writes `{"ok":true,"result":...}` to stdout (pass global `--pretty` for indented output). Failures write structured JSON with `code` and `error` to stderr (exit code `2` for CLI argument parse errors, `1` for runtime/validation errors). `--help` and `--version` emit human-readable text.

- `REV_CONFLICT`: re-read affected paths with `get` and re-evaluate against the new revision.
- `PARAM_OUT_OF_RANGE`: includes `field`, `expected`, and `actual` (single-field `set` also returns `path`).
- `PATH_NOT_FOUND`: inspect the parent object first; for `PATCH_FAILED`, check `operation` and `path`.

## Development

```sh
./scripts/verify         # Formatting and agent CLI regression suite
./scripts/verify --full  # Formatting, strict Clippy (-D warnings), and full workspace tests
```

Run `./desk --help` or `./desk <command> --help` for authoritative CLI flags.
