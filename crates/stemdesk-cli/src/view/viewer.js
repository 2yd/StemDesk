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
  arrow: "M3 12h18m-6-6 6 6-6 6",
  focus: "M15 3h6v6M9 21H3v-6M21 3l-7 7M3 21l7-7",
  unfocus: "M4 14h6v6M20 10h-6V4M14 10l7-7M10 14l-7 7",
};
const I = (k, s = 16) =>
  '<svg width="' +
  s +
  '" height="' +
  s +
  '" viewBox="0 0 24 24" fill="' +
  (["play", "pause"].includes(k) ? "currentColor" : "none") +
  '" stroke="currentColor" stroke-width="1.7" stroke-linejoin="round" stroke-linecap="round" aria-hidden="true"><path d="' +
  glyph[k] +
  '"/></svg>';
const $ = (s) => document.querySelector(s),
  all = (s) => [...document.querySelectorAll(s)];
const p = JSON.parse($("#data").textContent),
  D = Math.max(1e-4, p.duration),
  { num, den } = p.tempo.time_sig;
const barSize = (num * 4) / den,
  segments = p.tempo.segments;

// Same piecewise tempo integration as TempoMap.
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
const pad = (n) => String(n).padStart(2, "0"),
  clock = (t) =>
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
const colors = ["#ff9472", "#55dfca", "#b090ff", "#75b9ff", "#f2c664", "#ed88bc"];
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
  clipCount = 0;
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
const color = (n) => channels.get(n)?.color ?? "#8292ac";
for (const [i, name] of allNames.entries()) {
  const ch = channels.get(name),
    idx = tracksByBus.indexOf(ch.source ? destination(ch) : name);
  ch.color =
    name === "master" ? "#78efc6" : colors[(idx < 0 || groups.size === 1 ? i : idx) % colors.length];
  const a = audio.get(name);
  if (a?.wave) a.wave = Uint8Array.from(atob(a.wave), (x) => x.charCodeAt(0));
}

// Viewport zoom & vertical scale state
let viewStart = 0,
  viewSpan = D;
const minSpan = Math.min(D, Math.max(0.4, seconds(barSize) * 0.5));
let followHead = true;
const MIN_ROW_H = 24,
  MAX_ROW_H = 280,
  MAX_CUSTOM_H = 560;
let rowHeight = names.length > 24 ? 30 : 44;
const trackHeights = new Map();
let showAllNotes = false;

let chosen = names.find((n) => playable(n)) || names[0] || "master",
  mode = noteCount ? "notes" : "waves",
  tab = "source",
  audioName = "master";
const folded = new Set();

document.title = p.title;
$(".title").textContent = p.title;
$(".title").title = p.title;
$("#meter").textContent = num + "/" + den;
$(".tools small").textContent = [
  names.length + " 轨",
  noteCount && noteCount + " 个音符",
  clipCount && clipCount + " 个音频片段",
]
  .filter(Boolean)
  .join(" · ");
for (let [k, i] of Object.entries({
  home: "home",
  play: "play",
  loop: "loop",
  prev: "left",
  next: "right",
  notes: "notes",
  waves: "waves",
})) {
  let el = $("#" + k);
  el.innerHTML = I(i, ["home", "play", "loop"].includes(k) ? 19 : 15) + el.innerHTML;
}
$(".tabs").hidden = !noteCount;
$("#expand").hidden = names.length < 2;

const lane = (n) => '<div class="lane"><canvas data-name="' + n + '"></canvas></div>';
$("#master").innerHTML =
  '<button data-pick="master" class="name">' +
  I("waves", 20) +
  "<span><strong>Master</strong><small>" +
  fixed(p.sampleRate / 1000, 1) +
  " kHz · " +
  fixed(D, 2) +
  " s</small></span></button>" +
  '<div class="lane minimap"><canvas data-name="master"></canvas><div id="viewport" class="full" title="拖拽平移，拉两侧边缘缩放，双击还原全曲"><i class="handle l"></i><i class="handle r"></i></div><div id="mhead"></div></div>';

$("#bus").innerHTML += outputs
  .map(
    (n) =>
      '<button data-pick="' +
      n +
      '">' +
      I(n === "master" ? "waves" : "bus", 15) +
      label(n) +
      " <small>" +
      fixed(audio.get(n)?.lufs, 1) +
      " LUFS</small></button>",
  )
  .join("");
$("#bus").hidden = outputs.length === 1;

