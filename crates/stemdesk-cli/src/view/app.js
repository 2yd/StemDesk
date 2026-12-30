// Application shell: DOM rendering, track search/filter, LRU WebAudio transport with loop brace & live meters, and timeline/keyboard interaction.
let ctx,
  masterGain,
  analyserL,
  analyserR,
  meterBufL,
  meterBufR,
  source,
  gain,
  offset = 0,
  epoch = 0,
  pos = 0,
  seq = 0,
  loop = false,
  running = false,
  starting = false,
  lastLoopCycle = 0,
  loopTimer = 0,
  suspendTimer = 0,
  activeIsNativeLoop = false,
  activeBuf = null,
  activeMeta = null;

// Peak-hold state for live header meter strip
let holdL = 0,
  holdR = 0,
  holdDecayL = 0,
  holdDecayR = 0,
  smoothCorr = 1;

const pendingScripts = new Map();
window.__sdAudio = function (index, _mime, b64) {
  const entry = pendingScripts.get(index);
  if (entry) {
    pendingScripts.delete(index);
    clearTimeout(entry.timer);
    entry.script?.remove();
    for (const w of entry.waiters) w.resolve(b64);
  }
};

function fetchBase64(meta) {
  const inline = $("#audio-" + meta.index);
  if (inline) return Promise.resolve(inline.textContent);
  if (!meta.src) return Promise.reject(new Error("Missing audio payload"));
  const existing = pendingScripts.get(meta.index);
  if (existing) {
    return new Promise((resolve, reject) => existing.waiters.push({ resolve, reject }));
  }
  return new Promise((resolve, reject) => {
    const s = document.createElement("script");
    const entry = { script: s, waiters: [{ resolve, reject }], timer: 0 };
    entry.timer = setTimeout(() => {
      if (pendingScripts.get(meta.index) === entry) {
        pendingScripts.delete(meta.index);
        s.remove();
        for (const w of entry.waiters) w.reject(new Error("Timed out loading " + meta.src));
      }
    }, 15000);
    pendingScripts.set(meta.index, entry);
    s.src = meta.src;
    s.onerror = () => {
      if (pendingScripts.get(meta.index) === entry) {
        pendingScripts.delete(meta.index);
        clearTimeout(entry.timer);
        s.remove();
        for (const w of entry.waiters) w.reject(new Error("Failed to load " + meta.src));
      }
    };
    document.head.appendChild(s);
  });
}

// LRU AudioBuffer cache: keep "master" pinned + up to 6 most recently auditioned stems
const MAX_CACHED_STEMS = 6;
const decoded = new Map();
function decode(n) {
  if (decoded.has(n)) {
    const pBuf = decoded.get(n);
    if (n !== "master") {
      decoded.delete(n);
      decoded.set(n, pBuf);
    }
    return pBuf;
  }
  const nonMaster = [...decoded.keys()].filter((id) => id !== "master");
  while (nonMaster.length >= MAX_CACHED_STEMS) {
    decoded.delete(nonMaster.shift());
  }
  const meta = audio.get(n);
  const promise = fetchBase64(meta).then((text) => {
    const raw = atob(text),
      bytes = new Uint8Array(raw.length);
    for (let i = 0; i < bytes.length; i++) bytes[i] = raw.charCodeAt(i);
    return ctx.decodeAudioData(bytes.buffer);
  });
  decoded.set(n, promise);
  return promise;
}

function ensureAudioGraph() {
  if (!ctx) {
    ctx = new AudioContext();
    masterGain = ctx.createGain();
    masterGain.connect(ctx.destination);
    if (typeof ctx.createChannelSplitter === "function" && typeof ctx.createAnalyser === "function") {
      const splitter = ctx.createChannelSplitter(2);
      analyserL = ctx.createAnalyser();
      analyserR = ctx.createAnalyser();
      analyserL.fftSize = 1024;
      analyserR.fftSize = 1024;
      meterBufL = new Float32Array(analyserL.fftSize);
      meterBufR = new Float32Array(analyserR.fftSize);
      masterGain.connect(splitter);
      splitter.connect(analyserL, 0);
      splitter.connect(analyserR, 1);
    }
  }
}

function activeLoopBounds() {
  if (!loop) return [0, D];
  return hasLoopRegion() ? [loopStart, loopEnd] : [0, D];
}

function position() {
  if (!running || !ctx) return pos;
  const elapsed = ctx.currentTime - epoch;
  const raw = offset + elapsed;
  if (!loop) return Math.max(0, Math.min(D, raw));
  const [ls, le] = activeLoopBounds();
  const span = Math.max(0.05, le - ls);
  if (raw < ls) return Math.max(0, raw);
  return ls + (((raw - ls) % span) + span) % span;
}

function clearTimers() {
  if (loopTimer) {
    clearTimeout(loopTimer);
    loopTimer = 0;
  }
  if (suspendTimer) {
    clearTimeout(suspendTimer);
    suspendTimer = 0;
  }
}

function stopSource() {
  if (loopTimer) {
    clearTimeout(loopTimer);
    loopTimer = 0;
  }
  activeIsNativeLoop = false;
  if (source) {
    const oldSrc = source;
    const oldGain = gain;
    oldSrc.onended = () => {
      try {
        oldSrc.disconnect();
        oldGain?.disconnect();
      } catch (_) {}
    };
    try {
      const now = ctx.currentTime;
      oldGain.gain.cancelScheduledValues(now);
      oldGain.gain.setTargetAtTime(0, now, 0.002);
      oldSrc.stop(now + 0.013);
    } catch (_) {}
    source = null;
    gain = null;
  }
}

function scheduleIdleSuspend() {
  if (suspendTimer) clearTimeout(suspendTimer);
  suspendTimer = setTimeout(() => {
    suspendTimer = 0;
    if (!running && !starting && ctx && ctx.state === "running" && typeof ctx.suspend === "function") {
      ctx.suspend().catch(() => {});
    }
  }, 45);
}

function stop() {
  pos = position();
  seq++;
  running = false;
  starting = false;
  lastLoopCycle = 0;
  clearTimers();
  stopSource();
  activeBuf = null;
  activeMeta = null;
  if (ctx) {
    offset = pos;
    epoch = ctx.currentTime;
  }
  $("#play").innerHTML = I("play", 16);
  scheduleIdleSuspend();
}

function coversLoopRegion(buf, meta, ls, le) {
  const chOffset = meta.offset || 0;
  return chOffset <= ls + 1e-4 && chOffset + buf.duration >= le - 0.05;
}

function scheduleTrimmedLoopTimer(buf, meta, id, n) {
  if (loopTimer) {
    clearTimeout(loopTimer);
    loopTimer = 0;
  }
  if (!running || !loop || id !== seq || n !== audioName) return;
  const [ls, le] = activeLoopBounds();
  const span = Math.max(0.05, le - ls);
  const raw = offset + ctx.currentTime - epoch;
  const cycle = Math.max(0, Math.floor((raw - ls) / span));
  const nextCyclePos = ls + (cycle + 1) * span;
  const secsUntilNext = Math.max(0.01, nextCyclePos - raw);
  loopTimer = setTimeout(() => {
    loopTimer = 0;
    if (!running || !loop || id !== seq || n !== audioName) return;
    const nowRaw = offset + ctx.currentTime - epoch;
    const nowCycle = Math.max(0, Math.floor((nowRaw - ls) / span));
    if (nowCycle > lastLoopCycle) {
      lastLoopCycle = nowCycle;
      const curPos = ls + (((nowRaw - ls) % span) + span) % span;
      startBufferAt(buf, meta, curPos, id, n);
    } else {
      scheduleTrimmedLoopTimer(buf, meta, id, n);
    }
  }, Math.max(12, Math.round(secsUntilNext * 1000) + 4));
}

function startBufferAt(buf, meta, playPos, id, n = audioName) {
  stopSource();
  activeBuf = buf;
  activeMeta = meta;
  const chOffset = meta.offset || 0;
  const [ls, le] = activeLoopBounds();
  const canNativeLoop = loop && coversLoopRegion(buf, meta, ls, le);
  const stemEnd = chOffset + buf.duration;

  if (!canNativeLoop) {
    if (loop) scheduleTrimmedLoopTimer(buf, meta, id, n);
    if (playPos >= stemEnd - 1e-4) return;
    if (loop && chOffset >= le - 1e-4) return;
  }

  source = ctx.createBufferSource();
  source.buffer = buf;
  gain = ctx.createGain();
  source.connect(gain);
  gain.connect(masterGain || ctx.destination);

  const now = ctx.currentTime;
  const delay = Math.max(0, chOffset - playPos);
  const bufOffset = Math.max(0, playPos - chOffset);
  const fadeSec = bufOffset < 0.001 ? 0.0005 : 0.003;
  gain.gain.setValueAtTime(0, now + delay);
  gain.gain.linearRampToValueAtTime(1, now + delay + fadeSec);

  if (canNativeLoop) {
    activeIsNativeLoop = true;
    source.loop = true;
    source.loopStart = Math.max(0, ls - chOffset);
    source.loopEnd = Math.min(buf.duration, le - chOffset);
    source.start(now + delay, bufOffset);
  } else {
    activeIsNativeLoop = false;
    source.loop = false;
    const playEnd = loop ? Math.min(stemEnd, le) : stemEnd;
    const playDur = Math.max(0, playEnd - (playPos + delay));
    if (playDur <= 1e-4) {
      source = null;
      gain = null;
      return;
    }
    const isFullUnlooped = !loop && chOffset === 0 && Math.abs(buf.duration - D) < 0.05;
    if (isFullUnlooped) {
      source.onended = () => {
        if (id === seq && !loop) {
          source = null;
          stop();
          pos = 0;
          offset = 0;
          if (ctx) epoch = ctx.currentTime;
        }
      };
    }
    source.start(now + delay, bufOffset, playDur);
  }
}

