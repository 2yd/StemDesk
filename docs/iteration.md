# Fast Iteration and Batch A/B

## Choosing the Right Command

| Goal | Command | Project File |
|---|---|---|
| Apply a change and commit only if preview succeeds | `desk iterate FILE --edit JSON --compare A [--pcm-check] -o B` | Mutates on success; returns `backup` and new `rev` |
| Promote a winning `batch-ab` variant cleanly | `desk iterate FILE --from-batch DIR --variant v2 -o B` | Verifies `base_rev`, commits variant edits, renders unpaired mix |
| Compare two existing renders | `desk report B --compare A [--pcm-check] [--track ID] [--fx FX]` | Read-only, no rendering |
| Audition multiple independent variants from one baseline | `desk batch-ab FILE --variants JSON [--pcm-check] -o DIR` | Read-only; writes `batch.json` manifest and matched A/B WAV pairs |
| Inspect session provenance, staleness & playable artifacts | `desk receipt DIR` | Read-only; works on both saved take dirs (`take.json`/`report.json`) and `batch-ab` dirs (`batch.json`) |

Read `result.rev` with `get` and pass `--if-rev REV` to `iterate` or `batch-ab`. Both commands also accept `--file edits.json` or `--file -` (stdin). `iterate` takes a single dot-path object (same format as `edit`); `batch-ab` takes an array of such objects. Variants are numbered in input order and each starts independently from the same unchanged baseline without accumulating prior variants.

Both commands default to `--preview` and support `--focus ID`, `--bars START..END` or `--section NAME`, `--fast-range`, `--clap-path`, `--cache-dir`, `--cache-mib`, and `--no-cache`. Always target a fresh output directory (omitting `-o` creates a timestamped directory under `takes/`).

## Keeping Context Compact

```sh
desk examples neuro-bass -o bass.json
desk render bass.json --preview -o dry
desk iterate bass.json --edit '{"tracks.Bass.fx.grit.drive":8}' --compare dry --focus Bass -o driven
desk report driven --compare dry --track Bass --fx grit
```

Passing a saved take directory or `report.json` to `--compare` renders only the new version. Without `--compare`, `iterate` returns a standard summary. The special value `--compare previous` renders the pre-edit project on disk for comparison (it does not search for a previous output directory). Add `--mix-only` when you need per-track analysis without stem WAVs; use `render` for final exports.

`iterate` holds the project edit lock, validates and renders the candidate, and only then saves a snapshot and replaces the project file. Failed validations or renders leave the project untouched. Undo with `desk undo FILE --if-rev REV` or `desk restore FILE BACKUP --if-rev REV`. Preview an edit without mutating via `desk edit FILE --ops JSON --dry-run` (or remove keys/FX slots with `--delete PATH`). External editors do not participate in the lock, so `iterate` re-checks the file before committing. Output publication and project commit are two separate steps; a commit-stage conflict or failure can leave the already-rendered audition directory on disk.

Query specific diagnostic views from any saved take without loading raw `report.json`: `desk report DIR --masking`, `--peaks`, `--bars`, `--tracks-summary`, or `--timing`. Every coverage-sensitive query reports an explicit `status` (distinguishing `skipped_in_preview` from `measured_empty` / `measured`), and requesting per-channel analysis on a valid preview-skipped channel returns `MEASUREMENT_UNAVAILABLE` with a rerender hint instead of `TRACK_NOT_FOUND`. Run `desk receipt DIR` on any take or `batch-ab` directory to get one compact JSON receipt with project path, revisions (`base_rev`, `current_rev`, `disk_rev`, `stale`), `bar_range`, `edits`, warnings, verified `playable` audio/view paths, and (for batches) a `promote_hint`.

## Scoped Transforms & Pattern Repeat Detach

`edit --ops`, `iterate --edit`, and `batch-ab --variants` accept declarative `$transform` and `$detach` directives so localized phrasing and automation tweaks never require rewriting full note arrays or curves:

