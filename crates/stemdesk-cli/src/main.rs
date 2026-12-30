mod audio_cmd;
mod delta;
mod diagnostic;
mod guide;
mod history;
mod iteration;
mod migrate;
mod mutate;
mod query;
mod receipt;
mod storage;
mod transform;
mod view;

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::{fs, io::Read};

use anyhow::{Result, bail};
use clap::{Args, Parser, Subcommand, ValueEnum};
use serde_json::{Value, json};
use stemdesk_clap::preset::inspect_surge_fxp;
use stemdesk_engine::{compile_and_validate, freeze_project, render_project};
use stemdesk_schema::{
    ALLOWED_BLOCK_SIZES, BarRange, DEFAULT_BLOCK_SIZE, DitherMode, FreezeOptions, OutputFormat,
    RenderOptions, parse_bar_range,
};

use crate::history::{
    latest_undo_snapshot, list_snapshots, load_revision, lock_project, save_snapshot,
    unified_diff_docs,
};
use crate::mutate::{revision, run_edit, run_patch, run_set, transact};

#[derive(Debug, Parser)]
#[command(
    name = "desk",
    version = env!("CARGO_PKG_VERSION"),
    about = "StemDesk vNext — Agent-Native Offline CLI DAW"
)]
struct Cli {
    /// Indent JSON for interactive use
    #[arg(long, global = true)]
    pretty: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum CliFormat {
    Pcm24,
    F32,
}

impl From<CliFormat> for OutputFormat {
    fn from(value: CliFormat) -> Self {
        match value {
            CliFormat::Pcm24 => OutputFormat::Pcm24,
            CliFormat::F32 => OutputFormat::F32,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum CliDither {
    Tpdf,
    None,
}

impl From<CliDither> for DitherMode {
    fn from(value: CliDither) -> Self {
        match value {
            CliDither::Tpdf => DitherMode::Tpdf,
            CliDither::None => DitherMode::None,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum CliRefDiffMetric {
    #[value(name = "max_band_abs")]
    MaxBandAbs,
    Lufs,
    Rms,
    Crest,
    Width,
}

impl From<CliRefDiffMetric> for stemdesk_analyze::ref_diff::WindowRankMetric {
    fn from(value: CliRefDiffMetric) -> Self {
        match value {
            CliRefDiffMetric::MaxBandAbs => Self::MaxBandAbs,
            CliRefDiffMetric::Lufs => Self::Lufs,
            CliRefDiffMetric::Rms => Self::Rms,
            CliRefDiffMetric::Crest => Self::Crest,
            CliRefDiffMetric::Width => Self::Width,
        }
    }
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Edit and preview in one call. Commit the project only after a successful render
    Iterate(iteration::Iterate),
    /// Compare independent edit sets with one unchanged baseline, producing matched WAV pairs
    BatchAb(iteration::Batch),
    /// Start here for a compact, offline workflow
    Guide,
    /// List valid names without expanding any definitions
    List { group: guide::Group },
    /// Compact format 2 parameters, defaults and automation (e.g. compress attack)
    Describe { name: String, field: Option<String> },
    /// List built-in projects, inspect one or save a new runnable JSON file
    Examples {
        name: Option<String>,
        #[arg(short, long, requires = "name")]
        out: Option<PathBuf>,
    },
    /// Validate a format 1 to 2 conversion. With -o, write a new sibling project
    Migrate {
        file: PathBuf,
        #[arg(long, conflicts_with = "out")]
        dry_run: bool,
        #[arg(short, long)]
        out: Option<PathBuf>,
    },
    /// Measure or trim disk cache (prune is read-only until --apply)
    Cache {
        #[command(subcommand)]
        action: storage::Action,
    },
    /// Estimate full-render cache bytes and downstream invalidation without rendering
    ExplainCache {
        file: PathBuf,
        /// Simulate changing gain or FX on this channel
        #[arg(long)]
        changed: Option<String>,
        /// Include changes to the track source and its dry sidechains
        #[arg(long, requires = "changed")]
        source: bool,
    },
    /// Emit Draft 2020-12 JSON Schema for StemDesk project files
    Schema {
        /// One schema definition or FX type (e.g. TrackSpec, duck)
        #[arg(long = "type")]
        kind: Option<String>,
        #[arg(short, long)]
        out: Option<PathBuf>,
    },

    /// Validate project schema, assets, and DAG acyclicity
    Check {
        file: PathBuf,
        /// Include compiled note onset beats for this track ID
        #[arg(long)]
        track_onsets: Option<String>,
    },

    /// Render an offline, interactive HTML view of a project and its stems
    View {
        file: PathBuf,
        /// Embed/package only these comma-separated audition channels plus the full master
        #[arg(long, value_delimiter = ',')]
        only: Vec<String>,
        /// Package only the master mix audio (still shows full arrangement & waveforms)
        #[arg(long, conflicts_with = "only")]
        mix_only: bool,
        /// Write a single self-contained .html file instead of a lightweight directory bundle
        #[arg(long)]
        single_file: bool,
        /// Output directory (default: <stem>-view) or .html path (implies --single-file)
        #[arg(short, long)]
        out: Option<PathBuf>,
        /// Skip cache reads, writes and eviction
        #[arg(long)]
        no_cache: bool,
        /// Post-render cache budget in MiB (default 1024, 0 disables caching)
        #[arg(long, conflicts_with = "no_cache")]
        cache_mib: Option<u64>,
        /// Add a trusted plugin search path (repeatable)
        #[arg(long = "clap-path")]
        clap_paths: Vec<PathBuf>,
    },

    /// Read one or more authoring paths without validating assets
    Get {
        file: PathBuf,
        #[arg(required = true)]
        keys: Vec<String>,
        /// Resolve post-default / post-macro effective values and macro ownership
        #[arg(long, conflicts_with_all = ["bars", "include_overlapping"])]
        effective: bool,
        /// Evaluate automatable effective parameters at this musical beat (requires --effective)
        #[arg(long, requires = "effective")]
        beat: Option<f64>,
        /// Scope notes or automation curve reads to one-based bars (e.g. 3..5)
        #[arg(long)]
        bars: Option<String>,
        /// Include notes that start before --bars and ring into the window
        #[arg(long, requires = "bars")]
        include_overlapping: bool,
    },

    /// Inspect a compact session receipt for a take or batch directory
    Receipt {
        /// Take directory (report.json / take.json) or batch directory (batch.json)
        dir: PathBuf,
        /// Return untruncated raw edit payloads instead of compact bounded summaries
        #[arg(long)]
        full_edits: bool,
    },

    /// Inspect a saved render summary or one channel / effect
    Report {
        file: PathBuf,
        /// Only changes from another take directory or report.json
        #[arg(
            long,
            conflicts_with_all = ["timing", "masking", "peaks", "bars", "tracks_summary"]
        )]
        compare: Option<PathBuf>,
        /// Compare decoded PCM samples within the rendered window (requires --compare)
        #[arg(long, requires = "compare")]
        pcm_check: bool,
        /// Return just stage timings, range and cache counters
        #[arg(
            long,
            conflicts_with_all = ["track", "masking", "peaks", "bars", "tracks_summary"]
        )]
        timing: bool,
        /// Return frequency masking clashes (with cross-stem phase correlation)
        #[arg(
            long,
            conflicts_with_all = ["track", "peaks", "bars", "tracks_summary"]
        )]
        masking: bool,
        /// Return true-peak location, top contributors, and per-channel peak summary
        #[arg(long, conflicts_with_all = ["fx", "bars", "tracks_summary"])]
        peaks: bool,
        /// Return per-bar loudness, RMS, peak, correlation and crest metrics
        #[arg(long, conflicts_with_all = ["fx", "tracks_summary"])]
        bars: bool,
        /// Return a compact vitals table for master, tracks, and buses
        #[arg(long, conflicts_with = "track")]
        tracks_summary: bool,
        #[arg(long, alias = "bus")]
        track: Option<String>,
        #[arg(long, requires = "track")]
        fx: Option<String>,
    },

