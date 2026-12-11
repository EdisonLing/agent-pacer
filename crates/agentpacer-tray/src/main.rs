//! Native Tauri 2 system tray app opening a standalone AgentPacer window (close-to-tray).
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::collections::HashSet;
use std::net::TcpListener;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use agentpacer_core::config::AppConfig;
use agentpacer_core::paths::{app_config_dir, app_data_dir, config_file_path};
use agentpacer_core::schema::{ProviderStatus, QuotaWindow, UsageReport};
use agentpacer_core::store::StateStore;
use agentpacer_server::{ServerConfig, serve};
use chrono::Utc;
use tauri::image::Image;
use tauri::menu::{CheckMenuItem, Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{Emitter, Manager, WindowEvent};
use tauri_plugin_notification::NotificationExt;

struct TrayPort(u16);

#[derive(Default)]
struct OverlayState {
    enabled: AtomicBool,
    menu_item: Mutex<Option<CheckMenuItem<tauri::Wry>>>,
}

#[derive(Default)]
struct RingModeState {
    enabled: AtomicBool,
    menu_item: Mutex<Option<CheckMenuItem<tauri::Wry>>>,
}

#[tauri::command]
fn server_base_url(port: tauri::State<'_, TrayPort>) -> String {
    format!("http://127.0.0.1:{}", port.0)
}

#[tauri::command]
fn set_overlay_mode(app: tauri::AppHandle, enabled: bool) {
    apply_overlay_mode(&app, enabled);
}

#[tauri::command]
fn set_ring_mode(app: tauri::AppHandle, enabled: bool) {
    apply_ring_mode(&app, enabled);
}

fn parse_port_arg(default_port: u16) -> u16 {
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--port"
            && let Some(val) = args.next()
            && let Ok(p) = val.parse::<u16>()
        {
            return p;
        }
    }
    default_port
}

fn main() {
    let cfg = AppConfig::load_from(&config_file_path(&app_config_dir())).unwrap_or_default();
    let port = parse_port_arg(cfg.port);
    let mut srv_cfg = ServerConfig::from(&cfg);
    srv_cfg.port = port;

    let store = StateStore::new(app_data_dir());

    // Start the loopback HTTP/SSE server if the port isn't already bound by `agentpacer serve`.
    let server_store = store.clone();
    let server_cfg = srv_cfg.clone();
    let can_bind = TcpListener::bind((server_cfg.host.as_str(), server_cfg.port)).is_ok();
    if can_bind {
        std::thread::spawn(move || {
            let Ok(rt) = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
            else {
                return;
            };
            let _ = rt.block_on(serve(server_cfg, server_store, None, async {
                std::future::pending::<()>().await;
            }));
        });
    }

    tauri::Builder::default()
        .manage(TrayPort(port))
        .manage(OverlayState::default())
        .manage(RingModeState::default())
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            let state = app.state::<OverlayState>();
            if state.enabled.load(Ordering::SeqCst) {
                apply_overlay_mode(app, false);
            } else {
                show_main_window(app, false);
            }
        }))
        .plugin(tauri_plugin_notification::init())
        .invoke_handler(tauri::generate_handler![
            server_base_url,
            set_overlay_mode,
            set_ring_mode
        ])
        .setup(move |app| {
            let open_item = MenuItem::with_id(app, "open", "Open AgentPacer", true, None::<&str>)?;
            let overlay_item =
                CheckMenuItem::with_id(app, "overlay", "Overlay Mode", true, false, None::<&str>)?;
            let rings_item =
                CheckMenuItem::with_id(app, "rings", "Ring Gauges", true, false, None::<&str>)?;
            let refresh_item =
                MenuItem::with_id(app, "refresh", "Refresh Now", true, None::<&str>)?;
            let quit_item = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
            let menu = Menu::with_items(
                app,
                &[
                    &open_item,
                    &overlay_item,
                    &rings_item,
                    &refresh_item,
                    &quit_item,
                ],
            )?;

            if let Ok(mut guard) = app.state::<OverlayState>().menu_item.lock() {
                *guard = Some(overlay_item);
            }
            if let Ok(mut guard) = app.state::<RingModeState>().menu_item.lock() {
                *guard = Some(rings_item);
            }

            let icon = Image::from_bytes(include_bytes!("../icons/icon.png"))?;

            let initial_tooltip = store
                .load()
                .map(|s| build_tray_tooltip(&s.to_usage_report(Utc::now(), None)))
                .unwrap_or_else(|_| "AgentPacer".to_string());

            let _tray = TrayIconBuilder::with_id("main")
                .icon(icon)
                .tooltip(initial_tooltip)
                .menu(&menu)
                .show_menu_on_left_click(false)
                .on_menu_event(|app, event| match event.id.as_ref() {
                    "open" => {
                        let is_overlay = app.state::<OverlayState>().enabled.load(Ordering::SeqCst);
                        if is_overlay {
                            apply_overlay_mode(app, false);
                        } else {
                            show_main_window(app, false);
                        }
                    }
                    "overlay" => {
                        let next = !app.state::<OverlayState>().enabled.load(Ordering::SeqCst);
                        apply_overlay_mode(app, next);
                    }
                    "rings" => {
                        let next = !app.state::<RingModeState>().enabled.load(Ordering::SeqCst);
                        apply_ring_mode(app, next);
                    }
                    "refresh" => {
                        let is_overlay = app.state::<OverlayState>().enabled.load(Ordering::SeqCst);
                        if is_overlay {
                            let _ = app.emit("tray-force-refresh", ());
                        } else {
                            show_main_window(app, true);
                        }
                    }
                    "quit" => {
                        if let Some(win) = app.get_webview_window("main") {
                            let _ = win.destroy();
                        }
                        app.exit(0);
                    }
                    _ => {}
                })
                .on_tray_icon_event(|tray, event| {
                    let app = tray.app_handle();
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        let is_overlay = app.state::<OverlayState>().enabled.load(Ordering::SeqCst);
                        if is_overlay {
                            apply_overlay_mode(app, false);
                        } else {
                            show_main_window(app, false);
                        }
                    }
                })
                .build(app)?;

            if let Some(win) = app.get_webview_window("main") {
                let win_clone = win.clone();
                win.on_window_event(move |event| {
                    if let WindowEvent::CloseRequested { api, .. } = event {
                        api.prevent_close();
                        let _ = win_clone.hide();
                    }
                });
            }

            spawn_local_tooltip_and_alert_loop(app.handle().clone(), store.clone(), cfg.clone());
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running AgentPacer tray");
}

