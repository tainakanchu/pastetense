//! Where the panel appears.

use tauri::{AppHandle, PhysicalPosition, WebviewWindow};

pub fn position_near_cursor(app: &AppHandle, win: &WebviewWindow) {
    let Ok(cursor) = app.cursor_position() else {
        return;
    };
    let Ok(size) = win.outer_size() else { return };
    let monitor = app
        .monitor_from_point(cursor.x, cursor.y)
        .ok()
        .flatten()
        .or_else(|| app.primary_monitor().ok().flatten());

    let (w, h) = (size.width as i32, size.height as i32);
    let (mut x, mut y) = (cursor.x as i32, cursor.y as i32);
    if let Some(m) = monitor {
        let area = m.work_area();
        let (ax, ay) = (area.position.x, area.position.y);
        let (aw, ah) = (area.size.width as i32, area.size.height as i32);
        x = x.clamp(ax, (ax + aw - w).max(ax));
        y = y.clamp(ay, (ay + ah - h).max(ay));
    }
    let _ = win.set_position(PhysicalPosition::new(x, y));
}
