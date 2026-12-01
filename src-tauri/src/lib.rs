mod audio;
mod display;
mod input;
mod placement;
mod shortcut;
mod single_instance;

#[cfg(target_os = "windows")]
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;
use tauri::window::Color;
use tauri::{
    image::Image,
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    Emitter, Manager, Theme, WebviewUrl, WebviewWindow, WebviewWindowBuilder,
};
#[cfg(target_os = "windows")]
use window_vibrancy::{apply_acrylic, apply_blur, apply_mica};
#[cfg(target_os = "windows")]
use windows::Win32::Foundation::{COLORREF, HWND};
#[cfg(target_os = "windows")]
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMSBT_TABBEDWINDOW, DWMWA_SYSTEMBACKDROP_TYPE,
};
#[cfg(target_os = "windows")]
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowLongW, SetLayeredWindowAttributes, SetWindowLongW, GWL_EXSTYLE, LWA_ALPHA,
    WS_EX_LAYERED,
};
use winreg::{enums::*, RegKey};

#[cfg(not(target_os = "windows"))]
fn apply_window_effect(_window: &WebviewWindow) {}

#[cfg(not(target_os = "windows"))]
fn set_window_alpha(_window: &WebviewWindow, _alpha: u8) -> Result<(), String> {
    Ok(())
}

// Embed icons at compile time for true portability
const ICON_WHITE_BYTES: &[u8] = include_bytes!("../icons/icon_white.png");
const ICON_BLACK_BYTES: &[u8] = include_bytes!("../icons/icon_black.png");
const TRAY_MENU_WIDTH: f64 = 192.0;
const TRAY_MENU_COMPACT_EXPANDED_WIDTH: f64 = 390.0;
const TRAY_MENU_DEVICE_EXPANDED_WIDTH: f64 = 460.0;
const TRAY_MENU_HEIGHT: f64 = 326.0;
const TRAY_MENU_EXPANDED_HEIGHT: f64 = 340.0;

fn tray_menu_expanded_width(submenu: Option<&str>) -> f64 {
    match submenu {
        Some("playback") | Some("recording") | Some("shortcut") => TRAY_MENU_DEVICE_EXPANDED_WIDTH,
        Some(_) => TRAY_MENU_COMPACT_EXPANDED_WIDTH,
        None => TRAY_MENU_WIDTH,
    }
}

fn is_light_mode_registry() -> bool {
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    if let Ok(key) =
        hkcu.open_subkey("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize")
    {
        if let Ok(val) = key.get_value::<u32, _>("SystemUsesLightTheme") {
            return val == 1;
        }
        if let Ok(val) = key.get_value::<u32, _>("AppsUseLightTheme") {
            return val == 1;
        }
    }
    false
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum BlurStyle {
    Mica,
    MicaAlt,
    Acrylic,
    Blur,
}

pub struct AppState {
    pub is_visible: AtomicBool,
    pub last_blur: AtomicU64,
    pub last_show: AtomicU64,
    pub height_cache: Mutex<f64>,
    pub blur_style: Mutex<BlurStyle>,

    anchor: Mutex<Option<placement::Rect>>,
    tray: Mutex<Option<tauri::tray::TrayIcon>>,
}

#[derive(serde::Serialize)]
struct TrayMenuDevice {
    id: String,
    name: String,
    is_default: bool,
}

#[derive(serde::Serialize)]
struct TrayMenuState {
    playback_devices: Vec<TrayMenuDevice>,
    recording_devices: Vec<TrayMenuDevice>,
    autostart: bool,
    blur_style: String,
    controls: PanelVisibility,
    shortcut: shortcut::Status,
}

#[derive(Clone, Copy, PartialEq, serde::Serialize)]
struct PanelVisibility {
    speaker: bool,
    microphone: bool,
    brightness: bool,
    mouse_speed: bool,
    volume_mixer: bool,
}

fn blur_style_key(style: BlurStyle) -> &'static str {
    match style {
        BlurStyle::Mica => "mica",
        BlurStyle::MicaAlt => "mica_alt",
        BlurStyle::Acrylic => "acrylic",
        BlurStyle::Blur => "blur",
    }
}