    /// Apply dot-path assignments and/or deletions in one validated transaction
    Edit {
        file: PathBuf,
        #[arg(long, conflicts_with = "ops_file")]
        ops: Option<String>,
        /// Read a JSON object from a file or "-" for stdin
        #[arg(long = "file")]
        ops_file: Option<PathBuf>,
        /// Delete a dot-path key or array/FX entry (repeatable)
        #[arg(long = "delete")]
        deletes: Vec<String>,
        /// Validate and show unified diff without writing or snapshotting
        #[arg(long)]
        dry_run: bool,
        /// Require the exact revision from get/check
        #[arg(long)]
        if_rev: Option<String>,
    },

    /// Print authoring JSON, compiled Canonical IR (--ir), or a filtered subtree
    Show {
        file: PathBuf,
        #[arg(long)]
        ir: bool,
        #[arg(long)]
        track: Option<String>,
        #[arg(long, conflicts_with = "track")]
        bus: Option<String>,
    },

    /// Surgical dot-path mutation supporting numeric FX indices and named FX IDs
    Set {
        file: PathBuf,
        key: String,
        #[arg(allow_hyphen_values = true)]
        value: String,
        /// Require the exact revision from get
        #[arg(long)]
        if_rev: Option<String>,
    },

    /// Atomic RFC 6902 JSON Patch / RFC 7396 Merge Patch (or inspect a Surge .fxp preset)
    Patch {
        file: PathBuf,
        #[arg(long, allow_hyphen_values = true)]
        ops: Option<String>,
        #[arg(long = "file")]
        patch_file: Option<PathBuf>,
        #[arg(long)]
        merge: bool,
        /// Require the exact revision from get
        #[arg(long)]
        if_rev: Option<String>,
    },

