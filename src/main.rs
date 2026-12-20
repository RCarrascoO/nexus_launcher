#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio;
mod config;
mod cosmic_bg;
mod crash_handler;
mod downloader;
mod java;
mod manifest;
mod minecraft;
mod updater;

use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use slint::{ComponentHandle, ModelRc, SharedString, Timer, TimerMode, VecModel};

use crate::audio::SpaceAudio;
use crate::config::{
    AppConfig, ProfileTier, data_dir, effective_data_dir, effective_ram_mb, load_config, save_config, total_ram_mb,
};
use crate::cosmic_bg::CosmicBg;
use crate::manifest::{RemoteNews, default_news, fetch_manifest, fetch_news};
use crate::minecraft::{LaunchOutcome, LaunchProgress, prepare_and_launch};
use crate::updater::{UpdateInfo, apply_update, check_for_update};

slint::include_modules!();

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn apply_news_to_ui(app: &AppWindow, news: &RemoteNews) {
    app.set_chapter_title(news.chapter.clone().into());
    let rules: Vec<SharedString> = news.rules.iter().map(|r| r.clone().into()).collect();
    app.set_rules_list(ModelRc::new(VecModel::from(rules)));
    let items: Vec<NewsItemUi> = news
        .items
        .iter()
        .map(|i| NewsItemUi {
            title: i.title.clone().into(),
            date: i.date.clone().into(),
            tag: i.tag.clone().into(),
            body: i.body.clone().into(),
        })
        .collect();
    app.set_news_items(ModelRc::new(VecModel::from(items)));
}

fn compute_display_ram(cfg: &AppConfig, sys_ram: u32) -> u32 {
    let req = if cfg.profile == ProfileTier::Custom {
        cfg.custom_ram_mb
    } else {
        cfg.profile.default_ram_mb()
    };
    effective_ram_mb(req, sys_ram).1
}

