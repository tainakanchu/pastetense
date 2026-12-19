#[cfg(target_os = "macos")]
use tauri::image::Image;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::TrayIconBuilder;
use tauri::{AppHandle, Manager};

use crate::state::{lock, AppState};
use crate::{panel, settings};

pub fn create(app: &AppHandle, paused: bool) -> tauri::Result<()> {
    let version = format!("pastetense v{}", app.package_info().version);
    let about = MenuItem::with_id(app, "version", &version, false, None::<&str>)?;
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
    let sep_top = PredefinedMenuItem::separator(app)?;
    let menu = Menu::with_items(app, &[&about, &sep_top, &open, &pause, &sep, &prefs, &quit])?;

    *lock(&app.state::<AppState>().pause_menu_item) = Some(pause);
    let pair = MenuItem::with_id(app, "pair", "参加リクエスト", true, None::<&str>)?;
    *lock(&app.state::<AppState>().pair_menu) = Some((menu.clone(), pair, false));

    let mut builder = TrayIconBuilder::with_id("main")
        .tooltip(&version)
        .menu(&menu)
        .show_menu_on_left_click(true)
        .on_menu_event(|app, event| match event.id().as_ref() {
            "open" | "pair" => panel::show(app, "list"),
            "pause" => settings::toggle_paused(app),
            "settings" => panel::show(app, "settings"),
            "quit" => app.exit(0),
            _ => {}
        });
    #[cfg(target_os = "macos")]
    {
        // Monochrome template glyph: macOS recolours it for light/dark menu bars.
        builder = builder.icon_templated(Image::from_bytes(TEMPLATE_2X)?);
    }
    #[cfg(not(target_os = "macos"))]
    if let Some(icon) = app.default_window_icon() {
        builder = builder.icon(icon.clone());
    }
    let tray = builder.build(app)?;
    #[cfg(target_os = "macos")]
    set_retina_template(&tray);
    #[cfg(not(target_os = "macos"))]
    let _ = tray;
    Ok(())
}

/// Show "参加リクエスト（n）" at the top of the tray menu while other devices
/// ask to join (opens the panel, whose banner asks the user); hide it at 0.
pub fn set_pair_requests(app: &AppHandle) {
    let Some(state) = app.try_state::<AppState>() else {
        return;
    };
    let n = state.sync.pair_pending_count();
    let mut slot = lock(&state.pair_menu);
    let Some((menu, item, shown)) = slot.as_mut() else {
        return;
    };
    let res = if n > 0 {
        let text = item.set_text(format!("参加リクエスト（{n}）"));
        if *shown {
            text
        } else {
            *shown = true;
            text.and_then(|_| menu.insert(&*item, 2))
        }
    } else if *shown {
        *shown = false;
        menu.remove(&*item)
    } else {
        Ok(())
    };
    if let Err(e) = res {
        eprintln!("pastetense: tray: {e}");
    }
}

#[cfg(target_os = "macos")]
const TEMPLATE_2X: &[u8] = include_bytes!("../icons/tray-template@2x.png");

/// Tauri hands tray images over at 1 px per point, so the 32 px glyph would be
/// drawn at 22 pt (the bar's cap). Re-set it as 2 px per point: 16 pt, sharp on Retina.
#[cfg(target_os = "macos")]
fn set_retina_template(tray: &tauri::tray::TrayIcon) {
    let Ok(img) = Image::from_bytes(TEMPLATE_2X) else {
        return;
    };
    let (rgba, w, h) = (img.rgba().to_vec(), img.width(), img.height());
    let result = tray.with_inner_tray_icon(move |inner| {
        let icon = tray_icon::Icon::from_rgba_with_scale(rgba, w, h, 2.0).ok()?;
        inner.set_icon_templated(Some(icon)).ok()
    });
    if !matches!(result, Ok(Some(()))) {
        eprintln!("pastetense: could not set the @2x tray template; keeping the 1x one");
    }
}
