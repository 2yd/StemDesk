//! Two-layer sound BLAKE3 content-addressed incremental render cache.
//!
//! - Layer A (`SDCA`): Instrument dry `StereoBuffer` (`f64` planar, bit-identical to cold renders).
//! - Layer B (`SDCB`): Per-node post-fader + optional pre-fader `StereoBuffer` (`f64`) +
//!   serialized `Vec<ProcessorTelemetry>`. If `need_prefader && cached.pre_fader.is_none()`,
//!   treated as a miss and atomically upgraded in place (#9 #3).
//! - Latency Meta (`SDCL`): Lightweight cached post-activate `clap.latency` + `clap.tail`
//!   so warm cached renders skip even loading CLAP plugin binaries.

pub mod maintenance;

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::UNIX_EPOCH;

use serde::Serialize;
use stemdesk_schema::{
    AudioEdge, CanonicalFx, CanonicalFxKind, CanonicalPreset, CanonicalProject, CanonicalSource,
    NodeId, Param, ProcessorTelemetry, StereoBuffer, TapKind, canonical_f64,
};

use crate::EngineError;
use crate::pdc::NodePdcPlan;

pub const ENGINE_CACHE_VERSION: u32 = 2;

const MAX_TELEMETRY_BYTES: usize = 4 * 1024 * 1024;
const PCM_IO_CHUNK_SAMPLES: usize = 8192;

const MAGIC_LAYER_A: &[u8; 4] = b"SDCA";
const MAGIC_LAYER_B: &[u8; 4] = b"SDCB";
const MAGIC_LATENCY: &[u8; 4] = b"SDCL";

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone)]
pub struct CacheStore {
    root: PathBuf,
    enabled: bool,
    limit_mib: u64,
    remaining: std::sync::Arc<AtomicU64>,
}

#[derive(Debug, Clone)]
pub struct LayerBEntry {
    pub post_fader: StereoBuffer,
    pub pre_fader: Option<StereoBuffer>,
    pub telemetry: Vec<ProcessorTelemetry>,
}

#[derive(Debug, Clone, Copy)]
pub struct ClapLatencyMeta {
    pub latency_samples: u32,
    pub tail_samples: Option<u32>,
}

/// Deterministic length-prefixed binary writer feeding `blake3::Hasher`.
pub struct HashWriter {
    hasher: blake3::Hasher,
}

impl Default for HashWriter {
    fn default() -> Self {
        Self::new()
    }
}

impl HashWriter {
    pub fn new() -> Self {
        Self {
            hasher: blake3::Hasher::new(),
        }
    }

    pub fn u8(&mut self, v: u8) {
        self.hasher.update(&[v]);
    }

    pub fn u32(&mut self, v: u32) {
        self.hasher.update(&v.to_le_bytes());
    }

    pub fn u64(&mut self, v: u64) {
        self.hasher.update(&v.to_le_bytes());
    }

    pub fn usize(&mut self, v: usize) {
        self.u64(v as u64);
    }

    pub fn f64(&mut self, v: f64) {
        self.hasher
            .update(&canonical_f64(v).to_bits().to_le_bytes());
    }

    pub fn bytes(&mut self, b: &[u8]) {
        self.u64(b.len() as u64);
        self.hasher.update(b);
    }

    pub fn str(&mut self, s: &str) {
        self.bytes(s.as_bytes());
    }

    pub fn hash_value(&mut self, h: &blake3::Hash) {
        self.hasher.update(h.as_bytes());
    }

    pub fn json<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), EngineError> {
        let mut val = serde_json::to_value(value)
            .map_err(|e| EngineError::Message(format!("Cache key JSON error: {e}")))?;
        canonicalize_json_numbers(&mut val);
        let bytes = serde_json::to_vec(&val)
            .map_err(|e| EngineError::Message(format!("Cache key JSON encode error: {e}")))?;
        self.bytes(&bytes);
        Ok(())
    }

    pub fn finalize(self) -> blake3::Hash {
        self.hasher.finalize()
    }
}

fn canonicalize_json_numbers(v: &mut serde_json::Value) {
    match v {
        serde_json::Value::Number(n) => {
            if let Some(f) = n.as_f64()
                && f == 0.0
                && f.is_sign_negative()
                && let Some(pos_zero) = serde_json::Number::from_f64(0.0)
            {
                *n = pos_zero;
            }
        }
        serde_json::Value::Array(arr) => {
            for item in arr {
                canonicalize_json_numbers(item);
            }
        }
        serde_json::Value::Object(map) => {
            for val in map.values_mut() {
                canonicalize_json_numbers(val);
            }
        }
        _ => {}
    }
}

