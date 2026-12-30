//! Strict CLAP plugin session lifecycle: main-thread setup + `'static + Send` audio processor.
//!
//! Enforces uniform fixed `block_size` (`min_frames_count == max_frames_count`) across all
//! CLAP `process()` calls (preventing mid-stream dropouts on plugins like `Surge XT Effects.clap`
//! that require 32-sample alignment), with zero-padding applied strictly to a final partial block.

use std::collections::HashMap;
use std::ffi::CString;
use std::io::Cursor;
use std::path::Path;

use clack_common::events::event_types::{
    NoteExpressionEvent, NoteExpressionType, NoteOffEvent, NoteOnEvent, ParamValueEvent,
    TransportEvent, TransportFlags,
};
use clack_common::events::{EventFlags, EventHeader, Match, Pckn};
use clack_common::utils::{BeatTime, Cookie, SecondsTime};
use clack_extensions::audio_ports::{AudioPortFlags, AudioPortInfoBuffer, PluginAudioPorts};
use clack_extensions::latency::PluginLatency;
use clack_extensions::params::{ParamInfoBuffer, PluginParams};
use clack_extensions::render::{PluginRender, RenderMode};
use clack_extensions::state::PluginState;
use clack_extensions::tail::{PluginTail, TailLength};
use clack_host::prelude::*;

use crate::ClapError;
use crate::host::{
    StemDeskAudioProcessor, StemDeskHost, StemDeskMainThread, StemDeskShared, stemdesk_host_info,
};
use crate::preset::{PresetSource, resolve_state_bytes};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ClapRuntimeMode {
    #[default]
    InProcess,
    IsolatedWorker,
}

#[derive(Debug, Clone, Copy)]
pub struct ClapHostConfig {
    pub sample_rate: f64,
    pub block_size: usize,
    pub mode: ClapRuntimeMode,
}

#[derive(Debug, Clone)]
pub enum ParamSelector {
    Id(u32),
    Name(String),
}

