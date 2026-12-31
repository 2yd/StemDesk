#!/usr/bin/env node
// Headless Node.js smoke & regression test for `desk view` v2 HTML bundles and single-file exports.
// Usage: node view_js_smoke.mjs <path-to-view.html> [--expect-only-bus=<PrunedBusId>]
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import vm from "node:vm";

const args = process.argv.slice(2);
const htmlPath = args.find((a) => !a.startsWith("--"));
const expectOnlyBusArg = args.find((a) => a.startsWith("--expect-only-bus="));
const expectOnlyBus = expectOnlyBusArg ? expectOnlyBusArg.slice("--expect-only-bus=".length) : null;

if (!htmlPath) {
  console.error("Usage: node view_js_smoke.mjs <path-to-view.html> [--expect-only-bus=<Bus>]");
  process.exit(2);
}

const html = fs.readFileSync(htmlPath, "utf8");
const baseDir = path.dirname(path.resolve(htmlPath));

// 1. Extract embedded JSON data and inline application JS
const dataMatch = html.match(/<script type="application\/json" id="data">([\s\S]*?)<\/script>/);
assert.ok(dataMatch, "Missing <script id='data'> payload");
const dataRaw = dataMatch[1];
const dataObj = JSON.parse(dataRaw);

const inlineAudio = new Map();
for (const m of html.matchAll(/<script type="audio\/flac" id="audio-(\d+)">([\s\S]*?)<\/script>/g)) {
  inlineAudio.set("audio-" + m[1], m[2]);
}

const appScriptMatch = html.match(/<script>\n([\s\S]*?)\n<\/script><\/body><\/html>/);
assert.ok(appScriptMatch, "Missing inline application <script>");
const appSource = appScriptMatch[1];

// Verify JS syntax first (catches parse errors in core/canvas/inspector/app)
new vm.Script(appSource, { filename: path.basename(htmlPath) + "#inline.js" });

// 2. Build lightweight DOM / Canvas / WebAudio sandbox
class MockClassList {
  constructor(el) {
    this._el = el;
    this._set = new Set();
  }
  _syncFromAttr(str) {
    this._set = new Set(String(str || "").split(/\s+/).filter(Boolean));
  }
  add(...cs) {
    for (const c of cs) if (c) this._set.add(c);
  }
  remove(...cs) {
    for (const c of cs) this._set.delete(c);
  }
  toggle(c, force) {
    if (force === undefined) {
      if (this._set.has(c)) {
        this._set.delete(c);
        return false;
      }
      this._set.add(c);
      return true;
    }
    if (force) this._set.add(c);
    else this._set.delete(c);
    return !!force;
  }
  contains(c) {
    return this._set.has(c);
  }
}

function createCanvasCtx() {
  const calls = [];
  return {
    calls,
    fillStyle: "",
    strokeStyle: "",
    lineWidth: 1,
    globalAlpha: 1,
    font: "",
    textAlign: "left",
    lineCap: "butt",
    lineJoin: "miter",
    save() {},
    restore() {},
    scale() {},
    setTransform() {},
    clearRect() {},
    beginPath() {},
    closePath() {},
    clip() {},
    rect() {},
    moveTo() {},
    lineTo() {},
    arc() {},
    roundRect() {},
    fill() {
      calls.push("fill");
    },
    stroke() {
      calls.push("stroke");
    },
    fillRect() {
      calls.push("fillRect");
    },
    fillText(t) {
      calls.push("text:" + t);
    },
    setLineDash() {},
    measureText(s) {
      return { width: String(s || "").length * 6 };
    },
    createLinearGradient() {
      return { addColorStop() {} };
    },
  };
}

