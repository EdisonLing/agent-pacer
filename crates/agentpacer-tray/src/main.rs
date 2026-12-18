//! Native Tauri 2 system tray app opening a standalone AgentPacer window (close-to-tray).
#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

use std::collections::HashSet;
use std::net::TcpListener;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use agentpacer_core::agy_ide::active_agy_ide_backend;
use agentpacer_core::config::{AppConfig, OverlayFadeMode, WindowStateConfig};
use agentpacer_core::pacing::PacingMode;
use agentpacer_core::paths::{app_config_dir, app_data_dir, config_file_path};
use agentpacer_core::schema::{ProviderId, ProviderStatus, QuotaWindow, UsageReport};
use agentpacer_core::setup::{
    HookTarget, SetupStatus, apply_setup,
    enable_all_detected_hooks as core_enable_all_detected_hooks, inspect_setup_status,
    resolve_cli_executable, resolve_tray_executable,
};
use agentpacer_core::store::StateStore;
use agentpacer_server::{ServerConfig, serve};
use chrono::{DateTime, Utc};
use tauri::image::Image;
use tauri::menu::{CheckMenuItem, Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{
    Emitter, LogicalSize, Manager, Monitor, PhysicalPosition, PhysicalSize, Position, Size,
    WindowEvent,
};
use tauri_plugin_notification::NotificationExt;

struct TrayPort(u16);

#[derive(Default)]
struct OverlayState {
    enabled: AtomicBool,
    generation: AtomicU64,
    menu_item: Mutex<Option<CheckMenuItem<tauri::Wry>>>,
}

#[derive(Default)]
struct OverlayFadeModeState {
    mode: Mutex<OverlayFadeMode>,
}

const RESET_AUTO_REFRESH_GRACE_SECS: i64 = 15;

#[derive(Default)]
struct RingModeState {
    enabled: AtomicBool,
}

#[derive(Default)]
struct AgyThirdPartyState {
    enabled: AtomicBool,
}

#[derive(Default)]
struct MinSizeState {
    last_applied: Mutex<Option<(u32, u32)>>,
}

#[derive(Default)]
struct AutoRefreshState {
    enabled: AtomicBool,
}

#[derive(Default)]
struct WindowPersistState {
    save_gen: AtomicU64,
    restoring: AtomicBool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct MonitorRect {
    x: i32,
    y: i32,
    width: u32,
    height: u32,
}

#[tauri::command]
fn server_base_url(port: tauri::State<'_, TrayPort>) -> String {
    format!("http://127.0.0.1:{}", port.0)
}

#[tauri::command]
fn get_overlay_mode(state: tauri::State<'_, OverlayState>) -> bool {
    state.enabled.load(Ordering::SeqCst)
}

#[tauri::command]
fn set_overlay_mode(app: tauri::AppHandle, enabled: bool) {
    apply_overlay_mode(&app, enabled);
}

#[tauri::command]
fn set_ring_mode(app: tauri::AppHandle, enabled: bool) {
    apply_ring_mode(&app, enabled);
}

#[tauri::command]
fn set_show_agy_third_party(app: tauri::AppHandle, enabled: bool) {
    apply_show_agy_third_party(&app, enabled);
}

#[tauri::command]
fn get_auto_refresh_on_reset(state: tauri::State<'_, AutoRefreshState>) -> bool {
    state.enabled.load(Ordering::SeqCst)
}

#[tauri::command]
fn set_auto_refresh_on_reset(app: tauri::AppHandle, enabled: bool) {
    apply_auto_refresh_on_reset(&app, enabled);
}

#[tauri::command]
fn get_overlay_fade_mode(state: tauri::State<'_, OverlayFadeModeState>) -> OverlayFadeMode {
    state
        .mode
        .lock()
        .map(|g| *g)
        .unwrap_or(OverlayFadeMode::Auto)
}

#[tauri::command]
fn set_overlay_fade_mode(app: tauri::AppHandle, mode: String) -> Result<OverlayFadeMode, String> {
    let parsed = OverlayFadeMode::from_str_id(&mode)
        .ok_or_else(|| format!("unknown overlay fade mode: {mode}"))?;
    apply_overlay_fade_mode(&app, parsed)?;
    Ok(parsed)
}

#[tauri::command]
fn hide_main_window(app: tauri::AppHandle, win: tauri::WebviewWindow) {
    persist_window_state_now(&app, Some(false), Some(false), true);
    let _ = win.hide();
}

#[tauri::command]
fn start_window_drag(win: tauri::WebviewWindow) {
    let _ = win.start_dragging();
}

#[tauri::command]
fn get_setup_status() -> SetupStatus {
    inspect_setup_status()
}

#[tauri::command]
fn set_setup_target(target: String, enabled: bool) -> Result<SetupStatus, String> {
    let parsed = HookTarget::from_str_id(&target)
        .ok_or_else(|| format!("unknown setup target: {target}"))?;
    let requires_cli = match parsed {
        HookTarget::Autostart => false,
        HookTarget::AgyIde => active_agy_ide_backend().requires_cli_binary(),
        HookTarget::Claude | HookTarget::ClaudeIde | HookTarget::Agy => true,
    };
    let cli_exe = if requires_cli {
        resolve_cli_executable().ok_or_else(|| {
            "agentpacer.exe CLI binary not found next to tray app or on PATH; build or install agentpacer-cli first".to_string()
        })?
    } else {
        resolve_cli_executable().unwrap_or_default()
    };
    let tray_exe = resolve_tray_executable();
    apply_setup(parsed, &cli_exe, &tray_exe, false, !enabled)?;
    Ok(inspect_setup_status())
}

#[tauri::command]
fn enable_all_detected_hooks() -> Result<SetupStatus, String> {
    let cli_exe = resolve_cli_executable().ok_or_else(|| {
        "agentpacer.exe CLI binary not found next to tray app or on PATH; build or install agentpacer-cli first".to_string()
    })?;
    core_enable_all_detected_hooks(&cli_exe)
}

#[tauri::command]
fn get_enabled_providers() -> Vec<ProviderId> {
    let cfg = AppConfig::load_from(&config_file_path(&app_config_dir())).unwrap_or_default();
    cfg.effective_enabled_providers()
}

#[tauri::command]
fn set_provider_enabled(
    app: tauri::AppHandle,
    provider: String,
    enabled: bool,
) -> Result<Vec<ProviderId>, String> {
    let target = ProviderId::from_str_id(&provider)
        .ok_or_else(|| format!("unknown provider: {provider}"))?;
    let cfg_path = config_file_path(&app_config_dir());
    let mut cfg = AppConfig::load_from(&cfg_path).map_err(|e| e.to_string())?;
    let mut active = cfg.effective_enabled_providers();

    if enabled {
        if !active.contains(&target) {
            active.push(target);
        }
    } else {
        if active.len() <= 1 && active.contains(&target) {
            return Err("At least one vendor must remain enabled.".to_string());
        }
        active.retain(|p| *p != target);
    }

    cfg.enabled_providers = active;
    let normalized = cfg.effective_enabled_providers();
    cfg.enabled_providers = normalized.clone();
    cfg.save_to(&cfg_path).map_err(|e| e.to_string())?;

    let _ = app.emit("enabled-providers-changed", &normalized);
    Ok(normalized)
}

#[tauri::command]
fn get_pacing_mode() -> PacingMode {
    let cfg = AppConfig::load_from(&config_file_path(&app_config_dir())).unwrap_or_default();
    cfg.pacing_mode
}

#[tauri::command]
fn set_pacing_mode(app: tauri::AppHandle, mode: String) -> Result<PacingMode, String> {
    let parsed =
        PacingMode::from_str_id(&mode).ok_or_else(|| format!("unknown pacing mode: {mode}"))?;
    let cfg_path = config_file_path(&app_config_dir());
    let mut cfg = AppConfig::load_from(&cfg_path).map_err(|e| e.to_string())?;
    cfg.pacing_mode = parsed;
    cfg.save_to(&cfg_path).map_err(|e| e.to_string())?;

    let _ = app.emit("pacing-mode-changed", parsed);
    Ok(parsed)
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
    let cfg_path = config_file_path(&app_config_dir());
    let cfg = AppConfig::load_or_init_detected(&cfg_path).unwrap_or_default();
    let port = parse_port_arg(cfg.port);
    let mut srv_cfg = ServerConfig::from(&cfg);
    srv_cfg.port = port;
    srv_cfg.config_path = Some(cfg_path);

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

    let initial_auto_refresh = cfg.auto_refresh_on_reset;
    let initial_overlay_fade_mode = cfg.overlay_fade_mode;

    tauri::Builder::default()
        .manage(TrayPort(port))
        .manage(OverlayState::default())
        .manage(OverlayFadeModeState {
            mode: Mutex::new(initial_overlay_fade_mode),
        })
        .manage(RingModeState::default())
        .manage(AgyThirdPartyState::default())
        .manage(MinSizeState::default())
        .manage(AutoRefreshState {
            enabled: AtomicBool::new(initial_auto_refresh),
        })
        .manage(WindowPersistState::default())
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
            get_overlay_mode,
            set_overlay_mode,
            get_overlay_fade_mode,
            set_overlay_fade_mode,
            set_ring_mode,
            set_show_agy_third_party,
            get_auto_refresh_on_reset,
            set_auto_refresh_on_reset,
            get_setup_status,
            set_setup_target,
            enable_all_detected_hooks,
            get_enabled_providers,
            set_provider_enabled,
            get_pacing_mode,
            set_pacing_mode,
            hide_main_window,
            start_window_drag
        ])
        .setup(move |app| {
            let open_item = MenuItem::with_id(app, "open", "Open AgentPacer", true, None::<&str>)?;
            let overlay_item =
                CheckMenuItem::with_id(app, "overlay", "Overlay Mode", true, false, None::<&str>)?;
            let refresh_item =
                MenuItem::with_id(app, "refresh", "Refresh Now", true, None::<&str>)?;
            let settings_item = MenuItem::with_id(
                app,
                "settings",
                "Settings & Live Hooks…",
                true,
                None::<&str>,
            )?;
            let quit_item = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
            let menu = Menu::with_items(
                app,
                &[
                    &open_item,
                    &overlay_item,
                    &refresh_item,
                    &settings_item,
                    &quit_item,
                ],
            )?;

            if let Ok(mut guard) = app.state::<OverlayState>().menu_item.lock() {
                *guard = Some(overlay_item);
            }

            let icon = Image::from_bytes(include_bytes!("../icons/icon.png"))?;

            let initial_enabled = cfg.effective_enabled_providers();
            let initial_tooltip = store
                .load()
                .map(|s| {
                    build_tray_tooltip(&s.to_usage_report_with_pacing(
                        Utc::now(),
                        None,
                        &initial_enabled,
                        &cfg.provider_weights,
                        cfg.pacing_mode,
                    ))
                })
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
                    "refresh" => {
                        let is_overlay = app.state::<OverlayState>().enabled.load(Ordering::SeqCst);
                        if is_overlay {
                            let _ = app.emit("tray-force-refresh", ());
                        } else {
                            show_main_window(app, true);
                        }
                    }
                    "settings" => {
                        let is_overlay = app.state::<OverlayState>().enabled.load(Ordering::SeqCst);
                        if is_overlay {
                            apply_overlay_mode(app, false);
                        } else {
                            show_main_window(app, false);
                        }
                        let _ = app.emit("open-settings", ());
                    }
                    "quit" => {
                        persist_window_state_now(app, None, None, true);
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
                app.state::<WindowPersistState>()
                    .restoring
                    .store(true, Ordering::SeqCst);

                let monitors: Vec<MonitorRect> = win
                    .available_monitors()
                    .unwrap_or_default()
                    .into_iter()
                    .map(|m| monitor_to_rect(&m))
                    .collect();
                let primary: Option<MonitorRect> = win
                    .primary_monitor()
                    .ok()
                    .flatten()
                    .map(|m| monitor_to_rect(&m));

                if let Some((x, y, w, h)) =
                    resolve_restored_window_rect(&cfg.window, &monitors, primary)
                {
                    let _ = win.set_size(Size::Physical(PhysicalSize::new(w, h)));
                    let _ = win.set_position(Position::Physical(PhysicalPosition::new(x, y)));
                }
                sync_window_min_size(app.handle(), &win);

                let win_clone = win.clone();
                let app_handle = app.handle().clone();
                win.on_window_event(move |event| match event {
                    WindowEvent::CloseRequested { api, .. } => {
                        api.prevent_close();
                        persist_window_state_now(&app_handle, Some(false), Some(false), true);
                        let _ = win_clone.hide();
                    }
                    WindowEvent::Moved(_) => {
                        schedule_debounced_window_save(&app_handle);
                    }
                    WindowEvent::Resized(_) => {
                        sync_window_min_size(&app_handle, &win_clone);
                        schedule_debounced_window_save(&app_handle);
                    }
                    _ => {}
                });

                if cfg.window.overlay_mode {
                    apply_overlay_mode(app.handle(), true);
                } else if cfg.window.visible {
                    show_main_window(app.handle(), false);
                }

                app.state::<WindowPersistState>()
                    .restoring
                    .store(false, Ordering::SeqCst);
            }

            spawn_local_tooltip_and_alert_loop(app.handle().clone(), store.clone(), cfg.clone());
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running AgentPacer tray");
}

fn monitor_to_rect(m: &Monitor) -> MonitorRect {
    let pos = m.position();
    let size = m.size();
    MonitorRect {
        x: pos.x,
        y: pos.y,
        width: size.width,
        height: size.height,
    }
}

fn compute_relative_monitor_coords(
    win_x: i32,
    win_y: i32,
    win_w: u32,
    win_h: u32,
    monitor: MonitorRect,
) -> Option<(f64, f64, f64, f64)> {
    if monitor.width == 0 || monitor.height == 0 {
        return None;
    }
    let mw = f64::from(monitor.width);
    let mh = f64::from(monitor.height);
    let round6 = |v: f64| (v * 1_000_000.0).round() / 1_000_000.0;
    Some((
        round6(f64::from(win_x - monitor.x) / mw),
        round6(f64::from(win_y - monitor.y) / mh),
        round6(f64::from(win_w) / mw),
        round6(f64::from(win_h) / mh),
    ))
}

fn visible_overlap_area(
    win_x: i32,
    win_y: i32,
    win_w: u32,
    win_h: u32,
    monitors: &[MonitorRect],
) -> u64 {
    let wx1 = i64::from(win_x);
    let wy1 = i64::from(win_y);
    let wx2 = wx1 + i64::from(win_w);
    let wy2 = wy1 + i64::from(win_h);

    let mut area: u64 = 0;
    for m in monitors {
        let mx1 = i64::from(m.x);
        let my1 = i64::from(m.y);
        let mx2 = mx1 + i64::from(m.width);
        let my2 = my1 + i64::from(m.height);

        let ix1 = wx1.max(mx1);
        let iy1 = wy1.max(my1);
        let ix2 = wx2.min(mx2);
        let iy2 = wy2.min(my2);
        if ix2 > ix1 && iy2 > iy1 {
            area += (ix2 - ix1) as u64 * (iy2 - iy1) as u64;
        }
    }
    area
}

fn resolve_restored_window_rect(
    saved: &WindowStateConfig,
    monitors: &[MonitorRect],
    primary: Option<MonitorRect>,
) -> Option<(i32, i32, u32, u32)> {
    if let (Some(x), Some(y), Some(w), Some(h)) = (saved.x, saved.y, saved.width, saved.height)
        && w >= 120
        && h >= 100
    {
        let total = u64::from(w) * u64::from(h);
        if visible_overlap_area(x, y, w, h, monitors) * 2 >= total {
            return Some((x, y, w, h));
        }
    }

    let pm = primary.or_else(|| monitors.first().copied())?;
    if pm.width == 0 || pm.height == 0 {
        return None;
    }

    if let (Some(rx), Some(ry), Some(rw), Some(rh)) =
        (saved.rel_x, saved.rel_y, saved.rel_w, saved.rel_h)
        && rx.is_finite()
        && ry.is_finite()
        && rw.is_finite()
        && rh.is_finite()
        && rw > 0.0
        && rh > 0.0
    {
        let min_w = 240u32.min(pm.width);
        let min_h = 150u32.min(pm.height);
        let w = ((rw * f64::from(pm.width)).round() as u32).clamp(min_w, pm.width);
        let h = ((rh * f64::from(pm.height)).round() as u32).clamp(min_h, pm.height);
        let max_x = pm.x + pm.width.saturating_sub(w) as i32;
        let max_y = pm.y + pm.height.saturating_sub(h) as i32;
        let x = (pm.x + (rx * f64::from(pm.width)).round() as i32).clamp(pm.x, max_x);
        let y = (pm.y + (ry * f64::from(pm.height)).round() as i32).clamp(pm.y, max_y);
        return Some((x, y, w, h));
    }

    if let (Some(sw), Some(sh)) = (saved.width, saved.height)
        && sw >= 120
        && sh >= 100
    {
        let w = sw.clamp(240u32.min(pm.width), pm.width);
        let h = sh.clamp(150u32.min(pm.height), pm.height);
        let x = pm.x + (pm.width.saturating_sub(w) / 2) as i32;
        let y = pm.y + (pm.height.saturating_sub(h) / 2) as i32;
        return Some((x, y, w, h));
    }

    None
}

fn capture_window_geometry(win: &tauri::WebviewWindow, target: &mut WindowStateConfig) {
    if win.is_minimized().unwrap_or(false) || !win.is_visible().unwrap_or(false) {
        return;
    }
    let (Ok(pos), Ok(size)) = (win.outer_position(), win.inner_size()) else {
        return;
    };
    if pos.x <= -30_000 || pos.y <= -30_000 || size.width < 120 || size.height < 100 {
        return;
    }

    target.x = Some(pos.x);
    target.y = Some(pos.y);
    target.width = Some(size.width);
    target.height = Some(size.height);

    if let Ok(Some(mon)) = win.current_monitor()
        && let Some((rx, ry, rw, rh)) = compute_relative_monitor_coords(
            pos.x,
            pos.y,
            size.width,
            size.height,
            monitor_to_rect(&mon),
        )
    {
        target.rel_x = Some(rx);
        target.rel_y = Some(ry);
        target.rel_w = Some(rw);
        target.rel_h = Some(rh);
    }
}

fn persist_window_state_now(
    app: &tauri::AppHandle,
    visible_override: Option<bool>,
    overlay_override: Option<bool>,
    capture_geom: bool,
) {
    if app
        .state::<WindowPersistState>()
        .restoring
        .load(Ordering::SeqCst)
    {
        return;
    }

    let cfg_path = config_file_path(&app_config_dir());
    let Ok(mut cfg) = AppConfig::load_from(&cfg_path) else {
        return;
    };

    if let Some(win) = app.get_webview_window("main") {
        if capture_geom {
            capture_window_geometry(&win, &mut cfg.window);
        }
        cfg.window.visible = visible_override.unwrap_or_else(|| win.is_visible().unwrap_or(false));
    } else if let Some(v) = visible_override {
        cfg.window.visible = v;
    }

    cfg.window.overlay_mode = overlay_override
        .unwrap_or_else(|| app.state::<OverlayState>().enabled.load(Ordering::SeqCst));

    let _ = cfg.save_to(&cfg_path);
}

fn schedule_debounced_window_save(app: &tauri::AppHandle) {
    let persist = app.state::<WindowPersistState>();
    if persist.restoring.load(Ordering::SeqCst) {
        return;
    }
    let target_gen = persist.save_gen.fetch_add(1, Ordering::SeqCst) + 1;
    let app_handle = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(400));
        if app_handle
            .state::<WindowPersistState>()
            .save_gen
            .load(Ordering::SeqCst)
            != target_gen
        {
            return;
        }
        persist_window_state_now(&app_handle, None, None, true);
    });
}

