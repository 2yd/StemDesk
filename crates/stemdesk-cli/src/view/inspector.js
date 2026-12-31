// Visual human-friendly inspector: signal chain, telemetry/micro-meters, EQ/ADSR/LFO/harmonics/FX/CLAP/DrumRack/Sampler cards, and raw disclosure.
const kv = (k, v) =>
  '<div class="kv"><span>' +
  escapeText(k) +
  "</span><b>" +
  escapeText(typeof v === "number" ? compact(v) : v) +
  "</b></div>";

const block = (name, hint, body, open = false, idAttr = "") =>
  "<details " +
  (idAttr ? 'id="' + escapeText(idAttr) + '" ' : "") +
  (open ? "open" : "") +
  "><summary>" +
  escapeText(name) +
  "<small>" +
  escapeText(hint) +
  '</small></summary><div class="params">' +
  body +
  "</div></details>";

function autoPinButton(chId, autoId, compactLabel = false) {
  if (!autoId) return "";
  const auto = channels.get(chId)?._autos?.find((a) => a.id === autoId);
  if (!auto) return "";
  const open = isAutoLaneOpen(chId, autoId);
  const txt = compactLabel ? (open ? "已展开" : "展开") : open ? "已在时间轴展开" : "在时间轴展开";
  return (
    '<button class="auto-pin ' +
    (open ? "on" : "") +
    '" data-autopin="' +
    auto.rid +
    '"' +
    (compactLabel ? ' data-compact="1"' : "") +
    ' title="' +
    (open ? "点击收起时间轴自动化轨" : "在时间轴展开此自动化轨") +
    '">' +
    I("auto", 11) +
    txt +
    "</button>"
  );
}

function paramPreviewNum(v, fallback = 0) {
  if (typeof v === "number" && Number.isFinite(v)) return v;
  if (Array.isArray(v) && v.length && Array.isArray(v[0]) && Number.isFinite(v[0][1])) return v[0][1];
  if (v && typeof v === "object") {
    if (Array.isArray(v.points) && v.points.length && Number.isFinite(v.points[0]?.value)) return v.points[0].value;
    if (v.lfo && Number.isFinite(v.lfo.center)) return v.lfo.center;
  }
  return fallback;
}

function renderLfoSvg(lfo, h = 58, cls = "plot") {
  const pts = [];
  const mid = h * 0.5;
  const amp = h * 0.36;
  const spec = { ...(lfo || {}), rate: { beats: 0.5 } };
  for (let i = 0; i <= 64; i++) {
    const f = i / 64;
    const u = evalLfoUnit(spec, f, f);
    pts.push((4 + 252 * f).toFixed(1) + "," + (mid - amp * u).toFixed(1));
  }
  return (
    '<svg class="' +
    cls +
    '" viewBox="0 0 260 ' +
    h +
    '" preserveAspectRatio="none"><path d="M0 ' +
    mid +
    'H260" stroke="rgba(255,255,255,0.06)"/><polyline points="' +
    pts.join(" ") +
    '" stroke="#67e8f9" stroke-width="1.65" fill="none"/></svg>'
  );
}

function sampleCurvePoints(rawPts, samples = 72) {
  const pts = rawPts.map((pt) =>
    Array.isArray(pt) ? { beat: pt[0], value: pt[1], curve: "linear", tension: null } : pt,
  );
  if (!pts.length) return { xs: [], low: 0, high: 1 };
  const first = pts[0].beat,
    last = pts[pts.length - 1].beat;
  const span = Math.max(1e-9, last - first);
  const posList = [];
  for (let i = 0; i <= samples; i++) posList.push(first + (i / samples) * span);
  for (let j = 0; j < pts.length; j++) {
    if (j > 0 && pts[j - 1].curve === "step") posList.push(Math.max(first, pts[j].beat - 1e-6));
    posList.push(pts[j].beat);
  }
  posList.sort((a, b) => a - b);
  let low = Infinity,
    high = -Infinity;
  const xs = [];
  let prev = -Infinity;
  for (const pos of posList) {
    if (pos - prev < 1e-8) continue;
    prev = pos;
    const val = evalBreakpointsBinary(pts, pos);
    if (val < low) low = val;
    if (val > high) high = val;
    xs.push([pos, val]);
  }
  return { xs, first, last, low, high };
}

function renderMiniAutoSvg(auto) {
  if (auto.lfo && !auto.points) return renderLfoSvg(auto.lfo, 24, "mini-plot");
  const rawPts = auto.points || [];
  if (!rawPts.length) return "";
  const { xs, first, last, low, high } = sampleCurvePoints(rawPts, 56);
  const xSpan = last - first || 1;
  const ySpan = high - low || 1;
  const xy = xs
    .map(([x, y]) =>
      [(3 + (254 * (x - first)) / xSpan).toFixed(1), (20 - (16 * (y - low)) / ySpan).toFixed(1)].join(","),
    )
    .join(" ");
  return (
    '<svg class="mini-plot" viewBox="0 0 260 24" preserveAspectRatio="none"><polygon points="3,22 ' +
    xy +
    ' 257,22" fill="' +
    auto.color +
    '" opacity=".15"/><polyline points="' +
    xy +
    '" stroke="' +
    auto.color +
    '" stroke-width="1.6" fill="none"/></svg>'
  );
}

// Stack uses unsuffixed keys, modular nodes use *_ms. Match the timeline
// at beat zero (including LFO phase) and keep the full automation below it.
function renderAdsrPreview(chId, spec, prefix = "src") {
  const stack = prefix === "src";
  const labels = ["attack_ms", "decay_ms", "sustain", "release_ms"];
  const keys = stack ? ["attack", "decay", "sustain", "release"] : labels;
  const defaults = stack ? [5, 120, 0.82, 65] : [5, 120, 0.8, 80];
  const autos = channels.get(chId)?._autos || [];
  const lanes = keys.map((key) => autos.find((a) => a.id === prefix + "." + key));
  const values = keys.map((key, i) => lanes[i]?.evalAt(0, 0) ?? paramPreviewNum(spec[key], defaults[i]));
  return (
    (lanes.some(Boolean) ? '<div class="sub-title">包络起始值</div>' : "") +
    renderAdsrSvg(...values) +
    '<div class="knob-grid" style="margin-top:6px">' +
    labels.map((key, i) => renderKnob(key, values[i])).join("") +
    "</div>" +
    lanes.filter(Boolean).map((a) => renderInlineAuto(chId, a.id)).join("")
  );
}

function renderAdsrSvg(aMs, dMs, sus, rMs) {
  const a = Math.max(0.5, paramPreviewNum(aMs, 1));
  const d = Math.max(1, paramPreviewNum(dMs, 10));
  const s = Math.max(0, Math.min(1, paramPreviewNum(sus, 0.5)));
  const r = Math.max(1, paramPreviewNum(rMs, 10));
  const logW = (ms) => Math.log10(1 + ms * 0.25);
  const wa = logW(a),
    wd = logW(d),
    ws = 0.75,
    wr = logW(r);
  const tot = Math.max(0.1, wa + wd + ws + wr);
  const x0 = 6,
    span = 248;
  const xA = x0 + (wa / tot) * span;
  const xD = xA + (wd / tot) * span;
  const xS = xD + (ws / tot) * span;
  const xR = x0 + span;
  const yBot = 52,
    yTop = 8;
  const ySus = yBot - s * (yBot - yTop);
  const pts = `${x0},${yBot} ${xA.toFixed(1)},${yTop} ${xD.toFixed(1)},${ySus.toFixed(1)} ${xS.toFixed(1)},${ySus.toFixed(1)} ${xR},${yBot}`;
  return (
    '<svg class="plot" viewBox="0 0 260 58" preserveAspectRatio="none"><path d="M0 52H260M0 30H260M0 8H260" stroke="rgba(255,255,255,0.06)"/><polygon points="' +
    pts +
    '" fill="var(--c)" opacity=".14"/><polyline points="' +
    pts +
    '" stroke="var(--c)" stroke-width="1.75" fill="none" stroke-linejoin="round"/></svg>'
  );
}

function renderHarmonicsSvg(harmonics) {
  if (!Array.isArray(harmonics) || !harmonics.length) return "";
  const max = Math.max(1e-6, ...harmonics.map((v) => Math.abs(v)));
  const n = harmonics.length;
  const gap = 3;
  const bw = Math.max(4, (248 - gap * (n - 1)) / n);
  const bars = harmonics
    .map((v, i) => {
      const h = Math.max(1.5, (Math.abs(v) / max) * 44);
      const x = 6 + i * (bw + gap);
      const y = 52 - h;
      return `<rect x="${x.toFixed(1)}" y="${y.toFixed(1)}" width="${bw.toFixed(1)}" height="${h.toFixed(1)}" rx="1.5" fill="var(--c)" opacity="${(0.45 + 0.55 * (Math.abs(v) / max)).toFixed(2)}"/>`;
    })
    .join("");
  return `<svg class="plot" viewBox="0 0 260 58" preserveAspectRatio="none"><path d="M0 52H260" stroke="rgba(255,255,255,0.08)"/>${bars}</svg>`;
}

