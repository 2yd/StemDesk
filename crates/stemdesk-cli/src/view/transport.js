let ctx,
  source,
  gain,
  offset = 0,
  epoch = 0,
  pos = 0,
  seq = 0,
  loop = false,
  running = false;

// Lazy script-based audio loader (works offline via file:// without CORS or server).
const pendingScripts = new Map();
window.__sdAudio = function (index, _mime, b64) {
  const resolve = pendingScripts.get(index);
  if (resolve) {
    pendingScripts.delete(index);
    resolve(b64);
  }
};

function fetchBase64(meta) {
  const inline = $("#audio-" + meta.index);
  if (inline) return Promise.resolve(inline.textContent);
  if (!meta.src) return Promise.reject(new Error("Missing audio payload"));
  return new Promise((resolve, reject) => {
    const s = document.createElement("script");
    pendingScripts.set(meta.index, (b64) => {
      s.remove();
      resolve(b64);
    });
    s.src = meta.src;
    s.onerror = () => {
      pendingScripts.delete(meta.index);
      s.remove();
      reject(new Error("Failed to load " + meta.src));
    };
    document.head.appendChild(s);
  });
}

// Retain the master and at most one audition buffer between switches.
const decoded = new Map();
function decode(n) {
  if (!decoded.has(n)) {
    for (const id of decoded.keys()) if (id !== "master") decoded.delete(id);
    const meta = audio.get(n);
    decoded.set(
      n,
      fetchBase64(meta).then((text) => {
        const raw = atob(text),
          bytes = new Uint8Array(raw.length);
        for (let i = 0; i < bytes.length; i++) bytes[i] = raw.charCodeAt(i);
        return ctx.decodeAudioData(bytes.buffer);
      }),
    );
  }
  return decoded.get(n);
}

function position() {
  if (!running || !ctx) return pos;
  const t = offset + ctx.currentTime - epoch;
  return Math.max(0, loop ? t % D : Math.min(D, t));
}

function stopSource() {
  if (source) {
    source.onended = null;
    try {
      gain.gain.cancelScheduledValues(ctx.currentTime);
      gain.gain.setTargetAtTime(0, ctx.currentTime, 0.002);
      source.stop(ctx.currentTime + 0.013);
    } catch (_) {}
    source = null;
  }
}

function stop() {
  pos = position();
  seq++;
  running = false;
  stopSource();
  $("#play").innerHTML = I("play", 19);
}

function startBufferAt(buf, meta, playPos, id) {
  stopSource();
  const chOffset = meta.offset || 0;
  const fullLength = chOffset === 0 && Math.abs(buf.duration - D) < 0.05;
  const endTime = chOffset + buf.duration;

  if (!fullLength && playPos >= endTime) {
    // Playhead is past the active region of a trimmed stem; keep song clock running silently.
    return;
  }

  source = ctx.createBufferSource();
  source.buffer = buf;
  source.loop = fullLength && loop;
  gain = ctx.createGain();
  source.connect(gain);
  gain.connect(ctx.destination);

  const now = ctx.currentTime;
  const delay = Math.max(0, chOffset - playPos);
  const bufOffset = Math.max(0, playPos - chOffset);
  gain.gain.setValueAtTime(0, now + delay);
  gain.gain.linearRampToValueAtTime(1, now + delay + 0.003);
  if (fullLength) {
    source.onended = () => {
      if (id === seq && !loop) {
        source = null;
        stop();
        pos = 0;
      }
    };
  }
  source.start(now + delay, bufOffset);
}

async function play() {
  stop();
  if (pos >= D - 0.001) pos = 0;
  const id = seq,
    n = audioName;
  running = true;
  $("#message").textContent = "";
  $("#play").innerHTML = I("pause", 19);
  try {
    ctx ??= new AudioContext();
    await ctx.resume();
    if (id !== seq) return;
    const meta = audio.get(n);
    const buf = await decode(n);
    if (id !== seq) return;
    epoch = ctx.currentTime;
    offset = pos;
    startBufferAt(buf, meta, pos, id);
  } catch (e) {
    decoded.delete(n);
    if (id === seq) {
      source = null;
      stop();
      console.error(e);
      $("#message").textContent = "无法播放 " + label(n) + "：" + (e.message || "请检查浏览器 FLAC 支持");
    }
  }
}