fn show_main_window(app: &tauri::AppHandle, force_refresh: bool) {
    let Some(win) = app.get_webview_window("main") else {
        return;
    };
    let was_hidden = !win.is_visible().unwrap_or(false) || win.is_minimized().unwrap_or(false);
    let _ = win.unminimize();
    let _ = win.show();
    let _ = win.set_focus();
    persist_window_state_now(app, Some(true), Some(false), true);
    if force_refresh {
        let _ = app.emit("tray-force-refresh", ());
    } else if was_hidden {
        let _ = app.emit("tray-opened", ());
    }
}

fn apply_overlay_mode(app: &tauri::AppHandle, enabled: bool) {
    let state = app.state::<OverlayState>();
    state.enabled.store(enabled, Ordering::SeqCst);
    let generation = state.generation.fetch_add(1, Ordering::SeqCst) + 1;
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
            let _ = win.unminimize();
            let _ = win.show();
            let _ = win.set_focus();
        }
    }

    persist_window_state_now(app, Some(true), Some(enabled), true);

    let _ = app.emit("overlay-changed", enabled);
    if enabled {
        spawn_overlay_hover_watcher(app.clone(), generation);
    }
}

fn is_cursor_inside_rect(
    cursor_x: f64,
    cursor_y: f64,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
) -> bool {
    let left = f64::from(x);
    let top = f64::from(y);
    let right = left + f64::from(width);
    let bottom = top + f64::from(height);
    cursor_x >= left && cursor_x <= right && cursor_y >= top && cursor_y <= bottom
}

