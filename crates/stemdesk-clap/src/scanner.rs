//! Cross-platform CLAP plugin bundle discovery and binary path fingerprinting.

use std::collections::HashSet;
use std::ffi::CStr;
use std::path::{Path, PathBuf};

use clack_host::entry::PluginEntry;
use serde::{Deserialize, Serialize};

use crate::ClapError;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClapPluginSummary {
    pub id: String,
    pub name: String,
    pub vendor: Option<String>,
    pub version: Option<String>,
    pub description: Option<String>,
    pub features: Vec<String>,
    pub bundle_path: PathBuf,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ScanResult {
    pub search_paths: Vec<PathBuf>,
    pub plugins: Vec<ClapPluginSummary>,
    pub warnings: Vec<String>,
}

/// Returns cross-platform CLAP search directories in strict precedence order:
/// `CLAP_PATH` -> `extra` -> platform user dirs -> platform system dirs.
pub fn default_search_paths(extra: &[PathBuf]) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let mut seen = HashSet::new();

    let mut push_unique = |p: PathBuf| {
        if !p.as_os_str().is_empty() && seen.insert(p.clone()) {
            dirs.push(p);
        }
    };

    if let Some(clap_path) = std::env::var_os("CLAP_PATH") {
        for p in std::env::split_paths(&clap_path) {
            push_unique(p);
        }
    }

    for p in extra {
        push_unique(p.clone());
    }

    #[cfg(target_os = "linux")]
    {
        if let Some(home) = std::env::var_os("HOME") {
            push_unique(PathBuf::from(home).join(".clap"));
        }
        push_unique(PathBuf::from("/usr/lib/clap"));
        push_unique(PathBuf::from("/usr/local/lib/clap"));
    }

    #[cfg(target_os = "macos")]
    {
        if let Some(home) = std::env::var_os("HOME") {
            push_unique(
                PathBuf::from(home)
                    .join("Library")
                    .join("Audio")
                    .join("Plug-Ins")
                    .join("CLAP"),
            );
        }
        push_unique(PathBuf::from("/Library/Audio/Plug-Ins/CLAP"));
    }

    #[cfg(target_os = "windows")]
    {
        if let Some(local_app) = std::env::var_os("LOCALAPPDATA") {
            push_unique(
                PathBuf::from(local_app)
                    .join("Programs")
                    .join("Common")
                    .join("CLAP"),
            );
        }
        if let Some(common_pf) = std::env::var_os("COMMONPROGRAMFILES") {
            push_unique(PathBuf::from(common_pf).join("CLAP"));
        } else {
            push_unique(PathBuf::from(r"C:\Program Files\Common Files\CLAP"));
        }
    }

    dirs
}

fn is_clap_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("clap"))
}

const MAX_SCAN_DEPTH: usize = 32;

fn collect_bundles_in_dir(
    dir: &Path,
    out: &mut Vec<PathBuf>,
    warnings: &mut Vec<String>,
    visited_dirs: &mut HashSet<PathBuf>,
    depth: usize,
) {
    if depth > MAX_SCAN_DEPTH {
        warnings.push(format!(
            "Skipping CLAP directory {}: max recursion depth ({MAX_SCAN_DEPTH}) exceeded",
            dir.display()
        ));
        return;
    }
    let canonical_dir = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    if !visited_dirs.insert(canonical_dir) {
        warnings.push(format!(
            "Skipping already-visited or cyclic CLAP directory {}",
            dir.display()
        ));
        return;
    }

    let entries = match std::fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(e) => {
            warnings.push(format!(
                "Could not read CLAP directory {}: {e}",
                dir.display()
            ));
            return;
        }
    };

    let mut children: Vec<PathBuf> = Vec::new();
    for entry in entries {
        match entry {
            Ok(e) => children.push(e.path()),
            Err(e) => warnings.push(format!("Directory entry error in {}: {e}", dir.display())),
        }
    }
    children.sort();

    for path in children {
        let meta = match std::fs::metadata(&path) {
            Ok(m) => m,
            Err(e) => {
                warnings.push(format!("Skipping unreadable path {}: {e}", path.display()));
                continue;
            }
        };

        if is_clap_extension(&path) {
            if meta.is_file() || (cfg!(target_os = "macos") && meta.is_dir()) {
                out.push(path);
            } else if meta.is_dir() {
                if path.join("Contents").is_dir() {
                    warnings.push(format!(
                        "Skipping bundle directory {} on non-macOS host",
                        path.display()
                    ));
                } else {
                    collect_bundles_in_dir(&path, out, warnings, visited_dirs, depth + 1);
                }
            }
        } else if meta.is_dir() {
            collect_bundles_in_dir(&path, out, warnings, visited_dirs, depth + 1);
        }
    }
}

