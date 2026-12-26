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
  fold: "M7 4l5 5 5-5M7 20l5-5 5 5",
  bus: "M3 5h6v5H3zm12 0h6v5h-6zM9 16h6v5H9zm-3-6v3h12v-3m-6 3v3",
  arrow: "M3 12h18m-6-6 6 6-6 6",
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
  D = p.duration,
  { num, den } = p.tempo.time_sig;
const barSize = (num * 4) / den,
  segments = p.tempo.segments;
// Same piecewise tempo integration as TempoMap. The horizontal axis is
// elapsed time, so audio clips, note lengths, bar lines and tails stay aligned.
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
let noteCount = 0,
  clipCount = 0;
for (const name of p.order) {
  const t = channels.get(name);
  const id = destination(t);
  if (!groups.has(id)) groups.set(id, []);
  groups.get(id).push(name);
  noteCount += t.source.notes?.length || 0;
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
  if (a) a.wave = Uint8Array.from(atob(a.wave), (x) => x.charCodeAt(0));
}
let chosen = names.find((n) => audio.has(n)) || "master",
  mode = noteCount ? "notes" : "waves",
  tab = "source",
  audioName = "master";
const folded = new Set();
document.title = p.title + " · StemDesk";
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
  lane("master");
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
function ruler() {
  const list = p.sections.map((s) => [
    s.name,
    seconds((s.start_bar - 1) * barSize),
    seconds((s.end_bar - 1) * barSize),
  ]);
  const end = seconds(barSize * p.bars);
  if (D - end > 0.001) list.push(["尾音", end, D]);
  $(".marks").innerHTML = list
    .map(
      ([n, a, b]) =>
        '<span title="' +
        escapeText(n) +
        '" style="left:' +
        (a / D) * 100 +
        "%;width:" +
        ((b - a) / D) * 100 +
        '%">' +
        escapeText(n) +
        "</span>",
    )
    .join("");
  $(".marks").hidden = !list.length;
  $("#scale").style.height = list.length ? "44px" : "26px";
  let text = "",
    last = -50,
    w = $(".ruler").clientWidth;
  for (let i = 0; i < p.bars; i++) {
    const x = seconds(i * barSize) / D;
    if (x * w - last < 36) continue;
    text += '<span style="left:' + x * 100 + '%">' + (i + 1) + "</span>";
    last = x * w;
  }
  $(".numbers").innerHTML = text;
}
function plotWave(ctx, a, width, mid, height) {
  if (!a) return;
  for (let i = 0; i < width; i++) {
    const end = Math.min(a.length, Math.ceil(((i + 1) * a.length) / width));
    let peak = 0;
    for (let j = Math.floor((i * a.length) / width); j < end; j++) peak = Math.max(peak, a[j]);
    const h = (peak / 255) * height;
    if (h) ctx.fillRect(i, mid - h / 2, 1, h);
  }
}
function paint(canvas) {
  const n = canvas.dataset.name,
    group = canvas.closest(".group"),
    list = group ? groups.get(n) : [n];
  const { width: w, height: h } = canvas.getBoundingClientRect();
  if (!w || !h) return;
  const scale = devicePixelRatio;
  canvas.width = Math.round(w * scale);
  canvas.height = Math.round(h * scale);
  const c = canvas.getContext("2d");
  c.scale(scale, scale);
  const x = (b) => (seconds(b) * w) / D;
  const detail = w / p.bars / num > 7;
  for (let i = 0; i < p.bars; i++) {
    if (i % 2 === 0) {
      c.fillStyle = "#ffffff04";
      c.fillRect(x(i * barSize), 0, x((i + 1) * barSize) - x(i * barSize), h);
    }
    for (let j = 0; j < (detail ? num : 1); j++) {
      c.fillStyle = j ? "#bac5e112" : "#bac5e135";
      c.fillRect(Math.floor(x(i * barSize + (j * 4) / den)), 0, 1, h);
    }
  }
  // An expanded group displays the actual bus waveform, including returns.
  if (group && !folded.has(n)) {
    c.fillStyle = color(n);
    c.globalAlpha = 0.7;
    plotWave(c, audio.get(n)?.wave, w, h / 2, h * 0.78);
    return;
  }
  const unit = (h - 6) / list.length;
  list.forEach((id, i) => {
    const ch = channels.get(id),
      mid = 3 + (i + 0.5) * unit,
      notes = ch.source?.notes;
    c.fillStyle = color(id);
    c.globalAlpha = ch.mute ? 0.35 : 1;
    if (mode === "waves" || !notes?.length) {
      plotWave(c, audio.get(id)?.wave, w, mid, unit * 0.94);
      for (const clip of ch.source?.clips || [])
        c.fillRect(x(clip.start_beat), mid - unit * 0.45, 1, unit * 0.9);
      return;
    }
    let lo = 127,
      hi = 0;
    for (const v of notes) {
      lo = Math.min(lo, v.key);
      hi = Math.max(hi, v.key);
    }
    const pitched = hi > lo && !group;
    const size = pitched ? Math.min(7, unit / (hi - lo + 1) + 2) : Math.min(16, unit * 0.71);
    for (const v of notes) {
      const start = x(v.beat),
        length = Math.max(1, x(v.beat + v.duration_beats) - start - 0.8);
      const y = pitched ? mid + (0.5 - (v.key - lo) / (hi - lo)) * (unit - size - 2) : mid;
      c.globalAlpha = (0.35 + 0.64 * v.velocity) * (ch.mute ? 0.4 : 1);
      c.beginPath();
      c.roundRect(start, y - size / 2, length, size, 1.5);
      c.fill();
    }
  });
}
function draw() {
  const gap = $("#rows").offsetWidth - $("#rows").clientWidth;
  for (let s of ["#master", "#scale", "#head"]) $(s).style.marginRight = gap + "px";
  ruler();
  all(".lane canvas").forEach(paint);
}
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
      html +=
        '<div class="row tr ' +
        (t.mute ? "muted" : "") +
        '" style="--c:' +
        color(n) +
        '" data-track="' +
        n +
        '"><div class="name"><small>' +
        pad(names.indexOf(n) + 1) +
        '</small><i></i><button data-pick="' +
        n +
        '" title="' +
        n +
        '"><span>' +
        n +
        "</span></button>" +
        (audio.has(n)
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
        "</div>";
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
const link = (n) => !channels.has(n) ? escapeText(label(n)) : '<button data-pick="' + n + '">' + label(n) + "</button>";
function info(n) {
  chosen = n;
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
    (a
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
    html =
      '<div class="note h"><span>音高</span><span>起始拍</span><span>长度</span><span>力度</span></div>' +
      src.notes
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
        .join("");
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
