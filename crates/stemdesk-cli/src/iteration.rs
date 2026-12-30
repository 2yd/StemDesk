//! One edit transaction or an ordered, read-only sweep over a single snapshot.
use anyhow::{Context, Result, bail, ensure};
use clap::Args;
use serde_json::{Map, Value, json};
use std::{
    collections::BTreeMap,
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
    diagnostic::failure,
    mutate::{self, Assignments},
    query, read_ops,
    receipt::{self, TakeReceiptInput},
    select_range,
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
    /// Compare decoded PCM samples within the rendered window (adds audio_identical)
    #[arg(long)]
    pcm_check: bool,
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
        if let Some(ch) = &self.focus {
            opts.focused_channels = vec![ch.clone()];
        }
        opts.extra_clap_paths = self.clap_paths.clone();
        Ok(opts)
    }
}

#[derive(Debug, Args)]
pub struct Iterate {
    #[command(flatten)]
    take: Audition,
    /// Dot-path assignments, same syntax as edit --ops
    #[arg(long, alias = "ops", conflicts_with_all = ["ops_file", "from_batch"])]
    edit: Option<String>,
    /// Read assignments from a JSON file or "-" for stdin
    #[arg(long = "file", conflicts_with = "from_batch")]
    ops_file: Option<PathBuf>,
    /// Promote a variant from a previous `batch-ab` directory (reads batch.json manifest)
    #[arg(long, requires = "variant")]
    from_batch: Option<PathBuf>,
    /// Variant name from `batch.json` to commit (e.g. v1, v2)
    #[arg(long, requires = "from_batch")]
    variant: Option<String>,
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

fn validate_revision_str(raw: &str, source: &str) -> Result<String> {
    if raw.len() == 24 && raw.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(raw.to_owned())
    } else {
        Err(failure(
            "INVALID_REVISION",
            json!({"source": source, "value": raw}),
            format!("Invalid revision in {source}: expected 24 hex characters, got {raw:?}"),
        ))
    }
}

fn extract_manifest_revision(manifest: &Value) -> Result<Option<String>> {
    if let Some(val) = manifest.get("base_rev") {
        let Some(s) = val.as_str() else {
            return Err(failure(
                "INVALID_REVISION",
                json!({"source": "batch.json base_rev"}),
                "Invalid base_rev in batch.json: expected a 24-character hex string",
            ));
        };
        return Ok(Some(validate_revision_str(s, "batch.json base_rev")?));
    }
    if let Some(val) = manifest.pointer("/summary/rev") {
        let Some(s) = val.as_str() else {
            return Err(failure(
                "INVALID_REVISION",
                json!({"source": "batch.json summary.rev"}),
                "Invalid summary.rev in batch.json: expected a 24-character hex string",
            ));
        };
        return Ok(Some(validate_revision_str(s, "batch.json summary.rev")?));
    }
    Ok(None)
}
struct LoadedBatchVariant {
    ops: Assignments,
    variant_name: String,
    base_rev: Option<String>,
    bars: Option<String>,
    section: Option<String>,
    focus: Option<String>,
    fast_range: bool,
}

fn load_batch_variant(batch_dir: &Path, variant_raw: &str) -> Result<LoadedBatchVariant> {
    let manifest_path = if batch_dir.is_dir() {
        batch_dir.join("batch.json")
    } else {
        batch_dir.to_path_buf()
    };
    let manifest: Value =
        serde_json::from_slice(&fs::read(&manifest_path).with_context(|| {
            format!(
                "Failed to read batch manifest at {}",
                manifest_path.display()
            )
        })?)?;

    let variant_name = if variant_raw.starts_with('v') {
        variant_raw.to_owned()
    } else if let Ok(n) = variant_raw.parse::<usize>()
        && n >= 1
    {
        format!("v{n}")
    } else {
        variant_raw.to_owned()
    };

    let ops_val = manifest
        .get("named_variants")
        .and_then(|m| m.get(&variant_name))
        .cloned()
        .or_else(|| {
            let idx = variant_name
                .strip_prefix('v')
                .and_then(|s| s.parse::<usize>().ok())
                .filter(|&n| n >= 1)?;
            manifest
                .get("variants")
                .and_then(Value::as_array)
                .and_then(|arr| arr.get(idx - 1))
                .cloned()
        })
        .ok_or_else(|| {
            let available: Vec<String> = manifest
                .get("variants")
                .and_then(Value::as_array)
                .map(|arr| (1..=arr.len()).map(|i| format!("v{i}")).collect())
                .unwrap_or_default();
            failure(
                "UNKNOWN_VARIANT",
                json!({"variant": variant_raw, "available": available}),
                format!("Unknown batch variant {variant_raw:?}; available: {available:?}"),
            )
        })?;

    let ops: Assignments = serde_json::from_value(ops_val)?;
    let base_rev = extract_manifest_revision(&manifest)?;
    let bars = manifest
        .pointer("/selection/bars")
        .and_then(Value::as_str)
        .map(String::from);
    let section = manifest
        .pointer("/selection/section")
        .and_then(Value::as_str)
        .map(String::from);
    let focus = manifest
        .pointer("/render_flags/focus")
        .and_then(Value::as_str)
        .map(String::from);
    let fast_range = manifest
        .pointer("/render_flags/fast_range")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    Ok(LoadedBatchVariant {
        ops,
        variant_name,
        base_rev,
        bars,
        section,
        focus,
        fast_range,
    })
}