function setRowHeight(h, keepScroll = false) {
  const prev = rowHeight;
  rowHeight = Math.round(Math.min(MAX_ROW_H, Math.max(MIN_ROW_H, h)));
  document.documentElement.style.setProperty("--rowh", rowHeight + "px");
  if ($("#vzreset")) {
    $("#vzreset").textContent = rowHeight + "px";
    $("#vzout").disabled = rowHeight <= MIN_ROW_H;
    $("#vzin").disabled = rowHeight >= MAX_ROW_H;
  }
  if (keepScroll && prev > 0) {
    const rowsEl = $("#rows");
    const center = (rowsEl.scrollTop + rowsEl.clientHeight * 0.5) * (rowHeight / prev);
    rowsEl.scrollTop = Math.max(0, center - rowsEl.clientHeight * 0.5);
  }
  scheduleDraw();
}
function setTrackHeight(id, h) {
  const clamped = Math.round(Math.min(MAX_CUSTOM_H, Math.max(MIN_ROW_H, h)));
  trackHeights.set(id, clamped);
  const row = $('[data-track="' + id + '"]');
  if (row) {
    row.style.setProperty("--h", clamped + "px");
    row.classList.toggle("focused", clamped >= 140);
    const btn = row.querySelector(".focus-btn");
    if (btn) btn.innerHTML = I(clamped >= 140 ? "unfocus" : "focus", 13);
  }
  scheduleDraw();
}
function toggleTrackFocus(id) {
  const cur = trackHeights.get(id) ?? rowHeight;
  const row = $('[data-track="' + id + '"]');
  if (cur >= 140) {
    trackHeights.delete(id);
    if (row) {
      row.style.removeProperty("--h");
      row.classList.remove("focused");
      const btn = row.querySelector(".focus-btn");
      if (btn) btn.innerHTML = I("focus", 13);
    }
    scheduleDraw();
  } else {
    const targetH = Math.min(460, Math.max(260, Math.round(($("#rows").clientHeight || 520) * 0.62)));
    setTrackHeight(id, targetH);
    if (row) requestAnimationFrame(() => row.scrollIntoView({ block: "center" }));
  }
}
$("#vzin").onclick = () => setRowHeight(rowHeight * 1.35, true);
$("#vzout").onclick = () => setRowHeight(rowHeight / 1.35, true);
$("#vzreset").onclick = () => {
  trackHeights.clear();
  for (const el of all(".tr")) {
    el.style.removeProperty("--h");
    el.classList.remove("focused");
    const btn = el.querySelector(".focus-btn");
    if (btn) btn.innerHTML = I("focus", 13);
  }
  setRowHeight(names.length > 24 ? 30 : 44, false);
};

function clampView() {
  viewSpan = Math.min(D, Math.max(minSpan, viewSpan));
  if (viewSpan >= D * 0.999) {
    viewSpan = D;
    viewStart = 0;
  } else {
    viewStart = Math.max(0, Math.min(D - viewSpan, viewStart));
  }
}
function isZoomed() {
  return viewSpan < D * 0.999;
}
function zoomAt(factor, anchorRatio = 0.5) {
  const anchor = viewStart + anchorRatio * viewSpan;
  viewSpan = viewSpan / factor;
  viewStart = anchor - anchorRatio * viewSpan;
  clampView();
  renderViewport();
}
function zoomToRange(a, b, padRatio = 0.03) {
  const span = Math.max(minSpan, b - a);
  const padSec = span * padRatio;
  viewSpan = Math.min(D, span + padSec * 2);
  viewStart = a - padSec;
  clampView();
  renderViewport();
}
function panBy(deltaSec) {
  if (!isZoomed()) return;
  viewStart += deltaSec;
  clampView();
  renderViewport();
}
function resetZoom() {
  viewStart = 0;
  viewSpan = D;
  renderViewport();
}

$("#zin").onclick = () => zoomAt(1.6, 0.5);
$("#zout").onclick = () => zoomAt(1 / 1.6, 0.5);
$("#zfit").onclick = resetZoom;
$("#follow").onclick = () => {
  followHead = !followHead;
  $("#follow").classList.toggle("on", followHead);
};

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

