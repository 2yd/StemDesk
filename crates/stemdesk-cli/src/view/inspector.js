// Visual human-friendly inspector: signal chain, micro-meters, ADSR/harmonics/FX/CLAP cards, and raw disclosure.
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

function renderLfoSvg(lfo, h = 58, cls = "plot") {
  const pts = [];
  const mid = h * 0.5;
  const amp = h * 0.36;
  for (let i = 0; i <= 64; i++) {
    const f = i / 64;
    const u = evalLfoUnit({ ...lfo, rate: { beats: 0.5 } }, f, f);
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

function renderMiniAutoSvg(auto) {
  if (auto.lfo && !auto.points) return renderLfoSvg(auto.lfo, 24, "mini-plot");
  const rawPts = auto.points || [];
  if (!rawPts.length) return "";
  const points = rawPts.map((pt) => (Array.isArray(pt) ? pt : [pt.beat, pt.value]));
  let low = Infinity,
    high = -Infinity;
  for (const [, y] of points) {
    if (y < low) low = y;
    if (y > high) high = y;
  }
  const first = points[0][0],
    last = points.at(-1)[0];
  const xy = points
    .map(([x, y]) =>
      [
        3 + (254 * (x - first)) / (last - first || 1),
        20 - (16 * (y - low)) / (high - low || 1),
      ].join(","),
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

function renderAdsrSvg(aMs, dMs, sus, rMs) {
  const a = Math.max(0.5, Number(aMs) || 1);
  const d = Math.max(1, Number(dMs) || 10);
  const s = Math.max(0, Math.min(1, Number(sus) ?? 0.5));
  const r = Math.max(1, Number(rMs) || 10);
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

function renderPointsSparkline(k, rawPts, mode, chId, pinId, accent, unit = "") {
  const points = rawPts.map((pt) => (Array.isArray(pt) ? pt : [pt.beat, pt.value]));
  let low = Infinity,
    high = -Infinity;
  for (const [, y] of points) {
    if (y < low) low = y;
    if (y > high) high = y;
  }
  const first = points[0][0],
    last = points.at(-1)[0];
  const xy = points
    .map(([x, y]) =>
      [
        4 + (252 * (x - first)) / (last - first || 1),
        52 - (44 * (y - low)) / (high - low || 1),
      ].join(","),
    )
    .join(" ");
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
      points
        .slice(0, 120)
        .map(([x, y], i) =>
          kv(
            compact(x) + (mode === "note_time" ? " s" : " 拍"),
            (unit ? fmtAutoVal(y, unit) : compact(y)) +
              (!Array.isArray(rawPts[i]) && rawPts[i].curve ? " · " + rawPts[i].curve : ""),
          ),
        )
        .join("") +
        (points.length > 120 ? kv("其余控制点", "共 " + points.length + " 点，可在时间轴查看") : ""),
    )
  );
}

function knobFrac(k, v) {
  if (!Number.isFinite(v)) return null;
  if (k === "wet" || k === "sustain" || k === "feedback" || k === "mix" || k === "depth" || k === "pulse_width") {
    return Math.max(0, Math.min(1, v));
  }
  if (k === "hz" || k === "cutoff" || k === "hp_hz" || k === "lp_hz" || k === "damping_hz" || k === "low_hz" || k === "high_hz" || k === "sc_hp_hz") {
    return Math.max(0, Math.min(1, (Math.log10(Math.max(20, v)) - Math.log10(20)) / (Math.log10(20000) - Math.log10(20))));
  }
  if (k === "db" || k === "gain" || k === "trim" || k === "trim_db") return Math.max(0, Math.min(1, (v + 24) / 48));
  if (k === "drive" || k === "drive_db") return Math.max(0, Math.min(1, v / 24));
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
  spread: 0,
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
          return '<div class="sub-row"><small>#' + (idx + 1) + "</small><div class=\"sub-cells\">" + cells.join("") + "</div></div>";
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

function renderModularCards(chId, spec) {
  const nodes = spec.nodes || {};
  const cards = [];
  const plumbing = [];
  for (const [nid, nd] of Object.entries(nodes)) {
    if (!nd || typeof nd !== "object") continue;
    const type = nd.type;
    const prefix = "src.node." + nid;
    const nodeAutos = (channels.get(chId)?._autos || []).filter(
      (a) => a.id === prefix || a.id.startsWith(prefix + "."),
    );
    if (type === "adsr") {
      cards.push(
        '<div class="vis-card"><div class="vis-head"><strong>' +
          escapeText(nid) +
          '</strong><span class="vis-tag accent">ADSR</span></div>' +
          renderAdsrSvg(nd.attack_ms, nd.decay_ms, nd.sustain, nd.release_ms) +
          '<div class="knob-grid" style="margin-top:6px">' +
          renderKnob("attack_ms", nd.attack_ms) +
          renderKnob("decay_ms", nd.decay_ms) +
          renderKnob("sustain", nd.sustain) +
          renderKnob("release_ms", nd.release_ms) +
          "</div></div>",
      );
      continue;
    }
    if (type === "env_curve") {
      const pinId = nd.mode === "beat_time" ? prefix : null;
      cards.push(
        '<div class="vis-card"><div class="vis-head"><strong>' +
          escapeText(nid) +
          '</strong><span class="vis-tag">' +
          escapeText(nd.mode === "note_time" ? "note_time" : "beat_time") +
          "</span></div>" +
          renderPointsSparkline("curve", nd.points || [], nd.mode, chId, pinId) +
          "</div>",
      );
      continue;
    }
    if (type === "lfo" && nd.spec) {
      cards.push(
        '<div class="vis-card"><div class="vis-head"><strong>' +
          escapeText(nid) +
          '</strong><span class="vis-tag">LFO</span></div>' +
          renderLfoSvg(nd.spec) +
          "</div>",
      );
      continue;
    }
    if ((type === "math" || type === "mix" || type === "pitch") && !nodeAutos.length) {
      const hasPitchOffset = type === "pitch" && (nd.octave || nd.semitones || nd.cents || nd.mod_in);
      if (!hasPitchOffset) {
        plumbing.push(nid + " (" + type + ")");
        continue;
      }
    }
    const wires = [];
    const knobs = [];
    const nested = [];
    for (const [k, v] of Object.entries(nd)) {
      if (k === "type" || v == null || isBoilerplateField(k, v)) continue;
      if (typeof v === "string" && WIRING_KEYS.has(k)) {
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
    cards.push(
      '<div class="vis-card"><div class="vis-head"><strong>' +
        escapeText(nid) +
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
        "</div>",
    );
  }
  const metaLine =
    '<div class="chain" style="margin:0 0 9px"><span class="chain-chip src">' +
    escapeText(spec.polyphony || "poly") +
    (spec.polyphony === "poly" ? " · " + (spec.max_voices || 8) + "v" : "") +
    "</span>" +
    (spec.glide_ms ? '<span class="chain-chip">glide ' + compact(spec.glide_ms) + " ms</span>" : "") +
    (plumbing.length ? '<span class="chain-chip">' + escapeText(plumbing.join(" · ")) + "</span>" : "") +
    "</div>";
  return metaLine + cards.join("");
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
  return (
    '<div class="vis-card"><div class="vis-head"><strong>Harmonics</strong><span class="vis-tag accent">' +
    (spec.harmonics?.length || 0) +
    " partials</span></div>" +
    renderHarmonicsSvg(spec.harmonics) +
    "</div>" +
    '<div class="vis-card"><div class="vis-head"><strong>Envelope</strong><span class="vis-tag">ADSR</span></div>' +
    renderAdsrSvg(spec.attack, spec.decay, spec.sustain, spec.release) +
    '<div class="knob-grid" style="margin-top:6px">' +
    renderKnob("attack_ms", spec.attack) +
    renderKnob("decay_ms", spec.decay) +
    renderKnob("sustain", spec.sustain) +
    renderKnob("release_ms", spec.release) +
    "</div></div>" +
    '<div class="vis-card"><div class="vis-head"><strong>Voices</strong><span class="vis-tag">' +
    (spec.voices?.length || 0) +
    " layers</span></div>" +
    (voiceRows ? '<div class="sub-block" style="margin-top:0">' + voiceRows + "</div>" : "") +
    '<div class="knob-grid" style="margin-top:6px">' +
    (typeof spec.spread === "number" ? renderKnob("spread", spec.spread) : "") +
    (spec.drift ? renderKnob("drift", spec.drift) : "") +
    (spec.glide ? renderKnob("glide", spec.glide) : "") +
    "</div>" +
    (spreadAuto ? renderInlineAuto(chId, spreadAuto.id) : "") +
    "</div>"
  );
}

function renderClapCard(chId, spec) {
  const fullPlugin = spec.plugin || spec.plugin_path || "CLAP";
  const shortPlugin = baseName(fullPlugin).split(".").pop() || baseName(fullPlugin);
  let presetFull = "";
  if (typeof spec.preset === "string") presetFull = spec.preset;
  else if (spec.preset && typeof spec.preset === "object") {
    const firstStr = Object.values(spec.preset).find((v) => typeof v === "string");
    if (firstStr) presetFull = firstStr;
  }
  const presetName = presetFull ? baseName(presetFull) : "";
  const macroKnobs = Object.entries(spec.macros || {})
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
    '</strong><span class="vis-tag accent">CLAP</span></div>' +
    (presetName
      ? '<div class="kv"><span>Preset</span><b title="' + escapeText(presetFull) + '">' + escapeText(presetName) + "</b></div>"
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

function renderFxCard(chId, fx, fi) {
  const prefix = "fx:" + fi;
  const fxLabel = fx.id || fx.fx_type || "fx" + fi;
  const fxAutos = (channels.get(chId)?._autos || []).filter(
    (a) => a.id === prefix || a.id.startsWith(prefix + "."),
  );
  const knobs = [];
  const nested = [];
  if (typeof fx.wet === "number" && fx.wet < 0.999) knobs.push(renderKnob("wet", fx.wet));
  for (const [k, v] of Object.entries(fx.kind || {})) {
    if (k === "kind" || v == null || isBoilerplateField(k, v)) continue;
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
  const autoHtml = fxAutos.map((a) => renderInlineAuto(chId, a.id, fxLabel + " · ")).join("");
  return (
    '<div class="vis-card ' +
    (fx.bypass ? "bypass" : "") +
    '" id="fx-card-' +
    fi +
    '"><div class="vis-head"><strong>' +
    escapeText(fxLabel) +
    '</strong><span class="vis-tag accent">' +
    escapeText(fx.fx_type) +
    "</span>" +
    (fx.bypass ? '<span class="vis-tag">旁通</span>' : "") +
    (fx.sidechain ? '<span class="vis-tag">SC · ' + escapeText(fx.sidechain.source.id) + "</span>" : "") +
    "</div>" +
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
    chips.push('<span class="chain-chip src">' + escapeText(ch.output ? "Bus" : "Master") + "</span>");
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
  for (let t = ch; t?.output; t = channels.get(destination(t))) {
    const d = destination(t);
    chips.push(
      '<button class="chain-chip bus" data-pick="' + escapeText(d) + '" title="查看 ' + escapeText(label(d)) + '">' + escapeText(label(d)) + "</button>",
    );
  }
  const sendChips = Object.entries(ch.sends || {}).map(([sid, s]) => {
    const gTxt = typeof s?.gain === "number" ? " " + compact(s.gain) + " dB" : " AUTO";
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
  });
  return (
    '<div class="chain">' +
    chips.join(I("arrow", 11)) +
    "</div>" +
    (sendChips.length ? '<div class="chain sends-row">' + sendChips.join("") + "</div>" : "")
  );
}

function info(n) {
  chosen = n;
  showAllNotes = false;
  const ch = channels.get(n),
    a = audio.get(n),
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
    '%"></i></div></div></div>';

  $("#select").onchange = (e) => info(e.target.value);
  const tabs = [];
  if (src) tabs.push(["source", src.kind === "audio_clips" ? "片段 " + src.clips.length : "音源"]);
  tabs.push(["fx", "效果 " + ch.fx.length]);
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
  const ch = channels.get(chosen),
    src = ch.source;
  all("#detailtabs [data-tab]").forEach((el) => el.classList.toggle("on", el.dataset.tab === tab));
  let html = "";
  if (tab === "autos") {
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
  } else if (tab === "events") {
    const cap = showAllNotes ? src.notes.length : 400;
    const slice = src.notes.slice(0, cap);
    html =
      '<div class="note h"><span>音高</span><span>起始拍</span><span>长度</span><span>力度</span></div>' +
      slice
        .map(
          (v) =>
            '<button class="note" title="' +
            bar(v.beat) +
            " · Ch " +
            (v.channel + 1) +
            (v.pitch_offset_cents ? " · " + v.pitch_offset_cents + " ct" : "") +
            (v.bend ? " · bend " + bendSummary(v.bend) : "") +
            '" data-b="' +
            v.beat +
            '"><span>' +
            pitch(v.key) +
            (v.bend ? " ~" : v.slide ? " ↗" : "") +
            "</span><span>" +
            compact(v.beat) +
            "</span><span>" +
            compact(v.duration_beats) +
            "</span><span>" +
            compact(v.velocity) +
            "</span></button>",
        )
        .join("") +
      (src.notes.length > cap
        ? '<button class="note-more" data-allnotes="1">展开剩余 ' + (src.notes.length - cap) + " 个音符</button>"
        : "");
  } else if (tab === "source") {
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
        renderModularCards(chosen, src.spec) +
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
            const body =
              params(meta, chosen, "src.pads." + i) +
              Object.entries(modular?.nodes || {})
                .map(([k, { type, ...v }]) =>
                  block(
                    k,
                    type,
                    params(v, chosen, "src.pads." + i + ".modular.nodes." + k),
                    hasAutoUnder(chosen, "src.pads." + i + ".modular.nodes." + k),
                  ),
                )
                .join("");
            return block(name || "pad_" + i, tag, body, i === 0, "pad-detail-" + i);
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
    if (ch.output) html += route(destination(ch), "主输出");
    for (const [id, send] of Object.entries(ch.sends || {})) {
      html += route(id, "发送 · " + send.tap) + params({ gain: send.gain }, chosen, "send:" + id);
    }
    for (const fx of ch.fx) {
      if (fx.sidechain) html += route(fx.sidechain.source.id, "侧链 · " + fx.id + " · " + fx.sidechain.tap);
    }
    for (const [id, t] of channels) {
      if (t.output && destination(t) === chosen) html += route(id, "输入");
      if (t.sends && Object.hasOwn(t.sends, chosen)) html += route(id, "发送输入 · " + t.sends[chosen].tap);
    }
  }
  $("#detail").innerHTML = html;
}
