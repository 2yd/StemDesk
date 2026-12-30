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


def beat_to_seconds_fn(project: dict[str, Any], fallback_bpm: float):
    """Returns a beat -> seconds converter supporting constant BPM and Format 2 tempo_map."""
    base_bpm = float(project.get("bpm", fallback_bpm))
    tmap = project.get("tempo_map")
    if not isinstance(tmap, list) or not tmap:
        sec_per_beat = 60.0 / base_bpm
        return lambda b: max(0.0, b) * sec_per_beat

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


def _extract_note_beats_from_list(notes: list[Any]) -> list[float]:
    beats: list[float] = []
    for item in notes:
        if isinstance(item, list) and len(item) >= 1:
            beats.append(float(item[0]))
        elif isinstance(item, dict) and "beat" in item:
            beats.append(float(item["beat"]))
    return beats


def _parse_step_sequence(seq: str, step_beats: float) -> list[float]:
    """Parses a StemDesk step-grid lane string, matching `stemdesk-schema/src/validate.rs`:
    strips ASCII whitespace and barlines (`|`) before indexing, ignores rests (`.`, `-`)
    and sustain ties (`~`), and emits onsets only for `X`, `x`, `o`, `g`."""
    chars = [ch for ch in seq if not ch.isspace() and ch != "|"]
    return [idx * step_beats for idx, ch in enumerate(chars) if ch in ("X", "x", "o", "g")]


def _extract_pattern_notes(pattern: dict[str, Any]) -> tuple[list[float], float]:
    beats: list[float] = []
    if isinstance(pattern.get("notes"), list):
        beats.extend(_extract_note_beats_from_list(pattern["notes"]))
    steps = pattern.get("steps")
    if isinstance(steps, dict):
        step_beats = float(steps.get("step_beats", 0.25))
        lanes = steps.get("lanes")
        if isinstance(lanes, dict):
            for seq in lanes.values():
                if isinstance(seq, str):
                    beats.extend(_parse_step_sequence(seq, step_beats))
        grid = steps.get("grid")
        if isinstance(grid, str):
            beats.extend(_parse_step_sequence(grid, step_beats))
    length_beats = pattern.get("length_beats")
    if length_beats is not None:
        loop_len = float(length_beats)
    elif beats:
        loop_len = math.ceil(max(beats) + 1e-6)
    else:
        loop_len = 4.0
    return beats, max(loop_len, 1e-6)


def extract_source_event_beats(project: dict[str, Any], source_id: str) -> list[float]:
    tracks = project.get("tracks")
    if not isinstance(tracks, dict) or source_id not in tracks:
        raise ValueError(f"Source track '{source_id}' not found in project tracks")
    track = tracks[source_id]
    if not isinstance(track, dict):
        raise ValueError(f"Track '{source_id}' is not an object")

    raw_beats: list[float] = []
    track_start = float(track.get("start", 0.0))

    if isinstance(track.get("notes"), list):
        for b in _extract_note_beats_from_list(track["notes"]):
            raw_beats.append(track_start + b)

    patterns = project.get("patterns") if isinstance(project.get("patterns"), dict) else {}
    if isinstance(track.get("clips"), list):
        for clip in track["clips"]:
            if not isinstance(clip, dict):
                continue
            start_beat = float(clip.get("start_beat", 0.0))
            repeat = max(1, int(clip.get("repeat", 1)))
            local_beats: list[float] = []
            default_loop = 4.0
            pat_name = clip.get("pattern")
            if isinstance(pat_name, str) and pat_name in patterns:
                local_beats, default_loop = _extract_pattern_notes(patterns[pat_name])
            elif isinstance(clip.get("notes"), list):
                local_beats = _extract_note_beats_from_list(clip["notes"])
                if local_beats:
                    default_loop = math.ceil(max(local_beats) + 1e-6)
            loop_beats = float(clip.get("loop_beats", default_loop))
            for r in range(repeat):
                rep_offset = start_beat + r * loop_beats
                for lb in local_beats:
                    raw_beats.append(rep_offset + lb)

    raw_beats.sort()
    # Deduplicate simultaneous hits within 1e-4 beats (e.g. layered chord/pad notes)
    deduped: list[float] = []
    for b in raw_beats:
        if not deduped or (b - deduped[-1]) > 1e-4:
            deduped.append(b)
    return deduped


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


def build_audition_pair(
    render_dir_a: Path,
    render_dir_b: Path,
    out_path: Path,
    event: dict[str, Any],
    event_selection: str,
    protected_paths: set[Path],
    protected_inodes: set[tuple[int, int]],
) -> dict[str, Any]:
    ensure_safe_audition_out_path(out_path, protected_paths, protected_inodes)

    mix_a = render_dir_a / "mix.wav"
    mix_b = render_dir_b / "mix.wav"
    if not mix_a.is_file():
        raise FileNotFoundError(f"Missing mix.wav in --render-dir: {mix_a}")
    if not mix_b.is_file():
        raise FileNotFoundError(f"Missing mix.wav in --compare-dir: {mix_b}")

    sr_a, l_a, r_a = read_wav_stereo(mix_a)
    sr_b, l_b, r_b = read_wav_stereo(mix_b)
    if sr_a != sr_b:
        raise ValueError(
            f"Sample rate mismatch between --render-dir ({sr_a} Hz) and --compare-dir ({sr_b} Hz)"
        )
    sr = sr_a

    # Short slice around selected kick onset: [-150 ms, +650 ms] = 0.80 s
    t_ev = float(event["wav_time_s"])
    pre_s = 0.15
    post_s = 0.65
    start_f = max(0, int(round((t_ev - pre_s) * sr)))
    end_f = int(round((t_ev + post_s) * sr))
    max_len = min(len(l_a), len(l_b))
    end_f = min(end_f, max_len)
    if end_f <= start_f:
        start_f = 0
        end_f = min(max_len, int(round(0.80 * sr)))

    slice_la = list(l_a[start_f:end_f])
    slice_ra = list(r_a[start_f:end_f])
    slice_lb = list(l_b[start_f:end_f])
    slice_rb = list(r_b[start_f:end_f])

    fade_samps = max(16, int(round(0.010 * sr)))
    apply_fade(slice_la, slice_ra, fade_samps)
    apply_fade(slice_lb, slice_rb, fade_samps)

    rms_a = stereo_rms(slice_la, slice_ra)
    rms_b = stereo_rms(slice_lb, slice_rb)

    # Match RMS to the quieter half (capped to avoid clipping > -1 dBFS)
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
    window_s = round((end_f - start_f) / float(sr), 4)

    return {
        "path": str(out_path),
        "event_selection": event_selection,
        "event_index": event["index"],
        "event_beat": event["beat"],
        "event_time_s": event["time_s"],
        "window_s": window_s,
        "gap_s": gap_s,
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
    project = json.loads(project_path.read_text(encoding="utf-8"))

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
        report_bpm = float(report.get("bpm", project.get("bpm", 120.0)))
        b2s = beat_to_seconds_fn(project, report_bpm)

        # Align WAV frame 0 to rendered start bar
        rr = report.get("render_range") or {}
        render_start_bar = int(rr.get("start_bar", 1))
        render_end_bar = int(rr.get("end_bar", int(project.get("bars", 1)) + 1))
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

        all_source_beats = extract_source_event_beats(project, args.source)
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
                args.audition_event,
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
