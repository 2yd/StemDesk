// Core data model, TempoMap math, schema-agnostic automation extraction, and bend/LFO evaluators.
const glyph = {
  home: "M5 5v14M19 5L8 12l11 7Z",
  play: "M6 4l14 8-14 8Z",
  pause: "M7 5h3v14H7zM15 5h3v14h-3z",
  loop: "M16 2l4 4-4 4M20 6H7a4 4 0 0 0-4 4v2m5 10-4-4 4-4m-4 4h13a4 4 0 0 0 4-4v-2",
  headphones:
    "M3 15v-3a9 9 0 0 1 18 0v3M3 14a2 2 0 0 1 2-2h2v8H5a2 2 0 0 1-2-2ZM21 14a2 2 0 0 0-2-2h-2v8h2a2 2 0 0 0 2-2Z",
  waves: "M2 10v4m4-9v14M10 2v20m4-16v12m4-10v8m4-6v4",
  notes: "M3 16h5v2H3zM8 10h6v2H8zm6-5h7v2h-7z",
  right: "m9 5 7 7-7 7",
  left: "m15 5-7 7 7 7",
  expand: "M7 8l5-5 5 5M7 16l5 5 5-5",
  fold: "M7 4l5 5 5-5M7 20l-5-5 5-5",
  bus: "M3 5h6v5H3zm12 0h6v5h-6zM9 16h6v5H9zm-3-6v3h12v-3m-6 3v3",
  arrow: "M5 12h14m-5-5 5 5-5 5",
  focus: "M15 3h6v6M9 21H3v-6M21 3l-7 7M3 21l7-7",
  unfocus: "M4 14h6v6M20 10h-6V4M14 10l7-7M10 14l-7 7",
  auto: "M3 17l5-7 5 4 8-10",
  close: "M6 6l12 12M18 6L6 18",
  search: "M11 4a7 7 0 1 0 0 14 7 7 0 0 0 0-14zm10 17-4.35-4.35",
  sidebar: "M4 5h16a1 1 0 0 1 1 1v12a1 1 0 0 1-1 1H4a1 1 0 0 1-1-1V6a1 1 0 0 1 1-1zm11 0v14",
};
const I = (k, s = 15) =>
  '<svg width="' +
  s +
  '" height="' +
  s +
  '" viewBox="0 0 24 24" fill="' +
  (k === "play" || k === "pause" ? "currentColor" : "none") +
  '" stroke="currentColor" stroke-width="1.75" stroke-linejoin="round" stroke-linecap="round" aria-hidden="true"><path d="' +
  glyph[k] +
  '"/></svg>';
const $ = (s) => document.querySelector(s),
  all = (s) => [...document.querySelectorAll(s)];

const p = JSON.parse($("#data").textContent),
  D = Math.max(1e-4, p.duration),
  { num, den } = p.tempo.time_sig;
const barSize = (num * 4) / den,
  segments = p.tempo.segments;

function slope(s) {
  return s.curve === "linear" && s.beat_end
    ? (s.bpm_end - s.bpm_start) / (s.beat_end - s.beat_start)
    : 0;
}
function seconds(beat) {
  const s = segments.findLast((v) => v.beat_start <= beat) || segments[0],
    m = slope(s),
    x = (beat - s.beat_start) / s.bpm_start;
  return s.time_start_sec + 60 * (Math.abs(m) < 1e-12 ? x : Math.log1p(m * x) / m);
}
function musical(time) {
  const s = segments.findLast((v) => v.time_start_sec <= time) || segments[0],
    m = slope(s),
    x = (time - s.time_start_sec) / 60;
  const delta = s.bpm_start * (Math.abs(m) < 1e-12 ? x : Math.expm1(m * x) / m);
  return { beat: s.beat_start + delta, bpm: s.bpm_start + m * delta };
}

const escapeText = (value) =>
  String(value)
    .replaceAll("&", "&amp;")
    .replaceAll("<", "&lt;")
    .replaceAll(">", "&gt;")
    .replaceAll('"', "&quot;");
const pad = (n) => String(n).padStart(2, "0");
const clock = (t) =>
  pad(Math.floor(t / 60)) +
  ":" +
  pad(Math.floor(t) % 60) +
  "." +
  String(Math.floor(t * 1000) % 1000).padStart(3, "0");