// Audio EQ Cookbook biquad frequency response for filter & EQ FX cards
function biquadMagDb(mode, f0, q, gainDb, slopeDb, freq, fs) {
  const fc = Math.max(10, Math.min(fs * 0.49, f0));
  const w0 = (2 * Math.PI * fc) / fs;
  const cosW0 = Math.cos(w0);
  const sinW0 = Math.sin(w0);
  const Q = Math.max(0.1, q || 0.7071);
  const alpha = sinW0 / (2 * Q);
  const A = Math.pow(10, (gainDb || 0) / 40);
  let b0 = 1,
    b1 = 0,
    b2 = 0,
    a0 = 1,
    a1 = 0,
    a2 = 0;

  if (mode === "lp" || mode === "sweep") {
    b0 = (1 - cosW0) / 2;
    b1 = 1 - cosW0;
    b2 = (1 - cosW0) / 2;
    a0 = 1 + alpha;
    a1 = -2 * cosW0;
    a2 = 1 - alpha;
  } else if (mode === "hp") {
    b0 = (1 + cosW0) / 2;
    b1 = -(1 + cosW0);
    b2 = (1 + cosW0) / 2;
    a0 = 1 + alpha;
    a1 = -2 * cosW0;
    a2 = 1 - alpha;
  } else if (mode === "bp") {
    b0 = alpha;
    b1 = 0;
    b2 = -alpha;
    a0 = 1 + alpha;
    a1 = -2 * cosW0;
    a2 = 1 - alpha;
  } else if (mode === "notch") {
    b0 = 1;
    b1 = -2 * cosW0;
    b2 = 1;
    a0 = 1 + alpha;
    a1 = -2 * cosW0;
    a2 = 1 - alpha;
  } else if (mode === "bell") {
    b0 = 1 + alpha * A;
    b1 = -2 * cosW0;
    b2 = 1 - alpha * A;
    a0 = 1 + alpha / A;
    a1 = -2 * cosW0;
    a2 = 1 - alpha / A;
  } else if (mode === "low_shelf") {
    const sqA = 2 * Math.sqrt(A) * alpha;
    b0 = A * (A + 1 - (A - 1) * cosW0 + sqA);
    b1 = 2 * A * (A - 1 - (A + 1) * cosW0);
    b2 = A * (A + 1 - (A - 1) * cosW0 - sqA);
    a0 = A + 1 + (A - 1) * cosW0 + sqA;
    a1 = -2 * (A - 1 + (A + 1) * cosW0);
    a2 = A + 1 + (A - 1) * cosW0 - sqA;
  } else if (mode === "high_shelf") {
    const sqA = 2 * Math.sqrt(A) * alpha;
    b0 = A * (A + 1 + (A - 1) * cosW0 + sqA);
    b1 = -2 * A * (A - 1 + (A + 1) * cosW0);
    b2 = A * (A + 1 + (A - 1) * cosW0 - sqA);
    a0 = A + 1 - (A - 1) * cosW0 + sqA;
    a1 = 2 * (A - 1 - (A + 1) * cosW0);
    a2 = A + 1 - (A - 1) * cosW0 - sqA;
  } else {
    return 0;
  }

  const w = (2 * Math.PI * freq) / fs;
  const c1 = Math.cos(w),
    s1 = Math.sin(w),
    c2 = Math.cos(2 * w),
    s2 = Math.sin(2 * w);
  const nr = b0 + b1 * c1 + b2 * c2;
  const ni = -b1 * s1 - b2 * s2;
  const dr = a0 + a1 * c1 + a2 * c2;
  const di = -a1 * s1 - a2 * s2;
  const magSq = (nr * nr + ni * ni) / Math.max(1e-24, dr * dr + di * di);
  const stages = (mode === "lp" || mode === "hp") && slopeDb > 12 ? Math.max(1, Math.round(slopeDb / 12)) : 1;
  return stages * 10 * Math.log10(Math.max(1e-12, magSq));
}

function renderEqResponseSvg(fx) {
  const k = fx?.kind;
  if (!k || typeof k !== "object") return "";
  const type = k.kind || fx.fx_type;
  const bands = [];
  let isDynamic = false;
  if (type === "eq" && Array.isArray(k.bands)) {
    for (const b of k.bands) {
      if (!b || !b.mode) continue;
      bands.push({
        mode: b.mode,
        hz: paramPreviewNum(b.hz, 1000),
        q: paramPreviewNum(b.q, 0.707),
        db: paramPreviewNum(b.db, 0),
        rangeDb: 0,
        slope: b.slope_db || 12,
      });
    }
  } else if (type === "dynamic_eq" && Array.isArray(k.bands)) {
    isDynamic = true;
    for (const b of k.bands) {
      if (!b || b.bypass) continue;
      bands.push({
        mode: b.mode || "bell",
        hz: paramPreviewNum(b.hz, 1000),
        q: paramPreviewNum(b.q, 1.0),
        db: paramPreviewNum(b.gain_db, 0),
        rangeDb: paramPreviewNum(b.range_db, -6),
        slope: 12,
      });
    }
  } else if (["lp", "hp", "bp", "notch", "bell", "low_shelf", "high_shelf", "sweep"].includes(type)) {
    bands.push({
      mode: type,
      hz: paramPreviewNum(k.hz, 1000),
      q: paramPreviewNum(k.q, 0.707),
      db: paramPreviewNum(k.db, 0),
      rangeDb: 0,
      slope: k.slope_db || 12,
    });
  } else {
    return "";
  }
  if (!bands.length) return "";

  const fs = p.sampleRate || 48000;
  const fMin = 20,
    fMax = 20000;
  const logMin = Math.log10(fMin),
    logSpan = Math.log10(fMax) - logMin;
  const freqToX = (f) => 4 + (252 * (Math.log10(Math.max(fMin, Math.min(fMax, f))) - logMin)) / logSpan;
  const dbToY = (db) => 33 - (Math.max(-18, Math.min(18, db)) / 18) * 26;

  const pts = [];
  const dynPts = [];
  for (let i = 0; i <= 84; i++) {
    const f = Math.pow(10, logMin + (i / 84) * logSpan);
    let totalDb = 0;
    let totalDynDb = 0;
    for (const b of bands) {
      totalDb += biquadMagDb(b.mode, b.hz, b.q, b.db, b.slope, f, fs);
      if (isDynamic) totalDynDb += biquadMagDb(b.mode, b.hz, b.q, b.db + b.rangeDb, b.slope, f, fs);
    }
    const px = freqToX(f).toFixed(1);
    pts.push(px + "," + dbToY(totalDb).toFixed(1));
    if (isDynamic) dynPts.push(px + "," + dbToY(totalDynDb).toFixed(1));
  }
  const gridX = [100, 1000, 10000]
    .map((f) => {
      const x = freqToX(f).toFixed(1);
      return `<path d="M${x} 4V62" stroke="rgba(255,255,255,0.06)"/>`;
    })
    .join("");
  const dots = bands
    .map((b) => {
      const cx = freqToX(b.hz).toFixed(1);
      let dbAtF = 0;
      for (const bb of bands) dbAtF += biquadMagDb(bb.mode, bb.hz, bb.q, bb.db + (isDynamic ? bb.rangeDb : 0), bb.slope, b.hz, fs);
      const cy = dbToY(dbAtF).toFixed(1);
      const fill = isDynamic ? (b.rangeDb < 0 ? "#f4be64" : "#67e8f9") : "var(--c)";
      return `<circle cx="${cx}" cy="${cy}" r="2.6" fill="${fill}" stroke="#0d1017" stroke-width="1.2"/>`;
    })
    .join("");
  const dynOverlay = isDynamic
    ? '<polygon points="' +
      pts.join(" ") +
      " " +
      [...dynPts].reverse().join(" ") +
      '" fill="#f4be64" opacity=".16"/><polyline points="' +
      dynPts.join(" ") +
      '" stroke="#f4be64" stroke-width="1.45" stroke-dasharray="3 2" fill="none"/>'
    : "";

  return (
    '<svg class="plot eq-plot" viewBox="0 0 260 66" preserveAspectRatio="none">' +
    gridX +
    '<path d="M0 33H260" stroke="rgba(255,255,255,0.14)"/><path d="M0 15.7H260M0 50.3H260" stroke="rgba(255,255,255,0.05)"/>' +
    '<polygon points="4,33 ' +
    pts.join(" ") +
    ' 256,33" fill="var(--c)" opacity=".14"/>' +
    dynOverlay +
    '<polyline points="' +
    pts.join(" ") +
    '" stroke="var(--c)" stroke-width="1.65" fill="none"/>' +
    dots +
    '<text x="58" y="63" fill="#6f798f" font-size="8" font-family="monospace">100</text>' +
    '<text x="142" y="63" fill="#6f798f" font-size="8" font-family="monospace">1k</text>' +
    '<text x="225" y="63" fill="#6f798f" font-size="8" font-family="monospace">10k</text></svg>'
  );
}

function renderPointsSparkline(k, rawPts, mode, chId, pinId, accent, unit = "") {
  const { xs, first, last, low, high } = sampleCurvePoints(rawPts, 72);
  const xSpan = last - first || 1;
  const ySpan = high - low || 1;
  const xy = xs
    .map(([x, y]) =>
      [(4 + (252 * (x - first)) / xSpan).toFixed(1), (52 - (44 * (y - low)) / ySpan).toFixed(1)].join(","),
    )
    .join(" ");
  const rawPairs = rawPts.map((pt) => (Array.isArray(pt) ? pt : [pt.beat, pt.value]));
  const pin = chId ? autoPinButton(chId, pinId) : "";
  const stroke = accent || "var(--c)";
  const rangeTxt = unit ? fmtAutoVal(low, unit) + " ~ " + fmtAutoVal(high, unit) : compact(low) + " ~ " + compact(high);
  return (
    (k != null
      ? '<div class="kv"><span>' +
        escapeText(k) +
        "</span>" +
        pin +
        "<b>" +
        escapeText(rangeTxt) +
        "</b></div>"
      : "") +
    '<svg class="plot" viewBox="0 0 260 58" preserveAspectRatio="none"><path d="M0 8H260M0 30H260M0 52H260" stroke="rgba(255,255,255,0.06)"/><polygon points="4,54 ' +
    xy +
    ' 256,54" fill="' +
    stroke +
    '" opacity=".12"/><polyline points="' +
    xy +
    '" stroke="' +
    stroke +
    '" stroke-width="1.65" fill="none"/></svg>' +
    block(
      "控制点",
      rawPts.length,
      rawPairs
        .slice(0, 120)
        .map(([x, y], i) =>
          kv(
            compact(x) + (mode === "note_time" ? " s" : " 拍"),
            (unit ? fmtAutoVal(y, unit) : compact(y)) +
              (!Array.isArray(rawPts[i]) && rawPts[i].curve ? " · " + rawPts[i].curve : ""),
          ),
        )
        .join("") +
        (rawPairs.length > 120 ? kv("其余控制点", "共 " + rawPairs.length + " 点，可在时间轴查看") : ""),
    )
  );
}

