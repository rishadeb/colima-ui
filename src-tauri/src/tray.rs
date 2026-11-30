//! Menu-bar status item: VM state at a glance plus start / stop / restart.

use std::sync::Mutex;

use tauri::image::Image;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{TrayIcon, TrayIconBuilder};
use tauri::{AppHandle, Manager, Wry};

use crate::colima::Action;
use crate::state::{self, Snapshot};

const ICON_RUNNING: &[u8] = include_bytes!("../icons/tray-running.png");
const ICON_STOPPED: &[u8] = include_bytes!("../icons/tray-stopped.png");

pub struct Tray {
    icon: TrayIcon,
    status: MenuItem<Wry>,
    start: MenuItem<Wry>,
    stop: MenuItem<Wry>,
    restart: MenuItem<Wry>,
    /// Which icon is showing, so polls don't reset it needlessly.
    shows_running: Mutex<bool>,
}

pub fn init(app: &AppHandle) -> tauri::Result<()> {
    let status = MenuItem::with_id(app, "status", "Colima: checking…", false, None::<&str>)?;
    let start = MenuItem::with_id(app, "start", "Start", false, None::<&str>)?;
    let stop = MenuItem::with_id(app, "stop", "Stop", false, None::<&str>)?;
    let restart = MenuItem::with_id(app, "restart", "Restart", false, None::<&str>)?;
    let open = MenuItem::with_id(app, "open", "Open Colima…", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "Quit", true, Some("CmdOrCtrl+Q"))?;

    let menu = Menu::with_items(
        app,
        &[
            &status,
            &PredefinedMenuItem::separator(app)?,
            &start,
            &stop,
            &restart,
            &PredefinedMenuItem::separator(app)?,
            &open,
            &quit,
        ],
    )?;

    let icon = TrayIconBuilder::with_id("main")
        .icon(Image::from_bytes(ICON_STOPPED)?)
        .icon_as_template(true)
        .tooltip("Colima")
        .menu(&menu)
        .show_menu_on_left_click(true)
        .on_menu_event(|app, event| {
            let action = match event.id().as_ref() {
                "start" => Some(Action::Start),
                "stop" => Some(Action::Stop),
                "restart" => Some(Action::Restart),
                "open" => {
                    show_main_window(app);
                    None
                }
                "quit" => {
                    app.exit(0);
                    None
                }
                _ => None,
            };
            if let Some(action) = action {
                // Busy is the only failure, and the items are disabled then anyway.
                let _ = state::run_action(app, action);
            }
        })
        .build(app)?;

    app.manage(Tray { icon, status, start, stop, restart, shows_running: Mutex::new(false) });
    Ok(())
}

/// Mirrors a snapshot into the status item.
pub fn update(app: &AppHandle, snap: &Snapshot) {
    let Some(tray) = app.try_state::<Tray>() else { return };
    let running = snap.is_running();
    let profile = snap.current();

    let status = match (snap.busy, profile) {
        (Some(a), _) => format!("Colima: {}", progress(a)),
        (None, Some(p)) => format!("{}: {}", p.name, p.status.to_lowercase()),
        (None, None) if snap.error.is_some() => "Colima: unavailable".into(),
        (None, None) => "Colima: no VM".into(),
    };
    let idle = snap.busy.is_none();

    let _ = tray.status.set_text(&status);
    let _ = tray.start.set_text(if profile.is_some() { "Start" } else { "Create & start" });
    let _ = tray.start.set_enabled(idle && !running);
    let _ = tray.stop.set_enabled(idle && running);
    let _ = tray.restart.set_enabled(idle && running);
    let _ = tray.icon.set_tooltip(Some(&status));
    let mut shows_running = tray.shows_running.lock().unwrap_or_else(|e| e.into_inner());
    if *shows_running != running {
        if let Ok(img) = Image::from_bytes(if running { ICON_RUNNING } else { ICON_STOPPED }) {
            let _ = tray.icon.set_icon(Some(img));
            let _ = tray.icon.set_icon_as_template(true);
            *shows_running = running;
        }
    }
}

fn progress(action: Action) -> &'static str {
    match action {
        Action::Start => "starting…",
        Action::Stop => "stopping…",
        Action::Restart => "restarting…",
    }
}

pub fn show_main_window(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
    }
}
