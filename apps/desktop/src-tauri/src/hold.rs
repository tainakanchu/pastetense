//! Secret hold ("plugged holes"): a concealed copy made on this device may be
//! kept for a short time so it can still be pasted from the panel.
//!
//! - in memory only: never written to SQLite, logs, events, sync or the list payload
//!   (the list only learns *until when* a hole is held, see `annotate`);
//! - keyed by the id of the hole that was recorded for the copy as usual;
//! - at most `MAX_HELD` secrets, each wiped (`Zeroizing`) when it expires, is
//!   evicted or cleared (setting turned off, screen lock, sleep, quit).

use std::fmt;
use std::sync::Mutex;

use zeroize::Zeroizing;

use crate::db::Entry;
use crate::state::lock;

/// The oldest secret is dropped when a sixth one arrives.
pub const MAX_HELD: usize = 5;
/// Longer copies are not password-like; they are not held.
pub const MAX_SECRET_BYTES: usize = 16 * 1024;
pub const DEFAULT_SECS: u32 = 120;
pub const MIN_SECS: u32 = 10;
pub const MAX_SECS: u32 = 600;

struct HeldSecret {
    hole_id: String,
    text: Zeroizing<String>,
    held_at: i64,
    expires_at: i64,
}

impl fmt::Debug for HeldSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HeldSecret")
            .field("hole_id", &self.hole_id)
            .field("text", &"<redacted>")
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

/// What `SecretHold::hold` did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Held {
    /// Newly held until this time (epoch ms).
    New(i64),
    /// The hole already held a secret: content replaced, expiry unchanged.
    Replaced,
    /// Not held (blank or too long).
    Rejected,
}

#[derive(Default)]
pub struct SecretHold {
    held: Mutex<Vec<HeldSecret>>,
}

impl fmt::Debug for SecretHold {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SecretHold")
            .field("len", &lock(&self.held).len())
            .finish()
    }
}

impl SecretHold {
    /// Hold `text` for the hole `hole_id` for `ttl_ms`. A burst of writes for the
    /// same copy (same hole) replaces the content but never extends the time.
    pub fn hold(&self, hole_id: &str, text: Zeroizing<String>, now: i64, ttl_ms: i64) -> Held {
        if text.trim().is_empty() || text.len() > MAX_SECRET_BYTES {
            return Held::Rejected;
        }
        let mut held = lock(&self.held);
        if let Some(h) = held.iter_mut().find(|h| h.hole_id == hole_id) {
            h.text = text;
            return Held::Replaced;
        }
        let expires_at = now + ttl_ms.max(0);
        held.push(HeldSecret {
            hole_id: hole_id.to_owned(),
            text,
            held_at: now,
            expires_at,
        });
        if held.len() > MAX_HELD {
            // Oldest first; dropping it wipes the text.
            held.remove(0);
        }
        Held::New(expires_at)
    }

    /// Until when `hole_id` is held, if it still is.
    #[cfg(test)]
    pub fn held_until(&self, hole_id: &str, now: i64) -> Option<i64> {
        lock(&self.held)
            .iter()
            .find(|h| h.hole_id == hole_id && h.expires_at > now)
            .map(|h| h.expires_at)
    }

    /// A copy of the held text for pasting (wiped when the caller drops it).
    pub fn secret(&self, hole_id: &str, now: i64) -> Option<Zeroizing<String>> {
        lock(&self.held)
            .iter()
            .find(|h| h.hole_id == hole_id && h.expires_at > now)
            .map(|h| h.text.clone())
    }

    /// Drop expired secrets. True if anything was dropped.
    pub fn expire(&self, now: i64) -> bool {
        let mut held = lock(&self.held);
        let before = held.len();
        held.retain(|h| h.expires_at > now);
        held.len() != before
    }

    /// Drop everything. True if anything was held.
    pub fn clear(&self) -> bool {
        let mut held = lock(&self.held);
        let any = !held.is_empty();
        held.clear();
        any
    }

    /// The hold time was lowered: nothing stays longer than the new limit.
    pub fn shorten(&self, ttl_ms: i64) {
        for h in lock(&self.held).iter_mut() {
            h.expires_at = h.expires_at.min(h.held_at + ttl_ms);
        }
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        lock(&self.held).is_empty()
    }

    /// Mark held holes in a list payload (`heldUntil`). Carries no content or length.
    pub fn annotate(&self, entries: &mut [Entry], now: i64) {
        let held = lock(&self.held);
        if held.is_empty() {
            return;
        }
        for e in entries {
            if let Entry::Hole(hole) = e {
                hole.held_until = held
                    .iter()
                    .find(|h| h.hole_id == hole.id && h.expires_at > now)
                    .map(|h| h.expires_at);
            }
        }
    }
}

