//! Bounded, best-effort disk cache. Never recurse into arbitrary user directories.
use super::{ENGINE_CACHE_VERSION, MAGIC_LATENCY, MAGIC_LAYER_A, MAGIC_LAYER_B};
use serde::Serialize;
use std::{
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
    time::SystemTime,
};

pub const DEFAULT_CACHE_MIB: u64 = 1024;

#[derive(Default, Serialize)]
pub struct Usage {
    pub files: usize,
    pub bytes: u64,
}

#[derive(Default, Serialize)]
pub struct Stats {
    pub total: Usage,
    pub dry: Usage,
    pub processed: Usage,
    pub latency: Usage,
}

struct Entry {
    path: PathBuf,
    modified: SystemTime,
    size: u64,
    magic: &'static [u8; 4],
}

fn directory(p: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(p) {
        Ok(m) => Ok(m.is_dir()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

fn hex(s: &str, n: usize) -> bool {
    s.len() == n
        && s.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

fn scan(root: &Path) -> io::Result<(Stats, Vec<Entry>)> {
    let mut stats = Stats::default();
    let mut entries = Vec::new();
    let version = root.join(format!("v{ENGINE_CACHE_VERSION}"));
    if !directory(root)? || !directory(&version)? {
        return Ok((stats, entries));
    }
    for (kind, magic, usage) in [
        ("a", MAGIC_LAYER_A, &mut stats.dry),
        ("b", MAGIC_LAYER_B, &mut stats.processed),
        ("lat", MAGIC_LATENCY, &mut stats.latency),
    ] {
        let dir = version.join(kind);
        if !directory(&dir)? {
            continue;
        }
        for shard in fs::read_dir(dir)? {
            let shard = shard?;
            let id = shard.file_name();
            let prefix = id.to_string_lossy();
            if !hex(&prefix, 2) || !shard.file_type()?.is_dir() {
                continue;
            }
            for item in fs::read_dir(shard.path())? {
                let item = item?;
                let name = item.file_name();
                let Some(hash) = name.to_str().and_then(|n| n.strip_suffix(".sdcache")) else {
                    continue;
                };
                if !hex(hash, 64) || !hash.starts_with(&*prefix) || !item.file_type()?.is_file() {
                    continue;
                }
                let m = match item.metadata() {
                    Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                    result => result?,
                };
                usage.files += 1;
                usage.bytes += m.len();
                entries.push(Entry {
                    path: item.path(),
                    size: m.len(),
                    modified: m.modified()?,
                    magic,
                });
            }
        }
        stats.total.files += usage.files;
        stats.total.bytes += usage.bytes;
    }
    Ok((stats, entries))
}

pub fn stats(root: &Path) -> io::Result<Stats> {
    Ok(scan(root)?.0)
}

#[derive(Default, Serialize)]
pub struct Prune {
    pub apply: bool,
    pub before_bytes: u64,
    pub target_bytes: u64,
    pub selected: Usage,
    pub skipped: usize,
}

impl Entry {
    fn unchanged(&self) -> io::Result<bool> {
        let meta = fs::symlink_metadata(&self.path)?;
        if !meta.is_file() || meta.len() != self.size || meta.modified()? != self.modified {
            return Ok(false);
        }
        let mut header = [0; 8];
        fs::File::open(&self.path)?.read_exact(&mut header)?;
        Ok(&header[..4] == self.magic && header[4..] == ENGINE_CACHE_VERSION.to_le_bytes())
    }
}

/// Hits refresh mtime on the open handle. A concurrent replacement or a failed
/// unlink is harmless: only verified disposable blobs are candidates.
pub fn prune(root: &Path, mib: u64, apply: bool) -> io::Result<Prune> {
    let (stats, mut entries) = scan(root)?;
    let mut result = Prune {
        apply,
        before_bytes: stats.total.bytes,
        target_bytes: mib.saturating_mul(1 << 20),
        ..Default::default()
    };
    if result.before_bytes <= result.target_bytes {
        return Ok(result);
    }
    entries.sort_unstable_by_key(|e| e.modified);
    for entry in entries {
        if result.before_bytes - result.selected.bytes <= result.target_bytes {
            break;
        }
        if !entry.unchanged().unwrap_or(false) || (apply && fs::remove_file(entry.path).is_err()) {
            result.skipped += 1;
            continue;
        }
        result.selected.files += 1;
        result.selected.bytes += entry.size;
    }
    Ok(result)
}