function knobFrac(k, v) {
  if (!Number.isFinite(v)) return null;
  if (
    k === "wet" ||
    k === "sustain" ||
    k === "feedback" ||
    k === "mix" ||
    k === "depth" ||
    k === "pulse_width" ||
    k === "spread"
  ) {
    return Math.max(0, Math.min(1, v));
  }
  if (
    k === "hz" ||
    k === "freq_hz" ||
    k === "cutoff" ||
    k === "hp_hz" ||
    k === "lp_hz" ||
    k === "damping_hz" ||
    k === "low_hz" ||
    k === "high_hz" ||
    k === "min_hz" ||
    k === "max_hz" ||
    k === "tone_hz" ||
    k === "sc_hp_hz"
  ) {
    return Math.max(0, Math.min(1, (Math.log10(Math.max(20, v)) - Math.log10(20)) / (Math.log10(20000) - Math.log10(20))));
  }
  if (
    k === "db" ||
    k === "gain" ||
    k === "gain_db" ||
    k === "dry_db" ||
    k === "range_db" ||
    k === "trim" ||
    k === "trim_db" ||
    k === "in_gain_db" ||
    k === "out_gain_db" ||
    k === "attack_db" ||
    k === "sustain_db"
  ) {
    return Math.max(0, Math.min(1, (v + 24) / 48));
  }
  if (k === "ceiling_db" || k === "ceiling_dbtp" || k === "threshold" || k === "threshold_db") {
    return Math.max(0, Math.min(1, (v + 48) / 48));
  }
  if (k === "drive" || k === "drive_db") return Math.max(0, Math.min(1, v / 24));
  if (k === "haas_ms" || k === "lookahead_ms" || k === "delay_ms") return Math.max(0, Math.min(1, v / 30));
  if (k === "bits") return Math.max(0, Math.min(1, v / 16));
  if (k === "q") return Math.max(0, Math.min(1, Math.log10(1 + v) / Math.log10(16)));
  if (v >= 0 && v <= 1) return v;
  return null;
}

function renderKnob(k, v) {
  const unit = paramUnit(k);
  const txt = typeof v === "number" ? fmtAutoVal(v, unit) : String(v);
  const frac = typeof v === "number" ? knobFrac(k, v) : null;
  return (
    '<div class="knob"><div class="knob-top"><span title="' +
    escapeText(k) +
    '">' +
    escapeText(k) +
    "</span><b>" +
    escapeText(txt) +
    "</b></div>" +
    (frac != null
      ? '<div class="knob-track"><i style="width:' + Math.round(frac * 100) + '%"></i></div>'
      : "") +
    "</div>"
  );
}

const DEFAULT_NOISE = {
  max: 1000000,
  min: -1000000,
  offset: 0,
  scale: 1,
  seed: 0,
  phase: 0,
  oversample: 1,
  retrigger: true,
  octave: 0,
  semitones: 0,
  cents: 0,
  detune_cents: 0,
  mod_semitones: 0,
};

const WIRING_KEYS = new Set([
  "input",
  "in",
  "in_a",
  "in_b",
  "a",
  "b",
  "freq",
  "mod_in",
  "mod",
  "sync_in",
  "mid",
  "side",
  "gate",
  "trig",
  "trigger",
  "output",
  "out",
  "pitch",
  "cv",
  "key",
]);

function isBoilerplateField(k, v) {
  return k in DEFAULT_NOISE && DEFAULT_NOISE[k] === v;
}

function baseName(str) {
  return String(str || "").split(/[\\/]/).pop() || String(str || "");
}

function extractPresetInfo(preset) {
  if (!preset || preset === "Default") return null;
  if (typeof preset === "string") {
    return { kind: "Preset", path: preset, name: baseName(preset), macros: null };
  }
  if (typeof preset === "object") {
    if (preset.SurgeFxp && typeof preset.SurgeFxp === "object") {
      const pth = preset.SurgeFxp.path || "";
      return {
        kind: "SurgeFXP",
        path: pth,
        name: baseName(pth),
        macros: preset.SurgeFxp.macros && typeof preset.SurgeFxp.macros === "object" ? preset.SurgeFxp.macros : null,
      };
    }
    if (preset.ClapState && typeof preset.ClapState === "object") {
      const pth = preset.ClapState.path || "";
      return { kind: "ClapState", path: pth, name: baseName(pth), macros: null };
    }
    for (const [k, v] of Object.entries(preset)) {
      if (typeof v === "string") return { kind: k, path: v, name: baseName(v), macros: null };
      if (v && typeof v === "object" && typeof v.path === "string") {
        return { kind: k, path: v.path, name: baseName(v.path), macros: v.macros || null };
      }
    }
  }
  return null;
}

function renderInlineAuto(chId, autoId, trimPrefix = "") {
  const auto = channels.get(chId)?._autos?.find((a) => a.id === autoId);
  if (!auto) return "";
  let shortLbl = auto.label;
  if (trimPrefix && shortLbl.startsWith(trimPrefix)) shortLbl = shortLbl.slice(trimPrefix.length);
  const rangeTxt = fmtAutoVal(auto.min, auto.unit) + " ~ " + fmtAutoVal(auto.max, auto.unit);
  return (
    '<div class="inline-auto" style="--ac:' +
    auto.color +
    '"><div class="inline-auto-top"><i class="auto-dot"></i><span class="inline-auto-name" title="' +
    escapeText(auto.label) +
    '">' +
    escapeText(shortLbl) +
    '</span><small class="inline-auto-range">' +
    escapeText(rangeTxt) +
    "</small>" +
    autoPinButton(chId, auto.id, true) +
    "</div>" +
    renderMiniAutoSvg(auto) +
    "</div>"
  );
}

function renderStructuredParam(k, v) {
  if (v == null || typeof v !== "object" || parseTimelineParam(v)) return "";
  if (Array.isArray(v)) {
    if (!v.length) return "";
    if (v.every((x) => typeof x === "number" && Number.isFinite(x))) {
      const max = Math.max(1e-6, ...v.map((x) => Math.abs(x)));
      const unit = paramUnit(k);
      const cols = v
        .map((val, idx) => {
          const pct = Math.max(8, Math.round((Math.abs(val) / max) * 100));
          return (
            '<div class="arr-bar"><div class="arr-bar-top"><span>#' +
            (idx + 1) +
            "</span><b>" +
            escapeText(fmtAutoVal(val, unit)) +
            '</b></div><div class="knob-track"><i style="width:' +
            pct +
            '%"></i></div></div>'
          );
        })
        .join("");
      return '<div class="sub-block"><div class="sub-title">' + escapeText(k) + '</div><div class="arr-bars">' + cols + "</div></div>";
    }
    // Mixed numeric + automated Param arrays (e.g. multiband_drive.drive / split_drive.gain)
    if (v.some((x) => typeof x === "number" || parseTimelineParam(x)) && !v.every((x) => x && typeof x === "object" && !Array.isArray(x) && !parseTimelineParam(x))) {
      const unit = paramUnit(k);
      const cells = v
        .map((el, idx) => {
          if (parseTimelineParam(el)) {
            return '<span class="sub-cell auto"><span>#' + (idx + 1) + "</span><em>AUTO</em></span>";
          }
          const txt = typeof el === "number" ? fmtAutoVal(el, unit) : String(el);
          return '<span class="sub-cell"><span>#' + (idx + 1) + "</span><b>" + escapeText(txt) + "</b></span>";
        })
        .join("");
      return '<div class="sub-block"><div class="sub-title">' + escapeText(k) + '</div><div class="sub-row"><div class="sub-cells">' + cells + "</div></div></div>";
    }
    if (v.every((x) => x && typeof x === "object" && !Array.isArray(x))) {
      const rows = v
        .map((item, idx) => {
          const cells = [];
          for (const [fk, fv] of Object.entries(item)) {
            if (fv == null || isBoilerplateField(fk, fv)) continue;
            if (parseTimelineParam(fv)) {
              cells.push('<span class="sub-cell auto">' + escapeText(fk) + " <em>AUTO</em></span>");
            } else if (typeof fv !== "object") {
              const txt = typeof fv === "number" ? fmtAutoVal(fv, paramUnit(fk)) : String(fv);
              cells.push('<span class="sub-cell"><span>' + escapeText(fk) + "</span><b>" + escapeText(txt) + "</b></span>");
            }
          }
          if (!cells.length) return "";
          return '<div class="sub-row"><small>#' + (idx + 1) + '</small><div class="sub-cells">' + cells.join("") + "</div></div>";
        })
        .filter(Boolean)
        .join("");
      if (!rows) return "";
      return '<div class="sub-block"><div class="sub-title">' + escapeText(k) + " (" + v.length + ")</div>" + rows + "</div>";
    }
    return "";
  }
  if (v.type === "env_curve") return "";
  const knobs = [];
  for (const [fk, fv] of Object.entries(v)) {
    if (fv == null || typeof fv === "object" || isBoilerplateField(fk, fv)) continue;
    knobs.push(renderKnob(fk, fv));
  }
  if (!knobs.length) return "";
  return '<div class="sub-block"><div class="sub-title">' + escapeText(k) + '</div><div class="knob-grid">' + knobs.join("") + "</div></div>";
}