fn panel_visibility_value_name(key: &str) -> Option<&'static str> {
    match key {
        "speaker" => Some("ShowSpeaker"),
        "microphone" => Some("ShowMicrophone"),
        "brightness" => Some("ShowBrightness"),
        "mouse_speed" => Some("ShowMouseSpeed"),
        "volume_mixer" => Some("ShowVolumeMixer"),
        _ => None,
    }
}

fn read_panel_visibility() -> PanelVisibility {
    let defaults = PanelVisibility {
        speaker: true,
        microphone: true,
        brightness: true,
        mouse_speed: true,
        volume_mixer: true,
    };

    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let Ok(key) = hkcu.open_subkey("Software\\WinControlCenter") else {
        return defaults;
    };

    let read_bool = |name: &str, default: bool| -> bool {
        key.get_value::<u32, _>(name)
            .map(|value| value != 0)
            .unwrap_or(default)
    };

    PanelVisibility {
        speaker: read_bool("ShowSpeaker", defaults.speaker),
        microphone: read_bool("ShowMicrophone", defaults.microphone),
        brightness: read_bool("ShowBrightness", defaults.brightness),
        mouse_speed: read_bool("ShowMouseSpeed", defaults.mouse_speed),
        volume_mixer: read_bool("ShowVolumeMixer", defaults.volume_mixer),
    }
}

fn panel_visibility_enabled(visibility: PanelVisibility, key: &str) -> Option<bool> {
    match key {
        "speaker" => Some(visibility.speaker),
        "microphone" => Some(visibility.microphone),
        "brightness" => Some(visibility.brightness),
        "mouse_speed" => Some(visibility.mouse_speed),
        "volume_mixer" => Some(visibility.volume_mixer),
        _ => None,
    }
}

fn set_panel_visibility_value(key: &str, enabled: bool) -> Result<(), String> {
    let value_name = panel_visibility_value_name(key)
        .ok_or_else(|| format!("Unknown panel visibility key: {}", key))?;
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let (settings, _) = hkcu
        .create_subkey("Software\\WinControlCenter")
        .map_err(|e| e.to_string())?;
    settings
        .set_value(value_name, &(enabled as u32))
        .map_err(|e| e.to_string())
}

// Every write acknowledges the actual Windows operation, not just enqueueing it.
#[tauri::command]
async fn set_system_volume(
    state: tauri::State<'_, audio::AudioState>,
    vol: f32,
) -> Result<(), String> {
    state.mutate(audio::AudioMutation::MasterVolume(vol)).await
}
#[tauri::command]
async fn set_mic_volume(
    state: tauri::State<'_, audio::AudioState>,
    vol: f32,
) -> Result<(), String> {
    state.mutate(audio::AudioMutation::MicVolume(vol)).await
}
#[tauri::command]
async fn set_app_volume(
    state: tauri::State<'_, audio::AudioState>,
    id: String,
    vol: f32,
) -> Result<(), String> {
    state.mutate(audio::AudioMutation::AppVolume(id, vol)).await
}
#[tauri::command]
async fn set_app_mute(
    state: tauri::State<'_, audio::AudioState>,
    id: String,
    mute: bool,
) -> Result<(), String> {
    state.mutate(audio::AudioMutation::AppMute(id, mute)).await
}
#[tauri::command]
async fn set_system_mute(
    state: tauri::State<'_, audio::AudioState>,
    mute: bool,
) -> Result<(), String> {
    state.mutate(audio::AudioMutation::MasterMute(mute)).await
}
#[tauri::command]
async fn set_mic_mute(
    state: tauri::State<'_, audio::AudioState>,
    mute: bool,
) -> Result<(), String> {
    state.mutate(audio::AudioMutation::MicMute(mute)).await
}
#[tauri::command]
async fn get_system_volume(
    state: tauri::State<'_, audio::AudioState>,
) -> Result<(f32, bool), String> {
    state.request(audio::AudioRequest::GetMasterVolume).await
}
#[tauri::command]
async fn get_mic_volume(state: tauri::State<'_, audio::AudioState>) -> Result<(f32, bool), String> {
    state.request(audio::AudioRequest::GetMicVolume).await
}
#[tauri::command]
async fn get_app_volumes(
    state: tauri::State<'_, audio::AudioState>,
) -> Result<Vec<audio::AppVolume>, String> {
    state.request(audio::AudioRequest::GetAppVolumes).await
}

