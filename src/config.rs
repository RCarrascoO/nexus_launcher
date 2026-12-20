use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::fs;
use md5::{Md5, Digest};
use sysinfo::System;
use directories::BaseDirs;

pub const DEFAULT_MANIFEST_URL: &str =
    "https://github.com/RCarrascoO/nexus_launcher/releases/latest/download/manifest.json";
pub const DEFAULT_NEWS_URL: &str =
    "https://github.com/RCarrascoO/nexus_launcher/releases/latest/download/news.json";
pub const DEFAULT_SERVER_ADDRESS: &str = "lsanehost.zapto.org";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProfileTier {
    LowEnd,
    Medium,
    High,
    Custom,
}

impl ProfileTier {
    pub fn default_ram_mb(&self) -> u32 {
        match self {
            Self::LowEnd => 4096,
            Self::Medium => 6144,
            Self::High => 8192,
            Self::Custom => 4096,
        }
    }

    pub fn from_index(i: i32) -> Self {
        match i {
            0 => Self::LowEnd,
            1 => Self::Medium,
            2 => Self::High,
            _ => Self::Custom,
        }
    }

    pub fn to_index(&self) -> i32 {
        match self {
            Self::LowEnd => 0,
            Self::Medium => 1,
            Self::High => 2,
            Self::Custom => 3,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub nickname: String,
    pub profile: ProfileTier,
    pub custom_base: ProfileTier,
    pub custom_ram_mb: u32,
    pub custom_jvm_args: String,
    pub dark_mode: bool,
    pub shaders_enabled: bool,
    pub music_volume: f32,
    pub music_muted: bool,
    pub manifest_url: String,
    pub news_url: String,
    pub server_address: String,
    pub custom_data_dir: String,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            nickname: "".to_string(),
            profile: ProfileTier::Medium,
            custom_base: ProfileTier::LowEnd,
            custom_ram_mb: 4096,
            custom_jvm_args: "".to_string(),
            dark_mode: true,
            shaders_enabled: true,
            music_volume: 0.35,
            music_muted: false,
            manifest_url: DEFAULT_MANIFEST_URL.to_string(),
            news_url: DEFAULT_NEWS_URL.to_string(),
            server_address: DEFAULT_SERVER_ADDRESS.to_string(),
            custom_data_dir: "".to_string(),
        }
    }
}

pub fn data_dir() -> PathBuf {
    if let Some(base) = BaseDirs::new() {
        #[cfg(target_os = "linux")]
        {
            return base.data_dir().join("nexuscw2");
        }
        #[cfg(target_os = "windows")]
        {
            // %APPDATA% usually points to Roaming
            return base.config_dir().join(".nexuscw2");
        }
        #[cfg(not(any(target_os = "linux", target_os = "windows")))]
        {
            return base.home_dir().join(".nexuscw2");
        }
    }
    PathBuf::from(".nexuscw2")
}

pub fn config_path() -> PathBuf {
    data_dir().join("launcher_config.json")
}

pub fn effective_data_dir(cfg: &AppConfig) -> PathBuf {
    let custom = cfg.custom_data_dir.trim();
    if !custom.is_empty() {
        return PathBuf::from(custom);
    }
    data_dir()
}

pub fn load_config() -> AppConfig {
    let path = config_path();
    if path.exists() {
        if let Ok(content) = fs::read_to_string(path) {
            if let Ok(mut cfg) = serde_json::from_str::<AppConfig>(&content) {
                cfg.music_volume = cfg.music_volume.clamp(0.0, 1.0);
                if cfg.manifest_url.trim().is_empty() {
                    cfg.manifest_url = DEFAULT_MANIFEST_URL.to_string();
                }
                if cfg.news_url.trim().is_empty() {
                    cfg.news_url = DEFAULT_NEWS_URL.to_string();
                }
                if cfg.server_address.trim().is_empty() {
                    cfg.server_address = DEFAULT_SERVER_ADDRESS.to_string();
                }
                return cfg;
            }
        }
    }
    AppConfig::default()
}