function renderSingleModularNodeCard(chId, nid, displayId, nd, allNodes, nodePrefix) {
  const type = nd.type;
  const prefix = nodePrefix + nid;
  const nodeAutos = (channels.get(chId)?._autos || []).filter(
    (a) => a.id === prefix || a.id.startsWith(prefix + "."),
  );
  if (type === "adsr") {
    return (
      '<div class="vis-card"><div class="vis-head"><strong>' +
      escapeText(displayId) +
      '</strong><span class="vis-tag accent">ADSR</span></div>' +
      renderAdsrPreview(chId, nd, prefix) +
      "</div>"
    );
  }
  if (type === "env_curve") {
    const pinId = nd.mode === "beat_time" ? prefix : null;
    return (
      '<div class="vis-card"><div class="vis-head"><strong>' +
      escapeText(displayId) +
      '</strong><span class="vis-tag">' +
      escapeText(nd.mode === "note_time" ? "note_time" : "beat_time") +
      "</span></div>" +
      renderPointsSparkline("curve", nd.points || [], nd.mode, chId, pinId) +
      "</div>"
    );
  }
  if (type === "lfo") {
    const lfoSpec = nd.spec || nd;
    const rateTxt =
      lfoSpec.rate?.beats != null
        ? compact(lfoSpec.rate.beats) + " beats"
        : lfoSpec.rate?.hz != null
          ? fmtAutoVal(lfoSpec.rate.hz, "Hz")
          : "—";
    return (
      '<div class="vis-card"><div class="vis-head"><strong>' +
      escapeText(displayId) +
      '</strong><span class="vis-tag accent">LFO</span><span class="vis-tag">' +
      escapeText(lfoSpec.shape || "sine") +
      "</span></div>" +
      renderLfoSvg(lfoSpec) +
      '<div class="knob-grid" style="margin-top:6px">' +
      renderKnob("rate", rateTxt) +
      renderKnob("depth", lfoSpec.depth ?? 1) +
      (lfoSpec.center ? renderKnob("center", lfoSpec.center) : "") +
      (lfoSpec.phase ? renderKnob("phase", lfoSpec.phase) : "") +
      (lfoSpec.retrigger ? renderKnob("retrigger", "on") : "") +
      "</div></div>"
    );
  }

  const wires = [];
  const knobs = [];
  const nested = [];
  for (const [k, v] of Object.entries(nd)) {
    if (k === "type" || v == null || isBoilerplateField(k, v)) continue;
    if (typeof v === "string" && (WIRING_KEYS.has(k) || Object.hasOwn(allNodes, v))) {
      wires.push(k === "input" || k === "in" ? "← " + v : k + ": " + v);
      continue;
    }
    if (typeof v === "object") {
      const sub = renderStructuredParam(k, v);
      if (sub) nested.push(sub);
      continue;
    }
    knobs.push(renderKnob(k, v));
  }
  const autoBlocks = nodeAutos.map((a) => renderInlineAuto(chId, a.id, nid + " · ")).join("");
  return (
    '<div class="vis-card"><div class="vis-head"><strong>' +
    escapeText(displayId) +
    '</strong><span class="vis-tag accent">' +
    escapeText(type) +
    "</span>" +
    (wires.length
      ? '<span class="vis-wire" title="' + escapeText(wires.join(" · ")) + '">' + escapeText(wires.join(" · ")) + "</span>"
      : "") +
    "</div>" +
    (knobs.length ? '<div class="knob-grid">' + knobs.join("") + "</div>" : "") +
    nested.join("") +
    autoBlocks +
    "</div>"
  );
}

function renderModularCards(chId, spec, nodePrefix = "src.node.") {
  const nodes = spec?.nodes || {};
  const topCards = [];
  const subGroups = new Map();
  const plumbing = [];

  for (const [nid, nd] of Object.entries(nodes)) {
    if (!nd || typeof nd !== "object") continue;
    const prefix = nodePrefix + nid;
    const nodeAutos = (channels.get(chId)?._autos || []).filter(
      (a) => a.id === prefix || a.id.startsWith(prefix + "."),
    );
    if (nd.type === "pitch" && !nodeAutos.length && !nd.octave && !nd.semitones && !nd.cents && !nd.mod_in) {
      plumbing.push(nid + " (pitch)");
      continue;
    }
    const splitIdx = nid.indexOf("__");
    if (splitIdx > 0) {
      const sgName = nid.slice(0, splitIdx);
      const innerName = nid.slice(splitIdx + 2);
      if (!subGroups.has(sgName)) subGroups.set(sgName, []);
      subGroups
        .get(sgName)
        .push(renderSingleModularNodeCard(chId, nid, innerName, nd, nodes, nodePrefix));
    } else {
      topCards.push(renderSingleModularNodeCard(chId, nid, nid, nd, nodes, nodePrefix));
    }
  }

  let sgHtml = "";
  for (const [sgName, sgCards] of subGroups) {
    sgHtml +=
      '<details class="sg-group" open><summary><span class="vis-tag accent">SUBGRAPH</span><strong>' +
      escapeText(sgName) +
      "</strong><small>" +
      sgCards.length +
      ' 节点</small></summary><div class="sg-body">' +
      sgCards.join("") +
      "</div></details>";
  }

  const metaLine =
    '<div class="chain" style="margin:0 0 9px"><span class="chain-chip src">' +
    escapeText(spec.polyphony || "poly") +
    (spec.polyphony === "poly" ? " · " + (spec.max_voices || 8) + "v" : "") +
    "</span>" +
    (spec.glide_ms ? '<span class="chain-chip">glide ' + compact(spec.glide_ms) + " ms</span>" : "") +
    (spec.output ? '<span class="chain-chip">out: ' + escapeText(spec.output) + "</span>" : "") +
    (plumbing.length ? '<span class="chain-chip">' + escapeText(plumbing.join(" · ")) + "</span>" : "") +
    "</div>";
  return metaLine + sgHtml + topCards.join("");
}

function renderStackCards(chId, spec) {
  const spreadAuto = (channels.get(chId)?._autos || []).find((a) => a.id === "src.spread");
  const voiceRows = (spec.voices || [])
    .map((v, i) => {
      let det, g, pan;
      if (Array.isArray(v)) [det, g, pan] = v;
      else if (v && typeof v === "object") {
        det = v.detune ?? v.cents ?? v.detune_cents ?? 0;
        g = v.gain ?? v.level ?? 1;
        pan = v.pan ?? 0;
      } else return "";
      const panTxt = !pan ? "C" : pan > 0 ? "R" + Math.round(pan * 100) : "L" + Math.round(-pan * 100);
      return (
        '<div class="sub-row"><small>V' +
        (i + 1) +
        '</small><div class="sub-cells"><span class="sub-cell"><span>detune</span><b>' +
        (det > 0 ? "+" : "") +
        compact(det) +
        ' ct</b></span><span class="sub-cell"><span>amp</span><b>' +
        compact(g) +
        '</b></span><span class="sub-cell"><span>pan</span><b>' +
        panTxt +
        "</b></span></div></div>"
      );
    })
    .filter(Boolean)
    .join("");
  const filterCard = spec.filter
    ? '<div class="vis-card"><div class="vis-head"><strong>Filter</strong><span class="vis-tag accent">LP</span></div><div class="knob-grid">' +
      renderKnob("hz", spec.filter.hz) +
      renderKnob("q", spec.filter.q) +
      (spec.filter.env_amount ? renderKnob("env_amount", spec.filter.env_amount) : "") +
      (spec.filter.decay_ms ? renderKnob("decay_ms", spec.filter.decay_ms) : "") +
      "</div></div>"
    : "";
  return (
    '<div class="vis-card"><div class="vis-head"><strong>Harmonics</strong><span class="vis-tag accent">' +
    (spec.harmonics?.length || 0) +
    " partials</span></div>" +
    renderHarmonicsSvg(spec.harmonics) +
    "</div>" +
    '<div class="vis-card"><div class="vis-head"><strong>Envelope</strong><span class="vis-tag">ADSR</span></div>' +
    renderAdsrPreview(chId, spec) +
    "</div>" +
    filterCard +
    '<div class="vis-card"><div class="vis-head"><strong>Voices</strong><span class="vis-tag">' +
    (spec.voices?.length || 0) +
    " layers</span></div>" +
    (voiceRows ? '<div class="sub-block" style="margin-top:0">' + voiceRows + "</div>" : "") +
    '<div class="knob-grid" style="margin-top:6px">' +
    (typeof spec.spread === "number" ? renderKnob("spread", spec.spread) : "") +
    (spec.drift ? renderKnob("drift", spec.drift) : "") +
    (spec.glide ? renderKnob("glide_ms", spec.glide) : "") +
    (spec.bend ? renderKnob("bend", spec.bend + " st") : "") +
    "</div>" +
    (spreadAuto ? renderInlineAuto(chId, spreadAuto.id) : "") +
    "</div>"
  );
}

function renderSamplerCards(chId, spec) {
  const zones = spec?.zones || [];
  const chips = zones
    .map((z, i) => {
      const keyTag = z.key_lo === z.key_hi ? pitch(z.key_lo) : pitch(z.key_lo) + "–" + pitch(z.key_hi);
      const zName = z.name || baseName(z.file);
      return (
        '<button class="pad-chip" data-jumppad="' +
        i +
        '" title="展开 ' +
        escapeText(zName) +
        '"><span>' +
        escapeText(keyTag) +
        "</span>" +
        escapeText(zName) +
        "</button>"
      );
    })
    .join("");
  const cards = zones
    .map((z, i) => {
      const keyTag = z.key_lo === z.key_hi ? pitch(z.key_lo) : pitch(z.key_lo) + "–" + pitch(z.key_hi);
      const tag = z.choke_group ? keyTag + " · " + z.choke_group : keyTag;
      const body =
        '<div class="vis-card" style="margin-bottom:6px"><div class="vis-head"><strong>' +
        escapeText(baseName(z.file)) +
        '</strong><span class="vis-tag accent">' +
        escapeText(z.mode || "one_shot") +
        "</span>" +
        (z.reverse ? '<span class="vis-tag">REV</span>' : "") +
        (z.loop_sample ? '<span class="vis-tag">LOOP</span>' : "") +
        '</div><div class="knob-grid">' +
        renderKnob("gain_db", z.gain_db ?? 0) +
        renderKnob("pan", z.pan ?? 0) +
        (z.tune_cents ? renderKnob("tune_cents", z.tune_cents) : "") +
        renderKnob("root", pitch(z.root_key ?? z.key_lo)) +
        "</div>" +
        (z.amp_env
          ? '<div class="sub-block"><div class="sub-title">Amp ADSR</div>' +
            renderAdsrSvg(z.amp_env.attack_ms, z.amp_env.decay_ms, z.amp_env.sustain, z.amp_env.release_ms) +
            "</div>"
          : "") +
        (z.filter
          ? '<div class="sub-block"><div class="sub-title">Filter · ' +
            escapeText(z.filter.mode) +
            '</div><div class="knob-grid">' +
            renderKnob("hz", z.filter.hz) +
            renderKnob("q", z.filter.q) +
            "</div></div>"
          : "") +
        "</div>";
      return block(z.name || baseName(z.file), tag, body, i === 0, "pad-detail-" + i);
    })
    .join("");
  return (
    '<div class="pad-map">' +
    chips +
    "</div>" +
    cards +
    '<details class="raw-disclosure"><summary>查看完整原始参数</summary><div class="params">' +
    params(spec, chId, "src") +
    "</div></details>"
  );
}