    /// Render mix, stems, report.json, and portable settings.json atomically
    Render {
        file: PathBuf,
        #[arg(short, long)]
        out: PathBuf,
        /// Comma-separated track IDs. Required sidechain inputs stay active
        #[arg(long)]
        solo: Option<String>,
        /// Fold the tail into the start. Full project only
        #[arg(long = "loop")]
        loop_render: bool,
        /// Keep full analysis but omit stem WAVs
        #[arg(long)]
        mix_only: bool,
        /// Render the same mix without stem export, stem analysis, masking or per-bar metrics
        #[arg(long, conflicts_with = "verbose_report")]
        preview: bool,
        /// One-based bars, e.g. 3..5 selects bars 3 and 4
        #[arg(long)]
        bars: Option<String>,
        /// Named section instead of --bars (see check)
        #[arg(long)]
        section: Option<String>,
        /// Override FX warmup for a range. 0 can truncate tails. Overlapping notes still warm up
        #[arg(long)]
        preroll_bars: Option<u32>,
        /// Seek through clips using estimated FX warmup. May change stateful tails
        #[arg(long, conflicts_with = "preroll_bars")]
        fast_range: bool,
        /// Reuse a full mix attenuation in dB (-120..0). Ceiling still takes priority
        #[arg(long, allow_negative_numbers = true)]
        safety_gain_db: Option<f64>,
        /// Skip cache reads, writes and eviction
        #[arg(long)]
        no_cache: bool,
        /// Post-render cache budget in MiB (default 1024, 0 disables caching)
        #[arg(long, conflicts_with = "no_cache")]
        cache_mib: Option<u64>,
        /// Override the shared .stemdesk-cache next to the project
        #[arg(long)]
        cache_dir: Option<PathBuf>,
        /// DSP block length in frames. Changing it invalidates cache keys
        #[arg(long, default_value_t = DEFAULT_BLOCK_SIZE)]
        block_size: usize,
        /// Master WAV encoding
        #[arg(long, value_enum, default_value_t = CliFormat::Pcm24)]
        format: CliFormat,
        /// PCM24 quantization dither
        #[arg(long, value_enum, default_value_t = CliDither::Tpdf)]
        dither: CliDither,
        /// Include per-channel bar statistics in report.json
        #[arg(long)]
        verbose_report: bool,
        /// Print the complete report instead of the summary
        #[arg(long)]
        full: bool,
        /// Include FX metrics for one track, bus or master in the summary
        #[arg(long, conflicts_with = "full")]
        focus: Option<String>,
        /// Add a trusted plugin search path (repeatable)
        #[arg(long = "clap-path")]
        clap_paths: Vec<PathBuf>,
    },

    /// Analyze loudness, true peak, 7-band spectrum, stereo width, and warnings
    Analyze {
        file: PathBuf,
        /// Tempo in BPM for bar/beat peak location and per-bar metrics
        #[arg(long)]
        bpm: Option<f64>,
        /// Slice and analyze one-based bars, e.g. 3..5 selects bars 3 and 4 (requires --bpm)
        #[arg(long, conflicts_with_all = ["start_sec", "duration_sec"])]
        bars: Option<String>,
        /// Start offset in seconds for excerpt analysis
        #[arg(long)]
        start_sec: Option<f64>,
        /// Excerpt duration in seconds
        #[arg(long, alias = "seconds")]
        duration_sec: Option<f64>,
        /// Include per-bar loudness, peak, correlation, and crest breakdown (requires --bpm)
        #[arg(long)]
        detailed_bars: bool,
        /// Include 7-band spectral profile (bands) in stdout output
        #[arg(long)]
        full: bool,
    },

    /// Compare a mix against a loudness-matched reference track
    #[command(name = "ref-diff")]
    RefDiff {
        mix: PathBuf,
        reference: PathBuf,
        /// Start offset in seconds for the mix excerpt
        #[arg(long)]
        mix_start: Option<f64>,
        /// Start offset in seconds for the reference excerpt
        #[arg(long)]
        ref_start: Option<f64>,
        /// Excerpt duration in seconds (aligned from --mix-start / --ref-start)
        #[arg(
            long,
            alias = "duration",
            alias = "duration-sec",
            conflicts_with = "bars"
        )]
        seconds: Option<f64>,
        /// Tempo in BPM (required for --bars or --by-bar)
        #[arg(long)]
        bpm: Option<f64>,
        /// One-based bars, e.g. 1..5 (requires --bpm; combines with --mix-start / --ref-start)
        #[arg(long)]
        bars: Option<String>,
        /// Include per-bar loudness-matched comparison windows (requires --bpm)
        #[arg(long)]
        by_bar: bool,
        /// Return only the worst K bars ranked by --metric (requires --by-bar)
        #[arg(long, requires = "by_bar")]
        top: Option<usize>,
        /// Ranking metric for --by-bar --top
        #[arg(long, value_enum, default_value_t = CliRefDiffMetric::MaxBandAbs)]
        metric: CliRefDiffMetric,
        /// Write the full untruncated JSON report to this path
        #[arg(short, long)]
        out: Option<PathBuf>,
    },

    /// Loudness-matched A/B render with a 0.5 second pause
    Ab {
        a: PathBuf,
        b: PathBuf,
        #[arg(short, long)]
        out: PathBuf,
        /// Start offset in seconds for input A
        #[arg(long, alias = "ref-start")]
        a_start: Option<f64>,
        /// Start offset in seconds for input B
        #[arg(long, alias = "mix-start")]
        b_start: Option<f64>,
        /// Excerpt duration in seconds (slices both inputs to equal length)
        #[arg(
            long,
            alias = "duration",
            alias = "duration-sec",
            conflicts_with = "bars"
        )]
        seconds: Option<f64>,
        /// Tempo in BPM (required for --bars)
        #[arg(long)]
        bpm: Option<f64>,
        /// One-based bars, e.g. 1..5 (requires --bpm)
        #[arg(long)]
        bars: Option<String>,
    },

    /// Bounce selected or all track sources to portable F32 WAVs + frozen.json
    Freeze {
        file: PathBuf,
        #[arg(short, long)]
        out: PathBuf,
        /// Comma-separated track IDs (default all)
        #[arg(long)]
        tracks: Option<String>,
        /// Skip cache reads, writes and eviction
        #[arg(long)]
        no_cache: bool,
        /// Post-render cache budget in MiB (default 1024, 0 disables caching)
        #[arg(long, conflicts_with = "no_cache")]
        cache_mib: Option<u64>,
        /// Override the shared .stemdesk-cache next to the project
        #[arg(long)]
        cache_dir: Option<PathBuf>,
        /// DSP block length in frames. Changing it invalidates cache keys
        #[arg(long, default_value_t = DEFAULT_BLOCK_SIZE)]
        block_size: usize,
        /// Add a trusted plugin search path (repeatable)
        #[arg(long = "clap-path")]
        clap_paths: Vec<PathBuf>,
    },

    /// Scaffold a StemDesk project from local audio stems
    Init {
        file: PathBuf,
        #[arg(required = true)]
        audio: Vec<PathBuf>,
        #[arg(long)]
        bpm: f64,
        #[arg(long)]
        bars: Option<u32>,
        #[arg(long, default_value_t = 2)]
        format: u8,
    },

    /// Save an immutable tagged snapshot of a project
    Save { file: PathBuf, tag: String },

    /// List saved project snapshots
    History { file: PathBuf },

    /// Unified diff against a snapshot (matches full revision ID, latest tag, or unique prefix)
    Diff { file: PathBuf, revision: String },

    /// Restore a saved snapshot (matches full revision ID, latest tag, or unique prefix)
    Restore {
        file: PathBuf,
        revision: String,
        /// Require the exact revision from get
        #[arg(long)]
        if_rev: Option<String>,
    },

    /// Shorthand to restore the most recent automatic pre-mutation backup
    Undo {
        file: PathBuf,
        /// Require the exact revision from get/check
        #[arg(long)]
        if_rev: Option<String>,
    },

    /// Discover and inspect cross-platform CLAP plugins
    Plugin(PluginArgs),

    /// Inspect environment, CPU cores, sample rates, and installed CLAP plugins
    Doctor {
        #[arg(long = "path")]
        paths: Vec<PathBuf>,
    },
}

