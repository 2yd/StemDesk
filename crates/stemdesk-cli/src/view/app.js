// Application shell: DOM rendering, track search/filter, audio playback, and timeline/keyboard interaction.
let ctx,
  source,
  gain,
  offset = 0,
  epoch = 0,
  pos = 0,
  seq = 0,
  loop = false,
  running = false;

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
  $("#play").innerHTML = I("play", 16);
}

function startBufferAt(buf, meta, playPos, id) {
  stopSource();
  const chOffset = meta.offset || 0;
  const fullLength = chOffset === 0 && Math.abs(buf.duration - D) < 0.05;
  if (!fullLength && playPos >= chOffset + buf.duration) return;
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
  $("#play").innerHTML = I("pause", 16);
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
    if (first >= 0 && !w[Math.floor((pos / D) * w.length)]) {
      pos = Math.max(0, (first * D) / w.length - 0.04);
    }
  }
  mark();
  if (was || n !== "master" || chosen === "master") play();
}

const toggle = () => (running ? stop() : play());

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
function setTrackHeight(id, h) {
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
  scheduleDraw();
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
    const grpId = ch.source ? destination(ch) : chId;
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
  const grpId = ch?.source ? destination(ch) : chId;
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
  if (t._hasBend) pills.push('<span class="expr-legend"><i class="expr-swatch"></i>逐音符弯音</span>');
  if (t._modPitchBend) pills.push('<span class="expr-legend"><i class="expr-swatch mod"></i>音色弯音</span>');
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
    const grpAutoCount = id !== "master" ? grpCh?._autos?.length || 0 : 0;
    const grpAutoOpen = id !== "master" && hasOpenAutoLanes(id);
    if (names.length > 1 || grpAutoCount > 0) {
      html +=
        '<div class="row group ' +
        (closed ? "" : "open") +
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
        '</button><button class="name-pick" data-pick="' +
        escapeText(id) +
        '" data-dblfold="' +
        escapeText(id) +
        '" title="' +
        escapeText(label(id)) +
        '（点击查看详情，双击折叠）"><span><strong>' +
        escapeText(label(id)) +
        "</strong><small>" +
        visibleLs.length +
        " 轨</small></span></button>" +
        (grpAutoCount ? autoBtnHtml(id) : "") +
        (id !== "master" && playable(id)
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
      const customH = trackHeights.get(n);
      const focused = (customH ?? rowHeight) >= 140;
      const ac = t._autos?.length || 0;
      const ao = hasOpenAutoLanes(n);
      const hasNotes = !!t.source?.notes?.length;
      const hasExpr = !!(t._hasBend || t._modPitchBend || t._noteEnvs?.length);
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
      '（返送总线，点击查看详情）"><span><strong>' +
      escapeText(bid) +
      '</strong><small class="return-tag">RETURN</small></span></button>' +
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
  totalTimelineAutos && totalTimelineAutos + " 自动化",
]
  .filter(Boolean)
  .join(" · ");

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
            const grpId = ch.source ? destination(ch) : cid;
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
            const grpId = ch.source ? destination(ch) : cid;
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
    return (
      '<button data-pick="' +
      escapeText(n) +
      '">' +
      I(n === "master" ? "waves" : "bus", 13) +
      escapeText(label(n)) +
      (ac ? '<i class="bus-auto-dot" title="含 ' + ac + ' 条自动化"></i>' : "") +
      " <small>" +
      fixed(audio.get(n)?.lufs, 1) +
      " LUFS</small></button>"
    );
  })
  .join("");
$("#bus").hidden = outputs.length === 1;

// Toolbar & sidebar events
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
$("#toggleSide").onclick = () => {
  sideOpen = !sideOpen;
  document.body.classList.toggle("side-closed", !sideOpen);
  $("#toggleSide").classList.toggle("on", sideOpen);
  $("#toggleSide").setAttribute("aria-pressed", sideOpen);
  setTimeout(draw, 175);
};
$("#zin").onclick = () => zoomAt(1.6, 0.5);
$("#zout").onclick = () => zoomAt(1 / 1.6, 0.5);
$("#zfit").onclick = resetZoom;
$("#follow").onclick = () => {
  followHead = !followHead;
  $("#follow").classList.toggle("on", followHead);
  $("#follow").setAttribute("aria-pressed", followHead);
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
  info(allNames[(allNames.indexOf(chosen) + step + allNames.length) % allNames.length]);
  if (innerWidth > 860) {
    ($('[data-track="' + CSS.escape(chosen) + '"]') || $('[data-bus="' + CSS.escape(chosen) + '"]'))?.scrollIntoView({
      block: "nearest",
    });
  }
}
$("#prev").onclick = () => nextTrack(-1);
$("#next").onclick = () => nextTrack(1);

