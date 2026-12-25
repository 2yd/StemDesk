//! Shared `clack-host` handler implementation with strict thread checking and log capture.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::ThreadId;

use clack_extensions::audio_ports::{AudioPortRescanFlags, HostAudioPorts, HostAudioPortsImpl};
use clack_extensions::latency::{HostLatency, HostLatencyImpl};
use clack_extensions::log::{HostLog, HostLogImpl, LogSeverity};
use clack_extensions::note_ports::{
    HostNotePorts, HostNotePortsImpl, NoteDialects, NotePortRescanFlags,
};
use clack_extensions::params::{
    HostParams, HostParamsImplMainThread, HostParamsImplShared, ParamClearFlags, ParamRescanFlags,
};
use clack_extensions::state::{HostState, HostStateImpl};
use clack_extensions::tail::{HostTail, HostTailImpl};
use clack_extensions::thread_check::{HostThreadCheck, HostThreadCheckImpl};
use clack_host::prelude::*;

pub(crate) struct StemDeskShared {
    main_thread: ThreadId,
    audio_thread: Mutex<Option<ThreadId>>,
    restart_requested: AtomicBool,
    callback_requested: AtomicBool,
    flush_requested: AtomicBool,
    logs: Mutex<Vec<(LogSeverity, String)>>,
}

impl StemDeskShared {
    pub(crate) fn new() -> Self {
        Self {
            main_thread: std::thread::current().id(),
            audio_thread: Mutex::new(None),
            restart_requested: AtomicBool::new(false),
            callback_requested: AtomicBool::new(false),
            flush_requested: AtomicBool::new(false),
            logs: Mutex::new(Vec::new()),
        }
    }

    pub(crate) fn set_audio_thread(&self, tid: Option<ThreadId>) {
        if let Ok(mut guard) = self.audio_thread.lock() {
            *guard = tid;
        }
    }

    #[allow(dead_code)]
    pub(crate) fn take_logs(&self) -> Vec<(LogSeverity, String)> {
        self.logs
            .lock()
            .map(|mut g| std::mem::take(&mut *g))
            .unwrap_or_default()
    }
}

impl<'a> SharedHandler<'a> for StemDeskShared {
    fn request_restart(&self) {
        self.restart_requested.store(true, Ordering::Relaxed);
    }

    fn request_process(&self) {}

    fn request_callback(&self) {
        self.callback_requested.store(true, Ordering::Relaxed);
    }
}

impl HostLogImpl for StemDeskShared {
    fn log(&self, severity: LogSeverity, message: &str) {
        if let Ok(mut guard) = self.logs.lock() {
            guard.push((severity, message.to_owned()));
        }
    }
}

impl HostParamsImplShared for StemDeskShared {
    fn request_flush(&self) {
        self.flush_requested.store(true, Ordering::Relaxed);
    }
}

impl HostThreadCheckImpl for StemDeskShared {
    fn is_main_thread(&self) -> bool {
        std::thread::current().id() == self.main_thread
    }

    fn is_audio_thread(&self) -> bool {
        let cur = std::thread::current().id();
        self.audio_thread
            .lock()
            .map(|g| g.is_some_and(|t| t == cur))
            .unwrap_or(false)
    }
}

pub(crate) struct StemDeskMainThread;

impl<'a> MainThreadHandler<'a> for StemDeskMainThread {}

impl HostAudioPortsImpl for StemDeskMainThread {
    fn is_rescan_flag_supported(&self, _flag: AudioPortRescanFlags) -> bool {
        false
    }

    fn rescan(&self, _flag: AudioPortRescanFlags) {}
}

impl HostNotePortsImpl for StemDeskMainThread {
    fn supported_dialects(&self) -> NoteDialects {
        NoteDialects::CLAP | NoteDialects::MIDI
    }

    fn rescan(&self, _flags: NotePortRescanFlags) {}
}

impl HostParamsImplMainThread for StemDeskMainThread {
    fn rescan(&self, _flags: ParamRescanFlags) {}

    fn clear(&self, _param_id: ClapId, _flags: ParamClearFlags) {}
}

impl HostLatencyImpl for StemDeskMainThread {
    fn changed(&self) {}
}

impl HostStateImpl for StemDeskMainThread {
    fn mark_dirty(&self) {}
}

pub(crate) struct StemDeskAudioProcessor;

impl<'a> AudioProcessorHandler<'a> for StemDeskAudioProcessor {}

impl HostTailImpl for StemDeskAudioProcessor {
    fn changed(&mut self) {}
}

pub(crate) struct StemDeskHost;

impl HostHandlers for StemDeskHost {
    type Shared<'a> = StemDeskShared;
    type MainThread<'a> = StemDeskMainThread;
    type AudioProcessor<'a> = StemDeskAudioProcessor;

    fn declare_extensions(builder: &mut HostExtensions<Self>, _shared: &Self::Shared<'_>) {
        builder
            .register::<HostLog>()
            .register::<HostThreadCheck>()
            .register::<HostAudioPorts>()
            .register::<HostNotePorts>()
            .register::<HostParams>()
            .register::<HostLatency>()
            .register::<HostState>()
            .register::<HostTail>();
    }
}

pub(crate) fn stemdesk_host_info() -> HostInfo {
    HostInfo::new(
        "StemDesk",
        "StemDesk",
        "https://stemdesk.local",
        env!("CARGO_PKG_VERSION"),
    )
    .expect("static StemDesk HostInfo strings contain no NUL bytes")
}