- **Scoped note transform**: `{"tracks.Lead.notes": {"$transform": {"bars": [13, 15], "scale_vel": 0.9, "transpose": 2}}}` (or `"bars": "13..15"`). Matches compiled note onsets strictly inside `[start_beat, end_beat)` (accounting for `track.start` or detached inline clip `start_beat` + `swing`), clamps velocity to `1e-5..=1.0` and MIDI keys to `0..=127`, preserves `bend`/`slide`/pitch-name style, and returns a compact summary (`matched`, `changed`, `clamped`, ranges) plus `candidate_rev` (and bounded `assignments`/`deletes` on mixed edits) on `--dry-run`. Shared `patterns.*`, repeating clips, and stochastic-timing inline clips (`humanize.timing_ms > 0`) are rejected (`PATTERN_SHARED_SOURCE` / `UNSUPPORTED_SCOPED_TARGET` / `UNSUPPORTED_SCOPED_TIMING`) until detached/materialized.
- **Local linear automation ramp**: `{"tracks.Pad.gain": {"$transform": {"bars": [5, 7], "ramp": {"from": -6.0, "to": -2.0}}}}` (omitting `from` starts from the evaluated value at `start_beat`). Preserves all authored points and values strictly outside `[start_beat, end_beat)` using step-boundary pairs when needed, preserves `OVERRIDDEN_BY_MACRO` warnings, and explicitly rejects LFO-modulated or touching nonlinear (`exp`/`s_curve`) segments with `UNSUPPORTED_AUTOMATION_TRANSFORM`.
- **Clip attribution & detach**: inspect which pattern repeats touch a bar range via `desk get FILE tracks.Lead.clips --bars 13..15` (returns `affected_uses`, `affected_clips`, and `detach_hint`), then isolate a single repeat with `{"tracks.Lead.clips": {"$detach": {"clip": 0, "repeat": 3}}}` (or `{"bars": [13, 15]}` when unambiguous). Splitting pins `loop_beats`, keeps prefix repeats in place at the original clip index, and materializes exact compiled events (`materialized: true`) for stochastic clips (`humanize` or `probability < 1.0`) so detaching the last or single repeat is 100% IR-identical; splitting a non-last stochastic repeat is rejected (`NON_PRESERVING_DETACH`) unless `"allow_reroll": true` is passed (emitting `SUFFIX_RNG_STREAM_CHANGED`). Split fragments stay in source order for coincident voices. If preserving that order would change an unrelated clip’s random seed, the edit returns `NON_PRESERVING_DETACH` without writing, even with `allow_reroll`. Materialize the conflicting randomized clip first. Later clip indices can shift. Follow with `$transform` on the returned `detached_notes_path` (`tracks.Lead.clips.<idx>.notes`).
- **Compact receipts**: `desk receipt DIR` summarizes large edit arrays/objects by type & count (with `manifest_path` pointing to `take.json`/`batch.json`); pass `--full-edits` for raw untruncated edit payloads.

## Reading Deltas

- Delta values are `new - baseline`, rounded to at most 3 decimal places. Only selected metrics are included; an empty delta object does not guarantee bit-identical WAVs—pass `--pcm-check` to `report --compare`, `iterate --compare`, or `batch-ab` to verify sample-for-sample decoded PCM equality (`audio_identical`) across the rendered window.
- Writing to a parameter currently owned by a native macro stays legal (never mutating a shared macro silently) and emits a structured `OVERRIDDEN_BY_MACRO` warning; inspect compiled values and ownership anytime with `desk get FILE PATH --effective [--beat B]`.
- `master` reports changes in integrated LUFS, true peak, RMS, `safety_gain_db`, and relative band levels whose absolute change is at least `0.10 dB`. `sub_mono_safe` and `warnings` appear only when their state changes.
- `--focus` or `report --track` appends FX telemetry paired by FX ID (newly added/removed slots are marked `added` / `removed`). When both takes include full track analysis, channel RMS deltas are also reported. Querying a single `--fx` still retains the master delta. Full details live in each take's `report.json`.
- Comparisons require matching initial BPM, sample rate, bar range, frame count, and loop mode. Differing preroll lengths are flagged with `preroll_changed: true`. You are still responsible for ensuring the same content and tempo map are compared. Deltas are computed from raw renders before A/B loudness matching.

## Batch Auditions

```sh
desk batch-ab bass.json --variants '[{"tracks.Bass.fx.grit.drive":5},{"tracks.Bass.fx.cut.hz":45}]' --focus Bass -o sweep
desk report sweep/v2 --compare sweep/base --track Bass
```

- `sweep/base`, `sweep/v1`, `sweep/v2`, ... hold raw previews, settings, and reports. `sweep/batch.json` records `base_rev`, `selection`, `render_flags`, `named_variants`, and summaries. `sweep/v1.wav`, `sweep/v2.wav`, ... each play the baseline, a 0.5-second pause, and the variant at the project's native sample rate using the same loudness and true-peak matching as `desk ab` (loudness is matched within each pair; separate pair files may play at different levels).
- Within a batch, baseline audio and loudness are reused, and up to 256 MiB of processed PCM node references are kept in memory until the batch ends (this bound does not cap total process memory). Passing `--no-cache` skips node reuse. The default disk cache budget remains 1024 MiB per directory (see [docs/cache.md](cache.md)).
- Variants are pre-checked for compatible BPM, bar range, frame count, and sample rate before rendering. Batches stage into a temporary directory and abort publication if any variant is invalid (already-computed cache entries may still be reused). Freeze nondeterministic third-party plugins beforehand when strict A/B repeatability matters. Once you pick a winner, promote it directly via `desk iterate FILE --from-batch sweep --variant v2 -o promoted` (verifies `base_rev` and renders the deterministic unpaired mix).
