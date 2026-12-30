# Render Cache and Range Previews

## Estimating Size and Invalidation

```sh
desk explain-cache song.json --changed Bass
desk explain-cache song.json --changed Kick --source
desk cache stats song.json
desk report takes/a --timing
desk cache prune song.json --max-mib 512
```

Each stereo frame stores two `f64` samples (16 bytes). At 48 kHz, one buffer uses ~44 MiB per minute. For example, a 23-second project with 28 post-fader nodes uses ~472 MiB; storing 19 dry instrument stems adds another ~320 MiB. Because source audio files may be mono, compressed, or lower bit depth, source file sizes do not directly predict cache size.

- `dry` caches rendered dry audio for instruments (`stack`, `sampler`, `modular`, `drum_rack`, and `clap`). `AudioClips` tracks skip dry caching and reference their source files directly while still contributing file hashes to downstream keys. `source_misses` counts all freshly rendered sources, including audio clips.
- `processed` caches post-FX/post-fader track, bus, and master audio plus telemetry (and pre-fader taps when required by sends or sidechains). `latency` caches probed plugin latency and tail metadata.
- Editing a channel's gain or FX invalidates that node and its downstream dependents; dry sends and dry sidechains from that track remain reusable. Editing notes, instrument specs, or source assets also invalidates dry dependents. Changing the bar range, tempo map, block size, or sample rate generates new keys. Old keys that have not been evicted remain reusable after restoring a snapshot.
- `explain-cache` estimates full-route PCM bytes without PDC padding, file headers, or telemetry overhead. `affected` assumes topology and latencies stay constant; check render output for exact hit/miss counts. `timing_ms` breaks down `asset_decode`, graph execution + cache, trim/safety/cleanup, encoding, and readback analysis (`cache.elapsed_ms` covers the first two stages).
- Nondeterministic third-party plugins may differ across cache misses. Use `desk freeze` to lock performances; the cache is not a substitute for saving projects or exported stems.

## Budget and Eviction

Sibling projects in the same directory share `.stemdesk-cache` (override with `--cache-dir DIR` in `render`, `freeze`, `iterate`, `batch-ab`, and `cache` commands; `view` uses the sibling cache and supports `--no-cache` and `--cache-mib`). `cache stats` counts valid versioned cache entries by file bytes, excluding temporary files, unrelated files, and filesystem overhead.

`render`, `view`, and `freeze` enforce a default 1024 MiB post-render budget (`--cache-mib 512` overrides a single run). New writes stay within the budget and LRU eviction runs at the end using file mtimes (cache read hits refresh mtimes). Concurrent writers, eviction failures, or in-flight files can temporarily exceed the target, and coarse filesystem mtime granularity affects eviction order. Very large projects may only fit a subset of nodes in cache.

`--no-cache` or `--cache-mib 0` skips all cache reads, writes, and eviction. `desk cache prune` is a dry run by default; pass `--apply` to delete selected entries (`--max-mib 0 --apply` selects all valid cache entries). Pruning touches only valid versioned cache files matching expected path depth and headers, skipping symlinks, temp files, and files modified during inspection. Never store user audio assets inside `.stemdesk-cache`.

## Comparing Range Renders

```sh
desk render song.json --preview --bars 3..5 --fast-range -o takes/sketch
desk report takes/sketch --timing
desk render song.json --preview --bars 3..5 --safety-gain-db -1.5 -o takes/check
```

Audio clips align to absolute timeline frames. When FX are present, range renders default to full history preroll so reverb, delay, and dynamics match the full mix. `--fast-range` estimates FX warmup instead (capped at 4 bars and 8 seconds), or use `--preroll-bars N` to set an explicit warmup. Notes overlapping the range start still warm up. `--fast-range` saves DSP work, though uncached source assets are still decoded; modulation, delay, and reverb tails may differ from a full render.

Excerpt peaks can differ from full-mix peaks. Passing the full-mix `safety_gain_db` via `--safety-gain-db` applies uniform attenuation for apples-to-apples comparison while still letting the master safety ceiling take priority if the excerpt peaks higher. Even with matched gain, lookahead, range-end padding, dither, and tails can cause tiny differences; for exact sample-for-sample excerpts, slice from a single full render.
