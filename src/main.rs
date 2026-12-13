mod config;
mod dag;
mod geosite;
mod io;

use std::{collections::HashMap, path::PathBuf};

use anyhow::{Context, Result};
use clap::{Args, Parser, Subcommand};
use domi::Entry;

use crate::{
    config::resolve_jobs,
    geosite::{
        DownloadPolicy, GeositeCache, build_rule_set, extract_entries, list_attrs, list_bases,
    },
    io::{ensure_parent_dir, write_file_atomic},
};

#[derive(Debug, Args, Clone)]
struct ConvertArgs {
    /// Path to the config file
    #[arg(long = "config")]
    config: Option<PathBuf>,

    /// Specific entry to run (can be repeated)
    #[arg(long = "entry")]
    entries: Vec<String>,

    /// Download policy for entries with a configured URL
    #[arg(long = "download", value_enum)]
    download: Option<DownloadPolicy>,

    /// Skip all downloads and read local input files only (alias for --download never)
    #[arg(long = "no-download", conflicts_with = "download")]
    no_download: bool,

    /// Validate config and compute rule stats without writing output JSON files
    #[arg(long = "dry-run")]
    dry_run: bool,

    /// Suppress build summary output
    #[arg(short = 'q', long = "quiet")]
    quiet: bool,
}

impl ConvertArgs {
    fn effective_download_policy(&self) -> DownloadPolicy {
        if self.no_download {
            DownloadPolicy::Never
        } else {
            self.download.unwrap_or(DownloadPolicy::Always)
        }
    }
}

#[derive(Debug, Args, Clone)]
struct ListAttrsArgs {
    /// Path to a GeoSite file
    #[arg(index = 1)]
    geosite: PathBuf,
}

#[derive(Debug, Args, Clone)]
struct ListBasesArgs {
    /// Path to a GeoSite file
    #[arg(index = 1)]
    geosite: PathBuf,

    /// Filter base names by case-insensitive substring
    #[arg(long = "filter")]
    filter: Option<String>,

    /// Show domain count next to each base name
    #[arg(long = "count")]
    count: bool,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// List available attribute tags from a GeoSite file
    ListAttrs(ListAttrsArgs),
    /// List available base (category) names from a GeoSite file
    ListBases(ListBasesArgs),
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

fn main() -> Result<()> {
    let cli = Cli::parse();
    match &cli.command {
        Some(Commands::ListAttrs(args)) => {
            for attr in list_attrs(&args.geosite)? {
                println!("{attr}");
            }
            Ok(())
        }
        Some(Commands::ListBases(args)) => {
            for (name, count) in list_bases(&args.geosite, args.filter.as_deref())? {
                if args.count {
                    println!("{name}\t{count}");
                } else {
                    println!("{name}");
                }
            }
            Ok(())
        }
        None => run_convert(&cli.convert),
    }
}

fn run_convert(args: &ConvertArgs) -> Result<()> {
    let jobs = resolve_jobs(args.config.as_deref(), &args.entries)?;
    let mut entries_map: HashMap<String, Vec<Entry>> = HashMap::new();
    let mut cache = GeositeCache::new(args.effective_download_policy());

    for job in &jobs {
        let mut final_entries = collect_depends_entries(&job.depends, &entries_map)?;
        final_entries.extend(extract_entries(job, &mut cache)?);

        entries_map.insert(job.entry_name.clone(), final_entries.clone());

        if let Some(output) = &job.output {
            let built = build_rule_set(final_entries, job.version)?;
            if !args.dry_run {
                let json_with_eol = format!("{}\n", built.json);
                ensure_parent_dir(output)?;
                write_file_atomic(output, json_with_eol.as_bytes())
                    .with_context(|| format!("Failed to write JSON file: {}", output.display()))?;
            }

            if !args.quiet {
                let tag = if args.dry_run { "dry-run" } else { "ok" };
                println!(
                    "[{tag}] {} -> {} ({})",
                    job.entry_name,
                    output.display(),
                    built.stats
                );
            }
        }
    }

    Ok(())
}

fn collect_depends_entries(
    depends: &[String],
    entries_map: &HashMap<String, Vec<Entry>>,
) -> Result<Vec<Entry>> {
    let mut all_entries = Vec::new();
    for dep in depends {
        let entries = entries_map
            .get(dep)
            .with_context(|| format!("Entry `{dep}` not found in depends"))?;
        all_entries.extend_from_slice(entries);
    }

    Ok(all_entries)
}
