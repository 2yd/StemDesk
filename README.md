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
  - `stack`: multi-voice harmonic/wavetable synth stack with detune, spread, glide, filter, and per-note `bend` curves.
  - `sampler`: multi-zone sample instrument with velocity layers, choke groups, envelopes, filter, and per-note `bend` curves.
  - `modular`: audio-rate modular synth DAG (`poly`, `mono`, `drone`) with per-note `slide` (`slide_only` opt-in), per-note `bend` curves (`NoteBendInput`), internal PDC alignment, and reusable project-level `subgraphs`.
  - `drum_rack`: multi-pad pure-synthesis drum kit where each pad hosts its own `modular` graph, with automatic cross-pad PDC alignment, anti-click `choke_group` fading, per-note `bend` curves, and named step-grid lanes.
  - `clap`: headless cross-platform CLAP plugin host (including Surge XT `.fxp` preset support).
- **Modular Nodes (`desk list nodes`)**: `pitch`, `osc` (`sine`, `saw`, `square`, `tri`, `super_saw`, `super_pulse`, `white_noise`, `pink_noise`, `pulse_width`, `retrigger`, and `sync_in` hard sync), `fm_osc`, `adsr`, `env_curve`, `lfo`, `velocity`, `key_track`, `math`, `mix`, `stereo_pair`, `svf`, `formant_sweep`, `comb`, `bandshape`, `split_drive`, `saturate`, `width`, `modal_bank`, and `subgraph`.
- **Built-in FX (`desk list fx`)**: `hp`, `lp`, `bp`, `notch`, `bell`, `low_shelf`, `high_shelf`, `allpass`, `eq` (`oversample: 1|2`), `dynamic_eq` (internal/sidechained dynamic EQ with `oversample: 1|2`), `sweep`, `gain`, `width`, `image`, `dc_block`, `saturate`, `bitcrush`, `ott`, `transient`, `clipper`, `chorus`, `phaser`, `diffuser`, `multiband_drive`, `compress`, `duck`, `limit`, `delay`, `room`, `fx_chain`, `parallel`, `multiband_split`, `mid_side`, and `clap`.
- **Reusable `subgraphs` & `fx_chains`**: define top-level `"subgraphs"` for compile-time modular synth reuse and top-level `"fx_chains"` (with `params` path aliases) for reusable mixing chains across tracks, buses, and master. Inline `parallel`, `multiband_split` (LR4 crossover with phase-matched wet), and `mid_side` FX containers handle internal branch PDC automatically.
- **Native `macros` & sends-only routing**: bind `0..1` project/track/bus `macros` (`linear`, `exp`, `log`, `s_curve`) onto modular and FX parameters (swept directly via `edit`/`iterate`/`batch-ab` on `macros.<name>.value`), and route ghost/send-only tracks or buses with `"output": "none"`.
- **Per-note pitch bend (`note.bend`)**: rich notes (`{"beat": ..., "dur": ..., "key": ..., "vel": ..., "bend": ...}`) accept compact `[[seconds, cents], ...]` or detailed `{"unit": "seconds"|"beats", "points": [{"time": ..., "cents": ..., "curve": ..., "tension": ...}]}` curves (`-4800..4800` cents, 1–256 points) across `stack`, `sampler`, `modular`, `drum_rack`, and `clap` (via CLAP `NoteExpression`) (`desk describe NoteBendInput`).

### Unison and multiband dynamics

- `desk describe node.osc unison` shows optional controls for `super_saw` and `super_pulse`. Try `"unison":{"detune_curve":1.6,"center_db":2,"free_run":true}` with 7 voices. The spacing exponent (0.25–4, default 1) changes tuning independently of panning. Values above 1 cluster pitches toward the center. Center gain (−36 to +18 dB, default 0) uses power normalization and needs an odd count of at least 3 voices. Free run continues each oscillator slot at its last frequency through rests. It starts at transport zero at the first pitch and conflicts with note retrigger. Hard sync still resets phase.
- `desk describe ott bands` shows optional `low`, `mid` and `high` overrides. Try `"bands":{"mid":{"up_threshold_db":-30,"down_threshold_db":-16,"attack_ms":12,"release_ms":55,"max_up_db":4}}`. Thresholds range from −60 to 0 dBFS, with upward at or below downward. Attack (0.1–500 ms) and release (1–2000 ms) are scaled by global `time`. Omitted ratios (`upward_ratio`, `downward_ratio`) and boost cap (`max_up_db`) inherit global values. Set a ratio to 1 to disable that direction. The original makeup gains remain active. For neutral makeup use `"band_gains_db":[-4,-4.5,-5.5]`.

## Interactive Project View

`./desk view song.json` renders the project and writes a lightweight lazy-loading directory bundle (`song-view/index.html` plus separate FLAC stem files) next to it. Open `song-view/index.html` in a browser to audition the master and individual tracks/buses offline, zoom vertically/horizontally, focus piano rolls with pitch-bend and unified automation lanes, and inspect sources, modular graphs, FX chains, and routing in the visual inspector. Shortcuts: `Space` play/pause, `L` loop, `Esc` return to master.