fn opt_cstr(c: Option<&CStr>) -> Option<String> {
    c.map(|s| s.to_string_lossy().trim().to_owned())
        .filter(|s| !s.is_empty())
}

fn scan_bundle_descriptors(bundle_path: &Path) -> Result<Vec<ClapPluginSummary>, ClapError> {
    // SAFETY: Loading an external CLAP shared library via `clap_entry`.
    let entry = unsafe { PluginEntry::load(bundle_path) }.map_err(|e| {
        ClapError::Message(format!("Failed to load {}: {e}", bundle_path.display()))
    })?;

    let factory = entry.get_plugin_factory().ok_or_else(|| {
        ClapError::Message(format!(
            "CLAP bundle {} exposes no clap.plugin-factory",
            bundle_path.display()
        ))
    })?;

    let mut out = Vec::new();
    for desc in factory.plugin_descriptors() {
        let Some(id) = opt_cstr(desc.id()) else {
            continue;
        };
        let name = opt_cstr(desc.name()).unwrap_or_else(|| id.clone());
        let features = desc
            .features()
            .map(|f| f.to_string_lossy().into_owned())
            .collect();
        out.push(ClapPluginSummary {
            id,
            name,
            vendor: opt_cstr(desc.vendor()),
            version: opt_cstr(desc.version()),
            description: opt_cstr(desc.description()),
            features,
            bundle_path: bundle_path.to_path_buf(),
        });
    }
    Ok(out)
}

/// Scans standard + extra CLAP plugin paths for installed plugins.
/// First match by search-path precedence wins when duplicate plugin IDs appear.
pub fn scan_plugins(extra_paths: &[PathBuf]) -> ScanResult {
    let search_paths = default_search_paths(extra_paths);
    let mut bundle_paths = Vec::new();
    let mut warnings = Vec::new();
    let mut visited_dirs = HashSet::new();

    for dir in &search_paths {
        if dir.is_dir() {
            collect_bundles_in_dir(dir, &mut bundle_paths, &mut warnings, &mut visited_dirs, 0);
        } else if dir.is_file() && is_clap_extension(dir) {
            bundle_paths.push(dir.clone());
        }
    }

    let mut seen_bundles = HashSet::new();
    let mut seen_ids = HashSet::new();
    let mut plugins = Vec::new();

    for raw_bundle in bundle_paths {
        let canonical = std::fs::canonicalize(&raw_bundle).unwrap_or_else(|_| raw_bundle.clone());
        if !seen_bundles.insert(canonical.clone()) {
            continue;
        }
        match scan_bundle_descriptors(&canonical) {
            Ok(descs) => {
                if descs.is_empty() {
                    warnings.push(format!(
                        "CLAP bundle {} contains 0 plugin descriptors",
                        canonical.display()
                    ));
                }
                for summary in descs {
                    if seen_ids.insert(summary.id.clone()) {
                        plugins.push(summary);
                    }
                }
            }
            Err(e) => warnings.push(e.to_string()),
        }
    }

    ScanResult {
        search_paths,
        plugins,
        warnings,
    }
}

fn looks_like_filesystem_path(s: &str) -> bool {
    let p = Path::new(s);
    p.exists() || s.contains('/') || s.contains('\\') || s.to_ascii_lowercase().ends_with(".clap")
}

/// Resolves either a CLAP reverse-DNS plugin ID (e.g. `org.surge-synth-team.surge-xt`)
/// or a direct filesystem path to a `.clap` bundle, returning `(bundle_path, plugin_id)`.
pub fn resolve_plugin_bundle(
    id_or_path: &str,
    extra_paths: &[PathBuf],
) -> Result<(PathBuf, String), ClapError> {
    resolve_plugin_bundle_with_scan(id_or_path, extra_paths, &mut None)
}

