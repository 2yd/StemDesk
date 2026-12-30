#!/usr/bin/env python3
"""Event-aligned kick/bass handoff analysis recipe for StemDesk.

Zero external dependencies (Python 3 stdlib only). Reads a Format 2 StemDesk
project JSON and a render directory (or invokes `desk render`) to compute
objective low-band attack/body/tail levels, dip depth, recovery time, overlap
flags, and FX gain-reduction telemetry per kick onset, plus an optional
RMS-matched stereo A/B audition pair around a chosen kick event.

Aesthetic-neutral by design: reports objective measurements and a matched
audition slice without automatic EQ decisions or "winner" rankings.
"""

from __future__ import annotations

import argparse
import json
import math
import os
import shutil
import statistics
import struct
import subprocess
import sys
import tempfile
import wave
from pathlib import Path
from typing import Any


DB_FLOOR = -120.0
WAVE_FORMAT_PCM = 1
WAVE_FORMAT_IEEE_FLOAT = 3
WAVE_FORMAT_EXTENSIBLE = 0xFFFE


def amp_to_db(amp: float) -> float:
    if amp <= 1e-6:
        return DB_FLOOR
    return max(DB_FLOOR, 20.0 * math.log10(amp))


def db_to_amp(db: float) -> float:
    return 10.0 ** (db / 20.0)


def read_wav_stereo(path: Path) -> tuple[int, list[float], list[float]]:
    """Reads PCM (16/24/32-bit) or IEEE float (32-bit) mono/stereo WAV,
    including WAVE_FORMAT_EXTENSIBLE headers written by StemDesk (`hound`)."""
    raw = path.read_bytes()
    if len(raw) < 44 or raw[0:4] != b"RIFF" or raw[8:12] != b"WAVE":
        raise ValueError(f"Not a valid RIFF/WAVE file: {path}")

    pos = 12
    fmt_tag: int | None = None
    channels = 0
    sample_rate = 0
    bits_per_sample = 0
    data_bytes: bytes | None = None

    while pos + 8 <= len(raw):
        chunk_id = raw[pos : pos + 4]
        chunk_size = struct.unpack_from("<I", raw, pos + 4)[0]
        chunk_start = pos + 8
        chunk_end = min(len(raw), chunk_start + chunk_size)

        if chunk_id == b"fmt ":
            if chunk_end - chunk_start < 16:
                raise ValueError(f"Truncated fmt chunk in {path}")
            tag, channels, sample_rate, _byte_rate, _block_align, bits_per_sample = (
                struct.unpack_from("<HHIIHH", raw, chunk_start)
            )
            if tag == WAVE_FORMAT_EXTENSIBLE and chunk_end - chunk_start >= 40:
                sub_tag = struct.unpack_from("<H", raw, chunk_start + 24)[0]
                fmt_tag = sub_tag
            else:
                fmt_tag = tag
        elif chunk_id == b"data":
            data_bytes = raw[chunk_start:chunk_end]

        pos = chunk_start + chunk_size + (chunk_size & 1)

    if fmt_tag is None or data_bytes is None or channels not in (1, 2) or sample_rate <= 0:
        raise ValueError(f"Unsupported or incomplete WAV format in {path}")

    bytes_per_sample = bits_per_sample // 8
    frame_size = bytes_per_sample * channels
    if frame_size <= 0:
        raise ValueError(f"Invalid frame size in {path}")
    n_frames = len(data_bytes) // frame_size

    samples: list[float]
    if fmt_tag == WAVE_FORMAT_IEEE_FLOAT and bits_per_sample == 32:
        total = n_frames * channels
        samples = list(struct.unpack_from(f"<{total}f", data_bytes, 0))
    elif fmt_tag == WAVE_FORMAT_PCM and bits_per_sample == 16:
        total = n_frames * channels
        scale = 1.0 / 32768.0
        samples = [v * scale for v in struct.unpack_from(f"<{total}h", data_bytes, 0)]
    elif fmt_tag == WAVE_FORMAT_PCM and bits_per_sample == 24:
        scale = 1.0 / 8388608.0
        samples = []
        mv = memoryview(data_bytes)
        limit = n_frames * frame_size
        for off in range(0, limit, 3):
            b0 = mv[off]
            b1 = mv[off + 1]
            b2 = mv[off + 2]
            val = b0 | (b1 << 8) | (b2 << 16)
            if val & 0x800000:
                val -= 0x1000000
            samples.append(val * scale)
    elif fmt_tag == WAVE_FORMAT_PCM and bits_per_sample == 32:
        total = n_frames * channels
        scale = 1.0 / 2147483648.0
        samples = [v * scale for v in struct.unpack_from(f"<{total}i", data_bytes, 0)]
    else:
        raise ValueError(
            f"Unsupported WAV encoding (tag={fmt_tag}, bits={bits_per_sample}) in {path}"
        )

    if channels == 1:
        return sample_rate, samples, list(samples)
    left = samples[0::2]
    right = samples[1::2]
    return sample_rate, left, right


def write_wav_pcm24_stereo(path: Path, sample_rate: int, left: list[float], right: list[float]) -> None:
    """Writes a standard 24-bit PCM stereo WAV file exclusively (never overwrites existing files)."""
    n = min(len(left), len(right))
    out = bytearray(n * 6)
    scale = 8388608.0
    pos = 0
    for i in range(n):
        for s in (left[i], right[i]):
            q = int(round(max(-1.0, min(1.0, s)) * scale))
            if q > 8388607:
                q = 8388607
            elif q < -8388608:
                q = -8388608
            if q < 0:
                q += 0x1000000
            out[pos] = q & 0xFF
            out[pos + 1] = (q >> 8) & 0xFF
            out[pos + 2] = (q >> 16) & 0xFF
            pos += 3
    path.parent.mkdir(parents=True, exist_ok=True)
    flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL
    if hasattr(os, "O_BINARY"):
        flags |= os.O_BINARY
    fd = os.open(str(path), flags, 0o666)
    with os.fdopen(fd, "wb") as fh:
        with wave.open(fh, "wb") as wf:
            wf.setnchannels(2)
            wf.setsampwidth(3)
            wf.setframerate(sample_rate)
            wf.writeframes(bytes(out))