#[derive(Debug, Clone, Copy)]
pub struct ResolvedParam {
    pub id: u32,
    pub min: f64,
    pub max: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClapNoteExpression {
    /// Relative per-note tuning offset in semitones (`-120.0..=120.0`).
    Tuning,
    /// Per-note stereo pan (`0.0` = hard left, `0.5` = center, `1.0` = hard right).
    Pan,
}

#[derive(Debug, Clone, Copy)]
pub enum ClapEventKind {
    NoteOff {
        key: i16,
        channel: i16,
        velocity: f64,
    },
    NoteOffId {
        key: i16,
        channel: i16,
        note_id: u32,
        velocity: f64,
    },
    ParamValue {
        param_id: u32,
        value: f64,
    },
    NoteOn {
        key: i16,
        channel: i16,
        velocity: f64,
    },
    NoteOnId {
        key: i16,
        channel: i16,
        note_id: u32,
        velocity: f64,
    },
    NoteExpression {
        key: i16,
        channel: i16,
        note_id: Option<u32>,
        expression: ClapNoteExpression,
        value: f64,
    },
}

#[derive(Debug, Clone, Copy)]
pub struct ClapBlockEvent {
    pub sample_offset: u32,
    pub kind: ClapEventKind,
}

#[derive(Debug, Clone, Copy)]
pub struct TransportBlock {
    pub steady_time: i64,
    pub song_pos_beats: f64,
    pub song_pos_seconds: f64,
    pub tempo: f64,
    pub tempo_inc: f64,
    pub bar_start_beats: f64,
    pub bar_number: i32,
    pub tsig_num: u16,
    pub tsig_den: u16,
}

#[derive(Debug, Clone)]
struct ParamEntry {
    id: ClapId,
    cookie: Cookie,
    name: String,
    module: String,
    min: f64,
    max: f64,
}

// SAFETY: `Cookie` is an opaque CLAP pointer valid for the lifetime of the plugin instance
// and explicitly designed by CLAP to be passed back on the audio thread in `ParamValueEvent`.
#[derive(Debug, Clone, Copy)]
struct SendCookie(Cookie);
unsafe impl Send for SendCookie {}
unsafe impl Sync for SendCookie {}

#[derive(Debug, Clone)]
struct PortLayout {
    in_channels: Vec<usize>,
    out_channels: Vec<usize>,
    main_in_port: Option<usize>,
    sidechain_in_port: Option<usize>,
    main_out_port: Option<usize>,
}

pub struct ClapSession {
    plugin_id: String,
    instance: PluginInstance<StemDeskHost>,
    params: Vec<ParamEntry>,
    by_id: HashMap<u32, usize>,
    initial_param_values: Vec<(u32, f64)>,
    ports: PortLayout,
}

pub struct ClapMainHandle {
    instance: PluginInstance<StemDeskHost>,
}

enum ProcessorState {
    Stopped(StoppedPluginAudioProcessor<StemDeskHost>),
    Started(StartedPluginAudioProcessor<StemDeskHost>),
    Transitioning,
}

pub struct ClapAudioProcessor {
    plugin_id: String,
    state: ProcessorState,
    block_size: usize,
    latency_samples: u32,
    tail_samples: Option<u32>,
    ports: PortLayout,
    in_bufs: Vec<Vec<Vec<f32>>>,
    out_bufs: Vec<Vec<Vec<f32>>>,
    in_ports: AudioPorts,
    out_ports: AudioPorts,
    in_ev_buf: EventBuffer,
    out_ev_buf: EventBuffer,
    param_meta: HashMap<u32, (SendCookie, f64, f64)>,
    pending_initial_params: Vec<(u32, f64)>,
    first_block: bool,
}

impl ClapSession {
    pub fn open(
        bundle: &Path,
        plugin_id: &str,
        preset: &PresetSource,
        static_params: &[(ParamSelector, f64)],
    ) -> Result<Self, ClapError> {
        // SAFETY: Loads external CLAP shared library via `clap_entry`.
        let entry = unsafe { PluginEntry::load(bundle) }
            .map_err(|e| ClapError::Message(format!("Failed to load {}: {e}", bundle.display())))?;
        let plugin_id_c = CString::new(plugin_id)
            .map_err(|_| ClapError::Message("Plugin ID contains NUL byte".into()))?;
        let host_info = stemdesk_host_info();

        let mut instance = PluginInstance::<StemDeskHost>::new(
            |_| StemDeskShared::new(),
            |_| StemDeskMainThread,
            &entry,
            &plugin_id_c,
            &host_info,
        )
        .map_err(|e| ClapError::Message(format!("Failed to instantiate '{plugin_id}': {e}")))?;

        if let Some(state_bytes) = resolve_state_bytes(preset, true)? {
            let handle = instance.plugin_handle();
            let state_ext = handle.get_extension::<PluginState>().ok_or_else(|| {
                ClapError::Message(format!("Plugin '{plugin_id}' does not support clap.state"))
            })?;
            let mut cursor = Cursor::new(state_bytes.as_slice());
            state_ext
                .load(&handle, &mut cursor)
                .map_err(|e| ClapError::Message(format!("clap.state load failed: {e}")))?;
        }

        let (params, by_id, ports) = {
            let handle = instance.plugin_handle();

            let mut params = Vec::new();
            let mut by_id = HashMap::new();
            if let Some(p_ext) = handle.get_extension::<PluginParams>() {
                let count = p_ext.count(&handle);
                params.reserve(count as usize);
                let mut pbuf = ParamInfoBuffer::new();
                for i in 0..count {
                    if let Some(info) = p_ext.get_info(&handle, i, &mut pbuf) {
                        let idx = params.len();
                        by_id.insert(info.id.get(), idx);
                        params.push(ParamEntry {
                            id: info.id,
                            cookie: info.cookie,
                            name: String::from_utf8_lossy(info.name).into_owned(),
                            module: String::from_utf8_lossy(info.module).into_owned(),
                            min: info.min_value,
                            max: info.max_value,
                        });
                    }
                }
            }

            let mut in_channels = Vec::new();
            let mut out_channels = Vec::new();
            let mut main_in_port = None;
            let mut sidechain_in_port = None;
            let mut main_out_port = None;

            if let Some(ap) = handle.get_extension::<PluginAudioPorts>() {
                let mut buf = AudioPortInfoBuffer::new();
                let mut in_meta: Vec<(bool, String)> = Vec::new();
                for i in 0..ap.count(&handle, true) {
                    if let Some(info) = ap.get(&handle, i, true, &mut buf) {
                        in_channels.push(info.channel_count as usize);
                        in_meta.push((
                            info.flags.contains(AudioPortFlags::IS_MAIN),
                            String::from_utf8_lossy(info.name).to_ascii_lowercase(),
                        ));
                    }
                }
                let (resolved_main_in, resolved_sc_in) = resolve_input_ports(&in_meta);
                main_in_port = resolved_main_in;
                sidechain_in_port = resolved_sc_in;

                for i in 0..ap.count(&handle, false) {
                    if let Some(info) = ap.get(&handle, i, false, &mut buf) {
                        let port_idx = out_channels.len();
                        out_channels.push(info.channel_count as usize);
                        if info.flags.contains(AudioPortFlags::IS_MAIN) && main_out_port.is_none() {
                            main_out_port = Some(port_idx);
                        }
                    }
                }
                if main_out_port.is_none() && !out_channels.is_empty() {
                    main_out_port = Some(0);
                }
            }

            let ports = PortLayout {
                in_channels,
                out_channels,
                main_in_port,
                sidechain_in_port,
                main_out_port,
            };
            (params, by_id, ports)
        };

        let mut session = Self {
            plugin_id: plugin_id.to_owned(),
            instance,
            params,
            by_id,
            initial_param_values: Vec::new(),
            ports,
        };

        if !static_params.is_empty() {
            let mut flush_in = EventBuffer::with_capacity(static_params.len());
            let mut flush_out = EventBuffer::new();
            for (sel, raw_val) in static_params {
                if !raw_val.is_finite() {
                    return Err(ClapError::Message(format!(
                        "Non-finite static parameter value for {sel:?}"
                    )));
                }
                let resolved = session.resolve_param(sel)?;
                let clamped = raw_val.clamp(resolved.min, resolved.max);
                session.initial_param_values.push((resolved.id, clamped));

                let idx = session.by_id[&resolved.id];
                let entry = &session.params[idx];
                let mut ev = ParamValueEvent::new(0, entry.id, Pckn::match_all(), clamped);
                // SAFETY: `entry.cookie` came directly from this plugin instance's `get_info`.
                unsafe {
                    ev.set_cookie(entry.cookie);
                }
                flush_in.push(&ev);
            }

            if let Some(mut inactive) = session.instance.inactive_plugin_handle()
                && let Some(p_ext) = inactive.get_extension::<PluginParams>()
            {
                p_ext.flush(
                    &mut inactive,
                    &flush_in.as_input(),
                    &mut flush_out.as_output(),
                );
            }
        }

        Ok(session)
    }