/// Same as `resolve_plugin_bundle`, reusing an optional cached `ScanResult` across multiple
/// plugin lookups within one render/freeze operation.
pub fn resolve_plugin_bundle_with_scan(
    id_or_path: &str,
    extra_paths: &[PathBuf],
    cached_scan: &mut Option<ScanResult>,
) -> Result<(PathBuf, String), ClapError> {
    if looks_like_filesystem_path(id_or_path) {
        let p = PathBuf::from(id_or_path);
        if !p.exists() {
            return Err(ClapError::Message(format!(
                "CLAP plugin bundle not found at path: {}",
                p.display()
            )));
        }
        let canonical = std::fs::canonicalize(&p).unwrap_or(p);
        let descs = scan_bundle_descriptors(&canonical)?;
        let first = descs.into_iter().next().ok_or_else(|| {
            ClapError::Message(format!(
                "CLAP bundle {} contains no plugins",
                canonical.display()
            ))
        })?;
        return Ok((canonical, first.id));
    }

    let scan = cached_scan.get_or_insert_with(|| scan_plugins(extra_paths));
    if let Some(found) = scan.plugins.iter().find(|p| p.id == id_or_path) {
        return Ok((found.bundle_path.clone(), found.id.clone()));
    }
    let name_matches: Vec<&ClapPluginSummary> = scan
        .plugins
        .iter()
        .filter(|p| {
            p.id.eq_ignore_ascii_case(id_or_path) || p.name.eq_ignore_ascii_case(id_or_path)
        })
        .collect();
    if name_matches.len() == 1 {
        return Ok((
            name_matches[0].bundle_path.clone(),
            name_matches[0].id.clone(),
        ));
    }

    let available: Vec<&str> = scan.plugins.iter().map(|p| p.id.as_str()).collect();
    Err(ClapError::Message(format!(
        "CLAP plugin '{id_or_path}' not found in {:?} (available: {:?})",
        scan.search_paths, available
    )))
}

/// Resolves the actual executable binary file inside a `.clap` bundle for BLAKE3 cache
/// fingerprinting. On Linux/Windows this is the `.clap` file itself; on macOS directory
/// bundles (`*.clap/`) it resolves `<bundle>/Contents/MacOS/<CFBundleExecutable>`.
pub fn fingerprint_binary_path(bundle_path: &Path) -> PathBuf {
    let canonical =
        std::fs::canonicalize(bundle_path).unwrap_or_else(|_| bundle_path.to_path_buf());
    if !canonical.is_dir() {
        return canonical;
    }

    let contents = canonical.join("Contents");
    let macos_dir = contents.join("MacOS");

    let plist_path = contents.join("Info.plist");
    if let Ok(plist) = std::fs::read_to_string(&plist_path)
        && let Some(exec_name) = extract_plist_string(&plist, "CFBundleExecutable")
    {
        let candidate = macos_dir.join(exec_name);
        if candidate.is_file() {
            return candidate;
        }
    }

    if let Ok(rd) = std::fs::read_dir(&macos_dir) {
        let mut files: Vec<PathBuf> = rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_file())
            .collect();
        files.sort();
        if let Some(first) = files.into_iter().next() {
            return first;
        }
    }

    canonical
}

fn extract_plist_string(plist_xml: &str, key_name: &str) -> Option<String> {
    use quick_xml::Reader;
    use quick_xml::events::Event;

    let mut reader = Reader::from_str(plist_xml);
    let mut in_key = false;
    let mut matched_key = false;
    let mut in_string = false;

    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => match e.name().as_ref() {
                "key" => in_key = true,
                "string" if matched_key => in_string = true,
                _ => {
                    if matched_key {
                        matched_key = false;
                    }
                }
            },
            Ok(Event::Text(t)) => {
                let text: &str = t.as_ref();
                {
                    if in_key {
                        matched_key = text.trim() == key_name;
                    } else if in_string {
                        let v = text.trim().to_owned();
                        if !v.is_empty() {
                            return Some(v);
                        }
                    }
                }
            }
            Ok(Event::End(e)) => match e.name().as_ref() {
                "key" => in_key = false,
                "string" => {
                    in_string = false;
                    matched_key = false;
                }
                _ => {}
            },
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }
    None
}