fn apply_overlay_fade_mode(app: &tauri::AppHandle, mode: OverlayFadeMode) -> Result<(), String> {
    let cfg_path = config_file_path(&app_config_dir());
    let mut cfg = AppConfig::load_from(&cfg_path).map_err(|e| e.to_string())?;
    cfg.overlay_fade_mode = mode;
    cfg.save_to(&cfg_path).map_err(|e| e.to_string())?;

    if let Ok(mut guard) = app.state::<OverlayFadeModeState>().mode.lock() {
        *guard = mode;
    }

    let _ = app.emit("overlay-fade-mode-changed", mode);
    Ok(())
}

fn resolve_fade_on_monitor(mode: OverlayFadeMode, monitor_count: usize) -> bool {
    match mode {
        OverlayFadeMode::Auto => monitor_count > 1,
        OverlayFadeMode::Monitor => true,
        OverlayFadeMode::Hover => false,
    }
}

fn compute_overlay_solid_state(
    cursor_x: f64,
    cursor_y: f64,
    window_rect: (i32, i32, u32, u32),
    monitor_rect: Option<(i32, i32, u32, u32)>,
    fade_mode: OverlayFadeMode,
    monitor_count: usize,
) -> bool {
    let (x, y, w, h) = if resolve_fade_on_monitor(fade_mode, monitor_count) {
        monitor_rect.unwrap_or(window_rect)
    } else {
        window_rect
    };
    !is_cursor_inside_rect(cursor_x, cursor_y, x, y, w, h)
}

