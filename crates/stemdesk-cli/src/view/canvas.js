// Canvas rendering: Master minimap, ruler, loop brace, track lanes, Piano-Roll/Drum-Roll, and automation lanes.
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

const WAVE_INV_GAMMA = 1 / 0.72;
const WAVE_DB6_NORM_FRAC = Math.pow(Math.pow(10, -6 / 20), 0.72); // ~0.608
const WAVE_DB6_LIN_FRAC = Math.pow(10, -6 / 20); // ~0.501
const WAVE_DB12_LIN_FRAC = Math.pow(10, -12 / 20); // ~0.251

function plotWaveSlice(ctx, meta, width, mid, height, t0, t1, useDbScale = false, dpr = 1) {
  const a = meta?.wave;
  if (!a || !a.length) return;
  const n = a.length;
  const f0 = (t0 / D) * n;
  const f1 = (t1 / D) * n;
  const pxScale = Math.max(1, Math.min(2, dpr || 1));
  const cols = Math.max(1, Math.round(width * pxScale));
  const colW = width / cols;
  const step = (f1 - f0) / cols;
  const wavePeak = Number.isFinite(meta.wavePeak) ? meta.wavePeak : 1;
  for (let i = 0; i < cols; i++) {
    const s = Math.max(0, Math.floor(f0 + i * step));
    const e = Math.min(n, Math.max(s + 1, Math.ceil(f0 + (i + 1) * step)));
    let peak = 0;
    for (let j = s; j < e; j++) if (a[j] > peak) peak = a[j];
    if (!peak) continue;
    let norm = peak / 255;
    if (useDbScale) {
      norm = Math.min(1, Math.pow(norm, WAVE_INV_GAMMA) * wavePeak);
    }
    const h = norm * height;
    if (h > 0.25) ctx.fillRect(i * colW, mid - h / 2, Math.max(colW, 0.75), h);
  }
}

function paintMaster() {
  const canvas = $('#master canvas[data-name="master"]');
  if (!canvas) return;
  const { width: w, height: h } = canvas.getBoundingClientRect();
  if (!w || !h) return;
  const scale = devicePixelRatio || 1;
  const tw = Math.round(w * scale),
    th = Math.round(h * scale);
  if (canvas.width !== tw || canvas.height !== th) {
    canvas.width = tw;
    canvas.height = th;
  }
  const c = canvas.getContext("2d");
  c.setTransform(scale, 0, 0, scale, 0, 0);
  c.clearRect(0, 0, w, h);

  if (hasLoopRegion()) {
    const lx0 = (loopStart / D) * w;
    const lx1 = (loopEnd / D) * w;
    c.fillStyle = "rgba(244,190,100,0.14)";
    c.fillRect(lx0, 0, Math.max(2, lx1 - lx0), h);
    c.fillStyle = "rgba(244,190,100,0.75)";
    c.fillRect(lx0, 0, Math.max(2, lx1 - lx0), 2);
  }

  c.fillStyle = color("master");
  c.globalAlpha = 1;
  plotWaveSlice(c, audio.get("master"), w, h / 2, h * 0.84, 0, D, waveDbMode, scale);

  // Peak hotspot pin from embedded render telemetry
  const pkSec = telemetry?.peakLocation?.seconds;
  if (Number.isFinite(pkSec) && pkSec >= 0 && pkSec <= D) {
    const px = (pkSec / D) * w;
    const hot = (telemetry.peakLocation.value_dbtp ?? -99) > -1.0;
    c.save();
    c.strokeStyle = hot ? "#f87171cc" : "#f4be64aa";
    c.lineWidth = 1;
    c.setLineDash([2, 2]);
    c.beginPath();
    c.moveTo(px, 0);
    c.lineTo(px, h);
    c.stroke();
    c.setLineDash([]);
    c.fillStyle = hot ? "#f87171" : "#f4be64";
    c.beginPath();
    c.moveTo(px, 2);
    c.lineTo(px + 3.5, 6);
    c.lineTo(px, 10);
    c.lineTo(px - 3.5, 6);
    c.closePath();
    c.fill();
    c.restore();
  }
}

