use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use crate::dag::sort_by_depends;

/// Global config fields (only for [__config__]).
#[derive(Debug, Default, Clone, Deserialize)]
pub(crate) struct GlobalConfig {
    /// sing-box rule-set source format version
    pub(crate) version: Option<u8>,
    pub(crate) url: Option<String>,
    pub(crate) input: Option<PathBuf>,
}

/// Entry config fields.
#[derive(Debug, Default, Clone, Deserialize)]
pub(crate) struct EntryConfig {
    /// Entries to depend on (chain processing)
    pub(crate) depends: Option<Vec<String>>,
    /// Override url from global
    pub(crate) url: Option<String>,
    /// Override input from global
    pub(crate) input: Option<PathBuf>,
    /// List of geosite bases to export
    pub(crate) bases: Option<Vec<String>>,
    /// Output JSON path
    pub(crate) output: Option<PathBuf>,
    /// Attribute filters: "has:xxx" / "lacks:xxx"
    pub(crate) attr_filters: Option<Vec<String>>,
    /// Internal entry (no output file)
    #[serde(default)]
    pub(crate) internal: bool,
}

/// Config file structure:
/// - [__config__] for global defaults (version, url, input)
/// - other tables are entries (bases, output, attr_filters, etc.)
#[derive(Debug, Default, Deserialize)]
pub(crate) struct ConfigFile {
    #[serde(rename = "__config__")]
    pub(crate) global: Option<GlobalConfig>,

    #[serde(flatten)]
    pub(crate) entries: HashMap<String, EntryConfig>,
}

#[derive(Debug, Clone)]
pub(crate) struct EffectiveConfig {
    pub(crate) entry_name: Option<String>,
    pub(crate) depends: Vec<String>,
    pub(crate) url: Option<String>,
    pub(crate) input: PathBuf,
    pub(crate) download_enabled: bool,
    pub(crate) bases: Vec<String>,
    pub(crate) output: Option<PathBuf>,
    pub(crate) version: u8,
    pub(crate) attr_filters: Vec<String>,
    pub(crate) internal: bool,
}

fn load_config(path: &Path) -> Result<ConfigFile> {
    let raw = fs::read_to_string(path)
        .with_context(|| format!("Failed to read config file: {}", path.display()))?;
    let parsed: ConfigFile = toml::from_str(&raw)
        .with_context(|| format!("Failed to parse config TOML: {}", path.display()))?;
    Ok(parsed)
}

fn merge_entry_with_global(
    entry: &EntryConfig,
    global: &Option<GlobalConfig>,
) -> (Option<String>, Option<PathBuf>, bool) {
    let global = match global {
        Some(g) => g,
        None => return (None, None, false),
    };

    let url = entry.url.clone().or(global.url.clone());
    let path = entry.input.clone().or(global.input.clone());

    let download_enabled = url.is_some() && path.is_some();

    (url, path, download_enabled)
}

fn entry_to_effective(
    entry_name: String,
    entry: &EntryConfig,
    global: &Option<GlobalConfig>,
    auto_output: bool,
) -> Result<EffectiveConfig> {
    let (url, input, download_enabled) = merge_entry_with_global(entry, global);

    let input = input.context("Missing input: set in config file")?;

    let bases = entry.bases.clone().unwrap_or_default();
    if bases.is_empty() {
        bail!("Missing bases in entry `{}`: set bases = [...]", entry_name);
    }

    let has_explicit_output = entry.output.is_some();
    let output = entry.output.clone();

    if entry.internal && has_explicit_output {
        bail!(
            "Entry `{}`: `output` and `internal` cannot both be specified",
            entry_name
        );
    }

    let internal = entry.internal;
    let output = if internal {
        None
    } else {
        output.or_else(|| auto_output.then(|| PathBuf::from(format!("{}.json", entry_name))))
    };

    let version = global.as_ref().and_then(|g| g.version).unwrap_or(2);
    if !(1..=5).contains(&version) {
        bail!(
            "Entry `{}`: sing-box rule-set source format version must be between 1 and 5, got {}",
            entry_name,
            version
        );
    }

    let attr_filters = entry.attr_filters.clone().unwrap_or_default();
    let depends = entry.depends.clone().unwrap_or_default();

    Ok(EffectiveConfig {
        entry_name: Some(entry_name),
        depends,
        url,
        input,
        download_enabled,
        bases,
        output,
        version,
        attr_filters,
        internal,
    })
}

/// Assemble the actual tasks to execute.
pub(crate) fn resolve_jobs(
    config_path: Option<&Path>,
    selected_entries: &[String],
) -> Result<Vec<EffectiveConfig>> {
    let config_path = config_path.context("Missing --config: please specify a config file")?;

    let cfg = load_config(config_path)?;
    let global = cfg.global.clone();

    // Build job list based on mode.
    let mut job_entries: Vec<(String, EntryConfig)> = if !selected_entries.is_empty() {
        selected_entries
            .iter()
            .map(|name| {
                let entry = cfg
                    .entries
                    .get(name)
                    .cloned()
                    .with_context(|| format!("Entry `{name}` not found in config file"))?;
                Ok((name.clone(), entry))
            })
            .collect::<Result<_>>()?
    } else {
        if cfg.entries.is_empty() {
            bail!("No entries found in config file. Add entries like [cn], [global], etc.")
        }
        cfg.entries.into_iter().collect()
    };

    // Sort by depends order (topological sort).
    sort_by_depends(&mut job_entries)?;

    // Convert to EffectiveConfig.
    let mut jobs = Vec::with_capacity(job_entries.len());
    for (name, entry) in job_entries {
        let job = entry_to_effective(name, &entry, &global, true)?;
        jobs.push(job);
    }

    Ok(jobs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_supported_rule_set_version() {
        let entry = EntryConfig {
            bases: Some(vec!["test".to_string()]),
            ..EntryConfig::default()
        };
        let global = Some(GlobalConfig {
            version: Some(2),
            input: Some(PathBuf::from("geosite.dat")),
            ..GlobalConfig::default()
        });

        let config = entry_to_effective("test".to_string(), &entry, &global, true).unwrap();
        assert_eq!(config.version, 2);
    }

    #[test]
    fn rejects_unsupported_rule_set_version() {
        let entry = EntryConfig {
            bases: Some(vec!["test".to_string()]),
            ..EntryConfig::default()
        };
        let global = Some(GlobalConfig {
            version: Some(6),
            input: Some(PathBuf::from("geosite.dat")),
            ..GlobalConfig::default()
        });

        let error = entry_to_effective("test".to_string(), &entry, &global, true).unwrap_err();
        assert!(error.to_string().contains("between 1 and 5"));
    }
}