function bar(b) {
  const beats = (b * den) / 4;
  return b >= p.bars * barSize
    ? "尾音"
    : pad(1 + Math.floor(beats / num)) + "." + pad(1 + Math.floor(beats % num));
}
const pitch = (x) =>
  ["C", "C♯", "D", "D♯", "E", "F", "F♯", "G", "G♯", "A", "A♯", "B"][x % 12] + (Math.floor(x / 12) - 1);
const fixed = (n, digits = 2) => (Number.isFinite(n) ? n.toFixed(digits) : "—");
const compact = (n) => (Number.isFinite(n) ? String(+n.toFixed(4)) : "自动化");

const AUTO_COLORS = ["#f4be64", "#67e8f9", "#c084fc", "#6ee7b7", "#fb7185", "#7dd3fc"];
const PARAM_UNITS = {
  gain: "dB",
  db: "dB",
  drive: "dB",
  drive_db: "dB",
  trim: "dB",
  makeup_db: "dB",
  threshold_db: "dB",
  hz: "Hz",
  cutoff: "Hz",
  damping_hz: "Hz",
  hp_hz: "Hz",
  lp_hz: "Hz",
  rate_hz: "Hz",
  delay_ms: "ms",
  depth_ms: "ms",
  attack_ms: "ms",
  decay_ms: "ms",
  release_ms: "ms",
  pre_delay_ms: "ms",
  seconds: "s",
  bits: "bit",
  ratio: ":1",
};
const paramUnit = (k) => PARAM_UNITS[k] || "";
function fmtAutoVal(v, unit) {
  if (!Number.isFinite(v)) return "—";
  const abs = Math.abs(v);
  let clean;
  if (unit === "Hz" && abs >= 1000) {
    clean = (v / 1000).toFixed(abs >= 10000 ? 1 : 2).replace(/\.?0+$/, "") + "k";
  } else {
    const s =
      abs >= 1000 ? v.toFixed(0) : abs >= 100 ? v.toFixed(1) : abs >= 10 ? v.toFixed(2) : v.toFixed(3);
    clean = s.includes(".") ? s.replace(/\.?0+$/, "") : s;
  }
  return unit ? clean + " " + unit : clean;
}

function hashStep(step, seed) {
  let x = (step * 374761393 + ((seed || 0) | 0) * 668265263) | 0;
  x = Math.imul(x ^ (x >>> 13), 1274126177);
  x = x ^ (x >>> 16);
  return ((x >>> 0) / 4294967295) * 2 - 1;
}
function evalLfoUnit(lfo, beat, sec) {
  const cycles =
    (lfo.rate?.beats != null
      ? beat / Math.max(1e-9, lfo.rate.beats)
      : sec * Math.max(0, lfo.rate?.hz || 0)) + (lfo.phase || 0);
  if (!Number.isFinite(cycles)) return 0;
  const frac = ((cycles % 1) + 1) % 1;
  switch (lfo.shape || "sine") {
    case "triangle":
      return frac < 0.25 ? 4 * frac : frac < 0.75 ? 2 - 4 * frac : 4 * frac - 4;
    case "saw_up":
      return 2 * frac - 1;
    case "saw_down":
      return 1 - 2 * frac;
    case "square":
      return frac < 0.5 ? 1 : -1;
    case "sample_and_hold":
      return hashStep(Math.floor(cycles), lfo.seed || 0);
    default:
      return Math.sin(Math.PI * 2 * frac);
  }
}
function evalBendCurve(v0, v1, u, curve, tension) {
  if (!Number.isFinite(v0) || !Number.isFinite(v1) || !Number.isFinite(u)) return 0;
  if (curve === "step") return u < 1 ? v0 : v1;
  if (curve === "s_curve") return v0 + (v1 - v0) * (u * u * (3 - 2 * u));
  if (curve === "exp") {
    if (v0 > 0 && v1 > 0 && tension == null) return v0 * Math.pow(v1 / v0, u);
    const k = tension ?? 4;
    if (!Number.isFinite(k) || Math.abs(k) < 1e-6) return v0 + (v1 - v0) * u;
    return v0 + (v1 - v0) * (Math.expm1(k * u) / Math.expm1(k));
  }
  if (curve === "log") {
    const k = tension ?? 4;
    if (!Number.isFinite(k) || Math.abs(k) < 1e-6) return v0 + (v1 - v0) * u;
    return v0 + (v1 - v0) * (1 - Math.expm1(k * (1 - u)) / Math.expm1(k));
  }
  return v0 + (v1 - v0) * u;
}
function evalBreakpointsBinary(pts, pos) {
  if (!pts || !pts.length) return 0;
  if (pos <= pts[0].beat) return pts[0].value;
  const last = pts[pts.length - 1];
  if (pos >= last.beat) return last.value;
  let lo = 0,
    hi = pts.length;
  while (lo < hi) {
    const mid = (lo + hi) >> 1;
    if (pts[mid].beat <= pos) lo = mid + 1;
    else hi = mid;
  }
  const idx = Math.max(0, lo - 1);
  const p0 = pts[idx],
    p1 = pts[idx + 1];
  const u = Math.max(0, Math.min(1, (pos - p0.beat) / Math.max(1e-12, p1.beat - p0.beat)));
  return evalBendCurve(p0.value, p1.value, u, p0.curve || "linear", p0.tension);
}
function evalNoteBend(bend, ageSec, ageBeats) {
  const pts = bend?.points;
  if (!pts?.length) return 0;
  const pos = bend.unit === "beats" ? ageBeats : ageSec;
  if (pos <= pts[0].time) return pts[0].cents;
  const last = pts[pts.length - 1];
  if (pos >= last.time) return last.cents;
  let i = 0;
  while (i + 1 < pts.length && pts[i + 1].time <= pos) i++;
  const p0 = pts[i],
    p1 = pts[i + 1];
  const u = Math.max(0, Math.min(1, (pos - p0.time) / Math.max(1e-12, p1.time - p0.time)));
  return evalBendCurve(p0.cents, p1.cents, u, p0.curve, p0.tension);
}
function bendSummary(bend) {
  const pts = bend?.points;
  if (!pts?.length) return "";
  const fmt = (c) => (c > 0 ? "+" : "") + Math.round(c);
  const first = pts[0].cents,
    last = pts[pts.length - 1].cents;
  let peak = first,
    peakDist = 0;
  for (const pt of pts) {
    const d = Math.abs(pt.cents - first) + Math.abs(pt.cents - last);
    if (d > peakDist) {
      peakDist = d;
      peak = pt.cents;
    }
  }
  if (pts.length >= 3 && Math.abs(peak - first) >= 10 && Math.abs(peak - last) >= 10) {
    return fmt(first) + "→" + fmt(peak) + "→" + fmt(last) + "ct";
  }
  return fmt(first) + "→" + fmt(last) + "ct";
}