def butterworth_lp2(samples: list[float], cutoff_hz: float, sample_rate: int) -> list[float]:
    """Causal 2nd-order Butterworth low-pass biquad filter (Q = 1/sqrt(2))."""
    fc = max(10.0, min(cutoff_hz, 0.45 * sample_rate))
    w0 = 2.0 * math.pi * fc / float(sample_rate)
    cos_w0 = math.cos(w0)
    sin_w0 = math.sin(w0)
    alpha = sin_w0 / math.sqrt(2.0)

    b0 = (1.0 - cos_w0) * 0.5
    b1 = 1.0 - cos_w0
    b2 = b0
    a0 = 1.0 + alpha
    a1 = -2.0 * cos_w0
    a2 = 1.0 - alpha

    inv_a0 = 1.0 / a0
    b0 *= inv_a0
    b1 *= inv_a0
    b2 *= inv_a0
    a1 *= inv_a0
    a2 *= inv_a0

    out = [0.0] * len(samples)
    z1 = 0.0
    z2 = 0.0
    for i, x in enumerate(samples):
        y = b0 * x + z1
        z1 = b1 * x - a1 * y + z2
        z2 = b2 * x - a2 * y
        out[i] = y
    return out


def rms_of_slice(samples: list[float], start: int, end: int) -> float:
    lo = max(0, start)
    hi = min(len(samples), end)
    if hi <= lo:
        return 0.0
    acc = 0.0
    for i in range(lo, hi):
        v = samples[i]
        acc += v * v
    return math.sqrt(acc / float(hi - lo))


def stereo_rms(left: list[float], right: list[float]) -> float:
    n = min(len(left), len(right))
    if n == 0:
        return 0.0
    acc = 0.0
    for i in range(n):
        acc += left[i] * left[i] + right[i] * right[i]
    return math.sqrt(acc / float(2 * n))


def parse_time_sig(project: dict[str, Any]) -> float:
    ts = project.get("time_sig")
    if isinstance(ts, list) and len(ts) == 2:
        num, den = float(ts[0]), float(ts[1])
        if num > 0 and den > 0:
            return num * (4.0 / den)
    if isinstance(ts, str) and "/" in ts:
        parts = ts.split("/", 1)
        num, den = float(parts[0]), float(parts[1])
        if num > 0 and den > 0:
            return num * (4.0 / den)
    return 4.0


def tempo_points(project: dict[str, Any]) -> list[tuple[float, float, str]]:
    """Normalize the implicit initial tempo just as TempoMap.from_points does."""
    base_bpm = float(project["bpm"])
    tmap = project.get("tempo_map") or []
    pts: list[tuple[float, float, str]] = []
    for p in tmap:
        if isinstance(p, dict):
            pts.append(
                (
                    float(p.get("beat", 0.0)),
                    float(p.get("bpm", base_bpm)),
                    str(p.get("curve", "step")).lower(),
                )
            )
    pts.sort(key=lambda x: x[0])
    if not pts or pts[0][0] > 0.0:
        pts.insert(0, (0.0, base_bpm, "step"))

    return pts


def beat_to_seconds_fn(project: dict[str, Any]):
    pts = tempo_points(project)
    # Precompute cumulative segment start times
    seg_times = [0.0]
    for i in range(len(pts) - 1):
        b0, bpm0, curve = pts[i]
        b1, bpm1, _ = pts[i + 1]
        db = max(0.0, b1 - b0)
        if curve == "linear" and abs(bpm1 - bpm0) > 1e-9 and db > 0.0:
            dt = 60.0 * db * math.log(bpm1 / bpm0) / (bpm1 - bpm0)
        else:
            dt = 60.0 * db / bpm0
        seg_times.append(seg_times[-1] + dt)

    def convert(beat: float) -> float:
        b = max(0.0, beat)
        idx = 0
        for i in range(len(pts)):
            if pts[i][0] <= b:
                idx = i
            else:
                break
        b0, bpm0, curve = pts[idx]
        t0 = seg_times[idx]
        db = b - b0
        if idx + 1 < len(pts):
            b1, bpm1, _ = pts[idx + 1]
            span = b1 - b0
            if curve == "linear" and abs(bpm1 - bpm0) > 1e-9 and span > 0.0:
                bpm_cur = bpm0 + (bpm1 - bpm0) * (db / span)
                slope = (bpm1 - bpm0) / span
                return t0 + 60.0 * math.log(bpm_cur / bpm0) / slope
        return t0 + 60.0 * db / bpm0

    return convert


def _extract_note_entries_from_list(notes: list[Any]) -> list[tuple[float, float, float]]:
    """Extracts `(beat, duration_beats, probability)` tuples from Format 2 note arrays."""
    entries: list[tuple[float, float, float]] = []
    for item in notes:
        if isinstance(item, list) and len(item) >= 1:
            beat = float(item[0])
            dur = float(item[1]) if len(item) >= 2 else 0.25
            entries.append((beat, dur, 1.0))
        elif isinstance(item, dict) and "beat" in item:
            beat = float(item["beat"])
            dur = float(item.get("dur", 0.25))
            prob = float(item.get("probability", 1.0))
            entries.append((beat, dur, prob))
    return entries


def _parse_step_sequence(seq: str, step_beats: float) -> list[tuple[float, float, float]]:
    """Parses a StemDesk step-grid lane string, matching `stemdesk-schema/src/validate.rs`:
    strips ASCII whitespace and barlines (`|`) before indexing, ignores rests (`.`, `-`)
    and sustain ties (`~`), and emits onsets only for `X`, `x`, `o`, `g`."""
    chars = [ch for ch in seq if not ch.isspace() and ch != "|"]
    return [
        (idx * step_beats, step_beats, 1.0)
        for idx, ch in enumerate(chars)
        if ch in ("X", "x", "o", "g")
    ]


