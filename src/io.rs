use std::{fs, io::Write, path::Path, time::Duration};

use anyhow::{Context, Result};

const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(60);

/// Create parent directories for `path` if it has a non-empty parent.
pub(crate) fn ensure_parent_dir(path: &Path) -> Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .with_context(|| format!("Failed to create directory: {}", parent.display()))?;
    }
    Ok(())
}

/// Write `content` to a sibling temporary file and atomically replace `path`.
pub(crate) fn write_file_atomic(path: &Path, content: &[u8]) -> Result<()> {
    let file_name = path
        .file_name()
        .with_context(|| format!("Invalid file path: {}", path.display()))?;
    let mut tmp_name = file_name.to_os_string();
    tmp_name.push(format!(".tmp.{}", std::process::id()));
    let tmp_path = path.with_file_name(tmp_name);

    let write_res = (|| -> Result<()> {
        let mut file = fs::File::create(&tmp_path)
            .with_context(|| format!("Failed to create temporary file: {}", tmp_path.display()))?;
        file.write_all(content)
            .with_context(|| format!("Failed to write temporary file: {}", tmp_path.display()))?;
        file.flush()
            .with_context(|| format!("Failed to flush temporary file: {}", tmp_path.display()))?;
        fs::rename(&tmp_path, path)
            .with_context(|| format!("Failed to replace target file: {}", path.display()))?;
        Ok(())
    })();

    if write_res.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }

    write_res
}

/// Download `url` into `path` with a timeout and atomic file replacement.
pub(crate) fn download_file(url: &str, path: &Path) -> Result<()> {
    ensure_parent_dir(path)?;

    let client = reqwest::blocking::Client::builder()
        .timeout(DOWNLOAD_TIMEOUT)
        .build()
        .context("Failed to initialize HTTP client")?;

    let response = client
        .get(url)
        .send()
        .with_context(|| format!("Failed to download geosite: {url}"))?
        .error_for_status()
        .with_context(|| format!("Download geosite returned non-2xx status: {url}"))?;

    let bytes = response
        .bytes()
        .context("Failed to read download response body")?;

    write_file_atomic(path, bytes.as_ref())
        .with_context(|| format!("Failed to write geosite file: {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_file_atomic_creates_and_replaces_target_cleanly() {
        let base_dir = std::env::temp_dir().join(format!(
            "domi-cli-io-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let target = base_dir.join("nested").join("rules.json");

        ensure_parent_dir(&target).unwrap();
        write_file_atomic(&target, b"first").unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"first");

        write_file_atomic(&target, b"second").unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"second");

        // Ensure no temporary file is left behind in the target directory.
        let entries: Vec<_> = fs::read_dir(target.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(entries, vec![std::ffi::OsString::from("rules.json")]);

        let _ = fs::remove_dir_all(&base_dir);
    }
}
