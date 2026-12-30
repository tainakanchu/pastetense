#[cfg(target_os = "macos")]
use tauri::image::Image;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::TrayIconBuilder;
use tauri::{AppHandle, Manager, Wry};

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
    let update = MenuItem::with_id(app, "update", "アップデート", true, None::<&str>)?;
    *lock(&app.state::<AppState>().tray_menu) = Some(TrayMenu {
        menu: menu.clone(),
        pair: OptionalItem::new(pair),
        update: OptionalItem::new(update),
    });

    let mut builder = TrayIconBuilder::with_id("main")
        .tooltip(&version)
        .menu(&menu)
        .show_menu_on_left_click(true)
        .on_menu_event(|app, event| match event.id().as_ref() {
            "open" | "pair" => panel::show(app, "list"),
            "pause" => settings::toggle_paused(app),
            "settings" | "update" => panel::show(app, "settings"),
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

/// Index of the first optional item: below the version line and its separator.
const TOP: usize = 2;

pub struct TrayMenu {
    menu: Menu<Wry>,
    pair: OptionalItem,
    update: OptionalItem,
}

/// A menu item that is only in the menu while it has something to say.
struct OptionalItem {
    item: MenuItem<Wry>,
    shown: bool,
}

impl OptionalItem {
    fn new(item: MenuItem<Wry>) -> Self {
        Self { item, shown: false }
    }

    /// `Some`: show it with that text (inserted at `position`); `None`: remove it.
    fn set(
        &mut self,
        menu: &Menu<Wry>,
        position: usize,
        text: Option<String>,
    ) -> tauri::Result<()> {
        match text {
            Some(text) => {
                self.item.set_text(text)?;
                if !self.shown {
                    menu.insert(&self.item, position)?;
                    self.shown = true;
                }
            }
            None if self.shown => {
                menu.remove(&self.item)?;
                self.shown = false;
            }
            None => {}
        }
        Ok(())
    }
}

/// Changes the tray menu on the main thread. Menu calls from other threads wait
/// for it, so holding the lock there could deadlock with a caller on it.
fn with_menu(
    app: &AppHandle,
    f: impl FnOnce(&AppState, &mut TrayMenu) -> tauri::Result<()> + Send + 'static,
) {
    let handle = app.clone();
    let res = app.run_on_main_thread(move || {
        let Some(state) = handle.try_state::<AppState>() else {
            return;
        };
        if let Some(tray) = lock(&state.tray_menu).as_mut() {
            if let Err(e) = f(&state, tray) {
                eprintln!("pastetense: tray: {e}");
            }
        };
    });
    if let Err(e) = res {
        eprintln!("pastetense: tray: {e}");
    }
}

/// Show "参加リクエスト（n）" at the top of the tray menu while other devices
/// ask to join (opens the panel, whose banner asks the user); hide it at 0.
pub fn set_pair_requests(app: &AppHandle) {
    with_menu(app, |state, tray| {
        let n = state.sync.pair_pending_count();
        let text = (n > 0).then(|| format!("参加リクエスト（{n}）"));
        tray.pair.set(&tray.menu, TOP, text)
    });
}

/// Show "アップデート（vX）…" while a newer version is known (opens Settings).
pub fn set_update(app: &AppHandle) {
    with_menu(app, |state, tray| {
        let text = lock(&state.update)
            .found()
            .map(|u| format!("アップデート（v{}）…", u.version));
        // Below the join requests, which run out.
        let position = TOP + usize::from(tray.pair.shown);
        tray.update.set(&tray.menu, position, text)
    });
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