def _extract_pattern_notes(pattern: dict[str, Any]) -> tuple[list[tuple[float, float, float]], float]:
    entries: list[tuple[float, float, float]] = []
    if isinstance(pattern.get("notes"), list):
        entries.extend(_extract_note_entries_from_list(pattern["notes"]))
    steps = pattern.get("steps")
    if isinstance(steps, dict):
        step_beats = float(steps.get("step_beats", 0.25))
        lanes = steps.get("lanes")
        if isinstance(lanes, dict):
            for seq in lanes.values():
                if isinstance(seq, str):
                    entries.extend(_parse_step_sequence(seq, step_beats))
        grid = steps.get("grid")
        if isinstance(grid, str):
            entries.extend(_parse_step_sequence(grid, step_beats))
    length_beats = pattern.get("length_beats")
    if length_beats is not None:
        loop_len = float(length_beats)
    elif entries:
        loop_len = max(max(b + d for b, d, _ in entries), 1.0)
    else:
        loop_len = 4.0
    return entries, max(loop_len, 1e-6)


def _dedup_sorted_beats(beats: list[float]) -> list[float]:
    beats.sort()
    deduped: list[float] = []
    for b in beats:
        if not deduped or (b - deduped[-1]) > 1e-4:
            deduped.append(b)
    return deduped


def fetch_compiled_ir_onsets(
    desk_bin: str | None,
    project_path: Path,
    source_id: str,
) -> list[float] | None:
    """Queries `desk check <project> --track-onsets <source>` for exact compiled IR onsets.
    Returns `None` only if the binary is unavailable or predates `--track-onsets`, allowing
    clean fallback to the pure-Python parser. Raises on real project/track errors."""
    resolved = resolve_desk_bin(desk_bin)
    cmd = [resolved, "check", str(project_path), "--track-onsets", source_id]
    try:
        proc = subprocess.run(cmd, capture_output=True, text=True, check=False)
    except OSError:
        return None

    combined_err = (proc.stderr or "") + "\n" + (proc.stdout or "")
    if proc.returncode != 0:
        err_lower = combined_err.lower()
        # Older `desk` binary without `--track-onsets` flag -> fall back cleanly
        if "unexpected argument" in err_lower and "--track-onsets" in err_lower:
            return None
        if "unrecognized" in err_lower and "--track-onsets" in err_lower:
            return None
        # Real project validation or TRACK_NOT_FOUND error -> surface directly
        raise RuntimeError(
            f"desk check --track-onsets failed (exit {proc.returncode}): "
            f"{proc.stderr.strip() or proc.stdout.strip()}"
        )

    try:
        payload = json.loads(proc.stdout)
    except json.JSONDecodeError:
        return None

    result = payload.get("result") if isinstance(payload, dict) else None
    track_onsets = result.get("track_onsets") if isinstance(result, dict) else None
    if not isinstance(track_onsets, dict) or not isinstance(track_onsets.get("onsets_beats"), list):
        return None
    beats = [float(b) for b in track_onsets["onsets_beats"]]
    return _dedup_sorted_beats(beats)


def extract_source_event_beats(project: dict[str, Any], source_id: str) -> list[float]:
    """Pure-Python fallback parser for source track note onsets.
    Matches `stemdesk-schema` default inline `loop_beats = max(beat + dur).max(1.0)` and
    skips `probability <= 0.0`. Explicitly refuses stochastic/swung/humanized timing that
    requires compiled IR onsets (`desk check --track-onsets`)."""
    tracks = project.get("tracks")
    if not isinstance(tracks, dict) or source_id not in tracks:
        raise ValueError(f"Source track '{source_id}' not found in project tracks")
    track = tracks[source_id]
    if not isinstance(track, dict):
        raise ValueError(f"Track '{source_id}' is not an object")

    raw_beats: list[float] = []
    track_start = float(track.get("start", 0.0))

    if isinstance(track.get("notes"), list):
        for b, _d, prob in _extract_note_entries_from_list(track["notes"]):
            if prob <= 0.0:
                continue
            if prob < 1.0:
                raise ValueError(
                    f"Track '{source_id}' has stochastic note probability ({prob}); "
                    "compiled IR onsets via `desk check --track-onsets` are required."
                )
            raw_beats.append(track_start + b)

    patterns = project.get("patterns") if isinstance(project.get("patterns"), dict) else {}
    if isinstance(track.get("clips"), list):
        for clip_idx, clip in enumerate(track["clips"]):
            if not isinstance(clip, dict):
                continue
            if clip.get("midi_file"):
                raise ValueError(
                    f"Track '{source_id}' clip[{clip_idx}] uses midi_file; "
                    "compiled IR onsets via `desk check --track-onsets` are required."
                )
            swing = float(clip.get("swing", 0.0))
            if swing > 0.0:
                raise ValueError(
                    f"Track '{source_id}' clip[{clip_idx}] uses swing ({swing}); "
                    "compiled IR onsets via `desk check --track-onsets` are required."
                )
            humanize = clip.get("humanize")
            if isinstance(humanize, dict) and float(humanize.get("timing_ms", 0.0)) > 0.0:
                raise ValueError(
                    f"Track '{source_id}' clip[{clip_idx}] uses humanize.timing_ms > 0; "
                    "compiled IR onsets via `desk check --track-onsets` are required."
                )

            start_beat = float(clip.get("start_beat", 0.0))
            repeat = max(1, int(clip.get("repeat", 1)))
            local_entries: list[tuple[float, float, float]] = []
            default_loop = 1.0
            pat_name = clip.get("pattern")
            if isinstance(pat_name, str):
                if pat_name not in patterns:
                    raise ValueError(
                        f"Pattern '{pat_name}' referenced by track '{source_id}' clip[{clip_idx}] not found"
                    )
                local_entries, default_loop = _extract_pattern_notes(patterns[pat_name])
            elif isinstance(clip.get("notes"), list):
                local_entries = _extract_note_entries_from_list(clip["notes"])
                if local_entries:
                    max_end = max(b + d for b, d, _ in local_entries)
                    default_loop = max(max_end, 1.0)
            loop_beats = float(clip.get("loop_beats", default_loop))

            active_local_beats: list[float] = []
            for b, _d, prob in local_entries:
                if prob <= 0.0:
                    continue
                if prob < 1.0:
                    raise ValueError(
                        f"Track '{source_id}' clip[{clip_idx}] has stochastic note probability ({prob}); "
                        "compiled IR onsets via `desk check --track-onsets` are required."
                    )
                active_local_beats.append(b)

            for r in range(repeat):
                rep_offset = start_beat + r * loop_beats
                for lb in active_local_beats:
                    raw_beats.append(rep_offset + lb)

    return _dedup_sorted_beats(raw_beats)