class MockElement {
  constructor(tag, id = "") {
    this.tagName = tag.toUpperCase();
    this.id = id;
    this.dataset = {};
    this.style = {
      setProperty() {},
    };
    this.classList = new MockClassList(this);
    this.attributes = {};
    this.hidden = false;
    this.disabled = false;
    this.value = "";
    this.open = false;
    this.scrollTop = 0;
    this.offsetWidth = 1000;
    this.clientWidth = 1000;
    this.clientHeight = 420;
    this.width = 0;
    this.height = 0;
    this._innerHTML = "";
    this._textContent = "";
    this._listeners = new Map();
    this._ctx = tag === "canvas" ? createCanvasCtx() : null;
  }
  set innerHTML(v) {
    this._innerHTML = String(v);
  }
  get innerHTML() {
    return this._innerHTML;
  }
  set textContent(v) {
    this._textContent = String(v);
  }
  get textContent() {
    return this._textContent;
  }
  setAttribute(k, v) {
    this.attributes[k] = String(v);
  }
  getAttribute(k) {
    return this.attributes[k] ?? null;
  }
  addEventListener(type, fn) {
    if (!this._listeners.has(type)) this._listeners.set(type, []);
    this._listeners.get(type).push(fn);
  }
  dispatchEvent(ev) {
    for (const fn of this._listeners.get(ev.type) || []) fn(ev);
  }
  click() {
    if (typeof this.onclick === "function") this.onclick({ target: this, stopPropagation() {}, preventDefault() {} });
  }
  getBoundingClientRect() {
    return { left: 0, top: 0, width: 960, height: 180, bottom: 180, right: 960 };
  }
  getContext() {
    return this._ctx || createCanvasCtx();
  }
  querySelector(sel) {
    if (sel.includes("canvas")) return new MockElement("canvas");
    return null;
  }
  querySelectorAll() {
    return [];
  }
  closest() {
    return null;
  }
  scrollIntoView() {}
  setPointerCapture() {}
  hasPointerCapture() {
    return false;
  }
  insertAdjacentHTML() {}
  remove() {}
  focus() {}
  blur() {}
}

