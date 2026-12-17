mod agent_events;
mod codex_source;
mod config;
mod dsh_profile;
mod hook_installer;
mod hook_server;
mod hook_trust;
mod hook_verification;
mod i18n;
mod pet_catalog;
mod pet_manifest;
mod platform;
mod updater_proxy;
mod window_drag;

use base64::Engine;
use config::{AppConfig, WindowConfig};
use pet_catalog::CatalogResult;
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex,
    },
};
use tauri::{
    menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem},
    tray::TrayIconBuilder,
    Emitter, Manager, PhysicalPosition, PhysicalSize, WebviewUrl, WebviewWindowBuilder,
};
use tauri_plugin_autostart::ManagerExt;

#[cfg(all(target_os = "macos", debug_assertions))]
fn set_debug_dock_icon() {
    use objc2::{AllocAnyThread, MainThreadMarker};
    use objc2_app_kit::{NSApplication, NSImage};
    use objc2_foundation::NSData;

    let main_thread = MainThreadMarker::new().expect("Dock icon must be set on the main thread");
    let application = NSApplication::sharedApplication(main_thread);
    // Runtime NSImage icons skip the visual normalization macOS applies to bundled ICNS icons.
    // This development-only asset carries the equivalent transparent safe area.
    let data = NSData::with_bytes(include_bytes!("../icons/dev-dock-icon.png"));
    let icon = NSImage::initWithData(NSImage::alloc(), &data)
        .expect("embedded development Dock icon must be a valid PNG");
    unsafe { application.setApplicationIconImage(Some(&icon)) };
}

