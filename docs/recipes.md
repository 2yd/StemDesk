# Local Analysis & Iteration Recipes

StemDesk keeps its core CLI lean and aesthetic-neutral. Specialized, task-specific diagnostic workflows live as zero-dependency recipes under `scripts/` that consume standard `desk render` stems and `report.json` outputs.

## 1. Event-Aligned Kick/Bass Handoff Analysis (`scripts/kick_bass_handoff.py`)

Measures low-band bass ducking and recovery aligned directly to explicit kick onsets—separating **sidechain release/recovery timing** from **static bass loudness**—without making automatic EQ decisions or aesthetic "winner" rankings.

### Prerequisites

- Python 3 (standard library only; zero `pip` dependencies).
- A rendered take directory from `desk render` (default full render with stems in `tracks/<id>.wav` and `report.json`), or omit `--render-dir` to let the script invoke `desk render` automatically into a temp directory.

### Quick Usage

```sh
# 1. Render baseline and candidate takes (with stems)
desk render song.json --bars 1..5 -o takes/base
desk edit song.json --ops '{"tracks.Bass.fx.sc_duck.release": 55}'
desk render song.json --bars 1..5 -o takes/fast_rel

# 2. Measure kick-aligned low-band bass handoff on one take
python3 scripts/kick_bass_handoff.py \
  --project song.json \
  --render-dir takes/base \
  --source Kick \
  --target Bass \
  --fx sc_duck

# 3. Compare two takes and export a short RMS-matched A/B audition WAV around the worst event
python3 scripts/kick_bass_handoff.py \
  --project song.json \
  --render-dir takes/base \
  --compare-dir takes/fast_rel \
  --audition-out takes/handoff_ab.wav \
  --audition-event worst \
  --source Kick \
  --target Bass \
  --fx sc_duck
```

### Flags

| Flag | Default | Description |
| --- | --- | --- |
| `--project <file>` | *(required)* | Format 2 StemDesk project JSON. |
| `--source <track>` | *(required)* | Explicit kick/trigger track ID (reads `notes`, `clips`, `patterns`, and step lanes). |
| `--target <track\|bus>` | *(required)* | Explicit bass target track or bus ID (`tracks/<id>.wav` or `buses/<id>.wav`). |
| `--render-dir <dir>` | *(auto temp)* | Existing `desk render` directory; if omitted, runs `--desk-bin render`. |
| `--desk-bin <path>` | `./target/release/desk` or `desk` | Path to the `desk` binary used for compiled IR onsets (`desk check --track-onsets`) and auto-rendering when `--render-dir` is omitted. |
| `--bars <A..B>` | *(full render)* | Optional 1-based half-open bar range (`start..end`). |
| `--fx <fx_id>` | *(all on target)* | Filter `report.json` `fx_telemetry.<target>` to one sidechain FX ID. |
| `--low-hz <hz>` | `150.0` | Cutoff for the 2nd-order Butterworth low-pass filter on the target bass stem. |
| `--overlap-window-ms <ms>` | `250.0` | Flags kick hits whose previous/next inter-onset interval is shorter than this window. |
| `--compare-dir <dir>` | *(none)* | Second `desk render` directory for A/B audition generation. |
| `--audition-out <wav>` | *(none)* | Output path for the RMS-matched stereo A/B WAV (refuses overwriting any existing file or input WAV alias). |
| `--audition-event <worst\|median>` | `worst` | Centers the A/B audition slice on the worst (longest `recovery_ms`) or median kick event. |

### Timing for saved takes

For an existing render, the recipe reads onsets, meter and tempo from that take’s `settings.json`. Later edits to the live project do not move events in the recorded audio. If the snapshot is missing, the recipe checks the live project revision against `take.json` using `desk check`. Restore the snapshot or render again if the revision cannot be verified.

A/B export requires matching meter and tempo maps. Different mix settings and overlapping bar selections are supported. The selected event must fall within both takes.

### Reading the JSON Output

- `onset_source`: `"compiled_ir"` when onsets were resolved directly from `desk check --track-onsets` (exact compiled IR timing including `swing`, `humanize`, `probability`, `loop_beats`, and `midi_file`), or `"parsed_json"` when using the deterministic pure-Python fallback parser.
- `overlapping_hit_count` / `overlapping_events`: identifies double-kicks or rapid fills (`IOI < overlap_window_ms`) so recovery times are not misread on truncated windows.
- `audition_pair` (when `--compare-dir` and `--audition-out` are supplied): aligns both takes independently in project time (`offset_a_s`, `offset_b_s`, `range_a_s`, `range_b_s`) and refuses disjoint/out-of-range pairs before creating any output file.
- Per-event fields (`median_event`, `worst_event`) and `summary.non_overlapping_events`:
  - `attack_low_db`: low-band (`<= low_hz`) bass RMS in `[0, 35 ms]` after kick onset.
  - `body_low_db`: low-band bass RMS in `[35, 120 ms]`.
  - `tail_low_db`: low-band bass RMS in `[120 ms, min(overlap_window_ms, next_onset - 10 ms)]`.
  - `dip_db`: local baseline-relative low-band dip (`baseline_low_db - attack_low_db`, where `baseline_low_db` takes the peak local reference across `tail_low_db`, late pre-next-onset tail, and pre-onset `[-70, -10 ms]`).
  - `recovery_ms`: time from the post-onset low-band envelope minimum until recovery within `1.5 dB` of `baseline_low_db` (scanned up to `min(500 ms, next_onset - 10 ms)`).
  - `summary.fx_telemetry`: `max_gr_db`, `avg_gr_db`, `active_ratio`, and RMS telemetry from `report.json`.
- **Interpreting changes**: shortening sidechain release lowers `recovery_ms` and raises `body_low_db`, whereas globally lowering bass gain drops `attack_low_db`, `body_low_db`, and `tail_low_db` uniformly while leaving `recovery_ms` and `dip_db` unchanged. Listen to `--audition-out` to make the final musical call by ear.

### Running the Acceptance Test

```sh
python3 scripts/test_kick_bass_handoff.py --desk-bin ./target/release/desk
```
