use std::{
    collections::{BTreeMap, HashSet},
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use crate::dag::sort_by_depends;

/// Global config fields (only for [__config__]).
#[derive(Debug, Default, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct GlobalConfig {
    /// sing-box rule-set source format version
    pub(crate) version: Option<u8>,
    pub(crate) url: Option<String>,
    pub(crate) input: Option<PathBuf>,
}

/// Entry config fields.
#[derive(Debug, Default, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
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
    pub(crate) entries: BTreeMap<String, EntryConfig>,
}

/// Fully resolved, validated configuration for a single entry job.
#[derive(Debug, Clone)]
pub(crate) struct EffectiveConfig {
    pub(crate) entry_name: String,
    pub(crate) depends: Vec<String>,
    pub(crate) url: Option<String>,
    pub(crate) input: Option<PathBuf>,
    pub(crate) download_enabled: bool,
    pub(crate) bases: Vec<String>,
    pub(crate) output: Option<PathBuf>,
    pub(crate) version: u8,
    pub(crate) attr_filters: Vec<String>,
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
    global: Option<&GlobalConfig>,
) -> (Option<String>, Option<PathBuf>, bool) {
    let (url, input) = match (&entry.url, &entry.input) {
        (Some(u), Some(p)) => (Some(u.clone()), Some(p.clone())),
        (Some(u), None) => (Some(u.clone()), global.and_then(|g| g.input.clone())),
        (None, Some(p)) => (None, Some(p.clone())),
        (None, None) => (
            global.and_then(|g| g.url.clone()),
            global.and_then(|g| g.input.clone()),
        ),
    };

    let download_enabled = url.is_some() && input.is_some();

    (url, input, download_enabled)
}

fn entry_to_effective(
    entry_name: String,
    entry: &EntryConfig,
    global: Option<&GlobalConfig>,
    should_emit: bool,
) -> Result<EffectiveConfig> {
    let mut seen_deps = HashSet::new();
    let depends: Vec<String> = entry
        .depends
        .clone()
        .unwrap_or_default()
        .into_iter()
        .filter(|dep| seen_deps.insert(dep.clone()))
        .collect();

    let bases = entry.bases.clone().unwrap_or_default();
    let attr_filters = entry.attr_filters.clone().unwrap_or_default();

    if bases.is_empty() && depends.is_empty() {
        bail!(
            "Entry `{}`: must specify at least one of `bases` or `depends`",
            entry_name
        );
    }

    if bases.is_empty() && !attr_filters.is_empty() {
        bail!(
            "Entry `{}`: `attr_filters` cannot be used without `bases`",
            entry_name
        );
    }

    let (url, input, download_enabled) = if bases.is_empty() {
        (None, None, false)
    } else {
        let (url, input, download_enabled) = merge_entry_with_global(entry, global);
        let input = input.with_context(|| {
            format!("Entry `{}`: missing input: set in config file", entry_name)
        })?;
        (url, Some(input), download_enabled)
    };

    if entry.internal && entry.output.is_some() {
        bail!(
            "Entry `{}`: `output` and `internal` cannot both be specified",
            entry_name
        );
    }

    let output = if !entry.internal && should_emit {
        Some(
            entry
                .output
                .clone()
                .unwrap_or_else(|| PathBuf::from(format!("{entry_name}.json"))),
        )
    } else {
        None
    };

    let version = global.and_then(|g| g.version).unwrap_or(2);
    if !(1..=5).contains(&version) {
        bail!(
            "Entry `{}`: sing-box rule-set source format version must be between 1 and 5, got {}",
            entry_name,
            version
        );
    }

    Ok(EffectiveConfig {
        entry_name,
        depends,
        url,
        input,
        download_enabled,
        bases,
        output,
        version,
        attr_filters,
    })
}

