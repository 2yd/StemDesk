#!/usr/bin/env python3
"""Deterministic acceptance test for `scripts/kick_bass_handoff.py`.

Zero third-party dependencies. Builds controlled 2-track Kick + Bass sidechain
fixtures, renders variants with `desk`, and verifies:
  1. Measurable separation between `fast_release` (timing recovery change) and
     `quiet_bass` (uniform static level shift across attack/body/tail).
  2. Overlapping hit flagging when closely spaced kicks (< overlap_window_ms)
     appear in the pattern.
  3. RMS-matched stereo A/B audition WAV generation (<= 0.5 dB A/B RMS delta)
     and refusal to overwrite any input WAV (including symlink/relative aliases).
  4. Strict aesthetic neutrality (no automatic EQ advice or winner rankings).
"""

from __future__ import annotations

import argparse
import copy
import json
import os
import subprocess
import sys
import tempfile
from pathlib import Path

# Reuse the stdlib WAV reader & RMS helper from the script under test
SCRIPT_DIR = Path(__file__).resolve().parent
sys.path.insert(0, str(SCRIPT_DIR))
import kick_bass_handoff as kbh  # noqa: E402


def make_fixture(
    *,
    kick_notes: list[list[float]],
    bass_gain_db: float = -3.0,
    release_ms: float = 180.0,
) -> dict:
    """Controlled 2-track Kick + sustained sub/bass fixture with dry sidechain ducking."""
    return {
        "format": 2,
        "bpm": 120,
        "bars": 2,
        "tail": 0.25,
        "tracks": {
            "Kick": {
                "gain": -2.0,
                "modular": {
                    "polyphony": "mono",
                    "nodes": {
                        "pe": {
                            "type": "adsr",
                            "attack_ms": 0.5,
                            "decay_ms": 32.0,
                            "sustain": 0.0,
                            "release_ms": 8.0,
                            "curve": 2.2,
                        },
                        "p": {
                            "type": "pitch",
                            "mod_in": "pe",
                            "mod_semitones": 24.0,
                        },
                        "o": {
                            "type": "osc",
                            "wave": "sine",
                            "freq": "p",
                            "retrigger": True,
                        },
                        "ae": {
                            "type": "adsr",
                            "attack_ms": 0.5,
                            "decay_ms": 55.0,
                            "sustain": 0.0,
                            "release_ms": 12.0,
                            "curve": 1.8,
                        },
                        "out": {"type": "math", "op": "mul", "a": "o", "b": "ae"},
                    },
                    "output": "out",
                },
                "notes": kick_notes,
            },
            "Bass": {
                "gain": bass_gain_db,
                "modular": {
                    "polyphony": "mono",
                    "nodes": {
                        "p": {"type": "pitch"},
                        "o": {
                            "type": "osc",
                            "wave": "saw",
                            "freq": "p",
                            "retrigger": True,
                        },
                        "lp": {
                            "type": "svf",
                            "input": "o",
                            "mode": "lp",
                            "hz": 240.0,
                            "q": 0.707,
                        },
                        "ae": {
                            "type": "adsr",
                            "attack_ms": 2.0,
                            "decay_ms": 20.0,
                            "sustain": 1.0,
                            "release_ms": 30.0,
                        },
                        "out": {"type": "math", "op": "mul", "a": "lp", "b": "ae"},
                    },
                    "output": "out",
                },
                "notes": [[0.0, 7.9, 36, 0.9]],
                "fx": [
                    {
                        "id": "sc_duck",
                        "type": "duck",
                        "key": "Kick",
                        "threshold": -18.0,
                        "attack": 1.0,
                        "release": release_ms,
                        "ratio": 8.0,
                        "depth": 12.0,
                    }
                ],
            },
        },
    }


def run_cmd(cmd: list[str], *, expect_ok: bool = True) -> subprocess.CompletedProcess[str]:
    proc = subprocess.run(cmd, capture_output=True, text=True, check=False)
    if expect_ok and proc.returncode != 0:
        raise AssertionError(
            f"Command failed ({proc.returncode}): {' '.join(cmd)}\n"
            f"STDOUT:\n{proc.stdout}\nSTDERR:\n{proc.stderr}"
        )
    if not expect_ok and proc.returncode == 0:
        raise AssertionError(
            f"Expected command to fail, but succeeded: {' '.join(cmd)}\nSTDOUT:\n{proc.stdout}"
        )
    return proc