fn show_main_window(app: &tauri::AppHandle, force_refresh: bool) {
    let Some(win) = app.get_webview_window("main") else {
        return;
    };
    let was_hidden = !win.is_visible().unwrap_or(false) || win.is_minimized().unwrap_or(false);
    let _ = win.unminimize();
    let _ = win.show();
    let _ = win.set_focus();
    if force_refresh {
        let _ = app.emit("tray-force-refresh", ());
    } else if was_hidden {
        let _ = app.emit("tray-opened", ());
    }
}

fn apply_overlay_mode(app: &tauri::AppHandle, enabled: bool) {
    let state = app.state::<OverlayState>();
    state.enabled.store(enabled, Ordering::SeqCst);
    if let Ok(guard) = state.menu_item.lock()
        && let Some(item) = guard.as_ref()
    {
        let _ = item.set_checked(enabled);
    }

    if let Some(win) = app.get_webview_window("main") {
        if enabled {
            let was_hidden =
                !win.is_visible().unwrap_or(false) || win.is_minimized().unwrap_or(false);
            let _ = win.unminimize();
            let _ = win.show();
            let _ = win.set_decorations(false);
            let _ = win.set_shadow(false);
            let _ = win.set_always_on_top(true);
            let _ = win.set_skip_taskbar(true);
            let _ = win.set_ignore_cursor_events(true);
            if was_hidden {
                let _ = app.emit("tray-opened", ());
            }
        } else {
            let _ = win.set_ignore_cursor_events(false);
            let _ = win.set_always_on_top(false);
            let _ = win.set_skip_taskbar(false);
            let _ = win.set_decorations(true);
            let _ = win.set_shadow(true);
            let _ = win.unminimize();
            let _ = win.show();
            let _ = win.set_focus();
        }
    }

    let _ = app.emit("overlay-changed", enabled);
}