    pub fn resolve_param(&self, sel: &ParamSelector) -> Result<ResolvedParam, ClapError> {
        match sel {
            ParamSelector::Id(id) => self.by_id.get(id).map(|&idx| {
                let p = &self.params[idx];
                ResolvedParam {
                    id: p.id.get(),
                    min: p.min,
                    max: p.max,
                }
            }),
            ParamSelector::Name(raw) => {
                let query = raw.trim();
                if let Ok(num_id) = query.parse::<u32>()
                    && let Some(&idx) = self.by_id.get(&num_id)
                {
                    let p = &self.params[idx];
                    return Ok(ResolvedParam {
                        id: p.id.get(),
                        min: p.min,
                        max: p.max,
                    });
                }
                if let Some(p) = self.params.iter().find(|p| p.name == query) {
                    return Ok(ResolvedParam {
                        id: p.id.get(),
                        min: p.min,
                        max: p.max,
                    });
                }
                if let Some(p) = self
                    .params
                    .iter()
                    .find(|p| p.name.eq_ignore_ascii_case(query))
                {
                    return Ok(ResolvedParam {
                        id: p.id.get(),
                        min: p.min,
                        max: p.max,
                    });
                }
                let norm_q = query.trim_matches('/');
                if let Some(p) = self.params.iter().find(|p| {
                    let m = p.module.trim_matches('/');
                    let full = if m.is_empty() {
                        p.name.clone()
                    } else {
                        format!("{m}/{}", p.name)
                    };
                    full.eq_ignore_ascii_case(norm_q)
                }) {
                    return Ok(ResolvedParam {
                        id: p.id.get(),
                        min: p.min,
                        max: p.max,
                    });
                }
                if let Some(p) = self.params.iter().find(|p| {
                    p.module.to_ascii_lowercase().contains("macro")
                        && p.name.split_once(':').is_some_and(|(prefix, label)| {
                            label.trim().eq_ignore_ascii_case(query)
                                || prefix.trim().eq_ignore_ascii_case(query)
                        })
                }) {
                    return Ok(ResolvedParam {
                        id: p.id.get(),
                        min: p.min,
                        max: p.max,
                    });
                }
                None
            }
        }
        .ok_or_else(|| {
            ClapError::Message(format!(
                "Parameter {sel:?} not found on CLAP plugin '{}' ({} parameters exposed)",
                self.plugin_id,
                self.params.len()
            ))
        })
    }