fn main() -> Result<(), slint::PlatformError> {
    let base_dir = data_dir();
    let _ = std::fs::create_dir_all(&base_dir);
    crash_handler::install_panic_hook(base_dir.clone());

    let args: Vec<String> = std::env::args().collect();

    // CLI helper: render a Zero Point pixel-art preview frame to PPM
    if args.len() >= 3 && args[1] == "--render-preview" {
        let mut bg = CosmicBg::new();
        for _ in 0..20 {
            let _ = bg.next_frame(true);
        }
        if let Err(e) = bg.export_preview_ppm(true, Path::new(&args[2])) {
            eprintln!("Error exportando preview: {}", e);
            std::process::exit(1);
        }
        return Ok(());
    }

    let rt = Arc::new(
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("tokio runtime"),
    );

    // CLI smoke-test mode for automated E2E verification: `nexus_launcher --smoke-launch <nick>`
    if args.len() >= 3 && args[1] == "--smoke-launch" {
        let mut test_cfg = load_config();
        test_cfg.nickname = args[2].clone();
        let manifest = manifest::default_manifest();
        let res = rt.block_on(prepare_and_launch(test_cfg, manifest, |p| {
            eprintln!("[SMOKE {:3.0}%] {}", p.percent * 100.0, p.stage);
        }));
        match res {
            Ok(LaunchOutcome::ExitedCleanly) => {
                eprintln!("[SMOKE] Minecraft exited cleanly!");
                return Ok(());
            }
            Ok(LaunchOutcome::Crashed(diag)) => {
                eprintln!(
                    "[SMOKE CRASH] {} — {}\n{}",
                    diag.title, diag.summary, diag.log_excerpt
                );
                std::process::exit(2);
            }
            Err(e) => {
                eprintln!("[SMOKE ERROR] {}", e);
                std::process::exit(1);
            }
        }
    }

    let cfg = Arc::new(Mutex::new(load_config()));
    let sys_ram = total_ram_mb();
    let app = AppWindow::new()?;

    // Hydrate UI from saved config
    {
        let c = cfg.lock().unwrap();
        app.set_dark_mode(c.dark_mode);
        app.set_nickname(c.nickname.clone().into());
        app.set_selected_profile(c.profile.to_index());
        app.set_custom_base_profile(c.custom_base.to_index().min(2));
        app.set_custom_ram_mb(c.custom_ram_mb as i32);
        app.set_custom_jvm_args(c.custom_jvm_args.clone().into());
        app.set_total_ram_mb(sys_ram as i32);
        app.set_effective_ram_mb(compute_display_ram(&c, sys_ram) as i32);
        app.set_music_volume(c.music_volume);
        app.set_music_muted(c.music_muted);
        app.set_shaders_enabled(c.shaders_enabled);
        let active_dir = effective_data_dir(&c);
        app.set_data_dir_path(active_dir.display().to_string().into());
    }

    // Optional CLI tab/theme override for automated visual QA screenshots
    for i in 1..args.len() {
        if args[i] == "--tab" {
            if let Some(val) = args.get(i + 1).and_then(|s| s.parse::<i32>().ok()) {
                app.set_active_tab(val.clamp(0, 3));
            }
        } else if args[i] == "--day" {
            app.set_dark_mode(false);
        } else if args[i] == "--mute" {
            app.set_music_muted(true);
        }
    }

    apply_news_to_ui(&app, &default_news());

    // Start procedural Zero Point space ambient audio (INV-8: silent fallback if no sink)
    let space_audio = {
        let c = cfg.lock().unwrap();
        let start_muted = c.music_muted || args.iter().any(|a| a == "--mute");
        Arc::new(SpaceAudio::start(c.music_volume, start_muted))
    };

    // Animated 320x180 pixel-art Zero Point background (INV-9: 12 FPS, pauses when MC runs)
    let bg = Rc::new(RefCell::new(CosmicBg::new()));
    app.set_cosmic_bg_frame(bg.borrow_mut().next_frame(app.get_dark_mode()));
    let bg_timer = Timer::default();
    {
        let app_weak = app.as_weak();
        let bg_ref = bg.clone();
        bg_timer.start(TimerMode::Repeated, Duration::from_millis(83), move || {
            if let Some(a) = app_weak.upgrade() {
                if !a.get_is_running_mc() && a.get_active_tab() == 0 {
                    let frame = bg_ref.borrow_mut().next_frame(a.get_dark_mode());
                    a.set_cosmic_bg_frame(frame);
                }
            }
        });
    }

    // Initial async news refresh & silent auto-update check
    let pending_update: Arc<Mutex<Option<UpdateInfo>>> = Arc::new(Mutex::new(None));
    {
        let app_weak = app.as_weak();
        let url = cfg.lock().unwrap().news_url.clone();
        let upd_store = pending_update.clone();
        rt.spawn(async move {
            if let Ok(client) = downloader::build_http_client() {
                let news = fetch_news(&client, &url).await;
                let upd = check_for_update(&client).await.ok().flatten();
                if let Some(ref info) = upd {
                    *upd_store.lock().unwrap() = Some(info.clone());
                }
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(a) = app_weak.upgrade() {
                        apply_news_to_ui(&a, &news);
                        if let Some(info) = upd {
                            a.set_update_available(info.latest_version.clone().into());
                            a.set_update_status(
                                format!("Nueva versión {} lista para instalar", info.latest_version)
                                    .into(),
                            );
                        }
                    }
                });
            }
        });
    }

    // Anti-simio live nickname validation
    {
        let cfg_ref = cfg.clone();
        let app_weak = app.as_weak();
        app.on_nickname_changed(move |nick| {
            let s = nick.to_string();
            let mut c = cfg_ref.lock().unwrap();
            c.nickname = s.clone();
            let _ = save_config(&c);
            if let Some(a) = app_weak.upgrade() {
                if s.trim().is_empty() {
                    a.set_error_banner("".into());
                } else if let Err(err) = config::validate_nickname(&s) {
                    a.set_error_banner(err.into());
                } else {
                    a.set_error_banner("".into());
                }
            }
        });
    }

    {
        let cfg_ref = cfg.clone();
        let app_weak = app.as_weak();
        app.on_profile_changed(move |idx| {
            let mut c = cfg_ref.lock().unwrap();
            c.profile = ProfileTier::from_index(idx);
            let eff = compute_display_ram(&c, sys_ram);
            let _ = save_config(&c);
            if let Some(a) = app_weak.upgrade() {
                a.set_selected_profile(idx);
                a.set_effective_ram_mb(eff as i32);
            }
        });
    }

    {
        let cfg_ref = cfg.clone();
        let app_weak = app.as_weak();
        app.on_custom_base_changed(move |idx| {
            let mut c = cfg_ref.lock().unwrap();
            c.custom_base = ProfileTier::from_index(idx.clamp(0, 2));
            let _ = save_config(&c);
            if let Some(a) = app_weak.upgrade() {
                a.set_custom_base_profile(idx.clamp(0, 2));
            }
        });
    }

    {
        let cfg_ref = cfg.clone();
        let app_weak = app.as_weak();
        app.on_custom_ram_changed(move |mb| {
            let mut c = cfg_ref.lock().unwrap();
            c.custom_ram_mb = mb.max(2048) as u32;
            let eff = compute_display_ram(&c, sys_ram);
            let _ = save_config(&c);
            if let Some(a) = app_weak.upgrade() {
                a.set_custom_ram_mb(mb);
                a.set_effective_ram_mb(eff as i32);
            }
        });
    }

    {
        let cfg_ref = cfg.clone();
        app.on_custom_jvm_args_changed(move |args_str| {
            let mut c = cfg_ref.lock().unwrap();
            c.custom_jvm_args = args_str.to_string();
            let _ = save_config(&c);
        });
    }

    {
        let cfg_ref = cfg.clone();
        let app_weak = app.as_weak();
        app.on_repair_instance(move || {
            let dir = {
                let c = cfg_ref.lock().unwrap();
                effective_data_dir(&c)
            };
            let versions = dir.join("versions");
            let mut cleaned = 0usize;
            if let Ok(entries) = std::fs::read_dir(&versions) {
                for entry in entries.flatten() {
                    let p = entry.path();
                    if p.extension().and_then(|e| e.to_str()) == Some("json")
                        || p.extension().and_then(|e| e.to_str()) == Some("part")
                    {
                        if p.is_file() && std::fs::remove_file(&p).is_ok() {
                            cleaned += 1;
                        } else if p.is_dir() && std::fs::remove_dir_all(&p).is_ok() {
                            cleaned += 1;
                        }
                    }
                }
            }
            if let Some(a) = app_weak.upgrade() {
                a.set_repair_status(
                    format!(
                        "Caché verificada ({} archivo(s) de metadatos refrescados). Tus controles y mundos siguen intactos.",
                        cleaned
                    )
                    .into(),
                );
            }
        });
    }

    {
        let cfg_ref = cfg.clone();
        let app_weak = app.as_weak();
        app.on_theme_toggled(move |dark| {
            let mut c = cfg_ref.lock().unwrap();
            c.dark_mode = dark;
            let _ = save_config(&c);
            if let Some(a) = app_weak.upgrade() {
                a.set_dark_mode(dark);
            }
        });
    }

    {
        let cfg_ref = cfg.clone();
        let audio_ref = space_audio.clone();
        let app_weak = app.as_weak();
        app.on_music_volume_changed(move |vol| {
            let v = vol.clamp(0.0, 1.0);
            let mut c = cfg_ref.lock().unwrap();
            c.music_volume = v;
            let _ = save_config(&c);
            audio_ref.set_volume(v);
            if let Some(a) = app_weak.upgrade() {
                a.set_music_volume(v);
            }
        });
    }

    {
        let cfg_ref = cfg.clone();
        let app_weak = app.as_weak();
        app.on_shaders_changed(move |enabled| {
            let mut c = cfg_ref.lock().unwrap();
            c.shaders_enabled = enabled;
            let _ = save_config(&c);
            if let Some(a) = app_weak.upgrade() {
                a.set_shaders_enabled(enabled);
            }
        });
    }

    {
        let cfg_ref = cfg.clone();
        let audio_ref = space_audio.clone();
        let app_weak = app.as_weak();
        app.on_music_mute_toggled(move |muted| {
            let mut c = cfg_ref.lock().unwrap();
            c.music_muted = muted;
            let _ = save_config(&c);
            audio_ref.set_muted(muted);
            if let Some(a) = app_weak.upgrade() {
                a.set_music_muted(muted);
            }
        });
    }

    {
        let cfg_ref = cfg.clone();
        app.on_open_data_dir(move || {
            let dir = {
                let c = cfg_ref.lock().unwrap();
                effective_data_dir(&c)
            };
            let _ = std::fs::create_dir_all(&dir);
            let _ = open::that(&dir);
        });
    }

    {
        let cfg_ref = cfg.clone();
        let app_weak = app.as_weak();
        app.on_save_data_dir(move |raw| {
            let trimmed = raw.trim().to_string();
            let target = if trimmed.is_empty() {
                data_dir()
            } else {
                std::path::PathBuf::from(&trimmed)
            };
            if let Err(e) = std::fs::create_dir_all(&target) {
                if let Some(a) = app_weak.upgrade() {
                    a.set_update_status(
                        format!("No se pudo usar esa ruta ({}): {}", target.display(), e).into(),
                    );
                }
                return;
            }
            let resolved = {
                let mut c = cfg_ref.lock().unwrap();
                c.custom_data_dir = trimmed;
                let _ = save_config(&c);
                effective_data_dir(&c)
            };
            if let Some(a) = app_weak.upgrade() {
                a.set_data_dir_path(resolved.display().to_string().into());
                a.set_update_status(format!("Ruta guardada: {}", resolved.display()).into());
            }
        });
    }

    {
        let cfg_ref = cfg.clone();
        let app_weak = app.as_weak();
        app.on_reset_data_dir(move || {
            let resolved = {
                let mut c = cfg_ref.lock().unwrap();
                c.custom_data_dir.clear();
                let _ = save_config(&c);
                effective_data_dir(&c)
            };
            if let Some(a) = app_weak.upgrade() {
                a.set_data_dir_path(resolved.display().to_string().into());
                a.set_update_status(format!("Ruta restablecida: {}", resolved.display()).into());
            }
        });
    }

    {
        let log_path = base_dir.join("crash.log");
        let fallback_dir = base_dir.clone();
        app.on_open_crash_log(move || {
            if log_path.exists() {
                let _ = open::that(&log_path);
            } else {
                let _ = open::that(&fallback_dir);
            }
        });
    }

    {
        let cfg_ref = cfg.clone();
        let rt_ref = rt.clone();
        let app_weak = app.as_weak();
        app.on_refresh_news(move || {
            let url = cfg_ref.lock().unwrap().news_url.clone();
            let weak = app_weak.clone();
            rt_ref.spawn(async move {
                if let Ok(client) = downloader::build_http_client() {
                    let news = fetch_news(&client, &url).await;
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(a) = weak.upgrade() {
                            apply_news_to_ui(&a, &news);
                        }
                    });
                }
            });
        });
    }

    {
        let rt_ref = rt.clone();
        let upd_store = pending_update.clone();
        let app_weak = app.as_weak();
        app.on_check_update_clicked(move || {
            if let Some(a) = app_weak.upgrade() {
                a.set_update_busy(true);
                a.set_update_status("Buscando actualizaciones en GitHub...".into());
            }
            let weak = app_weak.clone();
            let store = upd_store.clone();
            rt_ref.spawn(async move {
                let res = match downloader::build_http_client() {
                    Ok(c) => check_for_update(&c).await,
                    Err(e) => Err(e),
                };
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(a) = weak.upgrade() {
                        a.set_update_busy(false);
                        match res {
                            Ok(Some(info)) => {
                                *store.lock().unwrap() = Some(info.clone());
                                a.set_update_available(info.latest_version.clone().into());
                                a.set_update_status(
                                    format!(
                                        "Nueva versión {} lista para instalar",
                                        info.latest_version
                                    )
                                    .into(),
                                );
                            }
                            Ok(None) => {
                                a.set_update_available("".into());
                                a.set_update_status(
                                    "Al día · Tienes la última versión instalada".into(),
                                );
                            }
                            Err(e) => {
                                a.set_update_status(format!("Aviso: {}", e).into());
                            }
                        }
                    }
                });
            });
        });
    }

    {
        let rt_ref = rt.clone();
        let upd_store = pending_update.clone();
        let app_weak = app.as_weak();
        app.on_apply_update_clicked(move || {
            let Some(info) = upd_store.lock().unwrap().clone() else {
                return;
            };
            if let Some(a) = app_weak.upgrade() {
                a.set_update_busy(true);
                a.set_update_status(format!("Descargando {}...", info.latest_version).into());
            }
            let weak = app_weak.clone();
            rt_ref.spawn(async move {
                let res = match downloader::build_http_client() {
                    Ok(c) => apply_update(&c, &info).await,
                    Err(e) => Err(e),
                };
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(a) = weak.upgrade() {
                        a.set_update_busy(false);
                        match res {
                            Ok(msg) => {
                                a.set_update_available("".into());
                                a.set_update_status(msg.clone().into());
                                a.set_status_text(msg.into());
                            }
                            Err(e) => {
                                a.set_update_status(format!("Error al actualizar: {}", e).into());
                            }
                        }
                    }
                });
            });
        });
    }

    // Play / Launch pipeline with Anti-Simio atomic lock + 2s cooldown
    {
        let cfg_ref = cfg.clone();
        let rt_ref = rt.clone();
        let audio_ref = space_audio.clone();
        let app_weak = app.as_weak();
        let launching = Arc::new(AtomicBool::new(false));
        let last_click_ms = Arc::new(AtomicU64::new(0));

        app.on_play_clicked(move || {
            let now = now_ms();
            let prev = last_click_ms.load(Ordering::Relaxed);
            if now.saturating_sub(prev) < 2000 {
                return;
            }
            if launching
                .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                .is_err()
            {
                return;
            }
            last_click_ms.store(now, Ordering::Relaxed);

            let snapshot = cfg_ref.lock().unwrap().clone();
            if let Err(err) = config::validate_nickname(&snapshot.nickname) {
                launching.store(false, Ordering::SeqCst);
                if let Some(a) = app_weak.upgrade() {
                    a.set_error_banner(err.into());
                }
                return;
            }
            if let Some(a) = app_weak.upgrade() {
                a.set_error_banner("".into());
                a.set_is_busy(true);
                a.set_progress(0.02);
                a.set_status_text("Consultando manifiesto...".into());
            }

            let weak = app_weak.clone();
            let audio = audio_ref.clone();
            let launch_guard = launching.clone();
            rt_ref.spawn(async move {
                let client = match downloader::build_http_client() {
                    Ok(c) => c,
                    Err(e) => {
                        launch_guard.store(false, Ordering::SeqCst);
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(a) = weak.upgrade() {
                                a.set_is_busy(false);
                                a.set_error_banner(e.into());
                            }
                        });
                        return;
                    }
                };
                let manifest = fetch_manifest(&client, &snapshot.manifest_url).await;
                let weak_prog = weak.clone();
                let audio_prog = audio.clone();
                let res = prepare_and_launch(snapshot, manifest, move |p: LaunchProgress| {
                    let running = p.running;
                    if running {
                        audio_prog.set_paused(true);
                    }
                    let w = weak_prog.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(a) = w.upgrade() {
                            a.set_status_text(p.stage.into());
                            a.set_progress(p.percent);
                            a.set_is_running_mc(running);
                        }
                    });
                })
                .await;

                audio.set_paused(false);
                launch_guard.store(false, Ordering::SeqCst);
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(a) = weak.upgrade() {
                        a.set_is_busy(false);
                        a.set_is_running_mc(false);
                        match res {
                            Ok(LaunchOutcome::ExitedCleanly) => {
                                a.set_progress(0.0);
                                a.set_status_text("Sesión finalizada · Listo para jugar".into());
                            }
                            Ok(LaunchOutcome::Crashed(diag)) => {
                                a.set_progress(0.0);
                                a.set_status_text("Minecraft cerró con error".into());
                                a.set_crash_title(diag.title.into());
                                a.set_crash_summary(diag.summary.into());
                                a.set_crash_suggestion(diag.suggestion.into());
                                a.set_crash_log_excerpt(diag.log_excerpt.into());
                                a.set_show_crash_modal(true);
                            }
                            Err(e) => {
                                a.set_progress(0.0);
                                a.set_status_text("Error al preparar instancia".into());
                                a.set_error_banner(e.into());
                            }
                        }
                    }
                });
            });
        });
    }

    app.run()
}
