//! One edit transaction or an ordered, read-only sweep over a single snapshot.
use anyhow::{Context, Result, ensure};
use clap::Args;
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
};
use stemdesk_engine::{DefaultAssetValidator, render_project};
use stemdesk_engine::{executor::BatchReuse, render::render_with_reuse};
use stemdesk_schema::{
    CanonicalProject, ProjectDocument, RenderOptions, RenderReport, compile_project, parse_project,
};

use crate::{
    audio_cmd, delta,
    mutate::{self, Assignments},
    query, read_ops, select_range,
};

#[derive(Debug, Args)]
struct Audition {
    file: PathBuf,
    /// Fresh take directory (default takes/<unique timestamp>)
    #[arg(short, long)]
    out: Option<PathBuf>,
    /// Require the revision from get
    #[arg(long)]
    if_rev: Option<String>,
    /// Include changes to the named channel's FX
    #[arg(long)]
    focus: Option<String>,
    /// Select a named section
    #[arg(long, conflicts_with = "bars")]
    section: Option<String>,
    /// One-based bars, end exclusive
    #[arg(long)]
    bars: Option<String>,
    /// Estimate FX history instead of replaying overlapping clips
    #[arg(long)]
    fast_range: bool,
    /// Override the shared disk cache budget (MiB, 0 disables)
    #[arg(long, conflicts_with = "no_cache")]
    cache_mib: Option<u64>,
    #[arg(long)]
    no_cache: bool,
    #[arg(long)]
    cache_dir: Option<PathBuf>,
    /// Add a trusted plugin search path
    #[arg(long = "clap-path")]
    clap_paths: Vec<PathBuf>,
}

impl Audition {
    fn output(&self) -> Result<PathBuf> {
        let out = self.out.clone().unwrap_or_else(|| {
            Path::new("takes").join(chrono::Utc::now().format("%Y%m%dT%H%M%S%.6fZ").to_string())
        });
        ensure!(
            !out.try_exists()? && !out.is_symlink(),
            "Choose a new output directory: {}",
            out.display()
        );
        Ok(out)
    }

    fn options(&self, ir: &CanonicalProject, out: PathBuf) -> Result<RenderOptions> {
        let mut opts = RenderOptions::new(out);
        opts.bar_range = select_range(
            ir,
            self.bars.as_deref(),
            self.section.as_deref(),
            self.focus.as_deref(),
        )?;
        ensure!(
            !self.fast_range || opts.bar_range.is_some(),
            "Use --fast-range with --bars or --section"
        );
        opts.fast_range = self.fast_range;
        opts.preview = true;
        opts.export_stems = false;
        opts.use_cache = !self.no_cache;
        opts.cache_dir = self.cache_dir.clone();
        opts.cache_mib = self.cache_mib;
        opts.extra_clap_paths = self.clap_paths.clone();
        Ok(opts)
    }
}

#[derive(Debug, Args)]
pub struct Iterate {
    #[command(flatten)]
    take: Audition,
    /// Dot-path assignments, same syntax as edit --ops
    #[arg(
        long,
        alias = "ops",
        conflicts_with = "ops_file",
        required_unless_present = "ops_file"
    )]
    edit: Option<String>,
    /// Read assignments from a JSON file or "-" for stdin
    #[arg(long = "file")]
    ops_file: Option<PathBuf>,
    /// Compare to a saved take or "previous" for the pre-edit project
    #[arg(long)]
    compare: Option<PathBuf>,
    /// Preview is the default. Use --mix-only for full analysis
    #[arg(long, conflicts_with = "mix_only")]
    preview: bool,
    #[arg(long)]
    mix_only: bool,
}

fn compile(file: &Path, text: &str) -> Result<(ProjectDocument, CanonicalProject)> {
    let doc = parse_project(text)?;
    let ir = compile_project(&doc, file.parent().unwrap(), Some(&DefaultAssetValidator))?;
    Ok((doc, ir))
}

fn input(inline: Option<String>, path: Option<PathBuf>) -> Result<String> {
    match inline {
        Some(s) => Ok(s),
        None => read_ops(&path.context("Expected JSON or --file")?),
    }
}

pub fn iterate(args: Iterate) -> Result<Value> {
    let ops: Assignments = serde_json::from_str(&input(args.edit, args.ops_file)?)?;
    let take = args.take;
    let file = fs::canonicalize(&take.file)?;
    let out = take.output()?;
    mutate::transact_checked(
        &file,
        take.if_rev.as_deref(),
        "before_iterate",
        |old| Ok((mutate::edited_text(old, &ops)?, json!({}))),
        |old, doc, ir, result| {
            let mut opts = take.options(ir, out)?;
            opts.preview = !args.mix_only;
            let base = match args.compare.as_deref() {
                None => None,
                Some(p) if p == Path::new("previous") => {
                    let dir = tempfile::tempdir()?;
                    let (before, old_ir) = compile(&file, old)?;
                    let mut old_opts = take.options(&old_ir, dir.path().join("base"))?;
                    old_opts.preview = opts.preview;
                    Some(render_project(&file, &before, &old_ir, &old_opts)?)
                }
                Some(p) => Some(query::load_report(p)?),
            };
            if let Some(base) = &base {
                let (start, end, len) = if let Some(range) = opts.bar_range {
                    let frame = |bar| ir.tempo_map.bar_to_frame(bar, ir.sample_rate);
                    (
                        range.start_bar,
                        range.end_bar,
                        frame(range.end_bar) - frame(range.start_bar),
                    )
                } else {
                    (1, ir.total_bars + 1, ir.total_frames)
                };
                delta::check_window(
                    base,
                    ir.sample_rate,
                    ir.tempo_map.initial_bpm(),
                    start,
                    end,
                    len,
                    false,
                )?;
            }
            let report = render_project(&file, doc, ir, &opts)?;
            *result = if let Some(base) = base {
                let change = delta::compare(&base, &report, take.focus.as_deref(), None)?;
                let mut value = json!({"path":report.path,"delta":change});
                if !report.warnings.is_empty() && change.get("warnings").is_none() {
                    value["warnings"] = json!(report.warnings);
                }
                value
            } else {
                query::summary(&report, take.focus.as_deref())
            };
            Ok(())
        },
    )
}

