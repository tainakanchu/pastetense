//! Apps whose copies are never recorded ("excluded apps"), and the apps seen
//! copying recently (in memory only, so the user can pick one to exclude).
//!
//! The source app of a copy is looked up only when the clipboard change
//! counter moves (`platform::source_app`): the macOS bundle identifier, or the
//! Windows executable file name. An excluded app's copy is never read: it
//! becomes a hole with reason `excluded` (time and reason only; the app is not
//! stored with it).

use std::collections::VecDeque;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::state::lock;

/// How many distinct recent source apps are remembered (never persisted).
pub const RECENT_MAX: usize = 15;
/// Upper bound on the excluded list (settings stay small).
pub const EXCLUDED_MAX: usize = 100;
const ID_MAX_CHARS: usize = 256;
const NAME_MAX_CHARS: usize = 128;

/// An app as the settings list and the picker show it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct App {
    /// macOS bundle identifier (`com.agilebits.onepassword7`) or Windows
    /// executable file name (`KeePass.exe`).
    pub id: String,
    /// Display name (`localizedName` / the executable's FileDescription).
    #[serde(default)]
    pub name: String,
}

/// Windows executable names compare case-insensitively, and `KeePass` matches
/// `KeePass.exe`. Bundle identifiers compare as written.
pub fn same_id(a: &str, b: &str, windows_rules: bool) -> bool {
    if !windows_rules {
        return a == b;
    }
    let strip = |s: &str| {
        let lower = s.to_lowercase();
        match lower.strip_suffix(".exe") {
            Some(base) => base.to_string(),
            None => lower,
        }
    };
    strip(a) == strip(b)
}

/// The matching rules of the platform this build runs on.
pub const WINDOWS_RULES: bool = cfg!(windows);

/// Cleans a list coming from the settings screen: trimmed, non-empty, unique
/// (by the matching rules), bounded; a missing name becomes the id.
pub fn normalize(list: Vec<App>, windows_rules: bool) -> Vec<App> {
    let mut out: Vec<App> = Vec::new();
    for app in list {
        let id: String = app.id.trim().chars().take(ID_MAX_CHARS).collect();
        if id.is_empty() || out.iter().any(|a| same_id(&a.id, &id, windows_rules)) {
            continue;
        }
        let name: String = app.name.trim().chars().take(NAME_MAX_CHARS).collect();
        let name = if name.is_empty() { id.clone() } else { name };
        out.push(App { id, name });
        if out.len() == EXCLUDED_MAX {
            break;
        }
    }
    out
}

/// Recently seen source apps, most recent first, distinct by id.
#[derive(Debug, Default)]
pub struct Recent {
    apps: VecDeque<App>,
}

impl Recent {
    pub fn note(&mut self, app: &App, windows_rules: bool) {
        if let Some(pos) = self
            .apps
            .iter()
            .position(|a| same_id(&a.id, &app.id, windows_rules))
        {
            self.apps.remove(pos);
        }
        self.apps.push_front(app.clone());
        self.apps.truncate(RECENT_MAX);
    }

    pub fn list(&self) -> Vec<App> {
        self.apps.iter().cloned().collect()
    }
}

/// Excluded list + recent apps, shared by the watcher and the commands.
#[derive(Debug, Default)]
pub struct AppFilter {
    excluded: Mutex<Vec<App>>,
    recent: Mutex<Recent>,
    windows_rules: bool,
}

impl AppFilter {
    pub fn new(excluded: Vec<App>) -> Self {
        Self::with_rules(excluded, WINDOWS_RULES)
    }

    pub fn with_rules(excluded: Vec<App>, windows_rules: bool) -> Self {
        Self {
            excluded: Mutex::new(excluded),
            recent: Mutex::default(),
            windows_rules,
        }
    }

    pub fn set_excluded(&self, list: Vec<App>) {
        *lock(&self.excluded) = list;
    }

    pub fn is_excluded(&self, app: &App) -> bool {
        lock(&self.excluded)
            .iter()
            .any(|a| same_id(&a.id, &app.id, self.windows_rules))
    }

    /// Remembers the app as a recent source. In memory only.
    pub fn note(&self, app: &App) {
        lock(&self.recent).note(app, self.windows_rules);
    }

    pub fn recent(&self) -> Vec<App> {
        lock(&self.recent).list()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(id: &str, name: &str) -> App {
        App {
            id: id.into(),
            name: name.into(),
        }
    }

    #[test]
    fn matching_rules() {
        // macOS: bundle ids as written.
        assert!(same_id(
            "com.1password.1password",
            "com.1password.1password",
            false
        ));
        assert!(!same_id(
            "com.1password.1password",
            "com.1Password.1password",
            false
        ));
        assert!(!same_id("KeePass", "KeePass.exe", false));
        // Windows: case-insensitive, optional ".exe".
        assert!(same_id("KeePass.exe", "keepass.EXE", true));
        assert!(same_id("keepass", "KeePass.exe", true));
        assert!(!same_id("keepassxc.exe", "KeePass.exe", true));
        assert!(!same_id("exe", "", true));
    }

    #[test]
    fn filter_excludes_by_platform_rules() {
        let f = AppFilter::with_rules(vec![app("KeePass.exe", "KeePass")], true);
        assert!(f.is_excluded(&app("keepass.exe", "")));
        assert!(!f.is_excluded(&app("notepad.exe", "")));
        let mac = AppFilter::with_rules(vec![app("com.apple.Terminal", "Terminal")], false);
        assert!(mac.is_excluded(&app("com.apple.Terminal", "ターミナル")));
        assert!(!mac.is_excluded(&app("com.apple.terminal", "")));
        mac.set_excluded(Vec::new());
        assert!(!mac.is_excluded(&app("com.apple.Terminal", "")));
    }

    #[test]
    fn recent_is_a_bounded_mru() {
        let f = AppFilter::with_rules(Vec::new(), true);
        for i in 0..20 {
            f.note(&app(&format!("app{i}.exe"), &format!("App {i}")));
        }
        let r = f.recent();
        assert_eq!(r.len(), RECENT_MAX);
        assert_eq!(r[0].id, "app19.exe");
        assert_eq!(r[RECENT_MAX - 1].id, "app5.exe");
        // Seeing one again moves it to the front (once), with its newest name.
        f.note(&app("APP7.EXE", "App seven"));
        let r = f.recent();
        assert_eq!(r.len(), RECENT_MAX);
        assert_eq!(r[0], app("APP7.EXE", "App seven"));
        assert_eq!(r.iter().filter(|a| same_id(&a.id, "app7", true)).count(), 1);
    }

    #[test]
    fn normalize_cleans_the_list() {
        let list = vec![
            app("  com.a  ", ""),
            app("", "empty"),
            app("com.a", "dup"),
            app("com.b", " B "),
        ];
        assert_eq!(
            normalize(list, false),
            [app("com.a", "com.a"), app("com.b", "B")]
        );
        let win = normalize(vec![app("KeePass.exe", "K"), app("keepass", "k2")], true);
        assert_eq!(win, [app("KeePass.exe", "K")]);
        let many = (0..150).map(|i| app(&format!("a{i}"), "")).collect();
        assert_eq!(normalize(many, false).len(), EXCLUDED_MAX);
    }

    #[test]
    fn settings_json_shape() {
        let v = serde_json::to_value(app("com.a", "A")).unwrap();
        assert_eq!(v, serde_json::json!({"id": "com.a", "name": "A"}));
        let back: App = serde_json::from_str(r#"{"id":"x"}"#).unwrap();
        assert_eq!(back, app("x", ""));
    }
}