def parse_bar_range_arg(spec: str) -> tuple[int, int]:
    if ".." not in spec:
        raise ValueError(f"Expected bar range 'START..END', got '{spec}'")
    a_str, b_str = spec.split("..", 1)
    start_bar = int(a_str)
    end_bar = int(b_str)
    if start_bar < 1 or end_bar <= start_bar:
        raise ValueError(f"Invalid bar range '{spec}' (must be 1-based half-open start < end)")
    return start_bar, end_bar


def locate_stem_wav(render_dir: Path, channel_id: str) -> Path:
    candidates = [
        render_dir / "tracks" / f"{channel_id}.wav",
        render_dir / "buses" / f"{channel_id}.wav",
        render_dir / "stems" / f"{channel_id}.wav",
    ]
    for p in candidates:
        if p.is_file():
            return p
    tried = ", ".join(str(c) for c in candidates)
    raise FileNotFoundError(
        f"Stem WAV for '{channel_id}' not found in {render_dir} (checked: {tried}). "
        "Ensure render was run without --preview / --mix-only."
    )


def resolve_desk_bin(explicit: str | None) -> str:
    if explicit:
        return explicit
    repo_rel = Path(__file__).resolve().parent.parent / "target" / "release" / "desk"
    if repo_rel.is_file() and os.access(repo_rel, os.X_OK):
        return str(repo_rel)
    found = shutil.which("desk")
    if found:
        return found
    return "desk"


def run_desk_render(
    desk_bin: str,
    project_path: Path,
    out_dir: Path,
    bars_arg: str | None,
) -> None:
    cmd = [desk_bin, "render", str(project_path), "-o", str(out_dir)]
    if bars_arg:
        cmd.extend(["--bars", bars_arg])
    proc = subprocess.run(cmd, capture_output=True, text=True, check=False)
    if proc.returncode != 0:
        raise RuntimeError(
            f"desk render failed (exit {proc.returncode}): {proc.stderr.strip() or proc.stdout.strip()}"
        )


def collect_protected_inputs(
    project_path: Path,
    render_dir: Path,
    compare_dir: Path | None,
) -> tuple[set[Path], set[tuple[int, int]]]:
    protected_paths: set[Path] = set()
    protected_inodes: set[tuple[int, int]] = set()

    def register(p: Path) -> None:
        protected_paths.add(p.resolve())
        try:
            st = os.stat(p)
            protected_inodes.add((st.st_dev, st.st_ino))
        except OSError:
            pass

    register(project_path)
    for d in [render_dir, compare_dir]:
        if d is None or not d.exists():
            continue
        for p in d.rglob("*.wav"):
            register(p)
        for sub in ("mix.wav", "report.json", "settings.json"):
            register(d / sub)
    return protected_paths, protected_inodes


def ensure_safe_audition_out_path(
    out_path: Path,
    protected_paths: set[Path],
    protected_inodes: set[tuple[int, int]],
) -> None:
    resolved = out_path.resolve()
    if resolved in protected_paths:
        raise ValueError(
            f"Refusing to overwrite input file with --audition-out: {out_path} ({resolved})"
        )
    if out_path.exists() or out_path.is_symlink():
        try:
            st = os.stat(out_path)
            if (st.st_dev, st.st_ino) in protected_inodes:
                raise ValueError(
                    f"Refusing to overwrite input file alias (hard link / symlink) with --audition-out: {out_path}"
                )
        except OSError:
            pass
        raise FileExistsError(
            f"Refusing to overwrite existing file at --audition-out: {out_path}"
        )


def compute_recovery_ms(
    low_mono: list[float],
    s0: int,
    sr: int,
    window_ms: float,
    tail_ref_db: float,
) -> float:
    """Computes recovery time in ms from the post-onset low-band envelope minimum
    until the envelope rises within 1.5 dB of `tail_ref_db`."""
    win_ms = max(20.0, window_ms)
    hop_ms = 2.0
    env_win_samps = max(8, int(round(0.010 * sr)))
    half_win = env_win_samps // 2

    times_ms: list[float] = []
    env_dbs: list[float] = []
    t = 0.0
    while t <= win_ms + 1e-9:
        center = s0 + int(round(t * 0.001 * sr))
        r = rms_of_slice(low_mono, center - half_win, center + half_win)
        times_ms.append(t)
        env_dbs.append(amp_to_db(r))
        t += hop_ms

    if not env_dbs:
        return 0.0

    # Locate deepest dip within the first 100 ms (or full window if shorter)
    search_end_idx = 0
    min_search_ms = min(100.0, win_ms)
    for idx, tm in enumerate(times_ms):
        if tm <= min_search_ms + 1e-9:
            search_end_idx = idx
    min_idx = min(range(search_end_idx + 1), key=lambda i: env_dbs[i])

    target_db = tail_ref_db - 1.5
    if env_dbs[min_idx] >= target_db:
        return 0.0

    for idx in range(min_idx + 1, len(env_dbs)):
        if env_dbs[idx] >= target_db:
            return round(times_ms[idx] - times_ms[min_idx], 2)

    return round(times_ms[-1] - times_ms[min_idx], 2)


def extract_fx_telemetry(
    report: dict[str, Any], target_id: str, fx_id: str | None
) -> list[dict[str, Any]]:
    raw_map = report.get("fx_telemetry")
    if not isinstance(raw_map, dict):
        return []
    entries = raw_map.get(target_id)
    if not isinstance(entries, list):
        return []
    out: list[dict[str, Any]] = []
    for item in entries:
        if not isinstance(item, dict):
            continue
        if fx_id is not None and item.get("fx_id") != fx_id:
            continue
        rec: dict[str, Any] = {
            "fx_id": item.get("fx_id"),
            "fx_type": item.get("fx_type"),
            "bypassed": bool(item.get("bypassed", False)),
        }
        for k in (
            "max_gr_db",
            "avg_gr_db",
            "active_ratio",
            "input_rms_dbfs",
            "output_rms_dbfs",
            "latency_samples",
        ):
            if k in item and item[k] is not None:
                rec[k] = item[k]
        out.append(rec)
    if fx_id is not None and not out:
        raise ValueError(
            f"FX '{fx_id}' not found in report.json fx_telemetry for target '{target_id}'"
        )
    return out