    pub fn save_state(&mut self) -> Result<Vec<u8>, ClapError> {
        let handle = self.instance.plugin_handle();
        let state_ext = handle.get_extension::<PluginState>().ok_or_else(|| {
            ClapError::Message(format!(
                "Plugin '{}' does not support clap.state",
                self.plugin_id
            ))
        })?;
        let mut out = Vec::new();
        state_ext
            .save(&handle, &mut out)
            .map_err(|e| ClapError::Message(format!("clap.state save failed: {e}")))?;
        Ok(out)
    }

    pub fn activate(
        mut self,
        cfg: ClapHostConfig,
    ) -> Result<(ClapMainHandle, ClapAudioProcessor), ClapError> {
        if cfg.mode == ClapRuntimeMode::IsolatedWorker {
            return Err(ClapError::Message(
                "ClapRuntimeMode::IsolatedWorker is reserved for Phase 2; use InProcess".into(),
            ));
        }
        if !cfg.sample_rate.is_finite() || cfg.sample_rate <= 0.0 || cfg.block_size == 0 {
            return Err(ClapError::Message(format!(
                "Invalid CLAP audio config: sr={}, block_size={}",
                cfg.sample_rate, cfg.block_size
            )));
        }

        {
            let handle = self.instance.plugin_handle();
            if let Some(render_ext) = handle.get_extension::<PluginRender>() {
                let _ = render_ext.set(&handle, RenderMode::Offline);
            }
        }

        let audio_cfg = PluginAudioConfiguration {
            sample_rate: cfg.sample_rate,
            min_frames_count: cfg.block_size as u32,
            max_frames_count: cfg.block_size as u32,
        };

        let stopped = self
            .instance
            .activate(|_, _| StemDeskAudioProcessor, audio_cfg)
            .map_err(|e| {
                ClapError::Message(format!("Failed to activate '{}': {e}", self.plugin_id))
            })?;

        let latency_samples = {
            let handle = self.instance.plugin_handle();
            handle
                .get_extension::<PluginLatency>()
                .map(|l| l.get(&handle))
                .unwrap_or(0)
        };

        let in_bufs: Vec<Vec<Vec<f32>>> = self
            .ports
            .in_channels
            .iter()
            .map(|&ch| vec![vec![0.0f32; cfg.block_size]; ch])
            .collect();
        let out_bufs: Vec<Vec<Vec<f32>>> = self
            .ports
            .out_channels
            .iter()
            .map(|&ch| vec![vec![0.0f32; cfg.block_size]; ch])
            .collect();

        let total_in_ch: usize = self.ports.in_channels.iter().sum();
        let total_out_ch: usize = self.ports.out_channels.iter().sum();
        let in_ports =
            AudioPorts::with_capacity(total_in_ch.max(1), self.ports.in_channels.len().max(1));
        let out_ports =
            AudioPorts::with_capacity(total_out_ch.max(1), self.ports.out_channels.len().max(1));

        let param_meta: HashMap<u32, (SendCookie, f64, f64)> = self
            .params
            .iter()
            .map(|p| (p.id.get(), (SendCookie(p.cookie), p.min, p.max)))
            .collect();

        let processor = ClapAudioProcessor {
            plugin_id: self.plugin_id,
            state: ProcessorState::Stopped(stopped),
            block_size: cfg.block_size,
            latency_samples,
            tail_samples: None,
            ports: self.ports,
            in_bufs,
            out_bufs,
            in_ports,
            out_ports,
            in_ev_buf: EventBuffer::with_capacity(64),
            out_ev_buf: EventBuffer::with_capacity(32),
            param_meta,
            pending_initial_params: self.initial_param_values,
            first_block: true,
        };

        let main_handle = ClapMainHandle {
            instance: self.instance,
        };

        Ok((main_handle, processor))
    }
}

impl ClapAudioProcessor {
    #[inline]
    pub fn latency_samples(&self) -> u32 {
        self.latency_samples
    }