function seek(t) {
  const was = running;
  stop();
  pos = Math.min(D - 0.001, Math.max(0, t));
  syncHeads(pos);
  if (was) play();
}

function audition(n) {
  if (!playable(n)) return;
  const was = running;
  stop();
  audioName = n === audioName ? "master" : n;
  if (!was && audioName !== "master") {
    const a = audio.get(n),
      w = a.wave,
      first = w?.findIndex((v) => v > 1) ?? -1;
    if (first >= 0 && !w[Math.floor((pos / D) * w.length)])
      pos = Math.max(0, (first * D) / w.length - 0.04);
  }
  mark();
  if (was || n !== "master" || chosen === "master") play();
}

function toggle() {
  running ? stop() : play();
}

$("#play").onclick = toggle;
$("#home").onclick = () => seek(0);
$("#loop").onclick = () => {
  pos = position();
  loop = !loop;
  if (running) play();
  $("#loop").classList.toggle("on", loop);
  $("#loop").setAttribute("aria-pressed", loop);
};
$("#ear").onclick = () => (audioName === "master" ? info("master") : audition("master"));

function next(step) {
  info(allNames[(allNames.indexOf(chosen) + step + allNames.length) % allNames.length]);
  if (innerWidth > 900) $('[data-track="' + chosen + '"]')?.scrollIntoView({ block: "nearest" });
}
$("#prev").onclick = () => next(-1);
$("#next").onclick = () => next(1);

document.addEventListener("keydown", (e) => {
  if (e.altKey || e.ctrlKey || e.metaKey) return;
  if (e.target.tagName === "SELECT" || e.target.tagName === "INPUT") return;
  if (e.code === "Space") {
    e.preventDefault();
    if (!e.repeat) toggle();
  }
  if (e.key === "Escape" && audioName !== "master") audition("master");
  if (e.code === "Home") seek(0);
  if (e.code === "KeyL" && !e.repeat) $("#loop").click();
  if (e.code === "KeyF" && !e.repeat) $("#follow").click();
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
  if (e.key === "ArrowLeft" || e.key === "ArrowRight") {
    e.preventDefault();
    seek(seconds(Math.max(0, musical(position()).beat + ((e.key === "ArrowLeft" ? -1 : 1) * 4) / den)));
  }
});

