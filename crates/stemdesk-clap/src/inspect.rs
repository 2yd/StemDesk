//! Headless CLAP plugin inspection (descriptors, ports, parameters, post-activate latency/tail).

use std::ffi::{CStr, CString};
use std::io::Cursor;
use std::path::PathBuf;

use clack_extensions::audio_ports::{AudioPortFlags, AudioPortInfoBuffer, PluginAudioPorts};
use clack_extensions::latency::PluginLatency;
use clack_extensions::note_ports::{NotePortInfoBuffer, PluginNotePorts};
use clack_extensions::params::{ParamInfoBuffer, ParamInfoFlags, PluginParams};
use clack_extensions::render::{PluginRender, RenderMode};
use clack_extensions::state::PluginState;
use clack_extensions::tail::{PluginTail, TailLength};
use clack_host::prelude::*;
use serde::{Deserialize, Serialize};

use crate::ClapError;
use crate::host::{
    StemDeskAudioProcessor, StemDeskHost, StemDeskMainThread, StemDeskShared, stemdesk_host_info,
};
use crate::preset::{PresetSource, resolve_state_bytes};
use crate::scanner::resolve_plugin_bundle;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AudioPortInfo {
    pub id: u32,
    pub name: String,
    pub channels: u32,
    pub is_main: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NotePortInfo {
    pub id: u32,
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ParamInfo {
    pub id: u32,
    pub name: String,
    pub module: String,
    pub min: f64,
    pub max: f64,
    pub default: f64,
    pub current: f64,
    pub formatted_value: Option<String>,
    pub automatable: bool,
    pub modulatable: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginInspection {
    pub id: String,
    pub name: String,
    pub vendor: Option<String>,
    pub version: Option<String>,
    pub bundle_path: PathBuf,
    pub audio_inputs: Vec<AudioPortInfo>,
    pub audio_outputs: Vec<AudioPortInfo>,
    pub note_inputs: Vec<NotePortInfo>,
    pub latency_samples: Option<u32>,
    pub tail_samples: Option<u32>,
    pub params: Vec<ParamInfo>,
}

fn opt_cstr(c: Option<&CStr>) -> Option<String> {
    c.map(|s| s.to_string_lossy().trim().to_owned())
        .filter(|s| !s.is_empty())
}

pub fn inspect_plugin(
    id_or_path: &str,
    preset: Option<&PresetSource>,
    probe_latency: bool,
    extra_paths: &[PathBuf],
) -> Result<PluginInspection, ClapError> {
    let (bundle_path, plugin_id) = resolve_plugin_bundle(id_or_path, extra_paths)?;
    // SAFETY: Loads external CLAP shared library via `clap_entry`.
    let entry = unsafe { PluginEntry::load(&bundle_path) }.map_err(|e| {
        ClapError::Message(format!("Failed to load {}: {e}", bundle_path.display()))
    })?;

    let factory = entry.get_plugin_factory().ok_or_else(|| {
        ClapError::Message(format!(
            "CLAP bundle {} exposes no plugin factory",
            bundle_path.display()
        ))
    })?;

    let desc = factory
        .plugin_descriptors()
        .find(|d| d.id().and_then(|s| s.to_str().ok()) == Some(plugin_id.as_str()))
        .ok_or_else(|| {
            ClapError::Message(format!(
                "Plugin ID '{plugin_id}' not found inside {}",
                bundle_path.display()
            ))
        })?;

    let name = opt_cstr(desc.name()).unwrap_or_else(|| plugin_id.clone());
    let vendor = opt_cstr(desc.vendor());
    let version = opt_cstr(desc.version());

    let plugin_id_c = CString::new(plugin_id.as_str())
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

    if let Some(p) = preset
        && let Some(state_bytes) = resolve_state_bytes(p, true)?
    {
        let handle = instance.plugin_handle();
        let state_ext = handle.get_extension::<PluginState>().ok_or_else(|| {
            ClapError::Message(format!("Plugin '{plugin_id}' does not support clap.state"))
        })?;
        let mut cursor = Cursor::new(state_bytes.as_slice());
        state_ext
            .load(&handle, &mut cursor)
            .map_err(|e| ClapError::Message(format!("clap.state load failed: {e}")))?;
    }

    let (audio_inputs, audio_outputs, note_inputs, params) = {
        let handle = instance.plugin_handle();

        let mut audio_inputs = Vec::new();
        let mut audio_outputs = Vec::new();
        if let Some(ap) = handle.get_extension::<PluginAudioPorts>() {
            let mut buf = AudioPortInfoBuffer::new();
            for i in 0..ap.count(&handle, true) {
                if let Some(info) = ap.get(&handle, i, true, &mut buf) {
                    audio_inputs.push(AudioPortInfo {
                        id: info.id.get(),
                        name: String::from_utf8_lossy(info.name).into_owned(),
                        channels: info.channel_count,
                        is_main: info.flags.contains(AudioPortFlags::IS_MAIN),
                    });
                }
            }
            for i in 0..ap.count(&handle, false) {
                if let Some(info) = ap.get(&handle, i, false, &mut buf) {
                    audio_outputs.push(AudioPortInfo {
                        id: info.id.get(),
                        name: String::from_utf8_lossy(info.name).into_owned(),
                        channels: info.channel_count,
                        is_main: info.flags.contains(AudioPortFlags::IS_MAIN),
                    });
                }
            }
        }

        let mut note_inputs = Vec::new();
        if let Some(np) = handle.get_extension::<PluginNotePorts>() {
            let mut buf = NotePortInfoBuffer::new();
            for i in 0..np.count(&handle, true) {
                if let Some(info) = np.get(&handle, i, true, &mut buf) {
                    note_inputs.push(NotePortInfo {
                        id: info.id.get(),
                        name: String::from_utf8_lossy(info.name).into_owned(),
                    });
                }
            }
        }

        let mut params = Vec::new();
        if let Some(p_ext) = handle.get_extension::<PluginParams>() {
            let count = p_ext.count(&handle);
            params.reserve(count as usize);
            let mut pbuf = ParamInfoBuffer::new();
            let mut text_buf = [0u8; 128];
            for i in 0..count {
                if let Some(info) = p_ext.get_info(&handle, i, &mut pbuf) {
                    let cur = p_ext
                        .get_value(&handle, info.id)
                        .filter(|v| v.is_finite())
                        .unwrap_or(info.default_value);
                    let formatted_value = p_ext
                        .value_to_text(&handle, info.id, cur, &mut text_buf)
                        .ok()
                        .map(|s| String::from_utf8_lossy(s).trim().to_owned())
                        .filter(|s| !s.is_empty());
                    params.push(ParamInfo {
                        id: info.id.get(),
                        name: String::from_utf8_lossy(info.name).into_owned(),
                        module: String::from_utf8_lossy(info.module).into_owned(),
                        min: info.min_value,
                        max: info.max_value,
                        default: info.default_value,
                        current: cur,
                        formatted_value,
                        automatable: info.flags.contains(ParamInfoFlags::IS_AUTOMATABLE),
                        modulatable: info.flags.contains(ParamInfoFlags::IS_MODULATABLE),
                    });
                }
            }
        }

        (audio_inputs, audio_outputs, note_inputs, params)
    };

    let (latency_samples, tail_samples) = if probe_latency {
        {
            let handle = instance.plugin_handle();
            if let Some(render_ext) = handle.get_extension::<PluginRender>() {
                let _ = render_ext.set(&handle, RenderMode::Offline);
            }
        }
        let cfg = PluginAudioConfiguration {
            sample_rate: 48_000.0,
            min_frames_count: 128,
            max_frames_count: 128,
        };
        let stopped = instance
            .activate(|_, _| StemDeskAudioProcessor, cfg)
            .map_err(|e| ClapError::Message(format!("Probe activation failed: {e}")))?;

        let lat = {
            let handle = instance.plugin_handle();
            handle
                .get_extension::<PluginLatency>()
                .map(|l| l.get(&handle))
        };

        let tail = match stopped.start_processing() {
            Ok(mut started) => {
                let ahandle = started.plugin_handle();
                let t = ahandle.get_extension::<PluginTail>().and_then(|t_ext| {
                    match t_ext.get(&ahandle) {
                        TailLength::Finite(n) => Some(n),
                        TailLength::Infinite => None,
                    }
                });
                let stopped_again = started.stop_processing();
                instance.deactivate(stopped_again);
                t
            }
            Err(_) => {
                let _ = instance.try_deactivate();
                None
            }
        };

        (lat, tail)
    } else {
        (None, None)
    };

    Ok(PluginInspection {
        id: plugin_id,
        name,
        vendor,
        version,
        bundle_path,
        audio_inputs,
        audio_outputs,
        note_inputs,
        latency_samples,
        tail_samples,
        params,
    })
}