    #[inline]
    pub fn tail_samples(&self) -> Option<u32> {
        self.tail_samples
    }

    #[inline]
    pub fn block_size(&self) -> usize {
        self.block_size
    }

    #[inline]
    pub fn has_sidechain_input(&self) -> bool {
        self.ports.sidechain_in_port.is_some()
    }

    /// Starts processing briefly to query `clap.tail` (which requires the audio/started
    /// state per CLAP spec), then returns the processor cleanly to the stopped state.
    pub fn probe_tail_samples(&mut self) -> Result<Option<u32>, ClapError> {
        self.start()?;
        let tail = self.tail_samples;
        self.stop();
        Ok(tail)
    }

    pub fn start(&mut self) -> Result<(), ClapError> {
        let prev = std::mem::replace(&mut self.state, ProcessorState::Transitioning);
        match prev {
            ProcessorState::Stopped(stopped) => {
                stopped.access_shared_handler(|s| {
                    s.set_audio_thread(Some(std::thread::current().id()))
                });
                match stopped.start_processing() {
                    Ok(mut started) => {
                        let ahandle = started.plugin_handle();
                        self.tail_samples =
                            ahandle.get_extension::<PluginTail>().and_then(|t_ext| {
                                match t_ext.get(&ahandle) {
                                    TailLength::Finite(n) => Some(n),
                                    TailLength::Infinite => None,
                                }
                            });
                        self.state = ProcessorState::Started(started);
                        Ok(())
                    }
                    Err(e) => {
                        let msg = format!("Failed to start processing '{}': {e}", self.plugin_id);
                        let stopped = e.into_stopped_processor();
                        stopped.access_shared_handler(|s| s.set_audio_thread(None));
                        self.state = ProcessorState::Stopped(stopped);
                        Err(ClapError::Message(msg))
                    }
                }
            }
            ProcessorState::Started(started) => {
                self.state = ProcessorState::Started(started);
                Ok(())
            }
            ProcessorState::Transitioning => Err(ClapError::Message(
                "CLAP processor is in invalid transitioning state".into(),
            )),
        }
    }