/// Polls OS cursor coordinates only while click-through Overlay Mode is active so the overlay
/// adjusts opacity cleanly based on Auto/Monitor/Hover fade mode without capturing mouse input.
fn spawn_overlay_hover_watcher(app: tauri::AppHandle, generation: u64) {
    std::thread::spawn(move || {
        let mut last_solid: Option<bool> = None;
        let mut cached_monitor_count: usize = 1;
        let mut monitor_tick: u8 = 0;
        loop {
            let state = app.state::<OverlayState>();
            if !state.enabled.load(Ordering::SeqCst)
                || state.generation.load(Ordering::SeqCst) != generation
            {
                break;
            }

            if let Some(win) = app.get_webview_window("main")
                && let (Ok(cursor), Ok(pos), Ok(size)) = (
                    win.cursor_position(),
                    win.outer_position(),
                    win.outer_size(),
                )
            {
                let fade_mode = app
                    .state::<OverlayFadeModeState>()
                    .mode
                    .lock()
                    .map(|g| *g)
                    .unwrap_or(OverlayFadeMode::Auto);
                if fade_mode == OverlayFadeMode::Auto {
                    if monitor_tick == 0 {
                        cached_monitor_count = win
                            .available_monitors()
                            .map(|list| list.len().max(1))
                            .unwrap_or(1);
                    }
                    monitor_tick = (monitor_tick + 1) % 10;
                } else {
                    monitor_tick = 0;
                }
                let use_monitor = resolve_fade_on_monitor(fade_mode, cached_monitor_count);
                let monitor_rect = if use_monitor {
                    win.current_monitor().ok().flatten().map(|m| {
                        let m_pos = m.position();
                        let m_size = m.size();
                        (m_pos.x, m_pos.y, m_size.width, m_size.height)
                    })
                } else {
                    None
                };
                let solid = compute_overlay_solid_state(
                    cursor.x,
                    cursor.y,
                    (pos.x, pos.y, size.width, size.height),
                    monitor_rect,
                    fade_mode,
                    cached_monitor_count,
                );
                if Some(solid) != last_solid {
                    last_solid = Some(solid);
                    let _ = app.emit("overlay-hover", solid);
                }
            }

            std::thread::sleep(Duration::from_millis(100));
        }
    });
}

