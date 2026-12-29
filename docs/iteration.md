# Fast Iteration and Batch A/B

## Choosing the Right Command

| Goal | Command | Project File |
|---|---|---|
| Apply a change and commit only if preview succeeds | `desk iterate FILE --edit JSON --compare A -o B` | Mutates on success; returns `backup` and new `rev` |
| Compare two existing renders | `desk report B --compare A [--track ID] [--fx FX]` | Read-only, no rendering |
| Audition multiple independent variants from one baseline | `desk batch-ab FILE --variants JSON -o DIR` | Read-only; writes matched A/B WAV pairs |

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

Query specific diagnostic views from any saved take without loading raw `report.json`: `desk report DIR --masking`, `--peaks`, `--bars`, `--tracks-summary`, or `--timing`.

## Reading Deltas

- Delta values are `new - baseline`, rounded to at most 3 decimal places. Only selected metrics are included; an empty delta object does not guarantee bit-identical WAVs.
- `master` reports changes in integrated LUFS, true peak, RMS, `safety_gain_db`, and relative band levels whose absolute change is at least `0.10 dB`. `sub_mono_safe` and `warnings` appear only when their state changes.
- `--focus` or `report --track` appends FX telemetry paired by FX ID (newly added/removed slots are marked `added` / `removed`). When both takes include full track analysis, channel RMS deltas are also reported. Querying a single `--fx` still retains the master delta. Full details live in each take's `report.json`.
- Comparisons require matching initial BPM, sample rate, bar range, frame count, and loop mode. Differing preroll lengths are flagged with `preroll_changed: true`. You are still responsible for ensuring the same content and tempo map are compared. Deltas are computed from raw renders before A/B loudness matching.

## Batch Auditions

```sh
desk batch-ab bass.json --variants '[{"tracks.Bass.fx.grit.drive":5},{"tracks.Bass.fx.cut.hz":45}]' --focus Bass -o sweep
desk report sweep/v2 --compare sweep/base --track Bass
```

- `sweep/base`, `sweep/v1`, `sweep/v2`, ... hold raw previews, settings, and reports. `sweep/batch.json` records all variant edit objects and summaries. `sweep/v1.wav`, `sweep/v2.wav`, ... each play the baseline, a 0.5-second pause, and the variant at the project's native sample rate using the same loudness and true-peak matching as `desk ab` (loudness is matched within each pair; separate pair files may play at different levels).
- Within a batch, baseline audio and loudness are reused, and up to 256 MiB of processed PCM node references are kept in memory until the batch ends (this bound does not cap total process memory). Passing `--no-cache` skips node reuse. The default disk cache budget remains 1024 MiB per directory (see [docs/cache.md](cache.md)).
- Variants are pre-checked for compatible BPM, bar range, frame count, and sample rate before rendering. Batches stage into a temporary directory and abort publication if any variant is invalid (already-computed cache entries may still be reused). Freeze nondeterministic third-party plugins beforehand when strict A/B repeatability matters. Once you pick a winner, pass its edit object from `batch.json` to `iterate` or `edit` together with the returned `rev`.