#[derive(Debug, Args)]
struct PluginArgs {
    #[command(subcommand)]
    sub: PluginCommand,
}

#[derive(Debug, Subcommand)]
enum PluginCommand {
    /// Scan system and CLAP_PATH directories for installed CLAP plugins
    List {
        #[arg(long = "path")]
        paths: Vec<PathBuf>,
    },
    /// Inspect CLAP descriptors, ports, extensions, and parameters
    Inspect {
        id_or_path: String,
        #[arg(long)]
        preset: Option<PathBuf>,
        #[arg(long)]
        probe_latency: bool,
        #[arg(long)]
        filter: Option<String>,
        #[arg(long = "path")]
        paths: Vec<PathBuf>,
    },
}

fn select_range(
    ir: &stemdesk_schema::CanonicalProject,
    bars: Option<&str>,
    section: Option<&str>,
    focus: Option<&str>,
) -> Result<Option<BarRange>> {
    let bar_range = if let Some(b_spec) = bars {
        Some(parse_bar_range(b_spec, ir.total_bars)?)
    } else if let Some(sec_name) = section {
        let sec = ir.find_section(sec_name).ok_or_else(|| {
            let available: Vec<&str> = ir.sections.iter().map(|s| s.name.as_str()).collect();
            diagnostic::failure(
                "UNKNOWN_SECTION",
                json!({"section": sec_name, "available": available}),
                format!("Unknown section {sec_name:?}; available: {available:?}"),
            )
        })?;
        Some(BarRange {
            start_bar: sec.start_bar,
            end_bar: sec.end_bar,
        })
    } else {
        None
    };

    if let Some(name) = focus
        && name != "master"
        && !ir.tracks.contains_key(name)
        && !ir.buses.contains_key(name)
    {
        bail!(diagnostic::failure(
            "TRACK_NOT_FOUND",
            json!({"track":name}),
            "Unknown focus channel"
        ))
    }
    Ok(bar_range)
}

fn split_csv(raw: Option<String>) -> Option<Vec<String>> {
    raw.map(|s| {
        s.split(',')
            .map(str::trim)
            .filter(|x| !x.is_empty())
            .map(String::from)
            .collect()
    })
}

fn is_fxp_file(path: &Path) -> bool {
    if path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("fxp"))
    {
        return true;
    }
    if let Ok(bytes) = fs::read(path)
        && bytes.len() >= 4
        && &bytes[..4] == b"CcnK"
    {
        return true;
    }
    false
}

fn read_ops(file: &Path) -> Result<String> {
    if file == Path::new("-") {
        let mut text = String::new();
        std::io::stdin().read_to_string(&mut text)?;
        Ok(text)
    } else {
        Ok(fs::read_to_string(file)?)
    }
}

