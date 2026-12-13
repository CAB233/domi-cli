use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    fmt, fs,
    path::{Path, PathBuf},
    rc::Rc,
};

use anyhow::{Context, Result, bail};
use clap::ValueEnum;
use domi::{
    DomainKind, Entry, FlatDomains, Kind,
    geosite::proto::{GeoSite, GeoSiteList, domain},
    srs::{Rule, RuleSet},
};
use prost::Message;

use crate::{config::EffectiveConfig, io::download_file};

/// Controls how configured download URLs are handled during a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum)]
pub(crate) enum DownloadPolicy {
    /// Always download configured URLs (once per unique input per run)
    #[default]
    Always,
    /// Only download when the local input file does not exist
    Missing,
    /// Never download; always read from the local input file
    Never,
}

/// Summary counts of rules emitted in a sing-box rule-set.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RuleStats {
    pub(crate) domain: usize,
    pub(crate) domain_suffix: usize,
    pub(crate) domain_keyword: usize,
    pub(crate) domain_regex: usize,
}

impl RuleStats {
    pub(crate) fn total(&self) -> usize {
        self.domain + self.domain_suffix + self.domain_keyword + self.domain_regex
    }

    fn from_rule_set(rule_set: &RuleSet) -> Self {
        let mut stats = Self::default();
        for rule in &rule_set.rules {
            stats.domain += rule.domain.as_deref().map_or(0, <[Box<str>]>::len);
            stats.domain_suffix += rule.domain_suffix.as_deref().map_or(0, <[Box<str>]>::len);
            stats.domain_keyword += rule.domain_keyword.as_deref().map_or(0, <[Box<str>]>::len);
            stats.domain_regex += rule.domain_regex.as_deref().map_or(0, <[Box<str>]>::len);
        }
        stats
    }
}

impl fmt::Display for RuleStats {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "total: {} (suffix: {}, domain: {}, keyword: {}, regex: {})",
            self.total(),
            self.domain_suffix,
            self.domain,
            self.domain_keyword,
            self.domain_regex
        )
    }
}

/// Serialized rule-set JSON paired with its summary statistics.
pub(crate) struct BuiltRuleSet {
    pub(crate) json: String,
    pub(crate) stats: RuleStats,
}

#[derive(Debug)]
enum OwnedAttrFilter {
    Has(String),
    Lacks(String),
}

/// Per-run cache to avoid redundant downloads and protobuf decodes across entries.
pub(crate) struct GeositeCache {
    download_policy: DownloadPolicy,
    downloaded: HashMap<PathBuf, String>,
    loaded: HashMap<PathBuf, GeoSiteList>,
}

impl GeositeCache {
    pub(crate) fn new(download_policy: DownloadPolicy) -> Self {
        Self {
            download_policy,
            downloaded: HashMap::new(),
            loaded: HashMap::new(),
        }
    }

    pub(crate) fn get_or_load(
        &mut self,
        input: &Path,
        url: Option<&str>,
        download_enabled: bool,
    ) -> Result<&GeoSiteList> {
        let should_download = download_enabled
            && match self.download_policy {
                DownloadPolicy::Always => true,
                DownloadPolicy::Missing => !input.exists(),
                DownloadPolicy::Never => false,
            };

        if should_download {
            let url = url.context("Internal error: download enabled without URL")?;
            if let Some(prev_url) = self.downloaded.get(input) {
                if prev_url != url {
                    bail!(
                        "Conflicting download URLs for input `{}`: `{}` vs `{}`",
                        input.display(),
                        prev_url,
                        url
                    );
                }
            } else {
                download_file(url, input)?;
                self.downloaded.insert(input.to_path_buf(), url.to_string());
                self.loaded.remove(input);
            }
        }

        if !self.loaded.contains_key(input) {
            let geosite = load_geosite(input)?;
            self.loaded.insert(input.to_path_buf(), geosite);
        }

        Ok(self.loaded.get(input).expect("geosite was just loaded"))
    }
}

pub(crate) fn load_geosite(path: &Path) -> Result<GeoSiteList> {
    let bytes = fs::read(path)
        .with_context(|| format!("Failed to read geosite file: {}", path.display()))?;
    GeoSiteList::decode(bytes.as_slice()).context("geosite.dat protobuf decode failed")
}

