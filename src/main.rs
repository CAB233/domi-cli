mod config;
mod dag;
mod geosite;
mod io;

use std::{collections::HashMap, fs, path::PathBuf};

use anyhow::{Context, Result};
use clap::{Args, Parser, Subcommand};
use domi::Entry;

use crate::{
    config::resolve_jobs,
    geosite::{build_rule_set_json, list_attrs, run_one},
};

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

fn main() -> Result<()> {
    let cli = Cli::parse();
    match &cli.command {
        Some(Commands::ListAttrs(args)) => {
            for attr in list_attrs(&args.geosite)? {
                println!("{attr}");
            }
            Ok(())
        }
        None => {
            let jobs = resolve_jobs(cli.convert.config.as_deref(), &cli.convert.entries)?;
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