async function play() {
  stop();
  const [ls, le] = activeLoopBounds();
  if (loop && hasLoopRegion() && (pos < ls - 0.001 || pos >= le - 0.001)) {
    pos = ls;
  } else if (pos >= D - 0.001) {
    pos = 0;
  }
  const id = seq,
    n = audioName;
  starting = true;
  lastLoopCycle = 0;
  clearTimers();
  $("#message").textContent = "";
  $("#play").innerHTML = I("pause", 16);
  try {
    ensureAudioGraph();
    await ctx.resume();
    if (id !== seq) return;
    const meta = audio.get(n);
    const buf = await decode(n);
    if (id !== seq) return;
    epoch = ctx.currentTime;
    offset = pos;
    starting = false;
    running = true;
    lastLoopCycle = 0;
    startBufferAt(buf, meta, pos, id, n);
  } catch (e) {
    decoded.delete(n);
    if (id === seq) {
      source = null;
      stop();
      $("#message").textContent = "无法播放 " + label(n) + "：" + (e.message || "请检查浏览器 FLAC 支持");
    }
  }
}

function seek(t, previewOnly = false) {
  const clamped = Math.min(D - 0.001, Math.max(0, t));
  if (previewOnly) {
    pos = clamped;
    syncHeads(pos);
    updateClockReadout(pos);
    return;
  }
  const was = running || starting;
  stop();
  pos = clamped;
  syncHeads(pos);
  updateClockReadout(pos);
  if (was) play();
}

function setLoopRegion(a, b, enableLoop = true) {
  const lo = Math.max(0, Math.min(D, Math.min(a, b)));
  const hi = Math.max(0, Math.min(D, Math.max(a, b)));
  if (hi - lo < Math.min(0.2, D * 0.25)) return;
  loopStart = lo;
  loopEnd = hi;
  if (enableLoop && !loop) {
    loop = true;
    $("#loop").classList.add("on");
    $("#loop").setAttribute("aria-pressed", "true");
  }
  if (running || starting) {
    const cur = position();
    pos = cur < loopStart || cur >= loopEnd ? loopStart : cur;
    play();
  }
  paintMaster();
  renderViewport();
}

function clearLoopRegion() {
  loopStart = 0;
  loopEnd = D;
  if ((running || starting) && loop) {
    pos = position();
    play();
  }
  paintMaster();
  renderViewport();
}

function audition(n) {
  if (!playable(n)) return;
  const was = running || starting;
  stop();
  audioName = n === audioName ? "master" : n;
  if (!was && audioName !== "master") {
    const a = audio.get(n),
      w = a.wave,
      first = w?.findIndex((v) => v > 1) ?? -1;
    if (first >= 0 && !w[Math.floor((pos / D) * w.length)]) {
      pos = Math.max(0, (first * D) / w.length - 0.04);
    }
  }
  mark();
  // Only auto-play when starting to solo a stem, or if already playing. Exiting solo to master while paused stays paused.
  if (was || audioName !== "master") play();
}

const toggle = () => (running || starting ? stop() : play());