fn apply_ring_mode(app: &tauri::AppHandle, enabled: bool) {
    let state = app.state::<RingModeState>();
    state.enabled.store(enabled, Ordering::SeqCst);
    if let Ok(guard) = state.menu_item.lock()
        && let Some(item) = guard.as_ref()
    {
        let _ = item.set_checked(enabled);
    }

    let _ = app.emit("ring-mode-changed", enabled);
}

/// Purely local-timer loop (zero CLI or vendor network calls): refreshes the countdown-first
/// taskbar tooltip and emits deduplicated reset/threshold alerts from cached `state.json`.
fn spawn_local_tooltip_and_alert_loop(app: tauri::AppHandle, store: StateStore, cfg: AppConfig) {
    std::thread::spawn(move || {
        let mut notified_resets: HashSet<String> = HashSet::new();
        let mut notified_thresholds: HashSet<String> = HashSet::new();

        // Seed already-passed resets on startup so stale past resets do not spam on boot.
        if let Ok(state) = store.load() {
            let report = state.to_usage_report(Utc::now(), None);
            for p in &report.providers {
                for w in &p.windows {
                    if w.reset_passed {
                        notified_resets.insert(window_key(p.provider.to_string(), w));
                    }
                }
            }
        }

        loop {
            std::thread::sleep(Duration::from_secs(30));

            let Ok(state) = store.load() else {
                continue;
            };
            let report = state.to_usage_report(Utc::now(), None);

            if let Some(tray) = app.tray_by_id("main") {
                let tooltip = build_tray_tooltip(&report);
                let _ = tray.set_tooltip(Some(&tooltip));
            }

            for p in &report.providers {
                if p.status == ProviderStatus::Unavailable {
                    continue;
                }
                for w in &p.windows {
                    let key = window_key(p.provider.to_string(), w);
                    if cfg.reset_alerts_enabled
                        && w.reset_passed
                        && notified_resets.insert(key.clone())
                    {
                        let label = format_window_label(w);
                        let _ = app
                            .notification()
                            .builder()
                            .title(format!("{} {} quota reset", p.provider, label))
                            .body("Reset time has passed — open AgentPacer to refresh.")
                            .show();
                    }

                    if w.used_pct >= cfg.threshold_alert_pct
                        && !w.reset_passed
                        && notified_thresholds.insert(key)
                    {
                        let label = format_window_label(w);
                        let countdown = w
                            .resets_in_human
                            .as_deref()
                            .map(|h| format!(" (resets in {h})"))
                            .unwrap_or_default();
                        let _ = app
                            .notification()
                            .builder()
                            .title(format!(
                                "{} {} at {:.0}% left",
                                p.provider, label, w.remaining_pct
                            ))
                            .body(format!(
                                "Only {:.0}% remaining{countdown}.",
                                w.remaining_pct
                            ))
                            .show();
                    }
                }
            }
        }
    });
}

fn window_key(provider: String, w: &QuotaWindow) -> String {
    let group = w.model_group.as_deref().unwrap_or("-");
    let reset = w
        .resets_at
        .map(|t| t.timestamp().to_string())
        .unwrap_or_else(|| "none".to_string());
    format!("{provider}:{group}:{}:{reset}", w.name)
}

fn format_window_label(w: &QuotaWindow) -> String {
    match &w.model_group {
        Some(g) => format!("{g} {}", w.name),
        None => w.name.clone(),
    }
}

/// Build a concise countdown-first taskbar tooltip showing % remaining (kept <= 120 chars).
fn build_tray_tooltip(report: &UsageReport) -> String {
    let mut parts = Vec::new();
    for p in &report.providers {
        if let Some(best) = p
            .windows
            .iter()
            .min_by(|a, b| a.remaining_pct.total_cmp(&b.remaining_pct))
        {
            let countdown = best
                .resets_in_human
                .as_deref()
                .map(|h| format!(" ({h})"))
                .unwrap_or_default();
            parts.push(format!(
                "{} {} {:.0}% left{countdown}",
                p.provider, best.name, best.remaining_pct
            ));
        }
    }

    if parts.is_empty() {
        return "AgentPacer — No quota data yet".to_string();
    }

    let joined = format!("AgentPacer · {}", parts.join(" · "));
    if joined.chars().count() > 120 {
        joined.chars().take(117).collect::<String>() + "..."
    } else {
        joined
    }
}