function parseTimelineParam(val) {
  if (val == null || typeof val !== "object") return null;
  if (Array.isArray(val)) {
    if (
      val.length >= 2 &&
      val.every((pt) => Array.isArray(pt) && pt.length === 2 && Number.isFinite(pt[0]) && Number.isFinite(pt[1]))
    ) {
      if (val[0][0] < 0) return null;
      for (let i = 1; i < val.length; i++) if (val[i][0] <= val[i - 1][0]) return null;
      const first = val[0][1];
      if (val.every((pt) => pt[1] === first)) return null;
      return {
        kind: "curve",
        points: val.map(([beat, value]) => ({ beat, value, curve: "linear", tension: null })),
        lfo: null,
      };
    }
    return null;
  }
  if (
    Array.isArray(val.points) &&
    val.points.length &&
    typeof val.points[0] === "object" &&
    "beat" in val.points[0] &&
    "value" in val.points[0]
  ) {
    if (val.mode === "note_time") return null;
    const pts = val.points.filter((pt) => pt && Number.isFinite(pt.beat) && Number.isFinite(pt.value));
    if (!pts.length) return null;
    const lfo = val.lfo && (val.lfo.depth || 0) > 0 ? val.lfo : null;
    const first = pts[0].value;
    if (!lfo && pts.every((pt) => pt.value === first)) return null;
    return { kind: lfo ? "curve+lfo" : "curve", points: pts, lfo };
  }
  if (val.lfo && typeof val.lfo === "object" && Number.isFinite(val.lfo.depth) && val.lfo.depth > 0) {
    return { kind: "lfo", points: null, lfo: val.lfo };
  }
  return null;
}

const autoRegistry = new Map();
let nextAutoRid = 1;
const SKIP_AUTO_KEYS = new Set([
  "kind",
  "type",
  "id",
  "name",
  "notes",
  "clips",
  "voices",
  "harmonics",
  "sidechain",
  "output",
  "clamp",
  "mode",
  "file",
  "path",
  "plugin",
  "plugin_path",
  "ir_file",
  "choke_group",
  "mute",
  "bypass",
  "sends",
  "fx",
  "source",
  "safety_ceiling_dbtp",
]);