fn apply_ring_mode(app: &tauri::AppHandle, enabled: bool) {
    let state = app.state::<RingModeState>();
    state.enabled.store(enabled, Ordering::SeqCst);

    let _ = app.emit("ring-mode-changed", enabled);
}

fn apply_show_agy_third_party(app: &tauri::AppHandle, enabled: bool) {
    let state = app.state::<AgyThirdPartyState>();
    state.enabled.store(enabled, Ordering::SeqCst);

    if let Some(win) = app.get_webview_window("main") {
        sync_window_min_size(app, &win);
    }

    let _ = app.emit("agy-third-party-changed", enabled);
}

fn compute_dynamic_min_size(logical_w: f64, logical_h: f64, show_agy_3p: bool) -> (f64, f64) {
    let (portrait_w, portrait_h, landscape_w, landscape_h) = if show_agy_3p {
        (240.0, 440.0, 380.0, 220.0)
    } else {
        (240.0, 360.0, 360.0, 150.0)
    };

    if logical_h < portrait_h {
        (landscape_w, landscape_h)
    } else if logical_w < landscape_w {
        (portrait_w, portrait_h)
    } else {
        (portrait_w, landscape_h)
    }
}

fn sync_window_min_size(app: &tauri::AppHandle, win: &tauri::WebviewWindow) {
    let Ok(phys_size) = win.inner_size() else {
        return;
    };
    let scale = win.scale_factor().unwrap_or(1.0);
    let logical_w = f64::from(phys_size.width) / scale;
    let logical_h = f64::from(phys_size.height) / scale;

    let show_agy_3p = app
        .state::<AgyThirdPartyState>()
        .enabled
        .load(Ordering::SeqCst);
    let (min_w, min_h) = compute_dynamic_min_size(logical_w, logical_h, show_agy_3p);
    let target = (min_w as u32, min_h as u32);

    let min_state = app.state::<MinSizeState>();
    let should_update = min_state
        .last_applied
        .lock()
        .map(|mut guard| {
            if *guard == Some(target) {
                false
            } else {
                *guard = Some(target);
                true
            }
        })
        .unwrap_or(true);

    if should_update {
        let _ = win.set_min_size(Some(LogicalSize::new(min_w, min_h)));
    }

    if logical_w + 1.0 < min_w || logical_h + 1.0 < min_h {
        let _ = win.set_size(LogicalSize::new(logical_w.max(min_w), logical_h.max(min_h)));
    }
}

