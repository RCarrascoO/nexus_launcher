#[cfg(target_os = "windows")]
use std::path::PathBuf;

use crate::downloader::{download_file, DownloadJob};

const RELEASES_API_URL: &str =
    "https://api.github.com/repos/RCarrascoO/nexus_launcher/releases/latest";

#[derive(Debug, Clone)]
pub struct UpdateInfo {
    pub latest_version: String,
    pub download_url: String,
}

pub fn current_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

pub fn parse_semver(tag: &str) -> (u32, u32, u32) {
    let clean = tag.trim().trim_start_matches(['v', 'V']);
    let mut parts = clean.split('.').map(|p| {
        p.split('-')
            .next()
            .and_then(|n| n.parse::<u32>().ok())
            .unwrap_or(0)
    });
    (
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
    )
}

pub async fn check_for_update(client: &reqwest::Client) -> Result<Option<UpdateInfo>, String> {
    let resp = client
        .get(RELEASES_API_URL)
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .map_err(|e| format!("No se pudo consultar actualizaciones: {}", e))?;

    if !resp.status().is_success() {
        return Err(format!("GitHub respondió HTTP {}", resp.status().as_u16()));
    }

    let json: serde_json::Value = resp
        .json()
        .await
        .map_err(|e| format!("Respuesta de release inválida: {}", e))?;

    let tag = json
        .get("tag_name")
        .and_then(|t| t.as_str())
        .ok_or("Release sin tag_name")?;

    if parse_semver(tag) <= parse_semver(current_version()) {
        return Ok(None);
    }

    let assets = json
        .get("assets")
        .and_then(|a| a.as_array())
        .ok_or("Release sin assets")?;

    #[cfg(target_os = "windows")]
    let asset_url = assets
        .iter()
        .filter_map(|a| {
            let name = a.get("name").and_then(|n| n.as_str())?;
            let url = a.get("browser_download_url").and_then(|u| u.as_str())?;
            name.ends_with(".exe").then(|| (name, url.to_string()))
        })
        .min_by_key(|(name, _)| !name.ends_with("windows-x64.exe"))
        .map(|(_, url)| url);

    #[cfg(not(target_os = "windows"))]
    let asset_url = assets.iter().find_map(|a| {
        let name = a.get("name").and_then(|n| n.as_str())?;
        let url = a.get("browser_download_url").and_then(|u| u.as_str())?;
        name.ends_with("linux-x86_64.tar.gz")
            .then(|| url.to_string())
    });

    match asset_url {
        Some(download_url) => Ok(Some(UpdateInfo {
            latest_version: tag.to_string(),
            download_url,
        })),
        None => Ok(None),
    }
}

pub async fn apply_update(client: &reqwest::Client, info: &UpdateInfo) -> Result<String, String> {
    let current_exe =
        std::env::current_exe().map_err(|e| format!("No se pudo ubicar el ejecutable: {}", e))?;
    let parent = current_exe
        .parent()
        .ok_or("Ruta de ejecutable inválida")?
        .to_path_buf();

    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::PermissionsExt;
        let archive_path = parent.join("nexus_launcher_update.tar.gz");
        download_file(
            client,
            &DownloadJob {
                url: info.download_url.clone(),
                dest: archive_path.clone(),
                expected_hash: None,
            },
        )
        .await?;

        let tmp_bin = parent.join("nexus_launcher.new");
        let file = std::fs::File::open(&archive_path)
            .map_err(|e| format!("Error abriendo tarball: {}", e))?;
        let gz = flate2::read::GzDecoder::new(file);
        let mut archive = tar::Archive::new(gz);
        let mut extracted = false;
        for entry in archive
            .entries()
            .map_err(|e| format!("Error leyendo tarball: {}", e))?
        {
            let mut entry = entry.map_err(|e| format!("Entrada inválida: {}", e))?;
            if let Ok(path) = entry.path() {
                if path.file_name().and_then(|n| n.to_str()) == Some("nexus_launcher") {
                    entry
                        .unpack(&tmp_bin)
                        .map_err(|e| format!("Error extrayendo binario: {}", e))?;
                    extracted = true;
                    break;
                }
            }
        }
        let _ = std::fs::remove_file(&archive_path);
        if !extracted {
            return Err("El paquete no contiene el binario nexus_launcher".to_string());
        }
        std::fs::set_permissions(&tmp_bin, std::fs::Permissions::from_mode(0o755))
            .map_err(|e| format!("Error aplicando permisos: {}", e))?;
        std::fs::rename(&tmp_bin, &current_exe)
            .map_err(|e| format!("Error reemplazando binario: {}", e))?;
    }

    #[cfg(target_os = "windows")]
    {
        if info.download_url.ends_with("setup-x64.exe") || info.download_url.contains("setup") {
            let setup_path = std::env::temp_dir().join("nexus_launcher-setup-x64.exe");
            download_file(
                client,
                &DownloadJob {
                    url: info.download_url.clone(),
                    dest: setup_path.clone(),
                    expected_hash: None,
                },
            )
            .await?;
            std::process::Command::new(&setup_path)
                .arg("/SILENT")
                .spawn()
                .map_err(|e| format!("No se pudo iniciar el instalador: {}", e))?;
            std::process::exit(0);
        }

        let new_exe = parent.join("nexus_launcher.exe.new");
        let old_exe: PathBuf = parent.join("nexus_launcher.exe.old");
        download_file(
            client,
            &DownloadJob {
                url: info.download_url.clone(),
                dest: new_exe.clone(),
                expected_hash: None,
            },
        )
        .await?;
        let _ = std::fs::remove_file(&old_exe);
        std::fs::rename(&current_exe, &old_exe)
            .map_err(|e| format!("No se pudo preparar reemplazo: {}", e))?;
        std::fs::rename(&new_exe, &current_exe)
            .map_err(|e| format!("No se pudo instalar nueva versión: {}", e))?;
    }

    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    let _ = (client, parent);

    Ok(format!(
        "Actualizado a {} — cierra y vuelve a abrir Nexus Launcher.",
        info.latest_version
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_semver_tags() {
        assert!(parse_semver("v0.2.0") > parse_semver("0.1.0"));
        assert!(parse_semver("v1.0.0") > parse_semver("v0.9.9"));
        assert_eq!(parse_semver("v0.2.0"), parse_semver("0.2.0"));
    }
}