function renderClapCard(chId, spec) {
  const fullPlugin = spec.plugin || spec.plugin_path || "CLAP";
  const shortPlugin = baseName(fullPlugin).split(".").pop() || baseName(fullPlugin);
  const presetInfo = extractPresetInfo(spec.preset);
  const mergedMacros = { ...(presetInfo?.macros || {}), ...(spec.macros || {}) };
  const macroKnobs = Object.entries(mergedMacros)
    .filter(([, v]) => v != null && typeof v !== "object")
    .map(([k, v]) => renderKnob(k, v));
  const staticParams = [];
  for (const [k, v] of Object.entries(spec.params || {})) {
    if (v == null || typeof v === "object") continue;
    staticParams.push(renderKnob(k, v));
  }
  const clapAutos = (channels.get(chId)?._autos || []).filter((a) => a.id.startsWith("src."));
  return (
    '<div class="vis-card"><div class="vis-head"><strong title="' +
    escapeText(fullPlugin) +
    '">' +
    escapeText(shortPlugin) +
    '</strong><span class="vis-tag accent">CLAP</span>' +
    (presetInfo ? '<span class="vis-tag">' + escapeText(presetInfo.kind) + "</span>" : "") +
    "</div>" +
    (presetInfo?.name
      ? '<div class="kv"><span>Preset</span><b title="' +
        escapeText(presetInfo.path) +
        '">' +
        escapeText(presetInfo.name) +
        "</b></div>"
      : "") +
    (macroKnobs.length
      ? '<div class="sub-block"><div class="sub-title">Macros</div><div class="knob-grid">' + macroKnobs.join("") + "</div></div>"
      : "") +
    (staticParams.length
      ? '<div class="sub-block"><div class="sub-title">Params</div><div class="knob-grid">' +
        staticParams.slice(0, 12).join("") +
        "</div></div>"
      : "") +
    clapAutos.map((a) => renderInlineAuto(chId, a.id)).join("") +
    "</div>"
  );
}

function renderFxTelemetryStrip(tel) {
  if (!tel) return "";
  const badges = [];
  if (Number.isFinite(tel.max_gr_db) && tel.max_gr_db > 0.05) {
    const avgTxt = Number.isFinite(tel.avg_gr_db) ? " / avg -" + tel.avg_gr_db.toFixed(1) : "";
    badges.push(
      '<span class="tel-chip gr" title="最大/平均增益衰减 (Gain Reduction)">GR -' +
        tel.max_gr_db.toFixed(1) +
        " dB" +
        avgTxt +
        "</span>",
    );
  }
  if (Number.isFinite(tel.ceiling_hits) && tel.ceiling_hits > 0) {
    badges.push('<span class="tel-chip warn">' + tel.ceiling_hits + " ceiling hits</span>");
  }
  if (Number.isFinite(tel.clipped_samples) && tel.clipped_samples > 0) {
    badges.push('<span class="tel-chip hot">' + tel.clipped_samples + " clipped</span>");
  }
  if (Number.isFinite(tel.input_true_peak_dbtp) && Number.isFinite(tel.output_true_peak_dbtp)) {
    badges.push(
      '<span class="tel-chip">' +
        tel.input_true_peak_dbtp.toFixed(1) +
        " → " +
        tel.output_true_peak_dbtp.toFixed(1) +
        " dBTP</span>",
    );
  }
  if (tel.latency_samples > 0) {
    const ms = (tel.latency_samples * 1000) / (p.sampleRate || 48000);
    badges.push('<span class="tel-chip">PDC ' + ms.toFixed(1) + " ms</span>");
  }
  return badges.length ? '<div class="fx-tel-row">' + badges.join("") + "</div>" : "";
}

function renderDynamicEqBands(bands) {
  if (!Array.isArray(bands) || !bands.length) return "";
  const fmtP = (v, unit = "") =>
    parseTimelineParam(v) ? "<em>AUTO</em>" : escapeText(fmtAutoVal(paramPreviewNum(v, 0), unit));
  const rows = bands
    .map((b, idx) => {
      const rangeVal = paramPreviewNum(b.range_db, -6);
      const dirCls = rangeVal < 0 ? "cut" : rangeVal > 0 ? "boost" : "";
      const scNote =
        b.sc_hz != null || b.sc_q != null
          ? '<span class="sub-cell"><span>sc</span><b>' +
            escapeText(
              (b.sc_hz != null ? fmtAutoVal(b.sc_hz, "Hz") : "band") + (b.sc_q != null ? " Q" + compact(b.sc_q) : ""),
            ) +
            "</b></span>"
          : "";
      return (
        '<div class="dyn-band ' +
        (b.bypass ? "bypass" : "") +
        '"><div class="dyn-band-head"><small>B' +
        (idx + 1) +
        '</small><span class="vis-tag">' +
        escapeText(b.mode || "bell") +
        '</span><b>' +
        fmtP(b.hz, "Hz") +
        '</b><span class="dyn-range ' +
        dirCls +
        '">' +
        (rangeVal > 0 ? "+" : "") +
        fmtP(b.range_db, "dB") +
        "</span>" +
        (b.bypass ? '<span class="vis-tag">旁通</span>' : "") +
        '</div><div class="sub-cells"><span class="sub-cell"><span>Q</span><b>' +
        fmtP(b.q, "") +
        '</b></span><span class="sub-cell"><span>base</span><b>' +
        fmtP(b.gain_db, "dB") +
        '</b></span><span class="sub-cell"><span>thr</span><b>' +
        fmtP(b.threshold_db, "dB") +
        '</b></span><span class="sub-cell"><span>ratio</span><b>' +
        fmtP(b.ratio, ":1") +
        '</b></span><span class="sub-cell"><span>att/rel</span><b>' +
        fmtP(b.attack_ms, "ms") +
        "/" +
        fmtP(b.release_ms, "ms") +
        "</b></span>" +
        scNote +
        "</div></div>"
      );
    })
    .join("");
  return '<div class="sub-block"><div class="sub-title">Dynamic Bands (' + bands.length + ")</div>" + rows + "</div>";
}

function renderMacroPanel(chId, macros, prefix, heading = "Macros") {
  const entries = Object.entries(macros || {});
  if (!entries.length) return "";
  const cards = entries
    .map(([name, m]) => {
      const autoId = prefix + name;
      const auto = channels.get(chId)?._autos?.find((a) => a.id === autoId);
      const valNum = typeof m?.value === "number" ? m.value : null;
      const pct = valNum != null ? Math.round(Math.max(0, Math.min(1, valNum)) * 100) : null;
      const valBlock = auto
        ? renderInlineAuto(chId, autoId)
        : '<div class="macro-val-row"><div class="knob-track" style="flex:1"><i style="width:' +
          (pct ?? 0) +
          '%"></i></div><b class="mono">' +
          (pct != null ? pct + "%" : "—") +
          "</b></div>";
      const bindingsHtml = (m?.bindings || [])
        .map((b) => {
          const inv = b.min > b.max;
          const curveTag = b.curve && b.curve !== "linear" ? '<span class="vis-tag">' + escapeText(b.curve) + "</span>" : "";
          return (
            '<div class="macro-bind"><span class="macro-target" title="' +
            escapeText(b.target) +
            '">' +
            escapeText(b.target) +
            '</span><b class="mono">' +
            compact(b.min) +
            " → " +
            compact(b.max) +
            (inv ? " ⇄" : "") +
            "</b>" +
            curveTag +
            "</div>"
          );
        })
        .join("");
      return (
        '<div class="vis-card macro-card"><div class="vis-head"><strong>' +
        escapeText(name) +
        '</strong><span class="vis-tag accent">' +
        escapeText(heading) +
        '</span><span class="vis-tag">' +
        (m?.bindings?.length || 0) +
        " bindings</span></div>" +
        valBlock +
        (bindingsHtml ? '<div class="macro-binds">' + bindingsHtml + "</div>" : "") +
        "</div>"
      );
    })
    .join("");
  return cards;
}

function renderFxBranchBox(chId, title, br, branchPrefix, branchLabel, depth) {
  if (!br) return "";
  const tags = [];
  if (typeof br.gain === "number" && Math.abs(br.gain) > 1e-4) {
    tags.push('<span class="vis-tag">' + (br.gain > 0 ? "+" : "") + compact(br.gain) + " dB</span>");
  }
  if (typeof br.pan === "number" && Math.abs(br.pan) > 1e-3) {
    tags.push('<span class="vis-tag">' + (br.pan > 0 ? "R" + Math.round(br.pan * 100) : "L" + Math.round(-br.pan * 100)) + "</span>");
  }
  if (br.phase_invert) tags.push('<span class="vis-tag warn">Ø Inv</span>');
  if (br.mute) tags.push('<span class="vis-tag">静音</span>');
  const gainAuto = renderInlineAuto(chId, branchPrefix + ".gain", branchLabel + " · ");
  const panAuto = renderInlineAuto(chId, branchPrefix + ".pan", branchLabel + " · ");
  const innerFx = (br.fx || []).length
    ? br.fx
        .map((childFx, ci) =>
          renderFxCard(chId, childFx, ci, branchPrefix + ".fx." + ci, branchLabel, depth + 1),
        )
        .join("")
    : '<div class="branch-empty">直通 (Thru)</div>';
  return (
    '<div class="fx-branch ' +
    (br.mute ? "bypass" : "") +
    '"><div class="fx-branch-head"><strong>' +
    escapeText(title) +
    "</strong>" +
    tags.join("") +
    "</div>" +
    gainAuto +
    panAuto +
    '<div class="fx-branch-body">' +
    innerFx +
    "</div></div>"
  );
}