document.addEventListener("click", (e) => {
  const el = e.target.closest("button");
  if (!el) return;
  const { fold: i, pick: n, solo: s, focus: fc, tab: t, b, allnotes } = el.dataset;
  if (i) {
    const top = el.getBoundingClientRect().top;
    if (folded.has(i)) folded.delete(i);
    else folded.add(i);
    refresh();
    const dy = $('[data-fold="' + i + '"]').getBoundingClientRect().top - top;
    if (innerWidth > 900) $("#rows").scrollTop += dy;
    else window.scrollBy(0, dy);
  }
  if (n) info(n);
  if (fc) {
    if (fc !== chosen) info(fc);
    toggleTrackFocus(fc);
  }
  if (s) {
    if (s !== chosen) info(s);
    audition(s);
  }
  if (t) {
    tab = t;
    details();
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

// Double-click a section badge in the ruler to zoom directly into that section.
$(".marks").addEventListener("dblclick", (e) => {
  const sec = e.target.closest("span[data-sa]");
  if (!sec) return;
  e.stopPropagation();
  const a = +sec.dataset.sa,
    b = +sec.dataset.sb;
  zoomToRange(a, b, 0.03);
  seek(a);
});

// Double-click track name to toggle Piano-Roll / detail vertical focus.
$("#rows").addEventListener("dblclick", (e) => {
  const btn = e.target.closest("[data-dblfocus]");
  if (!btn) return;
  toggleTrackFocus(btn.dataset.dblfocus);
});

// Drag bottom edge of any track row to resize its height freely (24px..560px).
let rowResize = null;
$("#rows").addEventListener("pointerdown", (e) => {
  const handle = e.target.closest(".resize-handle");
  if (!handle || e.button !== 0) return;
  e.stopPropagation();
  const id = handle.dataset.resize;
  const row = handle.closest(".tr");
  handle.setPointerCapture(e.pointerId);
  rowResize = { id, y0: e.clientY, h0: row.getBoundingClientRect().height };
});
$("#rows").addEventListener("pointermove", (e) => {
  if (!rowResize) return;
  e.stopPropagation();
  setTrackHeight(rowResize.id, rowResize.h0 + (e.clientY - rowResize.y0));
});
$("#rows").addEventListener("pointerup", () => {
  rowResize = null;
});
$("#rows").addEventListener("pointercancel", () => {
  rowResize = null;
});

// Wheel zoom:
// - Ctrl/Cmd + wheel: horizontal time zoom (anchored on cursor)
// - Alt + wheel (or Ctrl/Cmd + Shift + wheel): vertical track-height zoom
// - Shift + wheel or horizontal trackpad swipe: horizontal pan
$("#timeline").addEventListener(
  "wheel",
  (e) => {
    const laneEl = e.target.closest(".lane, .ruler");
    if ((e.altKey || ((e.ctrlKey || e.metaKey) && e.shiftKey)) && e.target.closest("#rows")) {
      e.preventDefault();
      const factor = Math.pow(1.0028, -e.deltaY);
      setRowHeight(rowHeight * factor, true);
      return;
    }
    if (!laneEl) return;
    const rect = laneEl.getBoundingClientRect();
    const ratio = Math.min(1, Math.max(0, (e.clientX - rect.left) / (rect.width || 1)));
    if (e.ctrlKey || e.metaKey) {
      e.preventDefault();
      const factor = Math.pow(1.0028, -e.deltaY);
      const isMini = laneEl.classList.contains("minimap");
      zoomAt(factor, isMini ? 0.5 : ratio);
    } else if (e.shiftKey || Math.abs(e.deltaX) > Math.abs(e.deltaY)) {
      if (!isZoomed()) return;
      e.preventDefault();
      const deltaPx = Math.abs(e.deltaX) > Math.abs(e.deltaY) ? e.deltaX : e.deltaY;
      panBy((deltaPx / (rect.width || 1)) * viewSpan * 0.9);
    }
  },
  { passive: false },
);

// Master minimap viewport drag & edge resize.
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
    vpDrag = {
      kind: handle.classList.contains("l") ? "left" : "right",
      x0: e.clientX,
      w: rect.width,
      start0: viewStart,
      span0: viewSpan,
    };
    return;
  }
  if (vpEl && isZoomed()) {
    e.stopPropagation();
    mini.setPointerCapture(e.pointerId);
    vpDrag = {
      kind: "move",
      x0: e.clientX,
      w: rect.width,
      start0: viewStart,
      span0: viewSpan,
      moved: false,
    };
    return;
  }
  // Clicking directly on the master minimap seeks & centers zoomed viewport.
  const t = Math.min(D, Math.max(0, ((e.clientX - rect.left) / rect.width) * D));
  if (isZoomed()) {
    viewStart = t - viewSpan / 2;
    clampView();
    renderViewport();
  }
  if (chosen !== "master") info("master");
  seek(t);
  mini.setPointerCapture(e.pointerId);
  vpDrag = { kind: "seek", rect };
});
$("#master").addEventListener("pointermove", (e) => {
  if (!vpDrag) return;
  if (vpDrag.kind === "seek") {
    const t = Math.min(D, Math.max(0, ((e.clientX - vpDrag.rect.left) / vpDrag.rect.width) * D));
    seek(t);
    return;
  }
  const dt = ((e.clientX - vpDrag.x0) / (vpDrag.w || 1)) * D;
  if (Math.abs(e.clientX - vpDrag.x0) > 2) vpDrag.moved = true;
  if (vpDrag.kind === "move") {
    viewStart = vpDrag.start0 + dt;
    clampView();
    renderViewport();
  } else if (vpDrag.kind === "left") {
    const end0 = vpDrag.start0 + vpDrag.span0;
    const ns = Math.max(0, Math.min(end0 - minSpan, vpDrag.start0 + dt));
    viewStart = ns;
    viewSpan = end0 - ns;
    clampView();
    renderViewport();
  } else if (vpDrag.kind === "right") {
    const ne = Math.min(D, Math.max(vpDrag.start0 + minSpan, vpDrag.start0 + vpDrag.span0 + dt));
    viewSpan = ne - vpDrag.start0;
    clampView();
    renderViewport();
  }
});
$("#master").addEventListener("pointerup", () => {
  vpDrag = null;
});
$("#master").addEventListener("pointercancel", () => {
  vpDrag = null;
});

