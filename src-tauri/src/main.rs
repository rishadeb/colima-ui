// Release builds are GUI-only; no console window on Windows.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod colima;
mod docker;
mod state;
mod tray;

#[cfg(target_os = "macos")]
use tauri::RunEvent;
use tauri::{AppHandle, State, WindowEvent};

use colima::{Action, VmConfig};
use docker::ContainerAction;
use state::{AppState, Snapshot};

// ------------------------------------------------------------------ commands

#[tauri::command]
fn get_snapshot(state: State<'_, AppState>) -> Snapshot {
    state.snapshot()
}

#[tauri::command]
fn refresh(state: State<'_, AppState>) {
    state.request_refresh();
}

#[tauri::command]
fn select_profile(state: State<'_, AppState>, name: String) {
    state.select_profile(name);
}

#[tauri::command]
fn set_show_all(state: State<'_, AppState>, show_all: bool) {
    state.set_show_all(show_all);
}

#[tauri::command]
fn set_stats_active(state: State<'_, AppState>, active: bool) {
    state.set_stats_active(active);
}

#[tauri::command]
fn run_action(app: AppHandle, action: Action) -> Result<(), String> {
    state::run_action(&app, action)
}

/// Docker stop/restart can block for the container's stop timeout, so this
/// runs on the blocking pool rather than the main thread.
#[tauri::command]
async fn container_action(app: AppHandle, id: String, action: ContainerAction) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || state::container_action(&app, &id, action))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn list_images(app: AppHandle) -> Result<Vec<state::ImageView>, String> {
    tauri::async_runtime::spawn_blocking(move || state::list_images(&app))
        .await
        .map_err(|e| e.to_string())?
}

/// Returns a summary of what was untagged / deleted.
#[tauri::command]
async fn remove_image(app: AppHandle, reference: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || state::remove_image(&app, &reference))
        .await
        .map_err(|e| e.to_string())?
}

/// Runs a blocking backend call on the blocking pool.
async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(f).await.map_err(|e| e.to_string())?
}

#[tauri::command]
async fn list_volumes(app: AppHandle, with_sizes: bool) -> Result<Vec<state::VolumeView>, String> {
    blocking(move || state::list_volumes(&app, with_sizes)).await
}

#[tauri::command]
async fn remove_volume(app: AppHandle, name: String) -> Result<(), String> {
    blocking(move || state::remove_volume(&app, &name)).await
}

#[tauri::command]
async fn prune_volumes(app: AppHandle, include_named: bool) -> Result<String, String> {
    blocking(move || state::prune_volumes(&app, include_named)).await
}

#[tauri::command]
async fn prune_images(app: AppHandle, all: bool) -> Result<String, String> {
    blocking(move || state::prune_images(&app, all)).await
}

/// Streams a container's logs over `on_event`; returns a session id.
#[tauri::command]
fn start_container_logs(
    app: AppHandle,
    id: String,
    tail: Option<u32>,
    on_event: tauri::ipc::Channel<state::LogEvent>,
) -> Result<u64, String> {
    state::start_container_logs(&app, id, tail, on_event)
}

#[tauri::command]
fn stop_container_logs(app: AppHandle, session: u64) {
    state::stop_container_logs(&app, session);
}

/// Returns the path written.
#[tauri::command]
fn save_config(app: AppHandle, config: VmConfig) -> Result<String, String> {
    state::save_config(&app, &config)
}

#[tauri::command]
fn host_cpus() -> u32 {
    std::thread::available_parallelism().map_or(16, |n| n.get() as u32)
}

// ---------------------------------------------------------------------- main

fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .invoke_handler(tauri::generate_handler![
            get_snapshot,
            refresh,
            select_profile,
            set_show_all,
            set_stats_active,
            run_action,
            container_action,
            list_images,
            remove_image,
            prune_images,
            list_volumes,
            remove_volume,
            prune_volumes,
            start_container_logs,
            stop_container_logs,
            save_config,
            host_cpus,
        ])
        .setup(|app| {
            state::init(app.handle());
            tray::init(app.handle())?;
            Ok(())
        })
        .on_window_event(|window, event| {
            // Closing the window keeps the app alive in the menu bar.
            if let WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                let _ = window.hide();
            }
        })
        .build(tauri::generate_context!())
        .expect("failed to build app")
        .run(|_app, _event| {
            // Dock icon clicked while the window is hidden.
            #[cfg(target_os = "macos")]
            if let RunEvent::Reopen { has_visible_windows: false, .. } = _event {
                tray::show_main_window(_app);
            }
        });
}
