use std::{
    collections::{BTreeSet, HashMap, HashSet},
    fs,
    io::Write,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail};
use clap::{Args, Parser, Subcommand};
use domi::{
    AttrFilter, Entries, Entry, FlatDomains,
    geosite::proto::{GeoSiteList, domain},
    srs::{Rule, RuleSet},
};
use prost::Message;
use serde::Deserialize;

#[derive(Debug, Args, Clone)]
struct ConvertArgs {
    /// Path to the config file
    #[arg(long = "config")]
    config: Option<PathBuf>,

    /// Specific entry to run (can be repeated)
    #[arg(long = "entry")]
    entries: Vec<String>,
}

#[derive(Debug, Args, Clone)]
struct ListAttrsArgs {
    /// Path to a GeoSite file
    #[arg(index = 1)]
    geosite: PathBuf,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// List available attribute tags from a GeoSite file
    ListAttrs(ListAttrsArgs),
}

#[derive(Debug, Parser)]
#[command(name = "domi-cli")]
#[command(
    version,
    about = "Convert geosite.dat into sing-box JSON rule-set files"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,

    #[command(flatten)]
    convert: ConvertArgs,
}

/// Global config fields (only for [__config__]).
#[derive(Debug, Default, Clone, Deserialize)]
struct GlobalConfig {
    /// sing-box rule-set source format version
    version: Option<u8>,
    url: Option<String>,
    input: Option<PathBuf>,
}

/// Entry config fields.
#[derive(Debug, Default, Clone, Deserialize)]
struct EntryConfig {
    /// Entries to depend on (chain processing)
    depends: Option<Vec<String>>,
    /// Override url from global
    url: Option<String>,
    /// Override input from global
    input: Option<PathBuf>,
    /// List of geosite bases to export
    bases: Option<Vec<String>>,
    /// Output JSON path
    output: Option<PathBuf>,
    /// Attribute filters: "has:xxx" / "lacks:xxx"
    attr_filters: Option<Vec<String>>,
    /// Internal entry (no output file)
    #[serde(default)]
    internal: bool,
}

/// Config file structure:
/// - [__config__] for global defaults (version, url, input)
/// - other tables are entries (bases, output, attr_filters, etc.)
#[derive(Debug, Default, Deserialize)]
struct ConfigFile {
    #[serde(rename = "__config__")]
    global: Option<GlobalConfig>,

    #[serde(flatten)]
    entries: HashMap<String, EntryConfig>,
}

#[derive(Debug, Clone)]
struct EffectiveConfig {
    entry_name: Option<String>,
    depends: Vec<String>,
    url: Option<String>,
    input: PathBuf,
    download_enabled: bool,
    bases: Vec<String>,
    output: Option<PathBuf>,
    version: u8,
    attr_filters: Vec<String>,
    internal: bool,
}

#[derive(Debug)]
enum OwnedAttrFilter {
    Has(String),
    Lacks(String),
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    match &cli.command {
        Some(Commands::ListAttrs(args)) => run_list_attrs(args),
        None => {
            let jobs = resolve_jobs(&cli.convert)?;
            let mut entries_map: HashMap<String, Vec<Entry>> = HashMap::new();

            for job in jobs.iter() {
                let mut final_entries = collect_depends_entries(&job.depends, &entries_map)?;
                final_entries.extend(run_one(job)?);

                if let Some(name) = &job.entry_name {
                    entries_map.insert(name.clone(), final_entries.clone());
                }

                if !job.internal {
                    let json = build_rule_set_json(final_entries, job.version)?;
                    if let Some(output) = &job.output {
                        let json_with_eol = format!("{}\n", json);
                        fs::write(output, json_with_eol).with_context(|| {
                            format!("Failed to write JSON file: {}", output.display())
                        })?;
                    } else {
                        println!("{json}");
                    }
                }
            }
            Ok(())
        }
    }
}

fn collect_depends_entries(
    depends: &[String],
    entries_map: &HashMap<String, Vec<Entry>>,
) -> Result<Vec<Entry>> {
    let mut all_entries = Vec::new();
    for dep in depends {
        let entries = entries_map
            .get(dep)
            .with_context(|| format!("Entry `{}` not found in depends", dep))?;
        all_entries.extend_from_slice(entries);
    }

    Ok(all_entries)
}