// Zoomed timeline seek, pan (middle-click / Alt+drag), and hover tooltip.
const tip = $("#tip");
let panDrag = null;

function target(e) {
  const el = e.target.closest("#zoomed .lane, #zoomed .ruler");
  if (!el) return null;
  const { left, top, width, height } = el.getBoundingClientRect();
  let n = el.querySelector("canvas")?.dataset.name;
  if (el.closest(".group") && folded.has(n)) {
    const ls = groups.get(n);
    n =
      ls[
        Math.max(
          0,
          Math.min(ls.length - 1, Math.floor(((e.clientY - top - 3) / (height - 6)) * ls.length)),
        )
      ];
  }
  const time = Math.min(D, Math.max(0, viewStart + ((e.clientX - left) / (width || 1)) * viewSpan));
  return { n, time, rect: { left, width } };
}

$("#zoomed").addEventListener("pointerdown", (e) => {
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
  if (z.n && z.n !== chosen) info(z.n);
  seek(z.time);
});

$("#zoomed").addEventListener("pointermove", (e) => {
  if (panDrag) {
    const dt = -((e.clientX - panDrag.x0) / (panDrag.w || 1)) * viewSpan;
    viewStart = panDrag.start0 + dt;
    clampView();
    renderViewport();
    return;
  }
  const z = target(e);
  if (!z) {
    tip.textContent = "";
    return;
  }
  const { n, time } = z,
    b = musical(time).beat;
  if (e.target.hasPointerCapture(e.pointerId)) seek(time);
  const ch = channels.get(n);
  let note = null;
  if (ch?.source?.notes?.length) {
    const ns = ch.source.notes;
    const idx = lowerBoundNotes(ns, b - (ch._maxDur || 4));
    for (let k = idx; k < ns.length && ns[k].beat <= b; k++) {
      if (b >= ns[k].beat && b < ns[k].beat + ns[k].duration_beats) {
        note = ns[k];
        break;
      }
    }
  }
  tip.textContent =
    (n ? label(n) + " · " : "") + bar(b) + " / " + clock(time) + (note ? " · " + pitch(note.key) : "");
  tip.style.left = Math.min(innerWidth - tip.offsetWidth - 10, e.clientX + 13) + "px";
  tip.style.top = Math.max(4, e.clientY - 38) + "px";
});

$("#zoomed").addEventListener("pointerup", () => {
  panDrag = null;
});
$("#zoomed").addEventListener("pointercancel", () => {
  panDrag = null;
});
$("#zoomed").onpointerleave = () => (tip.textContent = "");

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

let lastLoopCycle = 0;
function tick() {
  if (running && ctx) {
    const rawT = offset + ctx.currentTime - epoch;
    if (!loop && rawT >= D) {
      stop();
      pos = 0;
    } else if (loop) {
      const cycle = Math.floor(rawT / D);
      if (cycle !== lastLoopCycle) {
        lastLoopCycle = cycle;
        const meta = audio.get(audioName);
        const pbuf = decoded.get(audioName);
        if (meta && pbuf && (meta.offset || 0) > 0) {
          pbuf.then((buf) => {
            if (running) startBufferAt(buf, meta, rawT % D, seq);
          });
        }
      }
    }
  }
  const t = position();
  if (tick.last !== t) {
    const { beat, bpm } = musical(t);
    $("time").textContent = clock(t);
    $("#beat").textContent = bar(beat) + " / " + p.bars;
    $("#bpm").textContent = +bpm.toFixed(1);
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
  requestAnimationFrame(tick);
}

setRowHeight(rowHeight);
info(chosen);
refresh();
tick();
new ResizeObserver(draw).observe($("#rows"));