function updateMinimapBox() {
  const vp = $("#viewport");
  if (!vp) return;
  const zoomed = isZoomed();
  vp.classList.toggle("full", !zoomed);
  vp.style.left = (viewStart / D) * 100 + "%";
  vp.style.width = (viewSpan / D) * 100 + "%";
  const mult = D / viewSpan;
  $("#zfit").textContent = mult < 1.05 ? "100%" : mult < 10 ? mult.toFixed(1) + "×" : Math.round(mult) + "×";
  $("#zout").disabled = !zoomed;
  $("#zin").disabled = viewSpan <= minSpan * 1.01;
}

function ruler() {
  const viewEnd = viewStart + viewSpan;
  const visibleSecs = [];
  for (const [name, a, b, isTail] of sectionList) {
    if (b <= viewStart || a >= viewEnd) continue;
    const left = ((a - viewStart) / viewSpan) * 100;
    const width = ((b - a) / viewSpan) * 100;
    visibleSecs.push(
      '<span class="' +
        (isTail ? "tail-sec" : "") +
        '" data-sa="' +
        a +
        '" data-sb="' +
        b +
        '" title="' +
        escapeText(name) +
        '（双击缩放至此段落）" style="left:' +
        left +
        "%;width:" +
        width +
        '%">' +
        escapeText(name) +
        "</span>",
    );
  }
  $(".marks").innerHTML = visibleSecs.join("");
  $(".marks").hidden = !sectionList.length;
  $("#scale").style.height = sectionList.length ? "44px" : "26px";

  const w = $(".ruler").clientWidth;
  if (!w) return;
  const startBeat = musical(viewStart).beat;
  const endBeat = musical(viewEnd).beat;
  const firstBar = Math.max(0, Math.floor(startBeat / barSize));
  const lastBar = Math.min(p.bars - 1, Math.ceil(endBeat / barSize));
  const pxPerBar = (w / Math.max(1e-6, endBeat - startBeat)) * barSize;
  const showBeats = pxPerBar >= num * 38;

  let text = "",
    lastX = -50;
  for (let i = firstBar; i <= lastBar; i++) {
    const t0 = seconds(i * barSize);
    const px = ((t0 - viewStart) / viewSpan) * w;
    if (px >= -20 && px <= w + 10 && px - lastX >= 36) {
      text += '<span style="left:' + (px / w) * 100 + '%">' + (i + 1) + "</span>";
      lastX = px;
    }
    if (showBeats) {
      for (let j = 1; j < num; j++) {
        const tb = seconds(i * barSize + (j * 4) / den);
        const bx = ((tb - viewStart) / viewSpan) * w;
        if (bx >= 0 && bx <= w && bx - lastX >= 32) {
          text +=
            '<span class="sub" style="left:' +
            (bx / w) * 100 +
            '%">' +
            (i + 1) +
            "." +
            (j + 1) +
            "</span>";
          lastX = bx;
        }
      }
    }
  }
  $(".numbers").innerHTML = text;
}

function plotWaveSlice(ctx, a, width, mid, height, t0, t1) {
  if (!a || !a.length) return;
  const n = a.length;
  const f0 = (t0 / D) * n;
  const f1 = (t1 / D) * n;
  const step = (f1 - f0) / width;
  for (let i = 0; i < width; i++) {
    const s = Math.max(0, Math.floor(f0 + i * step));
    const e = Math.min(n, Math.max(s + 1, Math.ceil(f0 + (i + 1) * step)));
    let peak = 0;
    for (let j = s; j < e; j++) if (a[j] > peak) peak = a[j];
    const h = (peak / 255) * height;
    if (h) ctx.fillRect(i, mid - h / 2, 1, h);
  }
}

function lowerBoundNotes(notes, minBeat) {
  let lo = 0,
    hi = notes.length;
  while (lo < hi) {
    const mid = (lo + hi) >> 1;
    if (notes[mid].beat < minBeat) lo = mid + 1;
    else hi = mid;
  }
  return lo;
}

function paintMaster() {
  const canvas = $('#master canvas[data-name="master"]');
  if (!canvas) return;
  const { width: w, height: h } = canvas.getBoundingClientRect();
  if (!w || !h) return;
  const scale = devicePixelRatio;
  canvas.width = Math.round(w * scale);
  canvas.height = Math.round(h * scale);
  const c = canvas.getContext("2d");
  c.scale(scale, scale);
  c.fillStyle = color("master");
  plotWaveSlice(c, audio.get("master")?.wave, w, h / 2, h * 0.86, 0, D);
}