fn run_one(config: &EffectiveConfig) -> Result<Vec<Entry>> {
    // Download geosite if both url and path are configured.
    if config.download_enabled {
        download_geosite(config.url.as_ref().unwrap(), &config.input)?;
    }

    let bytes = fs::read(&config.input)
        .with_context(|| format!("Failed to read geosite file: {}", config.input.display()))?;

    let geosite =
        GeoSiteList::decode(bytes.as_slice()).context("geosite.dat protobuf decode failed")?;

    let filters = parse_attr_filters(&config.attr_filters)?;
    let mut selected_entries = Vec::new();

    for base in &config.bases {
        let text = build_domi_text_for_base(&geosite, base)
            .with_context(|| format!("Base `{base}` not found in geosite"))?;

        // Use domi's flatten + AttrFilter to ensure consistent behavior.
        let entries = Entries::parse(base, text);
        let domi_filters = to_domi_filters(&filters);
        let selected = entries
            .flatten(base, domi_filters.as_deref())
            .with_context(|| format!("Base `{base}` has no available domains after filtering"))?;

        selected_entries.extend(selected.into_vec());
    }

    Ok(selected_entries)
}

fn download_geosite(url: &str, path: &Path) -> Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .with_context(|| format!("Failed to create directory: {}", parent.display()))?;
    }

    let response = reqwest::blocking::get(url)
        .with_context(|| format!("Failed to download geosite: {url}"))?
        .error_for_status()
        .with_context(|| format!("Download geosite returned non-2xx status: {url}"))?;

    let bytes = response
        .bytes()
        .context("Failed to read download response body")?;

    let mut file = fs::File::create(path)
        .with_context(|| format!("Failed to create geosite file: {}", path.display()))?;
    file.write_all(bytes.as_ref())
        .with_context(|| format!("Failed to write geosite file: {}", path.display()))?;

    Ok(())
}