function drawAutoCurve(c, auto, w, h, padT, usable, t0 = viewStart, tSpan = viewSpan) {
  const span = Math.max(1e-9, auto.max - auto.min);
  const valToY = (v) => padT + (1 - Math.max(0, Math.min(1, (v - auto.min) / span))) * usable;
  const viewEnd = t0 + tSpan;
  const timeToX = (t) => ((t - t0) / tSpan) * w;

  let lfoCyclesPerPx = 0;
  if (auto.lfo) {
    const startBeat = musical(t0).beat;
    const endBeat = musical(viewEnd).beat;
    const totalCycles =
      auto.lfo.rate?.beats != null
        ? (endBeat - startBeat) / Math.max(1e-9, auto.lfo.rate.beats)
        : tSpan * (auto.lfo.rate?.hz || 1);
    lfoCyclesPerPx = totalCycles / Math.max(1, w);
  }

  const samples = Math.min(Math.max(80, Math.ceil(w * 0.75)), 900);
  c.save();
  if (auto.lfo && lfoCyclesPerPx > 0.35) {
    const upper = [],
      lower = [],
      mid = [];
    for (let i = 0; i <= samples; i++) {
      const px = (i / samples) * w;
      const t = t0 + (i / samples) * tSpan;
      const b = musical(t).beat;
      const [loV, hiV, midV] = auto.evalRange(b);
      upper.push([px, valToY(hiV)]);
      lower.push([px, valToY(loV)]);
      mid.push([px, valToY(midV)]);
    }
    c.beginPath();
    c.moveTo(upper[0][0], upper[0][1]);
    for (let i = 1; i < upper.length; i++) c.lineTo(upper[i][0], upper[i][1]);
    for (let i = lower.length - 1; i >= 0; i--) c.lineTo(lower[i][0], lower[i][1]);
    c.closePath();
    c.fillStyle = auto.color + "30";
    c.fill();
    c.beginPath();
    c.moveTo(mid[0][0], mid[0][1]);
    for (let i = 1; i < mid.length; i++) c.lineTo(mid[i][0], mid[i][1]);
    c.strokeStyle = auto.color;
    c.lineWidth = 1.75;
    c.stroke();
  } else {
    // Merge uniform samples with exact breakpoint timestamps (incl. pre-step edges)
    const times = [];
    for (let i = 0; i <= samples; i++) times.push(t0 + (i / samples) * tSpan);
    if (auto.points?.length) {
      for (let j = 0; j < auto.points.length; j++) {
        const pt = auto.points[j];
        const ptSec = seconds(pt.beat);
        if (ptSec >= t0 && ptSec <= viewEnd) {
          if (j > 0 && auto.points[j - 1].curve === "step") {
            times.push(Math.max(t0, ptSec - 1e-5));
          }
          times.push(ptSec);
        }
      }
      times.sort((a, b) => a - b);
    }
    const xs = [];
    let prevT = -1;
    for (const t of times) {
      if (t - prevT < 1e-7) continue;
      prevT = t;
      const b = musical(t).beat;
      xs.push([timeToX(t), valToY(auto.evalAt(b, t))]);
    }
    if (xs.length >= 2) {
      const grad = c.createLinearGradient(0, padT, 0, padT + usable);
      grad.addColorStop(0, auto.color + "30");
      grad.addColorStop(1, auto.color + "04");
      c.beginPath();
      c.moveTo(xs[0][0], padT + usable);
      for (const [px, py] of xs) c.lineTo(px, py);
      c.lineTo(xs[xs.length - 1][0], padT + usable);
      c.closePath();
      c.fillStyle = grad;
      c.fill();

      c.beginPath();
      c.moveTo(xs[0][0], xs[0][1]);
      for (let i = 1; i < xs.length; i++) c.lineTo(xs[i][0], xs[i][1]);
      c.strokeStyle = auto.color;
      c.lineWidth = 1.85;
      c.stroke();
    }
  }

  if (auto.points?.length && !auto.lfo) {
    const startBeat = musical(t0).beat;
    const endBeat = musical(viewEnd).beat;
    let lastDotX = -99;
    c.fillStyle = auto.color;
    c.strokeStyle = "#0c0f15";
    c.lineWidth = 1.2;
    for (const pt of auto.points) {
      if (pt.beat < startBeat - 1 || pt.beat > endBeat + 1) continue;
      const px = timeToX(seconds(pt.beat));
      if (px < -4 || px > w + 4 || px - lastDotX < 14) continue;
      lastDotX = px;
      const py = valToY(pt.value);
      c.beginPath();
      c.arc(px, py, 2.5, 0, Math.PI * 2);
      c.fill();
      c.stroke();
    }
  }
  c.restore();
}

function pianoRollLayout(ch, h, id) {
  const hasExprBar = h >= 140;
  const prTop = hasExprBar ? 28 : 4;
  const exprMode = trackExprMode.get(id) || null;
  const exprH = exprMode && h >= 140 ? Math.min(52, Math.max(36, Math.round(h * 0.22))) : 0;
  const prH = h - exprH;
  const isDrum = !!(ch._isDrumMode && ch._drumKeys?.length);
  const gutterW = isDrum ? 82 : 34;

  if (isDrum) {
    const dKeys = ch._drumKeys;
    const rows = Math.max(1, dKeys.length);
    const rowH = Math.max(10, (prH - prTop - 4) / rows);
    const idxByKey = new Map();
    dKeys.forEach((k, i) => idxByKey.set(k, i));
    const keyY = (k) => {
      const idx = idxByKey.get(Math.round(k));
      if (idx != null) {
        const frac = k - Math.round(k);
        return prTop + (rows - 1 - idx - frac) * rowH;
      }
      return prTop + (rows - 1) * rowH * 0.5;
    };
    return { prTop, exprMode, exprH, prH, rLo: dKeys[0], rHi: dKeys[dKeys.length - 1], rows, rowH, keyY, isDrum: true, drumKeys: dKeys, gutterW };
  }

  const lo = ch._noteLo ?? 0,
    hi = ch._noteHi ?? 127;
  const padS = hi > lo ? (ch._modPitchBend || ch._hasBend ? 2 : 1) : 3;
  const rLo = Math.max(0, lo - padS);
  const rHi = Math.min(127, hi + padS);
  const rows = Math.max(1, rHi - rLo + 1);
  const rowH = Math.max(2, (prH - prTop - 4) / rows);
  const keyY = (k) => prTop + (rHi - k) * rowH;
  return { prTop, exprMode, exprH, prH, rLo, rHi, rows, rowH, keyY, isDrum: false, drumKeys: null, gutterW };
}

