//! Pausing the recording: for a while, or until resumed. A timed pause ends by
//! itself. It is wall-clock based, so it also runs out during sleep or while
//! the app is closed.

use tauri::{AppHandle, Emitter, Manager};

use crate::state::{lock, AppState};
use crate::watcher::now_ms;
use crate::{db, tray};

/// Event: recording was paused or resumed.
pub const PAUSE_CHANGED: &str = "pause-changed";

/// The longest timed pause: 7 days.
const MAX_MINUTES: u32 = 7 * 24 * 60;
const MINUTE_MS: i64 = 60 * 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pause {
    Off,
    /// Epoch ms.
    Until(i64),
    UntilResumed,
}

impl Pause {
    /// A pause starting now; `None` minutes: until resumed.
    pub fn starting(minutes: Option<u32>, now_ms: i64) -> Result<Self, String> {
        match minutes {
            None => Ok(Self::UntilResumed),
            Some(m @ 1..=MAX_MINUTES) => Ok(Self::Until(now_ms + i64::from(m) * MINUTE_MS)),
            Some(_) => Err("一時停止の時間は1分から7日までで指定してください".into()),
        }
    }

    /// A timed pause whose time has come. It stays on until the watcher ends it
    /// (`tick`), so that nothing copied before that slips in.
    pub fn ran_out(self, now_ms: i64) -> bool {
        matches!(self, Self::Until(end) if now_ms >= end)
    }

    /// From the `paused` and `paused_until` settings.
    pub fn from_stored(paused: bool, until: Option<i64>) -> Self {
        match (paused, until) {
            (false, _) => Self::Off,
            (true, Some(end)) => Self::Until(end),
            (true, None) => Self::UntilResumed,
        }
    }

    /// The `paused` and `paused_until` settings.
    pub fn stored(self) -> (bool, Option<i64>) {
        match self {
            Self::Off => (false, None),
            Self::Until(end) => (true, Some(end)),
            Self::UntilResumed => (true, None),
        }
    }

    /// Minutes left of a running timed pause, rounded up.
    pub fn minutes_left(self, now_ms: i64) -> Option<i64> {
        match self {
            Self::Until(end) if now_ms < end => Some((end - now_ms - 1) / MINUTE_MS + 1),
            _ => None,
        }
    }

    /// "残り1時間50分" (there is no local time here to show the end itself).
    pub fn remaining(self, now_ms: i64) -> Option<String> {
        let left = self.minutes_left(now_ms)?;
        Some(match (left / 60, left % 60) {
            (0, m) => format!("残り{m}分"),
            (h, 0) => format!("残り{h}時間"),
            (h, m) => format!("残り{h}時間{m}分"),
        })
    }
}

/// Pauses or resumes. It applies even when storing it fails (the error).
pub fn set(app: &AppHandle, next: Pause) -> Result<(), String> {
    change(app, next, None).map(|_| ())
}

/// `only_from`: change nothing unless that is still the current pause.
fn change(app: &AppHandle, next: Pause, only_from: Option<Pause>) -> Result<bool, String> {
    let state = app.state::<AppState>();
    let saved = {
        // Held while writing, so that the database ends up like the memory.
        let mut current = lock(&state.pause);
        if only_from.is_some_and(|p| p != *current) {
            return Ok(false);
        }
        *current = next;
        let (paused, until) = next.stored();
        db::save_pause(&state.db(), paused, until)
    };
    tray::set_pause(app);
    let _ = app.emit(PAUSE_CHANGED, ());
    saved.map(|()| true).map_err(|e| e.to_string())
}

/// From the watcher loop: ends a pause that has run out (true), else keeps the
/// tray's remaining time current. `shown` is the minutes it showed last.
pub fn tick(app: &AppHandle, shown: &mut Option<i64>) -> bool {
    let pause = app.state::<AppState>().pause();
    let now = now_ms();
    if pause.ran_out(now) {
        *shown = None;
        // Not over a pause the user started meanwhile.
        return change(app, Pause::Off, Some(pause)).unwrap_or_else(|e| {
            eprintln!("pastetense: pause: {e}");
            true
        });
    }
    let left = pause.minutes_left(now);
    if left != *shown {
        *shown = left;
        if left.is_some() {
            tray::set_pause(app);
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: i64 = 1_700_000_000_000;

    #[test]
    fn starts_for_minutes_or_until_resumed() {
        assert_eq!(Pause::starting(None, T), Ok(Pause::UntilResumed));
        assert_eq!(Pause::starting(Some(1), T), Ok(Pause::Until(T + MINUTE_MS)));
        assert_eq!(
            Pause::starting(Some(10_080), T),
            Ok(Pause::Until(T + 10_080 * MINUTE_MS))
        );
        assert!(Pause::starting(Some(0), T).is_err());
        assert!(Pause::starting(Some(10_081), T).is_err());
    }

    #[test]
    fn only_a_timed_pause_runs_out() {
        let p = Pause::Until(T);
        assert!(!p.ran_out(T - 1));
        assert!(p.ran_out(T) && p.ran_out(T + 1));
        for now in [0, T, i64::MAX] {
            assert!(!Pause::Off.ran_out(now) && !Pause::UntilResumed.ran_out(now));
        }
    }

    #[test]
    fn stored_values_roundtrip() {
        for p in [Pause::Off, Pause::Until(T), Pause::UntilResumed] {
            let (paused, until) = p.stored();
            assert_eq!(Pause::from_stored(paused, until), p);
        }
        // Stored before timed pauses existed.
        assert_eq!(Pause::from_stored(true, None), Pause::UntilResumed);
        assert_eq!(Pause::from_stored(false, Some(T)), Pause::Off);
    }

    #[test]
    fn remaining_time_rounds_up_to_minutes() {
        let left = |ms: i64| Pause::Until(T + ms).remaining(T);
        let text = |s: &str| Some(s.to_string());
        assert_eq!(left(1), text("残り1分"));
        assert_eq!(left(MINUTE_MS), text("残り1分"));
        assert_eq!(left(MINUTE_MS + 1), text("残り2分"));
        assert_eq!(left(25 * MINUTE_MS), text("残り25分"));
        assert_eq!(left(59 * MINUTE_MS + 1), text("残り1時間"));
        assert_eq!(left(110 * MINUTE_MS), text("残り1時間50分"));
        assert_eq!(left(120 * MINUTE_MS), text("残り2時間"));
        assert_eq!(left(1440 * MINUTE_MS), text("残り24時間"));
        assert_eq!(left(0), None);
        assert_eq!(Pause::Off.remaining(T), None);
        assert_eq!(Pause::UntilResumed.remaining(T), None);
    }
}