function renderFxCard(chId, fx, fi, prefixOverride = null, parentLabel = "", depth = 0) {
  const prefix = prefixOverride || "fx:" + fi;
  const fxLabel = fx.id || fx.fx_type || "fx" + fi;
  const fullLabel = parentLabel ? parentLabel + " · " + fxLabel : fxLabel;
  const fxAutos = (channels.get(chId)?._autos || []).filter(
    (a) => a.id === prefix || a.id.startsWith(prefix + "."),
  );
  const tel = depth === 0 ? fxTelemetryFor(chId, fx.id, fi) : null;
  const kObj = fx.kind || {};
  const kindName = kObj.kind || fx.fx_type;
  const eqSvg = renderEqResponseSvg(fx);
  const scSource = fx.sidechain?.source?.id || fx.sidechain?.source?.kind || null;
  const osBadge = (kObj.oversample || 1) > 1 ? '<span class="vis-tag accent">' + kObj.oversample + "× OS</span>" : "";

  const headHtml =
    '<div class="vis-head"><strong>' +
    escapeText(fxLabel) +
    '</strong><span class="vis-tag accent">' +
    escapeText(fx.fx_type) +
    "</span>" +
    osBadge +
    (fx.bypass ? '<span class="vis-tag">旁通</span>' : "") +
    (scSource ? '<span class="vis-tag">SC · ' + escapeText(scSource) + "</span>" : "") +
    "</div>" +
    renderFxTelemetryStrip(tel);

  const cardClass = "vis-card " + (depth > 0 ? "fx-nested " : "") + (fx.bypass ? "bypass" : "");
  const cardId = depth === 0 ? ' id="fx-card-' + fi + '"' : "";

  // Recursive Mixing Container cards: parallel / multiband_split / mid_side
  if (kindName === "parallel") {
    const topKnobs = [];
    if (typeof fx.wet === "number" && fx.wet < 0.999) topKnobs.push(renderKnob("wet", fx.wet));
    if (typeof kObj.dry_db === "number") topKnobs.push(renderKnob("dry_db", kObj.dry_db));
    const topAutos =
      renderInlineAuto(chId, prefix + ".wet", fullLabel + " · ") +
      renderInlineAuto(chId, prefix + ".dry_db", fullLabel + " · ");
    const branchesHtml = (kObj.branches || [])
      .map((br, bi) =>
        renderFxBranchBox(
          chId,
          br.id || "branch_" + bi,
          br,
          prefix + ".branches." + bi,
          fullLabel + " · " + (br.id || "branch_" + bi),
          depth,
        ),
      )
      .join("");
    return (
      '<div class="' +
      cardClass +
      ' fx-container"' +
      cardId +
      ">" +
      headHtml +
      (topKnobs.length ? '<div class="knob-grid" style="margin-bottom:6px">' + topKnobs.join("") + "</div>" : "") +
      topAutos +
      branchesHtml +
      "</div>"
    );
  }
  if (kindName === "multiband_split") {
    const xover =
      '<div class="mb-xover mono">LOW &lt; ' +
      escapeText(fmtAutoVal(kObj.low_hz, "Hz")) +
      " | MID | HIGH &gt; " +
      escapeText(fmtAutoVal(kObj.high_hz, "Hz")) +
      "</div>";
    const wetKnob =
      typeof kObj.wet === "number" && kObj.wet < 0.999
        ? '<div class="knob-grid" style="margin-bottom:6px">' + renderKnob("wet", kObj.wet) + "</div>"
        : "";
    const wetAuto = renderInlineAuto(chId, prefix + ".wet_mb", fullLabel + " · ");
    const bandsHtml = [
      ["Low", "low"],
      ["Mid", "mid"],
      ["High", "high"],
    ]
      .map(([lbl, key]) =>
        renderFxBranchBox(chId, lbl, kObj[key], prefix + "." + key, fullLabel + " · " + key, depth),
      )
      .join("");
    return (
      '<div class="' +
      cardClass +
      ' fx-container"' +
      cardId +
      ">" +
      headHtml +
      xover +
      wetKnob +
      wetAuto +
      bandsHtml +
      "</div>"
    );
  }
  if (kindName === "mid_side") {
    const wetKnob =
      typeof fx.wet === "number" && fx.wet < 0.999
        ? '<div class="knob-grid" style="margin-bottom:6px">' + renderKnob("wet", fx.wet) + "</div>"
        : "";
    const wetAuto = renderInlineAuto(chId, prefix + ".wet", fullLabel + " · ");
    const chHtml = [
      ["Mid", "mid"],
      ["Side", "side"],
    ]
      .map(([lbl, key]) =>
        renderFxBranchBox(chId, lbl, kObj[key], prefix + "." + key, fullLabel + " · " + key, depth),
      )
      .join("");
    return (
      '<div class="' +
      cardClass +
      ' fx-container"' +
      cardId +
      ">" +
      headHtml +
      wetKnob +
      wetAuto +
      chHtml +
      "</div>"
    );
  }

  // Dedicated Dynamic EQ card with dual static+dynamic curve + structured band table
  if (kindName === "dynamic_eq") {
    const knobs = [];
    if (typeof fx.wet === "number" && fx.wet < 0.999) knobs.push(renderKnob("wet", fx.wet));
    if (kObj.detector) knobs.push(renderKnob("detector", kObj.detector));
    if (kObj.lookahead_ms > 0) knobs.push(renderKnob("lookahead_ms", kObj.lookahead_ms));
    const autoHtml = fxAutos.map((a) => renderInlineAuto(chId, a.id, fullLabel + " · ")).join("");
    return (
      '<div class="' +
      cardClass +
      '"' +
      cardId +
      ">" +
      headHtml +
      eqSvg +
      (knobs.length ? '<div class="knob-grid">' + knobs.join("") + "</div>" : "") +
      renderDynamicEqBands(kObj.bands) +
      autoHtml +
      "</div>"
    );
  }

  const knobs = [];
  const nested = [];
  let presetHtml = "";
  if (typeof fx.wet === "number" && fx.wet < 0.999) knobs.push(renderKnob("wet", fx.wet));
  for (const [k, v] of Object.entries(kObj)) {
    if (k === "kind" || v == null || isBoilerplateField(k, v)) continue;
    if (k === "preset") {
      const pi = extractPresetInfo(v);
      if (pi) {
        presetHtml +=
          '<div class="kv"><span>Preset</span><b title="' +
          escapeText(pi.path) +
          '">' +
          escapeText(pi.name || pi.kind) +
          "</b></div>";
        if (pi.macros && Object.keys(pi.macros).length) {
          const mKnobs = Object.entries(pi.macros)
            .filter(([, mv]) => typeof mv === "number")
            .map(([mk, mv]) => renderKnob(mk, mv));
          if (mKnobs.length) {
            presetHtml +=
              '<div class="sub-block"><div class="sub-title">Macros</div><div class="knob-grid">' +
              mKnobs.join("") +
              "</div></div>";
          }
        }
      }
      continue;
    }
    if (typeof v === "object") {
      const sub = renderStructuredParam(k, v);
      if (sub) nested.push(sub);
      continue;
    }
    if (k === "plugin" || k === "plugin_path") {
      knobs.push(renderKnob(k, baseName(v)));
    } else {
      knobs.push(renderKnob(k, v));
    }
  }
  const autoHtml = fxAutos.map((a) => renderInlineAuto(chId, a.id, fullLabel + " · ")).join("");
  return (
    '<div class="' +
    cardClass +
    '"' +
    cardId +
    ">" +
    headHtml +
    eqSvg +
    presetHtml +
    (knobs.length ? '<div class="knob-grid">' + knobs.join("") + "</div>" : "") +
    nested.join("") +
    autoHtml +
    "</div>"
  );
}

// Recursive raw schema renderer (inside collapsible disclosure — preserves 4-level <details> nesting)
function params(obj, chId = null, pathPrefix = "") {
  return Object.entries(obj)
    .filter(([, v]) => v != null)
    .map(([k, v]) => {
      const fullId = pathPrefix ? pathPrefix + "." + k : k;
      if (typeof v !== "object") return kv(k, v);
      if (!Array.isArray(v) && v.lfo && !v.points) {
        const pin = chId ? autoPinButton(chId, fullId) : "";
        const rateTxt = v.lfo.rate?.beats != null ? v.lfo.rate.beats + " 拍" : (v.lfo.rate?.hz || 0) + " Hz";
        return (
          '<div class="kv"><span>' +
          escapeText(k) +
          "</span>" +
          pin +
          "<b>LFO · " +
          escapeText((v.lfo.shape || "sine") + " · " + rateTxt) +
          "</b></div>" +
          renderLfoSvg(v.lfo)
        );
      }
      if (
        !Array.isArray(v) &&
        Array.isArray(v.points) &&
        v.points.length &&
        typeof v.points[0] === "object" &&
        "beat" in v.points[0] &&
        "value" in v.points[0]
      ) {
        return (
          renderPointsSparkline(k, v.points, v.mode, chId, fullId) +
          (v.lfo ? kv(k + " · LFO", (v.lfo.shape || "sine") + " ±" + compact(v.lfo.depth)) : "")
        );
      }
      if (Array.isArray(v)) {
        if (!v.length) return "";
        const isCurvePts = k === "points" && typeof v[0] === "object" && "beat" in v[0] && "value" in v[0];
        const isLegacyPts = v.every(
          (pt) => Array.isArray(pt) && pt.length === 2 && pt.every(Number.isFinite),
        );
        if (isCurvePts || isLegacyPts) {
          return renderPointsSparkline(k, v, obj.mode, chId, isCurvePts ? pathPrefix : fullId);
        }
        if (v.every((el) => typeof el !== "object")) {
          return kv(k, v.map((el) => (typeof el === "number" ? compact(el) : el)).join(", "));
        }
      }
      return block(k, Array.isArray(v) ? v.length : "", params(v, chId, fullId), hasAutoUnder(chId, fullId));
    })
    .join("");
}

