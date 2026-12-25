mod audio_cmd;
mod history;
mod mutate;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use clap::{Args, Parser, Subcommand, ValueEnum};
use serde_json::{Value, json};
use stemdesk_clap::preset::inspect_surge_fxp;
use stemdesk_engine::{compile_and_validate, freeze_project, render_project};
use stemdesk_schema::{
    ALLOWED_BLOCK_SIZES, BarRange, DEFAULT_BLOCK_SIZE, DitherMode, FreezeOptions, OutputFormat,
    RenderOptions, json_schema, parse_bar_range,
};

use crate::history::{
    commit_project, list_snapshots, load_revision, save_snapshot, unified_diff_docs,
};
use crate::mutate::{run_patch, run_set};

#[derive(Debug, Parser)]
#[command(
    name = "desk",
    version = env!("CARGO_PKG_VERSION"),
    about = "StemDesk vNext — Agent-Native Offline CLI DAW"
)]
struct Cli {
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

#[derive(Debug, Subcommand)]
enum Command {
    /// Emit Draft 2020-12 JSON Schema for StemDesk project files
    Schema {
        #[arg(short, long)]
        out: Option<PathBuf>,
    },

    /// Validate project schema, assets, and DAG acyclicity
    Check { file: PathBuf },

    /// Print authoring JSON, compiled Canonical IR (--ir), or a filtered subtree
    Show {
        file: PathBuf,
        #[arg(long)]
        ir: bool,
        #[arg(long)]
        track: Option<String>,
        #[arg(long)]
        bus: Option<String>,
    },

    /// Surgical dot-path mutation supporting numeric FX indices and named FX IDs
    Set {
        file: PathBuf,
        key: String,
        #[arg(allow_hyphen_values = true)]
        value: String,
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
    },

    /// Render mix, stems, report.json, and portable settings.json atomically
    Render {
        file: PathBuf,
        #[arg(short, long)]
        out: PathBuf,
        #[arg(long)]
        solo: Option<String>,
        #[arg(long = "loop")]
        loop_render: bool,
        #[arg(long)]
        mix_only: bool,
        #[arg(long)]
        bars: Option<String>,
        #[arg(long)]
        section: Option<String>,
        #[arg(long)]
        preroll_bars: Option<u32>,
        #[arg(long)]
        no_cache: bool,
        #[arg(long)]
        cache_dir: Option<PathBuf>,
        #[arg(long, default_value_t = DEFAULT_BLOCK_SIZE)]
        block_size: usize,
        #[arg(long, value_enum, default_value_t = CliFormat::Pcm24)]
        format: CliFormat,
        #[arg(long, value_enum, default_value_t = CliDither::Tpdf)]
        dither: CliDither,
        #[arg(long)]
        verbose_report: bool,
        #[arg(long = "clap-path")]
        clap_paths: Vec<PathBuf>,
    },

    /// Analyze loudness, true peak, 7-band spectrum, stereo width, and warnings
    Analyze {
        file: PathBuf,
        #[arg(long)]
        bpm: Option<f64>,
        #[arg(long)]
        bars: Option<String>,
        #[arg(long)]
        detailed_bars: bool,
    },

    /// Compare a mix against a loudness-matched reference track
    #[command(name = "ref-diff")]
    RefDiff { mix: PathBuf, reference: PathBuf },

    /// Loudness-matched A/B render with a 0.5 second pause
    Ab {
        a: PathBuf,
        b: PathBuf,
        #[arg(short, long)]
        out: PathBuf,
    },