/// Extract and filter all entries configured in `config.bases`.
pub(crate) fn extract_entries(
    config: &EffectiveConfig,
    cache: &mut GeositeCache,
) -> Result<Vec<Entry>> {
    if config.bases.is_empty() {
        return Ok(Vec::new());
    }

    let input = config
        .input
        .as_deref()
        .with_context(|| format!("Entry `{}`: missing input", config.entry_name))?;
    let geosite = cache.get_or_load(input, config.url.as_deref(), config.download_enabled)?;

    let filters = parse_attr_filters(&config.attr_filters)?;
    let mut selected_entries = Vec::new();

    for base in &config.bases {
        let site = find_site(geosite, base)
            .with_context(|| format!("Base `{base}` not found in geosite"))?;
        let entries = extract_site_entries(site, base, &filters)
            .with_context(|| format!("Base `{base}` has no available domains after filtering"))?;
        selected_entries.extend(entries);
    }

    Ok(selected_entries)
}

/// Collect unique sorted attribute tags from a geosite file.
pub(crate) fn list_attrs(path: &Path) -> Result<BTreeSet<String>> {
    let geosite = load_geosite(path)?;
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

    Ok(attrs)
}

/// Collect sorted `(base_name, domain_count)` entries from a geosite file,
/// optionally filtered by case-insensitive substring.
pub(crate) fn list_bases(path: &Path, filter: Option<&str>) -> Result<Vec<(String, usize)>> {
    let geosite = load_geosite(path)?;
    Ok(collect_bases(&geosite, filter))
}

fn collect_bases(geosite: &GeoSiteList, filter: Option<&str>) -> Vec<(String, usize)> {
    let filter_lower = filter.map(str::to_ascii_lowercase);
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();

    for site in &geosite.entry {
        let name = site.country_code.trim().to_ascii_lowercase();
        if name.is_empty() {
            continue;
        }
        if let Some(needle) = &filter_lower
            && !name.contains(needle.as_str())
        {
            continue;
        }
        *counts.entry(name).or_insert(0) += site.domain.len();
    }

    counts.into_iter().collect()
}

/// Build sing-box JSON rule-set content and summary statistics from merged entries.
pub(crate) fn build_rule_set(entries: Vec<Entry>, version: u8) -> Result<BuiltRuleSet> {
    let merged = FlatDomains::new("merged", entries);
    let mut rule_set = RuleSet::from_iter([Rule::from(merged)]);
    // domi currently defaults to version 1; retain its rule construction while
    // honoring the source-format version selected by the user.
    rule_set.version = version;
    let stats = RuleStats::from_rule_set(&rule_set);
    let json = serde_json::to_string_pretty(&rule_set).context("JSON serialization failed")?;
    Ok(BuiltRuleSet { json, stats })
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

fn find_site<'a>(geosite: &'a GeoSiteList, base: &str) -> Option<&'a GeoSite> {
    geosite
        .entry
        .iter()
        .find(|s| s.country_code.eq_ignore_ascii_case(base))
}

/// Convert protobuf `GeoSite` domains directly into deduplicated, polished `domi::Entry`
/// values without intermediate text serialization/re-parsing.
fn extract_site_entries(
    site: &GeoSite,
    base: &str,
    filters: &[OwnedAttrFilter],
) -> Option<Vec<Entry>> {
    let mut entries = Vec::with_capacity(site.domain.len());
    let empty_attrs: Rc<[Rc<str>]> = Rc::from([]);

    for d in &site.domain {
        let value = d.value.trim();
        if value.is_empty() {
            continue;
        }

        let mut attr_keys: Vec<&str> = d
            .attribute
            .iter()
            .map(|a| a.key.trim())
            .filter(|k| !k.is_empty())
            .collect();

        if !matches_attr_filters(&attr_keys, filters) {
            continue;
        }

        let kind = match domain::Type::try_from(d.r#type).unwrap_or(domain::Type::Plain) {
            domain::Type::Plain => Kind::Domain(DomainKind::Keyword),
            domain::Type::Regex => Kind::Domain(DomainKind::Regex),
            domain::Type::RootDomain => Kind::Domain(DomainKind::Suffix),
            domain::Type::Full => Kind::Domain(DomainKind::Full),
        };

        let attrs = if attr_keys.is_empty() {
            Rc::clone(&empty_attrs)
        } else {
            attr_keys.sort_unstable();
            attr_keys.dedup();
            attr_keys.into_iter().map(Rc::<str>::from).collect()
        };

        entries.push(Entry {
            kind,
            value: Rc::from(value),
            attrs,
        });
    }

    let mut entries = FlatDomains::new(base, entries).into_vec();
    polish_redundant_domains(&mut entries);

    if entries.is_empty() {
        None
    } else {
        Some(entries)
    }
}