#[tauri::command]
fn reapply_effects(window: tauri::WebviewWindow) {
    #[cfg(target_os = "windows")]
    {
        let app_state = window.state::<AppState>();
        let should_restore_alpha = app_state.is_visible.load(Ordering::SeqCst);
        let _ = set_window_alpha(&window, 0);

        // Preserve the measured content size when changing material.
        apply_window_effect(&window);

        let _ = window.set_background_color(Some(Color(0, 0, 0, 0)));
        if should_restore_alpha {
            std::thread::sleep(std::time::Duration::from_millis(35));
            let _ = set_window_alpha(&window, 255);
        }
    }
}

#[cfg(target_os = "windows")]
fn window_hwnd(window: &WebviewWindow) -> Result<HWND, String> {
    let handle = window.window_handle().map_err(|e| e.to_string())?;
    let raw = handle.as_raw();

    let hwnd_isize = match raw {
        RawWindowHandle::Win32(h) => h.hwnd.get(),
        _ => return Err("Not a Windows window".to_string()),
    };

    Ok(HWND(hwnd_isize))
}

#[cfg(target_os = "windows")]
fn set_window_alpha(window: &WebviewWindow, alpha: u8) -> Result<(), String> {
    let hwnd = window_hwnd(window)?;

    unsafe {
        let style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        let layered_style = style | WS_EX_LAYERED.0;
        SetWindowLongW(hwnd, GWL_EXSTYLE, layered_style as i32);
        SetLayeredWindowAttributes(hwnd, COLORREF(0), alpha, LWA_ALPHA)
            .map_err(|e| e.to_string())?;
    }

    Ok(())
}

#[cfg(target_os = "windows")]
fn apply_window_effect(window: &WebviewWindow) {
    let is_light = is_light_mode_registry();
    let state = window.state::<AppState>();
    let style = *state.blur_style.lock().unwrap();

    println!(
        "Applying transparency effect (Light Mode: {}). Style: {:?}",
        is_light, style
    );

    let _ = window.set_background_color(Some(Color(0, 0, 0, 0)));

    // CRITICAL: Always reset DWM backdrop to NONE first to prevent stuck states
    let _ = reset_mica_custom(window);

    // KICK DWM: Toggle shadow off/on to force repaint of non-client area
    // This is often required when switching between Mica and Acrylic/Blur
    let _ = window.set_shadow(false);
    let _ = window.set_shadow(true);

    // Tiny sleep to ensure DWM catches up (prevent black flash artifact)
    std::thread::sleep(std::time::Duration::from_millis(20));

    let is_dark_mode = !is_light;
    let acrylic_tint = if is_light {
        (245, 245, 245, 72)
    } else {
        (28, 28, 28, 96)
    };
    let blur_tint = if is_light {
        (255, 255, 255, 32)
    } else {
        (24, 24, 24, 72)
    };

    let res = match style {
        BlurStyle::Mica => apply_mica(window, Some(is_dark_mode)).map_err(|e| format!("{:?}", e)),
        BlurStyle::MicaAlt => apply_mica_alt_custom(window),
        BlurStyle::Acrylic => {
            apply_acrylic(window, Some(acrylic_tint)).map_err(|e| format!("{:?}", e))
        }
        BlurStyle::Blur => apply_blur(window, Some(blur_tint)).map_err(|e| format!("{:?}", e)),
    };

    if let Err(e) = res {
        println!("{:?} failed: {}. Fallback to Mica Alt...", style, e);
        if let Err(e2) = apply_mica_alt_custom(window) {
            println!("Fallback Mica Alt also failed: {:?}", e2);
        }
    } else {
        println!("{:?} applied successfully.", style);
    }

    // WebView2 transparency on Windows requires alpha 0. Non-zero alpha can be
    // treated as an opaque layer and makes Acrylic/Blur look like solid white.
    let _ = window.set_background_color(Some(Color(0, 0, 0, 0)));
}