def summarize_events(events: list[dict[str, Any]]) -> dict[str, Any] | None:
    if not events:
        return None
    return {
        "count": len(events),
        "median_attack_low_db": round(
            statistics.median(e["attack_low_db"] for e in events), 2
        ),
        "median_body_low_db": round(
            statistics.median(e["body_low_db"] for e in events), 2
        ),
        "median_tail_low_db": round(
            statistics.median(e["tail_low_db"] for e in events), 2
        ),
        "median_dip_db": round(statistics.median(e["dip_db"] for e in events), 2),
        "median_recovery_ms": round(
            statistics.median(e["recovery_ms"] for e in events), 2
        ),
        "max_recovery_ms": round(max(e["recovery_ms"] for e in events), 2),
        "max_attack_low_db": round(max(e["attack_low_db"] for e in events), 2),
    }


def apply_fade(left: list[float], right: list[float], fade_samples: int) -> None:
    n = min(len(left), len(right))
    f = min(fade_samples, n // 2)
    if f <= 0:
        return
    for i in range(f):
        g = i / float(f)
        left[i] *= g
        right[i] *= g
        j = n - 1 - i
        left[j] *= g
        right[j] *= g


def _read_render_start_bar(report: dict[str, Any]) -> int:
    rr = report.get("render_range")
    if isinstance(rr, dict) and rr.get("start_bar") is not None:
        return int(rr["start_bar"])
    cov = report.get("coverage")
    if isinstance(cov, dict):
        br = cov.get("bar_range")
        if isinstance(br, list) and len(br) >= 1:
            return int(br[0])
    return 1


def take_settings(
    render_dir: Path, project_path: Path, desk_bin: str | None,
) -> tuple[Path, dict[str, Any]]:
    """Use the saved performance, even if the live project has since been edited."""
    settings = render_dir / "settings.json"
    if settings.is_file():
        return settings, json.loads(settings.read_text(encoding="utf-8"))

    # A partial copy without settings can still be identified by its take revision.
    receipt = render_dir / "take.json"
    if receipt.is_file():
        rev = json.loads(receipt.read_text(encoding="utf-8")).get("current_rev")
        if rev:
            check = subprocess.run(
                [resolve_desk_bin(desk_bin), "check", str(project_path)],
                capture_output=True, text=True, check=True,
            )
            if json.loads(check.stdout)["result"]["rev"] == rev:
                return project_path, json.loads(project_path.read_text(encoding="utf-8"))
    raise ValueError(
        f"Cannot verify timing for {render_dir}: restore its settings.json or render a new take"
    )


def check_timelines(a: dict[str, Any], b: dict[str, Any]) -> None:
    if (
        a.get("time_sig", [4, 4]) != b.get("time_sig", [4, 4])
        or tempo_points(a) != tempo_points(b)
    ):
        raise ValueError(
            "Incompatible A/B timelines: render both takes with the same meter and tempo map"
        )


def _load_render_mix_with_project_span(
    render_dir: Path,
    label: str,
    b2s,
    beats_per_bar: float,
) -> tuple[float, float, int, list[float], list[float]]:
    report_path = render_dir / "report.json"
    if not report_path.is_file():
        raise FileNotFoundError(f"Missing report.json in {label}: {report_path}")
    mix_path = render_dir / "mix.wav"
    if not mix_path.is_file():
        raise FileNotFoundError(f"Missing mix.wav in {label}: {mix_path}")

    report = json.loads(report_path.read_text(encoding="utf-8"))
    start_bar = _read_render_start_bar(report)
    start_s = b2s((start_bar - 1) * beats_per_bar)
    sr, left, right = read_wav_stereo(mix_path)
    if not left:
        raise ValueError(f"Empty mix.wav in {label}: {mix_path}")
    end_s = start_s + len(left) / float(sr)
    return start_s, end_s, sr, left, right


def build_audition_pair(
    render_dir_a: Path,
    render_dir_b: Path,
    out_path: Path,
    event: dict[str, Any],
    event_time_exact_s: float,
    event_selection: str,
    b2s,
    beats_per_bar: float,
    protected_paths: set[Path],
    protected_inodes: set[tuple[int, int]],
) -> dict[str, Any]:
    ensure_safe_audition_out_path(out_path, protected_paths, protected_inodes)

    a_start_s, a_end_s, sr_a, l_a, r_a = _load_render_mix_with_project_span(
        render_dir_a, "--render-dir", b2s, beats_per_bar
    )
    b_start_s, b_end_s, sr_b, l_b, r_b = _load_render_mix_with_project_span(
        render_dir_b, "--compare-dir", b2s, beats_per_bar
    )
    if sr_a != sr_b:
        raise ValueError(
            f"Sample rate mismatch between --render-dir ({sr_a} Hz) and --compare-dir ({sr_b} Hz)"
        )
    sr = sr_a

    # Align audition window independently by project time across A and B
    t_ev = float(event_time_exact_s)
    common_start_s = max(a_start_s, b_start_s)
    common_end_s = min(a_end_s, b_end_s)
    if common_end_s - common_start_s < 0.05:
        raise ValueError(
            f"Disjoint or insufficient A/B render ranges for audition pair: "
            f"A=[{a_start_s:.3f}s, {a_end_s:.3f}s], B=[{b_start_s:.3f}s, {b_end_s:.3f}s]"
        )
    if t_ev < common_start_s - 1e-6 or t_ev > common_end_s - 0.05:
        raise ValueError(
            f"Selected audition event at project time {t_ev:.3f}s (beat {event['beat']}) is outside "
            f"common A/B project range [{common_start_s:.3f}s, {common_end_s:.3f}s] "
            f"(A=[{a_start_s:.3f}s, {a_end_s:.3f}s], B=[{b_start_s:.3f}s, {b_end_s:.3f}s])"
        )

    pre_s = 0.15
    post_s = 0.65
    win_start_s = max(common_start_s, t_ev - pre_s)
    win_end_s = min(common_end_s, t_ev + post_s)
    if win_end_s - win_start_s < 0.05:
        raise ValueError(
            f"Aligned audition window around {t_ev:.3f}s is too short "
            f"([{win_start_s:.3f}s, {win_end_s:.3f}s])"
        )

    offset_a_s = win_start_s - a_start_s
    offset_b_s = win_start_s - b_start_s
    start_a = int(round(offset_a_s * sr))
    start_b = int(round(offset_b_s * sr))
    end_a = min(len(l_a), int(round((win_end_s - a_start_s) * sr)))
    end_b = min(len(l_b), int(round((win_end_s - b_start_s) * sr)))
    win_frames = min(end_a - start_a, end_b - start_b)
    if (
        start_a < 0
        or start_b < 0
        or win_frames <= 0
        or start_a + win_frames > len(l_a)
        or start_b + win_frames > len(l_b)
    ):
        raise ValueError(
            f"Aligned audition slice out of WAV bounds: "
            f"A[{start_a}:{start_a + win_frames}]/{len(l_a)}, "
            f"B[{start_b}:{start_b + win_frames}]/{len(l_b)}"
        )

    slice_la = list(l_a[start_a : start_a + win_frames])
    slice_ra = list(r_a[start_a : start_a + win_frames])
    slice_lb = list(l_b[start_b : start_b + win_frames])
    slice_rb = list(r_b[start_b : start_b + win_frames])

    fade_samps = max(16, int(round(0.010 * sr)))
    apply_fade(slice_la, slice_ra, fade_samps)
    apply_fade(slice_lb, slice_rb, fade_samps)

    rms_a = stereo_rms(slice_la, slice_ra)
    rms_b = stereo_rms(slice_lb, slice_rb)

    # Match RMS to the quieter half (capped to avoid clipping > -0.5 dBFS)
    if rms_a > 1e-9 and rms_b > 1e-9:
        target_rms = min(rms_a, rms_b)
        gain_a = target_rms / rms_a
        gain_b = target_rms / rms_b
    else:
        gain_a = 1.0
        gain_b = 1.0

    # Uniform safety headroom if either matched half would clip above -0.5 dBFS
    peak_a = max((abs(v) for v in slice_la + slice_ra), default=0.0) * gain_a
    peak_b = max((abs(v) for v in slice_lb + slice_rb), default=0.0) * gain_b
    max_peak = max(peak_a, peak_b)
    ceil = db_to_amp(-0.5)
    if max_peak > ceil and max_peak > 0.0:
        trim = ceil / max_peak
        gain_a *= trim
        gain_b *= trim

    slice_la = [v * gain_a for v in slice_la]
    slice_ra = [v * gain_a for v in slice_ra]
    slice_lb = [v * gain_b for v in slice_lb]
    slice_rb = [v * gain_b for v in slice_rb]

    gap_s = 0.20
    gap_n = int(round(gap_s * sr))
    gap = [0.0] * gap_n

    out_l = slice_la + gap + slice_lb
    out_r = slice_ra + gap + slice_rb
    write_wav_pcm24_stereo(out_path, sr, out_l, out_r)

    matched_rms_a = stereo_rms(slice_la, slice_ra)
    matched_rms_b = stereo_rms(slice_lb, slice_rb)
    window_s = round(win_frames / float(sr), 4)

    return {
        "path": str(out_path),
        "event_selection": event_selection,
        "event_index": event["index"],
        "event_beat": event["beat"],
        "event_time_s": event["time_s"],
        "window_start_s": round(win_start_s, 4),
        "window_end_s": round(win_end_s, 4),
        "window_s": window_s,
        "gap_s": gap_s,
        "offset_a_s": round(offset_a_s, 4),
        "offset_b_s": round(offset_b_s, 4),
        "range_a_s": [round(a_start_s, 4), round(a_end_s, 4)],
        "range_b_s": [round(b_start_s, 4), round(b_end_s, 4)],
        "sample_rate": sr,
        "rms_a_dbfs": round(amp_to_db(matched_rms_a), 2),
        "rms_b_dbfs": round(amp_to_db(matched_rms_b), 2),
        "gain_match_db_a": round(amp_to_db(gain_a) if gain_a > 0 else DB_FLOOR, 2),
        "gain_match_db_b": round(amp_to_db(gain_b) if gain_b > 0 else DB_FLOOR, 2),
    }


def analyze_handoff(args: argparse.Namespace) -> dict[str, Any]:
    project_path = Path(args.project)
    if not project_path.is_file():
        raise FileNotFoundError(f"Project file not found: {project_path}")

    tmp_dir_obj: tempfile.TemporaryDirectory[str] | None = None
    try:
        if args.render_dir:
            render_dir = Path(args.render_dir)
            if not render_dir.is_dir():
                raise FileNotFoundError(f"Render directory not found: {render_dir}")
        else:
            tmp_dir_obj = tempfile.TemporaryDirectory(prefix="stemdesk_handoff_")
            render_dir = Path(tmp_dir_obj.name) / "render"
            desk_bin = resolve_desk_bin(args.desk_bin)
            run_desk_render(desk_bin, project_path, render_dir, args.bars)

        compare_dir = Path(args.compare_dir) if args.compare_dir else None
        if compare_dir is not None and not compare_dir.is_dir():
            raise FileNotFoundError(f"Compare directory not found: {compare_dir}")

        if args.audition_out and compare_dir is None:
            raise ValueError("--audition-out requires --compare-dir")

        protected_paths, protected_inodes = collect_protected_inputs(
            project_path, render_dir, compare_dir
        )
        if args.audition_out:
            ensure_safe_audition_out_path(
                Path(args.audition_out), protected_paths, protected_inodes
            )

        report_path = render_dir / "report.json"
        if not report_path.is_file():
            raise FileNotFoundError(f"report.json not found in {render_dir}")
        report = json.loads(report_path.read_text(encoding="utf-8"))

        timing_path, project = take_settings(render_dir, project_path, args.desk_bin)
        if args.audition_out and compare_dir is not None:
            _, comparison = take_settings(compare_dir, project_path, args.desk_bin)
            check_timelines(project, comparison)

        target_wav = locate_stem_wav(render_dir, args.target)
        sr, tgt_l, tgt_r = read_wav_stereo(target_wav)
        n_frames = len(tgt_l)
        if n_frames == 0:
            raise ValueError(f"Target stem WAV is empty: {target_wav}")
        tgt_mono = [0.5 * (tgt_l[i] + tgt_r[i]) for i in range(n_frames)]
        low_mono = butterworth_lp2(tgt_mono, args.low_hz, sr)

        # Optional kick stem verification
        src_mono: list[float] | None = None
        src_wav_path = render_dir / "tracks" / f"{args.source}.wav"
        if src_wav_path.is_file():
            sr_s, sl, sr_r = read_wav_stereo(src_wav_path)
            if sr_s == sr and len(sl) == n_frames:
                src_mono = [0.5 * (sl[i] + sr_r[i]) for i in range(n_frames)]

        beats_per_bar = parse_time_sig(project)
        b2s = beat_to_seconds_fn(project)

        # Align WAV frame 0 to rendered start bar
        rr = report.get("render_range") or {}
        render_start_bar = _read_render_start_bar(report)
        cov = report.get("coverage") if isinstance(report.get("coverage"), dict) else {}
        cov_br = cov.get("bar_range") if isinstance(cov, dict) else None
        if rr.get("end_bar") is not None:
            render_end_bar = int(rr["end_bar"])
        elif isinstance(cov_br, list) and len(cov_br) >= 2:
            render_end_bar = int(cov_br[1])
        else:
            render_end_bar = int(project.get("bars", 1)) + 1
        render_start_beat = (render_start_bar - 1) * beats_per_bar
        render_start_s = b2s(render_start_beat)
        wav_duration_s = n_frames / float(sr)

        if args.bars:
            req_start_bar, req_end_bar = parse_bar_range_arg(args.bars)
            win_start_beat = (req_start_bar - 1) * beats_per_bar
            win_end_beat = (req_end_bar - 1) * beats_per_bar
        else:
            win_start_beat = render_start_beat
            win_end_beat = (render_end_bar - 1) * beats_per_bar

        compiled_beats = fetch_compiled_ir_onsets(args.desk_bin, timing_path, args.source)
        if compiled_beats is not None:
            all_source_beats = compiled_beats
            onset_source = "compiled_ir"
        else:
            all_source_beats = extract_source_event_beats(project, args.source)
            onset_source = "parsed_json"
        selected_beats = [
            b for b in all_source_beats if win_start_beat - 1e-6 <= b < win_end_beat - 1e-6
        ]

        # Convert to (beat, project_time_s, wav_time_s) within rendered WAV bounds
        raw_events: list[tuple[float, float, float]] = []
        for b in selected_beats:
            t_proj = b2s(b)
            t_wav = t_proj - render_start_s
            if -1e-6 <= t_wav < wav_duration_s - 0.010:
                raw_events.append((b, t_proj, max(0.0, t_wav)))

        if not raw_events:
            raise ValueError(
                f"No kick events found for source '{args.source}' in analyzed window "
                f"(beats [{win_start_beat:.2f}, {win_end_beat:.2f}))"
            )

        overlap_ms = float(args.overlap_window_ms)
        n_35ms = max(1, int(round(0.035 * sr)))
        n_120ms = max(n_35ms + 1, int(round(0.120 * sr)))

        events: list[dict[str, Any]] = []
        event_exact_times_s: list[float] = []
        overlapping_events: list[dict[str, Any]] = []

        for idx, (beat, t_proj, t_wav) in enumerate(raw_events):
            prev_ioi_ms = (
                round((t_proj - raw_events[idx - 1][1]) * 1000.0, 2) if idx > 0 else None
            )
            next_ioi_ms = (
                round((raw_events[idx + 1][1] - t_proj) * 1000.0, 2)
                if idx + 1 < len(raw_events)
                else None
            )
            is_overlap = (prev_ioi_ms is not None and prev_ioi_ms < overlap_ms) or (
                next_ioi_ms is not None and next_ioi_ms < overlap_ms
            )

            s0 = int(round(t_wav * sr))
            avail_ms = (n_frames - s0) * 1000.0 / float(sr)
            max_window_ms = min(overlap_ms, avail_ms)
            if next_ioi_ms is not None:
                max_window_ms = min(max_window_ms, max(35.0, next_ioi_ms - 10.0))

            # Full recovery scan window extends up to 500 ms (or next onset - 10 ms) so slow
            # sidechain releases (> 150 ms) that are still ducked at 250 ms measure true recovery.
            rec_window_ms = min(500.0, avail_ms)
            if next_ioi_ms is not None:
                rec_window_ms = min(rec_window_ms, max(35.0, next_ioi_ms - 10.0))

            attack_end = min(n_frames, s0 + n_35ms)
            body_end = min(n_frames, s0 + min(n_120ms, int(round(max_window_ms * 0.001 * sr))))
            tail_end = min(n_frames, s0 + int(round(max_window_ms * 0.001 * sr)))

            attack_db = round(amp_to_db(rms_of_slice(low_mono, s0, attack_end)), 2)
            body_db = round(amp_to_db(rms_of_slice(low_mono, attack_end, max(attack_end + 1, body_end))), 2)
            if tail_end > s0 + n_120ms:
                tail_db = round(amp_to_db(rms_of_slice(low_mono, s0 + n_120ms, tail_end)), 2)
            else:
                # Severely overlapped hit shorter than 120 ms: use late portion of available window
                late_start = s0 + max(1, (tail_end - s0) // 2)
                tail_db = round(amp_to_db(rms_of_slice(low_mono, late_start, max(late_start + 1, tail_end))), 2)

            # Local baseline reference: max of [120, tail_end], late pre-next-hit tail, and
            # pre-onset window [-70ms, -10ms] (when previous hit is not overlapping).
            baseline_candidates = [tail_db]
            if rec_window_ms > max_window_ms + 20.0:
                late_lo = s0 + int(round(max(120.0, rec_window_ms - 100.0) * 0.001 * sr))
                late_hi = min(n_frames, s0 + int(round(rec_window_ms * 0.001 * sr)))
                if late_hi > late_lo:
                    baseline_candidates.append(round(amp_to_db(rms_of_slice(low_mono, late_lo, late_hi)), 2))
            if (prev_ioi_ms is None or prev_ioi_ms >= overlap_ms) and s0 >= int(round(0.080 * sr)):
                pre_lo = s0 - int(round(0.070 * sr))
                pre_hi = s0 - int(round(0.010 * sr))
                if pre_hi > pre_lo:
                    baseline_candidates.append(round(amp_to_db(rms_of_slice(low_mono, pre_lo, pre_hi)), 2))
            baseline_db = max(baseline_candidates)

            dip_db = round(baseline_db - attack_db, 2)
            rec_ms = compute_recovery_ms(low_mono, s0, sr, rec_window_ms, baseline_db)

            ev_record: dict[str, Any] = {
                "index": idx,
                "beat": round(beat, 4),
                "time_s": round(t_proj, 4),
                "wav_time_s": round(t_wav, 4),
                "overlapping": is_overlap,
                "prev_ioi_ms": prev_ioi_ms,
                "next_ioi_ms": next_ioi_ms,
                "attack_low_db": attack_db,
                "body_low_db": body_db,
                "tail_low_db": tail_db,
                "dip_db": dip_db,
                "recovery_ms": rec_ms,
            }
            if src_mono is not None:
                k_lo = max(0, s0 - int(round(0.005 * sr)))
                k_hi = min(n_frames, s0 + int(round(0.025 * sr)))
                k_peak = max((abs(src_mono[k]) for k in range(k_lo, k_hi)), default=0.0)
                ev_record["source_peak_dbfs"] = round(amp_to_db(k_peak), 2)

            events.append(ev_record)
            event_exact_times_s.append(t_proj)
            if is_overlap:
                overlapping_events.append(
                    {
                        "index": idx,
                        "beat": ev_record["beat"],
                        "time_s": ev_record["time_s"],
                        "prev_ioi_ms": prev_ioi_ms,
                        "next_ioi_ms": next_ioi_ms,
                    }
                )

        clean_events = [e for e in events if not e["overlapping"]]
        pool = clean_events if clean_events else events

        med_rec = statistics.median(e["recovery_ms"] for e in pool)
        med_att = statistics.median(e["attack_low_db"] for e in pool)
        median_event = min(
            pool,
            key=lambda e: (
                abs(e["recovery_ms"] - med_rec),
                abs(e["attack_low_db"] - med_att),
                e["index"],
            ),
        )
        # Objective worst event: longest recovery_ms (tie-break highest attack_low_db)
        worst_event = max(
            pool,
            key=lambda e: (e["recovery_ms"], e["attack_low_db"], -e["index"]),
        )

        fx_tel = extract_fx_telemetry(report, args.target, args.fx)

        result: dict[str, Any] = {
            "source": args.source,
            "target": args.target,
            "onset_source": onset_source,
            "sample_rate": sr,
            "low_hz": float(args.low_hz),
            "overlap_window_ms": overlap_ms,
            "event_count": len(events),
            "overlapping_hit_count": len(overlapping_events),
            "overlapping_events": overlapping_events,
            "median_event": median_event,
            "worst_event": worst_event,
            "summary": {
                "all_events": summarize_events(events),
                "non_overlapping_events": summarize_events(clean_events),
                "fx_telemetry": fx_tel,
            },
        }

        if args.audition_out and compare_dir is not None:
            chosen = worst_event if args.audition_event == "worst" else median_event
            result["audition_pair"] = build_audition_pair(
                render_dir,
                compare_dir,
                Path(args.audition_out),
                chosen,
                event_exact_times_s[chosen["index"]],
                args.audition_event,
                b2s,
                beats_per_bar,
                protected_paths,
                protected_inodes,
            )

        return result
    finally:
        if tmp_dir_obj is not None:
            tmp_dir_obj.cleanup()


def build_parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(
        description="Event-aligned kick/bass low-band handoff analyzer (stdlib-only recipe)."
    )
    p.add_argument("--project", required=True, help="Path to Format 2 StemDesk project JSON")
    p.add_argument("--source", required=True, help="Explicit kick/trigger track ID")
    p.add_argument("--target", required=True, help="Explicit bass/target track or bus ID")
    p.add_argument(
        "--render-dir",
        help="Existing `desk render` output directory (if omitted, runs `desk render` into a temp dir)",
    )
    p.add_argument(
        "--desk-bin",
        help="Path to `desk` CLI binary (defaults to ./target/release/desk or PATH)",
    )
    p.add_argument("--bars", help="Optional 1-based half-open bar range, e.g. 1..5")
    p.add_argument(
        "--fx",
        help="Optional explicit FX ID inside report.json fx_telemetry.<target>",
    )
    p.add_argument(
        "--compare-dir",
        help="Second `desk render` output directory for RMS-matched A/B audition pair",
    )
    p.add_argument(
        "--audition-out",
        help="Output stereo WAV path for RMS-matched A/B audition pair (refuses overwriting inputs)",
    )
    p.add_argument(
        "--audition-event",
        choices=("worst", "median"),
        default="worst",
        help="Which kick event centers the A/B audition pair (default: worst)",
    )
    p.add_argument(
        "--overlap-window-ms",
        type=float,
        default=250.0,
        help="Inter-onset threshold in ms below which adjacent hits are flagged overlapping (default: 250.0)",
    )
    p.add_argument(
        "--low-hz",
        type=float,
        default=150.0,
        help="2nd-order Butterworth low-pass cutoff in Hz for low-band bass energy (default: 150.0)",
    )
    p.add_argument(
        "--json",
        action="store_true",
        default=True,
        help="Emit compact JSON to stdout (default behavior)",
    )
    return p


def main(argv: list[str] | None = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)
    try:
        report = analyze_handoff(args)
    except Exception as exc:
        err = {"ok": False, "error": str(exc)}
        print(json.dumps(err, indent=2), file=sys.stderr)
        return 1
    print(json.dumps(report, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