function buildAutoEntry(chId, id, label, unit, parsed, colorIdx) {
  const { kind, points, lfo } = parsed;
  const evalBase = (beat) => (points ? evalBreakpointsBinary(points, beat) : lfo?.center || 0);
  const clampVal = (v) => {
    if (!Number.isFinite(v)) return 0;
    if (lfo?.clamp?.length === 2 && Number.isFinite(lfo.clamp[0]) && Number.isFinite(lfo.clamp[1])) {
      return Math.max(lfo.clamp[0], Math.min(lfo.clamp[1], v));
    }
    return v;
  };
  const evalAt = (beat, sec) => {
    let v = evalBase(beat);
    if (lfo) {
      const u = evalLfoUnit(lfo, beat, sec);
      v = points ? v + (lfo.center || 0) + (lfo.depth || 0) * u : (lfo.center || 0) + (lfo.depth || 0) * u;
    }
    return clampVal(v);
  };
  const evalRange = (beat) => {
    const base = evalBase(beat) + (points && lfo ? lfo.center || 0 : 0);
    const amp = lfo ? Math.abs(lfo.depth || 0) : 0;
    return [clampVal(base - amp), clampVal(base + amp), clampVal(base)];
  };
  let lo = Infinity,
    hi = -Infinity;
  if (points) {
    for (const pt of points) {
      const [a, b] = evalRange(pt.beat);
      if (a < lo) lo = a;
      if (b > hi) hi = b;
    }
  } else if (lfo) {
    const [a, b] = evalRange(0);
    lo = a;
    hi = b;
  }
  if (!Number.isFinite(lo) || !Number.isFinite(hi)) {
    lo = 0;
    hi = 1;
  }
  if (hi - lo < 1e-9) {
    lo -= 0.5;
    hi += 0.5;
  }
  const rid = String(nextAutoRid++);
  const entry = {
    rid,
    id,
    label,
    unit,
    kind,
    points,
    lfo,
    min: lo,
    max: hi,
    color: AUTO_COLORS[colorIdx % AUTO_COLORS.length],
    evalAt,
    evalRange,
  };
  autoRegistry.set(rid, { chId, auto: entry });
  return entry;
}

function extractChannelAutomations(chId, ch) {
  const out = [];
  const seen = new Set();
  const push = (id, label, unit, val) => {
    if (seen.has(id)) return;
    const parsed = parseTimelineParam(val);
    if (parsed) {
      seen.add(id);
      out.push(
        buildAutoEntry(
          chId,
          id,
          label + (parsed.kind === "lfo" && !label.includes("LFO") ? " (LFO)" : ""),
          unit,
          parsed,
          out.length,
        ),
      );
    }
  };
  const scanNested = (obj, idPrefix, labelPrefix) => {
    if (!obj || typeof obj !== "object") return;
    if (Array.isArray(obj)) {
      obj.forEach((el, idx) =>
        scanNested(el, idPrefix + "." + idx, labelPrefix ? labelPrefix + "[" + (idx + 1) + "]" : "[" + (idx + 1) + "]"),
      );
      return;
    }
    for (const [k, v] of Object.entries(obj)) {
      if (SKIP_AUTO_KEYS.has(k)) continue;
      const fullId = idPrefix ? idPrefix + "." + k : k;
      if (parseTimelineParam(v)) {
        push(fullId, labelPrefix ? labelPrefix + " · " + k : k, paramUnit(k), v);
      } else if (v && typeof v === "object") {
        if (v.type === "env_curve") {
          if (v.mode === "beat_time") push(fullId, labelPrefix ? labelPrefix + " · " + k : k, "", v);
          continue;
        }
        scanNested(v, fullId, labelPrefix ? labelPrefix + " · " + k : k);
      }
    }
  };
  try {
    push("gain", "gain", "dB", ch.gain);
    push("pan", "pan", "", ch.pan);
    for (const [k, v] of Object.entries(ch || {})) {
      if (k === "gain" || k === "pan" || SKIP_AUTO_KEYS.has(k)) continue;
      if (parseTimelineParam(v)) push(k, k, paramUnit(k), v);
    }
    for (const [sid, s] of Object.entries(ch.sends || {})) {
      push("send:" + sid + ".gain", "send · " + sid, "dB", s?.gain);
      if (s && typeof s === "object") {
        for (const [sk, sv] of Object.entries(s)) {
          if (sk === "gain" || sk === "tap") continue;
          push("send:" + sid + "." + sk, "send · " + sid + " · " + sk, paramUnit(sk), sv);
        }
      }
    }
    for (const [fi, fx] of (ch.fx || []).entries()) {
      if (!fx || typeof fx !== "object") continue;
      const fxLabel = fx.id || fx.fx_type || "fx" + fi;
      push("fx:" + fi + ".wet", fxLabel + " · wet", "", fx.wet);
      if (fx.kind && typeof fx.kind === "object") scanNested(fx.kind, "fx:" + fi, fxLabel);
    }
    const src = ch.source;
    if (src?.spec && typeof src.spec === "object") {
      if (src.kind === "modular" && src.spec.nodes) {
        for (const [nid, nd] of Object.entries(src.spec.nodes)) {
          if (nd?.type === "env_curve") {
            if (nd.mode === "beat_time") push("src.node." + nid, nid, "", nd);
            continue;
          }
          scanNested(nd, "src.node." + nid, nid);
        }
      } else if (src.kind === "drum_rack" && Array.isArray(src.spec.pads)) {
        src.spec.pads.forEach((pad, pi) => {
          const padLabel = pad?.name || "pad_" + pi;
          if (pad?.modular?.nodes) {
            for (const [nid, nd] of Object.entries(pad.modular.nodes)) {
              if (nd?.type === "env_curve") {
                if (nd.mode === "beat_time") {
                  push("src.pads." + pi + ".modular.nodes." + nid, padLabel + " · " + nid, "", nd);
                }
                continue;
              }
              scanNested(nd, "src.pads." + pi + ".modular.nodes." + nid, padLabel + " · " + nid);
            }
          }
        });
      } else if (src.kind === "clap" && src.spec.params) {
        for (const [pk, pv] of Object.entries(src.spec.params)) push("src.params." + pk, pk, "", pv);
      } else {
        scanNested(src.spec, "src", "");
      }
    }
  } catch (err) {
    console.warn("Automation extraction skipped for", chId, err);
  }
  return out;
}