#[cfg(target_os = "windows")]
fn reset_mica_custom(window: &WebviewWindow) -> Result<(), String> {
    let handle = window.window_handle().map_err(|e| e.to_string())?;
    let raw = handle.as_raw();

    let hwnd_isize = match raw {
        RawWindowHandle::Win32(h) => h.hwnd.get(),
        _ => return Err("Not a Windows window".to_string()),
    };

    let hwnd = HWND(hwnd_isize);

    unsafe {
        // Reset to DWMSBT_NONE before applying the next effect. AUTO can leave
        // stale black surfaces when switching between Mica, Acrylic and Blur.
        let val: u32 = 1;
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_SYSTEMBACKDROP_TYPE,
            &val as *const _ as *const _,
            std::mem::size_of::<u32>() as u32,
        )
        .map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[cfg(target_os = "windows")]
fn apply_mica_alt_custom(window: &WebviewWindow) -> Result<(), String> {
    let handle = window.window_handle().map_err(|e| e.to_string())?;
    let raw = handle.as_raw();

    let hwnd_isize = match raw {
        RawWindowHandle::Win32(h) => h.hwnd.get(),
        _ => return Err("Not a Windows window".to_string()),
    };

    let hwnd = HWND(hwnd_isize);

    unsafe {
        let val = DWMSBT_TABBEDWINDOW; // 4 = DWMSBT_TABBEDWINDOW
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_SYSTEMBACKDROP_TYPE,
            &val as *const _ as *const _,
            std::mem::size_of::<u32>() as u32,
        )
        .map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[tauri::command]
async fn get_monitor_brightness(
    state: tauri::State<'_, display::BrightnessState>,
) -> Result<Vec<display::MonitorBrightness>, String> {
    display::get_monitor_brightness(&state).await
}

#[tauri::command]
async fn set_monitor_brightness(
    state: tauri::State<'_, display::BrightnessState>,
    id: String,
    val: f32,
) -> Result<(), String> {
    display::set_monitor_brightness(&state, id, val).await
}

#[tauri::command]
fn get_mouse_speed() -> Result<u32, String> {
    input::get_mouse_sensitivity().map_err(|e| e.to_string())
}

#[tauri::command]
fn set_mouse_speed(val: u32) -> Result<(), String> {
    input::set_mouse_sensitivity(val).map_err(|e| e.to_string())
}

#[tauri::command]
fn get_panel_visibility() -> PanelVisibility {
    read_panel_visibility()
}

#[tauri::command]
async fn get_tray_menu_state(app: tauri::AppHandle) -> Result<TrayMenuState, String> {
    let audio = app.state::<audio::AudioState>();
    let playback = audio
        .request(audio::AudioRequest::GetPlaybackDevices)
        .await
        .unwrap_or_default();
    let recording = audio
        .request(audio::AudioRequest::GetCaptureDevices)
        .await
        .unwrap_or_default();
    let app_state = app.state::<AppState>();
    let current_style = *app_state.blur_style.lock().unwrap();

    Ok(TrayMenuState {
        playback_devices: playback
            .into_iter()
            .map(|d| TrayMenuDevice {
                id: d.id,
                name: d.name,
                is_default: d.is_default,
            })
            .collect(),
        recording_devices: recording
            .into_iter()
            .map(|d| TrayMenuDevice {
                id: d.id,
                name: d.name,
                is_default: d.is_default,
            })
            .collect(),
        autostart: get_autostart(),
        blur_style: blur_style_key(current_style).to_string(),
        controls: read_panel_visibility(),
        shortcut: app.state::<shortcut::ShortcutState>().status(),
    })
}

#[tauri::command]
async fn set_shortcut(
    app: tauri::AppHandle,
    settings: shortcut::Settings,
) -> Result<shortcut::Status, String> {
    app.state::<shortcut::ShortcutState>().set(settings).await
}

#[tauri::command]
async fn tray_menu_action(
    app: tauri::AppHandle,
    action: String,
    value: Option<String>,
) -> Result<(), String> {
    match action.as_str() {
        "quit" => {
            app.exit(0);
        }
        "autostart" => {
            let current = get_autostart();
            set_autostart(!current)?;
        }
        "playback" | "recording" => {
            let device_id = value.ok_or("缺少音频设备 ID")?;
            let switch = app.state::<audio::DeviceSwitch>();
            switch.set_default(device_id, action == "recording").await?;
        }
        "style" => {
            let style_key = value.unwrap_or_else(|| "mica_alt".to_string());
            let new_style = match style_key.as_str() {
                "mica" => BlurStyle::Mica,
                "mica_alt" => BlurStyle::MicaAlt,
                "acrylic" => BlurStyle::Acrylic,
                "blur" => BlurStyle::Blur,
                _ => BlurStyle::MicaAlt,
            };

            set_saved_blur_style(new_style)?;
            {
                let state = app.state::<AppState>();
                *state.blur_style.lock().unwrap() = new_style;
            }

            if let Some(window) = app.get_webview_window("main") {
                let _ = app.run_on_main_thread(move || reapply_effects(window));
            }
        }
        "control" => {
            if let Some(key) = value {
                let current_visibility = read_panel_visibility();
                let current = panel_visibility_enabled(current_visibility, &key)
                    .ok_or_else(|| format!("Unknown panel visibility key: {}", key))?;
                set_panel_visibility_value(&key, !current)?;
                let next_visibility = read_panel_visibility();
                let _ = app.emit("panel-visibility-changed", next_visibility);
            }
        }
        _ => return Err("未知菜单操作".into()),
    }

    if action != "control" {
        if let Some(window) = app.get_webview_window("tray-menu") {
            let _ = window.hide();
        }
    }

    Ok(())
}

#[tauri::command]
fn set_tray_menu_expanded(
    app: tauri::AppHandle,
    expanded: bool,
    submenu: Option<String>,
) -> Result<(), String> {
    if let Some(window) = app.get_webview_window("tray-menu") {
        let anchor = *app.state::<AppState>().anchor.lock().unwrap();
        if let Some(anchor) = anchor {
            placement::place_menu(
                &window,
                anchor,
                if expanded {
                    tray_menu_expanded_width(submenu.as_deref())
                } else {
                    TRAY_MENU_WIDTH
                },
                if expanded {
                    TRAY_MENU_EXPANDED_HEIGHT
                } else {
                    TRAY_MENU_HEIGHT
                },
            )?;
        }
    }
    Ok(())
}

#[tauri::command]
fn hide_tray_menu(app: tauri::AppHandle) {
    if let Some(window) = app.get_webview_window("tray-menu") {
        let _ = window.hide();
    }
}

#[tauri::command]
fn get_panel_active(app: tauri::AppHandle) -> bool {
    app.state::<AppState>().is_visible.load(Ordering::SeqCst)
}

#[tauri::command]
fn resize_window(app: tauri::AppHandle, height: f64) -> Result<(), String> {
    if !height.is_finite() || !(1.0..=100_000.0).contains(&height) {
        return Err("无效窗口高度".into());
    }
    let state = app.state::<AppState>();
    let changed = {
        let mut cached = state.height_cache.lock().unwrap();
        let changed = (*cached - height).abs() >= 1.0;
        *cached = height;
        changed
    };
    let anchor = *state.anchor.lock().unwrap();
    if changed && state.is_visible.load(Ordering::SeqCst) {
        if let (Some(window), Some(anchor)) = (app.get_webview_window("main"), anchor) {
            placement::place(&window, anchor, 360.0, height)?;
        }
    }
    Ok(())
}

fn monotonic_ms() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as u64 + 1000
}

fn hide_panel(app: &tauri::AppHandle) {
    let state = app.state::<AppState>();
    state.is_visible.store(false, Ordering::SeqCst);
    state.last_blur.store(monotonic_ms(), Ordering::SeqCst);
    if let Some(window) = app.get_webview_window("main") {
        let _ = set_window_alpha(&window, 0);
        let _ = window.set_position(tauri::PhysicalPosition::new(-32000, -32000));
    }
    let _ = app.emit_to("main", "panel-active-changed", false);
}

fn show_panel(app: &tauri::AppHandle, anchor: placement::Rect) -> Result<(), String> {
    let state = app.state::<AppState>();
    let window = app.get_webview_window("main").ok_or("面板窗口不可用")?;
    let height = *state.height_cache.lock().unwrap();
    placement::place(&window, anchor, 360.0, height)?;
    *state.anchor.lock().unwrap() = Some(anchor);
    state.last_show.store(monotonic_ms(), Ordering::SeqCst);
    state.is_visible.store(true, Ordering::SeqCst);
    let _ = window.set_focus();
    set_window_alpha(&window, 255)?;
    let _ = app.emit_to("main", "panel-active-changed", true);
    Ok(())
}

fn toggle_shortcut_panel(app: &tauri::AppHandle, generation: u64) {
    if !app
        .state::<shortcut::ShortcutState>()
        .is_current(generation)
    {
        return;
    }
    if let Some(menu) = app.get_webview_window("tray-menu") {
        let _ = menu.hide();
    }
    let state = app.state::<AppState>();
    if state.is_visible.load(Ordering::SeqCst) {
        hide_panel(app);
        return;
    }
    let scale = app
        .get_webview_window("main")
        .and_then(|w| w.scale_factor().ok())
        .unwrap_or(1.0);
    let anchor = app
        .tray_by_id("main")
        .and_then(|t| t.rect().ok().flatten())
        .map(|rect| placement::Rect::from_tray(rect, scale))
        .or_else(|| *state.anchor.lock().unwrap());
    if let Some(anchor) = anchor {
        if let Err(error) = show_panel(app, anchor) {
            eprintln!("快捷键显示面板失败：{error}");
        }
    }
}

fn update_tray_icon_for_theme(app: &tauri::AppHandle, theme: Theme) {
    let icon_bytes = match theme {
        Theme::Light => ICON_BLACK_BYTES,
        _ => ICON_WHITE_BYTES,
    };

    println!(
        "System Theme changed to: {:?}, loading from embedded bytes",
        theme
    );

    if let Ok(icon) = Image::from_bytes(icon_bytes) {
        if let Some(tray) = app.tray_by_id("main") {
            let _ = tray.set_icon(Some(icon));
        }
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // Keep the guard alive until the event loop returns. Duplicate launches
    // exit before creating WebViews, tray icons or hardware worker threads.
    let _instance = match single_instance::InstanceGuard::acquire() {
        Ok(Some(guard)) => guard,
        Ok(None) => return,
        Err(error) => {
            eprintln!("无法检查应用实例：{error}");
            std::process::exit(1);
        }
    };
    tauri::Builder::default()
        .setup(|app| {
            app.manage(audio::AudioState::new());
            app.manage(audio::DeviceSwitch::default());
            app.manage(display::BrightnessState::default());

            app.manage(AppState {
                is_visible: AtomicBool::new(false),
                last_blur: AtomicU64::new(0),
                last_show: AtomicU64::new(0),
                height_cache: Mutex::new(400.0),
                blur_style: Mutex::new(get_saved_blur_style()),
                anchor: Mutex::new(None),
                tray: Mutex::new(None),
            });

            // Setup tray
            let window = app.get_webview_window("main").unwrap();

            let _ = window.set_decorations(false);
            let _ = window.set_shadow(true); // RESTORE SHADOW: Required for rounded corners
            let _ = window.set_title("");

            // CRITICAL: Explicitly clear background color to ensure transparency
            let _ = window.set_background_color(Some(Color(0, 0, 0, 0)));
            let _ = set_window_alpha(&window, 0);
            let _ = window.set_position(tauri::Position::Physical(tauri::PhysicalPosition {
                x: -32000,
                y: -32000,
            }));
            let _ = window.show();

            #[cfg(target_os = "windows")]
            {
                let w = window.clone();
                tauri::async_runtime::spawn(async move {
                    // Keep the WebView warm offscreen so tray toggles never expose
                    // WebView2's default white first frame.

                    // Initial apply
                    apply_window_effect(&w);

                    // Delayed fix - reduced time for faster startup
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                    apply_window_effect(&w);
                    let _ = w.set_background_color(Some(Color(0, 0, 0, 0)));
                    println!("VIBRANCY APPLIED: Mica Alt Custom + Clean");
                });
            }

            let tray_menu_window =
                WebviewWindowBuilder::new(app, "tray-menu", WebviewUrl::App("/#menu".into()))
                    .title("")
                    .inner_size(TRAY_MENU_WIDTH, TRAY_MENU_HEIGHT)
                    .decorations(false)
                    .transparent(true)
                    .background_color(Color(0, 0, 0, 0))
                    .resizable(false)
                    .visible(false)
                    .always_on_top(true)
                    .shadow(false)
                    .skip_taskbar(true)
                    .build()?;
            let _ = tray_menu_window.set_background_color(Some(Color(0, 0, 0, 0)));

            // Initial theme from registry (more reliable than window.theme() at start)
            let theme = if is_light_mode_registry() {
                Theme::Light
            } else {
                Theme::Dark
            };
            let icon_bytes = match theme {
                Theme::Light => ICON_BLACK_BYTES,
                _ => ICON_WHITE_BYTES,
            };
            let initial_icon = Image::from_bytes(icon_bytes)
                .unwrap_or_else(|_| app.default_window_icon().unwrap().clone());

            let _tray = TrayIconBuilder::with_id("main")
                .icon(initial_icon)
                .tooltip("Win Control Center")
                .show_menu_on_left_click(false)
                .on_tray_icon_event(|tray, event| {
                    // Windows emits separate Down and Up events. Toggle once, on release.
                    if let TrayIconEvent::Click {
                        button,
                        button_state: MouseButtonState::Up,
                        rect,
                        ..
                    } = event
                    {
                        let app = tray.app_handle();
                        let state = app.state::<AppState>();
                        let scale = app
                            .get_webview_window("main")
                            .and_then(|w| w.scale_factor().ok())
                            .unwrap_or(1.0);
                        let anchor = placement::Rect::from_tray(rect, scale);
                        *state.anchor.lock().unwrap() = Some(anchor);
                        match button {
                            MouseButton::Right => {
                                hide_panel(app);
                                if let Some(menu) = app.get_webview_window("tray-menu") {
                                    let _ = app.emit_to("tray-menu", "tray-menu-open", ());
                                    if placement::place_menu(
                                        &menu,
                                        anchor,
                                        TRAY_MENU_WIDTH,
                                        TRAY_MENU_HEIGHT,
                                    )
                                    .is_ok()
                                    {
                                        let _ = menu.show();
                                        let _ = menu.set_focus();
                                    }
                                }
                            }
                            MouseButton::Left => {
                                if let Some(menu) = app.get_webview_window("tray-menu") {
                                    let _ = menu.hide();
                                }
                                if state.is_visible.load(Ordering::SeqCst) {
                                    // The release following a double-click should
                                    // not immediately close the newly shown panel.
                                    if monotonic_ms()
                                        .saturating_sub(state.last_show.load(Ordering::SeqCst))
                                        >= 500
                                    {
                                        hide_panel(app);
                                    }
                                } else if monotonic_ms()
                                    .saturating_sub(state.last_blur.load(Ordering::SeqCst))
                                    >= 250
                                {
                                    if let Err(error) = show_panel(app, anchor) {
                                        eprintln!("显示面板失败：{error}");
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                })
                .build(app)?;

            if let Some(state) = app.try_state::<AppState>() {
                *state.tray.lock().unwrap() = Some(_tray);
            }

            if let Some(window) = app.get_webview_window("main") {
                let w = window.clone();
                let app_handle = app.handle().clone();
                window.on_window_event(move |event| match event {
                    tauri::WindowEvent::Focused(false) => {
                        let state = app_handle.state::<AppState>();
                        if !state.is_visible.load(Ordering::SeqCst) {
                            return;
                        }
                        if monotonic_ms().saturating_sub(state.last_show.load(Ordering::SeqCst))
                            >= 300
                        {
                            hide_panel(&app_handle);
                        }
                    }
                    tauri::WindowEvent::ThemeChanged(_) => {
                        // Re-apply window effect to match new theme
                        let w_clone = w.clone();
                        let handle = app_handle.clone();
                        tauri::async_runtime::spawn(async move {
                            // Small delay to ensure registry/system state propagates if needed
                            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                            let h = handle.clone();
                            let _ = handle.run_on_main_thread(move || {
                                update_tray_icon_for_theme(
                                    &h,
                                    if is_light_mode_registry() {
                                        Theme::Light
                                    } else {
                                        Theme::Dark
                                    },
                                );
                                apply_window_effect(&w_clone);
                            });
                        });
                    }
                    _ => {}
                });
            }

            if let Some(window) = app.get_webview_window("tray-menu") {
                let w = window.clone();
                window.on_window_event(move |event| {
                    if let tauri::WindowEvent::Focused(false) = event {
                        let _ = w.hide();
                    }
                });
            }

            let shortcut_app = app.handle().clone();
            app.manage(shortcut::ShortcutState::new(move |generation| {
                let handle = shortcut_app.clone();
                let _ = shortcut_app
                    .run_on_main_thread(move || toggle_shortcut_panel(&handle, generation));
            })?);

            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_system_volume,
            set_system_volume,
            get_mic_volume,
            set_mic_volume,
            set_system_mute,
            set_mic_mute,
            get_app_volumes,
            set_app_volume,
            set_app_mute,
            get_monitor_brightness,
            set_monitor_brightness,
            get_mouse_speed,
            set_mouse_speed,
            get_panel_visibility,
            get_panel_active,
            resize_window,
            get_tray_menu_state,
            set_shortcut,
            tray_menu_action,
            set_tray_menu_expanded,
            hide_tray_menu
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}

fn get_autostart() -> bool {
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    if let Ok(run) = hkcu.open_subkey("Software\\Microsoft\\Windows\\CurrentVersion\\Run") {
        let app_name = "WinControlCenter";
        // Check if value exists
        return run.get_value::<String, _>(app_name).is_ok();
    }
    false
}

fn set_autostart(enable: bool) -> Result<(), String> {
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let run = hkcu
        .open_subkey_with_flags(
            "Software\\Microsoft\\Windows\\CurrentVersion\\Run",
            KEY_WRITE,
        )
        .map_err(|e| e.to_string())?;

    let app_name = "WinControlCenter";
    if enable {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let path = exe.to_str().unwrap_or_default();
        let val = format!("\"{}\"", path);
        run.set_value(app_name, &val).map_err(|e| e.to_string())?;
    } else {
        match run.delete_value(app_name) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(())
}

fn get_saved_blur_style() -> BlurStyle {
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    if let Ok(key) = hkcu.open_subkey("Software\\WinControlCenter") {
        if let Ok(val) = key.get_value::<String, _>("BlurStyle") {
            return match val.as_str() {
                "mica" => BlurStyle::Mica,
                "mica_alt" => BlurStyle::MicaAlt,
                "acrylic" => BlurStyle::Acrylic,
                "blur" => BlurStyle::Blur,
                _ => BlurStyle::MicaAlt,
            };
        }
    }
    BlurStyle::MicaAlt
}

fn set_saved_blur_style(style: BlurStyle) -> Result<(), String> {
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let (key, _) = hkcu
        .create_subkey("Software\\WinControlCenter")
        .map_err(|e| e.to_string())?;
    let val = match style {
        BlurStyle::Mica => "mica",
        BlurStyle::MicaAlt => "mica_alt",
        BlurStyle::Acrylic => "acrylic",
        BlurStyle::Blur => "blur",
    };
    key.set_value("BlurStyle", &val.to_string())
        .map_err(|e| e.to_string())
}
