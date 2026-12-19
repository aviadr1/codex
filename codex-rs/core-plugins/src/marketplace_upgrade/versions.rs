//! Compare release declarations without checking out the application repository.
use super::CheckoutInputs;
use super::git::fetch_manifests;
use crate::marketplace::MARKETPLACE_MANIFEST_RELATIVE_PATHS;
use crate::marketplace::MarketplacePluginSource;
use crate::marketplace::find_marketplace_manifest_path;
use crate::marketplace::has_symlinked_marketplace_manifest;
use crate::marketplace::load_marketplace;
use codex_utils_plugins::AGENT_PLUGIN_MANIFEST_RELATIVE_PATH;
use codex_utils_plugins::DISCOVERABLE_PLUGIN_MANIFEST_PATHS;
use codex_utils_plugins::find_plugin_manifest_path;
use serde::Serialize;
use serde_json::Value;
use sha2::Digest;
use sha2::Sha256;
use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::path::PathBuf;

#[derive(PartialEq, Serialize)]
struct Releases {
    name: String,
    version: Option<String>,
    metadata_version: Option<String>,
    plugins: BTreeMap<String, PluginRelease>,
}

#[derive(PartialEq, Serialize)]
struct PluginRelease {
    source: Value,
    policy: Value,
    version: Option<String>,
    manifest_version: Option<String>,
}

fn version(value: &Value) -> Option<String> {
    value
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// Use the same source validation and manifest precedence as the marketplace loader.
/// Only skip an upgrade when every plugin has a release signal of its own or the
/// catalog declares a shared version. Unknown layouts keep revision-based updates.
fn releases(root: &Path, paths: &mut BTreeSet<PathBuf>) -> Option<Releases> {
    if has_symlinked_marketplace_manifest(root) {
        return None;
    }
    let path = find_marketplace_manifest_path(root)?;
    let catalog = load_marketplace(&path).ok()?;
    let raw: Value = serde_json::from_slice(&fs::read(path.as_path()).ok()?).ok()?;
    let entries = raw["plugins"].as_array()?;
    if entries.len() != catalog.plugins.len() {
        return None;
    }
    let mut result = Releases {
        name: catalog.name,
        version: version(&raw["version"]),
        metadata_version: version(&raw["metadata"]["version"]),
        plugins: BTreeMap::new(),
    };
    let shared_version = result.version.is_some() || result.metadata_version.is_some();
    if entries.is_empty() && !shared_version {
        return None;
    }
    for (entry, plugin) in entries.iter().zip(catalog.plugins) {
        let mut release = PluginRelease {
            source: entry["source"].clone(),
            policy: entry["policy"].clone(),
            version: version(&entry["version"]),
            manifest_version: None,
        };
        if let MarketplacePluginSource::Local { path } = plugin.source {
            let relative = path.as_path().strip_prefix(root).ok()?;
            if relative.ancestors().any(|p| root.join(p).is_symlink()) {
                return None;
            }
            for candidate in DISCOVERABLE_PLUGIN_MANIFEST_PATHS
                .iter()
                .copied()
                .chain([AGENT_PLUGIN_MANIFEST_RELATIVE_PATH])
            {
                paths.insert(relative.join(candidate));
            }
            if let Some(file) = find_plugin_manifest_path(path.as_path()) {
                let manifest: Value = serde_json::from_slice(&fs::read(file).ok()?).ok()?;
                release.manifest_version = version(&manifest["version"]);
            }
        }
        if !shared_version
            && release.version.is_none()
            && release.manifest_version.is_none()
            && version(&release.source["version"]).is_none()
        {
            return None;
        }
        if result.plugins.insert(plugin.name, release).is_some() {
            return None;
        }
    }
    Some(result)
}

pub(super) fn unchanged(
    codex_home: &Path,
    root: &Path,
    source: &str,
    inputs: &CheckoutInputs,
    installed: &str,
) -> bool {
    let mut paths = MARKETPLACE_MANIFEST_RELATIVE_PATHS
        .iter()
        .map(PathBuf::from)
        .collect();
    let Some(current) = releases(root, &mut paths) else {
        return false;
    };
    // Keep one observation per marketplace, outside the checkout. Never advance
    // the installed revision or persist private URLs from plugin declarations.
    let cache = codex_home
        .join("cache/marketplaces")
        .join(format!("{}.versions", inputs.configured_name));
    let Ok(key) = serde_json::to_vec(&(inputs, installed, &current)) else {
        return false;
    };
    let digest = format!("{:x}", Sha256::digest(key));
    if fs::read_to_string(&cache).is_ok_and(|s| s == digest) {
        return true;
    }
    let Ok(probe) = fetch_manifests(codex_home, source, &inputs.revision, &paths) else {
        return false;
    };
    if releases(probe.path(), &mut BTreeSet::new()).as_ref() != Some(&current) {
        return false;
    }
    let _ = codex_utils_path::write_atomically(&cache, &digest);
    true
}