function extractModularNoteCurves(ch) {
  const src = ch.source;
  if (!src || src.kind !== "modular" || !src.spec?.nodes) return { pitchBend: null, noteEnvs: [] };
  const nodes = src.spec.nodes;
  let pitchBend = null;
  const usedAsPitch = new Set();
  for (const nd of Object.values(nodes)) {
    if (nd?.type === "pitch" && nd.mod_in && nodes[nd.mod_in]?.type === "env_curve") {
      const env = nodes[nd.mod_in];
      if (env.mode === "note_time" && env.points?.length) {
        const scale = (nd.mod_semitones ?? 1) * 100;
        const pts = env.points.map((pt) => ({
          time: pt.beat,
          cents: pt.value * scale,
          curve: pt.curve || "linear",
          tension: pt.tension ?? null,
        }));
        const first = pts[0].cents;
        if (pts.some((pt) => Math.abs(pt.cents - first) > 1e-3)) {
          pitchBend = { unit: "seconds", points: pts, nodeId: nd.mod_in };
          usedAsPitch.add(nd.mod_in);
        }
      }
    }
  }
  const noteEnvs = [];
  for (const [nid, nd] of Object.entries(nodes)) {
    if (nd?.type === "env_curve" && nd.mode === "note_time" && nd.points?.length && !usedAsPitch.has(nid)) {
      let lo = Infinity,
        hi = -Infinity;
      for (const pt of nd.points) {
        if (pt.value < lo) lo = pt.value;
        if (pt.value > hi) hi = pt.value;
      }
      if (hi - lo > 1e-6) noteEnvs.push({ id: nid, label: nid, points: nd.points, min: lo, max: hi });
    }
  }
  return { pitchBend, noteEnvs };
}

// Channel registry & precomputed metadata
const colors = ["#fb9274", "#5eead4", "#a78bfa", "#60a5fa", "#f4be64", "#f472b6"];
const channels = new Map([
  ...Object.entries(p.tracks),
  ...Object.entries(p.buses),
  ["master", p.master],
]);
const audio = new Map(Object.entries(p.audio));
const outputs = [...Object.keys(p.buses), "master"];
const groups = new Map();
const destination = (ch) => ch.output?.id ?? "master";
const label = (n) => (n === "master" ? "Master" : n);
const playable = (n) => {
  const a = audio.get(n);
  return !!(a && a.playable !== false);
};

let noteCount = 0,
  clipCount = 0,
  totalTimelineAutos = 0;