function paintAutoCanvas(canvas) {
  const rid = canvas.dataset.autoidx;
  if (!rid) return;
  const rec = autoRegistry.get(rid);
  if (!rec) return;
  const { auto } = rec;
  try {
    const { width: w, height: h } = canvas.getBoundingClientRect();
    if (!w || !h) return;
    const scale = devicePixelRatio || 1;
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
    const padT = 14,
      padB = 14;
    const usable = Math.max(10, h - padT - padB);
    const span = Math.max(1e-9, auto.max - auto.min);
    const valToY = (v) => padT + (1 - Math.max(0, Math.min(1, (v - auto.min) / span))) * usable;

    const startBeat = musical(viewStart).beat;
    const endBeat = musical(viewEnd).beat;
    const firstBar = Math.max(0, Math.floor(startBeat / barSize));
    const lastBar = Math.min(p.bars, Math.ceil(endBeat / barSize));
    const barStep = Math.max(1, Math.ceil(((lastBar - firstBar) * 18) / Math.max(1, w)));
    c.fillStyle = "rgba(186,197,225,0.06)";
    for (let i = firstBar; i <= lastBar; i += barStep) {
      const x = timeToX(seconds(i * barSize));
      if (x >= 0 && x <= w) c.fillRect(Math.floor(x), 0, 1, h);
    }

    c.save();
    c.strokeStyle = "rgba(186,197,225,0.08)";
    c.lineWidth = 1;
    c.setLineDash([3, 3]);
    for (const frac of [0, 0.5, 1]) {
      const gy = Math.round(padT + frac * usable) + 0.5;
      c.beginPath();
      c.moveTo(0, gy);
      c.lineTo(w, gy);
      c.stroke();
    }
    c.restore();

    drawAutoCurve(c, auto, w, h, padT, usable);

    c.save();
    c.font = '9.5px "Cascadia Mono", Consolas, monospace';
    c.textAlign = "right";
    const topTxt = fmtAutoVal(auto.max, auto.unit);
    const botTxt = fmtAutoVal(auto.min, auto.unit);
    const twTop = c.measureText(topTxt).width + 8;
    const twBot = c.measureText(botTxt).width + 8;
    c.fillStyle = "#0b0e14f2";
    c.strokeStyle = "rgba(255,255,255,0.08)";
    c.lineWidth = 1;
    c.beginPath();
    c.roundRect(w - twTop - 4, 1.5, twTop, 11.5, 3);
    c.roundRect(w - twBot - 4, h - 13, twBot, 11.5, 3);
    c.fill();
    c.stroke();
    c.fillStyle = "#9aa4b8";
    c.fillText(topTxt, w - 8, 10);
    c.fillText(botTxt, w - 8, h - 4.5);
    c.restore();

    if (hoverAuto && hoverAuto.rid === rid && hoverAuto.time >= viewStart && hoverAuto.time <= viewEnd) {
      const ht = hoverAuto.time;
      const hb = musical(ht).beat;
      const hv = auto.evalAt(hb, ht);
      const hx = timeToX(ht);
      const hy = valToY(hv);
      c.save();
      c.strokeStyle = auto.color + "55";
      c.lineWidth = 1;
      c.beginPath();
      c.moveTo(hx, 0);
      c.lineTo(hx, h);
      c.stroke();
      c.fillStyle = auto.color;
      c.strokeStyle = "#0a0c10";
      c.lineWidth = 1.8;
      c.beginPath();
      c.arc(hx, hy, 3.8, 0, Math.PI * 2);
      c.fill();
      c.stroke();
      c.restore();
    }
  } catch (err) {
    console.warn("Automation canvas paint skipped:", err);
  }
}

