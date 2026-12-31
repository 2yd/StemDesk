pub mod audio;
pub mod error;
pub mod ir;
pub mod param;
pub mod report;
pub mod runtime;
pub mod spec;
pub mod tempo;
pub mod validate;

pub use audio::{
    ALLOWED_BLOCK_SIZES, ALLOWED_SAMPLE_RATES, AMP_FLOOR, BarRange, DB_FLOOR, DEFAULT_BLOCK_SIZE,
    DEFAULT_SAMPLE_RATE, DitherMode, OutputFormat, StereoBlockMut, StereoBlockRef, StereoBuffer,
    TPDF_DITHER_SEED, amp_to_db, canonical_f64, db_to_amp,
};
pub use error::SchemaError;
pub use ir::{
    AudioEdge, AudioEdgeKind, CanonicalAudioClip, CanonicalBus, CanonicalClapInstrument,
    CanonicalDrumRack, CanonicalDrumRackPad, CanonicalFx, CanonicalFxBranch, CanonicalFxKind,
    CanonicalMacro, CanonicalMaster, CanonicalMidSideChannel, CanonicalNoteBend,
    CanonicalNoteEvent, CanonicalPreset, CanonicalProject, CanonicalSampler, CanonicalSamplerZone,
    CanonicalSection, CanonicalSend, CanonicalSidechain, CanonicalSource, CanonicalStack,
    CanonicalTrack, DagTopology, NodeId, SidechainEdge, TapKind,
};
pub use param::{
    AutomationCurve, Breakpoint, CurveKind, LfoOnlySpec, LfoRate, LfoShape, LfoSpec,
    LinearRampOutcome, Param, SignalOrParam, apply_linear_local_ramp, eval_breakpoints,
    interpolate_segment,
};
pub use report::{
    AudioAnalysis, BandDelta, BandMetrics, BandsProfile, BarMetrics, CacheReport, ChannelInventory,
    FreezeOptions, MaskingClash, MaskingStatus, PdcEdgeReport, PdcReport, PeakLocation,
    ProcessorTelemetry, RefDiffReport, RenderCoverage, RenderMode, RenderOptions,
    RenderRangeReport, RenderReport, TrackPeakContribution,
};
pub use runtime::{AudioProcessor, AudioSource, BlockNoteEvent, NoteEventKind, ProcessContext};
pub use spec::{
    AudioClipSpec, BandshapePoint, BusSpec, BusV1, ClapFxSpec, ClapInstrumentSpec,
    DetailedSendSpec, DetectorMode, DrumRackPadSpec, DrumRackSpec, DynamicEqBandMode,
    DynamicEqBandSpec, EnvCurveMode, EqBandSpec, FormantBand, FormantMode, FxBranchSpec,
    FxChainSpec, FxSpec, FxV1, HumanizeSpec, ImagePhase, MacroBindingSpec, MacroCurve, MacroSpec,
    MasterSpec, MasterV1, MathOp, MidSideChannelSpec, MidiClipSpec, MixInput, ModalModeSpec,
    ModularNodeSpec, ModularSpec, MultibandSplitBand, NoteBendDetailedSpec, NoteBendInput,
    NoteBendPoint, NoteBendTimeUnit, NoteInput, NoteKey, OscWave, OttBandSpec, OttBands,
    ParamTargets, PatternSpec, PolyphonyMode, PresetRef, ProjectDocument, ProjectV1, ProjectV2,
    RichNoteSpec, RoomMode, SamplerSpec, SamplerZoneSpec, SaturateMode, SectionSpec, SendSpec,
    SendTap, SidechainSpec, SidechainTap, StackFilterSpec, StackSpec, StepGridSpec, StretchMode,
    SubgraphSpec, SvfMode, TrackClipSpec, TrackMacroEntry, TrackSpec, TrackV1, UnisonSpec,
    ZoneAdsrSpec, ZoneFilterSpec, ZoneMode, ZonePitchEnvSpec,
};
pub use tempo::{
    BarBeat, TempoCurve, TempoMap, TempoPoint, TempoSegment, TimeSig, parse_bar_range,
};
pub use validate::{
    AssetValidator, AudioFileMeta, CompiledClipNoteTiming, CompiledInlineClipTimings,
    EffectiveParamSource, EffectiveTarget, MacroOwnershipEntry, MacroOwnershipMap, RawMidiNote,
    RealizedDetachClip, SURGE_XT_CLAP_ID, compile_inline_midi_clip_note_timings, compile_project,
    compiled_track_note_onsets, compiled_track_note_onsets_with_validator, eval_param_at_beat,
    is_filesystem_plugin_path, json_schema, load_and_compile, parse_note_key, parse_project,
    posix_relative_path, realize_clip_repeat_for_detach, resolve_macro_ownership,
    rewrite_project_paths, tempo_map_from_project_v2,
};
