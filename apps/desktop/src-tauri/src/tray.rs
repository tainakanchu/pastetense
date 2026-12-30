#[cfg(target_os = "macos")]
use tauri::image::Image;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem, Submenu};
use tauri::tray::TrayIconBuilder;
use tauri::{AppHandle, Manager, Wry};

use crate::panel;
use crate::pause::{self, Pause};
use crate::state::{lock, AppState};
use crate::watcher::now_ms;

/// Menu id, label and minutes of the timed pauses.
const DURATIONS: [(&str, &str, u32); 3] = [
    ("pause-30", "30分", 30),
    ("pause-120", "2時間", 2 * 60),
    ("pause-1440", "1日", 24 * 60),
];

pub fn create(app: &AppHandle, paused: Pause) -> tauri::Result<()> {
    let version = format!("pastetense v{}", app.package_info().version);
    let tray_menu = TrayMenu::new(app, &version, paused)?;
    let menu = tray_menu.menu.clone();
    *lock(&app.state::<AppState>().tray_menu) = Some(tray_menu);

    let mut builder = TrayIconBuilder::with_id("main")
        .tooltip(&version)
        .menu(&menu)
        .show_menu_on_left_click(true)
        .on_menu_event(|app, event| match event.id().as_ref() {
            "open" | "pair" => panel::show(app, "list"),
            "pause-forever" => set_from_menu(app, Pause::UntilResumed),
            "resume" => set_from_menu(app, Pause::Off),
            "settings" | "update" => panel::show(app, "settings"),
            "quit" => app.exit(0),
            id => {
                if let Some(&(_, _, minutes)) = DURATIONS.iter().find(|d| d.0 == id) {
                    match Pause::starting(Some(minutes), now_ms()) {
                        Ok(p) => set_from_menu(app, p),
                        Err(e) => eprintln!("pastetense: pause: {e}"),
                    }
                }
            }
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

fn set_from_menu(app: &AppHandle, next: Pause) {
    if let Err(e) = pause::set(app, next) {
        eprintln!("pastetense: pause: {e}");
    }
}

/// Index of the first optional item: below the version line and its separator.
const TOP: usize = 2;

pub struct TrayMenu {
    menu: Menu<Wry>,
    pair: OptionalItem,
    update: OptionalItem,
    pause: PauseEntry,
}

impl TrayMenu {
    fn new(app: &AppHandle, version: &str, paused: Pause) -> tauri::Result<Self> {
        let about = MenuItem::with_id(app, "version", version, false, None::<&str>)?;
        let open = MenuItem::with_id(app, "open", "開く", true, None::<&str>)?;
        let prefs = MenuItem::with_id(app, "settings", "設定…", true, None::<&str>)?;
        let quit = MenuItem::with_id(app, "quit", "終了", true, None::<&str>)?;
        let sep = PredefinedMenuItem::separator(app)?;
        let sep_top = PredefinedMenuItem::separator(app)?;
        let pair = MenuItem::with_id(app, "pair", "参加リクエスト", true, None::<&str>)?;
        let update = MenuItem::with_id(app, "update", "アップデート", true, None::<&str>)?;
        let mut tray = Self {
            menu: Menu::with_items(app, &[&about, &sep_top, &open, &sep, &prefs, &quit])?,
            pair: OptionalItem::new(pair),
            update: OptionalItem::new(update),
            pause: PauseEntry::new(app)?,
        };
        tray.show_pause(paused)?;
        Ok(tray)
    }

    fn show_pause(&mut self, pause: Pause) -> tauri::Result<()> {
        let position = pause_position(self.pair.shown, self.update.shown);
        self.pause.set(&self.menu, position, pause, now_ms())
    }
}

/// Right after "開く", which the optional items above push down.
fn pause_position(pair_shown: bool, update_shown: bool) -> usize {
    TOP + usize::from(pair_shown) + usize::from(update_shown) + 1
}

/// The text of the resume item; `None` while recording.
fn resume_label(pause: Pause, now_ms: i64) -> Option<String> {
    (pause != Pause::Off).then(|| match pause.remaining(now_ms) {
        Some(left) => format!("記録を再開（{left}）"),
        None => "記録を再開".into(),
    })
}

/// One of two items: the choices of how long to pause, or resuming.
struct PauseEntry {
    choices: Submenu<Wry>,
    resume: MenuItem<Wry>,
    /// Which one is in the menu (`true`: resume); `None`: neither yet.
    shows_resume: Option<bool>,
}

impl PauseEntry {
    fn new(app: &AppHandle) -> tauri::Result<Self> {
        let item = |id: &str, text: &str| MenuItem::with_id(app, id, text, true, None::<&str>);
        let choices = Submenu::new(app, "記録を一時停止", true)?;
        for (id, label, _) in DURATIONS {
            choices.append(&item(id, label)?)?;
        }
        choices.append(&PredefinedMenuItem::separator(app)?)?;
        choices.append(&item("pause-forever", "再開するまで")?)?;
        Ok(Self {
            choices,
            resume: item("resume", "記録を再開")?,
            shows_resume: None,
        })
    }

    fn set(
        &mut self,
        menu: &Menu<Wry>,
        position: usize,
        pause: Pause,
        now_ms: i64,
    ) -> tauri::Result<()> {
        let label = resume_label(pause, now_ms);
        let resume = label.is_some();
        if let Some(label) = label {
            self.resume.set_text(label)?;
        }
        if self.shows_resume == Some(resume) {
            return Ok(());
        }
        match self.shows_resume {
            Some(true) => menu.remove(&self.resume)?,
            Some(false) => menu.remove(&self.choices)?,
            None => {}
        }
        self.shows_resume = None;
        if resume {
            menu.insert(&self.resume, position)?;
        } else {
            menu.insert(&self.choices, position)?;
        }
        self.shows_resume = Some(resume);
        Ok(())
    }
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

/// The pause choices, or "記録を再開（残り…）" while paused.
pub fn set_pause(app: &AppHandle) {
    with_menu(app, |state, tray| tray.show_pause(state.pause()));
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pause_item_stays_below_open() {
        for pair in [false, true] {
            for update in [false, true] {
                // version, separator, optional items, open
                let mut menu = vec!["version", "-"];
                menu.extend(pair.then_some("pair"));
                menu.extend(update.then_some("update"));
                menu.push("open");
                assert_eq!(pause_position(pair, update), menu.len());
            }
        }
    }

    #[test]
    fn resume_text_follows_the_pause() {
        assert_eq!(resume_label(Pause::Off, 0), None);
        assert_eq!(
            resume_label(Pause::Until(25 * 60_000), 0).as_deref(),
            Some("記録を再開（残り25分）")
        );
        assert_eq!(
            resume_label(Pause::UntilResumed, 0).as_deref(),
            Some("記録を再開")
        );
    }

    /// Windows takes a submenu out by its handle, other items by their id: look
    /// at the menu it has.
    #[cfg(windows)]
    #[test]
    fn the_pause_item_changes_in_place() {
        use ::windows::Win32::UI::WindowsAndMessaging::{
            GetMenuItemCount, GetMenuStringW, GetSubMenu, HMENU, MF_BYPOSITION,
        };
        use tauri::menu::ContextMenu;

        /// From top to bottom, separators empty, submenus in brackets.
        fn shown(menu: HMENU) -> String {
            // SAFETY: the menu outlives the test's use of it.
            let count = unsafe { GetMenuItemCount(Some(menu)) };
            let items = (0..count).map(|i| {
                let mut text = [0; 64];
                // SAFETY: as above.
                let (len, submenu) = unsafe {
                    let len = GetMenuStringW(menu, i as u32, Some(&mut text), MF_BYPOSITION);
                    (len as usize, GetSubMenu(menu, i))
                };
                let text = String::from_utf16_lossy(&text[..len]);
                if submenu.is_invalid() {
                    text
                } else {
                    format!("{text}[{}]", shown(submenu))
                }
            });
            items.collect::<Vec<_>>().join("|")
        }

        let app = tauri::Builder::default()
            .any_thread()
            .build(tauri::generate_context!())
            .unwrap();
        let mut tray = TrayMenu::new(app.handle(), "v", Pause::Off).unwrap();
        let menu = HMENU(tray.menu.hpopupmenu().unwrap() as _);
        const CHOICES: &str = "記録を一時停止[30分|2時間|1日||再開するまで]";
        assert_eq!(shown(menu), format!("v||開く|{CHOICES}||設定…|終了"));

        // The optional items above come and go in any order.
        for (pair, update, top) in [
            (true, false, "P|"),
            (true, true, "P|U|"),
            (false, true, "U|"),
            (false, false, ""),
        ] {
            let text = |on: bool, s: &str| on.then(|| s.to_string());
            let TrayMenu {
                menu: m,
                pair: p,
                update: u,
                ..
            } = &mut tray;
            p.set(m, TOP, text(pair, "P")).unwrap();
            u.set(m, TOP + usize::from(pair), text(update, "U"))
                .unwrap();
            let half_an_hour = Pause::starting(Some(30), now_ms()).unwrap();
            for (pause, item) in [
                (half_an_hour, "記録を再開（残り30分）"),
                (Pause::UntilResumed, "記録を再開"),
                (Pause::Off, CHOICES),
            ] {
                tray.show_pause(pause).unwrap();
                assert_eq!(shown(menu), format!("v||{top}開く|{item}||設定…|終了"));
            }
        }
    }
}