function paint(canvas) {
  if (canvas.dataset.autoidx) {
    paintAutoCanvas(canvas);
    return;
  }
  const n = canvas.dataset.name;
  if (n === "master") return;
  const group = canvas.closest(".group"),
    isReturn = !!group?.classList.contains("return-bus"),
    list = group && !isReturn ? groups.get(n) || [] : [n];
  const { width: w, height: h } = canvas.getBoundingClientRect();
  if (!w || !h) return;
  const scale = devicePixelRatio || 1;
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
      c.fillStyle = "rgba(255,255,255,0.014)";
      c.fillRect(x0, 0, x1 - x0, h);
    }
    const divs = subDetail ? num * 4 : detail ? num : 1;
    for (let j = 0; j < divs; j++) {
      const bx = Math.floor(beatToX(i * barSize + (j * barSize) / divs));
      if (bx < 0 || bx > w) continue;
      c.fillStyle =
        j === 0
          ? "rgba(186,197,225,0.16)"
          : subDetail && j % 4 !== 0
            ? "rgba(186,197,225,0.035)"
            : "rgba(186,197,225,0.07)";
      c.fillRect(bx, 0, 1, h);
    }
  }

  // Loop brace shading inside lanes
  if (hasLoopRegion()) {
    const lx0 = Math.max(0, timeToX(loopStart));
    const lx1 = Math.min(w, timeToX(loopEnd));
    if (lx1 > lx0) {
      c.fillStyle = "rgba(244,190,100,0.045)";
      c.fillRect(lx0, 0, lx1 - lx0, h);
    }
  }

  if (isReturn || (group && !folded.has(n))) {
    c.fillStyle = color(n);
    c.globalAlpha = isReturn ? 0.72 : 0.65;
    plotWaveSlice(c, audio.get(n), w, h / 2, h * 0.76, viewStart, viewEnd, waveDbMode, scale);
    return;
  }

  const unit = (h - 6) / Math.max(1, list.length);
  const pianoRoll = !group && mode === "notes" && h >= 110;
  const waveDetail = !group && h >= 110;

  list.forEach((id, i) => {
    const ch = channels.get(id);
    if (!ch) return;
    const mid = 3 + (i + 0.5) * unit,
      notes = ch.source?.notes;
    c.fillStyle = color(id);
    c.globalAlpha = ch.mute ? 0.35 : 1;

    if (mode === "waves" || !notes?.length) {
      const halfH = unit * 0.45;
      if (waveDetail) {
        c.save();
        c.fillStyle = "rgba(186,197,225,0.14)";
        c.fillRect(0, Math.round(mid), w, 1);
        c.fillStyle = "rgba(186,197,225,0.07)";
        const db6 = halfH * (waveDbMode ? WAVE_DB6_LIN_FRAC : WAVE_DB6_NORM_FRAC);
        for (const off of [-halfH, -db6, db6, halfH]) c.fillRect(0, Math.round(mid + off), w, 1);
        if (waveDbMode) {
          c.fillStyle = "rgba(186,197,225,0.045)";
          const db12 = halfH * WAVE_DB12_LIN_FRAC;
          for (const off of [-db12, db12]) c.fillRect(0, Math.round(mid + off), w, 1);
        }
        c.restore();
      }
      c.fillStyle = color(id);
      c.globalAlpha = ch.mute ? 0.35 : 1;
      plotWaveSlice(c, audio.get(id), w, mid, halfH * 2, viewStart, viewEnd, waveDbMode, scale);
      for (const clip of ch.source?.clips || []) {
        const cx = beatToX(clip.start_beat);
        if (cx >= -2 && cx <= w + 2) c.fillRect(cx, mid - halfH, 1, halfH * 2);
      }
      if (waveDetail) {
        const aMeta = audio.get(id);
        const topLbl = waveDbMode
          ? "0 dBFS"
          : Number.isFinite(aMeta?.peakDbfs)
            ? "Peak " + aMeta.peakDbfs.toFixed(1) + " dB"
            : "Peak";
        const db6Y = Math.round(mid - halfH * (waveDbMode ? WAVE_DB6_LIN_FRAC : WAVE_DB6_NORM_FRAC));
        c.save();
        c.globalAlpha = 1;
        c.font = '10px "Cascadia Mono", Consolas, monospace';
        c.fillStyle = "rgba(10,13,19,0.78)";
        c.fillRect(3, 3, c.measureText(topLbl).width + 8, 13);
        c.fillStyle = "#8791a6";
        c.fillText(topLbl, 6, 13);
        c.fillText("-6 dB", 6, Math.max(24, db6Y + 10));
        if (waveDbMode) {
          const db12Y = Math.round(mid - halfH * WAVE_DB12_LIN_FRAC);
          if (db12Y - db6Y >= 13) c.fillText("-12 dB", 6, db12Y + 10);
        }
        c.restore();
      }
      return;
    }

    const lo = ch._noteLo ?? 0,
      hi = ch._noteHi ?? 127;
    const spanSemis = Math.max(1, hi - lo + 1);
    const pitched = hi > lo && !group;

    if (pianoRoll) {
      const lay = pianoRollLayout(ch, h, id);
      const { prTop, exprMode, exprH, prH, rLo, rHi, rowH, keyY, isDrum, drumKeys, gutterW } = lay;

      const blackKeys = new Set([1, 3, 6, 8, 10]);
      c.save();
      if (isDrum) {
        drumKeys.forEach((k, idx) => {
          const y = keyY(k);
          if (idx % 2 === 1) {
            c.fillStyle = "rgba(255,255,255,0.02)";
            c.fillRect(gutterW, y, w - gutterW, rowH);
          }
          c.fillStyle = "rgba(186,197,225,0.08)";
          c.fillRect(0, Math.floor(y + rowH), w, 1);
        });
      } else {
        for (let k = rLo; k <= rHi; k++) {
          const y = keyY(k);
          if (blackKeys.has(k % 12)) {
            c.fillStyle = "rgba(0,0,0,0.22)";
            c.fillRect(gutterW, y, w - gutterW, rowH);
          }
          c.fillStyle = k % 12 === 0 ? "rgba(186,197,225,0.16)" : "rgba(186,197,225,0.045)";
          c.fillRect(gutterW, Math.floor(y + rowH), w - gutterW, 1);
        }
      }
      c.restore();

      const noteH = Math.max(3, rowH - 1.5);
      const startIdx = lowerBoundNotes(notes, startBeat - (ch._maxDur || 4));

      // Clip notes/bends to the right of the sticky piano/drum gutter
      c.save();
      c.beginPath();
      c.rect(gutterW, prTop, Math.max(0, w - gutterW), Math.max(0, prH - prTop));
      c.clip();

      c.font = '10px "Cascadia Mono", Consolas, monospace';
      for (let k = startIdx; k < notes.length; k++) {
        const v = notes[k];
        if (v.beat > endBeat) break;
        if (v.beat + v.duration_beats < startBeat) continue;
        const sx = beatToX(v.beat);
        const ex = beatToX(v.beat + v.duration_beats);
        const length = Math.max(2, ex - sx - 0.8);
        const effKey = isDrum ? v.key : v.key + (v.pitch_offset_cents || 0) / 100;
        const ny = keyY(effKey) + (rowH - noteH) * 0.5;

        if (v.slide && !isDrum && k > 0) {
          // Find nearest preceding note that isn't a simultaneous chord partner
          let prev = null;
          for (let j = k - 1; j >= 0; j--) {
            const cand = notes[j];
            if (cand.beat >= v.beat - 1e-4) continue;
            const gap = v.beat - (cand.beat + cand.duration_beats);
            if (gap <= 1.0 && gap >= -0.05) {
              prev = cand;
              break;
            }
            if (v.beat - cand.beat > 4) break;
          }
          if (prev) {
            const pKey = prev.key + (prev.pitch_offset_cents || 0) / 100;
            c.save();
            c.strokeStyle = "rgba(255,255,255,0.45)";
            c.lineWidth = 1.4;
            c.setLineDash([3, 2]);
            c.beginPath();
            c.moveTo(beatToX(prev.beat + prev.duration_beats), keyY(pKey) + rowH * 0.5);
            c.lineTo(sx, keyY(effKey) + rowH * 0.5);
            c.stroke();
            c.restore();
          }
        }

        c.fillStyle = color(id);
        c.globalAlpha = (0.42 + 0.58 * v.velocity) * (ch.mute ? 0.4 : 1);
        c.beginPath();
        c.roundRect(sx, ny, length, noteH, Math.min(2.5, noteH * 0.35));
        c.fill();
        if (noteH >= 6 && length >= 4) {
          c.strokeStyle = "rgba(10,12,16,0.55)";
          c.lineWidth = 1;
          c.stroke();
        }
        if (noteH >= 11 && length >= 24) {
          const padInfo = isDrum ? ch._keyMap?.get(v.key) : null;
          const txt = padInfo ? padInfo.name : pitch(v.key);
          const tw = c.measureText(txt).width;
          let lx = sx + 3;
          let drawLbl = true;
          if (v.bend?.points?.length) {
            const t0 = seconds(v.beat);
            const inBeats = v.bend.unit === "beats";
            const nearCenterX = v.bend.points
              .filter((pt) => Math.abs(pt.cents) <= 65)
              .map((pt) => (inBeats ? beatToX(v.beat + pt.time) : ((t0 + pt.time - viewStart) / viewSpan) * w));
            const leftClear = nearCenterX.every((px) => px < sx - 4 || px > sx + 4 + tw + 6);
            const rx = sx + length - tw - 4;
            const rightClear = rx > sx + 4 && nearCenterX.every((px) => px < rx - 6 || px > rx + tw + 4);
            if (leftClear) lx = sx + 4;
            else if (rightClear) lx = rx;
            else if (length >= tw + 26) lx = sx + (length - tw) * 0.5;
            else drawLbl = false;
          }
          if (drawLbl && tw <= length - 4) {
            c.globalAlpha = 0.9;
            c.fillStyle = "#080d12";
            c.fillText(txt, lx, ny + noteH * 0.5 + 3.5);
          }
        }
      }

      const drawBendPass = (bendFn, strokeColor, isMod, showDots) => {
        c.save();
        c.globalAlpha = ch.mute ? 0.45 : isMod ? 0.8 : 0.95;
        c.lineCap = "round";
        c.lineJoin = "round";
        for (let k = startIdx; k < notes.length; k++) {
          const v = notes[k];
          if (v.beat > endBeat) break;
          if (v.beat + v.duration_beats < startBeat) continue;
          const bendObj = bendFn(v);
          const pts = bendObj?.points;
          if (!pts?.length) continue;
          const t0 = seconds(v.beat);
          const t1 = seconds(v.beat + v.duration_beats);
          const durSec = Math.max(1e-5, t1 - t0);
          const inBeats = bendObj.unit === "beats";
          const limit = inBeats ? v.duration_beats : durSec;
          const samples = [0];
          for (let j = 0; j < pts.length; j++) {
            const pt = pts[j];
            if (pt.time > 0 && pt.time < limit) {
              if (j > 0 && pts[j - 1].curve === "step") samples.push(Math.max(0, pt.time - 1e-6));
              samples.push(pt.time);
            }
            if (j + 1 < pts.length && pt.curve && pt.curve !== "linear" && pt.curve !== "step") {
              const a = Math.max(0, pt.time);
              const b = Math.min(limit, pts[j + 1].time);
              if (b > a) for (let s = 1; s < 8; s++) samples.push(a + ((b - a) * s) / 8);
            }
          }
          samples.push(limit);
          samples.sort((a, b) => a - b);

          const baseKey = v.key + (isDrum ? 0 : (v.pitch_offset_cents || 0) / 100);
          let clippedHi = false,
            clippedLo = false;
          const coords = samples.map((pos) => {
            const rawY = keyY(baseKey + evalNoteBend(bendObj, pos, pos) / 100) + rowH * 0.5;
            if (rawY < prTop + 2) clippedHi = true;
            if (rawY > prH - 2) clippedLo = true;
            return [
              inBeats ? beatToX(v.beat + pos) : ((t0 + pos - viewStart) / viewSpan) * w,
              Math.max(prTop + 2, Math.min(prH - 2, rawY)),
            ];
          });
          const spanPx = beatToX(v.beat + v.duration_beats) - beatToX(v.beat);
          const denseVib = isMod && pts.length > 10 && spanPx / pts.length < 12;
          if (coords.length >= 2) {
            c.beginPath();
            c.moveTo(coords[0][0], coords[0][1]);
            for (let j = 1; j < coords.length; j++) c.lineTo(coords[j][0], coords[j][1]);
            c.setLineDash([]);
            c.strokeStyle = isMod ? "rgba(10,12,16,0.4)" : "rgba(10,12,16,0.78)";
            c.lineWidth = isMod ? (denseVib ? 1.6 : 2.0) : 3;
            c.stroke();
            if (isMod && !denseVib) c.setLineDash([4, 3]);
            c.strokeStyle = strokeColor;
            c.lineWidth = isMod ? (denseVib ? 1.05 : 1.3) : 1.65;
            c.stroke();
          }
          if (showDots && spanPx >= 18) {
            c.setLineDash([]);
            c.fillStyle = strokeColor;
            for (const pt of pts) {
              if (pt.time < 0 || pt.time > limit) continue;
              const px = inBeats ? beatToX(v.beat + pt.time) : ((t0 + pt.time - viewStart) / viewSpan) * w;
              const py = Math.max(prTop + 2, Math.min(prH - 2, keyY(baseKey + pt.cents / 100) + rowH * 0.5));
              c.beginPath();
              c.arc(px, py, 2.1, 0, Math.PI * 2);
              c.fill();
            }
          }
          if (clippedHi || clippedLo) {
            c.setLineDash([]);
            c.fillStyle = "#fb7185";
            c.font = '9px "Cascadia Mono", Consolas, monospace';
            const mx = (coords[0][0] + coords[coords.length - 1][0]) * 0.5;
            if (clippedHi) c.fillText("▲", mx - 4, prTop + 9);
            if (clippedLo) c.fillText("▼", mx - 4, prH - 4);
          }
        }
        c.restore();
      };

      const hasPadBends = !!(isDrum && ch._padCurves?.size);
      if (ch._modPitchBend || hasPadBends) {
        drawBendPass(
          (v) => (isDrum ? ch._keyMap?.get(v.key)?.pitchBend || null : ch._modPitchBend),
          "#67e8f9",
          true,
          false,
        );
        c.save();
        c.strokeStyle = color(id);
        c.globalAlpha = ch.mute ? 0.35 : 0.72;
        c.lineWidth = 1.1;
        for (let k = startIdx; k < notes.length; k++) {
          const v = notes[k];
          if (v.beat > endBeat) break;
          if (v.beat + v.duration_beats < startBeat) continue;
          const sx = beatToX(v.beat);
          const length = Math.max(2, beatToX(v.beat + v.duration_beats) - sx - 0.8);
          const effKey = isDrum ? v.key : v.key + (v.pitch_offset_cents || 0) / 100;
          const ny = keyY(effKey) + (rowH - noteH) * 0.5;
          c.beginPath();
          c.roundRect(sx, ny, length, noteH, Math.min(2.5, noteH * 0.35));
          c.stroke();
        }
        c.restore();
      }
      if (ch._hasBend) drawBendPass((v) => v.bend, "#ffe599", false, true);

      c.restore(); // end gutter clip

      // Solid sticky left piano/drum gutter
      c.save();
      c.globalAlpha = 1;
      c.fillStyle = "#0d1017";
      c.fillRect(0, prTop, gutterW, prH - prTop);
      c.fillStyle = "rgba(255,255,255,0.1)";
      c.fillRect(gutterW - 1, prTop, 1, prH - prTop);
      c.font = '9.5px "Cascadia Mono", Consolas, monospace';

      if (isDrum) {
        for (const k of drumKeys) {
          const y = keyY(k);
          const meta = ch._keyMap?.get(k);
          const lbl = meta ? meta.name : pitch(k);
          c.fillStyle = "rgba(255,255,255,0.06)";
          c.fillRect(0, Math.floor(y + rowH), gutterW, 1);
          const ly = y + rowH * 0.5;
          if (ly < prTop + 5 || ly > prH - 4) continue;
          c.fillStyle = meta ? "#dce2ee" : "#8791a6";
          const maxCh = Math.max(4, Math.floor((gutterW - 8) / 5.8));
          const shortLbl = lbl.length > maxCh ? lbl.slice(0, maxCh - 1) + "…" : lbl;
          c.fillText(shortLbl, 5, ly + 3.2);
          if (meta?.choke && rowH >= 18) {
            c.fillStyle = "#f4be64";
            c.fillRect(1, y + 2, 2, rowH - 4);
          }
        }
      } else {
        const stepSemis = rowH >= 14 ? 1 : rowH >= 7 ? 2 : rowH >= 4 ? 4 : 12;
        let lastLabelY = prTop - 20;
        for (let k = rHi; k >= rLo; k--) {
          const y = keyY(k);
          const isBlack = blackKeys.has(k % 12);
          const isC = k % 12 === 0;
          c.fillStyle = isBlack ? "#111520" : "#1c2230";
          c.fillRect(0, y, isBlack ? gutterW * 0.62 : gutterW - 1, Math.max(1, rowH - 0.5));
          if (stepSemis > 1 && !isC && (k - rLo) % stepSemis !== 0) continue;
          const ly = y + rowH * 0.5;
          if (ly < prTop + 6 || ly - lastLabelY < 13 || ly > prH - 6) continue;
          lastLabelY = ly;
          c.fillStyle = isC ? "#eef1f7" : "#8e98ad";
          c.fillText(pitch(k), 4, ly + 3.5);
        }
      }
      c.restore();

      if (exprH > 0) {
        c.save();
        c.globalAlpha = 1;
        c.fillStyle = "#0a0d13";
        c.fillRect(0, prH, w, exprH);
        c.fillStyle = "rgba(255,255,255,0.1)";
        c.fillRect(0, prH, w, 1);
        const eTop = prH + 6,
          eBot = h - 5,
          eSpan = Math.max(6, eBot - eTop);

        if (exprMode === "vel") {
          c.strokeStyle = "rgba(186,197,225,0.1)";
          c.beginPath();
          c.moveTo(0, eTop + eSpan * 0.5);
          c.lineTo(w, eTop + eSpan * 0.5);
          c.stroke();
          for (let k = startIdx; k < notes.length; k++) {
            const v = notes[k];
            if (v.beat > endBeat) break;
            if (v.beat + v.duration_beats < startBeat) continue;
            const sx = beatToX(v.beat);
            const vy = eBot - Math.max(0, Math.min(1, v.velocity)) * eSpan;
            c.strokeStyle = color(id) + "cc";
            c.lineWidth = 2;
            c.beginPath();
            c.moveTo(sx + 1, eBot);
            c.lineTo(sx + 1, vy);
            c.stroke();
            c.fillStyle = color(id);
            c.beginPath();
            c.arc(sx + 1, vy, 2.3, 0, Math.PI * 2);
            c.fill();
          }
        } else if (exprMode === "pan") {
          const midY = eTop + eSpan * 0.5;
          c.strokeStyle = "rgba(186,197,225,0.16)";
          c.beginPath();
          c.moveTo(0, midY);
          c.lineTo(w, midY);
          c.stroke();
          for (let k = startIdx; k < notes.length; k++) {
            const v = notes[k];
            if (v.beat > endBeat) break;
            if (v.beat + v.duration_beats < startBeat) continue;
            const sx = beatToX(v.beat);
            const py = midY - Math.max(-1, Math.min(1, v.pan || 0)) * (eSpan * 0.48);
            c.strokeStyle = "#60a5facc";
            c.lineWidth = 2;
            c.beginPath();
            c.moveTo(sx + 1, midY);
            c.lineTo(sx + 1, py);
            c.stroke();
            c.fillStyle = "#60a5fa";
            c.beginPath();
            c.arc(sx + 1, py, 2.2, 0, Math.PI * 2);
            c.fill();
          }
        } else if (exprMode.startsWith("env:")) {
          const env = ch._noteEnvs?.find((e) => e.id === exprMode.slice(4));
          if (env) {
            const range = Math.max(1e-9, env.max - env.min);
            const envY = (val) => eBot - Math.max(0, Math.min(1, (val - env.min) / range)) * eSpan;
            for (let k = startIdx; k < notes.length; k++) {
              const v = notes[k];
              if (v.beat > endBeat) break;
              if (v.beat + v.duration_beats < startBeat) continue;
              if (env.padIdx != null && ch._keyMap?.get(v.key)?.padIdx !== env.padIdx) continue;
              const t0 = seconds(v.beat);
              const durSec = Math.max(1e-5, seconds(v.beat + v.duration_beats) - t0);
              const pts = [0];
              for (const pt of env.points) if (pt.beat > 0 && pt.beat < durSec) pts.push(pt.beat);
              pts.push(durSec);
              const coords = pts.map((off) => [
                ((t0 + off - viewStart) / viewSpan) * w,
                envY(evalBreakpointsBinary(env.points, off)),
              ]);
              if (coords.length >= 2) {
                c.beginPath();
                c.moveTo(coords[0][0], eBot);
                for (const [px, py] of coords) c.lineTo(px, py);
                c.lineTo(coords[coords.length - 1][0], eBot);
                c.closePath();
                c.fillStyle = "rgba(110,231,183,0.16)";
                c.fill();
                c.beginPath();
                c.moveTo(coords[0][0], coords[0][1]);
                for (let j = 1; j < coords.length; j++) c.lineTo(coords[j][0], coords[j][1]);
                c.strokeStyle = "#6ee7b7";
                c.lineWidth = 1.4;
                c.stroke();
              }
            }
          }
        }
        c.font = '9.5px "Cascadia Mono", Consolas, monospace';
        const stripLabel =
          exprMode === "vel"
            ? "力度"
            : exprMode === "pan"
              ? "声像"
              : ch._noteEnvs?.find((e) => e.id === exprMode.slice(4))?.label || exprMode.slice(4);
        const slw = c.measureText(stripLabel).width + 8;
        c.fillStyle = "rgba(10,13,19,0.88)";
        c.beginPath();
        c.roundRect(3, prH + 3, slw, 13, 3);
        c.fill();
        c.fillStyle = "#9aa4b8";
        c.fillText(stripLabel, 7, prH + 12.5);
        c.restore();
      }
      return;
    }

    const size = pitched
      ? Math.min(7.5, Math.max(2, unit / spanSemis + 1.4))
      : Math.min(16, unit * 0.68);
    const startIdx = lowerBoundNotes(notes, startBeat - (ch._maxDur || 4));
    for (let k = startIdx; k < notes.length; k++) {
      const v = notes[k];
      if (v.beat > endBeat) break;
      if (v.beat + v.duration_beats < startBeat) continue;
      const sx = beatToX(v.beat);
      const ex = beatToX(v.beat + v.duration_beats);
      const length = Math.max(1.2, ex - sx - 0.6);
      const y = pitched ? mid + (0.5 - (v.key - lo) / (hi - lo)) * (unit - size - 2) : mid;
      c.globalAlpha = (0.36 + 0.64 * v.velocity) * (ch.mute ? 0.4 : 1);
      if (length < 3) {
        c.fillRect(sx, y - size / 2, length, size);
      } else {
        c.beginPath();
        c.roundRect(sx, y - size / 2, length, size, 1.5);
        c.fill();
      }
      if (v.bend?.points?.length) {
        c.save();
        c.fillStyle = "#ffe599";
        c.globalAlpha = ch.mute ? 0.45 : 0.95;
        c.fillRect(sx, y - size / 2, Math.max(1.5, length), 1.5);
        c.restore();
      }
    }
  });
}