for (const [cid, ch] of channels) {
  ch._autos = extractChannelAutomations(cid, ch);
  totalTimelineAutos += ch._autos.length;
  const mc = extractModularNoteCurves(ch);
  ch._modPitchBend = mc.pitchBend;
  ch._noteEnvs = mc.noteEnvs;
}
for (const name of p.order) {
  const t = channels.get(name);
  const id = destination(t);
  if (!groups.has(id)) groups.set(id, []);
  groups.get(id).push(name);
  const ns = t.source.notes;
  if (ns?.length) {
    noteCount += ns.length;
    let lo = 127,
      hi = 0,
      maxDur = 0;
    for (const v of ns) {
      if (v.key < lo) lo = v.key;
      if (v.key > hi) hi = v.key;
      if (v.duration_beats > maxDur) maxDur = v.duration_beats;
      if (Math.abs(v.pan || 0) > 1e-3) t._hasPan = true;
      if (v.bend?.points?.length) {
        t._hasBend = true;
        for (const pt of v.bend.points) {
          const semi = pt.cents / 100;
          if (Math.abs(semi) <= 6) {
            lo = Math.min(lo, Math.max(0, Math.floor(v.key + semi)));
            hi = Math.max(hi, Math.min(127, Math.ceil(v.key + semi)));
          }
        }
      }
    }
    if (t._modPitchBend?.points?.length) {
      let bLo = 0,
        bHi = 0;
      for (const pt of t._modPitchBend.points) {
        const s = pt.cents / 100;
        if (Math.abs(s) <= 6) {
          if (s < bLo) bLo = s;
          if (s > bHi) bHi = s;
        }
      }
      if (bLo < 0) lo = Math.max(0, Math.floor(lo + bLo));
      if (bHi > 0) hi = Math.min(127, Math.ceil(hi + bHi));
    }
    t._noteLo = lo;
    t._noteHi = hi;
    t._maxDur = maxDur;
  }
  clipCount += t.source.clips?.length || 0;
}

const names = [...groups.values()].flat();
const allNames = names.concat(outputs);
const tracksByBus = [...groups.keys()];
const returnBuses = Object.keys(p.buses).filter((id) => !groups.has(id));
const color = (n) => channels.get(n)?.color ?? "#8791a6";
for (const [i, name] of allNames.entries()) {
  const ch = channels.get(name),
    idx = tracksByBus.indexOf(ch.source ? destination(ch) : name);
  ch.color =
    name === "master" ? "#5eead4" : colors[(idx < 0 || groups.size === 1 ? i : idx) % colors.length];
  const a = audio.get(name);
  if (a?.wave) a.wave = Uint8Array.from(atob(a.wave), (x) => x.charCodeAt(0));
}

const sectionList = (() => {
  const list = p.sections.map((s) => [
    s.name,
    seconds((s.start_bar - 1) * barSize),
    seconds((s.end_bar - 1) * barSize),
    false,
  ]);
  const end = seconds(barSize * p.bars);
  if (D - end > 0.001) list.push(["尾音", end, D, true]);
  return list;
})();

// Shared UI state
let viewStart = 0,
  viewSpan = D;
const minSpan = Math.min(D, Math.max(0.4, seconds(barSize) * 0.5));
let followHead = true;
const MIN_ROW_H = 24,
  MAX_ROW_H = 260,
  MAX_CUSTOM_H = 540;
let rowHeight = names.length > 24 ? 30 : 40;
const trackHeights = new Map();
let showAllNotes = false;
const openAutoLanes = new Map();
const trackExprMode = new Map();
let hoverAuto = null;
let filterQuery = "";
let sideOpen = true;
let chosen = names.find((n) => playable(n)) || names[0] || "master",
  mode = noteCount ? "notes" : "waves",
  tab = "source",
  audioName = "master";
const folded = new Set();

function isAutoLaneOpen(chId, autoId) {
  return !!openAutoLanes.get(chId)?.has(autoId);
}
function hasOpenAutoLanes(chId) {
  return (openAutoLanes.get(chId)?.size || 0) > 0;
}
function openAutoCount() {
  let n = 0;
  for (const set of openAutoLanes.values()) n += set.size;
  return n;
}
function openAutoCountFor(chId) {
  return openAutoLanes.get(chId)?.size || 0;
}
function hasAutoUnder(chId, prefix) {
  if (!chId || !prefix) return false;
  const ch = channels.get(chId);
  return !!ch?._autos?.some((a) => a.id === prefix || a.id.startsWith(prefix + "."));
}