/// Direct streaming BLAKE3 byte hash of an external asset file (immune to mtime races).
pub fn hash_file_bytes(path: &Path) -> Result<blake3::Hash, EngineError> {
    let file = File::open(path).map_err(|e| {
        EngineError::Message(format!(
            "Failed to open asset {} for BLAKE3 hashing: {e}",
            path.display()
        ))
    })?;
    let mut reader = BufReader::new(file);
    let mut hasher = blake3::Hasher::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize())
}

/// Fingerprints a CLAP plugin binary using `(canonical_binary_path, size, mtime_ns, plugin_id)`.
/// On macOS `.clap` directory bundles, resolves the inner `Contents/MacOS/<exec>` binary (#9 #3).
pub fn hash_clap_binary(
    hw: &mut HashWriter,
    bundle_path: &Path,
    plugin_id: &str,
) -> Result<(), EngineError> {
    let bin_path = stemdesk_clap::scanner::fingerprint_binary_path(bundle_path);
    let meta = fs::metadata(&bin_path).map_err(|e| {
        EngineError::Message(format!(
            "Failed to stat CLAP binary {}: {e}",
            bin_path.display()
        ))
    })?;
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0u128, |d| d.as_nanos());
    hw.str(&bin_path.to_string_lossy());
    hw.u64(meta.len());
    hw.u64((mtime_ns & 0xFFFF_FFFF_FFFF_FFFF) as u64);
    hw.u64((mtime_ns >> 64) as u64);
    hw.str(plugin_id);
    Ok(())
}

fn hash_preset_assets(hw: &mut HashWriter, preset: &CanonicalPreset) -> Result<(), EngineError> {
    match preset {
        CanonicalPreset::Default => hw.u8(0),
        CanonicalPreset::SurgeFxp { path, macros } => {
            hw.u8(1);
            let h = hash_file_bytes(path)?;
            hw.hash_value(&h);
            hw.json(macros)?;
        }
        CanonicalPreset::ClapState { path } => {
            hw.u8(2);
            let h = hash_file_bytes(path)?;
            hw.hash_value(&h);
        }
    }
    Ok(())
}