function updateLoopBrace() {
  const brace = $("#loopBrace");
  if (!brace) return;
  const active = hasLoopRegion();
  brace.hidden = !active;
  const badge = $("#loopBadge");
  if (badge) {
    badge.hidden = !active;
    if (active) {
      const b1 = Math.max(1, Math.floor((musical(loopStart).beat * den) / (4 * num)) + 1);
      const b2 = Math.max(b1, Math.round((musical(loopEnd).beat * den) / (4 * num)));
      badge.textContent = "B" + b1 + "–B" + b2 + " ×";
    }
  }
  if (!active) return;
  const l = ((loopStart - viewStart) / viewSpan) * 100;
  const r = ((loopEnd - viewStart) / viewSpan) * 100;
  brace.style.left = l + "%";
  brace.style.width = Math.max(0.4, r - l) + "%";
  brace.classList.toggle("armed", typeof loop !== "undefined" && !!loop);
}

function updateMinimapBox() {
  const vp = $("#viewport");
  if (!vp) return;
  const zoomed = viewSpan < D * 0.999;
  vp.classList.toggle("full", !zoomed);
  vp.style.left = (viewStart / D) * 100 + "%";
  vp.style.width = (viewSpan / D) * 100 + "%";
  const mult = D / viewSpan;
  $("#zfit").textContent = mult < 1.05 ? "100%" : mult < 10 ? mult.toFixed(1) + "×" : Math.round(mult) + "×";
  $("#zout").disabled = !zoomed;
  $("#zin").disabled = viewSpan <= minSpan * 1.01;
  $("#follow").classList.toggle("dim", !zoomed);
}