/// Load the config file and assemble the ordered list of jobs to execute.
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
        let job = entry_to_effective(name, &entry, global.as_ref(), true)?;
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
        let global = GlobalConfig {
            version: Some(2),
            input: Some(PathBuf::from("geosite.dat")),
            ..GlobalConfig::default()
        };

        let config = entry_to_effective("test".to_string(), &entry, Some(&global), true).unwrap();
        assert_eq!(config.version, 2);
    }

    #[test]
    fn rejects_unsupported_rule_set_version() {
        let entry = EntryConfig {
            bases: Some(vec!["test".to_string()]),
            ..EntryConfig::default()
        };
        let global = GlobalConfig {
            version: Some(6),
            input: Some(PathBuf::from("geosite.dat")),
            ..GlobalConfig::default()
        };

        let error =
            entry_to_effective("test".to_string(), &entry, Some(&global), true).unwrap_err();
        assert!(error.to_string().contains("between 1 and 5"));
    }

    #[test]
    fn merge_entry_works_without_global_config() {
        let entry = EntryConfig {
            url: Some("https://example.com/geosite.dat".to_string()),
            input: Some(PathBuf::from("geosite.dat")),
            bases: Some(vec!["cn".to_string()]),
            ..EntryConfig::default()
        };

        let (url, input, download_enabled) = merge_entry_with_global(&entry, None);
        assert_eq!(url.as_deref(), Some("https://example.com/geosite.dat"));
        assert_eq!(input, Some(PathBuf::from("geosite.dat")));
        assert!(download_enabled);

        let local_only = EntryConfig {
            input: Some(PathBuf::from("local.dat")),
            bases: Some(vec!["cn".to_string()]),
            ..EntryConfig::default()
        };
        let (url, input, download_enabled) = merge_entry_with_global(&local_only, None);
        assert_eq!(url, None);
        assert_eq!(input, Some(PathBuf::from("local.dat")));
        assert!(!download_enabled);
    }

    #[test]
    fn entry_input_override_does_not_inherit_global_url() {
        let global = GlobalConfig {
            url: Some("https://example.com/dlc.dat".to_string()),
            input: Some(PathBuf::from("dlc.dat")),
            version: Some(2),
        };
        let entry = EntryConfig {
            input: Some(PathBuf::from("geosite.dat")),
            bases: Some(vec!["anthropic".to_string()]),
            ..EntryConfig::default()
        };

        let (url, input, download_enabled) = merge_entry_with_global(&entry, Some(&global));
        assert_eq!(url, None);
        assert_eq!(input, Some(PathBuf::from("geosite.dat")));
        assert!(!download_enabled);
    }

    #[test]
    fn entry_inherits_global_url_and_input_when_unspecified() {
        let global = GlobalConfig {
            url: Some("https://example.com/dlc.dat".to_string()),
            input: Some(PathBuf::from("dlc.dat")),
            version: Some(2),
        };
        let entry = EntryConfig {
            bases: Some(vec!["private".to_string()]),
            ..EntryConfig::default()
        };

        let (url, input, download_enabled) = merge_entry_with_global(&entry, Some(&global));
        assert_eq!(url.as_deref(), Some("https://example.com/dlc.dat"));
        assert_eq!(input, Some(PathBuf::from("dlc.dat")));
        assert!(download_enabled);
    }

    #[test]
    fn allows_depends_only_aggregator_entry_without_bases_or_input() {
        let entry = EntryConfig {
            depends: Some(vec!["a".to_string(), "b".to_string(), "a".to_string()]),
            output: Some(PathBuf::from("combined.json")),
            ..EntryConfig::default()
        };

        let cfg = entry_to_effective("combined".to_string(), &entry, None, true).unwrap();
        assert_eq!(cfg.depends, vec!["a".to_string(), "b".to_string()]);
        assert!(cfg.bases.is_empty());
        assert_eq!(cfg.input, None);
        assert!(!cfg.download_enabled);
        assert_eq!(cfg.output, Some(PathBuf::from("combined.json")));
    }

    #[test]
    fn rejects_entry_without_bases_and_depends() {
        let entry = EntryConfig::default();
        let err = entry_to_effective("empty".to_string(), &entry, None, true).unwrap_err();
        assert!(
            err.to_string()
                .contains("at least one of `bases` or `depends`")
        );
    }

    #[test]
    fn rejects_attr_filters_without_bases() {
        let entry = EntryConfig {
            depends: Some(vec!["a".to_string()]),
            attr_filters: Some(vec!["lacks:cn".to_string()]),
            ..EntryConfig::default()
        };
        let err = entry_to_effective("bad".to_string(), &entry, None, true).unwrap_err();
        assert!(
            err.to_string()
                .contains("`attr_filters` cannot be used without `bases`")
        );
    }

    #[test]
    fn rejects_unknown_fields_in_toml_config() {
        let raw = r#"
[__config__]
geosite_path = "dlc.dat"

[cn]
bases = ["geolocation-cn"]
"#;
        let err = toml::from_str::<ConfigFile>(raw).unwrap_err();
        assert!(err.to_string().contains("unknown field `geosite_path`"));
    }
}