    pub fn process_block(
        &mut self,
        main_in: Option<(&[f64], &[f64])>,
        sidechain_in: Option<(&[f64], &[f64])>,
        main_out: (&mut [f64], &mut [f64]),
        events: &[ClapBlockEvent],
        transport: &TransportBlock,
    ) -> Result<(), ClapError> {
        let n = main_out.0.len();
        if n != main_out.1.len() {
            return Err(ClapError::Message(
                "CLAP output left/right channel lengths differ".into(),
            ));
        }
        if n == 0 {
            return Ok(());
        }
        if n > self.block_size {
            return Err(ClapError::Message(format!(
                "Block length {n} exceeds configured CLAP block_size {}",
                self.block_size
            )));
        }

        let started = match &mut self.state {
            ProcessorState::Started(s) => s,
            _ => {
                return Err(ClapError::Message(format!(
                    "CLAP processor '{}' must be started before process_block()",
                    self.plugin_id
                )));
            }
        };

        let blk = self.block_size;

        let mut port_has_signal = vec![false; self.in_bufs.len()];
        for port in &mut self.in_bufs {
            for ch in port {
                ch[..blk].fill(0.0);
            }
        }
        if let (Some(port_idx), Some((in_l, in_r))) = (self.ports.main_in_port, main_in)
            && let Some(port) = self.in_bufs.get_mut(port_idx)
        {
            fill_f32_port(port, in_l, in_r, n);
            port_has_signal[port_idx] = true;
        }
        if let (Some(port_idx), Some((sc_l, sc_r))) = (self.ports.sidechain_in_port, sidechain_in)
            && let Some(port) = self.in_bufs.get_mut(port_idx)
        {
            fill_f32_port(port, sc_l, sc_r, n);
            port_has_signal[port_idx] = true;
        }

        for port in &mut self.out_bufs {
            for ch in port {
                ch[..blk].fill(0.0);
            }
        }

        self.in_ev_buf.clear();
        self.out_ev_buf.clear();

        let mut sorted_events: Vec<ClapBlockEvent> = Vec::with_capacity(
            events.len()
                + if self.first_block {
                    self.pending_initial_params.len()
                } else {
                    0
                },
        );
        if self.first_block {
            self.first_block = false;
            for &(param_id, value) in &self.pending_initial_params {
                sorted_events.push(ClapBlockEvent {
                    sample_offset: 0,
                    kind: ClapEventKind::ParamValue { param_id, value },
                });
            }
        }
        sorted_events.extend_from_slice(events);
        sorted_events.sort_by_key(|ev| (ev.sample_offset, event_sort_priority(ev.kind)));

        for ev in sorted_events {
            let offset = ev.sample_offset.min((blk - 1) as u32);
            match ev.kind {
                ClapEventKind::NoteOff {
                    key,
                    channel,
                    velocity,
                } => {
                    let clap_ev = NoteOffEvent::new(
                        offset,
                        Pckn::new(0u16, channel.max(0) as u16, key.max(0) as u16, Match::All),
                        velocity.clamp(0.0, 1.0),
                    );
                    self.in_ev_buf.push(&clap_ev);
                }
                ClapEventKind::NoteOffId {
                    key,
                    channel,
                    note_id,
                    velocity,
                } => {
                    let clap_ev = NoteOffEvent::new(
                        offset,
                        Pckn::new(0u16, channel.max(0) as u16, key.max(0) as u16, note_id),
                        velocity.clamp(0.0, 1.0),
                    );
                    self.in_ev_buf.push(&clap_ev);
                }
                ClapEventKind::ParamValue { param_id, value } => {
                    if let Some(clap_id) = ClapId::from_raw(param_id) {
                        let (cookie, clamped) =
                            if let Some(&(sc, mn, mx)) = self.param_meta.get(&param_id) {
                                (Some(sc.0), value.clamp(mn, mx))
                            } else {
                                (None, value)
                            };
                        let mut clap_ev =
                            ParamValueEvent::new(offset, clap_id, Pckn::match_all(), clamped);
                        if let Some(c) = cookie {
                            // SAFETY: Cookie originated from this plugin instance's `get_info`.
                            unsafe {
                                clap_ev.set_cookie(c);
                            }
                        }
                        self.in_ev_buf.push(&clap_ev);
                    }
                }
                ClapEventKind::NoteOn {
                    key,
                    channel,
                    velocity,
                } => {
                    let clap_ev = NoteOnEvent::new(
                        offset,
                        Pckn::new(0u16, channel.max(0) as u16, key.max(0) as u16, Match::All),
                        velocity.clamp(0.0, 1.0),
                    );
                    self.in_ev_buf.push(&clap_ev);
                }
                ClapEventKind::NoteOnId {
                    key,
                    channel,
                    note_id,
                    velocity,
                } => {
                    let clap_ev = NoteOnEvent::new(
                        offset,
                        Pckn::new(0u16, channel.max(0) as u16, key.max(0) as u16, note_id),
                        velocity.clamp(0.0, 1.0),
                    );
                    self.in_ev_buf.push(&clap_ev);
                }
                ClapEventKind::NoteExpression {
                    key,
                    channel,
                    note_id,
                    expression,
                    value,
                } => {
                    let nid = match note_id {
                        Some(id) => Match::Specific(id),
                        None => Match::All,
                    };
                    let (expr_type, clamped) = match expression {
                        ClapNoteExpression::Tuning => {
                            (NoteExpressionType::Tuning, value.clamp(-120.0, 120.0))
                        }
                        ClapNoteExpression::Pan => (NoteExpressionType::Pan, value.clamp(0.0, 1.0)),
                    };
                    let clap_ev = NoteExpressionEvent::new(
                        offset,
                        Pckn::new(0u16, channel.max(0) as u16, key.max(0) as u16, nid),
                        expr_type,
                        clamped,
                    );
                    self.in_ev_buf.push(&clap_ev);
                }
            }
        }

        let clap_transport = TransportEvent {
            header: EventHeader::new_core(0, EventFlags::empty()),
            flags: TransportFlags::HAS_TEMPO
                | TransportFlags::HAS_BEATS_TIMELINE
                | TransportFlags::HAS_SECONDS_TIMELINE
                | TransportFlags::HAS_TIME_SIGNATURE
                | TransportFlags::IS_PLAYING,
            song_pos_beats: BeatTime::from_float(transport.song_pos_beats.max(0.0)),
            song_pos_seconds: SecondsTime::from_float(transport.song_pos_seconds.max(0.0)),
            tempo: transport.tempo,
            tempo_inc: transport.tempo_inc,
            loop_start_beats: BeatTime::from_int(0),
            loop_end_beats: BeatTime::from_int(0),
            loop_start_seconds: SecondsTime::from_int(0),
            loop_end_seconds: SecondsTime::from_int(0),
            bar_start: BeatTime::from_float(transport.bar_start_beats.max(0.0)),
            bar_number: transport.bar_number.max(0),
            time_signature_numerator: transport.tsig_num,
            time_signature_denominator: transport.tsig_den,
        };

        let input_audio = self.in_ports.with_input_buffers(
            self.in_bufs
                .iter_mut()
                .zip(port_has_signal.iter().copied())
                .map(|(port, has_sig)| AudioPortBuffer {
                    latency: 0,
                    channels: AudioPortBufferType::f32_input_only(port.iter_mut().map(move |ch| {
                        if has_sig {
                            InputChannel::variable(&mut ch[..blk])
                        } else {
                            InputChannel::constant(&mut ch[..blk])
                        }
                    })),
                }),
        );

        let mut output_audio = self
            .out_ports
            .with_output_buffers(self.out_bufs.iter_mut().map(|port| AudioPortBuffer {
                latency: 0,
                channels: AudioPortBufferType::f32_output_only(
                    port.iter_mut().map(|ch| &mut ch[..blk]),
                ),
            }));

        let input_events = self.in_ev_buf.as_input();
        let mut output_events = self.out_ev_buf.as_output();
        let steady = u64::try_from(transport.steady_time).ok();

        started
            .process(
                &input_audio,
                &mut output_audio,
                &input_events,
                &mut output_events,
                steady,
                Some(&clap_transport),
            )
            .map_err(|e| {
                ClapError::Message(format!(
                    "CLAP process() failed on '{}': {e}",
                    self.plugin_id
                ))
            })?;

        let out_port_idx = self.ports.main_out_port.ok_or_else(|| {
            ClapError::Message(format!(
                "CLAP plugin '{}' has no audio output port",
                self.plugin_id
            ))
        })?;
        let port = &self.out_bufs[out_port_idx];
        match port.len() {
            0 => {
                main_out.0.fill(0.0);
                main_out.1.fill(0.0);
            }
            1 => {
                for (i, &sample) in port[0][..n].iter().enumerate() {
                    let s = sample as f64;
                    if !s.is_finite() {
                        return Err(ClapError::Message(format!(
                            "CLAP plugin '{}' produced non-finite sample at offset {i}",
                            self.plugin_id
                        )));
                    }
                    main_out.0[i] = s;
                    main_out.1[i] = s;
                }
            }
            _ => {
                for (i, (&left, &right)) in port[0][..n].iter().zip(&port[1][..n]).enumerate() {
                    let l = left as f64;
                    let r = right as f64;
                    if !l.is_finite() || !r.is_finite() {
                        return Err(ClapError::Message(format!(
                            "CLAP plugin '{}' produced non-finite stereo sample at offset {i}",
                            self.plugin_id
                        )));
                    }
                    main_out.0[i] = l;
                    main_out.1[i] = r;
                }
            }
        }

        Ok(())
    }