pub fn clamp_secs(secs: u32) -> u32 {
    secs.clamp(MIN_SECS, MAX_SECS)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{Hole, HoleReason};

    fn z(s: &str) -> Zeroizing<String> {
        Zeroizing::new(s.to_owned())
    }

    #[test]
    fn expires_after_ttl() {
        let h = SecretHold::default();
        assert_eq!(h.hold("a", z("pw"), 1_000, 120_000), Held::New(121_000));
        assert_eq!(h.held_until("a", 1_000), Some(121_000));
        assert_eq!(
            h.secret("a", 120_999).as_deref().map(String::as_str),
            Some("pw")
        );
        // Not readable at the deadline even before the timer runs.
        assert!(h.secret("a", 121_000).is_none());
        assert!(h.held_until("a", 121_000).is_none());
        assert!(!h.expire(120_999));
        assert!(h.expire(121_000));
        assert!(h.is_empty());
        assert!(!h.expire(200_000), "nothing left to expire");
    }

    #[test]
    fn burst_replaces_without_extending() {
        let h = SecretHold::default();
        assert_eq!(h.hold("a", z("first"), 0, 60_000), Held::New(60_000));
        assert_eq!(h.hold("a", z("second"), 1_000, 60_000), Held::Replaced);
        assert_eq!(h.held_until("a", 1_000), Some(60_000));
        assert_eq!(h.secret("a", 1_000).unwrap().as_str(), "second");
    }

    #[test]
    fn rejects_blank_and_huge() {
        let h = SecretHold::default();
        assert_eq!(h.hold("a", z(" \n"), 0, 1_000), Held::Rejected);
        let big = "x".repeat(MAX_SECRET_BYTES + 1);
        assert_eq!(h.hold("b", Zeroizing::new(big), 0, 1_000), Held::Rejected);
        assert!(h.is_empty());
    }

    #[test]
    fn keeps_at_most_five_evicting_the_oldest() {
        let h = SecretHold::default();
        for i in 0..7 {
            h.hold(&format!("h{i}"), z(&format!("s{i}")), i, 60_000);
        }
        let ids: Vec<bool> = (0..7)
            .map(|i| h.held_until(&format!("h{i}"), 10).is_some())
            .collect();
        assert_eq!(ids, [false, false, true, true, true, true, true]);
        assert!(h.secret("h0", 10).is_none());
        assert_eq!(h.secret("h6", 10).unwrap().as_str(), "s6");
    }

    #[test]
    fn clear_and_shorten() {
        let h = SecretHold::default();
        h.hold("a", z("x"), 0, 300_000);
        h.hold("b", z("y"), 100_000, 300_000);
        h.shorten(120_000);
        assert_eq!(h.held_until("a", 0), Some(120_000));
        assert_eq!(h.held_until("b", 0), Some(220_000));
        assert!(h.clear());
        assert!(h.is_empty());
        assert!(!h.clear());
    }

    #[test]
    fn annotate_marks_only_held_holes_without_content() {
        let h = SecretHold::default();
        h.hold("x", z("hunter2-very-secret"), 0, 60_000);
        let hole = |id: &str| {
            Entry::Hole(Hole {
                id: id.into(),
                at: 0,
                reason: HoleReason::Concealed,
                held_until: None,
            })
        };
        let mut entries = vec![hole("x"), hole("y")];
        h.annotate(&mut entries, 10);
        let json = serde_json::to_string(&entries).unwrap();
        assert!(!json.contains("hunter2"), "{json}");
        assert_eq!(
            serde_json::to_value(&entries).unwrap(),
            serde_json::json!([
                {"kind": "hole", "id": "x", "at": 0, "reason": "concealed", "heldUntil": 60_000},
                {"kind": "hole", "id": "y", "at": 0, "reason": "concealed"}
            ])
        );
        // Debug output never shows the text either.
        assert!(!format!("{:?}", lock(&h.held)).contains("hunter2"));
    }

    #[test]
    fn secrets_are_wiped_on_drop() {
        // Type-level guarantee: every copy of a held text zeroizes its buffer on drop.
        fn zeroize_on_drop<T: zeroize::ZeroizeOnDrop>(_: &T) {}
        let h = SecretHold::default();
        h.hold("a", z("pw"), 0, 1_000);
        zeroize_on_drop(&lock(&h.held)[0].text);
        let copy: Zeroizing<String> = h.secret("a", 0).unwrap();
        zeroize_on_drop(&copy);
    }

    #[test]
    fn clamps_seconds() {
        assert_eq!(clamp_secs(0), MIN_SECS);
        assert_eq!(clamp_secs(120), 120);
        assert_eq!(clamp_secs(99_999), MAX_SECS);
    }
}