fn matches_attr_filters(attrs: &[&str], filters: &[OwnedAttrFilter]) -> bool {
    filters.iter().all(|filter| match filter {
        OwnedAttrFilter::Has(expected) => attrs.iter().any(|&a| a == expected),
        OwnedAttrFilter::Lacks(excluded) => attrs.iter().all(|&a| a != excluded),
    })
}

/// Mirror `domi`'s `flatten::polish`: drop unattributed `Full` / `Suffix` entries
/// already covered by a broader `Suffix` entry in the same set.
fn polish_redundant_domains(entries: &mut Vec<Entry>) {
    let suffix_domains: HashSet<Rc<str>> = entries
        .iter()
        .filter(|e| matches!(e.kind, Kind::Domain(DomainKind::Suffix)))
        .map(|e| Rc::clone(&e.value))
        .collect();

    entries.retain(|entry| match entry.kind {
        Kind::Domain(DomainKind::Regex) | Kind::Domain(DomainKind::Keyword) => true,
        Kind::Domain(DomainKind::Suffix) | Kind::Domain(DomainKind::Full) => {
            if !entry.attrs.is_empty() {
                return true;
            }
            is_not_redundant(entry, &suffix_domains)
        }
        Kind::Include => false,
    });
}

fn is_not_redundant(entry: &Entry, suffix_domains: &HashSet<Rc<str>>) -> bool {
    let mut domain = entry.value.as_ref();

    if matches!(entry.kind, Kind::Domain(DomainKind::Full)) && suffix_domains.contains(domain) {
        return false;
    }

    while let Some((_, rest)) = domain.split_once('.') {
        domain = rest;
        if suffix_domains.contains(domain) {
            return false;
        }
    }

    true
}

#[cfg(test)]
mod tests {
    use domi::{
        Entries,
        geosite::proto::{Domain, GeoSite, domain::Attribute},
    };

    use super::*;

    #[test]
    fn domi_rule_set_merges_deduplicates_and_reports_stats() {
        let first = Entries::parse("first", "domain:example.com\nfull:www.example.com");
        let second = Entries::parse("second", "domain:example.com @cn\nkeyword:example");
        let entries = first
            .flatten("first", None)
            .unwrap()
            .into_vec()
            .into_iter()
            .chain(second.flatten("second", None).unwrap().into_vec())
            .collect();

        let built = build_rule_set(entries, 2).unwrap();
        let value: serde_json::Value = serde_json::from_str(&built.json).unwrap();

        assert_eq!(value["version"], 2);
        assert_eq!(
            value["rules"][0]["domain_suffix"],
            serde_json::json!(["example.com"])
        );
        assert_eq!(
            value["rules"][0]["domain_keyword"],
            serde_json::json!(["example"])
        );
        assert_eq!(
            built.stats,
            RuleStats {
                domain: 0,
                domain_suffix: 1,
                domain_keyword: 1,
                domain_regex: 0,
            }
        );
        assert_eq!(built.stats.total(), 2);
    }

    #[test]
    fn extract_entries_skips_io_when_bases_is_empty() {
        let cfg = EffectiveConfig {
            entry_name: "combined".to_string(),
            depends: vec!["a".to_string()],
            url: None,
            input: None,
            download_enabled: false,
            bases: Vec::new(),
            output: Some(PathBuf::from("combined.json")),
            version: 2,
            attr_filters: Vec::new(),
        };

        let mut cache = GeositeCache::new(DownloadPolicy::Always);
        let entries = extract_entries(&cfg, &mut cache).unwrap();
        assert!(entries.is_empty());
    }