Use `--single-file` (or `-o views/song.html`) to write a single self-contained HTML file instead of a directory bundle. Use `desk view song.json --only Lead,Room` to package only selected audition channels alongside the full master, or `--mix-only` to package only master audio while keeping full arrangement/waveform views. Routing is still rendered in full. Re-running updates an existing StemDesk viewer output while refusing to overwrite unrelated files/directories. Supports `--no-cache`, `--cache-mib`, and `--clap-path`. Viewing requires no StemDesk installation; both master and stem audition tracks are encoded as 16-bit FLAC (so bundles stay compact and stems load lazily). If a soloed stem exceeds 0 dBTP, its audition trim is displayed in the channel details.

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
| `check FILE` | Validate project schema, assets, and DAG acyclicity; return `rev`, tracks, buses, sections, duration, source types, routing (`"none"` for sends-only), sends, FX IDs, `patterns`, `subgraphs`, `fx_chains`, and `macros` |
| `get FILE PATH... [--effective [--beat B] \| --bars A..B [--include-overlapping]]` | Return `result.values` and `result.rev`; `--effective` resolves schema defaults, macro ownership, and optional beat evaluation; `--bars` scopes explicit `notes`, automation curves with anchors, and `tracks.<id>.clips` repeat attribution (`affected_uses`, `detach_hint`) |
| `show FILE [--track ID \| --bus ID]` | Print authoring JSON, or compiled canonical IR with `--ir` |
| `schema --type NAME` | Emit JSON Schema for one FX type, modular node, instrument, or schema definition (e.g. `duck`, `fm_osc`, `node.width`, `instrument.drum_rack`, `TrackSpec`); use `schema -o project.schema.json` for the full schema |
| `set FILE PATH VALUE` | Update a single path with a JSON value (keep quotes for strings); can create leaf keys |
| `edit FILE [--ops JSON] [--delete PATH]... [--dry-run]` | Apply dot-path assignments, scoped `$transform` (bar-scoped note `scale_vel`/`transpose` or local linear `ramp` on `Param`), clip `$detach`, and/or deletions atomically; `--dry-run` validates and returns compact `transforms` + `candidate_rev` (or unified diff for plain edits) without writing |
| `patch FILE --ops JSON` | Apply RFC 6902 JSON Patch (JSON Pointer + array indices), or RFC 7396 Merge Patch with `--merge` |
| `save / history / diff / restore / undo` | Save immutable snapshots, list history, view unified diffs, restore by tag/ID, or `undo` the most recent automatic backup |

- `edit` and `patch` also accept `--file edits.json` or `--file -` (stdin), recommended for complex strings or nested JSON.
- Dot paths support numeric array indices and named FX IDs. Format 2 FX slots without an explicit `id` can be addressed by their compiler-generated name (e.g. `hp_0`); the first edit writes that ID into the file. Use JSON Patch when a key contains literal dots.
- `set`, `edit`, `patch`, `iterate`, `batch-ab`, and `restore` accept `--if-rev REV` from `get` to prevent stale overwrites. Concurrent `desk` writers coordinate via a project lock (external editors do not).
- Every mutation validates the entire project before writing; failed edits leave the file untouched. Successful writes return `result.backup` (pre-write snapshot ID) and the new `result.rev`. Writing to a macro-controlled path remains legal and emits a structured `OVERRIDDEN_BY_MACRO` warning naming the controlling macro and shared target count.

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
| `report DIR [--track ID] [--fx FX_ID]` | Read saved summary, channel analysis (`MEASUREMENT_UNAVAILABLE` with rerender hint when skipped in `--preview`), single FX telemetry, `--timing`, `--masking` (explicit `status`), `--peaks`, `--bars`, `--tracks-summary`, or `--compare DIR [--pcm-check]` deltas |
| `receipt DIR` | Inspect a compact session receipt for any take directory (`report.json` + `take.json`) or `batch-ab` directory (`batch.json`): provenance (`project`, `base_rev`, `current_rev`, `stale`), `bar_range`, `edits`, `warnings`, verified `playable` audio/view paths, and `promote_hint` |
| `analyze FILE [--full] [--start-sec S] [--duration-sec D] [--bpm B --bars S..E] [--detailed-bars]` | Standalone BS.1770-4 loudness, 4x true peak, stereo correlation, and warnings at native sample rate; pass `--full` for the 7-band spectrum (`width`, `mono_loss_db`, `correlation`) |
| `ref-diff MIX REF [--mix-start S] [--ref-start S] [--seconds D] [--bpm B --bars S..E] [--by-bar [--top K --metric M] [-o FILE]]` | Loudness-matched reference comparison (with silent-band floor gating, native sample-rate preservation, excerpt slicing, optional per-bar windows, top-K worst-bar ranking, and full JSON export) |
| `ab A B -o OUT [--a-start S] [--b-start S] [--seconds D] [--bpm B --bars S..E]` | Loudness-matched A/B WAV export at native sample rate with optional aligned excerpt slicing |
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