function paint(canvas) {
  const n = canvas.dataset.name;
  if (n === "master") return;
  const group = canvas.closest(".group"),
    list = group ? groups.get(n) : [n];
  const { width: w, height: h } = canvas.getBoundingClientRect();
  if (!w || !h) return;
  const scale = devicePixelRatio;
  const tw = Math.round(w * scale),
    th = Math.round(h * scale);
  if (canvas.width !== tw || canvas.height !== th) {
    canvas.width = tw;
    canvas.height = th;
  }
  const c = canvas.getContext("2d");
  c.setTransform(scale, 0, 0, scale, 0, 0);
  c.clearRect(0, 0, w, h);

  const viewEnd = viewStart + viewSpan;
  const timeToX = (t) => ((t - viewStart) / viewSpan) * w;
  const beatToX = (b) => timeToX(seconds(b));
  const startBeat = musical(viewStart).beat;
  const endBeat = musical(viewEnd).beat;
  const firstBar = Math.max(0, Math.floor(startBeat / barSize));
  const lastBar = Math.min(p.bars - 1, Math.ceil(endBeat / barSize));
  const pxPerBar = (w / Math.max(1e-6, endBeat - startBeat)) * barSize;
  const detail = pxPerBar / num > 8;
  const subDetail = pxPerBar / (num * 4) > 7;

  for (let i = firstBar; i <= lastBar; i++) {
    const x0 = beatToX(i * barSize);
    const x1 = beatToX((i + 1) * barSize);
    if (i % 2 === 0) {
      c.fillStyle = "#ffffff04";
      c.fillRect(x0, 0, x1 - x0, h);
    }
    const divs = subDetail ? num * 4 : detail ? num : 1;
    for (let j = 0; j < divs; j++) {
      const bx = Math.floor(beatToX(i * barSize + (j * barSize) / divs));
      if (bx < 0 || bx > w) continue;
      c.fillStyle = j === 0 ? "#bac5e135" : subDetail && j % 4 !== 0 ? "#bac5e109" : "#bac5e114";
      c.fillRect(bx, 0, 1, h);
    }
  }

  if (group && !folded.has(n)) {
    c.fillStyle = color(n);
    c.globalAlpha = 0.72;
    plotWaveSlice(c, audio.get(n)?.wave, w, h / 2, h * 0.78, viewStart, viewEnd);
    return;
  }

  const unit = (h - 6) / list.length;
  const pianoRoll = !group && mode === "notes" && h >= 110;
  const waveDetail = !group && h >= 110;

  list.forEach((id, i) => {
    const ch = channels.get(id),
      mid = 3 + (i + 0.5) * unit,
      notes = ch.source?.notes;
    c.fillStyle = color(id);
    c.globalAlpha = ch.mute ? 0.35 : 1;
    if (mode === "waves" || !notes?.length) {
      if (waveDetail) {
        c.save();
        c.fillStyle = "#bac5e122";
        c.fillRect(0, Math.round(mid), w, 1);
        c.fillStyle = "#bac5e112";
        const q = unit * 0.23;
        c.fillRect(0, Math.round(mid - q), w, 1);
        c.fillRect(0, Math.round(mid + q), w, 1);
        c.fillRect(0, Math.round(mid - q * 2), w, 1);
        c.fillRect(0, Math.round(mid + q * 2), w, 1);
        c.restore();
      }
      c.fillStyle = color(id);
      plotWaveSlice(c, audio.get(id)?.wave, w, mid, unit * 0.92, viewStart, viewEnd);
      for (const clip of ch.source?.clips || []) {
        const cx = beatToX(clip.start_beat);
        if (cx >= -2 && cx <= w + 2) c.fillRect(cx, mid - unit * 0.45, 1, unit * 0.9);
      }
      if (waveDetail) {
        c.save();
        c.font = '10px "Cascadia Mono", Consolas, monospace';
        c.fillStyle = "#8e99ad";
        c.fillText("0 dB", 6, 12);
        c.fillText("-6 dB", 6, Math.round(mid - unit * 0.23) + 10);
        c.restore();
      }
      return;
    }

    const lo = ch._noteLo ?? 0,
      hi = ch._noteHi ?? 127;
    const spanSemis = Math.max(1, hi - lo + 1);
    const pitched = hi > lo && !group;

    if (pianoRoll) {
      // Pad range slightly so top & bottom notes have comfortable breathing room.
      const padS = hi > lo ? 1 : 3;
      const rLo = Math.max(0, lo - padS);
      const rHi = Math.min(127, hi + padS);
      const rows = Math.max(1, rHi - rLo + 1);
      const rowH = (h - 8) / rows;
      const keyY = (k) => 4 + (rHi - k) * rowH;

      // Semitone background bands & horizontal pitch grid lines.
      const blackKeys = new Set([1, 3, 6, 8, 10]);
      c.save();
      for (let k = rLo; k <= rHi; k++) {
        const y = keyY(k);
        if (blackKeys.has(k % 12)) {
          c.fillStyle = "#00000028";
          c.fillRect(0, y, w, rowH);
        }
        c.fillStyle = k % 12 === 0 ? "#bac5e12e" : "#bac5e10d";
        c.fillRect(0, Math.floor(y + rowH), w, 1);
      }
      c.restore();

      // Notes with crisp border & inline pitch label when large enough.
      const noteH = Math.max(3, rowH - 1.5);
      const startIdx = lowerBoundNotes(notes, startBeat - (ch._maxDur || 4));
      c.font = '10px "Cascadia Mono", Consolas, monospace';
      for (let k = startIdx; k < notes.length; k++) {
        const v = notes[k];
        if (v.beat > endBeat) break;
        if (v.beat + v.duration_beats < startBeat) continue;
        const sx = beatToX(v.beat);
        const ex = beatToX(v.beat + v.duration_beats);
        const length = Math.max(2, ex - sx - 0.8);
        const ny = keyY(v.key) + (rowH - noteH) * 0.5;
        c.fillStyle = color(id);
        c.globalAlpha = (0.4 + 0.6 * v.velocity) * (ch.mute ? 0.4 : 1);
        c.beginPath();
        c.roundRect(sx, ny, length, noteH, Math.min(2.5, noteH * 0.35));
        c.fill();
        if (noteH >= 6 && length >= 4) {
          c.strokeStyle = "#0c101588";
          c.lineWidth = 1;
          c.stroke();
        }
        if (noteH >= 11 && length >= 24) {
          c.globalAlpha = 0.92;
          c.fillStyle = "#0b1116";
          c.fillText(pitch(v.key), sx + 3, ny + noteH * 0.5 + 3.5);
        }
      }

      // Left-edge pitch scale overlay (adaptive density so labels never overlap).
      c.save();
      c.globalAlpha = 1;
      const stepSemis = rowH >= 14 ? 1 : rowH >= 7 ? 2 : rowH >= 4 ? 4 : 12;
      c.font = '10px "Cascadia Mono", Consolas, monospace';
      let lastLabelY = -99;
      for (let k = rHi; k >= rLo; k--) {
        const isC = k % 12 === 0;
        if (stepSemis > 1 && !isC && (k - rLo) % stepSemis !== 0) continue;
        const ly = keyY(k) + rowH * 0.5;
        if (ly - lastLabelY < 13) continue;
        lastLabelY = ly;
        c.fillStyle = "#11151cd8";
        c.fillRect(2, ly - 6.5, 30, 13);
        c.fillStyle = isC ? "#e4ebf7" : "#97a2b5";
        c.fillText(pitch(k), 5, ly + 3.5);
      }
      c.restore();
      return;
    }

    const size = pitched
      ? Math.min(8, Math.max(2, unit / spanSemis + 1.5))
      : Math.min(18, unit * 0.71);
    const startIdx = lowerBoundNotes(notes, startBeat - (ch._maxDur || 4));
    for (let k = startIdx; k < notes.length; k++) {
      const v = notes[k];
      if (v.beat > endBeat) break;
      if (v.beat + v.duration_beats < startBeat) continue;
      const sx = beatToX(v.beat);
      const ex = beatToX(v.beat + v.duration_beats);
      const length = Math.max(1.2, ex - sx - 0.6);
      const y = pitched ? mid + (0.5 - (v.key - lo) / (hi - lo)) * (unit - size - 2) : mid;
      c.globalAlpha = (0.35 + 0.64 * v.velocity) * (ch.mute ? 0.4 : 1);
      if (length < 3) {
        c.fillRect(sx, y - size / 2, length, size);
      } else {
        c.beginPath();
        c.roundRect(sx, y - size / 2, length, size, 1.5);
        c.fill();
      }
    }
  });
}