fn load_geosite(path: &Path) -> Result<GeoSiteList> {
    let bytes = fs::read(path)
        .with_context(|| format!("Failed to read geosite file: {}", path.display()))?;
    GeoSiteList::decode(bytes.as_slice()).context("geosite.dat protobuf decode failed")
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
fn resolve_jobs(cli: &ConvertArgs) -> Result<Vec<EffectiveConfig>> {
    let config_path = cli
        .config
        .as_ref()
        .context("Missing --config: please specify a config file")?;

    let cfg = load_config(config_path)?;
    let global = cfg.global.clone();

    // Build job list based on mode.
    let mut job_entries: Vec<(String, EntryConfig)> = if !cli.entries.is_empty() {
        cli.entries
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

/// Sort entries by depends order (topological sort).
fn sort_by_depends(entries: &mut [(String, EntryConfig)]) -> Result<()> {
    let count = entries.len();
    if count <= 1 {
        return Ok(());
    }

    let all_names: Vec<String> = entries.iter().map(|(n, _)| n.clone()).collect();

    for (name, entry) in entries.iter() {
        if let Some(deps) = &entry.depends {
            for dep in deps {
                if !all_names.contains(dep) {
                    bail!("Entry `{}` depends on non-existent entry `{}`", name, dep);
                }
            }
        }
    }

    let depends_map: HashMap<String, Vec<String>> = entries
        .iter()
        .map(|(n, e)| (n.clone(), e.depends.clone().unwrap_or_default()))
        .collect();

    let mut in_degree: HashMap<String, usize> =
        entries.iter().map(|(n, _)| (n.clone(), 0)).collect();

    for (name, deps) in &depends_map {
        if let Some(deg) = in_degree.get_mut(name) {
            *deg += deps.len();
        }
    }

    for (name, deps) in &depends_map {
        if detect_cycle(name, deps, &depends_map, &mut HashSet::new()) {
            bail!(
                "Circular dependency detected: {} depends on {:?}",
                name,
                deps
            );
        }
    }

    let empty_deps: Vec<String> = Vec::new();
    let names: Vec<String> = entries.iter().map(|(n, _)| n.clone()).collect();
    let mut queue: Vec<String> = names
        .iter()
        .filter(|n| in_degree[*n] == 0)
        .cloned()
        .collect();
    let mut sorted = Vec::with_capacity(count);

    while let Some(node) = queue.pop() {
        sorted.push(node.clone());
        for (name, deps) in entries.iter().map(|(n, e)| (n, &e.depends)) {
            let deps = deps.as_deref().unwrap_or(&empty_deps);
            if deps.contains(&node) {
                let deg = in_degree.get_mut(name).unwrap();
                *deg -= 1;
                if *deg == 0 {
                    queue.push(name.clone());
                }
            }
        }
    }

    if sorted.len() != count {
        bail!("Circular dependency detected in entries");
    }

    entries.sort_by_key(|(n, _)| sorted.iter().position(|s| s == n).unwrap());
    Ok(())
}

fn detect_cycle(
    name: &str,
    deps: &[String],
    depends_map: &HashMap<String, Vec<String>>,
    visited: &mut HashSet<String>,
) -> bool {
    for start in deps {
        let mut current = start.as_str();
        while let Some(next_deps) = depends_map.get(current) {
            if next_deps.iter().any(|d| d == name) {
                return true;
            }
            if visited.contains(current) {
                break;
            }
            visited.insert(current.to_string());
            if next_deps.is_empty() {
                break;
            }
            current = &next_deps[0];
        }
    }
    false
}

fn run_list_attrs(args: &ListAttrsArgs) -> Result<()> {
    let geosite = load_geosite(&args.geosite)?;
    let mut attrs = BTreeSet::new();

    for site in &geosite.entry {
        for domain in &site.domain {
            for attr in &domain.attribute {
                let key = attr.key.trim();
                if !key.is_empty() {
                    attrs.insert(key.to_string());
                }
            }
        }
    }

    for attr in attrs {
        println!("{attr}");
    }

    Ok(())
}

/// Parse `has:cn` / `lacks:cn` arguments.
fn parse_attr_filters(raw_filters: &[String]) -> Result<Vec<OwnedAttrFilter>> {
    let mut filters = Vec::with_capacity(raw_filters.len());

    for raw in raw_filters {
        let (kind, value) = raw.split_once(':').with_context(|| {
            format!("Invalid attr-filter format: `{raw}`, expected has:xxx or lacks:xxx")
        })?;

        if value.trim().is_empty() {
            bail!("attr-filter value cannot be empty: `{raw}`");
        }

        match kind {
            "has" => filters.push(OwnedAttrFilter::Has(value.to_string())),
            "lacks" => filters.push(OwnedAttrFilter::Lacks(value.to_string())),
            _ => bail!("Unsupported attr-filter type: `{kind}`, only supports has / lacks"),
        }
    }

    Ok(filters)
}

fn to_domi_filters(filters: &[OwnedAttrFilter]) -> Option<Vec<AttrFilter<'_>>> {
    if filters.is_empty() {
        return None;
    }

    Some(
        filters
            .iter()
            .map(|f| match f {
                OwnedAttrFilter::Has(v) => AttrFilter::Has(v.as_str()),
                OwnedAttrFilter::Lacks(v) => AttrFilter::Lacks(v.as_str()),
            })
            .collect(),
    )
}

fn build_domi_text_for_base(geosite: &GeoSiteList, base: &str) -> Result<String> {
    let site = geosite
        .entry
        .iter()
        .find(|s| s.country_code.eq_ignore_ascii_case(base))
        .with_context(|| format!("Base `{base}` does not exist"))?;

    let mut lines = Vec::with_capacity(site.domain.len());

    for d in &site.domain {
        let prefix = match domain::Type::try_from(d.r#type).unwrap_or(domain::Type::Plain) {
            domain::Type::Plain => "keyword",
            domain::Type::Regex => "regexp",
            domain::Type::RootDomain => "domain",
            domain::Type::Full => "full",
        };

        let mut line = format!("{prefix}:{}", d.value.trim());

        for attr in &d.attribute {
            if !attr.key.trim().is_empty() {
                line.push_str(" @");
                line.push_str(attr.key.trim());
            }
        }

        lines.push(line);
    }

    Ok(lines.join("\n"))
}

fn build_rule_set_json(entries: Vec<Entry>, version: u8) -> Result<String> {
    let merged = FlatDomains::new("merged", entries);
    let mut rule_set = RuleSet::from_iter([Rule::from(merged)]);
    // domi currently defaults to version 1; retain its rule construction while
    // honoring the source-format version selected by the user.
    rule_set.version = version;
    serde_json::to_string_pretty(&rule_set).context("JSON serialization failed")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn domi_rule_set_merges_and_deduplicates_entries() {
        let first = Entries::parse("first", "domain:example.com\nfull:www.example.com");
        let second = Entries::parse("second", "domain:example.com @cn\nkeyword:example");
        let entries = first
            .flatten("first", None)
            .unwrap()
            .into_vec()
            .into_iter()
            .chain(second.flatten("second", None).unwrap().into_vec())
            .collect();

        let json = build_rule_set_json(entries, 2).unwrap();
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();

        assert_eq!(value["version"], 2);
        assert_eq!(
            value["rules"][0]["domain_suffix"],
            serde_json::json!(["example.com"])
        );
        assert_eq!(
            value["rules"][0]["domain_keyword"],
            serde_json::json!(["example"])
        );
    }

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