function renderSignalChain(ch) {
  const chips = [];
  const src = ch.source;
  if (src) {
    chips.push(
      '<button class="chain-chip src" data-tab="source" title="查看音源详情">' + escapeText(src.kind) + "</button>",
    );
  } else {
    chips.push('<span class="chain-chip src">' + escapeText(Object.hasOwn(ch, "output") ? "Bus" : "Master") + "</span>");
  }
  for (const [fi, fx] of (ch.fx || []).slice(0, 5).entries()) {
    chips.push(
      '<button class="chain-chip ' +
        (fx.bypass ? "off" : "") +
        '" data-jumpfx="' +
        fi +
        '" title="跳转至效果器：' +
        escapeText(fx.fx_type) +
        '">' +
        escapeText(fx.id || fx.fx_type) +
        "</button>",
    );
  }
  if ((ch.fx || []).length > 5) {
    chips.push('<button class="chain-chip" data-tab="fx">+' + (ch.fx.length - 5) + " FX</button>");
  }
  if (isSendsOnly(ch)) {
    chips.push('<span class="chain-chip ghost" title="output: none（仅通过发送或侧链路由）">Sends / SC only</span>');
  } else {
    for (let t = ch; t && t.output; t = channels.get(destination(t))) {
      const d = destination(t);
      if (!d) {
        chips.push('<span class="chain-chip ghost">Sends / SC only</span>');
        break;
      }
      if (hasChannel(d)) {
        chips.push(
          '<button class="chain-chip bus" data-pick="' +
            escapeText(d) +
            '" title="查看 ' +
            escapeText(label(d)) +
            '">' +
            escapeText(label(d)) +
            "</button>",
        );
      } else {
        chips.push(
          '<span class="chain-chip bus off" title="' +
            escapeText(label(d)) +
            '（未包含在 --only 导出中）">' +
            escapeText(label(d)) +
            "</span>",
        );
        break;
      }
    }
  }
  const sendChips = Object.entries(ch.sends || {}).map(([sid, s]) => {
    const gTxt = typeof s?.gain === "number" ? " " + compact(s.gain) + " dB" : " AUTO";
    if (hasChannel(sid)) {
      return (
        '<button class="chain-chip send" data-pick="' +
        escapeText(sid) +
        '" title="发送 · ' +
        escapeText(s?.tap || "post_fader") +
        '">Send → ' +
        escapeText(label(sid)) +
        escapeText(gTxt) +
        "</button>"
      );
    }
    return (
      '<span class="chain-chip send off">Send → ' + escapeText(label(sid)) + escapeText(gTxt) + "</span>"
    );
  });
  return (
    '<div class="chain">' +
    chips.join(I("arrow", 11)) +
    "</div>" +
    (sendChips.length ? '<div class="chain sends-row">' + sendChips.join("") + "</div>" : "")
  );
}

function info(n) {
  const ch = channels.get(n);
  if (!ch) return;
  chosen = n;
  showAllNotes = false;
  const a = audio.get(n),
    src = ch.source,
    ix = names.indexOf(n);
  $("aside").style.setProperty("--c", color(n));
  $("#number").textContent = src ? pad(ix + 1) + " / " + names.length : n === "master" ? "MASTER" : "BUS";

  const gainVal = typeof ch.gain === "number" ? ch.gain : null;
  const gainAuto = gainVal == null ? ch._autos?.find((x) => x.id === "gain") : null;
  const gainFrac = gainVal == null ? 0.5 : Math.max(0, Math.min(1, (gainVal + 24) / 36));
  let gainHtml;
  if (gainVal != null) {
    gainHtml =
      '<div class="meter-card"><small>Gain</small><strong>' +
      compact(gainVal) +
      ' dB</strong><div class="meter-bar"><i style="width:' +
      Math.round(gainFrac * 100) +
      '%"></i></div></div>';
  } else if (gainAuto) {
    const loPct = Math.max(0, Math.min(96, Math.round(((gainAuto.min + 24) / 36) * 100)));
    const hiPct = Math.max(loPct + 6, Math.min(100, Math.round(((gainAuto.max + 24) / 36) * 100)));
    const rangeTxt = compact(gainAuto.min) + "~" + compact(gainAuto.max) + " dB";
    gainHtml =
      '<div class="meter-card"><small>Gain <em class="auto-tag">AUTO</em></small><strong class="auto-val" title="' +
      escapeText(fmtAutoVal(gainAuto.min, "dB") + " ~ " + fmtAutoVal(gainAuto.max, "dB")) +
      '">' +
      escapeText(rangeTxt) +
      '</strong><div class="meter-bar"><i class="auto-range-bar" style="margin-left:' +
      loPct +
      "%;width:" +
      (hiPct - loPct) +
      '%"></i></div></div>';
  } else {
    gainHtml = '<div class="meter-card"><small>Gain</small><strong>0 dB</strong><div class="meter-bar"><i style="width:67%"></i></div></div>';
  }

  const peakVal = a?.peak;
  const peakHot = Number.isFinite(peakVal) && peakVal > -1.0;
  const peakFrac = Number.isFinite(peakVal) ? Math.max(0, Math.min(1, (peakVal + 48) / 48)) : 0;
  const lufsVal = a?.lufs;
  const lufsFrac = Number.isFinite(lufsVal) ? Math.max(0, Math.min(1, (lufsVal + 36) / 36)) : 0;

  const panAuto = ch._autos?.find((x) => x.id === "pan");
  const panPill = panAuto
    ? '<span class="pan-pill auto" title="Pan 自动化：' +
      escapeText(compact(panAuto.min) + " ~ " + compact(panAuto.max)) +
      '">Pan AUTO</span>'
    : typeof ch.pan === "number" && Math.abs(ch.pan) > 1e-3
      ? '<span class="pan-pill">Pan ' +
        (ch.pan > 0 ? "R" + Math.round(ch.pan * 100) : "L" + Math.round(-ch.pan * 100)) +
        "</span>"
      : "";

  // Diagnostic sub-pills (RMS, Correlation, Sub-Mono, Trim, PDC, Peak Hotspot)
  const diagPills = [];
  if (Number.isFinite(a?.rms)) {
    diagPills.push('<span class="tel-chip">RMS ' + fixed(a.rms, 1) + " dBFS</span>");
  }
  if (Number.isFinite(a?.corr)) {
    const cCls = a.corr < 0 ? "hot" : a.corr < 0.3 ? "warn" : "";
    diagPills.push('<span class="tel-chip ' + cCls + '">Corr ' + (a.corr >= 0 ? "+" : "") + a.corr.toFixed(2) + "</span>");
  }
  if (a && a.subMonoSafe === false) {
    diagPills.push('<span class="tel-chip warn" title="低频存在立体声相位抵消风险">Sub Wide</span>');
  }
  if (Number.isFinite(a?.trim) && a.trim < -0.05) {
    diagPills.push(
      '<span class="tel-chip warn" title="试听防削波自动衰减">Audition ' + a.trim.toFixed(1) + " dB</span>",
    );
  }
  const nodePdc = n === "master" ? telemetry?.pdc?.samples : telemetry?.pdc?.nodes?.[n];
  if (nodePdc > 0) {
    const ms = (nodePdc * 1000) / (p.sampleRate || 48000);
    diagPills.push('<span class="tel-chip">PDC ' + ms.toFixed(1) + " ms</span>");
  }
  let peakSpotHtml = "";
  if (n === "master" && telemetry?.peakLocation && Number.isFinite(telemetry.peakLocation.seconds)) {
    const pl = telemetry.peakLocation;
    const contrib = (pl.top_contributors || [])
      .slice(0, 3)
      .map((c) => c.track + " " + Math.round((c.projected_share || 0) * 100) + "%")
      .join(" · ");
    peakSpotHtml =
      '<button class="peak-jump" data-seeksec="' +
      pl.seconds +
      '" title="点击跳转到最高真峰值位置"><span>Peak ' +
      fixed(pl.value_dbtp, 2) +
      " dBTP @ " +
      escapeText(pl.bar_beat || clock(pl.seconds)) +
      "</span>" +
      (contrib ? "<small>" + escapeText(contrib) + "</small>" : "") +
      "</button>";
  }

  $("#summary").innerHTML =
    '<div class="flex between" style="gap:6px"><select id="select" aria-label="选择轨道">' +
    allNames
      .map((x) => '<option value="' + escapeText(x) + '" ' + (n === x ? "selected" : "") + ">" + escapeText(label(x)) + "</option>")
      .join("") +
    "</select>" +
    panPill +
    (playable(n)
      ? '<button id="listen" data-solo="' + escapeText(n) + '"></button>'
      : "<small>" + (ch.mute ? "静音" : "无分轨") + "</small>") +
    "</div>" +
    renderSignalChain(ch) +
    '<div class="metrics">' +
    gainHtml +
    '<div class="meter-card"><small>True Peak</small><strong class="' +
    (peakHot ? "hot" : "") +
    '">' +
    fixed(peakVal, 1) +
    ' <span class="m-unit">dBTP</span></strong><div class="meter-bar"><i class="' +
    (peakHot ? "hot" : "") +
    '" style="width:' +
    Math.round(peakFrac * 100) +
    '%"></i></div></div>' +
    '<div class="meter-card"><small>LUFS-I</small><strong>' +
    fixed(lufsVal, 1) +
    ' <span class="m-unit">LUFS</span></strong><div class="meter-bar"><i style="width:' +
    Math.round(lufsFrac * 100) +
    '%"></i></div></div></div>' +
    (diagPills.length ? '<div class="fx-tel-row" style="margin-top:7px">' + diagPills.join("") + "</div>" : "") +
    peakSpotHtml;

  $("#select").onchange = (e) => info(e.target.value);
  const chMacroCount = Object.keys(ch.macros || {}).length + (n === "master" ? Object.keys(p.macros || {}).length : 0);
  const tabs = [];
  if (src) tabs.push(["source", src.kind === "audio_clips" ? "片段 " + src.clips.length : "音源"]);
  tabs.push(["fx", "效果 " + ch.fx.length]);
  if (chMacroCount) tabs.push(["macros", "宏 " + chMacroCount]);
  if (ch._autos?.length) tabs.push(["autos", "自动化 " + ch._autos.length]);
  if (src?.notes?.length) tabs.push(["events", "音符 " + src.notes.length]);
  tabs.push(["routing", "路由"]);
  if (!tabs.some(([k]) => k === tab)) tab = tabs[0][0];
  $("#detailtabs").innerHTML = tabs.map(([k, l]) => '<button data-tab="' + k + '">' + l + "</button>").join("");
  $("#info").scrollTop = 0;
  details();
  mark();
}