fn apply_auto_refresh_on_reset(app: &tauri::AppHandle, enabled: bool) {
    let state = app.state::<AutoRefreshState>();
    state.enabled.store(enabled, Ordering::SeqCst);

    let cfg_path = config_file_path(&app_config_dir());
    if let Ok(mut cfg) = AppConfig::load_from(&cfg_path) {
        cfg.auto_refresh_on_reset = enabled;
        let _ = cfg.save_to(&cfg_path);
    }

    let _ = app.emit("auto-refresh-changed", enabled);
}

fn collect_reset_auto_refresh_providers(
    report: &UsageReport,
    now: DateTime<Utc>,
    grace_secs: i64,
    already_refreshed: &mut HashSet<String>,
) -> Vec<ProviderId> {
    let mut providers = Vec::new();
    for p in &report.providers {
        if p.status == ProviderStatus::Unavailable {
            continue;
        }
        let mut triggered = false;
        for w in &p.windows {
            if w.reset_passed
                && w.resets_at
                    .is_some_and(|r| (now - r).num_seconds() >= grace_secs)
            {
                let key = window_key(p.provider.to_string(), w);
                if already_refreshed.insert(key) {
                    triggered = true;
                }
            }
        }
        if triggered {
            providers.push(p.provider);
        }
    }
    providers
}

