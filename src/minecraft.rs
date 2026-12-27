use std::collections::{HashSet, VecDeque};
use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::config::{
    AppConfig, DEFAULT_SERVER_ADDRESS, ProfileTier, effective_data_dir, effective_ram_mb, offline_uuid,
    total_ram_mb, validate_nickname,
};
use crate::crash_handler::{CrashDiagnosis, diagnose_minecraft_crash};
use crate::downloader::{DownloadJob, HashKind, build_http_client, download_batch, download_file};
use crate::java::ensure_java_25;
use crate::manifest::{ModEntry, RemoteManifest, select_mods_for_config};

const VERSION_MANIFEST_URL: &str = "https://piston-meta.mojang.com/mc/game/version_manifest_v2.json";
const FABRIC_META_BASE_URL: &str = "https://meta.fabricmc.net/v2";
const RESOURCES_BASE_URL: &str = "https://resources.download.minecraft.net";
const DEFAULT_FABRIC_MAVEN_URL: &str = "https://maven.fabricmc.net/";
const MAX_LOG_LINES: usize = 80;

#[derive(Debug, Clone)]
pub struct LaunchProgress {
    pub stage: String,
    pub percent: f32, // Strictly 0.0 ..= 1.0
    pub running: bool,
}

#[derive(Debug, Clone)]
pub enum LaunchOutcome {
    ExitedCleanly,
    Crashed(CrashDiagnosis),
}

fn ensure_dir(path: &Path) -> Result<(), String> {
    std::fs::create_dir_all(path)
        .map_err(|e| format!("No se pudo crear directorio {}: {}", path.display(), e))
}

fn current_mojang_os() -> &'static str {
    if cfg!(target_os = "windows") {
        "windows"
    } else if cfg!(target_os = "macos") {
        "osx"
    } else {
        "linux"
    }
}

fn current_mojang_arch() -> &'static str {
    if cfg!(target_arch = "x86_64") {
        "x86_64"
    } else if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        "x86"
    }
}

pub fn mojang_library_allowed(lib: &serde_json::Value, os_name: &str, arch_name: &str) -> bool {
    let rules = match lib.get("rules").and_then(|r| r.as_array()) {
        Some(rules) if !rules.is_empty() => rules,
        _ => return true,
    };

    // Mojang spec: if rules exist, default is disallowed until an allow rule matches
    let mut allowed = false;
    for rule in rules {
        let action = rule.get("action").and_then(|a| a.as_str()).unwrap_or("allow");
        let mut matches = true;

        if let Some(os) = rule.get("os").and_then(|o| o.as_object()) {
            if let Some(req_os) = os.get("name").and_then(|v| v.as_str()) {
                if req_os != os_name {
                    matches = false;
                }
            }
            if let Some(req_arch) = os.get("arch").and_then(|v| v.as_str()) {
                if req_arch != arch_name && !(req_arch == "x64" && arch_name == "x86_64") {
                    matches = false;
                }
            }
        }

        if matches {
            allowed = action == "allow";
        }
    }
    allowed
}

/// Converts Maven coordinate `group:artifact:version[:classifier]` to relative path `g/r/o/u/p/artifact/version/artifact-version[-classifier].jar`.
pub fn maven_coord_to_path(coord: &str) -> Option<(String, String)> {
    let parts: Vec<&str> = coord.split(':').collect();
    if parts.len() < 3 {
        return None;
    }
    let group_key = format!("{}:{}", parts[0], parts[1]);
    let group_path = parts[0].replace('.', "/");
    let artifact = parts[1];
    let version = parts[2];
    let jar_name = if let Some(classifier) = parts.get(3) {
        format!("{}-{}-{}.jar", artifact, version, classifier)
    } else {
        format!("{}-{}.jar", artifact, version)
    };
    Some((
        group_key,
        format!("{}/{}/{}/{}", group_path, artifact, version, jar_name),
    ))
}

fn spawn_line_drainer<R: std::io::Read + Send + 'static>(
    reader: R,
    log_tail: Arc<Mutex<VecDeque<String>>>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let buf = std::io::BufReader::new(reader);
        for line in buf.lines().map_while(Result::ok) {
            if let Ok(mut tail) = log_tail.lock() {
                if tail.len() >= MAX_LOG_LINES {
                    tail.pop_front();
                }
                tail.push_back(line);
            }
        }
    })
}

