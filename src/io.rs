use std::{fs, io::Write, path::Path};

use anyhow::{Context, Result};

pub(crate) fn download_geosite(url: &str, path: &Path) -> Result<()> {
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