function ruler() {
  const viewEnd = viewStart + viewSpan;
  const rw = $(".ruler").clientWidth || 1000;
  const visibleSecs = [];
  for (const [name, a, b, isTail] of sectionList) {
    if (b <= viewStart || a >= viewEnd) continue;
    const rawLeft = ((a - viewStart) / viewSpan) * 100;
    const rawRight = ((b - viewStart) / viewSpan) * 100;
    const visLeft = Math.max(0, rawLeft);
    const visWidth = Math.max(0, Math.min(100, rawRight) - visLeft);
    const visPx = (visWidth / 100) * rw;
    visibleSecs.push(
      '<span class="' +
        (isTail ? "tail-sec" : "") +
        '" data-sa="' +
        a +
        '" data-sb="' +
        b +
        '" title="' +
        escapeText(name) +
        '（双击缩放；Shift+双击循环此段落）" style="left:' +
        visLeft +
        "%;width:" +
        visWidth +
        '%">' +
        (visPx >= 34 ? escapeText(name) : "") +
        "</span>",
    );
  }
  $(".marks").innerHTML = visibleSecs.join("");
  $(".marks").hidden = !sectionList.length;
  $("#scale").style.height = sectionList.length ? "38px" : "22px";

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
      const bm = barMetricsFor(i + 1);
      const lufsTag =
        pxPerBar >= 68 && bm && Number.isFinite(bm.lufs)
          ? '<em class="bar-lufs">' + bm.lufs.toFixed(1) + "</em>"
          : "";
      text += '<span style="left:' + (px / w) * 100 + '%">' + (i + 1) + lufsTag + "</span>";
      lastX = px;
    }
    if (showBeats) {
      for (let j = 1; j < num; j++) {
        const tb = seconds(i * barSize + (j * 4) / den);
        const bx = ((tb - viewStart) / viewSpan) * w;
        if (bx >= 0 && bx <= w && bx - lastX >= 32) {
          text += '<span class="sub" style="left:' + (bx / w) * 100 + '%">' + (i + 1) + "." + (j + 1) + "</span>";
          lastX = bx;
        }
      }
    }
  }
  if (segments.length > 1) {
    for (let si = 1; si < segments.length; si++) {
      const seg = segments[si];
      const tx = ((seg.time_start_sec - viewStart) / viewSpan) * w;
      if (tx >= 0 && tx <= w) {
        const tag =
          seg.curve === "linear" && seg.bpm_end !== seg.bpm_start
            ? Math.round(seg.bpm_start) + "→" + Math.round(seg.bpm_end) + " BPM"
            : Math.round(seg.bpm_start) + " BPM";
        text += '<span class="tempo-tag" style="left:' + (tx / w) * 100 + '%">' + tag + "</span>";
      }
    }
  }
  // Peak hotspot flag on zoomed ruler
  const pkSec = telemetry?.peakLocation?.seconds;
  if (Number.isFinite(pkSec) && pkSec >= viewStart && pkSec <= viewEnd) {
    const px = ((pkSec - viewStart) / viewSpan) * w;
    const pkDb = telemetry.peakLocation.value_dbtp;
    const hot = Number.isFinite(pkDb) && pkDb > -1.0;
    text +=
      '<span class="peak-flag ' +
      (hot ? "hot" : "") +
      '" style="left:' +
      (px / w) * 100 +
      '%">PK ' +
      fixed(pkDb, 1) +
      "</span>";
  }
  $(".numbers").innerHTML = text;
  updateLoopBrace();
}