function paintVisibleRows() {
  const container = $("#rows");
  const rect = container.getBoundingClientRect();
  const topLim = rect.top - 120;
  const botLim = rect.bottom + 120;
  for (const canvas of all("#rows .lane canvas")) {
    const r = canvas.getBoundingClientRect();
    if (innerWidth > 900 && (r.bottom < topLim || r.top > botLim)) continue;
    paint(canvas);
  }
}

let rafDraw = 0;
function scheduleDraw() {
  if (rafDraw) return;
  rafDraw = requestAnimationFrame(() => {
    rafDraw = 0;
    renderViewport();
  });
}

function renderViewport() {
  const gap = $("#rows").offsetWidth - $("#rows").clientWidth;
  for (let s of ["#master", "#scale", "#head"]) $(s).style.marginRight = gap + "px";
  updateMinimapBox();
  ruler();
  paintVisibleRows();
  if (typeof syncHeads === "function") syncHeads(position());
}

function draw() {
  const gap = $("#rows").offsetWidth - $("#rows").clientWidth;
  for (let s of ["#master", "#scale", "#head"]) $(s).style.marginRight = gap + "px";
  paintMaster();
  renderViewport();
}

$("#rows").addEventListener("scroll", () => {
  if (!rafDraw) {
    rafDraw = requestAnimationFrame(() => {
      rafDraw = 0;
      paintVisibleRows();
    });
  }
});