fn hash_fx_list_assets(
    hw: &mut HashWriter,
    fx_list: &[CanonicalFx],
    resolved_clap_fx: &[(usize, PathBuf, String)],
) -> Result<(), EngineError> {
    for (fx_idx, fx) in fx_list.iter().enumerate() {
        if fx.bypass {
            continue;
        }
        match &fx.kind {
            CanonicalFxKind::Room {
                ir_file: Some(p), ..
            } => {
                let h = hash_file_bytes(p)?;
                hw.hash_value(&h);
            }
            CanonicalFxKind::Clap { preset, .. } => {
                hash_preset_assets(hw, preset)?;
                if let Some((_, bundle, id)) =
                    resolved_clap_fx.iter().find(|(i, _, _)| *i == fx_idx)
                {
                    hash_clap_binary(hw, bundle, id)?;
                }
            }
            CanonicalFxKind::Parallel { branches, .. } => {
                for b in branches {
                    if !b.mute {
                        hash_fx_list_assets(hw, &b.fx, &[])?;
                    }
                }
            }
            CanonicalFxKind::MultibandSplit { low, mid, high, .. } => {
                for b in [low, mid, high] {
                    if !b.mute {
                        hash_fx_list_assets(hw, &b.fx, &[])?;
                    }
                }
            }
            CanonicalFxKind::MidSide { mid, side } => {
                for ch in [mid, side] {
                    if !ch.mute {
                        hash_fx_list_assets(hw, &ch.fx, &[])?;
                    }
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// Computes the Layer A BLAKE3 cache key for a track's dry source buffer.
#[allow(clippy::too_many_arguments)]
pub fn compute_source_key(
    ir: &CanonicalProject,
    block_size: usize,
    sim_start: u64,
    render_end: u64,
    d_dry: usize,
    source: &CanonicalSource,
    resolved_clap: Option<(&Path, &str)>,
) -> Result<blake3::Hash, EngineError> {
    let mut hw = HashWriter::new();
    hw.bytes(b"layer_a");
    hw.u32(ENGINE_CACHE_VERSION);
    hw.u32(ir.sample_rate);
    hw.usize(block_size);
    hw.json(&ir.tempo_map)?;
    hw.u64(sim_start);
    hw.u64(render_end);
    hw.usize(d_dry);
    hw.json(source)?;

    match source {
        CanonicalSource::AudioClips { clips } => {
            for clip in clips {
                let h = hash_file_bytes(&clip.file)?;
                hw.hash_value(&h);
            }
        }
        CanonicalSource::Sampler { spec, .. } => {
            for zone in &spec.zones {
                let h = hash_file_bytes(&zone.file)?;
                hw.hash_value(&h);
            }
        }
        CanonicalSource::Clap { spec, .. } => {
            hash_preset_assets(&mut hw, &spec.preset)?;
            if let Some((bundle, id)) = resolved_clap {
                hash_clap_binary(&mut hw, bundle, id)?;
            }
        }
        CanonicalSource::Stack { .. }
        | CanonicalSource::Modular { .. }
        | CanonicalSource::DrumRack { .. } => {}
    }

    Ok(hw.finalize())
}

/// Upstream edge identity entry included in a Bus/Master Layer B key.
pub struct UpstreamEdgeKey<'a> {
    pub edge: &'a AudioEdge,
    pub upstream_key: blake3::Hash,
    pub edge_pdc_delay: usize,
}

/// Sidechain entry included in a Track/Bus/Master Layer B key.
pub struct SidechainKeyInput {
    pub fx_index: usize,
    pub tap: TapKind,
    pub source_key: blake3::Hash,
    pub pre_slot_delay: usize,
    pub sidechain_delay: usize,
}

/// Computes the Layer B BLAKE3 cache key for a node's post-FX/post-fader stage.
#[allow(clippy::too_many_arguments)]
pub fn compute_node_key(
    ir: &CanonicalProject,
    block_size: usize,
    sim_start: u64,
    render_start: u64,
    render_end: u64,
    node: &NodeId,
    pdc: &NodePdcPlan,
    layer_a_key: Option<blake3::Hash>,
    upstream_edges: &[UpstreamEdgeKey<'_>],
    sidechains: &[SidechainKeyInput],
    fx_list: &[CanonicalFx],
    gain: &Param,
    pan: &Param,
    resolved_clap_fx: &[(usize, PathBuf, String)],
) -> Result<blake3::Hash, EngineError> {
    let mut hw = HashWriter::new();
    hw.bytes(b"layer_b");
    hw.u32(ENGINE_CACHE_VERSION);
    hw.u32(ir.sample_rate);
    hw.usize(block_size);
    hw.json(&ir.tempo_map)?;
    hw.u64(sim_start);
    hw.u64(render_start);
    hw.u64(render_end);
    hw.json(node)?;
    hw.usize(pdc.dry_delay);
    hw.usize(pdc.prefader_delay);
    hw.usize(pdc.postfader_delay);

    if let Some(a) = layer_a_key {
        hw.u8(1);
        hw.hash_value(&a);
    } else {
        hw.u8(0);
    }

    hw.usize(upstream_edges.len());
    for u in upstream_edges {
        hw.json(&u.edge.from)?;
        hw.json(&u.edge.from_tap)?;
        hw.json(&u.edge.kind)?;
        hw.json(&u.edge.send_gain)?;
        hw.hash_value(&u.upstream_key);
        hw.usize(u.edge_pdc_delay);
    }

    hw.usize(sidechains.len());
    for sc in sidechains {
        hw.usize(sc.fx_index);
        hw.json(&sc.tap)?;
        hw.hash_value(&sc.source_key);
        hw.usize(sc.pre_slot_delay);
        hw.usize(sc.sidechain_delay);
    }

    hw.json(fx_list)?;
    hash_fx_list_assets(&mut hw, fx_list, resolved_clap_fx)?;

    hw.json(gain)?;
    hw.json(pan)?;
    Ok(hw.finalize())
}

/// Computes the dry-sum BLAKE3 cache key for a Bus node from its upstream audio edges
/// so `SidechainTap::Dry` consumers always invalidate on upstream changes even when the bus is muted.
#[allow(clippy::too_many_arguments)]
pub fn compute_bus_dry_key(
    ir: &CanonicalProject,
    block_size: usize,
    sim_start: u64,
    render_end: u64,
    node: &NodeId,
    d_dry: usize,
    upstream_edges: &[UpstreamEdgeKey<'_>],
) -> Result<blake3::Hash, EngineError> {
    let mut hw = HashWriter::new();
    hw.bytes(b"bus_dry");
    hw.u32(ENGINE_CACHE_VERSION);
    hw.u32(ir.sample_rate);
    hw.usize(block_size);
    hw.json(&ir.tempo_map)?;
    hw.u64(sim_start);
    hw.u64(render_end);
    hw.json(node)?;
    hw.usize(d_dry);
    hw.usize(upstream_edges.len());
    for u in upstream_edges {
        hw.json(&u.edge.from)?;
        hw.json(&u.edge.from_tap)?;
        hw.json(&u.edge.kind)?;
        hw.json(&u.edge.send_gain)?;
        hw.hash_value(&u.upstream_key);
        hw.usize(u.edge_pdc_delay);
    }
    Ok(hw.finalize())
}

pub fn compute_clap_latency_key(
    bundle_path: &Path,
    plugin_id: &str,
    preset: &CanonicalPreset,
    params: &BTreeMap<String, Param>,
    sample_rate: u32,
    block_size: usize,
) -> Result<blake3::Hash, EngineError> {
    let mut hw = HashWriter::new();
    hw.bytes(b"clap_lat");
    hw.u32(ENGINE_CACHE_VERSION);
    hash_clap_binary(&mut hw, bundle_path, plugin_id)?;
    hash_preset_assets(&mut hw, preset)?;
    hw.json(params)?;
    hw.u32(sample_rate);
    hw.usize(block_size);
    Ok(hw.finalize())
}

impl CacheStore {
    pub fn new(root: PathBuf, enabled: bool) -> Self {
        Self::with_budget(root, enabled, None)
    }

    pub fn with_budget(root: PathBuf, enabled: bool, limit: Option<u64>) -> Self {
        let limit_mib = limit.unwrap_or(maintenance::DEFAULT_CACHE_MIB);
        Self {
            root,
            enabled: enabled && limit_mib != 0,
            limit_mib,
            remaining: std::sync::Arc::new(AtomicU64::new(limit_mib.saturating_mul(1 << 20))),
        }
    }

    // Cap new writes even before post-render eviction. Workers share the
    // allowance, so oversize entries never hit disk just to be deleted.
    // Rust 1.93 lacks the newer AtomicU64::try_update spelling.
    #[allow(deprecated)]
    fn reserve(&self, bytes: u64) -> bool {
        self.enabled
            && self
                .remaining
                .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |old| {
                    old.checked_sub(bytes)
                })
                .is_ok()
    }

    pub fn enforce_limit(&self) -> std::io::Result<()> {
        if self.enabled {
            let plan = maintenance::prune(&self.root, self.limit_mib, true)?;
            if plan.before_bytes - plan.selected.bytes > plan.target_bytes {
                return Err(std::io::Error::other(format!(
                    "{} changed or invalid entries skipped",
                    plan.skipped
                )));
            }
        }
        Ok(())
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    fn shard_path(&self, kind: &str, key: &blake3::Hash) -> PathBuf {
        let hex = key.to_hex();
        self.root
            .join(format!("v{ENGINE_CACHE_VERSION}"))
            .join(kind)
            .join(&hex[0..2])
            .join(format!("{hex}.sdcache"))
    }

    fn write_atomic(
        &self,
        dest: &Path,
        write_fn: impl FnOnce(&mut BufWriter<File>) -> std::io::Result<()>,
    ) {
        if !self.enabled {
            return;
        }
        if let Some(parent) = dest.parent()
            && fs::create_dir_all(parent).is_err()
        {
            return;
        }
        let n = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp_name = format!(
            ".tmp-{}-{}-{}",
            dest.file_name().and_then(|s| s.to_str()).unwrap_or("cache"),
            std::process::id(),
            n
        );
        let tmp_path = dest.with_file_name(tmp_name);
        let res = (|| -> std::io::Result<()> {
            let file = File::create(&tmp_path)?;
            let mut w = BufWriter::new(file);
            write_fn(&mut w)?;
            w.flush()?;
            drop(w);
            fs::rename(&tmp_path, dest)?;
            Ok(())
        })();
        if res.is_err() {
            let _ = fs::remove_file(&tmp_path);
        }
    }

    pub fn load_layer_a(
        &self,
        key: &blake3::Hash,
        expected_frames: usize,
        expected_sr: u32,
    ) -> Option<StereoBuffer> {
        if !self.enabled {
            return None;
        }
        let path = self.shard_path("a", key);
        let file = File::open(path).ok()?;
        let mut r = BufReader::new(file);
        let mut magic = [0u8; 4];
        r.read_exact(&mut magic).ok()?;
        if &magic != MAGIC_LAYER_A {
            return None;
        }
        let version = read_u32(&mut r)?;
        let sr = read_u32(&mut r)?;
        let _lat = read_u32(&mut r)?;
        let frames = read_u64(&mut r)? as usize;
        if version != ENGINE_CACHE_VERSION || sr != expected_sr || frames != expected_frames {
            return None;
        }
        let left = read_f64_vec(&mut r, frames)?;
        let right = read_f64_vec(&mut r, frames)?;
        let buf = StereoBuffer::from_vecs(left, right, sr);
        if !buf.is_all_finite() {
            return None;
        }
        let _ = r.get_ref().set_modified(std::time::SystemTime::now());
        Some(buf)
    }

    pub fn store_layer_a(&self, key: &blake3::Hash, buf: &StereoBuffer, latency_samples: u32) {
        if !self.enabled {
            return;
        }
        if !self.reserve(24 + 16 * buf.len() as u64) {
            return;
        }
        let path = self.shard_path("a", key);
        self.write_atomic(&path, |w| {
            w.write_all(MAGIC_LAYER_A)?;
            w.write_all(&ENGINE_CACHE_VERSION.to_le_bytes())?;
            w.write_all(&buf.sample_rate.to_le_bytes())?;
            w.write_all(&latency_samples.to_le_bytes())?;
            w.write_all(&(buf.len() as u64).to_le_bytes())?;
            write_f64_slice(w, &buf.left)?;
            write_f64_slice(w, &buf.right)?;
            Ok(())
        });
    }

    pub fn load_layer_b(
        &self,
        key: &blake3::Hash,
        expected_frames: usize,
        expected_sr: u32,
        need_prefader: bool,
    ) -> Option<LayerBEntry> {
        if !self.enabled {
            return None;
        }
        let path = self.shard_path("b", key);
        let file = File::open(path).ok()?;
        let mut r = BufReader::new(file);
        let mut magic = [0u8; 4];
        r.read_exact(&mut magic).ok()?;
        if &magic != MAGIC_LAYER_B {
            return None;
        }
        let version = read_u32(&mut r)?;
        let sr = read_u32(&mut r)?;
        let mut flags = [0u8; 4];
        r.read_exact(&mut flags).ok()?;
        let has_prefader = flags[0] != 0;
        let frames = read_u64(&mut r)? as usize;
        if version != ENGINE_CACHE_VERSION || sr != expected_sr || frames != expected_frames {
            return None;
        }
        // Soundness check (#9 #3): miss & atomically upgrade if PreFader is needed but absent
        if need_prefader && !has_prefader {
            return None;
        }
        let tele_len = read_u32(&mut r)? as usize;
        if tele_len > MAX_TELEMETRY_BYTES {
            return None;
        }
        let mut tele_bytes = vec![0u8; tele_len];
        r.read_exact(&mut tele_bytes).ok()?;
        let telemetry: Vec<ProcessorTelemetry> = serde_json::from_slice(&tele_bytes).ok()?;

        let post_l = read_f64_vec(&mut r, frames)?;
        let post_r = read_f64_vec(&mut r, frames)?;
        let post_fader = StereoBuffer::from_vecs(post_l, post_r, sr);
        if !post_fader.is_all_finite() {
            return None;
        }

        let pre_fader = if has_prefader {
            let pre_l = read_f64_vec(&mut r, frames)?;
            let pre_r = read_f64_vec(&mut r, frames)?;
            let pre = StereoBuffer::from_vecs(pre_l, pre_r, sr);
            if !pre.is_all_finite() {
                return None;
            }
            Some(pre)
        } else {
            None
        };

        let _ = r.get_ref().set_modified(std::time::SystemTime::now());
        Some(LayerBEntry {
            post_fader,
            pre_fader,
            telemetry,
        })
    }

    pub fn store_layer_b(&self, key: &blake3::Hash, entry: &LayerBEntry) {
        self.store_layer_b_ref(
            key,
            &entry.post_fader,
            entry.pre_fader.as_ref(),
            &entry.telemetry,
        );
    }

    pub fn store_layer_b_ref(
        &self,
        key: &blake3::Hash,
        post_fader: &StereoBuffer,
        pre_fader: Option<&StereoBuffer>,
        telemetry: &[ProcessorTelemetry],
    ) {
        if !self.enabled {
            return;
        }
        let Ok(tele_bytes) = serde_json::to_vec(telemetry) else {
            return;
        };
        let Ok(tele_len) = u32::try_from(tele_bytes.len()) else {
            return;
        };
        let frames = post_fader.len() + pre_fader.map_or(0, StereoBuffer::len);
        if !self.reserve(28 + tele_len as u64 + 16 * frames as u64) {
            return;
        }
        let path = self.shard_path("b", key);
        self.write_atomic(&path, |w| {
            w.write_all(MAGIC_LAYER_B)?;
            w.write_all(&ENGINE_CACHE_VERSION.to_le_bytes())?;
            w.write_all(&post_fader.sample_rate.to_le_bytes())?;
            let has_pre = u8::from(pre_fader.is_some());
            w.write_all(&[has_pre, 0, 0, 0])?;
            w.write_all(&(post_fader.len() as u64).to_le_bytes())?;
            w.write_all(&tele_len.to_le_bytes())?;
            w.write_all(&tele_bytes)?;
            write_f64_slice(w, &post_fader.left)?;
            write_f64_slice(w, &post_fader.right)?;
            if let Some(pre) = pre_fader {
                write_f64_slice(w, &pre.left)?;
                write_f64_slice(w, &pre.right)?;
            }
            Ok(())
        });
    }

    pub fn load_clap_latency(&self, key: &blake3::Hash) -> Option<ClapLatencyMeta> {
        if !self.enabled {
            return None;
        }
        let path = self.shard_path("lat", key);
        let file = File::open(path).ok()?;
        let mut r = BufReader::new(file);
        let mut magic = [0u8; 4];
        r.read_exact(&mut magic).ok()?;
        if &magic != MAGIC_LATENCY {
            return None;
        }
        let version = read_u32(&mut r)?;
        if version != ENGINE_CACHE_VERSION {
            return None;
        }
        let latency_samples = read_u32(&mut r)?;
        let has_tail = read_u32(&mut r)?;
        let tail_val = read_u32(&mut r)?;
        let _ = r.get_ref().set_modified(std::time::SystemTime::now());
        Some(ClapLatencyMeta {
            latency_samples,
            tail_samples: if has_tail != 0 { Some(tail_val) } else { None },
        })
    }

    pub fn store_clap_latency(&self, key: &blake3::Hash, meta: ClapLatencyMeta) {
        if !self.enabled {
            return;
        }
        if !self.reserve(20) {
            return;
        }
        let path = self.shard_path("lat", key);
        self.write_atomic(&path, |w| {
            w.write_all(MAGIC_LATENCY)?;
            w.write_all(&ENGINE_CACHE_VERSION.to_le_bytes())?;
            w.write_all(&meta.latency_samples.to_le_bytes())?;
            let (has_t, t_val) = match meta.tail_samples {
                Some(v) => (1u32, v),
                None => (0u32, 0u32),
            };
            w.write_all(&has_t.to_le_bytes())?;
            w.write_all(&t_val.to_le_bytes())?;
            Ok(())
        });
    }
}

fn read_u32<R: Read>(r: &mut R) -> Option<u32> {
    let mut b = [0u8; 4];
    r.read_exact(&mut b).ok()?;
    Some(u32::from_le_bytes(b))
}

fn read_u64<R: Read>(r: &mut R) -> Option<u64> {
    let mut b = [0u8; 8];
    r.read_exact(&mut b).ok()?;
    Some(u64::from_le_bytes(b))
}

fn read_f64_vec<R: Read>(r: &mut R, len: usize) -> Option<Vec<f64>> {
    len.checked_mul(8)?;
    let mut out = Vec::with_capacity(len);
    let mut chunk_buf = vec![0u8; len.min(PCM_IO_CHUNK_SAMPLES) * 8];
    let mut rem = len;
    while rem > 0 {
        let take = rem.min(PCM_IO_CHUNK_SAMPLES);
        let byte_slice = &mut chunk_buf[..take * 8];
        r.read_exact(byte_slice).ok()?;
        for &chunk in byte_slice.as_chunks::<8>().0 {
            out.push(f64::from_le_bytes(chunk));
        }
        rem -= take;
    }
    Some(out)
}

fn write_f64_slice<W: Write>(w: &mut W, slice: &[f64]) -> std::io::Result<()> {
    let mut buf = Vec::with_capacity(slice.len().min(PCM_IO_CHUNK_SAMPLES) * 8);
    for chunk in slice.chunks(PCM_IO_CHUNK_SAMPLES) {
        buf.clear();
        for &v in chunk {
            buf.extend_from_slice(&v.to_le_bytes());
        }
        w.write_all(&buf)?;
    }
    Ok(())
}
