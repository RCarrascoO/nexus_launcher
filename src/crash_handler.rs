use std::backtrace::Backtrace;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone)]
pub struct CrashDiagnosis {
    pub title: String,
    pub summary: String,
    pub suggestion: String,
    pub log_excerpt: String,
}

pub fn install_panic_hook(log_dir: PathBuf) {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = std::fs::create_dir_all(&log_dir);
        let log_path = log_dir.join("crash.log");
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let location = info
            .location()
            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
            .unwrap_or_else(|| "unknown".to_string());
        let bt = Backtrace::force_capture();
        if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&log_path) {
            let _ = writeln!(f, "=== PANIC @ {} ({}) ===\n{}\n{}\n", ts, location, info, bt);
        }
        default_hook(info);
    }));
}

pub fn diagnose_minecraft_crash(exit_code: i32, log_tail: &[String]) -> CrashDiagnosis {
    let joined_lower = log_tail.join("\n").to_lowercase();
    let start = log_tail.len().saturating_sub(25);
    let log_excerpt = log_tail[start..].join("\n");

    if joined_lower.contains("outofmemoryerror") || joined_lower.contains("insufficient memory") {
        return CrashDiagnosis {
            title: "Sin memoria RAM suficiente".to_string(),
            summary: "Minecraft se quedó sin memoria disponible durante la ejecución.".to_string(),
            suggestion: "Prueba el perfil Low-End (4 GB) o ajusta la RAM manualmente en Personalizado.".to_string(),
            log_excerpt,
        };
    }
    if joined_lower.contains("unsupportedclassversionerror") || joined_lower.contains("class file version") {
        return CrashDiagnosis {
            title: "Versión de Java incompatible".to_string(),
            summary: "El runtime de Java detectado no coincide con Java 25 requerido por Minecraft 26.1.2.".to_string(),
            suggestion: "Elimina la carpeta runtime/ dentro de la instancia para reinstalar Java 25.".to_string(),
            log_excerpt,
        };
    }
    if joined_lower.contains("incompatible mods found") || joined_lower.contains("modresolutionexception") {
        return CrashDiagnosis {
            title: "Conflicto de mods detectado".to_string(),
            summary: "Fabric encontró mods incompatibles o dependencias faltantes.".to_string(),
            suggestion: "Usa 'Reparar caché' en Perfiles o cambia a otro perfil y vuelve a intentarlo.".to_string(),
            log_excerpt,
        };
    }
    if joined_lower.contains("glfw") || joined_lower.contains("opengl") {
        return CrashDiagnosis {
            title: "Error de gráficos / OpenGL".to_string(),
            summary: "No se pudo inicializar la ventana gráfica de Minecraft.".to_string(),
            suggestion: "Actualiza los drivers de tu GPU y verifica soporte de OpenGL.".to_string(),
            log_excerpt,
        };
    }

    CrashDiagnosis {
        title: format!("Minecraft se cerró con código {}", exit_code),
        summary: "El juego terminó de forma inesperada.".to_string(),
        suggestion: "Revisa los registros en Ajustes -> Abrir logs para ver el detalle completo.".to_string(),
        log_excerpt,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnoses_oom_crash() {
        let logs = vec![
            "INFO Starting Minecraft".to_string(),
            "java.lang.OutOfMemoryError: Java heap space".to_string(),
        ];
        let d = diagnose_minecraft_crash(1, &logs);
        assert!(d.title.contains("RAM"));
    }

    #[test]
    fn diagnoses_mod_conflict() {
        let logs = vec!["net.fabricmc.loader.impl.FormattedException: Incompatible mods found!".to_string()];
        let d = diagnose_minecraft_crash(1, &logs);
        assert!(d.title.contains("mods"));
    }
}