/// Purely local-timer loop (zero CLI or vendor network calls): refreshes the countdown-first
/// taskbar tooltip, emits deduplicated reset/threshold alerts from cached `state.json`, and
/// requests a single verification refresh ~15s after a reset when visible & enabled.
fn spawn_local_tooltip_and_alert_loop(app: tauri::AppHandle, store: StateStore, cfg: AppConfig) {
    std::thread::spawn(move || {
        let mut notified_resets: HashSet<String> = HashSet::new();
        let mut notified_thresholds: HashSet<String> = HashSet::new();
        let mut refreshed_resets: HashSet<String> = HashSet::new();

        let cfg_path = config_file_path(&app_config_dir());

        // Seed already-passed resets on startup so stale past resets do not spam on boot.
        if let Ok(state) = store.load() {
            let live_cfg = AppConfig::load_from(&cfg_path).unwrap_or_else(|_| cfg.clone());
            let enabled = live_cfg.effective_enabled_providers();
            let report = state.to_usage_report_with_pacing(
                Utc::now(),
                None,
                &enabled,
                &live_cfg.provider_weights,
                live_cfg.pacing_mode,
            );
            for p in &report.providers {
                for w in &p.windows {
                    if w.reset_passed {
                        let key = window_key(p.provider.to_string(), w);
                        notified_resets.insert(key.clone());
                        refreshed_resets.insert(key);
                    }
                }
            }
        }

        loop {
            std::thread::sleep(Duration::from_secs(15));

            let Ok(state) = store.load() else {
                continue;
            };
            let live_cfg = AppConfig::load_from(&cfg_path).unwrap_or_else(|_| cfg.clone());
            let enabled = live_cfg.effective_enabled_providers();
            let now = Utc::now();
            let report = state.to_usage_report_with_pacing(
                now,
                None,
                &enabled,
                &live_cfg.provider_weights,
                live_cfg.pacing_mode,
            );

            if let Some(tray) = app.tray_by_id("main") {
                let tooltip = build_tray_tooltip(&report);
                let _ = tray.set_tooltip(Some(&tooltip));
            }

            let auto_refresh_enabled = app
                .state::<AutoRefreshState>()
                .enabled
                .load(Ordering::SeqCst);
            let window_visible = app.get_webview_window("main").is_some_and(|w| {
                w.is_visible().unwrap_or(false) && !w.is_minimized().unwrap_or(false)
            });
            if auto_refresh_enabled && window_visible {
                let providers = collect_reset_auto_refresh_providers(
                    &report,
                    now,
                    RESET_AUTO_REFRESH_GRACE_SECS,
                    &mut refreshed_resets,
                );
                if !providers.is_empty() {
                    let _ = app.emit("reset-auto-refresh", providers);
                }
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

fn display_remaining_pct(w: &QuotaWindow) -> f64 {
    if w.reset_passed {
        100.0
    } else {
        w.remaining_pct
    }
}

/// Build a concise countdown-first taskbar tooltip showing % remaining (kept <= 120 chars).
fn build_tray_tooltip(report: &UsageReport) -> String {
    let mut parts = Vec::new();
    for p in &report.providers {
        if let Some(best) = p
            .windows
            .iter()
            .min_by(|a, b| display_remaining_pct(a).total_cmp(&display_remaining_pct(b)))
        {
            let rem = display_remaining_pct(best);
            let countdown = if best.reset_passed {
                " (reset)".to_string()
            } else {
                best.resets_in_human
                    .as_deref()
                    .map(|h| format!(" ({h})"))
                    .unwrap_or_default()
            };
            parts.push(format!(
                "{} {} {:.0}% left{countdown}",
                p.provider, best.name, rem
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

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use agentpacer_core::config::WindowStateConfig;
    use agentpacer_core::schema::{
        Freshness, ProviderId, ProviderReport, ProviderStatus, QuotaWindow, SCHEMA_VERSION,
        UsageReport,
    };
    use chrono::{Duration as ChronoDuration, TimeZone, Utc};

    use super::{
        MonitorRect, OverlayFadeMode, build_tray_tooltip, collect_reset_auto_refresh_providers,
        compute_dynamic_min_size, compute_overlay_solid_state, compute_relative_monitor_coords,
        is_cursor_inside_rect, resolve_restored_window_rect,
    };

    #[test]
    fn cursor_rect_handles_inside_edges_outside_and_negative_coords() {
        assert!(is_cursor_inside_rect(150.0, 200.0, 100, 100, 200, 300));
        assert!(is_cursor_inside_rect(100.0, 100.0, 100, 100, 200, 300));
        assert!(is_cursor_inside_rect(300.0, 400.0, 100, 100, 200, 300));

        assert!(!is_cursor_inside_rect(99.5, 200.0, 100, 100, 200, 300));
        assert!(!is_cursor_inside_rect(300.5, 200.0, 100, 100, 200, 300));
        assert!(!is_cursor_inside_rect(150.0, 99.9, 100, 100, 200, 300));
        assert!(!is_cursor_inside_rect(150.0, 400.1, 100, 100, 200, 300));

        // Secondary monitor to the left of primary display has negative X coordinates.
        assert!(is_cursor_inside_rect(-450.0, 120.0, -600, 50, 300, 250));
        assert!(!is_cursor_inside_rect(-250.0, 120.0, -600, 50, 300, 250));
    }

    #[test]
    fn collect_reset_auto_refresh_respects_grace_and_fires_once_per_reset() {
        let base = Utc.with_ymd_and_hms(2026, 12, 12, 5, 0, 0).unwrap();
        let report = UsageReport {
            schema_version: SCHEMA_VERSION,
            generated_at: base,
            pacing_mode: None,
            global_pacing: None,
            recommended: None,
            providers: vec![
                ProviderReport {
                    provider: ProviderId::Claude,
                    status: ProviderStatus::Ok,
                    freshness: Freshness::ResetPassed,
                    source: None,
                    observed_at: Some(base - ChronoDuration::hours(1)),
                    stale_seconds: Some(3600),
                    windows: vec![QuotaWindow {
                        name: "5h".to_string(),
                        model_group: None,
                        window_minutes: Some(300),
                        used_pct: 90.0,
                        remaining_pct: 10.0,
                        resets_at: Some(base),
                        resets_in_seconds: Some(0),
                        resets_in_human: Some("reset passed".to_string()),
                        reset_passed: true,
                        pacing: None,
                    }],
                    error: None,
                    reset_credits: None,
                },
                ProviderReport {
                    provider: ProviderId::Codex,
                    status: ProviderStatus::Unavailable,
                    freshness: Freshness::Unavailable,
                    source: None,
                    observed_at: None,
                    stale_seconds: None,
                    windows: vec![QuotaWindow {
                        name: "5h".to_string(),
                        model_group: None,
                        window_minutes: Some(300),
                        used_pct: 50.0,
                        remaining_pct: 50.0,
                        resets_at: Some(base - ChronoDuration::minutes(1)),
                        resets_in_seconds: Some(0),
                        resets_in_human: Some("reset passed".to_string()),
                        reset_passed: true,
                        pacing: None,
                    }],
                    error: None,
                    reset_credits: None,
                },
            ],
        };

        let mut seen = HashSet::new();

        // Within 15s grace window -> nothing yet.
        assert!(
            collect_reset_auto_refresh_providers(
                &report,
                base + ChronoDuration::seconds(10),
                15,
                &mut seen,
            )
            .is_empty()
        );

        // At 15s past reset -> fires once for Claude only (Unavailable Codex skipped).
        assert_eq!(
            collect_reset_auto_refresh_providers(
                &report,
                base + ChronoDuration::seconds(15),
                15,
                &mut seen,
            ),
            vec![ProviderId::Claude]
        );

        // Calling again for the same resets_at -> never loops or re-fires.
        assert!(
            collect_reset_auto_refresh_providers(
                &report,
                base + ChronoDuration::seconds(60),
                15,
                &mut seen,
            )
            .is_empty()
        );

        // Subsequent cycle with a new resets_at triggers again once.
        let mut next_report = report.clone();
        let next_reset = base + ChronoDuration::hours(5);
        next_report.providers[0].windows[0].resets_at = Some(next_reset);
        assert_eq!(
            collect_reset_auto_refresh_providers(
                &next_report,
                next_reset + ChronoDuration::seconds(20),
                15,
                &mut seen,
            ),
            vec![ProviderId::Claude]
        );
    }

    #[test]
    fn tray_tooltip_shows_optimistic_100_when_window_reset_passed() {
        let now = Utc.with_ymd_and_hms(2026, 12, 12, 5, 1, 0).unwrap();
        let report = UsageReport {
            schema_version: SCHEMA_VERSION,
            generated_at: now,
            pacing_mode: None,
            global_pacing: None,
            recommended: None,
            providers: vec![ProviderReport {
                provider: ProviderId::Agy,
                status: ProviderStatus::Ok,
                freshness: Freshness::ResetPassed,
                source: None,
                observed_at: Some(now - ChronoDuration::minutes(20)),
                stale_seconds: Some(1200),
                windows: vec![QuotaWindow {
                    name: "5h".to_string(),
                    model_group: Some("gemini".to_string()),
                    window_minutes: Some(300),
                    used_pct: 88.0,
                    remaining_pct: 12.0,
                    resets_at: Some(now - ChronoDuration::minutes(1)),
                    resets_in_seconds: Some(0),
                    resets_in_human: Some("reset passed".to_string()),
                    reset_passed: true,
                    pacing: None,
                }],
                error: None,
                reset_credits: None,
            }],
        };

        let tooltip = build_tray_tooltip(&report);
        assert!(
            tooltip.contains("agy 5h 100% left (reset)"),
            "unexpected tooltip: {tooltip}"
        );
    }

    #[test]
    fn dynamic_min_size_prevents_dead_zone_and_allows_orientation_switch() {
        // Without Agy 3P: portrait min 240x360, landscape min 360x150.
        assert_eq!(
            compute_dynamic_min_size(440.0, 580.0, false),
            (240.0, 150.0)
        );
        assert_eq!(
            compute_dynamic_min_size(260.0, 420.0, false),
            (240.0, 360.0)
        );
        assert_eq!(
            compute_dynamic_min_size(520.0, 180.0, false),
            (360.0, 150.0)
        );

        // With Agy 3P enabled: portrait min 240x440, landscape min 380x220.
        assert_eq!(compute_dynamic_min_size(440.0, 580.0, true), (240.0, 220.0));
        assert_eq!(compute_dynamic_min_size(260.0, 460.0, true), (240.0, 440.0));
        assert_eq!(compute_dynamic_min_size(520.0, 260.0, true), (380.0, 220.0));
    }

    #[test]
    fn overlay_solid_state_handles_auto_monitor_and_hover_modes() {
        let win_rect = (-1800, 100, 360, 180);
        let side_monitor = Some((-1920, 0, 1920, 1080));

        // Hover mode (and Auto on 1 display): solid normally, fades while cursor hovers inside overlay.
        for (mode, count) in [(OverlayFadeMode::Hover, 2), (OverlayFadeMode::Auto, 1)] {
            assert!(!compute_overlay_solid_state(
                -1600.0,
                180.0,
                win_rect,
                side_monitor,
                mode,
                count,
            ));
            assert!(compute_overlay_solid_state(
                -200.0,
                900.0,
                win_rect,
                side_monitor,
                mode,
                count,
            ));
            assert!(compute_overlay_solid_state(
                500.0,
                500.0,
                win_rect,
                side_monitor,
                mode,
                count,
            ));
        }

        // Monitor mode (and Auto on 2+ displays): solid on other monitors, fades on this monitor.
        for (mode, count) in [(OverlayFadeMode::Monitor, 1), (OverlayFadeMode::Auto, 2)] {
            assert!(compute_overlay_solid_state(
                500.0,
                500.0,
                win_rect,
                side_monitor,
                mode,
                count,
            ));
            assert!(!compute_overlay_solid_state(
                -1600.0,
                180.0,
                win_rect,
                side_monitor,
                mode,
                count,
            ));
            assert!(!compute_overlay_solid_state(
                -200.0,
                900.0,
                win_rect,
                side_monitor,
                mode,
                count,
            ));
        }
    }

    #[test]
    fn restored_window_rect_keeps_connected_monitor_and_scales_proportionally_on_fallback() {
        let primary_1080 = MonitorRect {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        };
        let side_1080 = MonitorRect {
            x: -1920,
            y: 0,
            width: 1920,
            height: 1080,
        };
        let primary_4k = MonitorRect {
            x: 0,
            y: 0,
            width: 3840,
            height: 2160,
        };

        // Window placed on left side 1080p monitor at offset (+1600, +660) with size 300x400.
        let (rx, ry, rw, rh) =
            compute_relative_monitor_coords(-320, 660, 300, 400, side_1080).unwrap();
        let saved = WindowStateConfig {
            x: Some(-320),
            y: Some(660),
            width: Some(300),
            height: Some(400),
            rel_x: Some(rx),
            rel_y: Some(ry),
            rel_w: Some(rw),
            rel_h: Some(rh),
            visible: true,
            overlay_mode: true,
        };

        // 1. Side monitor still connected -> exact saved coordinates restored.
        assert_eq!(
            resolve_restored_window_rect(&saved, &[primary_1080, side_1080], Some(primary_1080)),
            Some((-320, 660, 300, 400))
        );

        // 2. Side monitor unplugged, primary is same 1080p resolution -> same relative spot & size.
        assert_eq!(
            resolve_restored_window_rect(&saved, &[primary_1080], Some(primary_1080)),
            Some((1600, 660, 300, 400))
        );

        // 3. Side monitor unplugged, primary is 4K -> scales proportionally (2x on each axis).
        assert_eq!(
            resolve_restored_window_rect(&saved, &[primary_4k], Some(primary_4k)),
            Some((3200, 1320, 600, 800))
        );

        // 4. Unplugged large monitor falling back to compact display clamps safely inside bounds.
        let small_primary = MonitorRect {
            x: 0,
            y: 0,
            width: 800,
            height: 600,
        };
        let offscreen = WindowStateConfig {
            x: Some(4000),
            y: Some(2000),
            width: Some(700),
            height: Some(500),
            rel_x: Some(0.95),
            rel_y: Some(0.95),
            rel_w: Some(0.6),
            rel_h: Some(0.5),
            visible: true,
            overlay_mode: false,
        };
        let (fx, fy, fw, fh) =
            resolve_restored_window_rect(&offscreen, &[small_primary], Some(small_primary))
                .unwrap();
        assert_eq!((fw, fh), (480, 300));
        assert!(fx >= 0 && fx + fw as i32 <= 800);
        assert!(fy >= 0 && fy + fh as i32 <= 600);
    }
}