struct TrayMenuState {
    show_pet: CheckMenuItem<tauri::Wry>,
    settings: MenuItem<tauri::Wry>,
    always_on_top: CheckMenuItem<tauri::Wry>,
    mouse_passthrough: CheckMenuItem<tauri::Wry>,
    lock_position: CheckMenuItem<tauri::Wry>,
    launch_at_login: CheckMenuItem<tauri::Wry>,
    quit: MenuItem<tauri::Wry>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NativeMessages {
    settings_title: String,
    status_title: String,
    debug_title: String,
    show_pet: String,
    settings: String,
    always_on_top: String,
    mouse_passthrough: String,
    lock_position: String,
    launch_at_login: String,
    quit: String,
}

struct StatusWindowState(Mutex<f64>);

/// Emitted when an application enters or leaves fullscreen, so the status window
/// can render again after its bubble was hidden automatically.
const FULLSCREEN_EVENT: &str = "agent-cat-fullscreen-changed";

/// Tracks a hide that Agent Cat performed itself, so the tray's "Show Pet"
/// checkbox keeps reflecting the user's intent rather than the window's
/// momentary visibility.
#[derive(Default)]
struct FullscreenHideState {
    /// Set while Agent Cat hid the pet because an application went fullscreen.
    hidden: AtomicBool,
    /// Set while the status bubble is hidden for the same reason.
    status_hidden: AtomicBool,
    /// The most recent fullscreen state the observer reported. Kept so that a
    /// preference change can be reconciled without waiting for another event.
    fullscreen: AtomicBool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PointerSnapshot {
    cursor_x: f64,
    cursor_y: f64,
    window_x: i32,
    window_y: i32,
    window_width: u32,
    window_height: u32,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SpriteInspection {
    unused_cells: usize,
    non_transparent_pixels: u64,
    transparent: bool,
}

/// The renderer resolves `system` through `navigator.language` and pushes the
/// result here, so backend messages match the UI language.
#[tauri::command]
fn set_ui_language(language: String) {
    i18n::set_language(i18n::parse(&language));
}

fn apply_language_preference(preference: config::LanguagePreference) {
    match preference {
        config::LanguagePreference::En => i18n::set_language(i18n::Lang::En),
        config::LanguagePreference::Cn => i18n::set_language(i18n::Lang::Cn),
        // `system` is resolved by the renderer; keep the current language.
        config::LanguagePreference::System => {}
    }
}

#[tauri::command]
fn get_config() -> Result<AppConfig, String> {
    config::load()
}

#[tauri::command]
fn save_config(app: tauri::AppHandle, mut value: AppConfig) -> Result<(), String> {
    capture_main_position(&app, &mut value.window)?;
    config::save(&value)?;
    apply_language_preference(value.language);
    hook_server::sync_transcript_observers(
        value.codex.hooks_enabled,
        value.claude_code.hooks_enabled,
    );
    // Toggling the fullscreen preference produces no window event of its own, so
    // the pet is reconciled here against the fullscreen state last observed.
    if let Some(state) = app.try_state::<FullscreenHideState>() {
        let fullscreen = state.fullscreen.load(Ordering::Acquire);
        apply_fullscreen_visibility(&app, fullscreen)?;
    }
    Ok(())
}

#[tauri::command]
fn scan_pets(app: tauri::AppHandle) -> Result<CatalogResult, String> {
    let resource_dir = app.path().resource_dir().ok();
    pet_catalog::scan(&config::load()?, resource_dir.as_deref())
}

#[tauri::command]
fn load_sprite_data_url(path: String) -> Result<String, String> {
    let (mime, bytes) = read_sprite_payload(&path)?;
    Ok(format!(
        "data:{mime};base64,{}",
        base64::engine::general_purpose::STANDARD.encode(bytes)
    ))
}

fn read_sprite_payload(path: &str) -> Result<(&'static str, Vec<u8>), String> {
    let extension = Path::new(path)
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let mime = match extension.as_str() {
        "png" => "image/png",
        "webp" => "image/webp",
        _ => return Err(tr!("Only PNG or WebP spritesheets can be read")),
    };
    if let Some(result) = codex_source::read_asset_locator(path) {
        return result.map(|bytes| (mime, bytes));
    }
    let file = PathBuf::from(path);
    let metadata = fs::metadata(&file)
        .map_err(|error| tr!("Failed to read {path}: {error}", path = path, error = error))?;
    if !metadata.is_file() || metadata.len() > 24 * 1024 * 1024 {
        return Err(tr!("The spritesheet is missing or larger than 24 MiB"));
    }
    let bytes = fs::read(&file)
        .map_err(|error| tr!("Failed to read {path}: {error}", path = path, error = error))?;
    Ok((mime, bytes))
}

#[tauri::command]
fn inspect_sprite(path: String, version: u8) -> Result<SpriteInspection, String> {
    let Some(expected_height) = pet_manifest::sheet_height(version) else {
        return Err(tr!("version must be 1, 2, or 3"));
    };
    let (_, bytes) = read_sprite_payload(&path)?;
    let image = image::load_from_memory(&bytes)
        .map_err(|error| {
            tr!(
                "Failed to decode {path}: {error}",
                path = &path,
                error = error
            )
        })?
        .to_rgba8();
    if image.width() != pet_manifest::CELL_WIDTH * 8 || image.height() != expected_height {
        return Err(tr!("The spritesheet size does not match its version"));
    }
    let used_frames = [6u32, 8, 8, 4, 5, 8, 6, 6, 6];
    let mut non_transparent_pixels = 0u64;
    let mut unused_cells = 0usize;
    for (row, used) in used_frames.into_iter().enumerate() {
        for column in used..8 {
            unused_cells += 1;
            let x_start = column * 192;
            let y_start = row as u32 * 208;
            for y in y_start..y_start + 208 {
                for x in x_start..x_start + 192 {
                    if image.get_pixel(x, y).0[3] != 0 {
                        non_transparent_pixels += 1;
                    }
                }
            }
        }
    }
    Ok(SpriteInspection {
        unused_cells,
        non_transparent_pixels,
        transparent: non_transparent_pixels == 0,
    })
}

#[tauri::command]
fn pointer_snapshot(app: tauri::AppHandle) -> Result<PointerSnapshot, String> {
    let window = app
        .get_webview_window("main")
        .ok_or_else(|| tr!("The pet window does not exist"))?;
    let cursor = app.cursor_position().map_err(|error| error.to_string())?;
    let position = window.outer_position().map_err(|error| error.to_string())?;
    let size = window.outer_size().map_err(|error| error.to_string())?;
    Ok(PointerSnapshot {
        cursor_x: cursor.x,
        cursor_y: cursor.y,
        window_x: position.x,
        window_y: position.y,
        window_width: size.width,
        window_height: size.height,
    })
}

#[tauri::command]
fn start_dragging(
    app: tauri::AppHandle,
    drag_id: u64,
) -> Result<window_drag::CompletionMode, String> {
    window_drag::start(&app, drag_id)
}

#[tauri::command]
fn apply_window_settings(app: tauri::AppHandle, value: WindowConfig) -> Result<(), String> {
    apply_main_window_settings(&app, &value)?;
    let app_config = config::load()?;
    sync_status_window_with_config(&app, &app_config, None).map(|_| ())
}

#[tauri::command]
fn apply_config_preview(app: tauri::AppHandle, value: AppConfig) -> Result<(), String> {
    apply_main_window_settings(&app, &value.window)?;
    sync_status_window_with_config(&app, &value, None).map(|_| ())
}

fn apply_main_window_settings(app: &tauri::AppHandle, value: &WindowConfig) -> Result<(), String> {
    let window = app
        .get_webview_window("main")
        .ok_or_else(|| tr!("The pet window does not exist"))?;
    window
        .set_always_on_top(value.always_on_top)
        .map_err(|error| error.to_string())?;
    window
        .set_ignore_cursor_events(value.mouse_passthrough)
        .map_err(|error| error.to_string())?;
    let width = (192.0 * value.scale).round().max(77.0);
    let height = (208.0 * value.scale).round().max(84.0);
    window
        .set_size(tauri::LogicalSize::new(width, height))
        .map_err(|error| error.to_string())?;
    sync_tray_menu(app, value);
    Ok(())
}

fn capture_main_position(app: &tauri::AppHandle, value: &mut WindowConfig) -> Result<(), String> {
    let window = app
        .get_webview_window("main")
        .ok_or_else(|| tr!("The pet window does not exist"))?;
    let position = window.outer_position().map_err(|error| error.to_string())?;
    value.x = Some(position.x);
    value.y = Some(position.y);
    Ok(())
}

/// Reports whether the status bubble has to stay hidden.
///
/// The renderer reveals the window itself, so it needs to know that an
/// application is fullscreen; otherwise every agent event would bring the bubble
/// back over the fullscreen application.
fn status_hidden_by_fullscreen(app: &tauri::AppHandle, value: &AppConfig) -> bool {
    value.behavior.hide_in_fullscreen
        && app
            .try_state::<FullscreenHideState>()
            .is_some_and(|state| state.fullscreen.load(Ordering::Acquire))
}

/// Repositions the status window for the renderer and reveals it.
///
/// Returns whether the caller must leave it hidden, which is the case while an
/// application is fullscreen. The shared helper deliberately does not reveal,
/// because settings previews call it too.
///
/// Revealing here orders the window front on macOS, so the bubble never takes
/// keyboard focus there. On Windows the reveal has to go through the runtime's
/// show, which does activate the window; `platform::reveal_window` records why
/// bypassing the runtime is not an option.
#[tauri::command]
fn sync_status_window(app: tauri::AppHandle, content_height: Option<f64>) -> Result<bool, String> {
    let value = config::load()?;
    let must_stay_hidden = sync_status_window_with_config(&app, &value, content_height)?;
    if !must_stay_hidden {
        let status = app
            .get_webview_window("status")
            .ok_or_else(|| tr!("The status window does not exist"))?;
        platform::reveal_window(&status)?;
    }
    Ok(must_stay_hidden)
}

fn sync_status_window_with_config(
    app: &tauri::AppHandle,
    value: &AppConfig,
    content_height: Option<f64>,
) -> Result<bool, String> {
    let status = app
        .get_webview_window("status")
        .ok_or_else(|| tr!("The status window does not exist"))?;
    status
        .set_always_on_top(value.window.always_on_top)
        .map_err(|error| error.to_string())?;
    status
        .set_ignore_cursor_events(false)
        .map_err(|error| error.to_string())?;
    let bubble_scale = value.codex.bubble_scale.clamp(0.65, 1.5);
    let state = app.state::<StatusWindowState>();
    let mut content_height_state = state.0.lock().map_err(|error| error.to_string())?;
    if let Some(requested) = content_height.filter(|height| height.is_finite()) {
        *content_height_state = requested.clamp(96.0, 4096.0);
    }
    let content_height = *content_height_state;
    let logical_status_size =
        tauri::LogicalSize::new(400.0 * bubble_scale, content_height * bubble_scale);
    let status_size = logical_status_size
        .to_physical::<u32>(status.scale_factor().map_err(|error| error.to_string())?);
    status
        .set_size(logical_status_size)
        .map_err(|error| error.to_string())?;
    if !has_live_status_source(value) {
        status.hide().map_err(|error| error.to_string())?;
        return Ok(true);
    }

    let main = app
        .get_webview_window("main")
        .ok_or_else(|| tr!("The pet window does not exist"))?;
    let main_position = main.outer_position().map_err(|error| error.to_string())?;
    let main_size = main.outer_size().map_err(|error| error.to_string())?;
    let monitor = main
        .current_monitor()
        .map_err(|error| error.to_string())?
        .or(main.primary_monitor().map_err(|error| error.to_string())?)
        .ok_or_else(|| tr!("No display was found"))?;
    let monitor_position = monitor.position();
    let monitor_size = monitor.size();
    let gap = (8.0 * main.scale_factor().unwrap_or(1.0)).round() as i32;
    let inset = gap.max(8);
    let min_x = monitor_position.x + inset;
    let max_x = monitor_position.x + monitor_size.width as i32 - status_size.width as i32 - inset;
    let min_y = monitor_position.y + inset;
    let max_y = monitor_position.y + monitor_size.height as i32 - status_size.height as i32 - inset;
    let desired_x = main_position.x + main_size.width as i32 - status_size.width as i32;
    let above_y = main_position.y - status_size.height as i32 - gap;
    let below_y = main_position.y + main_size.height as i32 + gap;
    let desired_y = if above_y >= min_y { above_y } else { below_y };
    let x = desired_x.clamp(min_x, max_x.max(min_x));
    let y = desired_y.clamp(min_y, max_y.max(min_y));
    status
        .set_position(PhysicalPosition::new(x, y))
        .map_err(|error| error.to_string())?;
    drop(content_height_state);
    Ok(status_hidden_by_fullscreen(app, value))
}

fn has_live_status_source(value: &AppConfig) -> bool {
    (value.codex.hooks_enabled && value.codex.show_live_status)
        || (value.claude_code.hooks_enabled && value.claude_code.show_live_status)
        || (value.dsh.hooks_enabled && value.dsh.show_live_status)
}

fn sync_tray_menu(app: &tauri::AppHandle, value: &WindowConfig) {
    if let Some(menu) = app.try_state::<TrayMenuState>() {
        let _ = menu.always_on_top.set_checked(value.always_on_top);
        let _ = menu.mouse_passthrough.set_checked(value.mouse_passthrough);
        let _ = menu.lock_position.set_checked(value.lock_position);
    }
}

#[tauri::command]
fn sync_native_i18n(app: tauri::AppHandle, value: NativeMessages) -> Result<(), String> {
    if let Some(menu) = app.try_state::<TrayMenuState>() {
        menu.show_pet
            .set_text(value.show_pet)
            .map_err(|error| error.to_string())?;
        menu.settings
            .set_text(value.settings)
            .map_err(|error| error.to_string())?;
        menu.always_on_top
            .set_text(value.always_on_top)
            .map_err(|error| error.to_string())?;
        menu.mouse_passthrough
            .set_text(value.mouse_passthrough)
            .map_err(|error| error.to_string())?;
        menu.lock_position
            .set_text(value.lock_position)
            .map_err(|error| error.to_string())?;
        menu.launch_at_login
            .set_text(value.launch_at_login)
            .map_err(|error| error.to_string())?;
        menu.quit
            .set_text(value.quit)
            .map_err(|error| error.to_string())?;
    }
    for (label, title) in [
        ("settings", value.settings_title),
        ("status", value.status_title),
        ("pet-debug", value.debug_title),
    ] {
        if let Some(window) = app.get_webview_window(label) {
            window
                .set_title(&title)
                .map_err(|error| error.to_string())?;
        }
    }
    Ok(())
}

fn toggle_window_setting(app: &tauri::AppHandle, id: &str) -> Result<(), String> {
    let mut value = config::load()?;
    capture_main_position(app, &mut value.window)?;
    match id {
        "always-on-top" => value.window.always_on_top = !value.window.always_on_top,
        "mouse-passthrough" => value.window.mouse_passthrough = !value.window.mouse_passthrough,
        "lock-position" => value.window.lock_position = !value.window.lock_position,
        _ => return Err(tr!("Unknown menu setting")),
    }
    config::save(&value)?;
    apply_window_settings(app.clone(), value.window)?;
    app.emit("agent-cat-config-changed", ())
        .map_err(|error| error.to_string())
}

/// Shows the pet for an explicit user request, which may take keyboard focus.
fn show_main_window(app: &tauri::AppHandle) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    app.show().map_err(|error| error.to_string())?;

    let window = app
        .get_webview_window("main")
        .ok_or_else(|| tr!("The pet window does not exist"))?;
    window.unminimize().map_err(|error| error.to_string())?;
    window.show().map_err(|error| error.to_string())?;
    window.set_focus().map_err(|error| error.to_string())
}

/// Shows the pet after an automatic hide, without taking keyboard focus.
///
/// Leaving fullscreen usually means the user kept typing in the application that
/// was fullscreen, so activation here would steal the caret away from it.
fn restore_main_window(app: &tauri::AppHandle) -> Result<(), String> {
    let window = app
        .get_webview_window("main")
        .ok_or_else(|| tr!("The pet window does not exist"))?;
    window.unminimize().map_err(|error| error.to_string())?;
    platform::reveal_window(&window)
}

fn toggle_main_window(app: &tauri::AppHandle) -> Result<(), String> {
    let should_show = app
        .try_state::<TrayMenuState>()
        .ok_or_else(|| tr!("Menu state is not available"))?
        .show_pet
        .is_checked()
        .map_err(|error| error.to_string())?;
    let window = app
        .get_webview_window("main")
        .ok_or_else(|| tr!("The pet window does not exist"))?;
    // A manual tray action always ends the fullscreen override, so leaving
    // fullscreen later never contradicts what the user just chose.
    let (was_hidden_by_fullscreen, fullscreen) = app
        .try_state::<FullscreenHideState>()
        .map(|state| {
            (
                state.hidden.swap(false, Ordering::AcqRel),
                state.fullscreen.load(Ordering::Acquire),
            )
        })
        .unwrap_or((false, false));
    if should_show {
        if was_hidden_by_fullscreen {
            // Asking for the pet outranks auto-hiding, so the preference that
            // caused the hide is switched off instead of re-hiding immediately.
            let mut value = config::load()?;
            value.behavior.hide_in_fullscreen = false;
            config::save(&value)?;
            let _ = app.emit("agent-cat-config-changed", ());
            // Reconciled because this path writes the file directly rather than
            // through `save_config`: without it the status bubble would keep a
            // hidden flag the new preference no longer describes, and turning the
            // option back on would then fail to hide it again.
            apply_fullscreen_visibility(app, fullscreen)?;
        }
        show_main_window(app)?;
    } else {
        window.hide().map_err(|error| error.to_string())?;
    }
    Ok(())
}

fn set_tray_show_pet(app: &tauri::AppHandle, shown: bool) {
    if let Some(menu) = app.try_state::<TrayMenuState>() {
        let _ = menu.show_pet.set_checked(shown);
    }
}

/// Hides or restores Agent Cat's windows when the active Space enters or leaves
/// fullscreen.
fn apply_fullscreen_visibility(app: &tauri::AppHandle, fullscreen: bool) -> Result<(), String> {
    let Some(state) = app.try_state::<FullscreenHideState>() else {
        return Ok(());
    };
    state.fullscreen.store(fullscreen, Ordering::Release);
    let hide = fullscreen && config::load()?.behavior.hide_in_fullscreen;

    // The pet stays tracked on its own because a manual tray toggle also ends its
    // override, which must not disturb the status bubble.
    if hide {
        // Only an on-screen pet is ours to hide; a tray hide is the user's call
        // and must not be undone when fullscreen ends.
        if let Some(window) = app.get_webview_window("main") {
            if window.is_visible().unwrap_or(false) {
                state.hidden.store(true, Ordering::Release);
                // Keep the tray checkbox matching the screen so one click restores it.
                set_tray_show_pet(app, false);
                window.hide().map_err(|error| error.to_string())?;
            }
        }
    } else if state.hidden.swap(false, Ordering::AcqRel) {
        set_tray_show_pet(app, true);
        restore_main_window(app)?;
    }

    // The status bubble reveals itself from the renderer on every agent event, so
    // it is hidden here as well and the renderer is told to leave it hidden.
    if state.status_hidden.swap(hide, Ordering::AcqRel) != hide {
        if hide {
            if let Some(status) = app.get_webview_window("status") {
                status.hide().map_err(|error| error.to_string())?;
            }
        }
        let _ = app.emit(FULLSCREEN_EVENT, hide);
    }
    Ok(())
}

#[tauri::command]
fn autostart_status(app: tauri::AppHandle) -> Result<bool, String> {
    app.autolaunch()
        .is_enabled()
        .map_err(|error| error.to_string())
}

#[tauri::command]
fn set_autostart(app: tauri::AppHandle, enabled: bool) -> Result<(), String> {
    let manager = app.autolaunch();
    if enabled {
        manager.enable().map_err(|error| error.to_string())?;
    } else {
        manager.disable().map_err(|error| error.to_string())?;
    }
    if let Some(menu) = app.try_state::<TrayMenuState>() {
        let _ = menu.launch_at_login.set_checked(enabled);
    }
    app.emit("agent-cat-autostart-changed", ())
        .map_err(|error| error.to_string())
}

#[tauri::command]
fn save_main_position(app: tauri::AppHandle) -> Result<AppConfig, String> {
    let window = app
        .get_webview_window("main")
        .ok_or_else(|| tr!("The pet window does not exist"))?;
    let position = window.outer_position().map_err(|error| error.to_string())?;
    let mut value = config::load()?;
    value.window.x = Some(position.x);
    value.window.y = Some(position.y);
    config::save(&value)?;
    Ok(value)
}

#[tauri::command]
fn reset_main_position(app: tauri::AppHandle) -> Result<AppConfig, String> {
    let window = app
        .get_webview_window("main")
        .ok_or_else(|| tr!("The pet window does not exist"))?;
    let monitor = window
        .current_monitor()
        .map_err(|error| error.to_string())?
        .or(window
            .primary_monitor()
            .map_err(|error| error.to_string())?)
        .ok_or_else(|| tr!("No display was found"))?;
    let monitor_position = monitor.position();
    let monitor_size = monitor.size();
    let window_size = window.outer_size().map_err(|error| error.to_string())?;
    let x = monitor_position.x + monitor_size.width as i32 - window_size.width as i32 - 36;
    let y = monitor_position.y + monitor_size.height as i32 - window_size.height as i32 - 96;
    window
        .set_position(PhysicalPosition::new(x, y))
        .map_err(|error| error.to_string())?;
    let mut value = config::load()?;
    value.window.x = Some(x);
    value.window.y = Some(y);
    config::save(&value)?;
    let _ = app.emit_to("main", "agent-cat-pet-state-reset", ());
    Ok(value)
}

fn safe_position(
    window: &tauri::WebviewWindow,
    desired_x: i32,
    desired_y: i32,
) -> Result<PhysicalPosition<i32>, String> {
    let window_size = window.outer_size().unwrap_or(PhysicalSize::new(192, 208));
    let monitors = window
        .available_monitors()
        .map_err(|error| error.to_string())?;
    let visible = monitors.iter().any(|monitor| {
        let position = monitor.position();
        let size = monitor.size();
        desired_x + window_size.width as i32 > position.x + 24
            && desired_x < position.x + size.width as i32 - 24
            && desired_y + window_size.height as i32 > position.y + 24
            && desired_y < position.y + size.height as i32 - 24
    });
    if visible {
        return Ok(PhysicalPosition::new(desired_x, desired_y));
    }
    let monitor = window
        .primary_monitor()
        .map_err(|error| error.to_string())?
        .or_else(|| monitors.into_iter().next())
        .ok_or_else(|| tr!("No display was found"))?;
    let position = monitor.position();
    let size = monitor.size();
    Ok(PhysicalPosition::new(
        position.x + size.width as i32 - window_size.width as i32 - 36,
        position.y + size.height as i32 - window_size.height as i32 - 96,
    ))
}

#[tauri::command]
async fn show_window(app: tauri::AppHandle, kind: String) -> Result<(), String> {
    show_aux_window(&app, &kind)
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct PetDirectoryInfo {
    default_path: String,
    example_path: String,
}

fn default_pet_directory(home: &Path) -> PathBuf {
    home.join(".codex").join("pets")
}

fn pet_directory_info_for_home(home: &Path) -> PetDirectoryInfo {
    PetDirectoryInfo {
        default_path: default_pet_directory(home).to_string_lossy().to_string(),
        example_path: home
            .join("Downloads")
            .join("codex-pets")
            .to_string_lossy()
            .to_string(),
    }
}

#[tauri::command]
fn pet_directory_info() -> Result<PetDirectoryInfo, String> {
    Ok(pet_directory_info_for_home(&config::home_dir()?))
}

#[tauri::command]
fn reveal_pet_directory() -> Result<(), String> {
    let value = default_pet_directory(&config::home_dir()?);
    fs::create_dir_all(&value).map_err(|error| {
        tr!(
            "Failed to create {path}: {error}",
            path = value.display(),
            error = error
        )
    })?;
    platform::reveal_in_file_manager(&value)
}

#[tauri::command]
fn hook_status(agent: String) -> Result<hook_installer::HookStatus, String> {
    hook_installer::status(&agent)
}

#[tauri::command]
fn install_hooks(agent: String) -> Result<hook_installer::HookStatus, String> {
    install_hooks_shared(&agent)
}

fn install_hooks_shared(agent: &str) -> Result<hook_installer::HookStatus, String> {
    let previous_fingerprint = hook_installer::verification_fingerprint(agent)?;
    let status = hook_installer::install(agent)?;
    if previous_fingerprint != hook_installer::verification_fingerprint(agent)? {
        hook_verification::clear(agent)?;
    }
    Ok(status)
}

#[tauri::command]
fn uninstall_hooks(agent: String) -> Result<hook_installer::HookStatus, String> {
    uninstall_hooks_shared(&agent)
}

fn uninstall_hooks_shared(agent: &str) -> Result<hook_installer::HookStatus, String> {
    let status = hook_installer::uninstall(agent)?;
    hook_verification::clear(agent)?;
    Ok(status)
}

#[tauri::command]
fn send_test_event(app: tauri::AppHandle, agent: String, event: String) -> Result<(), String> {
    hook_server::test_event(&app, &agent, &event)
}

#[tauri::command]
fn get_live_event() -> Option<agent_events::AgentEvent> {
    agent_events::latest()
}

#[tauri::command]
fn hook_runtime_status(agent: String) -> hook_server::HookRuntimeStatus {
    hook_server::runtime_status(&agent)
}

#[tauri::command]
fn probe_hook(agent: String) -> Result<hook_server::HookRuntimeStatus, String> {
    hook_server::probe_hook(&agent)
}

#[tauri::command]
fn dsh_hook_status() -> Result<dsh_profile::DshHookStatus, String> {
    dsh_profile::status()
}

#[tauri::command]
fn install_dsh_hooks() -> Result<dsh_profile::DshHookStatus, String> {
    let status = dsh_profile::install()?;
    // Resetting verification makes the UI wait for a fresh real event after
    // (re)install instead of restoring a stale "connected" timestamp.
    hook_verification::clear(hook_installer::DSH)?;
    Ok(status)
}

#[tauri::command]
fn uninstall_dsh_hooks() -> Result<dsh_profile::DshHookStatus, String> {
    let status = dsh_profile::uninstall()?;
    hook_verification::clear(hook_installer::DSH)?;
    Ok(status)
}

fn show_aux_window(app: &tauri::AppHandle, kind: &str) -> Result<(), String> {
    let (label, url, title, width, height) = match kind {
        "settings" => (
            "settings",
            "settings.html",
            "Agent Cat Settings",
            920.0,
            720.0,
        ),
        "pet-debug" => (
            "pet-debug",
            "pet-debug.html",
            "Agent Cat Animation Tester",
            980.0,
            780.0,
        ),
        _ => return Err(tr!("Unknown window")),
    };
    let window = if let Some(window) = app.get_webview_window(label) {
        window
    } else {
        WebviewWindowBuilder::new(app, label, WebviewUrl::App(url.into()))
            .title(title)
            .inner_size(width, height)
            .min_inner_size(640.0, 520.0)
            .center()
            .build()
            .map_err(|error| error.to_string())?
    };
    window.show().map_err(|error| error.to_string())?;
    window.set_focus().map_err(|error| error.to_string())?;
    Ok(())
}

fn setup_tray(app: &tauri::App, value: &AppConfig) -> Result<(), String> {
    let show_pet =
        CheckMenuItem::with_id(app, "show-pet", tr!("Show Pet"), true, true, None::<&str>)
            .map_err(|error| error.to_string())?;
    let settings = MenuItem::with_id(app, "settings", tr!("Settings…"), true, None::<&str>)
        .map_err(|error| error.to_string())?;
    let always_on_top = CheckMenuItem::with_id(
        app,
        "always-on-top",
        tr!("Always on top"),
        true,
        value.window.always_on_top,
        None::<&str>,
    )
    .map_err(|error| error.to_string())?;
    let mouse_passthrough = CheckMenuItem::with_id(
        app,
        "mouse-passthrough",
        tr!("Mouse passthrough"),
        true,
        value.window.mouse_passthrough,
        None::<&str>,
    )
    .map_err(|error| error.to_string())?;
    let lock_position = CheckMenuItem::with_id(
        app,
        "lock-position",
        tr!("Lock position"),
        true,
        value.window.lock_position,
        None::<&str>,
    )
    .map_err(|error| error.to_string())?;
    let launch_at_login = CheckMenuItem::with_id(
        app,
        "launch-at-login",
        tr!("Launch at login"),
        true,
        app.autolaunch().is_enabled().unwrap_or(false),
        None::<&str>,
    )
    .map_err(|error| error.to_string())?;
    let quit = MenuItem::with_id(app, "quit", tr!("Quit Agent Cat"), true, None::<&str>)
        .map_err(|error| error.to_string())?;
    let separator_one = PredefinedMenuItem::separator(app).map_err(|error| error.to_string())?;
    let separator_two = PredefinedMenuItem::separator(app).map_err(|error| error.to_string())?;
    let menu = Menu::with_items(
        app,
        &[
            &show_pet,
            &settings,
            &separator_one,
            &always_on_top,
            &mouse_passthrough,
            &lock_position,
            &launch_at_login,
            &separator_two,
            &quit,
        ],
    )
    .map_err(|error| error.to_string())?;
    app.manage(TrayMenuState {
        show_pet,
        settings,
        always_on_top,
        mouse_passthrough,
        lock_position,
        launch_at_login,
        quit,
    });
    let mut builder = TrayIconBuilder::with_id("agent-cat-tray")
        .menu(&menu)
        .tooltip("Agent Cat")
        .show_menu_on_left_click(true)
        .on_menu_event(|app, event| match event.id().as_ref() {
            "show-pet" => {
                let _ = toggle_main_window(app);
            }
            "settings" => {
                let app = app.clone();
                tauri::async_runtime::spawn(async move {
                    let _ = show_aux_window(&app, "settings");
                });
            }
            "always-on-top" | "mouse-passthrough" | "lock-position" => {
                let _ = toggle_window_setting(app, event.id().as_ref());
            }
            "launch-at-login" => {
                if let Ok(enabled) = app.autolaunch().is_enabled() {
                    let _ = set_autostart(app.clone(), !enabled);
                }
            }
            "quit" => {
                hook_server::cleanup();
                app.exit(0);
            }
            _ => {}
        });
    #[cfg(target_os = "macos")]
    {
        let rgba = image::load_from_memory(include_bytes!("../icons/menu-bar-iconTemplate.png"))
            .map_err(|error| tr!("Failed to load the menu bar icon: {error}", error = error))?
            .to_rgba8();
        let (width, height) = rgba.dimensions();
        let icon = tauri::image::Image::new_owned(rgba.into_raw(), width, height);
        builder = builder.icon(icon).icon_as_template(true);
    }
    #[cfg(not(target_os = "macos"))]
    if let Some(icon) = app.default_window_icon().cloned() {
        builder = builder.icon(icon);
    }
    builder.build(app).map_err(|error| error.to_string())?;
    Ok(())
}

pub fn handle_cli() -> bool {
    let args: Vec<String> = std::env::args().collect();
    let agent = args
        .windows(2)
        .find(|pair| pair[0] == "--agent")
        .map(|pair| pair[1].as_str())
        .unwrap_or(hook_installer::CODEX);
    match args.get(1).map(String::as_str) {
        Some("hook") => {
            hook_server::run_cli_hook(agent);
            true
        }
        Some("install-hooks") => {
            if let Err(error) = install_hooks_shared(agent) {
                eprintln!("{error}");
                std::process::exit(1);
            }
            true
        }
        Some("uninstall-hooks") => {
            if let Err(error) = uninstall_hooks_shared(agent) {
                eprintln!("{error}");
                std::process::exit(1);
            }
            true
        }
        _ => false,
    }
}

pub fn run() {
    updater_proxy::configure();
    let app = tauri::Builder::default()
        .manage(StatusWindowState(Mutex::new(96.0)))
        .manage(window_drag::WindowDragState::new())
        .plugin(tauri_plugin_process::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(
            tauri_plugin_autostart::Builder::new()
                .app_name("Agent Cat")
                .build(),
        )
        .invoke_handler(tauri::generate_handler![
            get_config,
            save_config,
            set_ui_language,
            scan_pets,
            load_sprite_data_url,
            inspect_sprite,
            pointer_snapshot,
            start_dragging,
            apply_window_settings,
            apply_config_preview,
            sync_status_window,
            sync_native_i18n,
            save_main_position,
            reset_main_position,
            autostart_status,
            set_autostart,
            show_window,
            pet_directory_info,
            reveal_pet_directory,
            hook_status,
            install_hooks,
            uninstall_hooks,
            send_test_event,
            get_live_event,
            hook_runtime_status,
            probe_hook,
            dsh_hook_status,
            install_dsh_hooks,
            uninstall_dsh_hooks
        ])
        .setup(|app| {
            if !hook_server::start(app.handle().clone()).map_err(std::io::Error::other)? {
                app.handle().exit(0);
                return Ok(());
            }
            let value = config::load().map_err(std::io::Error::other)?;
            apply_language_preference(value.language);
            setup_tray(app, &value).map_err(std::io::Error::other)?;
            app.manage(FullscreenHideState::default());
            {
                if let Some(window) = app.get_webview_window("main") {
                    window_drag::install(&window, app.handle().clone())
                        .map_err(std::io::Error::other)?;
                    let _ = window.set_always_on_top(value.window.always_on_top);
                    let _ = window.set_ignore_cursor_events(value.window.mouse_passthrough);
                    let _ = window.set_size(tauri::LogicalSize::new(
                        192.0 * value.window.scale,
                        208.0 * value.window.scale,
                    ));
                    if let (Some(x), Some(y)) = (value.window.x, value.window.y) {
                        if let Ok(position) = safe_position(&window, x, y) {
                            let _ = window.set_position(position);
                        }
                    }
                }
                let _ = sync_status_window(app.handle().clone(), None);
            }
            let args: Vec<String> = std::env::args().collect();
            if args.iter().any(|arg| arg == "--settings") {
                show_aux_window(app.handle(), "settings").map_err(std::io::Error::other)?;
            }
            if args.iter().any(|arg| arg == "--pet-debug") {
                show_aux_window(app.handle(), "pet-debug").map_err(std::io::Error::other)?;
            }
            // Started unconditionally so toggling the option in settings takes
            // effect immediately; the preference is re-read on every change.
            let handle = app.handle().clone();
            platform::start_fullscreen_observer(move |fullscreen| {
                // Window and tray updates belong on the main thread, and the
                // observer reports from a poll thread on Windows.
                let target = handle.clone();
                let worker = target.clone();
                let _ = target.run_on_main_thread(move || {
                    let _ = apply_fullscreen_visibility(&worker, fullscreen);
                });
            })
            .map_err(std::io::Error::other)?;
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while building Agent Cat");
    app.run(|_, event| match event {
        #[cfg(all(target_os = "macos", debug_assertions))]
        tauri::RunEvent::Ready => set_debug_dock_icon(),
        tauri::RunEvent::Exit => {
            hook_server::cleanup();
        }
        _ => {}
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pet_directory_info_uses_native_paths_under_the_home_directory() {
        let home = Path::new("test-home");
        let info = pet_directory_info_for_home(home);
        assert_eq!(
            info.default_path,
            home.join(".codex")
                .join("pets")
                .to_string_lossy()
                .to_string()
        );
        assert_eq!(
            info.example_path,
            home.join("Downloads")
                .join("codex-pets")
                .to_string_lossy()
                .to_string()
        );
    }

    #[test]
    fn bundled_monthly_salary_cat_has_transparent_unused_cells() {
        let spritesheet = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../assets/pets/monthly-salary-cat/spritesheet.webp")
            .to_string_lossy()
            .to_string();

        let inspection = inspect_sprite(spritesheet, 1).unwrap();

        assert_eq!(inspection.unused_cells, 15);
        assert_eq!(inspection.non_transparent_pixels, 0);
        assert!(inspection.transparent);
    }

    #[test]
    fn live_status_source_supports_every_codex_claude_and_dsh_configuration() {
        for mask in 0_u8..64 {
            let mut config = AppConfig::default();
            config.codex.hooks_enabled = mask & 1 != 0;
            config.codex.show_live_status = mask & 2 != 0;
            config.claude_code.hooks_enabled = mask & 4 != 0;
            config.claude_code.show_live_status = mask & 8 != 0;
            config.dsh.hooks_enabled = mask & 16 != 0;
            config.dsh.show_live_status = mask & 32 != 0;
            let expected = (config.codex.hooks_enabled && config.codex.show_live_status)
                || (config.claude_code.hooks_enabled && config.claude_code.show_live_status)
                || (config.dsh.hooks_enabled && config.dsh.show_live_status);
            assert_eq!(has_live_status_source(&config), expected, "mask={mask:06b}");
        }
    }
}