fn dispatch(cli: Cli) -> Result<Value> {
    match cli.command {
        Command::Iterate(args) => iteration::iterate(args),
        Command::BatchAb(args) => iteration::batch(args),
        Command::Guide => Ok(guide::guide()),
        Command::List { group } => guide::list(group),
        Command::Describe { name, field } => guide::describe(&name, field.as_deref()),
        Command::Examples { name, out } => guide::examples(name.as_deref(), out.as_deref()),
        Command::Migrate { file, out, .. } => migrate::run(&file, out.as_deref()),
        Command::Cache { action } => storage::run(action),
        Command::ExplainCache {
            file,
            changed,
            source,
        } => storage::explain(&file, changed.as_deref(), source),
        Command::Get {
            file,
            keys,
            effective,
            beat,
            bars,
            include_overlapping,
        } => {
            if effective {
                query::read_effective(&file, &keys, beat)
            } else if let Some(bars_spec) = bars {
                query::read_bars(&file, &keys, &bars_spec, include_overlapping)
            } else {
                query::read(&file, &keys)
            }
        }
        Command::Receipt { dir, full_edits } => receipt::inspect(&dir, full_edits),
        Command::Report {
            file,
            track,
            fx,
            timing,
            masking,
            peaks,
            bars,
            tracks_summary,
            compare,
            pcm_check,
        } => {
            if let Some(base) = compare {
                let base_rep = query::load_report(&base)?;
                let cur_rep = query::load_report(&file)?;
                let mut changes =
                    delta::compare(&base_rep, &cur_rep, track.as_deref(), fx.as_deref())?;
                if pcm_check {
                    delta::attach_pcm_check(
                        &mut changes,
                        &delta::wav_for_take(&base, &base_rep),
                        &delta::wav_for_take(&file, &cur_rep),
                    )?;
                }
                Ok(changes)
            } else {
                let view = if timing {
                    query::ReportView::Timing
                } else if masking {
                    query::ReportView::Masking
                } else if peaks {
                    query::ReportView::Peaks
                } else if bars {
                    query::ReportView::Bars
                } else if tracks_summary {
                    query::ReportView::TracksSummary
                } else {
                    query::ReportView::Default
                };
                query::report(&file, track.as_deref(), fx.as_deref(), view)
            }
        }
        Command::Edit {
            file,
            ops,
            ops_file,
            deletes,
            dry_run,
            if_rev,
        } => {
            let text = match (ops, ops_file) {
                (Some(s), None) => Some(s),
                (None, Some(p)) => Some(read_ops(&p)?),
                (None, None) if !deletes.is_empty() => None,
                _ => bail!("Specify --ops, --file, or --delete"),
            };
            run_edit(
                &fs::canonicalize(file)?,
                text.as_deref(),
                &deletes,
                if_rev.as_deref(),
                dry_run,
            )
        }
        Command::Schema { out, kind } => {
            let val = query::schema(kind.as_deref())?;
            if let Some(dest) = out {
                if let Some(parent) = dest.parent()
                    && !parent.as_os_str().is_empty()
                {
                    fs::create_dir_all(parent)?;
                }
                let mut text = serde_json::to_string_pretty(&val)?;
                text.push('\n');
                fs::write(&dest, text)?;
                Ok(json!({ "path": dest.display().to_string() }))
            } else {
                Ok(val)
            }
        }

        Command::View {
            file,
            only,
            mix_only,
            single_file,
            out,
            no_cache,
            cache_mib,
            clap_paths,
        } => view::export(view::ExportOptions {
            file,
            out,
            no_cache,
            cache_mib,
            clap_paths,
            only,
            mix_only,
            single_file,
        }),
        Command::Check { file, track_onsets } => {
            let path = fs::canonicalize(&file).unwrap_or(file);
            let raw = fs::read_to_string(&path)?;
            let rev = revision(&raw);
            let (doc, ir) = compile_and_validate(&path)?;
            let tracks: Vec<String> = ir.tracks.keys().cloned().collect();
            let buses: Vec<String> = ir.buses.keys().cloned().collect();
            let sections: Vec<Value> = ir
                .sections
                .iter()
                .map(|s| {
                    json!({
                        "name": s.name,
                        "start_bar": s.start_bar,
                        "end_bar": s.end_bar,
                    })
                })
                .collect();

            let mut track_details = serde_json::Map::new();
            for (id, t) in &ir.tracks {
                let source = match &t.source {
                    stemdesk_schema::CanonicalSource::AudioClips { .. } => "audio_clips",
                    stemdesk_schema::CanonicalSource::Stack { .. } => "stack",
                    stemdesk_schema::CanonicalSource::Sampler { .. } => "sampler",
                    stemdesk_schema::CanonicalSource::Modular { .. } => "modular",
                    stemdesk_schema::CanonicalSource::DrumRack { .. } => "drum_rack",
                    stemdesk_schema::CanonicalSource::Clap { .. } => "clap",
                };
                let mut info = json!({
                    "source": source,
                    "output": t.output.as_ref().map_or("none", |n| n.display_name()),
                });
                if t.mute {
                    info["mute"] = json!(true);
                }
                if !t.sends.is_empty() {
                    let sends: Vec<&str> = t.sends.keys().map(String::as_str).collect();
                    info["sends"] = json!(sends);
                }
                if !t.fx.is_empty() {
                    let fx: Vec<&str> = t.fx.iter().map(|f| f.id.as_str()).collect();
                    info["fx"] = json!(fx);
                }
                if !t.macros.is_empty() {
                    let macros: Vec<&str> = t.macros.keys().map(String::as_str).collect();
                    info["macros"] = json!(macros);
                }
                track_details.insert(id.clone(), info);
            }

            let mut bus_details = serde_json::Map::new();
            for (id, b) in &ir.buses {
                let mut info = json!({
                    "output": b.output.as_ref().map_or("none", |n| n.display_name()),
                });
                if b.mute {
                    info["mute"] = json!(true);
                }
                if !b.sends.is_empty() {
                    let sends: Vec<&str> = b.sends.keys().map(String::as_str).collect();
                    info["sends"] = json!(sends);
                }
                if !b.fx.is_empty() {
                    let fx: Vec<&str> = b.fx.iter().map(|f| f.id.as_str()).collect();
                    info["fx"] = json!(fx);
                }
                if !b.macros.is_empty() {
                    let macros: Vec<&str> = b.macros.keys().map(String::as_str).collect();
                    info["macros"] = json!(macros);
                }
                bus_details.insert(id.clone(), info);
            }

            let master_fx: Vec<&str> = ir.master.fx.iter().map(|f| f.id.as_str()).collect();
            let (patterns, subgraphs, fx_chains, macros): (
                Vec<String>,
                Vec<String>,
                Vec<String>,
                Vec<String>,
            ) = match &doc {
                stemdesk_schema::ProjectDocument::V2(p) => (
                    p.patterns.keys().cloned().collect(),
                    p.subgraphs.keys().cloned().collect(),
                    p.fx_chains.keys().cloned().collect(),
                    p.macros.keys().cloned().collect(),
                ),
                stemdesk_schema::ProjectDocument::V1(_) => {
                    (Vec::new(), Vec::new(), Vec::new(), Vec::new())
                }
            };

            let mut out = json!({
                "format": doc.format_version(),
                "rev": rev,
                "tracks": tracks,
                "buses": buses,
                "sections": sections,
                "bars": ir.total_bars,
                "frames": ir.total_frames,
                "bar_frames": ir.bar_frames,
                "bpm": ir.tempo_map.initial_bpm(),
                "sample_rate": ir.sample_rate,
                "track_details": track_details,
            });
            if !bus_details.is_empty() {
                out["bus_details"] = Value::Object(bus_details);
            }
            if !master_fx.is_empty() {
                out["master_fx"] = json!(master_fx);
            }
            if !patterns.is_empty() {
                out["patterns"] = json!(patterns);
            }
            if !subgraphs.is_empty() {
                out["subgraphs"] = json!(subgraphs);
            }
            if !fx_chains.is_empty() {
                out["fx_chains"] = json!(fx_chains);
            }
            if !macros.is_empty() {
                out["macros"] = json!(macros);
            }
            if let Some(tid) = track_onsets {
                if !ir.tracks.contains_key(&tid) {
                    return Err(diagnostic::failure(
                        "TRACK_NOT_FOUND",
                        json!({"track": tid, "available": tracks}),
                        format!("Unknown track {tid:?}"),
                    ));
                }
                let onsets = stemdesk_schema::compiled_track_note_onsets_with_validator(
                    &doc,
                    path.parent().unwrap_or(Path::new(".")),
                    Some(&stemdesk_engine::DefaultAssetValidator),
                    &tid,
                )?;
                out["track_onsets"] = json!({
                    "track": tid,
                    "onsets_beats": onsets,
                });
            }
            Ok(out)
        }

        Command::Show {
            file,
            ir,
            track,
            bus,
        } => {
            let mut root: Value = if ir {
                let (_, compiled) = compile_and_validate(&fs::canonicalize(file)?)?;
                serde_json::to_value(compiled)?
            } else {
                serde_json::from_str(&fs::read_to_string(file)?)?
            };
            for (field, id) in [("tracks", track), ("buses", bus)] {
                if let Some(id) = id {
                    return root
                        .get_mut(field)
                        .and_then(|m| m.get_mut(&id))
                        .map(Value::take)
                        .ok_or_else(|| {
                            diagnostic::failure(
                                "PATH_NOT_FOUND",
                                json!({"path":format!("{field}.{id}")}),
                                "Unknown track or bus",
                            )
                        });
                }
            }
            Ok(root)
        }
        Command::Set {
            file,
            key,
            value,
            if_rev,
        } => run_set(&fs::canonicalize(file)?, &key, &value, if_rev.as_deref()),

        Command::Patch {
            file,
            ops,
            patch_file,
            merge,
            if_rev,
        } => {
            let path = fs::canonicalize(file)?;
            if ops.is_none() && patch_file.is_none() && !merge && is_fxp_file(&path) {
                let info = inspect_surge_fxp(&path)?;
                return Ok(serde_json::to_value(info)?);
            }
            let patch_str = match (ops, patch_file) {
                (Some(s), None) => s,
                (None, Some(pf)) => read_ops(&pf)?,
                (Some(_), Some(_)) => bail!("Specify either --ops or --file, not both"),
                (None, None) => bail!(
                    "Provide --ops '<json>' or --file <patch.json> (or pass a Surge .fxp file to inspect it)"
                ),
            };
            run_patch(&path, &patch_str, merge, if_rev.as_deref())
        }

        Command::Render {
            file,
            out,
            solo,
            loop_render,
            mix_only,
            preview,
            bars,
            section,
            preroll_bars,
            fast_range,
            safety_gain_db,
            no_cache,
            cache_mib,
            cache_dir,
            block_size,
            format,
            dither,
            verbose_report,
            full,
            focus,
            clap_paths,
        } => {
            if !ALLOWED_BLOCK_SIZES.contains(&block_size) {
                bail!(
                    "Invalid --block-size {block_size}; allowed values (multiples of 32 for CLAP): {:?}",
                    ALLOWED_BLOCK_SIZES
                );
            }
            if bars.is_some() && section.is_some() {
                bail!("Specify either --bars or --section, not both");
            }
            if loop_render && (bars.is_some() || section.is_some()) {
                bail!("--loop cannot be combined with --bars or --section");
            }

            let path = fs::canonicalize(&file).unwrap_or(file);
            let rev = revision(&fs::read_to_string(&path)?);
            let (doc, ir) = compile_and_validate(&path)?;

            let bar_range =
                select_range(&ir, bars.as_deref(), section.as_deref(), focus.as_deref())?;
            let mut opts = RenderOptions::new(out);
            opts.solo = split_csv(solo);
            opts.loop_render = loop_render;
            opts.preview = preview;
            opts.export_stems = !mix_only && !preview;
            opts.bar_range = bar_range;
            if (fast_range || preroll_bars.is_some()) && bar_range.is_none() {
                bail!("Specify --bars or --section for range warmup");
            }
            opts.preroll_bars = preroll_bars;
            opts.fast_range = fast_range;
            opts.safety_gain_db = safety_gain_db;
            opts.use_cache = !no_cache;
            opts.cache_dir = cache_dir;
            opts.cache_mib = cache_mib;
            opts.block_size = block_size;
            opts.output_format = format.into();
            opts.dither = dither.into();
            opts.verbose_report = verbose_report;
            if let Some(ref ch) = focus {
                opts.focused_channels = vec![ch.clone()];
            }
            opts.extra_clap_paths = clap_paths;

            let report = render_project(&path, &doc, &ir, &opts)?;
            receipt::write_take_receipt(
                &opts.output_dir,
                receipt::TakeReceiptInput {
                    command: "render",
                    project: &path,
                    base_rev: &rev,
                    current_rev: &rev,
                    report: &report,
                    edits: None,
                    from_batch: None,
                    extra_warnings: &[],
                },
            )?;
            if full {
                Ok(serde_json::to_value(report)?)
            } else {
                Ok(query::summary(&report, focus.as_deref()))
            }
        }

        Command::Analyze {
            file,
            bpm,
            bars,
            start_sec,
            duration_sec,
            detailed_bars,
            full,
        } => {
            let mut data = audio_cmd::run_analyze(
                &file,
                bpm,
                bars.as_deref(),
                start_sec,
                duration_sec,
                detailed_bars,
            )?;
            if !full {
                data.as_object_mut().unwrap().remove("bands");
            }
            Ok(data)
        }

        Command::RefDiff {
            mix,
            reference,
            mix_start,
            ref_start,
            seconds,
            bpm,
            bars,
            by_bar,
            top,
            metric,
            out,
        } => audio_cmd::run_ref_diff(
            &mix,
            &reference,
            audio_cmd::RefDiffOptions {
                mix_start,
                ref_start,
                seconds,
                bpm,
                bars: bars.as_deref(),
                by_bar,
                top,
                metric: metric.into(),
                out: out.as_deref(),
            },
        ),

        Command::Ab {
            a,
            b,
            out,
            a_start,
            b_start,
            seconds,
            bpm,
            bars,
        } => Ok(serde_json::to_value(audio_cmd::run_ab(
            &a,
            &b,
            &out,
            audio_cmd::AbOptions {
                a_start,
                b_start,
                seconds,
                bpm,
                bars: bars.as_deref(),
            },
        )?)?),

        Command::Freeze {
            file,
            out,
            tracks,
            no_cache,
            cache_mib,
            cache_dir,
            block_size,
            clap_paths,
        } => {
            if !ALLOWED_BLOCK_SIZES.contains(&block_size) {
                bail!(
                    "Invalid --block-size {block_size}; allowed values: {:?}",
                    ALLOWED_BLOCK_SIZES
                );
            }
            let path = fs::canonicalize(&file).unwrap_or(file);
            let (doc, ir) = compile_and_validate(&path)?;
            let opts = FreezeOptions {
                tracks: split_csv(tracks),
                use_cache: !no_cache,
                cache_mib,
                cache_dir,
                block_size,
                extra_clap_paths: clap_paths,
            };
            let res = freeze_project(&path, &doc, &ir, &out, &opts)?;
            Ok(serde_json::to_value(res)?)
        }

        Command::Init {
            file,
            audio,
            bpm,
            bars,
            format,
        } => Ok(serde_json::to_value(audio_cmd::run_init(
            &file, &audio, bpm, bars, format,
        )?)?),

        Command::Save { file, tag } => {
            let path = fs::canonicalize(&file).unwrap_or(file);
            let _lock = lock_project(&path)?;
            let text = fs::read_to_string(&path)?;
            stemdesk_schema::parse_project(&text)?;
            let rev = save_snapshot(&path, &text, &tag)?;
            Ok(json!({ "revision": rev, "tag": tag }))
        }

        Command::History { file } => {
            let path = fs::canonicalize(&file).unwrap_or(file);
            let entries = list_snapshots(&path)?;
            let revisions: Vec<String> = entries.iter().map(|e| e.id.clone()).collect();
            Ok(json!({
                "revisions": revisions,
                "snapshots": entries,
            }))
        }

        Command::Diff { file, revision } => {
            let path = fs::canonicalize(&file).unwrap_or(file);
            let cur_doc = fs::read_to_string(&path)?;
            let (resolved_id, old_doc) = load_revision(&path, &revision)?;
            let changes = unified_diff_docs(&old_doc, &resolved_id, &cur_doc, "current")?;
            Ok(json!({
                "revision": resolved_id,
                "changes": changes,
            }))
        }

        Command::Restore {
            file,
            revision,
            if_rev,
        } => {
            let path = fs::canonicalize(file)?;
            transact(&path, if_rev.as_deref(), "before_restore", |_| {
                let (resolved, target) = load_revision(&path, &revision)?;
                Ok((target, json!({"restored":resolved})))
            })
        }

        Command::Undo { file, if_rev } => {
            let path = fs::canonicalize(file)?;
            transact(&path, if_rev.as_deref(), "before_restore", |_| {
                let (resolved, target) = latest_undo_snapshot(&path)?;
                Ok((target, json!({"restored":resolved})))
            })
        }

        Command::Plugin(args) => match args.sub {
            PluginCommand::List { paths } => audio_cmd::run_plugin_list(&paths),
            PluginCommand::Inspect {
                id_or_path,
                preset,
                probe_latency,
                filter,
                paths,
            } => audio_cmd::run_plugin_inspect(
                &id_or_path,
                preset.as_deref(),
                probe_latency,
                filter.as_deref(),
                &paths,
            ),
        },

        Command::Doctor { paths } => audio_cmd::run_doctor(&paths),
    }
}

