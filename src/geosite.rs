use std::{
    collections::{BTreeSet, HashMap},
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail};
use domi::{
    AttrFilter, Entries, Entry, FlatDomains,
    geosite::proto::{GeoSiteList, domain},
    srs::{Rule, RuleSet},
};
use prost::Message;

use crate::{config::EffectiveConfig, io::download_file};

#[derive(Debug)]
enum OwnedAttrFilter {
    Has(String),
    Lacks(String),
}

/// Per-run cache to avoid redundant downloads and protobuf decodes across entries.
#[derive(Default)]
pub(crate) struct GeositeCache {
    downloaded: HashMap<PathBuf, String>,
    loaded: HashMap<PathBuf, GeoSiteList>,
}

impl GeositeCache {
    pub(crate) fn get_or_load(
        &mut self,
        input: &Path,
        url: Option<&str>,
        download_enabled: bool,
    ) -> Result<&GeoSiteList> {
        if download_enabled {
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
        let text = build_domi_text_for_base(geosite, base)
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

pub(crate) fn build_rule_set_json(entries: Vec<Entry>, version: u8) -> Result<String> {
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

        let mut cache = GeositeCache::default();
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
    fn geosite_cache_rejects_conflicting_download_urls() {
        let mut cache = GeositeCache::default();
        let path = PathBuf::from("geosite.dat");
        cache
            .downloaded
            .insert(path.clone(), "https://example.com/a.dat".to_string());

        let err = cache
            .get_or_load(&path, Some("https://example.com/b.dat"), true)
            .unwrap_err();
        assert!(err.to_string().contains("Conflicting download URLs"));
    }
}