pub fn save_config(cfg: &AppConfig) -> Result<(), String> {
    let path = config_path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let mut cfg_to_save = cfg.clone();
    cfg_to_save.music_volume = cfg_to_save.music_volume.clamp(0.0, 1.0);
    let content = serde_json::to_string_pretty(&cfg_to_save).map_err(|e| e.to_string())?;
    fs::write(path, content).map_err(|e| e.to_string())?;
    Ok(())
}

pub fn offline_uuid(nickname: &str) -> String {
    let mut hasher = Md5::new();
    hasher.update(format!("OfflinePlayer:{}", nickname).as_bytes());
    let mut hash = hasher.finalize();

    // Set version to 3 (MD5 based)
    hash[6] = (hash[6] & 0x0f) | 0x30;
    // Set variant to RFC 4122
    hash[8] = (hash[8] & 0x3f) | 0x80;

    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        hash[0], hash[1], hash[2], hash[3],
        hash[4], hash[5],
        hash[6], hash[7],
        hash[8], hash[9],
        hash[10], hash[11], hash[12], hash[13], hash[14], hash[15]
    )
}

pub fn validate_nickname(nick: &str) -> Result<String, String> {
    let trimmed = nick.trim();
    if trimmed.len() < 3 || trimmed.len() > 16 {
        return Err("El nombre debe tener entre 3 y 16 caracteres.".to_string());
    }
    if !trimmed.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return Err("Solo se permiten letras, números y guiones bajos.".to_string());
    }
    Ok(trimmed.to_string())
}

pub fn total_ram_mb() -> u32 {
    let mut sys = System::new();
    sys.refresh_memory();
    (sys.total_memory() / 1024 / 1024) as u32
}

pub fn effective_ram_mb(requested_mb: u32, total_sys_mb: u32) -> (u32, u32) {
    // INV-5: max_safe = total_sys_mb.saturating_sub(2048).max(2048)
    let max_safe = total_sys_mb.saturating_sub(2048).max(2048);
    // xmx = requested_mb.clamp(2048, max_safe.min(16384))
    let xmx = requested_mb.clamp(2048, max_safe.min(16384));
    // xms = xmx.min(512)
    let xms = xmx.min(512);
    (xms, xmx)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_offline_uuid() {
        // Minecraft vector: "Notch" -> "069d7502-c0ef-3929-830c-716d3a8195b2"
        // Standard Minecraft Java offline UUID for "OfflinePlayer:Notch"
        assert_eq!(offline_uuid("Notch"), "b50ad385-829d-3141-a216-7e7d7539ba7f");
        // Standard Minecraft Java offline UUID for "OfflinePlayer:RCarrascoO"
        assert_eq!(offline_uuid("RCarrascoO"), "95955091-e20c-30d3-ad0b-6a62f9c4e039");
    }

    #[test]
    fn test_validate_nickname() {
        assert!(validate_nickname("Valid_Nick123").is_ok());
        assert!(validate_nickname("ab").is_err());
        assert!(validate_nickname("this_is_way_too_long_for_minecraft").is_err());
        assert!(validate_nickname("Invalid!Nick").is_err());
        assert_eq!(validate_nickname("  TrimMe  ").unwrap(), "TrimMe");
    }

    #[test]
    fn test_app_config_missing_shaders_enabled_defaults_true() {
        // Existing launcher_config.json files predate the shaders toggle: default must be ON
        // so behavior is unchanged for existing users.
        let json = r#"{"nickname":"a"}"#;
        let cfg: AppConfig = serde_json::from_str(json).unwrap();
        assert!(cfg.shaders_enabled);
    }

    #[test]
    fn test_effective_ram_mb() {
        // Case: 16GB system, 8GB requested
        let (xms, xmx) = effective_ram_mb(8192, 16384);
        assert_eq!(xms, 512);
        assert_eq!(xmx, 8192);

        // Case: 4GB system, 4GB requested (clamped by max_safe)
        // max_safe = 4096 - 2048 = 2048
        // xmx = clamp(4096, 2048, 2048) = 2048
        let (xms, xmx) = effective_ram_mb(4096, 4096);
        assert_eq!(xms, 512);
        assert_eq!(xmx, 2048);

        // Case: 32GB system, 24GB requested (clamped by 16384 limit)
        let (xms, xmx) = effective_ram_mb(24576, 32768);
        assert_eq!(xms, 512);
        assert_eq!(xmx, 16384);
    }
}