fn main() -> ExitCode {
    let cli = match Cli::try_parse() {
        Ok(c) => c,
        Err(e) if !e.use_stderr() => e.exit(),
        Err(e) => {
            eprintln!(
                "{}",
                json!({"ok":false,"code":"INVALID_ARGUMENT","error":e.to_string()})
            );
            return ExitCode::from(2);
        }
    };
    let pretty = cli.pretty;
    match dispatch(cli) {
        Ok(result) => {
            let envelope = json!({"ok":true,"result":result});
            if pretty {
                println!("{envelope:#}")
            } else {
                println!("{envelope}")
            }
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("{}", diagnostic::describe(&err));
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::{list_snapshots, load_revision, save_snapshot};
    use crate::mutate::{apply_dot_set, run_patch, run_set};

    const SAMPLE_V2: &str = r#"{
      "format": 2,
      "bpm": 128,
      "bars": 2,
      "tracks": {
        "Bass": {
          "stack": {"voices": [[0, 0.2, 0]], "harmonics": [1, 0.5]},
          "notes": [[0, 1, 48, 0.9]],
          "fx": [
            {"id": "sub_hp", "type": "hp", "hz": 35},
            {"id": "drive", "type": "saturate", "drive": 4}
          ]
        }
      }
    }"#;

    #[test]
    fn test_dot_set_supports_numeric_and_named_fx_ids() {
        let mut root: Value = serde_json::from_str(SAMPLE_V2).unwrap();
        apply_dot_set(&mut root, "tracks.Bass.fx.sub_hp.hz", json!(45)).unwrap();
        assert_eq!(root["tracks"]["Bass"]["fx"][0]["hz"], json!(45));

        apply_dot_set(&mut root, "tracks.Bass.fx.1.drive", json!(6.5)).unwrap();
        assert_eq!(root["tracks"]["Bass"]["fx"][1]["drive"], json!(6.5));
    }

    #[test]
    fn test_save_diff_restore_resolves_tag_and_full_id() {
        let dir = tempfile::tempdir().unwrap();
        let proj = dir.path().join("session.json");
        fs::write(&proj, SAMPLE_V2).unwrap();

        let doc1 = SAMPLE_V2;
        let rev1 = save_snapshot(&proj, doc1, "dry").unwrap();
        assert!(rev1.ends_with("-dry"));

        // Edit via `set` using named FX ID
        let update = run_set(&proj, "tracks.Bass.fx.sub_hp.hz", "60", None).unwrap();
        let backup = update["backup"].as_str().unwrap();
        assert!(backup.ends_with("-before_edit"));

        // Resolve by short tag `"dry"` (fixes v0.2 Bug #1!) AND by full revision ID
        let (id_by_tag, loaded_by_tag) = load_revision(&proj, "dry").unwrap();
        assert_eq!(id_by_tag, rev1);
        let (id_by_full, _) = load_revision(&proj, &rev1).unwrap();
        assert_eq!(id_by_full, rev1);

        // Diff detects the hz change
        let cur = fs::read_to_string(&proj).unwrap();
        let diff_lines = unified_diff_docs(&loaded_by_tag, &id_by_tag, &cur, "current").unwrap();
        assert!(diff_lines.iter().any(|l| l.contains("60")));

        // Patch via RFC 6902 and RFC 7396 merge patch
        let patch = run_patch(
            &proj,
            r#"[{"op": "replace", "path": "/bpm", "value": 140}]"#,
            false,
            None,
        )
        .unwrap();
        assert_eq!(patch["operations"], 1);

        run_patch(&proj, r#"{"tail": 1.5}"#, true, None).unwrap();
        let after_patch: Value = serde_json::from_str(&fs::read_to_string(&proj).unwrap()).unwrap();
        assert_eq!(after_patch["bpm"].as_f64(), Some(140.0));
        assert_eq!(after_patch["tail"].as_f64(), Some(1.5));

        // Bad patch is rejected atomically without corrupting file
        let before_bad = fs::read_to_string(&proj).unwrap();
        assert!(run_patch(&proj, r#"{"bpm": 9999}"#, true, None).is_err());
        assert_eq!(fs::read_to_string(&proj).unwrap(), before_bad);

        // Restore by short tag "dry" restores original bpm=128 and writes before_restore backup
        let (resolved_id, target_doc) = load_revision(&proj, "dry").unwrap();
        assert_eq!(resolved_id, rev1);
        let cur_doc = fs::read_to_string(&proj).unwrap();
        let restore_backup = save_snapshot(&proj, &cur_doc, "before_restore").unwrap();
        assert!(restore_backup.ends_with("-before_restore"));
        history::replace_project(&proj, &target_doc).unwrap();
        let restored: Value = serde_json::from_str(&fs::read_to_string(&proj).unwrap()).unwrap();
        assert_eq!(restored["bpm"].as_f64(), Some(128.0));

        // History lists snapshots chronologically
        let snaps = list_snapshots(&proj).unwrap();
        assert!(snaps.len() >= 4);
    }

    #[test]
    fn test_schema_generation_contains_both_formats() {
        let s = serde_json::to_string(&stemdesk_schema::json_schema()).unwrap();
        assert!(s.contains("ProjectV2"));
        assert!(s.contains("ProjectV1"));
        assert!(s.contains("ModularNodeSpec"));
        assert!(s.contains("\"clap\""));
    }
}
