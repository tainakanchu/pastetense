//! Fallback for Linux and others: only enough to compile and run in development.

pub fn change_count() -> Option<i64> {
    None
}

pub fn is_sensitive() -> bool {
    false
}

pub fn frontmost_app() -> Option<i64> {
    None
}

pub fn restore_app(_app: i64) {}

pub fn accessibility_trusted(_prompt: bool) -> bool {
    true
}