function refresh() {
  const open = !folded.size;
  $("#expand").innerHTML = I(open ? "fold" : "expand", 14) + (open ? "全部折叠" : "全部展开");
  for (let m of ["notes", "waves"]) $("#" + m).classList.toggle("on", mode === m);
  let html = "";
  for (const [id, ls] of groups) {
    const closed = folded.has(id);
    if (names.length > 1)
      html +=
        '<div class="row group ' +
        (closed ? "" : "open") +
        '" style="--c:' +
        color(id) +
        (closed ? ";min-height:" + Math.max(60, ls.length * 6) + "px" : "") +
        '"><button class="name" data-fold="' +
        id +
        '" aria-expanded="' +
        !closed +
        '"><span><strong>' +
        label(id) +
        "</strong><small>" +
        ls.length +
        ' 轨</small></span><span class="car">' +
        I("right", 14) +
        "</span></button>" +
        lane(id) +
        "</div>";
    if (closed) continue;
    for (const n of ls) {
      const t = channels.get(n);
      const customH = trackHeights.get(n);
      const focused = (customH ?? rowHeight) >= 140;
      html +=
        '<div class="row tr ' +
        (t.mute ? "muted " : "") +
        (focused ? "focused" : "") +
        '" style="--c:' +
        color(n) +
        (customH ? ";--h:" + customH + "px" : "") +
        '" data-track="' +
        n +
        '"><div class="name"><small>' +
        pad(names.indexOf(n) + 1) +
        '</small><i></i><button data-pick="' +
        n +
        '" data-dblfocus="' +
        n +
        '" title="' +
        n +
        '（双击展开细节）"><span>' +
        n +
        '</span></button><button class="focus-btn" title="放大/还原此轨细节" data-focus="' +
        n +
        '">' +
        I(focused ? "unfocus" : "focus", 13) +
        "</button>" +
        (playable(n)
          ? '<button class="solo" title="独听 ' +
            n +
            '" data-solo="' +
            n +
            '">' +
            I("headphones", 14) +
            "</button>"
          : "<small>" + (t.mute ? "静音" : "—") + "</small>") +
        "</div>" +
        lane(n) +
        '<div class="resize-handle" data-resize="' +
        n +
        '" title="上下拖拽调整该轨高度"></div></div>';
    }
  }
  $("#rows").innerHTML = html;
  mark();
  draw();
}

function mark() {
  all("[data-track]").forEach((el) => el.classList.toggle("active", el.dataset.track === chosen));
  all("#bus button").forEach((el) => el.classList.toggle("on", el.dataset.pick === chosen));
  $("#master").classList.toggle("active", chosen === "master");
  all("[data-solo]").forEach((el) => el.classList.toggle("on", el.dataset.solo === audioName));
  const desc = audioName === "master" ? "总混" : "独听 · " + audioName;
  $("#ear").innerHTML = I("headphones", 15) + "<span>" + desc + "</span>";
  $("#ear").title = desc + " (Esc)";
  $("#ear").style.color = color(audioName);
  if ($("#listen")) {
    $("#listen").classList.toggle("on", audioName === chosen && chosen !== "master");
    $("#listen").innerHTML =
      I("headphones", 15) + (chosen === "master" ? "听总混" : audioName === chosen ? "回总混" : "独听");
  }
}