// Global keyboard shortcuts
document.addEventListener("keydown", (e) => {
  if (e.altKey || e.ctrlKey || e.metaKey) return;
  if (e.target.tagName === "INPUT" || e.target.tagName === "SELECT") {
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
  if (e.key === "Escape" && audioName !== "master") audition("master");
  if (e.code === "Home") seek(0);
  if (e.code === "KeyL" && !e.repeat) $("#loop").click();
  if (e.code === "KeyF" && !e.repeat) $("#follow").click();
  if (e.code === "KeyI" && !e.repeat) $("#toggleSide").click();
  if (e.code === "KeyA" && !e.repeat && !$("#autoMode").hidden) $("#autoMode").click();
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

// Delegated clicks
document.addEventListener("click", (e) => {
  const autoToggleEl = e.target.closest("[data-autotoggle]");
  if (autoToggleEl) {
    e.stopPropagation();
    const cid = autoToggleEl.dataset.autotoggle;
    if (cid !== chosen) info(cid);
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

// Ruler double-click zoom & row focus/fold/resize
$(".marks").addEventListener("dblclick", (e) => {
  const sec = e.target.closest("span[data-sa]");
  if (!sec) return;
  e.stopPropagation();
  zoomToRange(+sec.dataset.sa, +sec.dataset.sb, 0.03);
  seek(+sec.dataset.sa);
});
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
  if (!rafDraw) {
    rafDraw = requestAnimationFrame(() => {
      rafDraw = 0;
      paintVisibleRows();
    });
  }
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
  setTrackHeight(rowResize.id, rowResize.h0 + (e.clientY - rowResize.y0));
});
$("#rows").addEventListener("pointerup", () => (rowResize = null));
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

// Master minimap viewport drag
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
  seek(t);
  mini.setPointerCapture(e.pointerId);
  vpDrag = { kind: "seek", rect };
});
$("#master").addEventListener("pointermove", (e) => {
  const mini = e.target.closest(".minimap");
  if (!vpDrag) {
    if (mini) {
      const rect = mini.getBoundingClientRect();
      const t = Math.min(D, Math.max(0, ((e.clientX - rect.left) / (rect.width || 1)) * D));
      const b = musical(t).beat;
      tip.textContent = "Master · " + bar(b) + " / " + clock(t);
      tip.style.left = Math.min(innerWidth - tip.offsetWidth - 10, e.clientX + 13) + "px";
      tip.style.top = Math.max(4, e.clientY + 18) + "px";
    } else {
      tip.textContent = "";
    }
    return;
  }
  if (vpDrag.kind === "seek") {
    seek(Math.min(D, Math.max(0, ((e.clientX - vpDrag.rect.left) / vpDrag.rect.width) * D)));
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
$("#master").addEventListener("pointerup", () => (vpDrag = null));
$("#master").addEventListener("pointercancel", () => (vpDrag = null));

// Zoomed timeline seek, pan, and hover tooltip
let panDrag = null;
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
  return { n, time, autoRid, canvas, isGroup, localY: e.clientY - top, laneH: height, rect: { left, width } };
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
  const { n, time, autoRid, canvas, isGroup, localY, laneH } = z,
    b = musical(time).beat;
  if (e.target.hasPointerCapture(e.pointerId)) seek(time);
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
    const tipW = tip.offsetWidth;
    const rightBound = z.rect.left + z.rect.width - 80;
    const tx =
      e.clientX + 14 + tipW > rightBound
        ? Math.max(8, Math.min(e.clientX - tipW - 14, rightBound - tipW))
        : e.clientX + 13;
    tip.style.left = Math.min(innerWidth - tipW - 10, tx) + "px";
    tip.style.top = Math.max(4, e.clientY - 38) + "px";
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
          const hoveredKey = lay.rHi - (localY - lay.prTop) / lay.rowH;
          let best = hits[0],
            bestDist = Math.abs(hits[0].key - hoveredKey);
          for (let j = 1; j < hits.length; j++) {
            const d = Math.abs(hits[j].key - hoveredKey);
            if (d < bestDist) {
              bestDist = d;
              best = hits[j];
            }
          }
          note = bestDist <= 1.5 ? best : null;
        } else {
          note = null;
        }
      } else {
        note = hits[0];
        extraNotes = hits.length - 1;
      }
    }
  }
  const bendTxt = note?.bend
    ? " · bend " + bendSummary(note.bend)
    : note && ch?._modPitchBend
      ? " · 音色弯音 " + bendSummary(ch._modPitchBend)
      : "";
  const noteTxt = note
    ? " · " + pitch(note.key) + (extraNotes > 0 ? " +" + extraNotes : "") + bendTxt
    : "";
  tip.textContent = (n ? label(n) + " · " : "") + bar(b) + " / " + clock(time) + noteTxt;
  tip.style.left = Math.min(innerWidth - tip.offsetWidth - 10, e.clientX + 13) + "px";
  tip.style.top = Math.max(4, e.clientY - 38) + "px";
});
$("#zoomed").addEventListener("pointerup", () => (panDrag = null));
$("#zoomed").addEventListener("pointercancel", () => (panDrag = null));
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
window.addEventListener("resize", () => {
  clearTip();
  if (innerWidth > 860 && window.scrollY) window.scrollTo(0, 0);
  draw();
});