pub async fn prepare_and_launch<F>(
    cfg: AppConfig,
    manifest: RemoteManifest,
    on_progress: F,
) -> Result<LaunchOutcome, String>
where
    F: Fn(LaunchProgress) + Send + Sync + Clone + 'static,
{
    let emit = |stage: String, percent: f32, running: bool| {
        on_progress(LaunchProgress {
            stage,
            percent: percent.clamp(0.0, 1.0),
            running,
        });
    };

    // Step 1: Validate nickname & compute offline UUID
    let nick = validate_nickname(&cfg.nickname)?;
    let uuid = offline_uuid(&nick);

    // Step 2: Prepare isolated directory tree (INV-10)
    let base = effective_data_dir(&cfg);
    let runtime_dir = base.join("runtime");
    let libraries_dir = base.join("libraries");
    let assets_dir = base.join("assets");
    let versions_dir = base.join("versions");
    let game_dir = base.join("instance");
    let mods_dir = game_dir.join("mods");
    let shaderpacks_dir = game_dir.join("shaderpacks");
    let resourcepacks_dir = game_dir.join("resourcepacks");
    let mod_cache_dir = base.join("mod_cache");

    for dir in [
        &base,
        &runtime_dir,
        &libraries_dir,
        &assets_dir,
        &assets_dir.join("indexes"),
        &assets_dir.join("objects"),
        &versions_dir,
        &game_dir,
        &mods_dir,
        &shaderpacks_dir,
        &resourcepacks_dir,
        &mod_cache_dir,
    ] {
        ensure_dir(dir)?;
    }

    let client = build_http_client()?;

    // Step 3: Ensure Java 25
    emit("Verificando Java 25...".to_string(), 0.05, false);
    let op_java = on_progress.clone();
    let java_bin = ensure_java_25(&client, &runtime_dir, move |msg: &str| {
        op_java(LaunchProgress {
            stage: format!("Java 25: {}", msg),
            percent: 0.08,
            running: false,
        });
    })
    .await?;

    let mc_ver = manifest.minecraft_version.clone();
    let fabric_loader = manifest.fabric_loader.clone();

    // Step 4: Download/cache Mojang version manifest & version JSON
    emit(format!("Consultando Mojang {}...", mc_ver), 0.12, false);
    let version_manifest_path = versions_dir.join("version_manifest_v2.json");
    if version_manifest_path.is_dir() {
        let _ = std::fs::remove_dir_all(&version_manifest_path);
    }
    download_file(
        &client,
        &DownloadJob {
            url: VERSION_MANIFEST_URL.to_string(),
            dest: version_manifest_path.clone(),
            expected_hash: None,
        },
    )
    .await?;

    let version_manifest: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(&version_manifest_path)
            .map_err(|e| format!("Error leyendo version_manifest_v2.json: {}", e))?,
    )
    .map_err(|e| format!("JSON inválido en version_manifest_v2.json: {}", e))?;

    let version_entry = version_manifest
        .get("versions")
        .and_then(|v| v.as_array())
        .and_then(|arr| {
            arr.iter()
                .find(|v| v.get("id").and_then(|i| i.as_str()) == Some(mc_ver.as_str()))
        })
        .ok_or_else(|| format!("Versión {} no encontrada en Mojang", mc_ver))?;

    let version_json_url = version_entry
        .get("url")
        .and_then(|u| u.as_str())
        .ok_or("Falta URL de versión en Mojang")?
        .to_string();
    let version_json_sha1 = version_entry
        .get("sha1")
        .and_then(|s| s.as_str())
        .map(|s| s.to_string());

    let version_json_dir = versions_dir.join(&mc_ver);
    ensure_dir(&version_json_dir)?;
    let version_json_path = version_json_dir.join(format!("{}.json", mc_ver));
    download_file(
        &client,
        &DownloadJob {
            url: version_json_url,
            dest: version_json_path.clone(),
            expected_hash: version_json_sha1.map(|h| (HashKind::Sha1, h)),
        },
    )
    .await?;

    let version_json: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(&version_json_path)
            .map_err(|e| format!("Error leyendo {}.json: {}", mc_ver, e))?,
    )
    .map_err(|e| format!("JSON inválido en {}.json: {}", mc_ver, e))?;

    let asset_index_obj = version_json
        .get("assetIndex")
        .ok_or("Falta assetIndex en JSON de Mojang")?;
    let asset_index_id = asset_index_obj
        .get("id")
        .and_then(|i| i.as_str())
        .ok_or("Falta assetIndex.id")?
        .to_string();
    let asset_index_url = asset_index_obj
        .get("url")
        .and_then(|u| u.as_str())
        .ok_or("Falta assetIndex.url")?
        .to_string();
    let asset_index_sha1 = asset_index_obj
        .get("sha1")
        .and_then(|s| s.as_str())
        .map(|s| s.to_string());

    let client_dl = version_json
        .get("downloads")
        .and_then(|d| d.get("client"))
        .ok_or("Falta downloads.client")?;
    let client_url = client_dl
        .get("url")
        .and_then(|u| u.as_str())
        .ok_or("Falta client.url")?
        .to_string();
    let client_sha1 = client_dl
        .get("sha1")
        .and_then(|s| s.as_str())
        .ok_or("Falta client.sha1")?
        .to_string();
    let client_jar_path = version_json_dir.join(format!("{}.jar", mc_ver));

    // Step 5: Download/cache Fabric Meta profile JSON
    emit(format!("Consultando Fabric Loader {}...", fabric_loader), 0.18, false);
    let fabric_profile_path = versions_dir.join(format!("fabric-{}-{}.json", fabric_loader, mc_ver));
    download_file(
        &client,
        &DownloadJob {
            url: format!(
                "{}/versions/loader/{}/{}/profile/json",
                FABRIC_META_BASE_URL, mc_ver, fabric_loader
            ),
            dest: fabric_profile_path.clone(),
            expected_hash: None,
        },
    )
    .await?;

    let fabric_profile: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(&fabric_profile_path)
            .map_err(|e| format!("Error leyendo perfil Fabric: {}", e))?,
    )
    .map_err(|e| format!("JSON inválido en perfil Fabric: {}", e))?;

    let fabric_main_class = fabric_profile
        .get("mainClass")
        .and_then(|m| m.as_str())
        .unwrap_or("net.fabricmc.loader.impl.launch.knot.KnotClient")
        .to_string();

    // Step 6: Resolve Fabric + Mojang libraries (Fabric takes precedence on group:artifact)
    let mut jobs: Vec<DownloadJob> = Vec::new();
    let mut cp_ordered: Vec<PathBuf> = Vec::new();
    let mut seen_coords: HashSet<String> = HashSet::new();

    if let Some(fabric_libs) = fabric_profile.get("libraries").and_then(|l| l.as_array()) {
        for lib in fabric_libs {
            let Some(coord) = lib.get("name").and_then(|n| n.as_str()) else {
                continue;
            };
            let Some((group_key, rel_path)) = maven_coord_to_path(coord) else {
                continue;
            };
            let base_url = lib
                .get("url")
                .and_then(|u| u.as_str())
                .unwrap_or(DEFAULT_FABRIC_MAVEN_URL);
            let full_url = if base_url.ends_with('/') {
                format!("{}{}", base_url, rel_path)
            } else {
                format!("{}/{}", base_url, rel_path)
            };
            let sha1 = lib.get("sha1").and_then(|s| s.as_str()).map(|s| s.to_string());
            let dest = libraries_dir.join(&rel_path);
            jobs.push(DownloadJob {
                url: full_url,
                dest: dest.clone(),
                expected_hash: sha1.map(|h| (HashKind::Sha1, h)),
            });
            seen_coords.insert(group_key);
            cp_ordered.push(dest);
        }
    }

    let os_name = current_mojang_os();
    let arch_name = current_mojang_arch();
    if let Some(libs) = version_json.get("libraries").and_then(|l| l.as_array()) {
        for lib in libs {
            if !mojang_library_allowed(lib, os_name, arch_name) {
                continue;
            }
            let Some(coord) = lib.get("name").and_then(|n| n.as_str()) else {
                continue;
            };
            // Avoid duplicate ASM/libraries already provided by Fabric
            let parts: Vec<&str> = coord.split(':').collect();
            if parts.len() == 3 {
                let gk = format!("{}:{}", parts[0], parts[1]);
                if seen_coords.contains(&gk) {
                    continue;
                }
            }
            let Some(artifact) = lib.get("downloads").and_then(|d| d.get("artifact")) else {
                continue;
            };
            let Some(rel_path) = artifact.get("path").and_then(|p| p.as_str()) else {
                continue;
            };
            let Some(url) = artifact.get("url").and_then(|u| u.as_str()) else {
                continue;
            };
            let sha1 = artifact
                .get("sha1")
                .and_then(|s| s.as_str())
                .map(|s| s.to_string());
            let dest = libraries_dir.join(rel_path);
            jobs.push(DownloadJob {
                url: url.to_string(),
                dest: dest.clone(),
                expected_hash: sha1.map(|h| (HashKind::Sha1, h)),
            });
            cp_ordered.push(dest);
        }
    }

    // Add Minecraft client.jar last in classpath
    jobs.push(DownloadJob {
        url: client_url,
        dest: client_jar_path.clone(),
        expected_hash: Some((HashKind::Sha1, client_sha1)),
    });
    cp_ordered.push(client_jar_path);

    let op_libs = on_progress.clone();
    download_batch(&client, jobs, 4, move |done, total| {
        let ratio = if total == 0 { 1.0 } else { done as f32 / total as f32 };
        op_libs(LaunchProgress {
            stage: format!("Verificando cliente y librerías ({}/{})...", done, total),
            percent: 0.20 + ratio * 0.35,
            running: false,
        });
    })
    .await?;

    // Step 7: Download/cache Asset Index & missing asset objects (Mojang map format!)
    emit("Verificando índice de recursos (assets)...".to_string(), 0.56, false);
    let asset_index_path = assets_dir.join("indexes").join(format!("{}.json", asset_index_id));
    download_file(
        &client,
        &DownloadJob {
            url: asset_index_url,
            dest: asset_index_path.clone(),
            expected_hash: asset_index_sha1.map(|h| (HashKind::Sha1, h)),
        },
    )
    .await?;

    let asset_index: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(&asset_index_path)
            .map_err(|e| format!("Error leyendo asset index: {}", e))?,
    )
    .map_err(|e| format!("JSON inválido en asset index: {}", e))?;

    let mut seen_hashes: HashSet<String> = HashSet::new();
    let mut asset_jobs: Vec<DownloadJob> = Vec::new();
    if let Some(objects) = asset_index.get("objects").and_then(|o| o.as_object()) {
        for (_name, meta) in objects {
            if let Some(hash) = meta.get("hash").and_then(|h| h.as_str()) {
                if hash.len() >= 2 && seen_hashes.insert(hash.to_string()) {
                    let prefix = &hash[..2];
                    let dest = assets_dir.join("objects").join(prefix).join(hash);
                    // Fast skip if file already exists with expected size
                    let expected_size = meta.get("size").and_then(|s| s.as_u64());
                    let already_ok = match (std::fs::metadata(&dest), expected_size) {
                        (Ok(m), Some(sz)) => m.len() == sz,
                        (Ok(m), None) => m.len() > 0,
                        _ => false,
                    };
                    if !already_ok {
                        asset_jobs.push(DownloadJob {
                            url: format!("{}/{}/{}", RESOURCES_BASE_URL, prefix, hash),
                            dest,
                            expected_hash: Some((HashKind::Sha1, hash.to_string())),
                        });
                    }
                }
            }
        }
    }

    if !asset_jobs.is_empty() {
        let op_assets = on_progress.clone();
        download_batch(&client, asset_jobs, 6, move |done, total| {
            let ratio = if total == 0 { 1.0 } else { done as f32 / total as f32 };
            op_assets(LaunchProgress {
                stage: format!("Descargando recursos de Minecraft ({}/{})...", done, total),
                percent: 0.58 + ratio * 0.30,
                running: false,
            });
        })
        .await?;
    }

    // Step 8: Strict profile sync backed by SHA-256 mod_cache/ (zero custom mods, clean High <-> Low-End switching)
    emit("Sincronizando archivos del perfil...".to_string(), 0.90, false);
    let selected_entries = select_mods_for_config(&manifest, cfg.profile, cfg.custom_base);

    // Download any missing artifacts into shared content-addressed mod_cache/ once
    let mut cache_jobs: Vec<DownloadJob> = Vec::new();
    for entry in &selected_entries {
        if entry.url.trim().is_empty() {
            continue;
        }
        let cache_dest = mod_cache_path(&mod_cache_dir, entry);
        cache_jobs.push(DownloadJob {
            url: entry.url.clone(),
            dest: cache_dest,
            expected_hash: if entry.sha256.is_empty() {
                None
            } else {
                Some((HashKind::Sha256, entry.sha256.clone()))
            },
        });
    }

    if !cache_jobs.is_empty() {
        let op_mods = on_progress.clone();
        download_batch(&client, cache_jobs, 4, move |done, total| {
            let ratio = if total == 0 { 1.0 } else { done as f32 / total as f32 };
            op_mods(LaunchProgress {
                stage: format!("Descargando contenido del perfil ({}/{})...", done, total),
                percent: 0.90 + ratio * 0.06,
                running: false,
            });
        })
        .await?;
    }

    // Apply strict sync across mods/, shaderpacks/, resourcepacks/
    // Removes any unmanaged .jar / leftover custom dir / files from previous profiles
    sync_profile_directories(&game_dir, &mod_cache_dir, &selected_entries, cfg.shaders_enabled)?;

    // Step 9: Build JVM + Game args (INV-5, INV-11)
    let requested_ram = if cfg.profile == ProfileTier::Custom {
        cfg.custom_ram_mb
    } else {
        cfg.profile.default_ram_mb()
    };
    let (xms, xmx) = effective_ram_mb(requested_ram, total_ram_mb());

    let cp_sep = if cfg!(target_os = "windows") { ";" } else { ":" };
    let classpath = cp_ordered
        .iter()
        .map(|p| p.to_string_lossy())
        .collect::<Vec<_>>()
        .join(cp_sep);

    let mut jvm_args: Vec<String> = vec![
        format!("-Xms{}M", xms),
        format!("-Xmx{}M", xmx),
        "--sun-misc-unsafe-memory-access=allow".to_string(),
        "--enable-native-access=ALL-UNNAMED".to_string(),
        "-DFabricMcEmu= net.minecraft.client.main.Main ".to_string(),
    ];

    if cfg!(target_os = "windows") {
        jvm_args.push(
            "-XX:HeapDumpPath=MojangTricksIntelDriversForPerformance_javaw.exe_minecraft.exe.heapdump"
                .to_string(),
        );
    }

    // Optional extra JVM args for Custom profile (sanitized split_whitespace)
    if cfg.profile == ProfileTier::Custom && !cfg.custom_jvm_args.trim().is_empty() {
        for arg in cfg.custom_jvm_args.split_whitespace() {
            if arg.starts_with('-') && !arg.starts_with("-Xms") && !arg.starts_with("-Xmx") {
                jvm_args.push(arg.to_string());
            }
        }
    }

    // Use ZGC instead of Java's default G1GC: Distant Horizons stops logging
    // "G1 Garbage collector detected" and GC pauses stop causing frame stutter.
    // Added after custom args so a stray -XX:+UseG1GC cannot override it.
    jvm_args.push("-XX:+UseZGC".to_string());

    jvm_args.push("-cp".to_string());
    jvm_args.push(classpath);
    jvm_args.push(fabric_main_class);

    let mut game_args: Vec<String> = vec![
        "--username".to_string(),
        nick,
        "--version".to_string(),
        format!("fabric-loader-{}-{}", fabric_loader, mc_ver),
        "--gameDir".to_string(),
        game_dir.to_string_lossy().to_string(),
        "--assetsDir".to_string(),
        assets_dir.to_string_lossy().to_string(),
        "--assetIndex".to_string(),
        asset_index_id,
        "--uuid".to_string(),
        uuid,
        "--accessToken".to_string(),
        "0".to_string(),
        "--userType".to_string(),
        "legacy".to_string(),
        "--versionType".to_string(),
        "release".to_string(),
    ];

    // No pasar --quickPlayMultiplayer para aterrizar siempre en el menú principal navideño
    // (NexusTitleScreen); su botón JUGAR conecta directo al servidor.
    let _server_addr = if cfg.server_address.trim().is_empty() {
        DEFAULT_SERVER_ADDRESS
    } else {
        cfg.server_address.trim()
    };

    // Step 10: Launch Minecraft outside Slint UI thread with concurrent stdout/stderr drain (INV-6, INV-7)
    emit(
        format!("Jugando Minecraft {} (Fabric {})...", mc_ver, fabric_loader),
        1.0,
        true,
    );

    let outcome = tokio::task::spawn_blocking(move || -> Result<LaunchOutcome, String> {
        let mut cmd = std::process::Command::new(&java_bin);
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        cmd.args(&jvm_args)
            .args(&game_args)
            .current_dir(&game_dir)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("No se pudo iniciar Java ({}): {}", java_bin.display(), e))?;

        let log_tail: Arc<Mutex<VecDeque<String>>> =
            Arc::new(Mutex::new(VecDeque::with_capacity(MAX_LOG_LINES)));
        let t_out = child.stdout.take().map(|r| spawn_line_drainer(r, log_tail.clone()));
        let t_err = child.stderr.take().map(|r| spawn_line_drainer(r, log_tail.clone()));

        let status = child
            .wait()
            .map_err(|e| format!("Error esperando proceso de Minecraft: {}", e))?;

        if let Some(h) = t_out {
            let _ = h.join();
        }
        if let Some(h) = t_err {
            let _ = h.join();
        }

        if status.success() {
            Ok(LaunchOutcome::ExitedCleanly)
        } else {
            let code = status.code().unwrap_or(-1);
            let tail: Vec<String> = log_tail
                .lock()
                .map(|q| q.iter().cloned().collect())
                .unwrap_or_default();
            Ok(LaunchOutcome::Crashed(diagnose_minecraft_crash(code, &tail)))
        }
    })
    .await
    .map_err(|e| format!("Error en tarea de lanzamiento: {}", e))??;

    Ok(outcome)
}