function details() {
  const ch = channels.get(chosen);
  if (!ch) return;
  const src = ch.source;
  all("#detailtabs [data-tab]").forEach((el) => el.classList.toggle("on", el.dataset.tab === tab));
  let html = "";
  if (tab === "macros") {
    html =
      (chosen === "master" ? renderMacroPanel("master", p.macros, "pmacro:", "Project Macro") : "") +
      renderMacroPanel(chosen, ch.macros, "macro:", "Macro");
    if (!html) html = '<div class="empty-msg">未定义宏参数</div>';
  } else if (tab === "autos") {
    const autos = ch._autos || [];
    const allOpen = autos.length > 0 && openAutoCountFor(chosen) >= autos.length;
    if (autos.length >= 2) {
      html +=
        '<div class="auto-tab-bar"><small>共 ' +
        autos.length +
        ' 条自动化</small><button class="auto-all-btn ' +
        (allOpen ? "on" : "") +
        '" data-autotoggle-all="' +
        escapeText(chosen) +
        '">' +
        I("auto", 11) +
        (allOpen ? "收起全部" : "展开全部") +
        "</button></div>";
    }
    html += autos
      .map((a) => {
        const pin = autoPinButton(chosen, a.id, true);
        const kindTag =
          a.kind === "lfo"
            ? "LFO"
            : a.kind === "curve+lfo"
              ? (a.points?.length || 0) + " 点+LFO"
              : (a.points?.length || 0) + " 点";
        const body = a.points
          ? renderPointsSparkline("范围", a.points, "beat_time", null, null, a.color, a.unit) +
            (a.lfo ? kv("LFO", (a.lfo.shape || "sine") + " ±" + compact(a.lfo.depth)) : "")
          : a.lfo
            ? kv(
                "LFO",
                (a.lfo.shape || "sine") +
                  " · " +
                  (a.lfo.rate?.beats != null ? a.lfo.rate.beats + " 拍" : (a.lfo.rate?.hz || 0) + " Hz") +
                  " · " +
                  fmtAutoVal(a.min, a.unit) +
                  " ~ " +
                  fmtAutoVal(a.max, a.unit),
              ) + renderLfoSvg(a.lfo)
            : "";
        return (
          '<div class="vis-card" style="--ac:' +
          a.color +
          '"><div class="vis-head"><i class="auto-dot"></i><strong title="' +
          escapeText(a.label) +
          '">' +
          escapeText(a.label) +
          '</strong><span class="vis-tag">' +
          escapeText(kindTag) +
          "</span>" +
          pin +
          "</div>" +
          body +
          "</div>"
        );
      })
      .join("");
  } else if (tab === "events" && src?.notes?.length) {
    const cap = showAllNotes ? src.notes.length : 400;
    const slice = src.notes.slice(0, cap);
    html =
      '<div class="note h"><span>音高</span><span>起始拍</span><span>长度</span><span>力度</span></div>' +
      slice
        .map((v) => {
          const padMeta = ch._keyMap?.get(v.key);
          const lbl = padMeta ? padMeta.name : pitch(v.key);
          return (
            '<button class="note" title="' +
            bar(v.beat) +
            " · Ch " +
            (v.channel + 1) +
            (v.pitch_offset_cents ? " · " + v.pitch_offset_cents + " ct" : "") +
            (v.bend ? " · bend " + bendSummary(v.bend) : "") +
            '" data-b="' +
            v.beat +
            '"><span>' +
            escapeText(lbl) +
            (v.bend ? " ~" : v.slide ? " ↗" : "") +
            "</span><span>" +
            compact(v.beat) +
            "</span><span>" +
            compact(v.duration_beats) +
            "</span><span>" +
            compact(v.velocity) +
            "</span></button>"
          );
        })
        .join("") +
      (src.notes.length > cap
        ? '<button class="note-more" data-allnotes="1">展开剩余 ' + (src.notes.length - cap) + " 个音符</button>"
        : "");
  } else if (tab === "source" && src) {
    if (src.clips) {
      html = src.clips
        .map((v, i) =>
          block(
            v.file,
            bar(v.start_beat),
            '<button data-b="' + v.start_beat + '">定位 ' + clock(seconds(v.start_beat)) + "</button>" + params(v, chosen),
            i === 0,
          ),
        )
        .join("");
    } else if (src.kind === "modular" && src.spec?.nodes) {
      const { nodes, ...settings } = src.spec;
      const raw =
        params(settings, chosen, "src") +
        Object.entries(nodes)
          .map(([k, { type, ...v }]) => block(k, type, params(v, chosen, "src.node." + k), hasAutoUnder(chosen, "src.node." + k)))
          .join("");
      html =
        renderModularCards(chosen, src.spec, "src.node.") +
        '<details class="raw-disclosure"><summary>查看完整原始参数 <small>' +
        Object.keys(nodes).length +
        " 节点</small></summary>" +
        raw +
        "</details>";
    } else if (src.kind === "stack" && src.spec) {
      html =
        renderStackCards(chosen, src.spec) +
        '<details class="raw-disclosure"><summary>查看完整原始参数</summary><div class="params">' +
        params(src.spec, chosen, "src") +
        "</div></details>";
    } else if (src.kind === "sampler" && src.spec?.zones) {
      html = renderSamplerCards(chosen, src.spec);
    } else if (src.kind === "clap" && src.spec) {
      html =
        renderClapCard(chosen, src.spec) +
        '<details class="raw-disclosure"><summary>查看完整原始参数</summary><div class="params">' +
        params(src.spec, chosen, "src") +
        "</div></details>";
    } else if (src.spec?.pads) {
      const padChips = src.spec.pads
        .map((pad, i) => {
          const keyTag = pad.key_lo === pad.key_hi ? pitch(pad.key_lo) : pitch(pad.key_lo) + "–" + pitch(pad.key_hi);
          return (
            '<button class="pad-chip" data-jumppad="' +
            i +
            '" title="展开 ' +
            escapeText(pad.name || "pad_" + i) +
            (pad.choke_group ? " · Choke " + escapeText(pad.choke_group) : "") +
            '"><span>' +
            escapeText(keyTag) +
            "</span>" +
            escapeText(pad.name || "pad_" + i) +
            "</button>"
          );
        })
        .join("");
      html =
        '<div class="pad-map">' +
        padChips +
        "</div>" +
        src.spec.pads
          .map((pad, i) => {
            const { name, modular, ...meta } = pad;
            const keyTag = pad.key_lo === pad.key_hi ? pitch(pad.key_lo) : pitch(pad.key_lo) + "–" + pitch(pad.key_hi);
            const tag = pad.choke_group ? keyTag + " · " + pad.choke_group : keyTag;
            const padPrefix = "src.pads." + i + ".modular.nodes.";
            const padKnobs =
              '<div class="knob-grid" style="margin-bottom:8px">' +
              renderKnob("gain_db", pad.gain_db ?? 0) +
              renderKnob("pan", pad.pan ?? 0) +
              (pad.choke_group ? renderKnob("choke", pad.choke_group) : "") +
              (pad.choke_group && pad.choke_fade_ms ? renderKnob("choke_fade_ms", pad.choke_fade_ms) : "") +
              "</div>";
            const visualModular = modular?.nodes ? renderModularCards(chosen, modular, padPrefix) : "";
            const rawPad =
              '<details class="raw-disclosure"><summary>原始 Pad 参数</summary>' +
              params(meta, chosen, "src.pads." + i) +
              Object.entries(modular?.nodes || {})
                .map(([k, { type, ...v }]) =>
                  block(k, type, params(v, chosen, padPrefix + k), hasAutoUnder(chosen, padPrefix + k)),
                )
                .join("") +
              "</details>";
            return block(name || "pad_" + i, tag, padKnobs + visualModular + rawPad, i === 0, "pad-detail-" + i);
          })
          .join("");
    } else {
      html = '<div class="vis-card">' + params(src.spec || {}, chosen, "src") + "</div>";
    }
  } else if (tab === "fx") {
    const stripAutos = (ch._autos || []).filter((a) => a.id === "gain" || a.id === "pan");
    const cards =
      stripAutos.map((a) => '<div class="vis-card">' + renderInlineAuto(chosen, a.id) + "</div>").join("") +
      (ch.fx.length
        ? ch.fx.map((fx, i) => renderFxCard(chosen, fx, i)).join("")
        : '<div class="empty-msg">此轨未挂载效果器</div>');
    const rawFx =
      params({ gain: ch.gain, pan: ch.pan, safety_ceiling_dbtp: ch.safety_ceiling_dbtp }, chosen) +
      ch.fx
        .map(({ id, fx_type, kind, bypass, wet, sidechain }, i) =>
          block(id, fx_type + (bypass ? " · 旁通" : ""), params({ ...kind, kind: null, wet, sidechain }, chosen, "fx:" + i), false),
        )
        .join("");
    html =
      cards +
      '<details class="raw-disclosure"><summary>查看完整原始参数</summary>' +
      rawFx +
      "</details>";
  } else {
    html = '<div class="vis-card">' + params({ mute: ch.mute, pan: ch.pan, gain: ch.gain }, chosen) + "</div>";
    const route = (id, k) =>
      !channels.has(id)
        ? kv(k, label(id))
        : '<button class="route" data-pick="' + escapeText(id) + '">' + escapeText(label(id)) + "<small>" + escapeText(k) + "</small></button>";
    if (isSendsOnly(ch)) {
      html += '<div class="vis-card">' + kv("主输出", "Sends / SC only (none)") + "</div>";
    } else if (ch.output) {
      html += route(destination(ch), "主输出");
    }
    for (const [id, send] of Object.entries(ch.sends || {})) {
      html += route(id, "发送 · " + send.tap) + params({ gain: send.gain }, chosen, "send:" + id);
    }
    for (const fx of ch.fx) {
      if (fx.sidechain) {
        const scId = fx.sidechain.source?.id || fx.sidechain.source?.kind || "master";
        html += route(scId, "侧链 · " + fx.id + " · " + fx.sidechain.tap);
      }
    }
    for (const [id, t] of channels) {
      if (t.output && destination(t) === chosen) html += route(id, "输入");
      if (t.sends && Object.hasOwn(t.sends, chosen)) html += route(id, "发送输入 · " + t.sends[chosen].tap);
    }
  }
  $("#detail").innerHTML = html;
}