    #[test]
    fn parse_attr_filters_validates_syntax() {
        let filters = parse_attr_filters(&["has:cn".to_string(), "lacks:ads".to_string()]).unwrap();
        assert_eq!(filters.len(), 2);

        assert!(parse_attr_filters(&["invalid".to_string()]).is_err());
        assert!(parse_attr_filters(&["has:   ".to_string()]).is_err());
        assert!(parse_attr_filters(&["eq:cn".to_string()]).is_err());
    }

    #[test]
    fn direct_protobuf_extraction_handles_regex_special_chars_and_filters() {
        let site = GeoSite {
            country_code: "TEST-SITE".to_string(),
            domain: vec![
                Domain {
                    r#type: domain::Type::RootDomain as i32,
                    value: "example.com".to_string(),
                    attribute: vec![],
                },
                // Redundant subdomain without attributes should be pruned.
                Domain {
                    r#type: domain::Type::Full as i32,
                    value: "www.example.com".to_string(),
                    attribute: vec![],
                },
                // Regex containing '#' and spaces would break text-based parsing.
                Domain {
                    r#type: domain::Type::Regex as i32,
                    value: "^foo #bar baz$".to_string(),
                    attribute: vec![Attribute {
                        key: "cn".to_string(),
                        typed_value: None,
                    }],
                },
                Domain {
                    r#type: domain::Type::Plain as i32,
                    value: "ad-tracker".to_string(),
                    attribute: vec![Attribute {
                        key: "ads".to_string(),
                        typed_value: None,
                    }],
                },
            ],
        };

        let filters = parse_attr_filters(&["lacks:ads".to_string()]).unwrap();
        let entries = extract_site_entries(&site, "test-site", &filters).unwrap();
        let built = build_rule_set(entries, 2).unwrap();
        let value: serde_json::Value = serde_json::from_str(&built.json).unwrap();

        assert_eq!(
            value["rules"][0]["domain_suffix"],
            serde_json::json!(["example.com"])
        );
        assert!(value["rules"][0].get("domain").is_none());
        assert!(value["rules"][0].get("domain_keyword").is_none());
        assert_eq!(
            value["rules"][0]["domain_regex"],
            serde_json::json!(["^foo #bar baz$"])
        );
    }

    #[test]
    fn collect_bases_sorts_and_filters_case_insensitively() {
        let geosite = GeoSiteList {
            entry: vec![
                GeoSite {
                    country_code: "GOOGLE".to_string(),
                    domain: vec![Domain::default(), Domain::default()],
                },
                GeoSite {
                    country_code: "GEOLOCATION-CN".to_string(),
                    domain: vec![Domain::default()],
                },
                GeoSite {
                    country_code: "APPLE".to_string(),
                    domain: vec![],
                },
            ],
        };

        let all = collect_bases(&geosite, None);
        assert_eq!(
            all,
            vec![
                ("apple".to_string(), 0),
                ("geolocation-cn".to_string(), 1),
                ("google".to_string(), 2),
            ]
        );

        let filtered = collect_bases(&geosite, Some("GEO"));
        assert_eq!(filtered, vec![("geolocation-cn".to_string(), 1)]);
    }

    #[test]
    fn geosite_cache_respects_download_policy_and_rejects_url_conflicts() {
        let mut cache = GeositeCache::new(DownloadPolicy::Always);
        let path = PathBuf::from("geosite.dat");
        cache
            .downloaded
            .insert(path.clone(), "https://example.com/a.dat".to_string());

        let err = cache
            .get_or_load(&path, Some("https://example.com/b.dat"), true)
            .unwrap_err();
        assert!(err.to_string().contains("Conflicting download URLs"));

        // Never policy skips download even when URL is invalid, and fails on missing local file.
        let mut offline_cache = GeositeCache::new(DownloadPolicy::Never);
        let err = offline_cache
            .get_or_load(
                Path::new("/nonexistent/path/geosite.dat"),
                Some("http://127.0.0.1:1/unreachable.dat"),
                true,
            )
            .unwrap_err();
        assert!(err.to_string().contains("Failed to read geosite file"));
    }
}
