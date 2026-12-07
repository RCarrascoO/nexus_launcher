use serde::{Deserialize, Serialize};

use crate::config::ProfileTier;

fn default_target_dir() -> String {
    "mods".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ModEntry {
    pub filename: String,
    pub url: String,
    pub sha256: String,
    pub layer: String,
    #[serde(default = "default_target_dir")]
    pub target_dir: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteManifest {
    pub minecraft_version: String,
    pub fabric_loader: String,
    pub mods: Vec<ModEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewsItem {
    pub title: String,
    pub date: String,
    pub tag: String,
    pub body: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteNews {
    pub chapter: String,
    pub rules: Vec<String>,
    pub items: Vec<NewsItem>,
}

const EMBEDDED_MANIFEST_JSON: &str = include_str!("../manifest.json");

pub fn default_manifest() -> RemoteManifest {
    serde_json::from_str(EMBEDDED_MANIFEST_JSON).unwrap_or_else(|_| RemoteManifest {
        minecraft_version: "26.1.2".to_string(),
        fabric_loader: "0.20.1".to_string(),
        mods: Vec::new(),
    })
}

pub fn default_news() -> RemoteNews {
    RemoteNews {
        chapter: "Capítulo Activo — Nexus Cross Worlds 2".to_string(),
        rules: vec![
            "1. Teams (8–10 jugadores): una sola afiliación por jugador; prohibido usar multicuentas para sacar ventaja o ampliar claims.".to_string(),
            "2. Progresión por Capítulos (1, 2, 3): respeta las dimensiones cerradas y el ritmo del capítulo actual (sin Mending en aldeanos ni saltarse progresión).".to_string(),
            "3. Claims y Cero Griefing (OPAC): prohibido robar, grifear o destruir construcciones; pvp=false global, el PvP solo aplica en eventos habilitados (como Nexused).".to_string(),
            "4. Acceso y Seguridad (EasyAuth): registra y protege tu cuenta en el Limbo (/register y /login); no compartas contraseñas ni suplantes a otros jugadores.".to_string(),
            "5. Integridad del Cliente: solo se permiten los mods oficiales entregados por el launcher según tu perfil; prohibido X-Ray, hacks o clientes modificados.".to_string(),
            "6. Convivencia y Moderación (Simple Voice Chat / Ledger): mantén el respeto en chat y voz; todas las acciones quedan registradas y las incidencias se reportan al equipo de moderación.".to_string(),
        ],
        items: vec![
            NewsItem {
                title: "Bienvenido a Nexus Cross Worlds 2 (Fabric 26.1.2)".to_string(),
                date: "Activo".to_string(),
                tag: "Servidor".to_string(),
                body: "Elige tu perfil (Low-End, Medium, High o Personalizado), escribe tu nickname y pulsa Jugar: el launcher gestiona Java 25, Fabric 0.20.1, tus mods y te conecta automáticamente al servidor.".to_string(),
            },
            NewsItem {
                title: "Cambio limpio entre perfiles sin conflictos".to_string(),
                date: "Info".to_string(),
                tag: "Perfiles".to_string(),
                body: "Puedes cambiar libremente entre High, Medium y Low-End en cualquier momento. El launcher sincroniza de forma estricta los mods, shaders y resourcepacks de cada perfil usando una caché local verificada por SHA-256.".to_string(),
            },
            NewsItem {
                title: "Acceso por EasyAuth en el Limbo".to_string(),
                date: "Seguridad".to_string(),
                tag: "EasyAuth".to_string(),
                body: "Al entrar por primera vez, registra tu contraseña con /register en el Limbo. En sesiones futuras inicia con /login para entrar directamente al mundo.".to_string(),
            },
        ],
    }
}

pub async fn fetch_manifest(client: &reqwest::Client, url: &str) -> RemoteManifest {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return default_manifest();
    }
    match client.get(trimmed).send().await {
        Ok(resp) if resp.status().is_success() => resp
            .json::<RemoteManifest>()
            .await
            .unwrap_or_else(|_| default_manifest()),
        _ => default_manifest(),
    }
}

pub async fn fetch_news(client: &reqwest::Client, url: &str) -> RemoteNews {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return default_news();
    }
    match client.get(trimmed).send().await {
        Ok(resp) if resp.status().is_success() => resp
            .json::<RemoteNews>()
            .await
            .unwrap_or_else(|_| default_news()),
        _ => default_news(),
    }
}

pub fn select_mods_for_profile(manifest: &RemoteManifest, profile: ProfileTier) -> Vec<ModEntry> {
    let allowed_layers: &[&str] = match profile {
        ProfileTier::LowEnd | ProfileTier::Custom => &["core", "low-end"],
        ProfileTier::Medium => &["core", "low-end", "medium"],
        ProfileTier::High => &["core", "low-end", "medium", "high"],
    };

    manifest
        .mods
        .iter()
        .filter(|m| {
            let layer = m.layer.to_lowercase();
            let is_e4mc = m.filename.to_lowercase().contains("e4mc");
            allowed_layers.contains(&layer.as_str()) && !is_e4mc
        })
        .cloned()
        .collect()
}

pub fn select_mods_for_config(
    manifest: &RemoteManifest,
    profile: ProfileTier,
    custom_base: ProfileTier,
) -> Vec<ModEntry> {
    let effective = if profile == ProfileTier::Custom {
        if custom_base == ProfileTier::Custom {
            ProfileTier::LowEnd
        } else {
            custom_base
        }
    } else {
        profile
    };
    select_mods_for_profile(manifest, effective)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(filename: &str, layer: &str, target_dir: &str) -> ModEntry {
        ModEntry {
            filename: filename.into(),
            url: "".into(),
            sha256: "abc".into(),
            layer: layer.into(),
            target_dir: target_dir.into(),
        }
    }

    #[test]
    fn test_select_mods_layers_and_e4mc_exclusion() {
        let m = RemoteManifest {
            minecraft_version: "26.1.2".into(),
            fabric_loader: "0.20.1".into(),
            mods: vec![
                entry("nexus_core.jar", "core", "mods"),
                entry("e4mc-fabric.jar", "core", "mods"),
                entry("sodium.jar", "low-end", "mods"),
                entry("Jade.jar", "medium", "mods"),
                entry("DistantHorizons.jar", "high", "mods"),
                entry("ComplementaryReimagined.zip", "high", "shaderpacks"),
            ],
        };

        let low = select_mods_for_profile(&m, ProfileTier::LowEnd);
        assert_eq!(low.len(), 2);
        assert!(!low.iter().any(|x| x.filename.contains("e4mc")));
        assert!(!low.iter().any(|x| x.filename.contains("DistantHorizons")));

        let med = select_mods_for_profile(&m, ProfileTier::Medium);
        assert_eq!(med.len(), 3);

        let high = select_mods_for_profile(&m, ProfileTier::High);
        assert_eq!(high.len(), 5);

        let custom_med = select_mods_for_config(&m, ProfileTier::Custom, ProfileTier::Medium);
        assert_eq!(custom_med.len(), 3);
    }
}
