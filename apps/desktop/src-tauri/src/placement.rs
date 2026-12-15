//! Where the panel appears: at the cursor, on the monitor that contains the
//! cursor, clamped to that monitor's work area. Correct on mixed-DPI setups.
//!
//! Tauri reports geometry in "physical" units, but what that means differs:
//!
//! - Windows (per-monitor DPI aware) / Linux: one global physical pixel space.
//!   A window moved to another monitor is rescaled to that monitor's DPI, so
//!   its physical size there is `logical size × that monitor's scale`.
//! - macOS: each monitor's position/work area is its logical (point) rect
//!   multiplied by *its own* scale, while the cursor is multiplied by the
//!   *primary* monitor's scale. Those are not one coordinate space, so we
//!   divide each back and work in global logical points.

use tauri::{AppHandle, LogicalPosition, PhysicalPosition, WebviewWindow};

/// Transparent margin around the visible panel (CSS `--win-pad-*`), logical px.
const MARGIN_LEFT: f64 = 20.0;
const MARGIN_TOP: f64 = 12.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Rect {
    fn contains(&self, x: f64, y: f64) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }

    fn distance2(&self, x: f64, y: f64) -> f64 {
        let dx = (self.x - x).max(0.0).max(x - (self.x + self.w));
        let dy = (self.y - y).max(0.0).max(y - (self.y + self.h));
        dx * dx + dy * dy
    }
}

/// A monitor in the space placement works in.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Screen {
    pub bounds: Rect,
    pub work: Rect,
    /// Space units per logical pixel on this monitor (1 when the space is logical).
    pub units_per_logical: f64,
}

/// Top-left of the window so the visible panel's corner sits at the cursor,
/// clamped to the work area of the monitor under the cursor (or the nearest).
/// `window` is the window's logical size. Returns `None` without monitors.
pub fn place(cursor: (f64, f64), window: (f64, f64), screens: &[Screen]) -> Option<(f64, f64)> {
    let (cx, cy) = cursor;
    let screen = screens
        .iter()
        .find(|s| s.bounds.contains(cx, cy))
        .or_else(|| {
            screens.iter().min_by(|a, b| {
                a.bounds
                    .distance2(cx, cy)
                    .total_cmp(&b.bounds.distance2(cx, cy))
            })
        })?;
    let k = screen.units_per_logical;
    let (w, h) = (window.0 * k, window.1 * k);
    let area = screen.work;
    let x = (cx - MARGIN_LEFT * k).clamp(area.x, (area.x + area.w - w).max(area.x));
    let y = (cy - MARGIN_TOP * k).clamp(area.y, (area.y + area.h - h).max(area.y));
    Some((x, y))
}

pub fn position_near_cursor(app: &AppHandle, win: &WebviewWindow) {
    let Ok(cursor) = app.cursor_position() else {
        return;
    };
    let Ok(size) = win.outer_size() else { return };
    let scale = win.scale_factor().unwrap_or(1.0);
    let window = (
        f64::from(size.width) / scale,
        f64::from(size.height) / scale,
    );
    let Ok(monitors) = app.available_monitors() else {
        return;
    };

    let logical_space = cfg!(target_os = "macos");
    let screens: Vec<Screen> = monitors
        .iter()
        .map(|m| {
            // In the logical space, divide by the monitor's own scale.
            let d = if logical_space { m.scale_factor() } else { 1.0 };
            let (pos, sz) = (m.position(), m.size());
            let work = m.work_area();
            Screen {
                bounds: Rect {
                    x: f64::from(pos.x) / d,
                    y: f64::from(pos.y) / d,
                    w: f64::from(sz.width) / d,
                    h: f64::from(sz.height) / d,
                },
                work: Rect {
                    x: f64::from(work.position.x) / d,
                    y: f64::from(work.position.y) / d,
                    w: f64::from(work.size.width) / d,
                    h: f64::from(work.size.height) / d,
                },
                units_per_logical: if logical_space { 1.0 } else { m.scale_factor() },
            }
        })
        .collect();

    let cursor = if logical_space {
        // tao scales the cursor by the primary monitor's factor.
        let primary = app
            .primary_monitor()
            .ok()
            .flatten()
            .map_or(1.0, |m| m.scale_factor());
        (cursor.x / primary, cursor.y / primary)
    } else {
        (cursor.x, cursor.y)
    };

    let Some((x, y)) = place(cursor, window, &screens) else {
        return;
    };
    let _ = if logical_space {
        win.set_position(LogicalPosition::new(x, y))
    } else {
        win.set_position(PhysicalPosition::new(x.round() as i32, y.round() as i32))
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    fn screen(x: f64, y: f64, w: f64, h: f64, k: f64, menu: f64) -> Screen {
        Screen {
            bounds: Rect { x, y, w, h },
            work: Rect {
                x,
                y: y + menu,
                w,
                h: h - menu,
            },
            units_per_logical: k,
        }
    }

    const WIN: (f64, f64) = (480.0, 600.0);

    #[test]
    fn places_panel_corner_at_cursor() {
        let s = [screen(0.0, 0.0, 1920.0, 1080.0, 1.0, 0.0)];
        assert_eq!(place((300.0, 200.0), WIN, &s), Some((280.0, 188.0)));
    }

    #[test]
    fn clamps_to_work_area_of_cursor_monitor() {
        let s = [screen(0.0, 0.0, 1920.0, 1080.0, 1.0, 40.0)];
        assert_eq!(place((1900.0, 1070.0), WIN, &s), Some((1440.0, 480.0)));
        assert_eq!(place((5.0, 5.0), WIN, &s), Some((0.0, 40.0)));
    }

    #[test]
    fn mixed_dpi_physical_space_uses_target_monitor_scale() {
        // Windows: 4K at 200% on the left, 1080p at 100% on the right.
        let s = [
            screen(0.0, 0.0, 3840.0, 2160.0, 2.0, 0.0),
            screen(3840.0, 0.0, 1920.0, 1080.0, 1.0, 0.0),
        ];
        // On the 200% monitor the window is 960x1200 physical and the margin 40/24.
        assert_eq!(place((3800.0, 2100.0), WIN, &s), Some((2880.0, 960.0)));
        assert_eq!(place((1000.0, 1000.0), WIN, &s), Some((960.0, 960.0)));
        // On the 100% monitor it is 480x600.
        assert_eq!(place((5700.0, 1000.0), WIN, &s), Some((5280.0, 480.0)));
    }

    #[test]
    fn mixed_dpi_logical_space_on_macos() {
        // Retina 1512x982 pt + external 2560x1440 pt to the right, both logical.
        let s = [
            screen(0.0, 0.0, 1512.0, 982.0, 1.0, 33.0),
            screen(1512.0, -200.0, 2560.0, 1440.0, 1.0, 25.0),
        ];
        assert_eq!(place((1600.0, -150.0), WIN, &s), Some((1580.0, -162.0)));
        assert_eq!(place((1500.0, 900.0), WIN, &s), Some((1032.0, 382.0)));
    }

    #[test]
    fn cursor_outside_all_monitors_uses_nearest() {
        let s = [
            screen(0.0, 0.0, 1920.0, 1080.0, 1.0, 0.0),
            screen(1920.0, 0.0, 1920.0, 1080.0, 1.0, 0.0),
        ];
        assert_eq!(place((4000.0, 50.0), WIN, &s), Some((3360.0, 38.0)));
        assert_eq!(place((1.0, 1.0), WIN, &[]), None);
    }
}