#[derive(Debug, Args)]
pub struct Batch {
    #[command(flatten)]
    take: Audition,
    /// Array of independent assignment objects. v1, v2, ... follow array order
    #[arg(
        long,
        conflicts_with = "variants_file",
        required_unless_present = "variants_file"
    )]
    variants: Option<String>,
    /// Read the array from a JSON file or "-" for stdin
    #[arg(long = "file")]
    variants_file: Option<PathBuf>,
}

fn publish_paths(r: &mut RenderReport, stage: &Path, final_dir: &Path) -> Result<()> {
    r.path = final_dir.join("mix.wav").display().to_string();
    r.report = final_dir.join("report.json").display().to_string();
    fs::write(stage.join("report.json"), serde_json::to_vec_pretty(r)?)?;
    Ok(())
}

pub fn batch(args: Batch) -> Result<Value> {
    let variants: Vec<Assignments> =
        serde_json::from_str(&input(args.variants, args.variants_file)?)?;
    ensure!(!variants.is_empty(), "Supply one or more variants");
    let take = args.take;
    let file = fs::canonicalize(&take.file)?;
    let out = take.output()?;
    let original = fs::read_to_string(&file)?;
    let rev = mutate::revision(&original);
    if let Some(want) = &take.if_rev {
        ensure!(
            *want == rev,
            crate::diagnostic::failure(
                "REV_CONFLICT",
                json!({"expected":want,"actual":rev}),
                "Project changed; read it again"
            )
        );
    }
    let (doc, ir) = compile(&file, &original)?;
    let parent = out
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;
    // A sibling stage keeps settings.json relative paths portable after publication.
    let stage = tempfile::Builder::new()
        .prefix(".batch-")
        .tempdir_in(parent)?;
    let root = stage.path();
    let mut results = Vec::new();
    let base_opts = take.options(&ir, root.join("base"))?;
    // This is a short-lived reference budget, separate from the disk cap.
    let mut reuse = BatchReuse::new(256 << 20);
    let mut base = render_with_reuse(&file, &doc, &ir, &base_opts, &mut reuse)?;
    publish_paths(&mut base, &base_opts.output_dir, &out.join("base"))?;
    let reference = audio_cmd::AbReference::load(&base_opts.output_dir.join("mix.wav"))?;
    for (i, edits) in variants.iter().enumerate() {
        let name = format!("v{}", i + 1);
        let text = mutate::edited_text(&original, edits).with_context(|| name.clone())?;
        let (doc, ir) = compile(&file, &text).with_context(|| name.clone())?;
        let opts = take.options(&ir, root.join(&name))?;
        let (start, end, len) = if let Some(range) = opts.bar_range {
            let frame = |bar| ir.tempo_map.bar_to_frame(bar, ir.sample_rate);
            (
                range.start_bar,
                range.end_bar,
                frame(range.end_bar) - frame(range.start_bar),
            )
        } else {
            (1, ir.total_bars + 1, ir.total_frames)
        };
        delta::check_window(
            &base,
            ir.sample_rate,
            ir.tempo_map.initial_bpm(),
            start,
            end,
            len,
            false,
        )
        .with_context(|| name.clone())?;
        let mut report = render_with_reuse(&file, &doc, &ir, &opts, &mut reuse)?;
        let change = delta::compare(&base, &report, take.focus.as_deref(), None)?;
        let pair = format!("{name}.wav");
        reference.write_pair(&opts.output_dir.join("mix.wav"), &root.join(&pair))?;
        publish_paths(&mut report, &opts.output_dir, &out.join(&name))?;
        results.push(json!({"ab":pair,"delta":change}));
    }
    let summary = json!({"dir":out,"rev":rev,"base":{"lufs_i":base.mix.lufs_i,"true_peak_dbtp":base.mix.true_peak_dbtp,"warnings":base.warnings},"pairs":results});
    fs::write(
        root.join("batch.json"),
        serde_json::to_vec_pretty(&json!({"summary":summary,"variants":variants}))?,
    )?;
    ensure!(
        !out.try_exists()? && !out.is_symlink(),
        "Output directory appeared during batch"
    );
    fs::rename(root, &out)?;
    let _ = stage.keep();
    Ok(summary)
}