fn mod_cache_path(cache_dir: &Path, entry: &ModEntry) -> PathBuf {
    let key = if entry.sha256.is_empty() {
        entry.filename.clone()
    } else {
        format!("{}_{}", &entry.sha256[..entry.sha256.len().min(16)], entry.filename)
    };
    cache_dir.join(key)
}

fn allowed_target_dir(dir: &str) -> &'static str {
    match dir {
        "shaderpacks" => "shaderpacks",
        "resourcepacks" => "resourcepacks",
        "config" => "config",
        "config/punchy" => "config/punchy",
        _ => "mods",
    }
}

fn apply_iris_shader_setting(properties: &str, enabled: bool, shader_zip: Option<&str>) -> String {
    let mut lines: Vec<String> = properties.lines().map(str::to_owned).collect();
    // enableShaders is always written explicitly (true/false) so the file is never ambiguous.
    let enable_line = if enabled { "enableShaders=true" } else { "enableShaders=false" };
    if let Some(line) = lines.iter_mut().find(|line| line.starts_with("enableShaders=")) {
        *line = enable_line.to_owned();
    } else {
        lines.push(enable_line.to_owned());
    }
    if let Some(zip) = shader_zip {
        let value = format!("shaderPack={zip}");
        if let Some(line) = lines.iter_mut().find(|line| line.starts_with("shaderPack=")) {
            if line.trim() == "shaderPack=" { *line = value; }
        } else {
            lines.push(value);
        }
    } else {
        // No shaderpack selected (toggle off, or profile without shaders): drop any shaderPack line.
        lines.retain(|line| !line.starts_with("shaderPack="));
    }
    format!("{}\n", lines.join("\n"))
}

