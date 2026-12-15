use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::TrayIconBuilder;
use tauri::{AppHandle, Manager};

use crate::state::{lock, AppState};
use crate::{panel, settings};

pub fn create(app: &AppHandle, paused: bool) -> tauri::Result<()> {
    let open = MenuItem::with_id(app, "open", "開く", true, None::<&str>)?;
    let pause = MenuItem::with_id(
        app,
        "pause",
        settings::pause_label(paused),
        true,
        None::<&str>,
    )?;
    let prefs = MenuItem::with_id(app, "settings", "設定…", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "終了", true, None::<&str>)?;
    let sep = PredefinedMenuItem::separator(app)?;
    let menu = Menu::with_items(app, &[&open, &pause, &sep, &prefs, &quit])?;

    *lock(&app.state::<AppState>().pause_menu_item) = Some(pause);

    let mut builder = TrayIconBuilder::with_id("main")
        .tooltip("clipkeep")
        .menu(&menu)
        .show_menu_on_left_click(true)
        .on_menu_event(|app, event| match event.id().as_ref() {
            "open" => panel::show(app, "list"),
            "pause" => settings::toggle_paused(app),
            "settings" => panel::show(app, "settings"),
            "quit" => app.exit(0),
            _ => {}
        });
    if let Some(icon) = app.default_window_icon() {
        builder = builder.icon(icon.clone());
    }
    builder.build(app)?;
    Ok(())
}
