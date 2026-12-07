use std::path::{Path, PathBuf};

use crate::downloader::{download_file, DownloadJob};

const MIN_JAVA_MAJOR: u32 = 25;
const JAVA_EXE: &str = if cfg!(target_os = "windows") { "java.exe" } else { "java" };
#[cfg(target_os = "linux")]
const ADOPTIUM_JRE_URL: &str = "https://api.adoptium.net/v3/binary/latest/25/ga/linux/x64/jre/hotspot/normal/eclipse";
#[cfg(target_os = "windows")]
const ADOPTIUM_JRE_URL: &str = "https://api.adoptium.net/v3/binary/latest/25/ga/windows/x64/jre/hotspot/normal/eclipse";
#[cfg(not(any(target_os = "linux", target_os = "windows")))]
const ADOPTIUM_JRE_URL: &str = "https://api.adoptium.net/v3/binary/latest/25/ga/linux/x64/jre/hotspot/normal/eclipse";

pub async fn ensure_java_25<F>(client: &reqwest::Client, runtime_dir: &Path, on_status: F) -> Result<PathBuf, String>
where
    F: Fn(&str) + Send + Sync + 'static,
{
    let java_dir = runtime_dir.join("java25");

    if let Some(bin) = find_java_binary(&java_dir, JAVA_EXE) {
        if let Some(major) = java_major(&bin).await {
            if major >= MIN_JAVA_MAJOR {
                on_status("using bundled temurin java");
                return Ok(bin);
            }
        }
    }

    if let Some(bin) = find_in_path(&["java", "java.exe"]) {
        if let Some(major) = java_major(&bin).await {
            if major >= MIN_JAVA_MAJOR {
                on_status("using system java");
                return Ok(bin);
            }
        }
    }

    on_status("downloading temurin 25 jre");
    let archive = runtime_dir.join("temurin25.archive");
    let job = DownloadJob {
        url: ADOPTIUM_JRE_URL.to_string(),
        dest: archive.clone(),
        expected_hash: None,
    };
    download_file(client, &job).await?;

    std::fs::create_dir_all(&java_dir).map_err(|e| format!("failed to create runtime dir {}: {e}", java_dir.display()))?;
    extract_archive(&archive, &java_dir)?;
    let _ = std::fs::remove_file(&archive);

    let bin = find_java_binary(&java_dir, JAVA_EXE)
        .ok_or_else(|| format!("java binary not found after temurin extraction in {}", java_dir.display()))?;
    make_executable(&bin)?;

    Ok(bin)
}

pub fn parse_java_major(version_output: &str) -> Option<u32> {
    let start = version_output.find('"')?;
    let rest = &version_output[start + 1..];
    let end = rest.find('"')?;
    let version = rest[..end].trim();
    let parts: Vec<&str> = version.split('.').map(|p| p.split('_').next().unwrap_or(p)).collect();
    let major = parts[0].parse::<u32>().ok()?;
    if major == 1 {
        let minor = parts.get(1)?.parse::<u32>().ok()?;
        return Some(minor);
    }
    Some(major)
}

async fn java_major(bin: &Path) -> Option<u32> {
    let mut cmd = tokio::process::Command::new(bin);
    cmd.arg("-version");
    #[cfg(target_os = "windows")]
    {
        cmd.creation_flags(0x0800_0000);
    }
    let output = cmd.output().await.ok()?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    parse_java_major(&format!("{stdout} {stderr}"))
}

fn find_java_binary(root: &Path, name: &str) -> Option<PathBuf> {
    let bin_dir = root.join("bin");
    if bin_dir.join(name).is_file() {
        return Some(bin_dir.join(name));
    }
    let entries = std::fs::read_dir(root).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if let Some(found) = find_java_binary(&path, name) {
                return Some(found);
            }
        }
    }
    None
}

fn find_in_path(candidates: &[&str]) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    let path_str = path_var.to_string_lossy().to_string();
    for dir in std::env::split_paths(&path_str) {
        for name in candidates {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

#[cfg(unix)]
fn make_executable(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    let metadata = std::fs::metadata(path).map_err(|e| e.to_string())?;
    let mut perms = metadata.permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(path, perms).map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(not(unix))]
fn make_executable(_path: &Path) -> Result<(), String> {
    Ok(())
}

#[cfg(target_os = "linux")]
fn extract_tar_gz(archive: &Path, dest: &Path) -> Result<(), String> {
    let file = std::fs::File::open(archive).map_err(|e| format!("failed to open {}: {e}", archive.display()))?;
    let gz = flate2::read::GzDecoder::new(file);
    let mut tar = tar::Archive::new(gz);
    tar.unpack(dest).map_err(|e| format!("failed to extract {}: {e}", archive.display()))
}

#[cfg(not(target_os = "linux"))]
fn extract_tar_gz(_archive: &Path, _dest: &Path) -> Result<(), String> {
    Err("unsupported platform".to_string())
}

#[cfg(target_os = "windows")]
fn extract_zip(archive: &Path, dest: &Path) -> Result<(), String> {
    let file = std::fs::File::open(archive).map_err(|e| format!("failed to open {}: {e}", archive.display()))?;
    let mut zip = zip::ZipArchive::new(file).map_err(|e| format!("failed to open {}: {e}", archive.display()))?;
    for index in 0..zip.len() {
        let mut entry = zip.by_index(index).map_err(|e| format!("failed to read {}: {e}", archive.display()))?;
        if entry.is_dir() {
            continue;
        }
        let name = entry.name().to_string();
        let out_path = dest.join(&name);
        if let Some(parent) = out_path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).map_err(|e| format!("failed to create directory {}: {e}", parent.display()))?;
            }
        }
        let mut out = std::fs::File::create(&out_path).map_err(|e| format!("failed to create {}: {e}", out_path.display()))?;
        std::io::copy(&mut entry, &mut out).map_err(|e| format!("failed to extract {}: {e}", archive.display()))?;
    }
    Ok(())
}

#[cfg(not(target_os = "windows"))]
fn extract_zip(_archive: &Path, _dest: &Path) -> Result<(), String> {
    Err("unsupported platform".to_string())
}

fn extract_archive(archive: &Path, dest: &Path) -> Result<(), String> {
    if cfg!(target_os = "linux") {
        extract_tar_gz(archive, dest)
    } else {
        extract_zip(archive, dest)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_java_major_version_25() {
        assert_eq!(parse_java_major("openjdk version \"25.0.1\""), Some(25));
    }

    #[test]
    fn parse_java_major_version_27() {
        assert_eq!(parse_java_major("openjdk version \"27.0.1.1\""), Some(27));
    }

    #[test]
    fn parse_java_major_version_1_8() {
        assert_eq!(parse_java_major("java version \"1.8.0_392\""), Some(8));
    }
}
