let ctx,
  source,
  gain,
  offset = 0,
  epoch = 0,
  pos = 0,
  seq = 0,
  loop = false,
  running = false;
// Retain the master and at most one audition buffer between switches.
const decoded = new Map();
function decode(n) {
  if (!decoded.has(n)) {
    for (const id of decoded.keys()) if (id !== "master") decoded.delete(id);
    const text = $("#audio-" + audio.get(n).index).textContent;
    const raw = atob(text),
      bytes = new Uint8Array(raw.length);
    for (let i = 0; i < bytes.length; i++) bytes[i] = raw.charCodeAt(i);
    decoded.set(n, ctx.decodeAudioData(bytes.buffer));
  }
  return decoded.get(n);
}
function position() {
  if (!source || !running) return pos;
  const t = offset + ctx.currentTime - epoch;
  return Math.max(0, loop ? t % D : Math.min(D, t));
}
function stop() {
  pos = position();
  seq++;
  running = false;
  if (source) {
    source.onended = null;
    gain.gain.cancelScheduledValues(ctx.currentTime);
    gain.gain.setTargetAtTime(0, ctx.currentTime, 0.002);
    source.stop(ctx.currentTime + 0.013);
    source = null;
  }
  $("#play").innerHTML = I("play", 19);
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
    const buf = await decode(n);
    if (id !== seq) return;
    source = ctx.createBufferSource();
    source.buffer = buf;
    source.loop = loop;
    gain = ctx.createGain();
    source.connect(gain);
    gain.connect(ctx.destination);
    epoch = ctx.currentTime;
    offset = pos;
    gain.gain.setValueAtTime(0, epoch);
    gain.gain.linearRampToValueAtTime(1, epoch + 0.003);
    source.onended = () => {
      if (id === seq) {
        source = null;
        stop();
        pos = 0;
      }
    };
    source.start(epoch, offset);
  } catch (e) {
    decoded.delete(n);
    if (id === seq) {
      source = null;
      stop();
      console.error(e);
      $("#message").textContent = "无法播放 " + label(n) + "，请检查浏览器的 FLAC 支持";
    }
  }
}
function seek(t) {
  const was = running;
  stop();
  pos = Math.min(D - 0.001, Math.max(0, t));
  if (was) play();
}
function audition(n) {
  const was = running;
  stop();
  audioName = n === audioName ? "master" : n;
  if (!was && audioName !== "master") {
    const a = audio.get(n).wave,
      first = a.findIndex((v) => v > 1);
    if (first >= 0 && !a[Math.floor((pos / D) * a.length)])
      pos = Math.max(0, (first * D) / a.length - 0.04);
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
  if (source) {
    offset = pos;
    epoch = ctx.currentTime;
    source.loop = loop;
  }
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
  if (e.code === "Space") {
    e.preventDefault();
    if (!e.repeat) toggle();
  }
  if (e.key === "Escape" && audioName !== "master") audition("master");
  if (e.target.tagName === "SELECT") return;
  if (e.code === "Home") seek(0);
  if (e.code === "KeyL" && !e.repeat) $("#loop").click();
  if (e.key === "ArrowLeft" || e.key === "ArrowRight") {
    e.preventDefault();
    seek(seconds(Math.max(0, musical(position()).beat + ((e.key === "ArrowLeft" ? -1 : 1) * 4) / den)));
  }
});
document.addEventListener("click", (e) => {
  const el = e.target.closest("button");
  if (!el) return;
  const { fold: i, pick: n, solo: s, tab: t, b } = el.dataset;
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
  if (s) {
    if (s !== chosen) info(s);
    audition(s);
  }
  if (t) {
    tab = t;
    details();
  }
  if (b != null) seek(seconds(+b));
});
const tip = $("#tip");
function target(e) {
  const el = e.target.closest(".lane,.ruler");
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
  return { n, time: Math.min(D, Math.max(0, ((e.clientX - left) / width) * D)) };
}
$("#timeline").addEventListener("pointerdown", (e) => {
  const z = target(e);
  if (!z || e.button !== 0) return;
  e.target.setPointerCapture(e.pointerId);
  if (z.n && z.n !== chosen) info(z.n);
  seek(z.time);
});
$("#timeline").addEventListener("pointermove", (e) => {
  const z = target(e);
  if (!z) {
    tip.textContent = "";
    return;
  }
  const { n, time } = z,
    b = musical(time).beat;
  if (e.target.hasPointerCapture(e.pointerId)) seek(time);
  const note = channels.get(n)?.source?.notes?.find((v) => b >= v.beat && b < v.beat + v.duration_beats);
  tip.textContent =
    (n ? label(n) + " · " : "") + bar(b) + " / " + clock(time) + (note ? " · " + pitch(note.key) : "");
  tip.style.left = Math.min(innerWidth - tip.offsetWidth - 10, e.clientX + 13) + "px";
  tip.style.top = Math.max(4, e.clientY - 38) + "px";
});
$("#timeline").onpointerleave = () => (tip.textContent = "");
function tick() {
  const t = position();
  if (tick.last !== t) {
    const { beat, bpm } = musical(t);
    $("time").textContent = clock(t);
    $("#beat").textContent = bar(beat) + " / " + p.bars;
    $("#bpm").textContent = +bpm.toFixed(1);
    $("#timeline").style.setProperty("--pos", (100 * t) / D + "%");
    tick.last = t;
  }
  requestAnimationFrame(tick);
}
info(chosen);
refresh();
tick();
new ResizeObserver(draw).observe($("#rows"));