// Zoom & height controls
function clampView() {
  viewSpan = Math.min(D, Math.max(minSpan, viewSpan));
  if (viewSpan >= D * 0.999) {
    viewSpan = D;
    viewStart = 0;
  } else {
    viewStart = Math.max(0, Math.min(D - viewSpan, viewStart));
  }
}
const isZoomed = () => viewSpan < D * 0.999;
function zoomAt(factor, anchorRatio = 0.5) {
  const anchor = viewStart + anchorRatio * viewSpan;
  viewSpan /= factor;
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

function setRowHeight(h, keepScroll = false) {
  const prev = rowHeight;
  rowHeight = Math.round(Math.min(MAX_ROW_H, Math.max(MIN_ROW_H, h)));
  document.documentElement.style.setProperty("--rowh", rowHeight + "px");
  if (keepScroll && prev > 0) {
    const rowsEl = $("#rows");
    const center = (rowsEl.scrollTop + rowsEl.clientHeight * 0.5) * (rowHeight / prev);
    rowsEl.scrollTop = Math.max(0, center - rowsEl.clientHeight * 0.5);
  }
  scheduleDraw();
}
function setTrackHeight(id, h, singleOnly = false) {
  const clamped = Math.round(Math.min(MAX_CUSTOM_H, Math.max(MIN_ROW_H, h)));
  const focused = clamped >= 140;
  trackHeights.set(id, clamped);
  const row = $('[data-track="' + CSS.escape(id) + '"]');
  if (row) {
    row.style.setProperty("--h", clamped + "px");
    row.classList.toggle("focused", focused);
    const fbtn = row.querySelector(".focus-btn");
    if (fbtn) fbtn.innerHTML = I(focused ? "unfocus" : "focus", 12);
    const lane = row.querySelector(".lane");
    if (lane) {
      const existingBar = lane.querySelector(".expr-bar");
      const ch = channels.get(id);
      const wantBar = focused && mode === "notes" && !!ch?.source?.notes?.length;
      if (wantBar && !existingBar) lane.insertAdjacentHTML("beforeend", renderExprBar(id, ch));
      else if (!wantBar && existingBar) existingBar.remove();
    }
  }
  if (singleOnly) paintSingleTrack(id);
  else scheduleDraw();
}
function toggleTrackFocus(id) {
  const cur = trackHeights.get(id) ?? rowHeight;
  if (cur >= 140) {
    trackHeights.delete(id);
    refresh();
  } else {
    const targetH = Math.min(440, Math.max(250, Math.round(($("#rows").clientHeight || 500) * 0.6)));
    trackHeights.set(id, targetH);
    refresh();
    requestAnimationFrame(() => $('[data-track="' + CSS.escape(id) + '"]')?.scrollIntoView({ block: "center" }));
  }
}

// Automation open/close helpers
function autoBtnHtml(chId) {
  const ch = channels.get(chId);
  const ac = ch?._autos?.length || 0;
  if (!ac) return "";
  const openN = openAutoCountFor(chId);
  const cls = openN >= ac ? "on" : openN > 0 ? "partial" : "";
  const txt = openN > 0 && openN < ac ? openN + "/" + ac : String(ac);
  const title =
    openN >= ac
      ? "收起 " + label(chId) + " 全部自动化轨"
      : "展开 " + label(chId) + " 自动化轨（已展开 " + openN + "/" + ac + "）";
  return (
    '<button class="auto-btn ' +
    cls +
    '" data-autotoggle="' +
    escapeText(chId) +
    '" title="' +
    escapeText(title) +
    '">' +
    I("auto", 11) +
    txt +
    "</button>"
  );
}

function syncAutoToolbar() {
  const ab = $("#autoMode");
  if (ab && totalTimelineAutos > 0) {
    const openN = openAutoCount();
    const isAll = openN >= totalTimelineAutos;
    const isSmartOn = totalTimelineAutos > 16 && openN > 0;
    ab.classList.toggle("on", isAll || isSmartOn);
    ab.classList.toggle("partial", openN > 0 && !isAll && !isSmartOn);
    ab.setAttribute("aria-pressed", openN > 0);
    const countTxt = openN > 0 ? openN + "/" + totalTimelineAutos : String(totalTimelineAutos);
    ab.innerHTML = I("auto", 13) + "自动化<small>" + countTxt + "</small>";
    if (totalTimelineAutos <= 16) {
      ab.title =
        openN < totalTimelineAutos
          ? "展开全部 " + totalTimelineAutos + " 条自动化轨 (A)"
          : "收起全部自动化轨 (A)";
    } else {
      ab.title = openN === 0 ? "智能展开每轨首条自动化轨 (A)" : "收起全部自动化轨 (A)";
    }
  }
  const mBtn = $('#master [data-autotoggle="master"]');
  if (mBtn) {
    const mc = channels.get("master")?._autos?.length || 0;
    const mOpen = openAutoCountFor("master");
    mBtn.classList.toggle("on", mc > 0 && mOpen >= mc);
    mBtn.classList.toggle("partial", mOpen > 0 && mOpen < mc);
    mBtn.innerHTML = I("auto", 11) + (mOpen > 0 && mOpen < mc ? mOpen + "/" + mc : String(mc));
    mBtn.title =
      mOpen >= mc
        ? "收起 Master 全部自动化轨"
        : "展开 Master 自动化轨（已展开 " + mOpen + "/" + mc + "）";
  }
}

function syncAutoPinButtons() {
  for (const btn of all(".auto-pin[data-autopin]")) {
    const rec = autoRegistry.get(btn.dataset.autopin);
    if (!rec) continue;
    const open = isAutoLaneOpen(rec.chId, rec.auto.id);
    const compactLabel = btn.dataset.compact === "1";
    btn.classList.toggle("on", open);
    btn.title = open ? "点击收起时间轴自动化轨" : "在时间轴展开此自动化轨";
    btn.innerHTML = I("auto", 11) + (compactLabel ? (open ? "已展开" : "展开") : open ? "已在时间轴展开" : "在时间轴展开");
  }
  for (const btn of all("[data-autotoggle-all]")) {
    const cid = btn.dataset.autotoggleAll;
    const total = channels.get(cid)?._autos?.length || 0;
    const allOpen = total > 0 && openAutoCountFor(cid) >= total;
    btn.classList.toggle("on", allOpen);
    btn.innerHTML = I("auto", 11) + (allOpen ? "收起全部" : "展开全部");
  }
}

function toggleChannelAutos(chId) {
  const ch = channels.get(chId);
  if (!ch?._autos?.length) return;
  if (openAutoCountFor(chId) < ch._autos.length) {
    openAutoLanes.set(chId, new Set(ch._autos.map((a) => a.id)));
    const grpId = ch.source ? groupKeyFor(ch) : chId;
    if (folded.has(grpId)) folded.delete(grpId);
  } else {
    openAutoLanes.delete(chId);
  }
  refresh();
  syncAutoPinButtons();
}
function openSingleAutoByRid(rid) {
  const rec = autoRegistry.get(rid);
  if (!rec) return;
  const { chId, auto } = rec;
  const ch = channels.get(chId);
  let set = openAutoLanes.get(chId);
  if (!set) {
    set = new Set();
    openAutoLanes.set(chId, set);
  }
  if (set.has(auto.id)) set.delete(auto.id);
  else set.add(auto.id);
  if (!set.size) openAutoLanes.delete(chId);
  const grpId = ch?.source ? groupKeyFor(ch) : chId;
  if (folded.has(grpId)) folded.delete(grpId);
  refresh();
  syncAutoPinButtons();
  if (isAutoLaneOpen(chId, auto.id)) {
    requestAnimationFrame(() => $('[data-autorow="' + rid + '"]')?.scrollIntoView({ block: "nearest" }));
  }
}
function closeSingleAutoByRid(rid) {
  const rec = autoRegistry.get(rid);
  if (!rec) return;
  const set = openAutoLanes.get(rec.chId);
  if (!set) return;
  set.delete(rec.auto.id);
  if (!set.size) openAutoLanes.delete(rec.chId);
  refresh();
  syncAutoPinButtons();
}

// Row rendering
function renderAutoRows(chId, ownerTag = "") {
  const set = openAutoLanes.get(chId);
  if (!set?.size) return "";
  const ch = channels.get(chId);
  if (!ch?._autos?.length) return "";
  let out = "";
  for (const a of ch._autos) {
    if (!set.has(a.id)) continue;
    out +=
      '<div class="row auto-row" style="--c:' +
      color(chId) +
      ";--ac:" +
      a.color +
      '" data-autorow="' +
      a.rid +
      '"><div class="name"><i class="auto-dot"></i><div class="auto-meta"><span class="auto-label" title="' +
      escapeText((ownerTag ? ownerTag + " · " : "") + a.label) +
      '">' +
      (ownerTag ? '<em class="auto-owner">' + escapeText(ownerTag) + "</em>" : "") +
      escapeText(a.label) +
      '</span><small class="auto-range">' +
      escapeText(fmtAutoVal(a.min, a.unit) + " ~ " + fmtAutoVal(a.max, a.unit)) +
      '</small></div><button class="auto-close" data-autoclose="' +
      a.rid +
      '" aria-label="收起包络轨" title="收起此包络轨">' +
      I("close", 12) +
      '</button></div><div class="lane auto-lane"><canvas data-autoidx="' +
      a.rid +
      '"></canvas></div></div>';
  }
  return out;
}

function renderExprBar(n, t) {
  if (!t.source?.notes?.length) return "";
  const active = trackExprMode.get(n) || null;
  const pills = [];
  if (t._isDrumMode) pills.push('<span class="expr-legend">打击垫卷帘</span>');
  if (t._hasBend) pills.push('<span class="expr-legend"><i class="expr-swatch"></i>逐音符弯音</span>');
  if (t._modPitchBend || t._padCurves?.size) {
    pills.push('<span class="expr-legend"><i class="expr-swatch mod"></i>音色弯音</span>');
  }
  if (t._bendOverflow) {
    pills.push('<span class="expr-legend warn" title="存在超过 ±24 半音或超出 MIDI 音域的弯音点">▲ 超界弯音</span>');
  }
  const btns = [
    '<button data-exprtrack="' +
      escapeText(n) +
      '" data-exprmode="vel" class="' +
      (active === "vel" ? "on" : "") +
      '">力度</button>',
  ];
  if (t._hasPan) {
    btns.push(
      '<button data-exprtrack="' +
        escapeText(n) +
        '" data-exprmode="pan" class="' +
        (active === "pan" ? "on" : "") +
        '">声像</button>',
    );
  }
  for (const env of (t._noteEnvs || []).slice(0, 3)) {
    const k = "env:" + env.id;
    btns.push(
      '<button data-exprtrack="' +
        escapeText(n) +
        '" data-exprmode="' +
        escapeText(k) +
        '" class="' +
        (active === k ? "on" : "") +
        '">env: ' +
        escapeText(env.label) +
        "</button>",
    );
  }
  return (
    '<div class="expr-bar"><div class="expr-group">' +
    (pills.length ? pills.join("") : '<span class="expr-legend">钢琴卷帘</span>') +
    '</div><div class="expr-group">' +
    btns.join("") +
    "</div></div>"
  );
}

const tip = $("#tip");
function positionTip(x, y, rightBound = innerWidth - 10) {
  const estW = Math.min(420, Math.max(120, tip.textContent.length * 7.2 + 22));
  const tx = x + 14 + estW > rightBound ? Math.max(8, Math.min(x - estW - 14, rightBound - estW)) : x + 13;
  tip.style.left = Math.max(6, Math.min(innerWidth - estW - 8, tx)) + "px";
  tip.style.top = Math.max(4, y) + "px";
}

function clearTip(repaint = true) {
  if (hoverAuto) {
    const rid = hoverAuto.rid;
    hoverAuto = null;
    if (repaint) {
      const pc = $('canvas[data-autoidx="' + rid + '"]');
      if (pc) paintAutoCanvas(pc);
    }
  }
  tip.textContent = "";
}

function refresh() {
  clearTip(false);
  const open = !folded.size;
  $("#expand").innerHTML = I(open ? "fold" : "expand", 13) + (open ? "折叠" : "展开");
  for (const m of ["notes", "waves"]) $("#" + m).classList.toggle("on", mode === m);
  syncAutoToolbar();

  const q = filterQuery.trim().toLowerCase();
  let html = "";
  let matched = 0;

  if (hasOpenAutoLanes("master")) {
    const mAutos = channels.get("master")?._autos || [];
    const masterMatches =
      !q || "master".includes(q) || mAutos.some((a) => isAutoLaneOpen("master", a.id) && a.label.toLowerCase().includes(q));
    if (masterMatches) html += renderAutoRows("master", "MASTER");
  }

  for (const [id, ls] of groups) {
    const visibleLs = q ? ls.filter((n) => n.toLowerCase().includes(q) || id.toLowerCase().includes(q)) : ls;
    if (q && !visibleLs.length) continue;
    matched += visibleLs.length;
    const closed = !q && folded.has(id);
    const grpCh = channels.get(id);
    const grpExists = !!grpCh;
    const isNoOutGroup = id === NO_OUTPUT_GROUP;
    const grpAutoCount = id !== "master" && !isNoOutGroup ? grpCh?._autos?.length || 0 : 0;
    const grpAutoOpen = id !== "master" && !isNoOutGroup && hasOpenAutoLanes(id);
    if (names.length > 1 || grpAutoCount > 0 || isNoOutGroup) {
      const pickAttr = grpExists ? ' data-pick="' + escapeText(id) + '"' : "";
      const pickTip = isNoOutGroup
        ? "output: none（仅通过发送或侧链路由的轨道，双击折叠）"
        : grpExists
          ? escapeText(label(id)) + "（点击查看详情，双击折叠）"
          : escapeText(label(id)) + "（未包含在 --only 导出中，双击折叠）";
      html +=
        '<div class="row group ' +
        (closed ? "" : "open") +
        (isNoOutGroup ? " ghost-group" : "") +
        '" data-bus="' +
        escapeText(id) +
        '" style="--c:' +
        color(id) +
        (closed ? ";min-height:" + Math.max(54, visibleLs.length * 6) + "px" : "") +
        '"><div class="name"><button class="fold-btn" data-fold="' +
        escapeText(id) +
        '" aria-expanded="' +
        !closed +
        '" aria-label="折叠或展开 ' +
        escapeText(label(id)) +
        '" title="折叠 / 展开分组">' +
        I("right", 12) +
        '</button><button class="name-pick' +
        (grpExists ? "" : " dim") +
        '"' +
        pickAttr +
        ' data-dblfold="' +
        escapeText(id) +
        '" title="' +
        pickTip +
        '"><span><strong>' +
        escapeText(label(id)) +
        "</strong><small>" +
        visibleLs.length +
        " 轨</small></span></button>" +
        (grpAutoCount ? autoBtnHtml(id) : "") +
        (id !== "master" && !isNoOutGroup && playable(id)
          ? '<button class="solo" aria-label="独听 ' +
            escapeText(label(id)) +
            '" title="独听 ' +
            escapeText(label(id)) +
            '" data-solo="' +
            escapeText(id) +
            '">' +
            I("headphones", 13) +
            "</button>"
          : "") +
        '</div><div class="lane"><canvas data-name="' +
        escapeText(id) +
        '"></canvas></div></div>';
    }
    if (grpAutoOpen) html += renderAutoRows(id);
    if (closed) continue;
    for (const n of visibleLs) {
      const t = channels.get(n);
      if (!t) continue;
      const customH = trackHeights.get(n);
      const focused = (customH ?? rowHeight) >= 140;
      const ac = t._autos?.length || 0;
      const ao = hasOpenAutoLanes(n);
      const hasNotes = !!t.source?.notes?.length;
      const hasExpr = !!(t._hasBend || t._modPitchBend || t._padCurves?.size || t._noteEnvs?.length);
      const focusTip = hasNotes
        ? hasExpr
          ? "展开钢琴卷帘（含弯音/表现力，双击轨道）"
          : "展开钢琴卷帘（双击轨道）"
        : "放大波形细节（双击轨道）";
      html +=
        '<div class="row tr ' +
        (t.mute ? "muted " : "") +
        (focused ? "focused" : "") +
        '" style="--c:' +
        color(n) +
        (customH ? ";--h:" + customH + "px" : "") +
        '" data-track="' +
        escapeText(n) +
        '"><div class="name"><div class="name-row"><small class="tr-num">' +
        pad(names.indexOf(n) + 1) +
        '</small><i class="tr-bar"></i><button class="tr-pick" data-pick="' +
        escapeText(n) +
        '" data-dblfocus="' +
        escapeText(n) +
        '" title="' +
        escapeText(n) +
        "（" +
        (hasNotes ? "双击展开钢琴卷帘" : "双击放大波形") +
        '）"><span>' +
        escapeText(n) +
        "</span></button>" +
        (ac ? autoBtnHtml(n) : "") +
        '<button class="focus-btn ' +
        (hasExpr ? "has-expr" : "") +
        '" aria-label="' +
        escapeText(focusTip) +
        '" title="' +
        escapeText(focusTip) +
        '" data-focus="' +
        escapeText(n) +
        '">' +
        I(focused ? "unfocus" : "focus", 12) +
        "</button>" +
        (playable(n)
          ? '<button class="solo" aria-label="独听 ' +
            escapeText(n) +
            '" title="独听 ' +
            escapeText(n) +
            '" data-solo="' +
            escapeText(n) +
            '">' +
            I("headphones", 13) +
            "</button>"
          : '<small class="tr-mute">' + (t.mute ? "静音" : "—") + "</small>") +
        '</div></div><div class="lane"><canvas data-name="' +
        escapeText(n) +
        '"></canvas>' +
        (focused && mode === "notes" ? renderExprBar(n, t) : "") +
        '</div><div class="resize-handle" data-resize="' +
        escapeText(n) +
        '" title="拖拽调整此轨高度"></div></div>';
      if (ao) html += renderAutoRows(n);
    }
  }

  for (const bid of returnBuses) {
    if (q && !bid.toLowerCase().includes(q) && !"return".includes(q)) continue;
    matched++;
    const bCh = channels.get(bid);
    const bac = bCh?._autos?.length || 0;
    const bao = hasOpenAutoLanes(bid);
    const bTag = isSendsOnly(bCh) ? "SENDS ONLY" : "RETURN";
    html +=
      '<div class="row group open return-bus" data-bus="' +
      escapeText(bid) +
      '" style="--c:' +
      color(bid) +
      '"><div class="name"><span class="return-ico">' +
      I("bus", 13) +
      '</span><button class="name-pick" data-pick="' +
      escapeText(bid) +
      '" title="' +
      escapeText(bid) +
      '（点击查看详情）"><span><strong>' +
      escapeText(bid) +
      '</strong><small class="return-tag">' +
      bTag +
      "</small></span></button>" +
      (bac ? autoBtnHtml(bid) : "") +
      (playable(bid)
        ? '<button class="solo" aria-label="独听 ' +
          escapeText(bid) +
          '" title="独听 ' +
          escapeText(bid) +
          '" data-solo="' +
          escapeText(bid) +
          '">' +
          I("headphones", 13) +
          "</button>"
        : "") +
      '</div><div class="lane"><canvas data-name="' +
      escapeText(bid) +
      '"></canvas></div></div>';
    if (bao) html += renderAutoRows(bid);
  }

  if (q && !matched) html = '<div class="empty-msg">没有匹配 “' + escapeText(q) + '” 的轨道</div>';
  $("#rows").innerHTML = html;
  mark();
  draw();
}

function mark() {
  all("[data-track]").forEach((el) => el.classList.toggle("active", el.dataset.track === chosen));
  all("[data-bus]").forEach((el) => el.classList.toggle("active", el.dataset.bus === chosen));
  all("#bus button").forEach((el) => el.classList.toggle("on", el.dataset.pick === chosen));
  $("#master").classList.toggle("active", chosen === "master");
  all("[data-solo]").forEach((el) => el.classList.toggle("on", el.dataset.solo === audioName));
  const desc = audioName === "master" ? "总混" : "独听 · " + audioName;
  $("#ear").innerHTML = I("headphones", 13) + "<span>" + escapeText(desc) + "</span>";
  $("#ear").style.color = color(audioName);
  if ($("#listen")) {
    $("#listen").classList.toggle("on", audioName === chosen && chosen !== "master");
    $("#listen").innerHTML =
      I("headphones", 13) + (chosen === "master" ? "听总混" : audioName === chosen ? "回总混" : "独听");
  }
}

// Initial chrome setup
document.title = p.title;
$(".title").textContent = p.title;
$(".title").title = p.title;
$("#meter").textContent = num + "/" + den;
$(".search-ico").innerHTML = I("search", 12);
$("#filterClear").innerHTML = I("close", 11);
$("#toggleSide").innerHTML = I("sidebar", 14);
$("#stats").textContent = [
  names.length + " 轨",
  noteCount && noteCount + " 音符",
  clipCount && clipCount + " 片段",
  totalMacros && totalMacros + " 宏",
  totalTimelineAutos && totalTimelineAutos + " 自动化",
]
  .filter(Boolean)
  .join(" · ");

// Header telemetry badges (sub_mono_safe & PDC)
if (telemetry && $("#telBadges")) {
  const pills = [];
  if (telemetry.subMonoSafe === true) {
    pills.push('<span class="hdr-badge ok" title="低频单声道兼容良好 (Sub Mono Safe)">SUB✓</span>');
  } else if (telemetry.subMonoSafe === false) {
    pills.push('<span class="hdr-badge warn" title="低频存在立体声相位抵消风险">SUB!</span>');
  }
  if (telemetry.pdc?.samples > 0) {
    pills.push(
      '<span class="hdr-badge" title="总插件延迟补偿：' +
        telemetry.pdc.samples +
        ' samples">PDC ' +
        fixed(telemetry.pdc.ms, 1) +
        "ms</span>",
    );
  }
  $("#telBadges").innerHTML = pills.join("");
}

if (totalTimelineAutos > 0) {
  const ab = $("#autoMode");
  ab.hidden = false;
  ab.onclick = () => {
    const openN = openAutoCount();
    if (totalTimelineAutos <= 16) {
      if (openN < totalTimelineAutos) {
        for (const [cid, ch] of channels) {
          if (ch._autos?.length) {
            openAutoLanes.set(cid, new Set(ch._autos.map((a) => a.id)));
            const grpId = ch.source ? groupKeyFor(ch) : cid;
            if (folded.has(grpId)) folded.delete(grpId);
          }
        }
      } else {
        openAutoLanes.clear();
      }
    } else {
      if (openN === 0) {
        for (const [cid, ch] of channels) {
          if (ch._autos?.length) {
            openAutoLanes.set(cid, new Set([ch._autos[0].id]));
            const grpId = ch.source ? groupKeyFor(ch) : cid;
            if (folded.has(grpId)) folded.delete(grpId);
          }
        }
      } else {
        openAutoLanes.clear();
      }
    }
    refresh();
    syncAutoPinButtons();
  };
}

for (const [k, ico] of Object.entries({
  home: "home",
  play: "play",
  loop: "loop",
  prev: "left",
  next: "right",
  notes: "notes",
  waves: "waves",
})) {
  const el = $("#" + k);
  el.innerHTML = I(ico, k === "play" ? 16 : 14) + el.innerHTML;
}
$(".seg").hidden = !noteCount;
$("#expand").hidden = names.length < 2;

const masterAutosCount = channels.get("master")?._autos?.length || 0;
$("#master").innerHTML =
  '<div class="name"><button data-pick="master" class="name-pick">' +
  I("waves", 17) +
  "<span><strong>Master</strong><small>" +
  fixed(p.sampleRate / 1000, 1) +
  " kHz · " +
  fixed(D, 1) +
  " s</small></span></button>" +
  (masterAutosCount
    ? '<button class="auto-btn" data-autotoggle="master" title="展开/收起 Master 自动化（' +
      masterAutosCount +
      ' 条）">' +
      I("auto", 11) +
      masterAutosCount +
      "</button>"
    : "") +
  '</div><div class="lane minimap"><canvas data-name="master"></canvas><div id="viewport" class="full" title="拖拽平移，拉边缘缩放，双击还原全曲"><i class="handle l"></i><i class="handle r"></i></div><div id="mhead"></div></div>';

$("#bus").innerHTML += outputs
  .map((n) => {
    const ac = channels.get(n)?._autos?.length || 0;
    const lufs = audio.get(n)?.lufs;
    return (
      '<button data-pick="' +
      escapeText(n) +
      '">' +
      I(n === "master" ? "waves" : "bus", 13) +
      escapeText(label(n)) +
      (ac ? '<i class="bus-auto-dot" title="含 ' + ac + ' 条自动化"></i>' : "") +
      (Number.isFinite(lufs) ? " <small>" + fixed(lufs, 1) + " LUFS</small>" : "") +
      "</button>"
    );
  })
  .join("");
$("#bus").hidden = outputs.length === 1;

// Toolbar & sidebar events
$("#play").onclick = toggle;
$("#home").onclick = () => seek(loop && hasLoopRegion() ? loopStart : 0);
$("#loop").onclick = () => {
  const cur = position();
  loop = !loop;
  $("#loop").classList.toggle("on", loop);
  $("#loop").setAttribute("aria-pressed", String(loop));
  updateLoopBrace();
  if (running && ctx && activeBuf && activeMeta) {
    const [ls, le] = activeLoopBounds();
    const canNative = loop && coversLoopRegion(activeBuf, activeMeta, ls, le);
    if (source && activeIsNativeLoop && !loop) {
      // Disarm native loop cleanly without restarting audio!
      source.loop = false;
      activeIsNativeLoop = false;
      offset = cur;
      epoch = ctx.currentTime;
      lastLoopCycle = 0;
    } else if (source && canNative && !hasLoopRegion() && (activeMeta.offset || 0) === 0) {
      // Arm full-length native loop live without glitch!
      source.loop = true;
      source.loopStart = 0;
      source.loopEnd = Math.min(activeBuf.duration, D);
      activeIsNativeLoop = true;
      offset = cur;
      epoch = ctx.currentTime;
      lastLoopCycle = 0;
    } else {
      pos = loop && hasLoopRegion() && (cur < ls || cur >= le) ? ls : cur;
      play();
    }
  }
};
$("#loopBadge").onclick = clearLoopRegion;
$("#ear").onclick = () => (audioName === "master" ? info("master") : audition("master"));
$("#toggleSide").onclick = () => {
  sideOpen = !sideOpen;
  document.body.classList.toggle("side-closed", !sideOpen);
  $("#toggleSide").classList.toggle("on", sideOpen);
  $("#toggleSide").setAttribute("aria-pressed", String(sideOpen));
  requestAnimationFrame(draw);
};
$("#waveScale").onclick = () => {
  waveDbMode = !waveDbMode;
  $("#waveScale").classList.toggle("on", waveDbMode);
  $("#waveScale").setAttribute("aria-pressed", String(waveDbMode));
  $("#waveScale").textContent = waveDbMode ? "0dBFS" : "Norm";
  draw();
};
$("#zin").onclick = () => zoomAt(1.6, 0.5);
$("#zout").onclick = () => zoomAt(1 / 1.6, 0.5);
$("#zfit").onclick = resetZoom;
$("#follow").onclick = () => {
  followHead = !followHead;
  $("#follow").classList.toggle("on", followHead);
  $("#follow").setAttribute("aria-pressed", String(followHead));
};
$("#expand").onclick = () => {
  if (folded.size) folded.clear();
  else for (const id of groups.keys()) folded.add(id);
  refresh();
  $("#rows").scrollTop = 0;
};
for (const m of ["notes", "waves"]) {
  $("#" + m).onclick = () => {
    mode = m;
    refresh();
  };
}
$("#filter").addEventListener("input", (e) => {
  filterQuery = e.target.value;
  $("#filterClear").hidden = !filterQuery;
  refresh();
});
$("#filterClear").onclick = () => {
  filterQuery = "";
  $("#filter").value = "";
  $("#filterClear").hidden = true;
  refresh();
};
function nextTrack(step) {
  if (!allNames.length) return;
  const curIdx = allNames.indexOf(chosen);
  info(allNames[((curIdx < 0 ? 0 : curIdx) + step + allNames.length) % allNames.length]);
  if (innerWidth > 860) {
    ($('[data-track="' + CSS.escape(chosen) + '"]') || $('[data-bus="' + CSS.escape(chosen) + '"]'))?.scrollIntoView({
      block: "nearest",
    });
  }
}
$("#prev").onclick = () => nextTrack(-1);
$("#next").onclick = () => nextTrack(1);

// Resizable track header column (--label)
let colDrag = null;
$("#colSplit")?.addEventListener("pointerdown", (e) => {
  if (e.button !== 0) return;
  e.stopPropagation();
  const curW = $("#scale .name").getBoundingClientRect().width;
  e.target.setPointerCapture(e.pointerId);
  colDrag = { x0: e.clientX, w0: curW };
});
$("#colSplit")?.addEventListener("pointermove", (e) => {
  if (!colDrag) return;
  e.stopPropagation();
  const nextW = Math.round(Math.max(168, Math.min(420, colDrag.w0 + (e.clientX - colDrag.x0))));
  document.documentElement.style.setProperty("--label", nextW + "px");
  scheduleDraw();
});
$("#colSplit")?.addEventListener("pointerup", () => (colDrag = null));
$("#colSplit")?.addEventListener("pointercancel", () => (colDrag = null));

// Global keyboard shortcuts
document.addEventListener("keydown", (e) => {
  if (e.altKey || e.ctrlKey || e.metaKey) return;
  if (e.target.tagName === "INPUT" || e.target.tagName === "SELECT" || e.target.tagName === "TEXTAREA") {
    if (e.key === "Escape") {
      e.target.blur();
      if (filterQuery) $("#filterClear").click();
    }
    return;
  }
  if (e.key === "/") {
    e.preventDefault();
    $("#filter").focus();
    return;
  }
  if (e.code === "Space") {
    e.preventDefault();
    if (!e.repeat) toggle();
  }
  if (e.key === "Escape") {
    if (audioName !== "master") audition("master");
    else if (filterQuery) $("#filterClear").click();
    else if (hasLoopRegion()) clearLoopRegion();
  }
  if (e.code === "Home") {
    e.preventDefault();
    seek(loop && hasLoopRegion() ? loopStart : 0);
  }
  if (e.code === "KeyL" && !e.repeat) $("#loop").click();
  if (e.code === "KeyF" && !e.repeat) $("#follow").click();
  if (e.code === "KeyI" && !e.repeat) $("#toggleSide").click();
  if (e.code === "KeyA" && !e.repeat && !$("#autoMode").hidden) $("#autoMode").click();
  if (e.code === "KeyS" && !e.repeat && chosen && playable(chosen)) audition(chosen);
  if (e.code === "KeyW" && !e.repeat && noteCount) {
    mode = "waves";
    refresh();
  }
  if (e.code === "KeyN" && !e.repeat && noteCount) {
    mode = "notes";
    refresh();
  }
  if (e.code === "KeyZ" && !e.repeat && names.includes(chosen)) toggleTrackFocus(chosen);
  if (e.key === "=" || e.key === "+") {
    e.preventDefault();
    zoomAt(1.5, 0.5);
  }
  if (e.key === "-") {
    e.preventDefault();
    zoomAt(1 / 1.5, 0.5);
  }
  if (e.key === "0") {
    e.preventDefault();
    resetZoom();
  }
  if (e.key === "]") {
    e.preventDefault();
    setRowHeight(rowHeight * 1.25, true);
  }
  if (e.key === "[") {
    e.preventDefault();
    setRowHeight(rowHeight / 1.25, true);
  }
  if (e.key === "ArrowUp") {
    e.preventDefault();
    nextTrack(-1);
  }
  if (e.key === "ArrowDown") {
    e.preventDefault();
    nextTrack(1);
  }
  if (e.key === "ArrowLeft" || e.key === "ArrowRight") {
    e.preventDefault();
    const stepBeats = e.shiftKey ? barSize : 4 / den;
    seek(seconds(Math.max(0, musical(position()).beat + (e.key === "ArrowLeft" ? -1 : 1) * stepBeats)));
  }
});

// Delegated clicks
document.addEventListener("click", (e) => {
  const autoToggleEl = e.target.closest("[data-autotoggle]");
  if (autoToggleEl) {
    e.stopPropagation();
    const cid = autoToggleEl.dataset.autotoggle;
    if (cid !== chosen && hasChannel(cid)) info(cid);
    toggleChannelAutos(cid);
    return;
  }
  const el = e.target.closest("button");
  if (!el) return;
  const {
    fold: i,
    pick: n,
    solo: s,
    focus: fc,
    tab: t,
    b,
    seeksec,
    allnotes,
    autoclose,
    autopin,
    autotoggleAll,
    jumpfx,
    jumppad,
    exprtrack,
    exprmode,
  } = el.dataset;
  if (autotoggleAll) {
    e.stopPropagation();
    toggleChannelAutos(autotoggleAll);
    return;
  }
  if (jumpfx != null) {
    e.stopPropagation();
    tab = "fx";
    details();
    requestAnimationFrame(() => {
      const card = $("#fx-card-" + jumpfx);
      if (card) {
        card.scrollIntoView({ block: "nearest", behavior: "smooth" });
        card.classList.remove("flash");
        void card.offsetWidth;
        card.classList.add("flash");
      }
    });
    return;
  }
  if (jumppad != null) {
    e.stopPropagation();
    const det = $("#pad-detail-" + jumppad);
    if (det) {
      det.open = true;
      det.scrollIntoView({ block: "nearest", behavior: "smooth" });
    }
    return;
  }
  if (autoclose) {
    e.stopPropagation();
    closeSingleAutoByRid(autoclose);
    return;
  }
  if (autopin) {
    e.stopPropagation();
    openSingleAutoByRid(autopin);
    return;
  }
  if (exprtrack && exprmode) {
    e.stopPropagation();
    const cur = trackExprMode.get(exprtrack) || null;
    if (cur === exprmode) trackExprMode.delete(exprtrack);
    else trackExprMode.set(exprtrack, exprmode);
    refresh();
    return;
  }
  if (i) {
    const top = el.getBoundingClientRect().top;
    if (folded.has(i)) folded.delete(i);
    else folded.add(i);
    refresh();
    const anchor = $('[data-fold="' + CSS.escape(i) + '"]');
    if (anchor) {
      const dy = anchor.getBoundingClientRect().top - top;
      if (innerWidth > 860) $("#rows").scrollTop += dy;
      else window.scrollBy(0, dy);
    }
  }
  if (n && hasChannel(n)) info(n);
  if (fc) {
    if (fc !== chosen && hasChannel(fc)) info(fc);
    toggleTrackFocus(fc);
  }
  if (s) {
    if (s !== chosen && hasChannel(s)) info(s);
    audition(s);
  }
  if (t) {
    tab = t;
    details();
  }
  if (seeksec != null) {
    const tSec = Math.max(0, Math.min(D - 0.001, +seeksec));
    if (isZoomed() && (tSec < viewStart || tSec > viewStart + viewSpan)) {
      viewStart = tSec - viewSpan * 0.25;
      clampView();
      renderViewport();
    }
    seek(tSec);
  }
  if (b != null) {
    const tSec = seconds(+b);
    if (isZoomed() && (tSec < viewStart || tSec > viewStart + viewSpan)) {
      viewStart = tSec - viewSpan * 0.25;
      clampView();
      renderViewport();
    }
    seek(tSec);
  }
  if (allnotes) {
    showAllNotes = true;
    details();
  }
});

// Ruler section dblclick (zoom or Shift+dblclick loop section) & Loop Brace interaction
$(".marks").addEventListener("dblclick", (e) => {
  const sec = e.target.closest("span[data-sa]");
  if (!sec) return;
  e.stopPropagation();
  const a = +sec.dataset.sa,
    b = +sec.dataset.sb;
  if (e.shiftKey) {
    setLoopRegion(a, b, true);
    zoomToRange(a, b, 0.05);
    seek(a);
  } else {
    zoomToRange(a, b, 0.03);
    seek(a);
  }
});
$("#loopBrace").addEventListener("dblclick", (e) => {
  e.stopPropagation();
  clearLoopRegion();
});

let braceDrag = null;
$(".ruler").addEventListener("pointerdown", (e) => {
  if (e.button !== 0) return;
  const rRect = $(".ruler").getBoundingClientRect();
  const handle = e.target.closest("#loopBrace .lhandle");
  const braceEl = e.target.closest("#loopBrace");
  if (handle) {
    e.stopPropagation();
    $(".ruler").setPointerCapture(e.pointerId);
    braceDrag = {
      kind: handle.classList.contains("l") ? "left" : "right",
      rect: rRect,
      start0: loopStart,
      end0: loopEnd,
    };
    return;
  }
  if (braceEl) {
    e.stopPropagation();
    $(".ruler").setPointerCapture(e.pointerId);
    const t0 = viewStart + ((e.clientX - rRect.left) / (rRect.width || 1)) * viewSpan;
    braceDrag = { kind: "move", rect: rRect, t0, start0: loopStart, end0: loopEnd };
    return;
  }
  if (e.shiftKey) {
    e.stopPropagation();
    $(".ruler").setPointerCapture(e.pointerId);
    const rawT = viewStart + ((e.clientX - rRect.left) / (rRect.width || 1)) * viewSpan;
    const anchor = snapTimeToBar(rawT, e.altKey);
    braceDrag = { kind: "create", rect: rRect, anchor };
  }
});
$(".ruler").addEventListener("pointermove", (e) => {
  if (!braceDrag) return;
  e.stopPropagation();
  const rawT = Math.max(0, Math.min(D, viewStart + ((e.clientX - braceDrag.rect.left) / (braceDrag.rect.width || 1)) * viewSpan));
  const snapped = snapTimeToBar(rawT, e.altKey);
  const minLoop = Math.min(D, Math.max(0.15, seconds(4 / den)));
  if (braceDrag.kind === "create") {
    const a = Math.min(braceDrag.anchor, snapped);
    const b = Math.max(braceDrag.anchor, snapped);
    if (b - a >= minLoop) {
      loopStart = a;
      loopEnd = b;
      if (!loop) {
        loop = true;
        $("#loop").classList.add("on");
        $("#loop").setAttribute("aria-pressed", "true");
      }
      paintMaster();
      renderViewport();
    }
  } else if (braceDrag.kind === "left") {
    loopStart = Math.max(0, Math.min(braceDrag.end0 - minLoop, snapped));
    paintMaster();
    renderViewport();
  } else if (braceDrag.kind === "right") {
    loopEnd = Math.min(D, Math.max(braceDrag.start0 + minLoop, snapped));
    paintMaster();
    renderViewport();
  } else if (braceDrag.kind === "move") {
    const span = braceDrag.end0 - braceDrag.start0;
    const dt = rawT - braceDrag.t0;
    const nextStart = snapTimeToBar(Math.max(0, Math.min(D - span, braceDrag.start0 + dt)), e.altKey);
    loopStart = Math.max(0, Math.min(D - span, nextStart));
    loopEnd = Math.min(D, loopStart + span);
    paintMaster();
    renderViewport();
  }
});
function finishBraceDrag() {
  if (!braceDrag) return;
  braceDrag = null;
  if ((running || starting) && loop && hasLoopRegion()) {
    const cur = position();
    pos = cur < loopStart || cur >= loopEnd ? loopStart : cur;
    play();
  }
}
$(".ruler").addEventListener("pointerup", finishBraceDrag);
$(".ruler").addEventListener("pointercancel", finishBraceDrag);

$("#rows").addEventListener("dblclick", (e) => {
  const focusBtn = e.target.closest("[data-dblfocus]");
  if (focusBtn) {
    toggleTrackFocus(focusBtn.dataset.dblfocus);
    return;
  }
  const foldBtn = e.target.closest("[data-dblfold]");
  if (foldBtn) {
    const bid = foldBtn.dataset.dblfold;
    if (folded.has(bid)) folded.delete(bid);
    else folded.add(bid);
    refresh();
    return;
  }
  const lane = e.target.closest(".tr > .lane");
  if (lane && !e.target.closest(".expr-bar")) {
    const tr = lane.closest(".tr");
    if (tr?.dataset.track) toggleTrackFocus(tr.dataset.track);
  }
});
$("#rows").addEventListener("scroll", () => {
  clearTip();
  scheduleVisibleRows();
});

let rowResize = null;
$("#rows").addEventListener("pointerdown", (e) => {
  const handle = e.target.closest(".resize-handle");
  if (!handle || e.button !== 0) return;
  e.stopPropagation();
  const id = handle.dataset.resize;
  handle.setPointerCapture(e.pointerId);
  rowResize = { id, y0: e.clientY, h0: handle.closest(".tr").getBoundingClientRect().height };
});
$("#rows").addEventListener("pointermove", (e) => {
  if (!rowResize) return;
  e.stopPropagation();
  setTrackHeight(rowResize.id, rowResize.h0 + (e.clientY - rowResize.y0), true);
});
$("#rows").addEventListener("pointerup", () => {
  if (rowResize) {
    rowResize = null;
    scheduleDraw();
  }
});
$("#rows").addEventListener("pointercancel", () => (rowResize = null));

// Wheel zoom/pan
$("#timeline").addEventListener(
  "wheel",
  (e) => {
    const laneEl = e.target.closest(".lane, .ruler");
    if ((e.altKey || ((e.ctrlKey || e.metaKey) && e.shiftKey)) && e.target.closest("#rows")) {
      e.preventDefault();
      setRowHeight(rowHeight * Math.pow(1.0028, -e.deltaY), true);
      return;
    }
    if (!laneEl) return;
    const rect = laneEl.getBoundingClientRect();
    const ratio = Math.min(1, Math.max(0, (e.clientX - rect.left) / (rect.width || 1)));
    if (e.ctrlKey || e.metaKey) {
      e.preventDefault();
      zoomAt(Math.pow(1.0028, -e.deltaY), laneEl.classList.contains("minimap") ? 0.5 : ratio);
    } else if (e.shiftKey || Math.abs(e.deltaX) > Math.abs(e.deltaY)) {
      if (!isZoomed()) return;
      e.preventDefault();
      const deltaPx = Math.abs(e.deltaX) > Math.abs(e.deltaY) ? e.deltaX : e.deltaY;
      panBy((deltaPx / (rect.width || 1)) * viewSpan * 0.9);
    }
  },
  { passive: false },
);

// Master minimap viewport drag & throttled scrub
let vpDrag = null;
$("#master").addEventListener("dblclick", (e) => {
  if (e.target.closest(".minimap")) resetZoom();
});
$("#master").addEventListener("pointerdown", (e) => {
  const mini = e.target.closest(".minimap");
  if (!mini || e.button !== 0) return;
  const rect = mini.getBoundingClientRect();
  const handle = e.target.closest(".handle");
  const vpEl = e.target.closest("#viewport");
  if (handle) {
    e.stopPropagation();
    mini.setPointerCapture(e.pointerId);
    vpDrag = { kind: handle.classList.contains("l") ? "left" : "right", x0: e.clientX, w: rect.width, start0: viewStart, span0: viewSpan };
    return;
  }
  if (vpEl && isZoomed()) {
    e.stopPropagation();
    mini.setPointerCapture(e.pointerId);
    vpDrag = { kind: "move", x0: e.clientX, w: rect.width, start0: viewStart, span0: viewSpan };
    return;
  }
  const t = Math.min(D, Math.max(0, ((e.clientX - rect.left) / rect.width) * D));
  if (isZoomed()) {
    viewStart = t - viewSpan / 2;
    clampView();
    renderViewport();
  }
  if (chosen !== "master") info("master");
  const wasPlaying = running || starting;
  if (wasPlaying) stop();
  seek(t, true);
  mini.setPointerCapture(e.pointerId);
  vpDrag = { kind: "seek", rect, wasPlaying, lastT: t };
});
$("#master").addEventListener("pointermove", (e) => {
  const mini = e.target.closest(".minimap");
  if (!vpDrag) {
    if (mini) {
      const rect = mini.getBoundingClientRect();
      const t = Math.min(D, Math.max(0, ((e.clientX - rect.left) / (rect.width || 1)) * D));
      const b = musical(t).beat;
      const barNum = Math.floor((b * den) / (4 * num)) + 1;
      const bm = barMetricsFor(barNum);
      const lufsStr = bm && Number.isFinite(bm.lufs) ? " · " + bm.lufs.toFixed(1) + " LUFS" : "";
      tip.textContent = "Master · " + bar(b) + " / " + clock(t) + lufsStr;
      positionTip(e.clientX, e.clientY + 18);
    } else {
      tip.textContent = "";
    }
    return;
  }
  if (vpDrag.kind === "seek") {
    const t = Math.min(D, Math.max(0, ((e.clientX - vpDrag.rect.left) / vpDrag.rect.width) * D));
    vpDrag.lastT = t;
    seek(t, true);
    return;
  }
  const dt = ((e.clientX - vpDrag.x0) / (vpDrag.w || 1)) * D;
  if (vpDrag.kind === "move") {
    viewStart = vpDrag.start0 + dt;
  } else if (vpDrag.kind === "left") {
    const end0 = vpDrag.start0 + vpDrag.span0;
    viewStart = Math.max(0, Math.min(end0 - minSpan, vpDrag.start0 + dt));
    viewSpan = end0 - viewStart;
  } else {
    viewSpan = Math.min(D, Math.max(vpDrag.start0 + minSpan, vpDrag.start0 + vpDrag.span0 + dt)) - vpDrag.start0;
  }
  clampView();
  renderViewport();
});
$("#master").addEventListener("pointerleave", () => {
  if (!vpDrag) tip.textContent = "";
});
function finishVpDrag() {
  if (!vpDrag) return;
  const d = vpDrag;
  vpDrag = null;
  if (d.kind === "seek" && d.wasPlaying) {
    pos = Math.min(D - 0.001, Math.max(0, d.lastT));
    play();
  }
}
$("#master").addEventListener("pointerup", finishVpDrag);
$("#master").addEventListener("pointercancel", finishVpDrag);

// Zoomed timeline seek (throttled scrub), pan, and hover tooltip
let panDrag = null;
let scrubDrag = null;
function target(e) {
  if (e.target.closest(".expr-bar")) return null;
  const el = e.target.closest("#zoomed .lane, #zoomed .ruler");
  if (!el) return null;
  const { left, top, width, height } = el.getBoundingClientRect();
  const canvas = el.querySelector("canvas");
  const autoRid = canvas?.dataset.autoidx || null;
  const autoRec = autoRid ? autoRegistry.get(autoRid) : null;
  const grpEl = el.closest(".group");
  const isGroup = !!grpEl;
  let n = canvas?.dataset.name || autoRec?.chId || null;
  if (isGroup && !grpEl.classList.contains("return-bus") && folded.has(n) && groups.has(n)) {
    const ls = groups.get(n);
    n = ls[Math.max(0, Math.min(ls.length - 1, Math.floor(((e.clientY - top - 3) / (height - 6)) * ls.length)))];
  }
  const time = Math.min(D, Math.max(0, viewStart + ((e.clientX - left) / (width || 1)) * viewSpan));
  return { n, time, autoRid, canvas, isGroup, isRuler: el.classList.contains("ruler"), localY: e.clientY - top, laneH: height, rect: { left, width } };
}

$("#zoomed").addEventListener("pointerdown", (e) => {
  if (braceDrag) return;
  const z = target(e);
  if (!z) return;
  if (e.button === 1 || (e.button === 0 && e.altKey)) {
    if (!isZoomed()) return;
    e.preventDefault();
    e.target.setPointerCapture(e.pointerId);
    panDrag = { x0: e.clientX, w: z.rect.width, start0: viewStart };
    return;
  }
  if (e.button !== 0) return;
  e.target.setPointerCapture(e.pointerId);
  if (z.n && z.n !== chosen && hasChannel(z.n)) info(z.n);
  const wasPlaying = running || starting;
  if (wasPlaying) stop();
  seek(z.time, true);
  scrubDrag = { wasPlaying, lastT: z.time };
});

$("#zoomed").addEventListener("pointermove", (e) => {
  if (braceDrag) return;
  if (panDrag) {
    viewStart = panDrag.start0 - ((e.clientX - panDrag.x0) / (panDrag.w || 1)) * viewSpan;
    clampView();
    renderViewport();
    return;
  }
  const z = target(e);
  if (!z) {
    if (hoverAuto) {
      const pc = $('canvas[data-autoidx="' + hoverAuto.rid + '"]');
      hoverAuto = null;
      if (pc) paintAutoCanvas(pc);
    }
    tip.textContent = "";
    return;
  }
  const { n, time, autoRid, canvas, isGroup, isRuler, localY, laneH } = z,
    b = musical(time).beat;
  if (scrubDrag && e.target.hasPointerCapture(e.pointerId)) {
    scrubDrag.lastT = time;
    seek(time, true);
  }
  const prevRid = hoverAuto?.rid || null;
  if (autoRid) {
    hoverAuto = { rid: autoRid, time };
    if (prevRid && prevRid !== autoRid) {
      const pc = $('canvas[data-autoidx="' + prevRid + '"]');
      if (pc) paintAutoCanvas(pc);
    }
    if (canvas) paintAutoCanvas(canvas);
    const rec = autoRegistry.get(autoRid);
    const valStr = rec ? " · " + rec.auto.label + " " + fmtAutoVal(rec.auto.evalAt(b, time), rec.auto.unit) : "";
    tip.textContent = (rec ? label(rec.chId) : "") + " · " + bar(b) + " / " + clock(time) + valStr;
    positionTip(e.clientX, e.clientY - 38, z.rect.left + z.rect.width - 80);
    return;
  } else if (prevRid) {
    hoverAuto = null;
    const pc = $('canvas[data-autoidx="' + prevRid + '"]');
    if (pc) paintAutoCanvas(pc);
  }
  const ch = channels.get(n);
  let note = null;
  let extraNotes = 0;
  if (ch?.source?.notes?.length) {
    const ns = ch.source.notes;
    const idx = lowerBoundNotes(ns, b - (ch._maxDur || 4));
    const hits = [];
    for (let k = idx; k < ns.length && ns[k].beat <= b; k++) {
      if (b >= ns[k].beat && b < ns[k].beat + ns[k].duration_beats) hits.push(ns[k]);
    }
    if (hits.length) {
      const inPianoRoll = !isGroup && mode === "notes" && laneH >= 110;
      if (inPianoRoll) {
        const lay = pianoRollLayout(ch, laneH, n);
        if (localY >= lay.prTop && localY <= lay.prH) {
          let best = null,
            bestDist = Infinity;
          for (const hNote of hits) {
            const ny = lay.keyY(hNote.key) + lay.rowH * 0.5;
            const d = Math.abs(localY - ny) / Math.max(1, lay.rowH);
            if (d < bestDist) {
              bestDist = d;
              best = hNote;
            }
          }
          note = bestDist <= 1.2 ? best : null;
        }
      } else {
        note = hits[0];
        extraNotes = hits.length - 1;
      }
    }
  }
  const padMeta = note ? ch?._keyMap?.get(note.key) : null;
  const modBend = note ? (padMeta?.pitchBend || ch?._modPitchBend || null) : null;
  const bendTxt = note?.bend
    ? " · bend " + bendSummary(note.bend)
    : modBend
      ? " · 音色弯音 " + bendSummary(modBend)
      : "";
  const noteName = note ? (padMeta ? padMeta.name : pitch(note.key)) : "";
  const noteTxt = note ? " · " + noteName + (extraNotes > 0 ? " +" + extraNotes : "") + bendTxt : "";
  let rulerExtra = "";
  if (isRuler) {
    const barNum = Math.floor((b * den) / (4 * num)) + 1;
    const bm = barMetricsFor(barNum);
    if (bm && Number.isFinite(bm.lufs)) {
      rulerExtra = " · Bar " + barNum + " " + bm.lufs.toFixed(1) + " LUFS / " + fixed(bm.tp, 1) + " dBTP";
    }
  }
  tip.textContent = (n ? label(n) + " · " : "") + bar(b) + " / " + clock(time) + noteTxt + rulerExtra;
  positionTip(e.clientX, e.clientY - 38);
});
function finishZoomDrag() {
  panDrag = null;
  if (scrubDrag) {
    const s = scrubDrag;
    scrubDrag = null;
    if (s.wasPlaying) {
      pos = Math.min(D - 0.001, Math.max(0, s.lastT));
      play();
    }
  }
}
$("#zoomed").addEventListener("pointerup", finishZoomDrag);
$("#zoomed").addEventListener("pointercancel", finishZoomDrag);
$("#zoomed").onpointerleave = () => {
  if (hoverAuto) {
    const pc = $('canvas[data-autoidx="' + hoverAuto.rid + '"]');
    hoverAuto = null;
    if (pc) paintAutoCanvas(pc);
  }
  tip.textContent = "";
};

function syncHeads(t) {
  $("#timeline").style.setProperty("--mpos", (100 * t) / D + "%");
  const head = $("#head");
  const rel = (t - viewStart) / viewSpan;
  if (rel < 0 || rel > 1) {
    head.classList.add("off");
  } else {
    head.classList.remove("off");
    $("#timeline").style.setProperty("--pos", rel * 100 + "%");
  }
}

function updateClockReadout(t) {
  const { beat, bpm } = musical(t);
  $("time").textContent = clock(t);
  $("#beat").textContent = bar(beat) + " / " + p.bars;
  $("#bpm").textContent = +bpm.toFixed(1);
}

function updateLiveMeters() {
  const pkLEl = $("#pkL"),
    pkREl = $("#pkR"),
    holdLEl = $("#pkHoldL"),
    holdREl = $("#pkHoldR"),
    pkDbEl = $("#pkDb"),
    corrDot = $("#corrDot"),
    corrVal = $("#corrVal");
  if (!pkLEl || !pkREl) return;

  let pkL = 0,
    pkR = 0,
    corr = telemetry?.correlation ?? 1;
  if (running && analyserL && analyserR && meterBufL && meterBufR) {
    analyserL.getFloatTimeDomainData(meterBufL);
    analyserR.getFloatTimeDomainData(meterBufR);
    let sumLR = 0,
      sumLL = 0,
      sumRR = 0;
    for (let i = 0; i < meterBufL.length; i++) {
      const l = meterBufL[i],
        r = meterBufR[i];
      const al = Math.abs(l),
        ar = Math.abs(r);
      if (al > pkL) pkL = al;
      if (ar > pkR) pkR = ar;
      sumLR += l * r;
      sumLL += l * l;
      sumRR += r * r;
    }
    const denom = Math.sqrt(sumLL * sumRR);
    if (denom > 1e-8) {
      corr = Math.max(-1, Math.min(1, sumLR / denom));
      smoothCorr = smoothCorr * 0.72 + corr * 0.28;
    }
  } else {
    smoothCorr = smoothCorr * 0.85 + (telemetry?.correlation ?? 1) * 0.15;
  }

  const linToPct = (lin) => (lin <= 1e-4 ? 0 : Math.max(0, Math.min(100, ((20 * Math.log10(lin) + 60) / 60) * 100)));
  const pL = linToPct(pkL),
    pR = linToPct(pkR);
  if (pL >= holdL) {
    holdL = pL;
    holdDecayL = 24;
  } else if (holdDecayL > 0) holdDecayL--;
  else holdL = Math.max(0, holdL - 1.5);

  if (pR >= holdR) {
    holdR = pR;
    holdDecayR = 24;
  } else if (holdDecayR > 0) holdDecayR--;
  else holdR = Math.max(0, holdR - 1.5);

  pkLEl.style.width = pL.toFixed(1) + "%";
  pkREl.style.width = pR.toFixed(1) + "%";
  pkLEl.classList.toggle("hot", pkL > 0.89);
  pkREl.classList.toggle("hot", pkR > 0.89);
  if (holdLEl) holdLEl.style.left = holdL.toFixed(1) + "%";
  if (holdREl) holdREl.style.left = holdR.toFixed(1) + "%";

  const maxPk = Math.max(pkL, pkR);
  if (pkDbEl) {
    if (running && maxPk > 1e-4) {
      const db = 20 * Math.log10(maxPk);
      pkDbEl.textContent = (db > -0.05 ? "0.0" : db.toFixed(1)) + "dB";
      pkDbEl.classList.toggle("hot", db > -0.5);
    } else if (!running) {
      const mixPk = audio.get(audioName)?.peak;
      pkDbEl.textContent = Number.isFinite(mixPk) ? mixPk.toFixed(1) + "dB" : "-∞";
      pkDbEl.classList.toggle("hot", Number.isFinite(mixPk) && mixPk > -1.0);
    }
  }
  if (corrDot && corrVal) {
    const c = Math.max(-1, Math.min(1, smoothCorr));
    corrDot.style.left = ((c + 1) * 50).toFixed(1) + "%";
    corrDot.classList.toggle("hot", c < 0);
    corrDot.classList.toggle("warn", c >= 0 && c < 0.3);
    corrVal.textContent = (c >= 0 ? "+" : "") + c.toFixed(2);
  }
}

function tick() {
  if (running && ctx) {
    const rawT = offset + ctx.currentTime - epoch;
    if (!loop && rawT >= D) {
      stop();
      pos = 0;
      offset = 0;
      if (ctx) epoch = ctx.currentTime;
    } else if (loop) {
      const [ls, le] = activeLoopBounds();
      const span = Math.max(0.05, le - ls);
      const cycle = Math.max(0, Math.floor((rawT - ls) / span));
      if (cycle !== lastLoopCycle) {
        lastLoopCycle = cycle;
        const meta = activeMeta || audio.get(audioName);
        const curSeq = seq;
        const curName = audioName;
        if (meta && !activeIsNativeLoop) {
          const pbuf = decoded.get(curName);
          if (pbuf) {
            pbuf.then((buf) => {
              if (running && loop && curSeq === seq && curName === audioName) {
                const curPos = ls + (((offset + ctx.currentTime - epoch - ls) % span) + span) % span;
                startBufferAt(buf, meta, curPos, curSeq, curName);
              }
            });
          }
        }
      }
    }
  }
  const t = position();
  if (tick.last !== t) {
    updateClockReadout(t);
    if (running && followHead && isZoomed()) {
      const viewEnd = viewStart + viewSpan;
      if (t > viewEnd - viewSpan * 0.08 || t < viewStart) {
        viewStart = t - viewSpan * 0.12;
        clampView();
        renderViewport();
      }
    }
    syncHeads(t);
    tick.last = t;
  }
  updateLiveMeters();
  requestAnimationFrame(tick);
}

setRowHeight(rowHeight);
info(chosen);
refresh();
tick();
new ResizeObserver(draw).observe($("#rows"));
window.addEventListener("resize", () => {
  clearTip();
  if (innerWidth > 860 && window.scrollY) window.scrollTo(0, 0);
  draw();
});