$("#expand").onclick = () => {
  if (folded.size) folded.clear();
  else for (const id of groups.keys()) folded.add(id);
  refresh();
  $("#rows").scrollTop = 0;
};
for (let m of ["notes", "waves"])
  $("#" + m).onclick = () => {
    mode = m;
    refresh();
  };

const kv = (k, v) =>
  '<div class="kv"><span>' + escapeText(k) + "</span><b>" + escapeText(v) + "</b></div>";
const block = (name, hint, body, open = false) =>
  "<details " +
  (open ? "open" : "") +
  "><summary>" +
  escapeText(name) +
  "<small>" +
  escapeText(hint) +
  '</small></summary><div class="params">' +
  body +
  "</div></details>";

function params(obj) {
  return Object.entries(obj)
    .filter(([, v]) => v != null)
    .map(([k, v]) => {
      if (typeof v !== "object") return kv(k, v);
      if (Array.isArray(v)) {
        if (!v.length) return "";
        const points = k === "points" ? v.map((pt) => [pt.beat, pt.value]) : v;
        if (points.every((pt) => Array.isArray(pt) && pt.length === 2 && pt.every(Number.isFinite))) {
          let low = Infinity,
            high = -Infinity;
          for (const [, y] of points) {
            low = Math.min(low, y);
            high = Math.max(high, y);
          }
          const first = points[0][0],
            last = points.at(-1)[0];
          const xy = points
            .map(([x, y]) =>
              [
                2 + (256 * (x - first)) / (last - first || 1),
                58 - (53 * (y - low)) / (high - low || 1),
              ].join(","),
            )
            .join(" ");
          return (
            kv(k, low + " ~ " + high) +
            '<svg class="plot" viewBox="0 0 260 62" preserveAspectRatio="none"><path d="M0 5H260M0 31H260M0 58H260M65 0V62M130 0V62M195 0V62" stroke="#282e39"/><polygon points="2,60 ' +
            xy +
            ' 258,60" fill="var(--c)" opacity=".09"/><polyline points="' +
            xy +
            '" stroke="var(--c)" stroke-width="1.65" fill="none"/></svg>' +
            block(
              "控制点",
              v.length,
              points
                .map(([x, y], i) =>
                  kv(
                    x + (obj.mode === "note_time" ? " s" : " 拍"),
                    y + (v[i].curve ? " · " + v[i].curve : ""),
                  ),
                )
                .join(""),
            )
          );
        }
        if (v.every((el) => typeof el !== "object")) return kv(k, v.join(", "));
      }
      return block(k, Array.isArray(v) ? v.length : "", params(v));
    })
    .join("");
}

const link = (n) =>
  !channels.has(n) ? escapeText(label(n)) : '<button data-pick="' + n + '">' + label(n) + "</button>";

function info(n) {
  chosen = n;
  showAllNotes = false;
  const ch = channels.get(n),
    a = audio.get(n),
    src = ch.source,
    ix = names.indexOf(n);
  $("aside").style.setProperty("--c", color(n));
  $("#number").textContent = src
    ? pad(ix + 1) + " / " + names.length
    : n === "master"
      ? "MASTER"
      : "BUS";
  const path = [];
  for (let t = ch; t?.output; t = channels.get(destination(t))) path.push(link(destination(t)));
  const origin = src ? src.kind : ch.output ? "总线" : "Master";
  const sends = Object.entries(ch.sends || {}).map(
    ([id, s]) => " · " + link(id) + " " + compact(s.gain) + (typeof s.gain === "number" ? " dB" : ""),
  );
  const metrics = [
    ["增益 dB", compact(ch.gain)],
    ["峰值 dBTP", fixed(a?.peak)],
    ["LUFS-I", fixed(a?.lufs)],
  ];
  $("#summary").innerHTML =
    '<div class="flex between"><select id="select" aria-label="选择轨道">' +
    allNames
      .map(
        (x) => '<option value="' + x + '" ' + (n === x ? "selected" : "") + ">" + label(x) + "</option>",
      )
      .join("") +
    "</select>" +
    (playable(n)
      ? '<button id="listen" data-solo="' + n + '"></button>'
      : "<small>" + (ch.mute ? "静音" : "无分轨") + "</small>") +
    "</div>" +
    '<div id="route">' +
    [origin, ...path].join(I("arrow", 13)) +
    sends.join("") +
    (a?.trim ? "<small>独听 " + fixed(a.trim) + " dB</small>" : "") +
    "</div>" +
    '<div class="metrics">' +
    metrics.map(([k, v]) => "<div><small>" + k + "</small><span>" + v + "</span></div>").join("") +
    "</div>";
  $("#select").onchange = (e) => info(e.target.value);
  const tabs = [];
  if (src) tabs.push(["source", src.kind === "audio_clips" ? "片段 " + src.clips.length : "音源"]);
  tabs.push(["fx", "效果 " + ch.fx.length]);
  if (src?.notes?.length) tabs.push(["events", "音符 " + src.notes.length]);
  tabs.push(["routing", "路由"]);
  if (!tabs.some(([k]) => k === tab)) tab = tabs[0][0];
  $("#detailtabs").innerHTML = tabs
    .map(([k, l]) => '<button data-tab="' + k + '">' + l + "</button>")
    .join("");
  $("#info").scrollTop = 0;
  details();
  mark();
}