/// Strictly synchronizes `mods/`, `shaderpacks/`, and `resourcepacks/` against the active profile.
/// - Removes any unmanaged `.jar`/file (and legacy `mods/custom/`) so profile switches (`High <-> Low-End`)
///   never leave orphan mods or cause conflicts, and players cannot inject external mods.
/// - Copies active profile files from shared `mod_cache/` without re-downloading.
pub fn sync_profile_directories(
    game_dir: &Path,
    mod_cache_dir: &Path,
    selected: &[ModEntry],
    shaders_enabled: bool,
) -> Result<(), String> {
    // Clean up any legacy custom/ subfolder or mirror state
    let legacy_custom = game_dir.join("mods").join("custom");
    if legacy_custom.exists() {
        let _ = std::fs::remove_dir_all(&legacy_custom);
    }
    let _ = std::fs::remove_file(game_dir.join("mirrored_custom_mods.json"));

    let managed_dirs = ["mods", "shaderpacks", "resourcepacks"];
    for subdir in managed_dirs {
        let dir_path = game_dir.join(subdir);
        ensure_dir(&dir_path)?;

        let expected_files: HashSet<&str> = selected
            .iter()
            .filter(|e| allowed_target_dir(&e.target_dir) == subdir)
            .map(|e| e.filename.as_str())
            .collect();

        // Remove any file or directory not in the active profile manifest
        if let Ok(entries) = std::fs::read_dir(&dir_path) {
            for item in entries.flatten() {
                let path = item.path();
                let name = item.file_name();
                let name_str = name.to_string_lossy();
                if path.is_dir() {
                    let _ = std::fs::remove_dir_all(&path);
                } else if !expected_files.contains(name_str.as_ref()) {
                    let _ = std::fs::remove_file(&path);
                }
            }
        }
    }

    // Materialize active profile files from shared mod_cache/
    for entry in selected {
        let subdir = allowed_target_dir(&entry.target_dir);
        let dest = game_dir.join(subdir).join(&entry.filename);
        if let Some(parent) = dest.parent() {
            ensure_dir(parent)?;
        }
        let cached = mod_cache_path(mod_cache_dir, entry);
        if !cached.is_file() {
            continue;
        }
        let needs_copy = match (std::fs::metadata(&dest), std::fs::metadata(&cached)) {
            (Ok(d), Ok(c)) => d.len() != c.len(),
            _ => true,
        };
        if needs_copy {
            std::fs::copy(&cached, &dest).map_err(|e| {
                format!(
                    "No se pudo copiar {} desde caché a {}: {}",
                    entry.filename,
                    dest.display(),
                    e
                )
            })?;
        }
    }

    // Apply the user's shader activation toggle (config field `shaders_enabled`) to
    // instance/config/iris.properties on every launch. When the toggle is on and the
    // active profile ships a shaderpack, enableShaders=true + shaderPack=<zip>;
    // otherwise enableShaders=false and no shaderPack line.
    let shader_zip_opt = selected
        .iter()
        .find(|entry| entry.target_dir == "shaderpacks" && entry.filename.ends_with(".zip"))
        .map(|entry| entry.filename.clone());
    let iris_path = game_dir.join("config/iris.properties");
    ensure_dir(iris_path.parent().unwrap_or(&game_dir))?;
    let properties = match std::fs::read_to_string(&iris_path) {
        Ok(properties) => properties,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(format!("No se pudo leer {}: {}", iris_path.display(), error)),
    };
    let updated = apply_iris_shader_setting(
        &properties,
        shaders_enabled,
        if shaders_enabled { shader_zip_opt.as_deref() } else { None },
    );
    std::fs::write(&iris_path, updated)
        .map_err(|error| format!("No se pudo escribir {}: {}", iris_path.display(), error))?;

    // Minecraft aplica resourcePacks de izquierda (menor prioridad) a derecha (mayor prioridad).
    let mut packs = vec!["vanilla".to_string()];
    let preferred = [
        // 1. UI / utilidades (low-end -> todos los perfiles)
        "SodiumTranslations.zip",
        "ChatReportingHelper.zip",
        "Mod Menu Helper.zip",
        "§6Immersive§8_§6Interfaces§8.zip",
        // 2. Contenido y mundo base (core + low-end -> todos los perfiles)
        "reimagined_incendium_textures-v1.1.zip",
        "Fancy Crops v1.3.zip",
        "LowOnFire v26.2§8.zip",
        // 3. Ítems 3D y mejoras visuales (medium -> Medium y High)
        "3D Handheld Lanterns and Torches.zip",
        "Luminous Lanterns.zip",
        "Just 3D Potions 1.2.zip",
        "3D Bow & Arrow.zip",
        "Refined Buckets 3.0.zip",
        "Refined Totem.zip",
        "Animated 3D Wind Charge [1.1].zip",
        "Punched Backpacks.zip",
        // 4. Animaciones (FA+Player debe ir DESPUÉS de FreshAnimations)
        "FreshAnimations_v1.11.2_26.1+.zip",
        "FA+Player-v1.1.zip",
    ];
    let punchy_addons = [
        "HyperPunchy-v2.8.zip",
        "zMezo's Punchy v0.3.zip",
    ];
    let disabled_packs = [
        "Punchy Fix Swimming.zip",
    ];
    let top_packs = [
        "Sparkles_v1.1.12.zip",
    ];
    let resourcepacks: Vec<&ModEntry> = selected
        .iter()
        .filter(|entry| entry.target_dir == "resourcepacks")
        .collect();

    for filename in preferred {
        if resourcepacks.iter().any(|entry| entry.filename == filename) {
            packs.push(format!("file/{filename}"));
        }
        if filename == "Mod Menu Helper.zip"
            && selected.iter().any(|entry| entry.filename.to_lowercase().starts_with("continuity")) {
            packs.push("continuity:glass_pane_culling_fix".to_string());
            packs.push("continuity:default".to_string());
        }
    }
    if selected.iter().any(|entry| entry.filename.to_lowercase().starts_with("punchy")) {
        packs.push("punchy:punchy".to_string());
    }
    for filename in punchy_addons {
        if resourcepacks.iter().any(|entry| entry.filename == filename) {
            packs.push(format!("file/{filename}"));
        }
    }
    for entry in &resourcepacks {
        if disabled_packs.contains(&entry.filename.as_str())
            || top_packs.contains(&entry.filename.as_str())
        {
            continue;
        }
        let pack = format!("file/{}", entry.filename);
        if !packs.contains(&pack) {
            packs.push(pack);
        }
    }
    for filename in top_packs {
        if resourcepacks.iter().any(|entry| entry.filename == filename) {
            packs.push(format!("file/{filename}"));
        }
    }
    if selected
        .iter()
        .any(|entry| entry.filename.to_lowercase().starts_with("interactivestuff"))
    {
        packs.push("interactivestuff:interactive_resourcepack".to_string());
    }

    let options_path = game_dir.join("options.txt");
    let options = match std::fs::read_to_string(&options_path) {
        Ok(options) => options,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(format!("No se pudo leer {}: {}", options_path.display(), error)),
    };
    let resourcepacks_line = format!("resourcePacks:{}", serde_json::to_string(&packs).unwrap());
    let mut lines: Vec<String> = options.lines().map(str::to_owned).collect();
    if let Some(line) = lines.iter_mut().find(|line| line.starts_with("resourcePacks:")) {
        *line = resourcepacks_line;
    } else {
        lines.push(resourcepacks_line);
    }
    if !lines.iter().any(|line| line.starts_with("incompatibleResourcePacks:")) {
        lines.push("incompatibleResourcePacks:[]".to_string());
    }
    std::fs::write(&options_path, format!("{}\n", lines.join("\n")))
        .map_err(|error| format!("No se pudo escribir {}: {}", options_path.display(), error))?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maven_coord_converts_dots_and_classifier() {
        let (gk, path) = maven_coord_to_path("org.ow2.asm:asm:9.10.1").unwrap();
        assert_eq!(gk, "org.ow2.asm:asm");
        assert_eq!(path, "org/ow2/asm/asm/9.10.1/asm-9.10.1.jar");
    }

    #[test]
    fn mojang_rules_filter_non_matching_os() {
        let osx_only = serde_json::json!({
            "rules": [{ "action": "allow", "os": { "name": "osx" } }]
        });
        assert!(!mojang_library_allowed(&osx_only, "linux", "x86_64"));
        assert!(mojang_library_allowed(&osx_only, "osx", "x86_64"));
    }

    #[test]
    fn activates_shaderpack_in_iris_properties_when_empty() {
        let root = std::env::temp_dir().join(format!("nexus-iris-test-{}", std::process::id())); let game = root.join("instance"); let cache = root.join("mod_cache");
        let _ = std::fs::remove_dir_all(&root); std::fs::create_dir_all(game.join("config")).unwrap();
        std::fs::write(game.join("config/iris.properties"), "shaderPack=\n").unwrap();
        let shader = ModEntry { filename: "ComplementaryReimagined_r5.10.1.zip".into(), url: "".into(), sha256: "".into(), layer: "high".into(), target_dir: "shaderpacks".into() };
        sync_profile_directories(&game, &cache, &[shader], true).unwrap();
        let properties = std::fs::read_to_string(game.join("config/iris.properties")).unwrap();
        assert!(properties.contains("shaderPack=ComplementaryReimagined_r5.10.1.zip") && properties.contains("enableShaders=true"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn disables_shaderpack_in_iris_properties_when_toggle_off() {
        let root = std::env::temp_dir().join(format!("nexus-iris-off-test-{}", std::process::id()));
        let game = root.join("instance");
        let cache = root.join("mod_cache");
        let _ = std::fs::remove_dir_all(&root); std::fs::create_dir_all(game.join("config")).unwrap();
        std::fs::write(game.join("config/iris.properties"), "shaderPack=ComplementaryReimagined_r5.10.1.zip\nenableShaders=true\n").unwrap();
        let shader = ModEntry { filename: "ComplementaryReimagined_r5.10.1.zip".into(), url: "".into(), sha256: "".into(), layer: "high".into(), target_dir: "shaderpacks".into() };
        sync_profile_directories(&game, &cache, &[shader], false).unwrap();
        let properties = std::fs::read_to_string(game.join("config/iris.properties")).unwrap();
        assert!(properties.contains("enableShaders=false"));
        assert!(!properties.contains("shaderPack="));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn activates_resourcepacks_in_options_txt_for_profile() {
        let root = std::env::temp_dir().join(format!("nexus-resourcepacks-test-{}", std::process::id()));
        let game = root.join("instance");
        let cache = root.join("mod_cache");
        let manifest = crate::manifest::default_manifest();
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&game).unwrap();

        for profile in [crate::config::ProfileTier::Medium, crate::config::ProfileTier::High] {
            let selected = crate::manifest::select_mods_for_profile(&manifest, profile);
            sync_profile_directories(&game, &cache, &selected, true).unwrap();
            let options = std::fs::read_to_string(game.join("options.txt")).unwrap();
            assert!(options.contains("file/FreshAnimations_v1.11.2_26.1+.zip"));
            assert!(options.contains("continuity:default"));
            assert!(!options.contains("file/Punchy Fix Swimming.zip"));
            let handheld_idx = options.find("file/3D Handheld Lanterns and Torches.zip").unwrap();
            let luminous_idx = options.find("file/Luminous Lanterns.zip").unwrap();
            assert!(handheld_idx < luminous_idx);
            let sparkles_idx = options.find("file/Sparkles_v1.1.12.zip").unwrap();
            let punchy_idx = options.find("punchy:punchy").unwrap();
            assert!(punchy_idx < sparkles_idx);
            let interactive_idx = options.find("interactivestuff:interactive_resourcepack").unwrap();
            assert!(sparkles_idx < interactive_idx);
        }

        let selected = crate::manifest::select_mods_for_profile(&manifest, crate::config::ProfileTier::LowEnd);
        sync_profile_directories(&game, &cache, &selected, true).unwrap();
        let options = std::fs::read_to_string(game.join("options.txt")).unwrap();
        assert!(options.contains("file/§6Immersive§8_§6Interfaces§8.zip"));
        assert!(!options.contains("file/FreshAnimations_v1.11.2_26.1+.zip"));
        assert!(!options.contains("punchy:punchy"));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn strict_sync_switches_high_to_low_cleanly_and_purges_unmanaged_jars() {
        let root = std::env::temp_dir().join(format!("nexus-sync-test-{}", std::process::id()));
        let game = root.join("instance");
        let cache = root.join("mod_cache");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&cache).unwrap();
        std::fs::create_dir_all(game.join("mods").join("custom")).unwrap();
        std::fs::write(game.join("mods").join("cheat_xray.jar"), b"cheat").unwrap();
        std::fs::write(game.join("mods").join("custom").join("extra.jar"), b"x").unwrap();

        let core = ModEntry {
            filename: "nexus_core.jar".into(),
            url: "".into(),
            sha256: "1111111111111111".into(),
            layer: "core".into(),
            target_dir: "mods".into(),
        };
        let dh = ModEntry {
            filename: "DistantHorizons.jar".into(),
            url: "".into(),
            sha256: "2222222222222222".into(),
            layer: "high".into(),
            target_dir: "mods".into(),
        };
        let shader = ModEntry {
            filename: "Complementary.zip".into(),
            url: "".into(),
            sha256: "3333333333333333".into(),
            layer: "high".into(),
            target_dir: "shaderpacks".into(),
        };

        std::fs::write(mod_cache_path(&cache, &core), b"core-jar").unwrap();
        std::fs::write(mod_cache_path(&cache, &dh), b"dh-jar").unwrap();
        std::fs::write(mod_cache_path(&cache, &shader), b"shader-zip").unwrap();

        // Sync High
        sync_profile_directories(&game, &cache, &[core.clone(), dh.clone(), shader.clone()], true).unwrap();
        assert!(game.join("mods/nexus_core.jar").is_file());
        assert!(game.join("mods/DistantHorizons.jar").is_file());
        assert!(game.join("shaderpacks/Complementary.zip").is_file());
        assert!(!game.join("mods/cheat_xray.jar").exists());
        assert!(!game.join("mods/custom").exists());

        // Switch High -> Low-End (only core)
        sync_profile_directories(&game, &cache, &[core.clone()], true).unwrap();
        assert!(game.join("mods/nexus_core.jar").is_file());
        assert!(!game.join("mods/DistantHorizons.jar").exists());
        assert!(!game.join("shaderpacks/Complementary.zip").exists());

        // Switch back Low-End -> High (restored from cache without re-download!)
        sync_profile_directories(&game, &cache, &[core, dh, shader], true).unwrap();
        assert!(game.join("mods/DistantHorizons.jar").is_file());
        assert!(game.join("shaderpacks/Complementary.zip").is_file());

        let _ = std::fs::remove_dir_all(&root);
    }
}
