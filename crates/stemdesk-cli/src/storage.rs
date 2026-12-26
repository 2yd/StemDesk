use anyhow::{Result, ensure};
use clap::{Args, Subcommand};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
};
use stemdesk_engine::{cache::maintenance, compile_and_validate, compile_dag};
use stemdesk_schema::{CanonicalSource, NodeId, TapKind};

#[derive(Debug, Args)]
pub struct Location {
    /// Project sharing this cache. Omit to use the current directory
    file: Option<PathBuf>,
    /// Explicit cache root, as in render --cache-dir
    #[arg(long, conflicts_with = "file")]
    cache_dir: Option<PathBuf>,
}
impl Location {
    fn root(self) -> Result<PathBuf> {
        if let Some(path) = self.cache_dir {
            return Ok(path);
        }
        let dir = if let Some(path) = self.file {
            ensure!(path.is_file(), "Expected a project file or --cache-dir DIR");
            fs::canonicalize(path)?.parent().unwrap().to_owned()
        } else {
            std::env::current_dir()?
        };
        Ok(dir.join(".stemdesk-cache"))
    }
}

#[derive(Debug, Subcommand)]
pub enum Action {
    /// Bytes and file counts by layer for the current cache version
    Stats {
        #[command(flatten)]
        location: Location,
    },
    /// Plan least-recently-used eviction down to a target size
    Prune {
        #[command(flatten)]
        location: Location,
        /// Target MiB. Zero selects all eligible blobs
        #[arg(long,default_value_t=maintenance::DEFAULT_CACHE_MIB)]
        max_mib: u64,
        /// Remove selected cache entries (otherwise only predict)
        #[arg(long)]
        apply: bool,
    },
}

pub fn run(action: Action) -> Result<Value> {
    let (root, mut result) = match action {
        Action::Stats { location } => {
            let root = location.root()?;
            let stats = maintenance::stats(&root)?;
            (root, serde_json::to_value(stats)?)
        }
        Action::Prune {
            location,
            max_mib,
            apply,
        } => {
            let root = location.root()?;
            let plan = maintenance::prune(&root, max_mib, apply)?;
            (root, serde_json::to_value(plan)?)
        }
    };
    result["root"] = json!(root);
    Ok(result)
}

pub fn explain(file: &Path, changed: Option<&str>, source: bool) -> Result<Value> {
    let (_, ir) = compile_and_validate(&fs::canonicalize(file)?)?;
    let dag = compile_dag(&ir, None)?;
    let (mut dry, mut post, mut pre) = (0u64, 0u64, 0u64);
    let mut affected = BTreeSet::new();
    for node in &dag.topo_order {
        if let NodeId::Track(id) = node
            && !matches!(ir.tracks[id].source, CanonicalSource::AudioClips { .. })
        {
            dry += 1;
        }
        if dag.needs_fx_chain(node) {
            post += 1;
            pre += u64::from(dag.needs_prefader(node));
        }
        if let Some(id) = changed {
            let depends = |from: &NodeId, tap: TapKind| {
                affected.contains(from.display_name())
                    && (source
                        || from.display_name() != id
                        || tap != TapKind::Dry
                        || !matches!(from, NodeId::Track(_)))
            };
            if node.display_name() == id
                || dag
                    .incoming_audio_edges(node)
                    .any(|(_, e)| depends(&e.from, e.from_tap))
                || dag
                    .incoming_sidechain_edges(node)
                    .any(|e| depends(&e.from, e.from_tap))
            {
                affected.insert(node.display_name());
            }
        }
    }
    let mut result = json!({"dry":dry,"post":post,"pre":pre,"bytes_per_stereo_frame":16,
      "full_frames":ir.total_frames,"estimated_pcm_bytes":ir.total_frames.saturating_mul(16*(dry+post+pre)),
      "default_mib":maintenance::DEFAULT_CACHE_MIB,
      "keys":"Range, block size and tempo affect all layers. Source edits propagate through dry taps too. Audio clips skip dry storage."});
    if let Some(id) = changed {
        ensure!(affected.contains(id), "Unknown or inactive channel: {id}");
        ensure!(
            !source || ir.tracks.contains_key(id),
            "--source requires a track"
        );
        result["affected"] = json!(affected);
    }
    Ok(result)
}