    /// Bounce selected or all track sources to portable F32 WAVs + frozen.json
    Freeze {
        file: PathBuf,
        #[arg(short, long)]
        out: PathBuf,
        #[arg(long)]
        tracks: Option<String>,
        #[arg(long)]
        no_cache: bool,
        #[arg(long)]
        cache_dir: Option<PathBuf>,
        #[arg(long, default_value_t = DEFAULT_BLOCK_SIZE)]
        block_size: usize,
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
    Restore { file: PathBuf, revision: String },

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

fn dispatch(cli: Cli) -> Result<Value> {
    match cli.command {
        Command::Schema { out } => {
            let schema = json_schema();
            let val = serde_json::to_value(&schema)?;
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

        Command::Check { file } => {
            let path = fs::canonicalize(&file).unwrap_or(file);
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
            Ok(json!({
                "format": doc.format_version(),
                "tracks": tracks,
                "buses": buses,
                "sections": sections,
                "bars": ir.total_bars,
                "frames": ir.total_frames,
                "bar_frames": ir.bar_frames,
                "bpm": ir.tempo_map.initial_bpm(),
                "sample_rate": ir.sample_rate,
            }))
        }

        Command::Show {
            file,
            ir: show_ir,
            track,
            bus,
        } => {
            let path = fs::canonicalize(&file).unwrap_or(file);
            let (doc, ir) = compile_and_validate(&path)?;
            if let Some(tid) = track {
                if show_ir {
                    let t = ir
                        .tracks
                        .get(&tid)
                        .ok_or_else(|| anyhow::anyhow!("Unknown track: {tid}"))?;
                    return Ok(serde_json::to_value(t)?);
                }
                let v = serde_json::to_value(&doc)?;
                let t = v
                    .get("tracks")
                    .and_then(|m| m.get(&tid))
                    .ok_or_else(|| anyhow::anyhow!("Unknown track: {tid}"))?;
                return Ok(t.clone());
            }
            if let Some(bid) = bus {
                if show_ir {
                    let b = ir
                        .buses
                        .get(&bid)
                        .ok_or_else(|| anyhow::anyhow!("Unknown bus: {bid}"))?;
                    return Ok(serde_json::to_value(b)?);
                }
                let v = serde_json::to_value(&doc)?;
                let b = v
                    .get("buses")
                    .and_then(|m| m.get(&bid))
                    .ok_or_else(|| anyhow::anyhow!("Unknown bus: {bid}"))?;
                return Ok(b.clone());
            }
            if show_ir {
                Ok(serde_json::to_value(&ir)?)
            } else {
                Ok(serde_json::to_value(&doc)?)
            }
        }

        Command::Set { file, key, value } => {
            let path = fs::canonicalize(&file).unwrap_or(file);
            let (backup, parsed) = run_set(&path, &key, &value)?;
            Ok(json!({
                "backup": backup,
                "updated": key,
                "value": parsed,
            }))
        }

        Command::Patch {
            file,
            ops,
            patch_file,
            merge,
        } => {
            let path = fs::canonicalize(&file).unwrap_or(file);
            if ops.is_none() && patch_file.is_none() && !merge && is_fxp_file(&path) {
                let info = inspect_surge_fxp(&path)?;
                return Ok(serde_json::to_value(info)?);
            }
            let patch_str = match (ops, patch_file) {
                (Some(s), None) => s,
                (None, Some(pf)) => fs::read_to_string(&pf)
                    .with_context(|| format!("Failed to read patch file {}", pf.display()))?,
                (Some(_), Some(_)) => bail!("Specify either --ops or --file, not both"),
                (None, None) => bail!(
                    "Provide --ops '<json>' or --file <patch.json> (or pass a Surge .fxp file to inspect it)"
                ),
            };
            let (backup, count) = run_patch(&path, &patch_str, merge)?;
            Ok(json!({
                "backup": backup,
                "mode": if merge { "merge_patch" } else { "json_patch" },
                "operations": count,
            }))
        }

        Command::Render {
            file,
            out,
            solo,
            loop_render,
            mix_only,
            bars,
            section,
            preroll_bars,
            no_cache,
            cache_dir,
            block_size,
            format,
            dither,
            verbose_report,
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
            let (doc, ir) = compile_and_validate(&path)?;

            let bar_range = if let Some(b_spec) = bars {
                Some(parse_bar_range(&b_spec, ir.total_bars)?)
            } else if let Some(sec_name) = section {
                let sec = ir.find_section(&sec_name).ok_or_else(|| {
                    anyhow::anyhow!(
                        "Unknown section {sec_name:?}; available: {:?}",
                        ir.sections.iter().map(|s| &s.name).collect::<Vec<_>>()
                    )
                })?;
                Some(BarRange {
                    start_bar: sec.start_bar,
                    end_bar: sec.end_bar,
                })
            } else {
                None
            };

            let mut opts = RenderOptions::new(out);
            opts.solo = split_csv(solo);
            opts.loop_render = loop_render;
            opts.export_stems = !mix_only;
            opts.bar_range = bar_range;
            opts.preroll_bars = preroll_bars;
            opts.use_cache = !no_cache;
            opts.cache_dir = cache_dir;
            opts.block_size = block_size;
            opts.output_format = format.into();
            opts.dither = dither.into();
            opts.verbose_report = verbose_report;
            opts.extra_clap_paths = clap_paths;

            let report = render_project(&path, &doc, &ir, &opts)?;
            Ok(serde_json::to_value(report)?)
        }

        Command::Analyze {
            file,
            bpm,
            bars,
            detailed_bars,
        } => audio_cmd::run_analyze(&file, bpm, bars.as_deref(), detailed_bars),

        Command::RefDiff { mix, reference } => audio_cmd::run_ref_diff(&mix, &reference),

        Command::Ab { a, b, out } => Ok(serde_json::to_value(audio_cmd::run_ab(&a, &b, &out)?)?),

        Command::Freeze {
            file,
            out,
            tracks,
            no_cache,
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
            let (doc, _) = compile_and_validate(&path)?;
            let rev = save_snapshot(&path, &doc, &tag)?;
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
            let (cur_doc, _) = compile_and_validate(&path)?;
            let (resolved_id, old_doc) = load_revision(&path, &revision)?;
            let changes = unified_diff_docs(&old_doc, &resolved_id, &cur_doc, "current")?;
            Ok(json!({
                "revision": resolved_id,
                "changes": changes,
            }))
        }

        Command::Restore { file, revision } => {
            let path = fs::canonicalize(&file).unwrap_or(file);
            let (resolved_id, target_doc) = load_revision(&path, &revision)?;
            let current_text = fs::read_to_string(&path)?;
            let current_doc = stemdesk_schema::parse_project(&current_text)?;
            // Validate target before creating backup or writing
            let base_dir = path.parent().unwrap_or_else(|| Path::new("."));
            stemdesk_schema::compile_project(
                &target_doc,
                base_dir,
                Some(&stemdesk_engine::DefaultAssetValidator),
            )?;
            let backup = save_snapshot(&path, &current_doc, "before_restore")?;
            commit_project(&path, &target_doc)?;
            Ok(json!({
                "backup": backup,
                "restored": resolved_id,
            }))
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
    let cli = Cli::parse();
    match dispatch(cli) {
        Ok(result) => {
            let envelope = json!({ "ok": true, "result": result });
            match serde_json::to_string_pretty(&envelope) {
                Ok(text) => {
                    println!("{text}");
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!(
                        "{}",
                        json!({ "ok": false, "code": "SERIALIZE_ERROR", "error": e.to_string() })
                    );
                    ExitCode::FAILURE
                }
            }
        }
        Err(err) => {
            eprintln!(
                "{}",
                json!({
                    "ok": false,
                    "code": "ERROR",
                    "error": format!("{err:#}"),
                })
            );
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

        let doc1 = stemdesk_schema::parse_project(SAMPLE_V2).unwrap();
        let rev1 = save_snapshot(&proj, &doc1, "dry").unwrap();
        assert!(rev1.ends_with("-dry"));

        // Edit via `set` using named FX ID
        let (backup, _) = run_set(&proj, "tracks.Bass.fx.sub_hp.hz", "60").unwrap();
        assert!(backup.ends_with("-before_edit"));

        // Resolve by short tag `"dry"` (fixes v0.2 Bug #1!) AND by full revision ID
        let (id_by_tag, loaded_by_tag) = load_revision(&proj, "dry").unwrap();
        assert_eq!(id_by_tag, rev1);
        let (id_by_full, _) = load_revision(&proj, &rev1).unwrap();
        assert_eq!(id_by_full, rev1);

        // Diff detects the hz change
        let cur = stemdesk_schema::parse_project(&fs::read_to_string(&proj).unwrap()).unwrap();
        let diff_lines = unified_diff_docs(&loaded_by_tag, &id_by_tag, &cur, "current").unwrap();
        assert!(diff_lines.iter().any(|l| l.contains("60")));

        // Patch via RFC 6902 and RFC 7396 merge patch
        let (_, n_ops) = run_patch(
            &proj,
            r#"[{"op": "replace", "path": "/bpm", "value": 140}]"#,
            false,
        )
        .unwrap();
        assert_eq!(n_ops, 1);

        let (_, _) = run_patch(&proj, r#"{"tail": 1.5}"#, true).unwrap();
        let after_patch: Value = serde_json::from_str(&fs::read_to_string(&proj).unwrap()).unwrap();
        assert_eq!(after_patch["bpm"].as_f64(), Some(140.0));
        assert_eq!(after_patch["tail"].as_f64(), Some(1.5));

        // Bad patch is rejected atomically without corrupting file
        let before_bad = fs::read_to_string(&proj).unwrap();
        assert!(run_patch(&proj, r#"{"bpm": 9999}"#, true).is_err());
        assert_eq!(fs::read_to_string(&proj).unwrap(), before_bad);

        // Restore by short tag "dry" restores original bpm=128 and writes before_restore backup
        let (resolved_id, target_doc) = load_revision(&proj, "dry").unwrap();
        assert_eq!(resolved_id, rev1);
        let cur_doc = stemdesk_schema::parse_project(&fs::read_to_string(&proj).unwrap()).unwrap();
        let restore_backup = save_snapshot(&proj, &cur_doc, "before_restore").unwrap();
        assert!(restore_backup.ends_with("-before_restore"));
        commit_project(&proj, &target_doc).unwrap();
        let restored: Value = serde_json::from_str(&fs::read_to_string(&proj).unwrap()).unwrap();
        assert_eq!(restored["bpm"].as_f64(), Some(128.0));

        // History lists snapshots chronologically
        let snaps = list_snapshots(&proj).unwrap();
        assert!(snaps.len() >= 4);
    }

    #[test]
    fn test_schema_generation_contains_both_formats() {
        let s = serde_json::to_string(&json_schema()).unwrap();
        assert!(s.contains("ProjectV2"));
        assert!(s.contains("ProjectV1"));
        assert!(s.contains("ModularNodeSpec"));
        assert!(s.contains("\"clap\""));
    }
}