def run_handoff(script: Path, args: list[str], *, expect_ok: bool = True) -> dict | str:
    proc = run_cmd([sys.executable, str(script), *args], expect_ok=expect_ok)
    if expect_ok:
        return json.loads(proc.stdout)
    return proc.stderr or proc.stdout


def main() -> int:
    parser = argparse.ArgumentParser(description="Acceptance tests for kick_bass_handoff.py")
    default_desk = str(SCRIPT_DIR.parent / "target" / "release" / "desk")
    parser.add_argument("--desk-bin", default=default_desk, help="Path to desk binary")
    parser.add_argument(
        "--require-compiled-ir",
        action="store_true",
        help="Fail if --desk-bin does not support `desk check --track-onsets` compiled IR onsets",
    )
    args = parser.parse_args()

    desk_bin = Path(args.desk_bin)
    if not desk_bin.is_file():
        raise FileNotFoundError(f"desk binary not found at {desk_bin}")
    script = SCRIPT_DIR / "kick_bass_handoff.py"
    if not script.is_file():
        raise FileNotFoundError(f"Recipe script not found at {script}")

    # Four-on-the-floor quarter kicks at 120 BPM (500 ms IOI -> zero overlap vs 250 ms window)
    quarter_kicks = [[float(b), 0.25, 36, 1.0] for b in range(8)]

    with tempfile.TemporaryDirectory(prefix="test_kick_bass_handoff_") as tmp:
        root = Path(tmp)

        proj_base = root / "baseline.json"
        proj_fast = root / "fast_release.json"
        proj_quiet = root / "quiet_bass.json"
        proj_overlap = root / "overlap_kicks.json"

        proj_base.write_text(
            json.dumps(make_fixture(kick_notes=quarter_kicks, bass_gain_db=-3.0, release_ms=180.0)),
            encoding="utf-8",
        )
        proj_fast.write_text(
            json.dumps(make_fixture(kick_notes=quarter_kicks, bass_gain_db=-3.0, release_ms=45.0)),
            encoding="utf-8",
        )
        proj_quiet.write_text(
            json.dumps(make_fixture(kick_notes=quarter_kicks, bass_gain_db=-7.5, release_ms=180.0)),
            encoding="utf-8",
        )

        # Double-kick 1/16th hits at beats 3.0 & 3.25 (125 ms apart < 250 ms overlap window!)
        overlap_kicks = copy.deepcopy(quarter_kicks)
        overlap_kicks.append([3.25, 0.2, 36, 1.0])
        overlap_kicks.sort(key=lambda n: n[0])
        proj_overlap.write_text(
            json.dumps(make_fixture(kick_notes=overlap_kicks, bass_gain_db=-3.0, release_ms=180.0)),
            encoding="utf-8",
        )

        dir_base = root / "out_baseline"
        dir_fast = root / "out_fast"
        dir_quiet = root / "out_quiet"
        dir_overlap = root / "out_overlap"

        for proj, out_d in [
            (proj_base, dir_base),
            (proj_fast, dir_fast),
            (proj_quiet, dir_quiet),
            (proj_overlap, dir_overlap),
        ]:
            run_cmd([str(desk_bin), "render", str(proj), "-o", str(out_d)])

        # Check whether `--desk-bin` supports compiled IR `--track-onsets`
        has_compiled_ir = kbh.fetch_compiled_ir_onsets(str(desk_bin), proj_base, "Kick") is not None
        if args.require_compiled_ir and not has_compiled_ir:
            raise AssertionError(
                f"--require-compiled-ir was set, but {desk_bin} does not support `desk check --track-onsets`"
            )

        # 1) Analyze baseline, fast_release, quiet_bass
        res_base = run_handoff(
            script,
            [
                "--project",
                str(proj_base),
                "--render-dir",
                str(dir_base),
                "--desk-bin",
                str(desk_bin),
                "--source",
                "Kick",
                "--target",
                "Bass",
                "--fx",
                "sc_duck",
            ],
        )
        res_fast = run_handoff(
            script,
            [
                "--project",
                str(proj_fast),
                "--render-dir",
                str(dir_fast),
                "--desk-bin",
                str(desk_bin),
                "--source",
                "Kick",
                "--target",
                "Bass",
                "--fx",
                "sc_duck",
            ],
        )
        res_quiet = run_handoff(
            script,
            [
                "--project",
                str(proj_quiet),
                "--render-dir",
                str(dir_quiet),
                "--desk-bin",
                str(desk_bin),
                "--source",
                "Kick",
                "--target",
                "Bass",
                "--fx",
                "sc_duck",
            ],
        )
        assert isinstance(res_base, dict) and isinstance(res_fast, dict) and isinstance(res_quiet, dict)
        expected_onset_src = "compiled_ir" if has_compiled_ir else "parsed_json"
        assert res_base["onset_source"] == expected_onset_src, (
            f"Expected onset_source={expected_onset_src}, got {res_base['onset_source']}"
        )

        assert res_base["event_count"] == 8, f"expected 8 events, got {res_base['event_count']}"
        assert res_base["overlapping_hit_count"] == 0
        assert len(res_base["summary"]["fx_telemetry"]) == 1
        assert res_base["summary"]["fx_telemetry"][0]["fx_id"] == "sc_duck"
        assert res_base["summary"]["fx_telemetry"][0]["max_gr_db"] > 6.0

        sb = res_base["summary"]["non_overlapping_events"]
        sf = res_fast["summary"]["non_overlapping_events"]
        sq = res_quiet["summary"]["non_overlapping_events"]

        # Check fast_release vs baseline: measurably faster recovery & hotter body/tail recovery
        rec_delta_fast = sb["median_recovery_ms"] - sf["median_recovery_ms"]
        body_delta_fast = sf["median_body_low_db"] - sb["median_body_low_db"]
        tail_delta_fast = sf["median_tail_low_db"] - sb["median_tail_low_db"]
        assert rec_delta_fast > 40.0, (
            f"fast_release should recover significantly faster than baseline: "
            f"base={sb['median_recovery_ms']} ms, fast={sf['median_recovery_ms']} ms"
        )
        assert body_delta_fast > 1.5, (
            f"fast_release should have higher body_low_db than baseline: "
            f"base={sb['median_body_low_db']} dB, fast={sf['median_body_low_db']} dB"
        )
        assert tail_delta_fast > 2.0, (
            f"fast_release should have higher tail_low_db than baseline: "
            f"base={sb['median_tail_low_db']} dB, fast={sf['median_tail_low_db']} dB"
        )

        # Check quiet_bass vs baseline: uniform ~-4.5 dB drop across attack, body, and tail,
        # while recovery_ms and dip_db stay invariant!
        d_att = sq["median_attack_low_db"] - sb["median_attack_low_db"]
        d_body = sq["median_body_low_db"] - sb["median_body_low_db"]
        d_tail = sq["median_tail_low_db"] - sb["median_tail_low_db"]
        for name, delta in [("attack", d_att), ("body", d_body), ("tail", d_tail)]:
            assert abs(delta - (-4.5)) < 0.35, (
                f"quiet_bass {name}_low_db should drop uniformly by ~-4.5 dB, got {delta:.2f} dB"
            )
        assert abs(sq["median_recovery_ms"] - sb["median_recovery_ms"]) <= 4.0, (
            f"quiet_bass recovery_ms should match baseline: "
            f"base={sb['median_recovery_ms']}, quiet={sq['median_recovery_ms']}"
        )
        assert abs(sq["median_dip_db"] - sb["median_dip_db"]) <= 0.3, (
            f"quiet_bass dip_db should match baseline: "
            f"base={sb['median_dip_db']}, quiet={sq['median_dip_db']}"
        )

        # Verify clear separation between fast_release and quiet_bass
        assert sf["median_recovery_ms"] < sq["median_recovery_ms"] - 25.0
        assert sf["median_body_low_db"] > sq["median_body_low_db"] + 5.0

        # 2) Overlapping hit flagging on 1/16 double-kick (< 250 ms apart)
        res_ov = run_handoff(
            script,
            [
                "--project",
                str(proj_overlap),
                "--render-dir",
                str(dir_overlap),
                "--desk-bin",
                str(desk_bin),
                "--source",
                "Kick",
                "--target",
                "Bass",
                "--overlap-window-ms",
                "250",
            ],
        )
        assert isinstance(res_ov, dict)
        assert res_ov["event_count"] == 9
        assert res_ov["overlapping_hit_count"] == 2, (
            f"Expected 2 flagged hits around 125ms double-kick, got {res_ov['overlapping_hit_count']}"
        )
        flagged_beats = [e["beat"] for e in res_ov["overlapping_events"]]
        assert flagged_beats == [3.0, 3.25], f"Unexpected overlapping beats: {flagged_beats}"

        # 3) RMS-matched A/B audition pair + overwrite protection (incl. symlink alias)
        aud_wav = root / "ab_base_vs_quiet.wav"
        res_ab = run_handoff(
            script,
            [
                "--project",
                str(proj_base),
                "--render-dir",
                str(dir_base),
                "--compare-dir",
                str(dir_quiet),
                "--desk-bin",
                str(desk_bin),
                "--audition-out",
                str(aud_wav),
                "--audition-event",
                "worst",
                "--source",
                "Kick",
                "--target",
                "Bass",
            ],
        )
        assert isinstance(res_ab, dict)
        assert aud_wav.is_file(), "Expected audition WAV to be created"
        ap = res_ab["audition_pair"]
        assert abs(ap["rms_a_dbfs"] - ap["rms_b_dbfs"]) <= 0.5, (
            f"Audition metadata RMS mismatch: {ap['rms_a_dbfs']} vs {ap['rms_b_dbfs']}"
        )

        # Independently verify written stereo WAV halves are RMS-matched <= 0.5 dB
        sr, out_l, out_r = kbh.read_wav_stereo(aud_wav)
        assert sr == 48000 and len(out_l) > sr
        win_n = int(round(ap["window_s"] * sr))
        gap_n = int(round(ap["gap_s"] * sr))
        rms_a_wav = kbh.amp_to_db(kbh.stereo_rms(out_l[:win_n], out_r[:win_n]))
        rms_b_wav = kbh.amp_to_db(
            kbh.stereo_rms(out_l[win_n + gap_n : win_n * 2 + gap_n], out_r[win_n + gap_n : win_n * 2 + gap_n])
        )
        assert abs(rms_a_wav - rms_b_wav) <= 0.5, (
            f"Written audition WAV halves differ by > 0.5 dB: A={rms_a_wav:.2f}, B={rms_b_wav:.2f}"
        )

        # Refuse overwriting direct input WAV, symlink alias, Unix hard-link alias, AND existing files
        orig_mix_bytes = (dir_base / "mix.wav").read_bytes()
        run_handoff(
            script,
            [
                "--project",
                str(proj_base),
                "--render-dir",
                str(dir_base),
                "--compare-dir",
                str(dir_fast),
                "--audition-out",
                str(dir_base / "mix.wav"),
                "--source",
                "Kick",
                "--target",
                "Bass",
            ],
            expect_ok=False,
        )
        alias_link = root / "mix_alias.wav"
        os.symlink(dir_fast / "mix.wav", alias_link)
        run_handoff(
            script,
            [
                "--project",
                str(proj_base),
                "--render-dir",
                str(dir_base),
                "--compare-dir",
                str(dir_fast),
                "--audition-out",
                str(alias_link),
                "--source",
                "Kick",
                "--target",
                "Bass",
            ],
            expect_ok=False,
        )
        hard_link = root / "mix_hardlink.wav"
        os.link(dir_base / "mix.wav", hard_link)
        run_handoff(
            script,
            [
                "--project",
                str(proj_base),
                "--render-dir",
                str(dir_base),
                "--compare-dir",
                str(dir_fast),
                "--audition-out",
                str(hard_link),
                "--source",
                "Kick",
                "--target",
                "Bass",
            ],
            expect_ok=False,
        )
        assert (dir_base / "mix.wav").read_bytes() == orig_mix_bytes, (
            "Hard-link refusal must leave input mix.wav intact"
        )
        unrelated_existing = root / "already_exists.wav"
        unrelated_existing.write_bytes(b"keep-existing-file")
        run_handoff(
            script,
            [
                "--project",
                str(proj_base),
                "--render-dir",
                str(dir_base),
                "--compare-dir",
                str(dir_fast),
                "--audition-out",
                str(unrelated_existing),
                "--source",
                "Kick",
                "--target",
                "Bass",
            ],
            expect_ok=False,
        )
        assert unrelated_existing.read_bytes() == b"keep-existing-file", (
            "Unrelated existing file must not be overwritten"
        )

        # 4) Step-grid pattern parsing with spaces, barlines `|`, and sustain ties `~`
        step_proj_data = make_fixture(kick_notes=[], bass_gain_db=-3.0, release_ms=180.0)
        del step_proj_data["tracks"]["Kick"]["notes"]
        step_proj_data["patterns"] = {
            "kick_grid": {
                "length_beats": 4.0,
                "steps": {
                    "step_beats": 0.25,
                    "lanes": {
                        "C2": "X... | X~.. | x... | o~..",
                    },
                },
            }
        }
        step_proj_data["tracks"]["Kick"]["clips"] = [
            {"pattern": "kick_grid", "start_beat": 0.0, "repeat": 2}
        ]
        proj_step = root / "step_grid.json"
        dir_step = root / "out_step"
        proj_step.write_text(json.dumps(step_proj_data), encoding="utf-8")
        run_cmd([str(desk_bin), "render", str(proj_step), "-o", str(dir_step)])
        res_step = run_handoff(
            script,
            [
                "--project",
                str(proj_step),
                "--render-dir",
                str(dir_step),
                "--desk-bin",
                str(desk_bin),
                "--source",
                "Kick",
                "--target",
                "Bass",
            ],
        )
        assert isinstance(res_step, dict)
        assert res_step["event_count"] == 8, (
            f"Step grid with spaces/`|`/`~` must yield exactly 8 onsets, got {res_step['event_count']}"
        )
        assert res_step["overlapping_hit_count"] == 0, (
            f"Quarter-note step grid must have 0 overlaps, got {res_step['overlapping_events']}"
        )
        step_beats = kbh.extract_source_event_beats(step_proj_data, "Kick")
        assert step_beats == [0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0], (
            f"Unexpected parsed step-grid beats: {step_beats}"
        )

        # 5) Codex PR #5 review regressions:
        # 5a) Inline clip default loop_beats = max(beat + dur).max(1.0) (`[[0, 1.5, 36, 1]], repeat=3` -> [0.0, 1.5, 3.0])
        inline_proj_data = make_fixture(kick_notes=[], bass_gain_db=-3.0, release_ms=120.0)
        del inline_proj_data["tracks"]["Kick"]["notes"]
        inline_proj_data["tracks"]["Kick"]["clips"] = [
            {"notes": [[0.0, 1.5, 36, 1.0]], "start_beat": 0.0, "repeat": 3}
        ]
        proj_inline = root / "inline_loop.json"
        dir_inline = root / "out_inline"
        proj_inline.write_text(json.dumps(inline_proj_data), encoding="utf-8")
        run_cmd([str(desk_bin), "render", str(proj_inline), "-o", str(dir_inline)])

        # Verify fallback parser directly (forcing nonexistent desk-bin) AND compiled IR if available
        res_inline_fb = run_handoff(
            script,
            [
                "--project",
                str(proj_inline),
                "--render-dir",
                str(dir_inline),
                "--desk-bin",
                str(root / "no_such_desk_bin"),
                "--source",
                "Kick",
                "--target",
                "Bass",
            ],
        )
        assert isinstance(res_inline_fb, dict)
        assert res_inline_fb["onset_source"] == "parsed_json"
        assert res_inline_fb["event_count"] == 3, (
            f"Expected 3 events for 1.5-beat inline clip repeat=3, got {res_inline_fb['event_count']}"
        )
        assert kbh.extract_source_event_beats(inline_proj_data, "Kick") == [0.0, 1.5, 3.0]
        if has_compiled_ir:
            ir_inline = kbh.fetch_compiled_ir_onsets(str(desk_bin), proj_inline, "Kick")
            assert ir_inline == [0.0, 1.5, 3.0], f"Compiled IR mismatch: {ir_inline}"
            res_inline_ir = run_handoff(
                script,
                [
                    "--project",
                    str(proj_inline),
                    "--render-dir",
                    str(dir_inline),
                    "--desk-bin",
                    str(desk_bin),
                    "--source",
                    "Kick",
                    "--target",
                    "Bass",
                ],
            )
            assert isinstance(res_inline_ir, dict)
            assert res_inline_ir["onset_source"] == "compiled_ir"
            assert res_inline_ir["event_count"] == 3

        # 5b) 4-note source with one `probability: 0` note -> exactly 3 measured events (NOT 4!)
        prob0_proj_data = make_fixture(kick_notes=[], bass_gain_db=-3.0, release_ms=120.0)
        prob0_proj_data["tracks"]["Kick"]["notes"] = [
            {"beat": 0.0, "dur": 0.25, "key": 36, "vel": 1.0, "probability": 1.0},
            {"beat": 1.0, "dur": 0.25, "key": 36, "vel": 1.0, "probability": 0.0},
            {"beat": 2.0, "dur": 0.25, "key": 36, "vel": 1.0, "probability": 1.0},
            {"beat": 3.0, "dur": 0.25, "key": 36, "vel": 1.0, "probability": 1.0},
        ]
        proj_prob0 = root / "prob0.json"
        dir_prob0 = root / "out_prob0"
        proj_prob0.write_text(json.dumps(prob0_proj_data), encoding="utf-8")
        run_cmd([str(desk_bin), "render", str(proj_prob0), "-o", str(dir_prob0)])
        res_prob0 = run_handoff(
            script,
            [
                "--project",
                str(proj_prob0),
                "--render-dir",
                str(dir_prob0),
                "--desk-bin",
                str(desk_bin),
                "--source",
                "Kick",
                "--target",
                "Bass",
            ],
        )
        assert isinstance(res_prob0, dict)
        assert res_prob0["event_count"] == 3, (
            f"probability=0 note must be excluded (expected 3 events, got {res_prob0['event_count']})"
        )
        assert kbh.extract_source_event_beats(prob0_proj_data, "Kick") == [0.0, 2.0, 3.0]
        if has_compiled_ir:
            assert kbh.fetch_compiled_ir_onsets(str(desk_bin), proj_prob0, "Kick") == [0.0, 2.0, 3.0]

        # 5c) Fallback MUST reject `0 < probability < 1`, `swing > 0`, and `humanize.timing_ms > 0`;
        # when compiled IR is available, `swing > 0` succeeds with exact compiled IR beats!
        swing_proj_data = make_fixture(kick_notes=[], bass_gain_db=-3.0, release_ms=120.0)
        del swing_proj_data["tracks"]["Kick"]["notes"]
        swing_proj_data["tracks"]["Kick"]["clips"] = [
            {
                "notes": [[0.0, 0.2, 36, 1.0], [0.5, 0.2, 36, 1.0]],
                "start_beat": 0.0,
                "loop_beats": 2.0,
                "repeat": 2,
                "swing": 0.4,
                "swing_grid_beats": 0.5,
            }
        ]
        proj_swing = root / "swing.json"
        dir_swing = root / "out_swing"
        proj_swing.write_text(json.dumps(swing_proj_data), encoding="utf-8")
        run_cmd([str(desk_bin), "render", str(proj_swing), "-o", str(dir_swing)])
        # Fallback mode (no desk binary) MUST fail cleanly on swing > 0
        run_handoff(
            script,
            [
                "--project",
                str(proj_swing),
                "--render-dir",
                str(dir_swing),
                "--desk-bin",
                str(root / "no_such_desk_bin"),
                "--source",
                "Kick",
                "--target",
                "Bass",
            ],
            expect_ok=False,
        )
        # Fallback MUST also fail on 0 < probability < 1 and humanize.timing_ms > 0
        stoch_proj = make_fixture(kick_notes=[], bass_gain_db=-3.0, release_ms=120.0)
        stoch_proj["tracks"]["Kick"]["notes"] = [
            {"beat": 0.0, "dur": 0.25, "key": 36, "vel": 1.0, "probability": 0.5}
        ]
        try:
            kbh.extract_source_event_beats(stoch_proj, "Kick")
            raise AssertionError("Fallback parser must reject 0 < probability < 1")
        except ValueError:
            pass
        hum_proj = make_fixture(kick_notes=[], bass_gain_db=-3.0, release_ms=120.0)
        del hum_proj["tracks"]["Kick"]["notes"]
        hum_proj["tracks"]["Kick"]["clips"] = [
            {
                "notes": [[0.0, 0.25, 36, 1.0]],
                "start_beat": 0.0,
                "humanize": {"timing_ms": 8.0, "velocity": 0.0, "seed": 1},
            }
        ]
        try:
            kbh.extract_source_event_beats(hum_proj, "Kick")
            raise AssertionError("Fallback parser must reject humanize.timing_ms > 0")
        except ValueError:
            pass
        if has_compiled_ir:
            res_swing_ir = run_handoff(
                script,
                [
                    "--project",
                    str(proj_swing),
                    "--render-dir",
                    str(dir_swing),
                    "--desk-bin",
                    str(desk_bin),
                    "--source",
                    "Kick",
                    "--target",
                    "Bass",
                ],
            )
            assert isinstance(res_swing_ir, dict)
            assert res_swing_ir["onset_source"] == "compiled_ir"
            assert res_swing_ir["event_count"] == 4

        # 5d) Disjoint A/B render ranges (--bars 1..2 vs --bars 2..3) rejected BEFORE creating WAV!
        dir_bar1 = root / "out_bar_1_2"
        dir_bar2 = root / "out_bar_2_3"
        run_cmd([str(desk_bin), "render", str(proj_base), "--bars", "1..2", "-o", str(dir_bar1)])
        run_cmd([str(desk_bin), "render", str(proj_base), "--bars", "2..3", "-o", str(dir_bar2)])
        disjoint_wav = root / "disjoint_ab.wav"
        run_handoff(
            script,
            [
                "--project",
                str(proj_base),
                "--render-dir",
                str(dir_bar1),
                "--compare-dir",
                str(dir_bar2),
                "--desk-bin",
                str(desk_bin),
                "--audition-out",
                str(disjoint_wav),
                "--source",
                "Kick",
                "--target",
                "Bass",
            ],
            expect_ok=False,
        )
        assert not disjoint_wav.exists(), (
            "Disjoint A/B render ranges must fail BEFORE creating --audition-out WAV"
        )

        # A take keeps the rendered kick sequence even after the live file changes.
        saved = proj_inline.read_bytes()
        changed = copy.deepcopy(inline_proj_data)
        changed["tracks"]["Kick"]["clips"][0]["start_beat"] = 0.25
        proj_inline.write_text(json.dumps(changed), encoding="utf-8")
        existing = [
            "--project", str(proj_inline), "--render-dir", str(dir_inline),
            "--source", "Kick", "--target", "Bass",
        ]
        for binary in (desk_bin, root / "no_such_desk_bin"):
            result = run_handoff(script, existing + ["--desk-bin", str(binary)])
            assert result["worst_event"]["beat"] in (0, 1.5, 3)
            assert result["median_event"]["beat"] in (0, 1.5, 3)

        # A partial take without settings may use only a verified matching revision.
        snapshot = dir_inline / "settings.json"
        snapshot.rename(dir_inline / "saved.json")
        args_checked = existing + ["--desk-bin", str(desk_bin)]
        assert "Cannot verify timing" in run_handoff(script, args_checked, expect_ok=False)
        proj_inline.write_bytes(saved)
        assert run_handoff(script, args_checked)["event_count"] == 3
        (dir_inline / "saved.json").rename(snapshot)

        # Same bar numbers do not imply the same timeline. Keep the positive
        # offset-window and different-mix cases on compatible timelines.
        for label, change in [
            ("tempo", {"bpm": 60}),
            ("map", {"tempo_map": [{"beat": 2, "bpm": 90}]}),
            ("meter", {"time_sig": [2, 2]}),
        ]:
            other = root / f"{label}.json"
            other.write_text(json.dumps({**json.loads(proj_base.read_text()), **change}))
            other_dir = root / label
            output = root / f"{label}.wav"
            run_cmd([str(desk_bin), "render", str(other), "--bars", "2..3", "-o", str(other_dir)])
            err = run_handoff(script, [
                "--project", str(proj_base), "--render-dir", str(dir_bar2),
                "--compare-dir", str(other_dir), "--audition-out", str(output),
                "--source", "Kick", "--target", "Bass", "--desk-bin", str(desk_bin),
            ], expect_ok=False)
            assert "Incompatible A/B timelines" in err, err
            assert not output.exists()

        # 5e) Overlapping offset A/B render ranges (--bars 1..3 vs --bars 2..3, bar 2 event)
        # aligns independently by project time (`offset_a_s != offset_b_s`)!
        offset_wav = root / "offset_aligned_ab.wav"
        res_offset = run_handoff(
            script,
            [
                "--project",
                str(proj_base),
                "--render-dir",
                str(dir_base),  # full bars 1..3 -> [0.0s, 4.25s]
                "--compare-dir",
                str(dir_bar2),  # bars 2..3 -> [2.0s, 4.0s]
                "--desk-bin",
                str(desk_bin),
                "--bars",
                "2..3",
                "--audition-out",
                str(offset_wav),
                "--audition-event",
                "worst",
                "--source",
                "Kick",
                "--target",
                "Bass",
            ],
        )
        assert isinstance(res_offset, dict)
        assert offset_wav.is_file()
        oap = res_offset["audition_pair"]
        assert abs((oap["offset_a_s"] - oap["offset_b_s"]) - 2.0) < 1e-3, (
            f"Expected 2.0s project-time offset between bars 1..3 and 2..3: "
            f"offset_a={oap['offset_a_s']}, offset_b={oap['offset_b_s']}"
        )
        assert oap["range_a_s"][0] == 0.0 and abs(oap["range_b_s"][0] - 2.0) < 1e-4
        # Same project rendered in full vs bar 2..3 -> project-aligned A and B halves match closely!
        sr_o, ol_o, or_o = kbh.read_wav_stereo(offset_wav)
        win_o = int(round(oap["window_s"] * sr_o))
        gap_o = int(round(oap["gap_s"] * sr_o))
        max_align_diff = max(
            abs(ol_o[i] - ol_o[win_o + gap_o + i]) for i in range(win_o)
        )
        assert max_align_diff < 1e-3, (
            f"Project-time aligned A/B halves from identical project diverged: max_diff={max_align_diff}"
        )

        # 6) Auto-render path (omitting --render-dir) + aesthetic neutrality verification
        res_auto = run_handoff(
            script,
            [
                "--project",
                str(proj_base),
                "--desk-bin",
                str(desk_bin),
                "--bars",
                "1..2",
                "--source",
                "Kick",
                "--target",
                "Bass",
            ],
        )
        assert isinstance(res_auto, dict)
        assert res_auto["event_count"] == 4, (
            f"Expected 4 kicks in bar 1..2, got {res_auto['event_count']}"
        )

        raw_json = json.dumps(res_ab).lower()
        for forbidden in ("winner", "recommended_eq", "auto_eq", "eq_suggestion", "better_mix"):
            assert forbidden not in raw_json, f"Non-neutral token '{forbidden}' found in JSON output"

        print(
            json.dumps(
                {
                    "ok": True,
                    "onset_source": res_base["onset_source"],
                    "baseline": sb,
                    "fast_release": sf,
                    "quiet_bass": sq,
                    "overlap_flagged_beats": flagged_beats,
                    "audition_rms_a_db": round(rms_a_wav, 2),
                    "audition_rms_b_db": round(rms_b_wav, 2),
                    "offset_ab_pair": {
                        "offset_a_s": oap["offset_a_s"],
                        "offset_b_s": oap["offset_b_s"],
                        "max_align_diff": round(max_align_diff, 6),
                    },
                    "auto_render_bar_1_2_events": res_auto["event_count"],
                },
                indent=2,
            )
        )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