function paintVisibleRows() {
  const container = $("#rows");
  const rect = container.getBoundingClientRect();
  const topLim = rect.top - 120;
  const botLim = rect.bottom + 120;
  for (const canvas of all("#rows .lane canvas")) {
    const r = canvas.getBoundingClientRect();
    if (innerWidth > 860 && (r.bottom < topLim || r.top > botLim)) continue;
    paint(canvas);
  }
}

function paintSingleTrack(id) {
  const row = $('[data-track="' + CSS.escape(id) + '"]');
  const cv = row?.querySelector(".lane > canvas");
  if (cv) paint(cv);
}

let rafDraw = 0;
let needFullViewport = false;
function flushDraw() {
  rafDraw = 0;
  if (needFullViewport) {
    needFullViewport = false;
    renderViewport();
  } else {
    paintVisibleRows();
  }
}
function scheduleDraw() {
  needFullViewport = true;
  if (!rafDraw) rafDraw = requestAnimationFrame(flushDraw);
}
function scheduleVisibleRows() {
  if (!rafDraw) rafDraw = requestAnimationFrame(flushDraw);
}

function renderViewport() {
  const gap = $("#rows").offsetWidth - $("#rows").clientWidth;
  for (const s of ["#master", "#scale", "#head"]) $(s).style.marginRight = gap + "px";
  updateMinimapBox();
  ruler();
  paintVisibleRows();
  if (typeof syncHeads === "function") syncHeads(position());
}

function draw() {
  const gap = $("#rows").offsetWidth - $("#rows").clientWidth;
  for (const s of ["#master", "#scale", "#head"]) $(s).style.marginRight = gap + "px";
  paintMaster();
  renderViewport();
}