fn append_warnings(target: &mut Value, extra: Vec<Value>) {
    if extra.is_empty() {
        return;
    }
    if let Some(obj) = target.as_object_mut() {
        match obj.get_mut("warnings").and_then(Value::as_array_mut) {
            Some(arr) => arr.extend(extra),
            None => {
                obj.insert("warnings".into(), Value::Array(extra));
            }
        }
    }
}

pub fn iterate(args: Iterate) -> Result<Value> {
    let mut take = args.take;
    let mut from_batch_meta: Option<Value> = None;
    let ops: Assignments = if let Some(batch_dir) = args.from_batch {
        let variant = args.variant.as_deref().context("Expected --variant")?;
        let loaded = load_batch_variant(&batch_dir, variant)?;
        let cli_if_rev = match take.if_rev.as_deref() {
            Some(s) => Some(validate_revision_str(s, "--if-rev")?),
            None => None,
        };
        if let (Some(want), Some(base_rev)) = (cli_if_rev.as_deref(), loaded.base_rev.as_deref())
            && want != base_rev
        {
            bail!(failure(
                "REV_CONFLICT",
                json!({"expected": want, "batch_base_rev": base_rev}),
                "Specified --if-rev does not match batch manifest base_rev"
            ));
        }
        let required_rev = cli_if_rev.or(loaded.base_rev).ok_or_else(|| {
            failure(
                "MISSING_REVISION",
                json!({"batch_dir": batch_dir.display().to_string()}),
                "Batch promotion requires a valid base_rev/summary.rev in batch.json or an explicit --if-rev",
            )
        })?;
        take.if_rev = Some(required_rev);
        if take.bars.is_none() && take.section.is_none() {
            take.bars = loaded.bars;
            take.section = loaded.section;
            if !take.fast_range {
                take.fast_range = loaded.fast_range;
            }
        }
        if take.focus.is_none() {
            take.focus = loaded.focus;
        }
        from_batch_meta = Some(json!({
            "dir": batch_dir.display().to_string(),
            "variant": loaded.variant_name,
        }));
        loaded.ops
    } else if args.edit.is_some() || args.ops_file.is_some() {
        serde_json::from_str(&input(args.edit, args.ops_file)?)?
    } else {
        bail!("Specify --edit, --file, or --from-batch with --variant")
    };

    let edited_paths: Vec<String> = ops.keys().cloned().collect();
    let edits_json = serde_json::to_value(&ops)?;
    let file = fs::canonicalize(&take.file)?;
    let out = take.output()?;
    struct IterateMeta {
        transforms: Vec<Value>,
        directive_warnings: Vec<Value>,
        next_rev: String,
    }
    let meta_cell = std::cell::RefCell::new(IterateMeta {
        transforms: Vec::new(),
        directive_warnings: Vec::new(),
        next_rev: String::new(),
    });
    mutate::transact_checked(
        &file,
        take.if_rev.as_deref(),
        "before_iterate",
        |old| {
            let outcome = mutate::apply_edits_with_meta(old, &ops, &[])?;
            let next_rev = mutate::revision(&outcome.text);
            *meta_cell.borrow_mut() = IterateMeta {
                transforms: outcome.transforms,
                directive_warnings: outcome.warnings,
                next_rev,
            };
            Ok((outcome.text, json!({})))
        },
        |old, doc, ir, result| {
            let mut opts = take.options(ir, out)?;
            opts.preview = !args.mix_only;
            let mut prev_tmp = None;
            let (base, base_wav) = match args.compare.as_deref() {
                None => (None, None),
                Some(p) if p == Path::new("previous") => {
                    let dir = tempfile::tempdir()?;
                    let (before, old_ir) = compile(&file, old)?;
                    let mut old_opts = take.options(&old_ir, dir.path().join("base"))?;
                    old_opts.preview = opts.preview;
                    let rep = render_project(&file, &before, &old_ir, &old_opts)?;
                    let wav = dir.path().join("base").join("mix.wav");
                    prev_tmp = Some(dir);
                    (Some(rep), Some(wav))
                }
                Some(p) => {
                    let rep = query::load_report(p)?;
                    let wav = delta::wav_for_take(p, &rep);
                    (Some(rep), Some(wav))
                }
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
            let mut meta = meta_cell.borrow_mut();
            let mut extra_warns = std::mem::take(&mut meta.directive_warnings);
            extra_warns.extend(mutate::macro_override_warnings(doc, &edited_paths));
            let old_rev = mutate::revision(old);
            receipt::write_take_receipt(
                &opts.output_dir,
                TakeReceiptInput {
                    command: "iterate",
                    project: &file,
                    base_rev: &old_rev,
                    current_rev: &meta.next_rev,
                    report: &report,
                    edits: Some(&edits_json),
                    from_batch: from_batch_meta.as_ref(),
                    extra_warnings: &extra_warns,
                },
            )?;
            *result = if let Some(base) = base {
                let mut change = delta::compare(&base, &report, take.focus.as_deref(), None)?;
                if take.pcm_check
                    && let Some(bw) = base_wav.as_deref()
                {
                    delta::attach_pcm_check(&mut change, bw, &opts.output_dir.join("mix.wav"))?;
                }
                let mut value = json!({"path":report.path,"delta":change});
                if !report.warnings.is_empty() && change.get("warnings").is_none() {
                    value["warnings"] = json!(report.warnings);
                }
                value
            } else {
                query::summary(&report, take.focus.as_deref())
            };
            append_warnings(result, extra_warns);
            if !meta.transforms.is_empty() {
                result["transforms"] = Value::Array(std::mem::take(&mut meta.transforms));
            }
            if let Some(batch_meta) = from_batch_meta {
                result["from_batch"] = batch_meta;
            }
            drop(prev_tmp);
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
            failure(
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
    let mut named_variants: BTreeMap<String, &Assignments> = BTreeMap::new();
    let base_opts = take.options(&ir, root.join("base"))?;
    // This is a short-lived reference budget, separate from the disk cap.
    let mut reuse = BatchReuse::new(256 << 20);
    let mut base = render_with_reuse(&file, &doc, &ir, &base_opts, &mut reuse)?;
    publish_paths(&mut base, &base_opts.output_dir, &out.join("base"))?;
    let base_mix_wav = base_opts.output_dir.join("mix.wav");
    let reference = audio_cmd::AbReference::load(&base_mix_wav)?;
    for (i, edits) in variants.iter().enumerate() {
        let name = format!("v{}", i + 1);
        named_variants.insert(name.clone(), edits);
        let edited_paths: Vec<String> = edits.keys().cloned().collect();
        let outcome =
            mutate::apply_edits_with_meta(&original, edits, &[]).with_context(|| name.clone())?;
        let (doc, ir) = compile(&file, &outcome.text).with_context(|| name.clone())?;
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
        let mut change = delta::compare(&base, &report, take.focus.as_deref(), None)?;
        let variant_mix_wav = opts.output_dir.join("mix.wav");
        if take.pcm_check {
            delta::attach_pcm_check(&mut change, &base_mix_wav, &variant_mix_wav)?;
        }
        let pair = format!("{name}.wav");
        reference.write_pair(&variant_mix_wav, &root.join(&pair))?;
        publish_paths(&mut report, &opts.output_dir, &out.join(&name))?;
        let mut warns = outcome.warnings;
        warns.extend(mutate::macro_override_warnings(&doc, &edited_paths));
        let mut pair_entry = json!({"ab": pair, "delta": change});
        if !outcome.transforms.is_empty() {
            pair_entry["transforms"] = Value::Array(outcome.transforms);
        }
        if !warns.is_empty() {
            pair_entry["warnings"] = Value::Array(warns);
        }
        results.push(pair_entry);
    }
    let summary = json!({"dir":out,"rev":rev,"base":{"lufs_i":base.mix.lufs_i,"true_peak_dbtp":base.mix.true_peak_dbtp,"warnings":base.warnings},"pairs":results});
    let mut render_flags = Map::new();
    if let Some(f) = &take.focus {
        render_flags.insert("focus".into(), json!(f));
    }
    render_flags.insert("fast_range".into(), json!(take.fast_range));
    render_flags.insert("no_cache".into(), json!(take.no_cache));
    if let Some(mib) = take.cache_mib {
        render_flags.insert("cache_mib".into(), json!(mib));
    }
    if let Some(dir) = &take.cache_dir {
        render_flags.insert("cache_dir".into(), json!(dir));
    }
    let manifest = json!({
        "version": 1,
        "base_rev": rev,
        "project": file.display().to_string(),
        "selection": {
            "bars": take.bars,
            "section": take.section,
        },
        "render_flags": render_flags,
        "named_variants": named_variants,
        "summary": summary,
        "variants": variants,
    });
    fs::write(
        root.join("batch.json"),
        serde_json::to_vec_pretty(&manifest)?,
    )?;
    ensure!(
        !out.try_exists()? && !out.is_symlink(),
        "Output directory appeared during batch"
    );
    fs::rename(root, &out)?;
    let _ = stage.keep();
    Ok(summary)
}