    pub fn stop(&mut self) {
        let prev = std::mem::replace(&mut self.state, ProcessorState::Transitioning);
        match prev {
            ProcessorState::Started(started) => {
                let stopped = started.stop_processing();
                stopped.access_shared_handler(|s| s.set_audio_thread(None));
                self.state = ProcessorState::Stopped(stopped);
            }
            other => {
                self.state = other;
            }
        }
    }

    fn into_stopped(mut self) -> Option<StoppedPluginAudioProcessor<StemDeskHost>> {
        self.stop();
        let prev = std::mem::replace(&mut self.state, ProcessorState::Transitioning);
        match prev {
            ProcessorState::Stopped(stopped) => Some(stopped),
            _ => None,
        }
    }
}

impl ClapMainHandle {
    pub fn deactivate(mut self, proc: ClapAudioProcessor) {
        if let Some(stopped) = proc.into_stopped() {
            self.instance.deactivate(stopped);
        } else {
            let _ = self.instance.try_deactivate();
        }
    }
}

fn fill_f32_port(port: &mut [Vec<f32>], left: &[f64], right: &[f64], n: usize) {
    let copy_n = n.min(left.len()).min(right.len());
    match port.len() {
        0 => {}
        1 => {
            for i in 0..copy_n {
                port[0][i] = (0.5 * (left[i] + right[i])) as f32;
            }
        }
        _ => {
            for i in 0..copy_n {
                port[0][i] = left[i] as f32;
                port[1][i] = right[i] as f32;
            }
        }
    }
}

fn resolve_input_ports(ports: &[(bool, String)]) -> (Option<usize>, Option<usize>) {
    let mut main_in_port = None;
    for (idx, (is_main, _)) in ports.iter().enumerate() {
        if *is_main {
            main_in_port = Some(idx);
            break;
        }
    }
    if main_in_port.is_none() && !ports.is_empty() {
        main_in_port = Some(0);
    }

    let mut sidechain_in_port = None;
    for (idx, (_, name)) in ports.iter().enumerate() {
        if Some(idx) == main_in_port {
            continue;
        }
        if name.contains("sidechain") {
            sidechain_in_port = Some(idx);
            break;
        }
        if sidechain_in_port.is_none() {
            sidechain_in_port = Some(idx);
        }
    }
    (main_in_port, sidechain_in_port)
}

#[inline]
fn event_sort_priority(kind: ClapEventKind) -> u8 {
    match kind {
        ClapEventKind::NoteOff { .. } | ClapEventKind::NoteOffId { .. } => 0,
        ClapEventKind::ParamValue { .. } => 1,
        ClapEventKind::NoteOn { .. } | ClapEventKind::NoteOnId { .. } => 2,
        ClapEventKind::NoteExpression { .. } => 3,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_resolve_input_ports_fallback_and_sidechain_selection() {
        // Single port without IS_MAIN falls back to main_in_port = Some(0), no sidechain
        let single_no_flag = vec![(false, "input".to_string())];
        assert_eq!(resolve_input_ports(&single_no_flag), (Some(0), None));

        // Two ports without IS_MAIN: port 0 -> main, port 1 -> sidechain
        let two_no_flag = vec![(false, "in".to_string()), (false, "aux".to_string())];
        assert_eq!(resolve_input_ports(&two_no_flag), (Some(0), Some(1)));

        // Explicit IS_MAIN on port 1, sidechain on port 2 preferred over generic aux on port 0
        let explicit = vec![
            (false, "aux".to_string()),
            (true, "main".to_string()),
            (false, "sidechain in".to_string()),
        ];
        assert_eq!(resolve_input_ports(&explicit), (Some(1), Some(2)));

        // Empty ports
        assert_eq!(resolve_input_ports(&[]), (None, None));
    }

    #[test]
    fn test_event_sort_priority_places_note_expression_after_note_on() {
        let off = ClapEventKind::NoteOffId {
            key: 60,
            channel: 0,
            note_id: 1,
            velocity: 0.0,
        };
        let param = ClapEventKind::ParamValue {
            param_id: 1,
            value: 0.5,
        };
        let on = ClapEventKind::NoteOnId {
            key: 60,
            channel: 0,
            note_id: 1,
            velocity: 0.8,
        };
        let expr = ClapEventKind::NoteExpression {
            key: 60,
            channel: 0,
            note_id: Some(1),
            expression: ClapNoteExpression::Tuning,
            value: 2.0,
        };
        assert!(event_sort_priority(off) < event_sort_priority(param));
        assert!(event_sort_priority(param) < event_sort_priority(on));
        assert!(event_sort_priority(on) < event_sort_priority(expr));
    }
}