function createSandbox(dataJsonStr, extraAudioDurationMap = null) {
  const elements = new Map();
  const getEl = (sel) => {
    if (sel === "#data") {
      const e = new MockElement("script", "data");
      e.textContent = dataJsonStr;
      return e;
    }
    if (sel.startsWith("#audio-")) {
      const key = sel.slice(1);
      if (inlineAudio.has(key)) {
        const e = new MockElement("script", key);
        e.textContent = inlineAudio.get(key);
        return e;
      }
      return null;
    }
    if (!elements.has(sel)) {
      const tag = sel.includes("canvas") ? "canvas" : sel === "aside" ? "aside" : sel === "time" ? "time" : "div";
      elements.set(sel, new MockElement(tag, sel.replace(/^[#.]/, "")));
    }
    return elements.get(sel);
  };

  let mockNowSec = 0;
  const startedSources = [];
  let suspendedCount = 0;
  let resumedCount = 0;
  const scheduledTimeouts = [];
  const docListeners = new Map();

  class MockAudioContext {
    constructor() {
      this.state = "suspended";
    }
    get currentTime() {
      return mockNowSec;
    }
    async resume() {
      this.state = "running";
      resumedCount++;
    }
    async suspend() {
      this.state = "suspended";
      suspendedCount++;
    }
    createGain() {
      return {
        gain: {
          setValueAtTime() {},
          linearRampToValueAtTime() {},
          cancelScheduledValues() {},
          setTargetAtTime() {},
        },
        connect() {},
        disconnect() {},
      };
    }
    createChannelSplitter() {
      return { connect() {}, disconnect() {} };
    }
    createAnalyser() {
      return {
        fftSize: 1024,
        getFloatTimeDomainData(arr) {
          arr.fill(0.25);
        },
        connect() {},
      };
    }
    createBufferSource() {
      const src = {
        buffer: null,
        loop: false,
        loopStart: 0,
        loopEnd: 0,
        onended: null,
        connect() {},
        disconnect() {},
        start(when, off, dur) {
          startedSources.push({ when, off, dur, loop: this.loop, loopStart: this.loopStart, loopEnd: this.loopEnd, buf: this.buffer });
        },
        stop() {},
      };
      return src;
    }
    async decodeAudioData(arrayBuf) {
      const dur = extraAudioDurationMap?.get(arrayBuf.byteLength) ?? 1.0;
      return { duration: dur, sampleRate: 48000, numberOfChannels: 2 };
    }
  }

  const head = {
    appendChild(scriptEl) {
      if (scriptEl.src) {
        const target = path.resolve(baseDir, scriptEl.src);
        const js = fs.readFileSync(target, "utf8");
        vm.runInContext(js, ctxObj);
      }
    },
  };

  const sandbox = {
    console,
    Math,
    Number,
    String,
    Array,
    Object,
    Map,
    Set,
    BigInt,
    Uint8Array,
    Float32Array,
    Promise,
    Error,
    atob: (s) => Buffer.from(s, "base64").toString("binary"),
    btoa: (s) => Buffer.from(s, "binary").toString("base64"),
    devicePixelRatio: 2,
    innerWidth: 1440,
    scrollY: 0,
    scrollTo() {},
    scrollBy() {},
    CSS: { escape: (s) => String(s).replace(/([^a-zA-Z0-9_-])/g, "\\$1") },
    ResizeObserver: class {
      observe() {}
    },
    AudioContext: MockAudioContext,
    requestAnimationFrame(fn) {
      sandbox._lastRaf = fn;
      return 1;
    },
    setTimeout(fn, ms) {
      const id = scheduledTimeouts.length + 1;
      scheduledTimeouts.push({ id, fn, ms, cleared: false });
      return id;
    },
    clearTimeout(id) {
      const t = scheduledTimeouts[id - 1];
      if (t) t.cleared = true;
    },
    document: {
      title: "",
      head,
      body: new MockElement("body"),
      documentElement: new MockElement("html"),
      querySelector: getEl,
      querySelectorAll: () => [],
      createElement: (tag) => new MockElement(tag),
      addEventListener(type, fn) {
        if (!docListeners.has(type)) docListeners.set(type, []);
        docListeners.get(type).push(fn);
      },
    },
    addEventListener() {},
  };
  sandbox.window = sandbox;

  const ctxObj = vm.createContext(sandbox);
  // Expose internal bindings for assertions
  const wrapped =
    appSource +
    "\n;window.__test = { p, D, channels, audio, groups, names, allNames, info, details, refresh, draw, paint, paintAutoCanvas, play, stop, seek, audition, setLoopRegion, clearLoopRegion, tick, hashStep, evalLfoUnit, evalBreakpointsBinary, renderClapCard, renderFxCard, renderModularCards, renderStackCards, extractChannelAutomations, renderEqResponseSvg, renderMacroPanel, decoded, getState: () => ({ chosen, tab, mode, audioName, loop, running, pos, loopStart, loopEnd, lastLoopCycle }), setTab: (t) => { tab = t; }, setLoop: (v) => { loop = v; }, setAudioName: (v) => { audioName = v; }, setPos: (v) => { pos = v; }, setMode: (m) => { mode = m; } };";
  vm.runInContext(wrapped, ctxObj, { filename: path.basename(htmlPath) + "#runtime.js" });

  return {
    sandbox,
    elements,
    startedSources,
    scheduledTimeouts,
    docListeners,
    setNow: (s) => {
      mockNowSec = s;
    },
    getSuspended: () => suspendedCount,
    getResumed: () => resumedCount,
    T: sandbox.__test,
  };
}

// 3. Boot viewer against actual exported HTML
const env = createSandbox(dataRaw);
const { T, elements } = env;

assert.ok(T.channels.has("master"), "Master channel must exist");

// Exercise EVERY channel and EVERY inspector tab without crashing
for (const id of T.allNames) {
  T.info(id);
  for (const tabName of ["source", "fx", "macros", "autos", "events", "routing"]) {
    T.setTab(tabName);
    T.details();
  }
}

// Phase 2 checks: Sends-only (`output: null`), recursive FX containers, Dynamic EQ, Native Macros
{
  // Synthetic recursive containers + Dynamic EQ + Native Macros checks (always run regardless of input HTML)
  const parHtml = T.renderFxCard("master", {
    id: "par_rack",
    fx_type: "parallel",
    bypass: false,
    wet: 1.0,
    kind: {
      kind: "parallel",
      dry_db: -6.0,
      branches: [
        { id: "crush", gain: -3.0, pan: -0.25, mute: false, phase_invert: true, fx: [{ id: "sat", fx_type: "saturate", bypass: false, wet: 1.0, kind: { kind: "saturate", drive: 8.0, trim: -2.0, mode: "tanh", oversample: 2 } }] },
        { id: "clean", gain: 0.0, pan: 0.25, mute: false, phase_invert: false, fx: [] },
      ],
    },
  }, 0);
  assert.ok(parHtml.includes("fx-container") && parHtml.includes("fx-branch") && parHtml.includes("Ø Inv") && parHtml.includes("fx-nested"), "Parallel container must render recursive nested branches and phase-invert tag");

  const mbHtml = T.renderFxCard("master", {
    id: "mb1",
    fx_type: "multiband_split",
    bypass: false,
    wet: 1.0,
    kind: {
      kind: "multiband_split",
      low_hz: 165,
      high_hz: 2600,
      wet: 0.8,
      low: { id: "low", gain: 1.0, pan: 0, mute: false, phase_invert: false, fx: [] },
      mid: { id: "mid", gain: 0, pan: 0, mute: false, phase_invert: false, fx: [] },
      high: { id: "high", gain: 2.0, pan: 0, mute: false, phase_invert: false, fx: [] },
    },
  }, 1);
  assert.ok(mbHtml.includes("mb-xover") && mbHtml.includes("165 Hz") && mbHtml.includes("2.6k Hz"), "MultibandSplit container must render crossover header and band boxes");

  const msHtml = T.renderFxCard("master", {
    id: "ms1",
    fx_type: "mid_side",
    bypass: false,
    wet: 1.0,
    kind: {
      kind: "mid_side",
      mid: { gain: 0, mute: false, fx: [] },
      side: { gain: 1.5, mute: false, fx: [] },
    },
  }, 2);
  assert.ok(msHtml.includes("Mid") && msHtml.includes("Side") && msHtml.includes("fx-branch"), "MidSide container must render Mid and Side sections");

  const dynEqHtml = T.renderFxCard("master", {
    id: "deq1",
    fx_type: "dynamic_eq",
    bypass: false,
    wet: 1.0,
    sidechain: { source: { kind: "track", id: "GhostKey" }, tap: "dry" },
    kind: {
      kind: "dynamic_eq",
      detector: "rms",
      lookahead_ms: 4.0,
      oversample: 2,
      bands: [{ mode: "bell", hz: 320, q: 1.5, gain_db: 0, threshold_db: -20, range_db: -6, ratio: 4, knee_db: 6, attack_ms: 8, release_ms: 80, sc_hz: 320, sc_q: 1.5, bypass: false }],
    },
  }, 3);
  assert.ok(dynEqHtml.includes('class="plot eq-plot"') && dynEqHtml.includes("dyn-band") && dynEqHtml.includes("2× OS") && dynEqHtml.includes("SC · GhostKey"), "Dynamic EQ card must render dual curve SVG, band table, 2x OS badge, and sidechain tag");

  const macroHtml = T.renderMacroPanel("master", {
    drop_energy: { value: 0.75, bindings: [{ target: "tracks.Lead.gain", min: -6, max: 0, curve: "exp" }] },
  }, "pmacro:", "Project Macro");
  assert.ok(macroHtml.includes("macro-card") && macroHtml.includes("drop_energy") && macroHtml.includes("75%") && macroHtml.includes("exp"), "Native macro panel must render macro value bar and bindings");

  // Also verify live exported Phase 2 structures when present in dataObj
  for (const [tid, tr] of Object.entries(dataObj.tracks || {})) {
    if (tr.output === null) {
      assert.ok(T.groups.has("__none__") && T.groups.get("__none__").includes(tid), `Sends-only track ${tid} must be grouped under __none__`);
      assert.doesNotThrow(() => T.info("__none__"), "Calling info on __none__ virtual group must not throw");
      T.info(tid);
      assert.ok(elements.get("#summary").innerHTML.includes("Sends / SC only"), `Sends-only track ${tid} signal chain must show Sends / SC only`);
      T.setTab("routing");
      T.details();
      assert.ok(elements.get("#detail").innerHTML.includes("Sends / SC only"), `Sends-only track ${tid} routing tab must show Sends / SC only`);
    }
    if (tr.macros && Object.keys(tr.macros).length > 0) {
      T.info(tid);
      T.setTab("macros");
      T.details();
      assert.ok(elements.get("#detail").innerHTML.includes("macro-card"), `Track ${tid} macros tab must render macro-card`);
    }
  }
  if (dataObj.macros && Object.keys(dataObj.macros).length > 0) {
    T.info("master");
    T.setTab("macros");
    T.details();
    assert.ok(elements.get("#detail").innerHTML.includes("macro-card"), "Master macros tab must render project macro-cards");
  }
}

// Regression check #2: `--only` pruned parent bus click must NOT crash `info()`
if (expectOnlyBus) {
  assert.ok(!T.channels.has(expectOnlyBus), `Expected ${expectOnlyBus} to be pruned in --only export`);
  assert.doesNotThrow(() => T.info(expectOnlyBus), "Calling info() on pruned bus must not throw");
  const rowsHtml = elements.get("#rows").innerHTML;
  assert.ok(
    !rowsHtml.includes(`data-pick="${expectOnlyBus}"`),
    `Pruned bus ${expectOnlyBus} must not emit clickable data-pick`,
  );
}

// Regression check #3: External-tagged CanonicalPreset (SurgeFxp + macros, ClapState) in both Instrument & FX
const clapInstHtml = T.renderClapCard("master", {
  plugin: "org.surge-synth-team.surge-xt",
  preset: { SurgeFxp: { path: "/tmp/Lead_Pluck.fxp", macros: { M1: 0.75, Cutoff: 0.42 } } },
  params: { filter_mix: 0.5 },
});
assert.ok(clapInstHtml.includes("Lead_Pluck.fxp"), "CLAP instrument card must display SurgeFxp preset filename");
assert.ok(clapInstHtml.includes("Macros") && clapInstHtml.includes("M1"), "CLAP instrument card must render SurgeFxp macros");

const clapStateHtml = T.renderClapCard("master", {
  plugin: "com.u-he.Diva",
  preset: { ClapState: { path: "warm_pad.clap-preset" } },
  params: {},
});
assert.ok(clapStateHtml.includes("warm_pad.clap-preset"), "CLAP instrument card must display ClapState preset filename");

const clapFxHtml = T.renderFxCard("master", {
  id: "surge_fx",
  fx_type: "clap",
  bypass: false,
  wet: 1.0,
  kind: {
    kind: "clap",
    plugin: "Surge XT Effects",
    preset: { SurgeFxp: { path: "chorus.fxp", macros: { Depth: 0.6 } } },
    params: {},
  },
}, 0);
assert.ok(clapFxHtml.includes("chorus.fxp") && clapFxHtml.includes("Depth"), "CLAP FX card must display preset & macros");

// Regression check #4: Flat ModularNodeSpec::Lfo renders LFO SVG (not dead nd.spec branch)
const lfoModularHtml = T.renderModularCards("master", {
  polyphony: "poly",
  max_voices: 4,
  output: "osc1",
  nodes: {
    vib: { type: "lfo", shape: "triangle", rate: { beats: 0.5 }, center: 0, depth: 0.8, phase: 0, retrigger: false, seed: 0 },
    sg1__core: { type: "osc", wave: "saw", freq: 220 },
    sg1__filt: { type: "svf", input: "sg1__core", mode: "lp", hz: 1400, q: 0.707 },
  },
});
assert.ok(lfoModularHtml.includes('<svg class="plot"') && lfoModularHtml.includes("triangle"), "Flat modular LFO node must render SVG plot");
assert.ok(lfoModularHtml.includes("sg-group") && lfoModularHtml.includes("SUBGRAPH") && lfoModularHtml.includes("sg1"), "Subgraph sg__node cards must be grouped");

// An ADSR preview uses values at beat zero. The corresponding timeline lanes
// must remain accessible for both top-level and nested instruments.
{
  const id = "__adsr_test__";
  const stack = {
    voices: [[0, 1, 0]], harmonics: [1],
    attack: [[0, 4.25], [2, 8.75]],
    decay: { points: [{ beat: 0, value: 91 }, { beat: 2, value: 149 }] },
    sustain: [[0, 0], [1, 0.8]],
    release: { lfo: { center: 80, depth: 10, phase: 0.25, shape: "sine", rate: { beats: 1 } } },
  };
  const env = { type: "adsr", attack_ms: stack.attack, decay_ms: stack.decay, sustain: stack.sustain, release_ms: stack.release };
  const modular = { nodes: { env }, output: "env" };
  const previous = T.channels.get(id);
  for (const source of [
    { kind: "stack", spec: stack },
    { kind: "modular", spec: modular },
    { kind: "drum_rack", spec: { pads: [{ name: "Hit", modular }] } },
  ]) {
    const ch = { source };
    ch._autos = T.extractChannelAutomations(id, ch);
    T.channels.set(id, ch);
    const prefix = source.kind === "drum_rack" ? "src.pads.0.modular.nodes." : "src.node.";
    const card = source.kind === "stack" ? T.renderStackCards(id, stack) : T.renderModularCards(id, modular, prefix);
    assert.ok(!/NaN|Infinity|\[object Object\]|0,4\.25,2,8\.75/.test(card), source.kind + " must render finite ADSR coordinates and numeric knobs");
    const shape = card.match(/<polyline points="([^"]+)"/)?.[1];
    assert.ok(shape, source.kind + " missing ADSR plot");
    const vertices = shape.split(" ").map((xy) => xy.split(",").map(Number));
    assert.equal(vertices.length, 5, "ADSR plot must include all four stages");
    const baseline = vertices[0][1];
    assert.ok(vertices[1][1] < baseline && vertices.slice(2).every(([, y]) => y === baseline), "Zero sustain must return to the baseline");
    assert.ok(vertices.every(([x], i) => !i || x > vertices[i - 1][0]), "All ADSR stages need a visible span");
    assert.equal((card.match(/class="mini-plot"/g) || []).length, 4, "Show one curve per automated ADSR parameter");
    for (const value of ["4.25 ms", "91 ms", "0", "90 ms"]) {
      assert.ok(card.includes(">" + value + "</b>"), source.kind + " missing ADSR start value " + value);
    }
    assert.equal(ch._autos.length, 4);
    for (const lane of ch._autos) {
      assert.equal(lane.unit, lane.id.endsWith(".sustain") ? "" : "ms");
      assert.ok(card.includes('data-autopin="' + lane.rid + '"'), "Missing ADSR pin for " + lane.id);
    }
  }
  T.channels.delete(id);
  const flat = T.renderStackCards(id, { ...stack, attack: 5, decay: [[0, 120], [4, 120]], sustain: 0, release: 65 });
  assert.ok(flat.includes(">120 ms</b>") && flat.includes(">0</b>") && !flat.includes("inline-auto"), "Flat envelopes need only scalar knobs");
  if (previous) T.channels.set(id, previous);
}

// Regression check: Diffuser units & EQ frequency response SVG
const diffuserHtml = T.renderFxCard("master", {
  id: "diff1",
  fx_type: "diffuser",
  bypass: false,
  wet: 0.7,
  kind: { kind: "diffuser", stages: 4, low_hz: 180, freq_hz: 2400, spread: 0.6, haas_ms: 8.5 },
}, 0);
assert.ok(diffuserHtml.includes("2.4k Hz") && diffuserHtml.includes("8.5 ms"), "Diffuser FX must render Hz and ms units");

const eqHtml = T.renderFxCard("master", {
  id: "eq1",
  fx_type: "eq",
  bypass: false,
  wet: 1.0,
  kind: {
    kind: "eq",
    bands: [
      { mode: "hp", hz: 80, q: 0.707, db: 0, slope_db: 24 },
      { mode: "bell", hz: 2500, q: 1.4, db: 4.5, slope_db: 12 },
    ],
  },
}, 0);
assert.ok(eqHtml.includes('class="plot eq-plot"'), "EQ FX card must render biquad frequency response SVG");

// Regression check: S&H LFO hashStep matches Rust splitmix64(0 ^ 0*0x9E3779B97F4A7C15)
{
  const U64 = 0xffffffffffffffffn;
  let x = (0n + 0x9e3779b97f4a7c15n) & U64;
  x = ((x ^ (x >> 30n)) * 0xbf58476d1ce4e5b9n) & U64;
  x = ((x ^ (x >> 27n)) * 0x94d049bb133111ebn) & U64;
  x = (x ^ (x >> 31n)) & U64;
  const expected = 2 * (Number(x >> 11n) / 9007199254740992) - 1;
  assert.ok(Math.abs(T.hashStep(0, 0) - expected) < 1e-12, "hashStep must match Rust splitmix64");
}

// Regression check (PR #5 P3): First step-pair boundary parity with Rust eval_breakpoints
{
  const stepAtZero = [
    { beat: 0, value: -12, curve: "step" },
    { beat: 0, value: -3 },
  ];
  assert.ok(
    Math.abs(T.evalBreakpointsBinary(stepAtZero, 0) - -3) < 1e-12,
    "evalBreakpointsBinary([{0,-12,step},{0,-3}], 0) must equal -3 (matching Rust)"
  );
  assert.ok(
    Math.abs(T.evalBreakpointsBinary(stepAtZero, 1) - -3) < 1e-12,
    "evalBreakpointsBinary([{0,-12,step},{0,-3}], 1) must equal -3"
  );

  const stepAtFour = [
    { beat: 4, value: -12, curve: "step" },
    { beat: 4, value: -3, curve: "linear" },
    { beat: 8, value: 0, curve: "linear" },
  ];
  assert.ok(Math.abs(T.evalBreakpointsBinary(stepAtFour, 3.999) - -12) < 1e-12);
  assert.ok(Math.abs(T.evalBreakpointsBinary(stepAtFour, 4) - -3) < 1e-12);
  assert.ok(Math.abs(T.evalBreakpointsBinary(stepAtFour, 6) - -1.5) < 1e-12);
  assert.ok(Math.abs(T.evalBreakpointsBinary(stepAtFour, 8) - 0) < 1e-12);
}

// Check DrumRack & Per-Note Bend > +-6st if present in the exported project
for (const [tid, tr] of Object.entries(dataObj.tracks || {})) {
  const ch = T.channels.get(tid);
  if (tr.source?.kind === "drum_rack") {
    assert.ok(ch._isDrumMode && ch._drumKeys?.length > 0, `DrumRack ${tid} must enable pad-named drum mode`);
    T.info(tid);
    T.setTab("source");
    T.details();
    const detHtml = elements.get("#detail").innerHTML;
    assert.ok(detHtml.includes("pad-chip") && detHtml.includes("vis-card"), `DrumRack ${tid} inspector must render pad chips and modular vis-cards`);
  }
  const bigBendNote = (tr.source?.notes || []).find((n) => n.bend?.points?.some((pt) => Math.abs(pt.cents) >= 1200));
  if (bigBendNote) {
    const maxPt = Math.max(...bigBendNote.bend.points.map((pt) => pt.cents / 100));
    if (maxPt >= 12) {
      assert.ok(ch._noteHi >= bigBendNote.key + 12, `Track ${tid} must expand _noteHi for >= +1200ct bend without +-6st cap`);
    }
  }
}

// Regression check #1: Trimmed stem with offset === 0 re-triggers on loop cycle 1+!
{
  const trimmedMeta = { index: 99, playable: true, offset: 0, activeDuration: 0.4, wave: new Uint8Array([200, 100, 0, 0]) };
  T.audio.set("__trimmed_zero__", trimmedMeta);
  T.decoded.set("__trimmed_zero__", Promise.resolve({ duration: 0.4, sampleRate: 48000, numberOfChannels: 2 }));
  T.setAudioName("__trimmed_zero__");
  T.setLoop(true);
  T.setPos(0);
  env.setNow(0);
  await T.play();
  const startsAfterCycle0 = env.startedSources.length;
  assert.equal(startsAfterCycle0, 1, "Trimmed stem (offset=0) must start on cycle 0");
  assert.equal(env.startedSources[0].loop, false, "Trimmed stem shorter than D must not use native source.loop");

  // Advance past D into cycle 1 and run tick()
  env.setNow(T.D + 0.05);
  T.tick();
  await Promise.resolve();
  assert.equal(env.startedSources.length, 2, "Trimmed stem (offset=0) MUST re-trigger on loop cycle 1");

  // Advance into cycle 2 and run tick()
  env.setNow(T.D * 2 + 0.05);
  T.tick();
  await Promise.resolve();
  assert.equal(env.startedSources.length, 3, "Trimmed stem (offset=0) MUST re-trigger on loop cycle 2");

  // Stop & verify exiting solo to master while paused does NOT auto-play!
  T.stop();
  const startsWhenStopped = env.startedSources.length;
  T.info("master");
  T.audition("master");
  await Promise.resolve();
  assert.equal(T.getState().running, false, "Exiting solo to master while paused must NOT auto-play");
  assert.equal(env.startedSources.length, startsWhenStopped, "No audio source should start when exiting solo while paused");

  // Verify idle AudioContext suspend timer fires cleanly
  const pendingSuspend = env.scheduledTimeouts.filter((t) => !t.cleared && t.ms === 45);
  assert.ok(pendingSuspend.length > 0, "stop() must schedule idle AudioContext suspend");
  pendingSuspend.at(-1).fn();
  assert.ok(env.getSuspended() >= 1, "Idle AudioContext must suspend when paused");
}

// Regression check: Replaying after natural unlooped finish must work even if tick() fires while ctx.resume() is pending
{
  const fullMeta = { index: 100, playable: true, offset: 0, activeDuration: T.D, wave: new Uint8Array([200, 180, 120, 80]) };
  T.audio.set("__replay_test__", fullMeta);
  T.decoded.set("__replay_test__", Promise.resolve({ duration: T.D, sampleRate: 48000, numberOfChannels: 2 }));
  T.setAudioName("__replay_test__");
  T.setLoop(false);
  T.setPos(0);
  env.setNow(0.1);
  await T.play();
  const startsAfterFirstPlay = env.startedSources.length;
  assert.equal(T.getState().running, true, "First unlooped play must enter running state");

  // Play to completion and fire idle suspend
  env.setNow(0.1 + T.D + 0.05);
  T.tick();
  assert.equal(T.getState().running, false, "Natural end must stop playback");
  assert.equal(T.getState().pos, 0, "Natural end must reset playhead to 0");
  const pendingSuspend = env.scheduledTimeouts.filter((t) => !t.cleared && t.ms === 45);
  if (pendingSuspend.length > 0) pendingSuspend.at(-1).fn();

  // Click Play again and simulate an animation-frame tick() arriving while ctx.resume() is still pending
  const replayPromise = T.play();
  T.tick();
  await replayPromise;
  assert.equal(T.getState().running, true, "Replay after natural end must NOT be cancelled by mid-resume tick()");
  assert.equal(env.startedSources.length, startsAfterFirstPlay + 1, "Replay must start a fresh AudioBufferSourceNode");

  // Clicking Play/Pause mid-startup must cancel cleanly
  T.stop();
  const cancelPromise = T.play();
  T.stop();
  await cancelPromise;
  assert.equal(T.getState().running, false, "Stopping during async play() startup must cancel cleanly");
}

// Regression check: Loop Brace (loopStart..loopEnd) updates state cleanly
{
  const a = T.D * 0.25;
  const b = T.D * 0.75;
  T.setLoopRegion(a, b, true);
  assert.ok(Math.abs(T.getState().loopStart - a) < 1e-6);
  assert.ok(Math.abs(T.getState().loopEnd - b) < 1e-6);
  assert.equal(T.getState().loop, true);
  T.clearLoopRegion();
  assert.equal(T.getState().loopStart, 0);
  assert.equal(T.getState().loopEnd, T.D);
}

// Regression check: Home key calls preventDefault()
{
  let prevented = false;
  for (const fn of env.docListeners.get("keydown") || []) {
    fn({
      key: "Home",
      code: "Home",
      altKey: false,
      ctrlKey: false,
      metaKey: false,
      shiftKey: false,
      repeat: false,
      target: { tagName: "BODY" },
      preventDefault() {
        prevented = true;
      },
    });
  }
  assert.equal(prevented, true, "Home keydown must call e.preventDefault()");
}

console.log(`PASS view_js_smoke (${path.basename(htmlPath)}, channels=${T.allNames.length}, telemetry=${!!dataObj.telemetry})`);