function details() {
  const ch = channels.get(chosen),
    src = ch.source;
  all("[data-tab]").forEach((el) => el.classList.toggle("on", el.dataset.tab === tab));
  let html = "";
  if (tab === "events") {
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
            " · " +
            v.pitch_offset_cents +
            ' ct" data-b="' +
            v.beat +
            '"><span>' +
            pitch(v.key) +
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
        ? '<button class="note-more" data-allnotes="1">展开剩余 ' +
          (src.notes.length - cap) +
          " 个音符</button>"
        : "");
  } else if (tab === "source") {
    if (src.clips) {
      html = src.clips
        .map((v, i) =>
          block(
            v.file,
            bar(v.start_beat),
            '<button data-b="' +
              v.start_beat +
              '">定位 ' +
              clock(seconds(v.start_beat)) +
              "</button>" +
              params(v),
            i === 0,
          ),
        )
        .join("");
    } else if (src.spec.nodes) {
      const { nodes, ...settings } = src.spec;
      html =
        params(settings) +
        Object.entries(nodes)
          .map(([k, { type, ...v }], i) => block(k, type, params(v), i === 0))
          .join("");
    } else if (src.spec.pads) {
      html = src.spec.pads
        .map((pad, i) => {
          const { name, modular, ...meta } = pad;
          const keyTag =
            pad.key_lo === pad.key_hi ? pitch(pad.key_lo) : pitch(pad.key_lo) + "–" + pitch(pad.key_hi);
          const tag = pad.choke_group ? keyTag + " · " + pad.choke_group : keyTag;
          const body =
            params(meta) +
            Object.entries(modular.nodes || {})
              .map(([k, { type, ...v }]) => block(k, type, params(v), false))
              .join("");
          return block(name || "pad_" + i, tag, body, i === 0);
        })
        .join("");
    } else html = params(src.spec);
  } else if (tab === "fx") {
    html =
      params({ gain: ch.gain, pan: ch.pan, safety_ceiling_dbtp: ch.safety_ceiling_dbtp }) +
      ch.fx
        .map(({ id, fx_type, kind, bypass, wet, sidechain }, i) =>
          block(
            id,
            fx_type + (bypass ? " · 旁通" : ""),
            params({ ...kind, kind: null, wet, sidechain }),
            i === 0,
          ),
        )
        .join("");
  } else {
    html = params({ mute: ch.mute, pan: ch.pan, gain: ch.gain });
    function route(id, k) {
      if (!channels.has(id)) return kv(k, escapeText(label(id)));
      return (
        '<button class="route" data-pick="' +
        id +
        '">' +
        label(id) +
        "<small>" +
        escapeText(k) +
        "</small></button>"
      );
    }
    if (ch.output) html += route(destination(ch), "主输出");
    for (const [id, send] of Object.entries(ch.sends || {}))
      html += route(id, "发送 · " + send.tap) + params({ gain: send.gain });
    for (const fx of ch.fx)
      if (fx.sidechain)
        html += route(fx.sidechain.source.id, "侧链 · " + fx.id + " · " + fx.sidechain.tap);
    for (const [id, t] of channels) {
      if (t.output && destination(t) === chosen) html += route(id, "输入");
      if (t.sends && Object.hasOwn(t.sends, chosen))
        html += route(id, "发送输入 · " + t.sends[chosen].tap);
    }
  }
  $("#detail").innerHTML = html;
}
