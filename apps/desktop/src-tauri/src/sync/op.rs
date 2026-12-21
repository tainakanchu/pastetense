//! Sync operations, hybrid logical clock, and the per-item merge rules.
//!
//! State is a set of per-item registers, each merged independently:
//! - `live`: last-writer-wins by HLC (`Add` → true, `Delete` → false tombstone)
//! - `pinned`: last-writer-wins by HLC (`Pin`, and `Delete` → false)
//! - `used_at`: max of all `Add.used_at` (a max-register: last use wins)
//!
//! Texts (`Add`) and images (`AddImage`, opt-in) follow the same rules; an
//! image's id is its content key and its pixels travel separately as an
//! encrypted blob (Drive only, see `gdrive.rs`).
//!
//! Every rule is a max over a total order, so applying the same set of ops in
//! any order, any number of times, yields the same state.

use std::cmp::Ordering;
use std::fmt;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::formats::Formats;

/// Remote clocks further ahead than this do not advance the local clock.
pub const MAX_DRIFT_MS: u64 = 24 * 60 * 60 * 1000;

/// Hybrid logical clock timestamp. Ordered by (wall, counter, device).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Hlc {
    pub wall: u64,
    pub counter: u32,
    pub device: String,
}

impl fmt::Display for Hlc {
    /// Fixed-width hex prefix so that string order equals `Ord` order
    /// (device ids are fixed-length hex as well).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:012x}{:08x}{}", self.wall, self.counter, self.device)
    }
}

impl std::str::FromStr for Hlc {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if s.len() < 21 || !s.is_ascii() {
            return Err(format!("bad hlc: {s}"));
        }
        let wall = u64::from_str_radix(&s[..12], 16).map_err(|e| e.to_string())?;
        let counter = u32::from_str_radix(&s[12..20], 16).map_err(|e| e.to_string())?;
        Ok(Self {
            wall,
            counter,
            device: s[20..].to_string(),
        })
    }
}

impl Serialize for Hlc {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Hlc {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

/// Local clock state (persisted between runs so it never goes backwards).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Clock {
    pub wall: u64,
    pub counter: u32,
    pub device: String,
}

impl Clock {
    pub fn new(device: String) -> Self {
        Self {
            wall: 0,
            counter: 0,
            device,
        }
    }

    /// Timestamp for a new local event; strictly greater than anything issued or observed.
    pub fn tick(&mut self, now_ms: u64) -> Hlc {
        if now_ms > self.wall {
            self.wall = now_ms;
            self.counter = 0;
        } else {
            self.counter = self.counter.saturating_add(1);
        }
        Hlc {
            wall: self.wall,
            counter: self.counter,
            device: self.device.clone(),
        }
    }

    /// Merge a remote timestamp so later local events order after it.
    pub fn observe(&mut self, remote: &Hlc, now_ms: u64) {
        if remote.wall > now_ms.saturating_add(MAX_DRIFT_MS) {
            return;
        }
        match remote.wall.cmp(&self.wall) {
            Ordering::Greater => {
                self.wall = remote.wall;
                self.counter = remote.counter;
            }
            Ordering::Equal => self.counter = self.counter.max(remote.counter),
            Ordering::Less => {}
        }
    }
}

/// Item id shared by all devices: hash of the text (same text = same item).
pub fn item_id(text: &str) -> String {
    let digest = Sha256::digest(text.as_bytes());
    hex::encode(&digest[..16])
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "k", rename_all = "lowercase")]
pub enum OpKind {
    /// Capture / re-use of a text. Also resurrects a deleted item if newer.
    Add {
        id: String,
        text: String,
        /// Wall-clock ms of the use (max-register; normally the HLC wall time).
        used: i64,
        /// The formatting of the copy (0.1.7+). `Some` (empty for a plain copy)
        /// sets the item's formats if newer than the last formats received
        /// (last-writer-wins by HLC among Adds that carry them); `None` (older
        /// devices, or text + formats over `SYNC_MAX_TEXT_BYTES`) leaves them
        /// alone. Devices before 0.1.7 ignore the field.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fmt: Option<Formats>,
    },
    /// Capture / re-use of an image. `id` is the image's content key
    /// (`images::content_key`); the PNG is the blob `Keys::blob_id(id)`.
    #[serde(rename = "img")]
    AddImage {
        id: String,
        w: u32,
        h: u32,
        /// Size of the PNG.
        bytes: i64,
        used: i64,
    },
    Pin {
        id: String,
        pinned: bool,
    },
    Delete {
        id: String,
    },
}

/// What a live item looks like, to re-create its `Add` / `AddImage`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Content<'a> {
    Text(&'a str),
    Image { w: u32, h: u32, bytes: i64 },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Op {
    /// Note: when re-sending state (snapshots) the HLC keeps its original
    /// device, which may differ from the envelope's sender.
    pub hlc: Hlc,
    #[serde(flatten)]
    pub kind: OpKind,
}

impl Op {
    pub fn id(&self) -> &str {
        match &self.kind {
            OpKind::Add { id, .. }
            | OpKind::AddImage { id, .. }
            | OpKind::Pin { id, .. }
            | OpKind::Delete { id } => id,
        }
    }

    /// Basic sanity: an Add's id must match its text; an image's id is a
    /// content key and its size within the sync limits.
    pub fn validate(&self) -> Result<(), String> {
        match &self.kind {
            OpKind::Add { id, text, .. } if item_id(text) != *id => {
                Err("add: id does not match text".into())
            }
            OpKind::Add { fmt: Some(f), .. } if !f.within_limits() => {
                Err("add: formats over the size limit".into())
            }
            OpKind::AddImage {
                id, w, h, bytes, ..
            } if !crate::images::is_key(id)
                || !crate::images::within_limits(*w, *h)
                || !(1..=super::store::SYNC_MAX_IMAGE_BYTES as i64).contains(bytes) =>
            {
                Err("image: bad id or size".into())
            }
            _ => Ok(()),
        }
    }
}

/// Last-writer-wins register.
pub type Reg<T> = Option<(Hlc, T)>;

fn lww<T: PartialEq>(reg: &mut Reg<T>, hlc: &Hlc, value: T) -> bool {
    match reg {
        Some((cur, _)) if *cur >= *hlc => false,
        _ => {
            *reg = Some((hlc.clone(), value));
            true
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ItemState {
    pub live: Reg<bool>,
    pub pinned: Reg<bool>,
    pub used_at: i64,
}

/// What an op changed (used to decide how to update the local table).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Change {
    /// Went from not-live (absent or tombstoned) to live.
    pub resurrected: bool,
    /// Went from live to tombstoned.
    pub deleted: bool,
    pub pin_changed: bool,
    pub used_changed: bool,
}

impl Change {
    #[cfg(test)]
    pub fn any(&self) -> bool {
        self.resurrected || self.deleted || self.pin_changed || self.used_changed
    }
}

impl ItemState {
    pub fn is_live(&self) -> bool {
        matches!(self.live, Some((_, true)))
    }

    pub fn is_pinned(&self) -> bool {
        matches!(self.pinned, Some((_, true)))
    }

    pub fn apply(&mut self, op: &Op) -> Change {
        let was_live = self.is_live();
        let was_pinned = self.pinned.as_ref().map(|(_, p)| *p);
        let mut change = Change::default();
        match &op.kind {
            OpKind::Add { used, .. } | OpKind::AddImage { used, .. } => {
                lww(&mut self.live, &op.hlc, true);
                if *used > self.used_at {
                    self.used_at = *used;
                    change.used_changed = true;
                }
            }
            OpKind::Pin { pinned, .. } => {
                lww(&mut self.pinned, &op.hlc, *pinned);
            }
            OpKind::Delete { .. } => {
                lww(&mut self.live, &op.hlc, false);
                lww(&mut self.pinned, &op.hlc, false);
            }
        }
        let is_live = self.is_live();
        change.resurrected = !was_live && is_live;
        change.deleted = was_live && !is_live;
        change.pin_changed = was_pinned != self.pinned.as_ref().map(|(_, p)| *p);
        // A newer use of an item we consider deleted changes nothing visible.
        change.used_changed &= is_live;
        change
    }

    /// Ops that recreate this state on another replica (keeping original HLCs,
    /// so re-sending never overrides newer information).
    pub fn to_ops(&self, id: &str, content: Option<Content<'_>>) -> Vec<Op> {
        let mut ops = Vec::new();
        match (&self.live, content) {
            (Some((hlc, true)), Some(Content::Text(text))) => ops.push(Op {
                hlc: hlc.clone(),
                kind: OpKind::Add {
                    id: id.into(),
                    text: text.into(),
                    used: self.used_at,
                    // Added by the caller (`store::queue_snapshot`), which knows the formats.
                    fmt: None,
                },
            }),
            (Some((hlc, true)), Some(Content::Image { w, h, bytes })) => ops.push(Op {
                hlc: hlc.clone(),
                kind: OpKind::AddImage {
                    id: id.into(),
                    w,
                    h,
                    bytes,
                    used: self.used_at,
                },
            }),
            (Some((hlc, false)), _) => ops.push(Op {
                hlc: hlc.clone(),
                kind: OpKind::Delete { id: id.into() },
            }),
            _ => {}
        }
        if let Some((hlc, pinned)) = &self.pinned {
            ops.push(Op {
                hlc: hlc.clone(),
                kind: OpKind::Pin {
                    id: id.into(),
                    pinned: *pinned,
                },
            });
        }
        ops
    }
}

#[cfg(test)]
pub mod tests {
    use std::collections::BTreeMap;

    use super::*;

    /// In-memory replica for merge tests.
    #[derive(Default, Debug)]
    struct Replica {
        items: BTreeMap<String, (ItemState, Option<String>)>,
    }

    impl Replica {
        fn apply(&mut self, op: &Op) {
            let entry = self.items.entry(op.id().to_string()).or_default();
            match &op.kind {
                OpKind::Add { text, .. } => entry.1 = Some(text.clone()),
                OpKind::AddImage { id, .. } => entry.1 = Some(format!("img:{id}")),
                _ => {}
            }
            entry.0.apply(op);
        }

        /// Visible items: (text, pinned, used_at).
        fn view(&self) -> Vec<(String, bool, i64)> {
            self.items
                .values()
                .filter(|(s, _)| s.is_live())
                .map(|(s, t)| (t.clone().unwrap(), s.is_pinned(), s.used_at))
                .collect()
        }
    }

    fn hlc(wall: u64, counter: u32, device: &str) -> Hlc {
        Hlc {
            wall,
            counter,
            device: device.into(),
        }
    }

    pub fn add(text: &str, h: Hlc) -> Op {
        Op {
            kind: OpKind::Add {
                id: item_id(text),
                text: text.into(),
                used: h.wall as i64,
                fmt: None,
            },
            hlc: h,
        }
    }

    fn pin(text: &str, pinned: bool, h: Hlc) -> Op {
        Op {
            hlc: h,
            kind: OpKind::Pin {
                id: item_id(text),
                pinned,
            },
        }
    }

    fn del(text: &str, h: Hlc) -> Op {
        Op {
            hlc: h,
            kind: OpKind::Delete { id: item_id(text) },
        }
    }

    /// Small deterministic PRNG for shuffles (no extra dev-deps).
    struct Lcg(u64);
    impl Lcg {
        fn next(&mut self) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            self.0 >> 33
        }
        fn shuffle<T>(&mut self, v: &mut [T]) {
            for i in (1..v.len()).rev() {
                let j = (self.next() % (i as u64 + 1)) as usize;
                v.swap(i, j);
            }
        }
    }

    fn sample_ops() -> Vec<Op> {
        vec![
            add("alpha", hlc(100, 0, "aa")),
            add("alpha", hlc(100, 0, "bb")), // same text on two devices
            pin("alpha", true, hlc(105, 0, "bb")),
            add("beta", hlc(101, 0, "aa")),
            del("beta", hlc(110, 0, "bb")),
            add("beta", hlc(120, 0, "cc")), // re-add after delete → alive
            add("gamma", hlc(102, 0, "cc")),
            del("gamma", hlc(130, 0, "aa")),
            add("gamma", hlc(125, 3, "bb")), // older than delete → stays deleted
            pin("delta", true, hlc(140, 0, "aa")), // pin before add arrives
            add("delta", hlc(90, 0, "bb")),
            pin("alpha", false, hlc(105, 1, "aa")), // concurrent-ish pin flip, newer
            add("alpha", hlc(150, 0, "cc")),
        ]
    }

    #[test]
    fn convergence_under_permutation() {
        let ops = sample_ops();
        let mut reference = Replica::default();
        for op in &ops {
            reference.apply(op);
        }
        let expected = reference.view();
        assert_eq!(
            expected,
            {
                let mut v = vec![
                    ("alpha".to_string(), false, 150),
                    ("beta".to_string(), false, 120),
                    ("delta".to_string(), true, 90),
                ];
                v.sort_by_key(|(t, ..)| item_id(t));
                v
            },
            "expected merge result"
        );

        let mut rng = Lcg(42);
        for _ in 0..500 {
            let mut shuffled = ops.clone();
            rng.shuffle(&mut shuffled);
            let mut r = Replica::default();
            for op in &shuffled {
                r.apply(op);
            }
            assert_eq!(r.view(), expected);
        }
    }

    #[test]
    fn idempotent() {
        let ops = sample_ops();
        let mut once = Replica::default();
        let mut twice = Replica::default();
        for op in &ops {
            once.apply(op);
            twice.apply(op);
            twice.apply(op);
        }
        for op in ops.iter().rev() {
            twice.apply(op);
        }
        assert_eq!(once.view(), twice.view());
    }

    #[test]
    fn tombstone_vs_readd() {
        let mut s = ItemState::default();
        let c = s.apply(&add("x", hlc(10, 0, "a")));
        assert!(c.resurrected && s.is_live());
        let c = s.apply(&del("x", hlc(20, 0, "b")));
        assert!(c.deleted && !s.is_live());
        // Older add loses against the tombstone.
        let c = s.apply(&add("x", hlc(15, 0, "c")));
        assert!(!c.any() && !s.is_live());
        // Newer add resurrects.
        let c = s.apply(&add("x", hlc(25, 0, "a")));
        assert!(c.resurrected && s.is_live());
        assert_eq!(s.used_at, 25);
        // Delete also clears a pin.
        s.apply(&pin("x", true, hlc(26, 0, "a")));
        assert!(s.is_pinned());
        s.apply(&del("x", hlc(27, 0, "a")));
        s.apply(&add("x", hlc(28, 0, "a")));
        assert!(s.is_live() && !s.is_pinned());
    }

    #[test]
    fn pin_lww() {
        let mut s = ItemState::default();
        s.apply(&add("p", hlc(1, 0, "a")));
        s.apply(&pin("p", true, hlc(5, 0, "a")));
        s.apply(&pin("p", false, hlc(5, 0, "b"))); // same wall: device tie-break, "b" wins
        assert!(!s.is_pinned());
        let c = s.apply(&pin("p", true, hlc(4, 9, "z"))); // older
        assert!(!c.pin_changed && !s.is_pinned());
        s.apply(&pin("p", true, hlc(5, 1, "a")));
        assert!(s.is_pinned());
    }

    #[test]
    fn hlc_monotonic_with_clock_skew() {
        let mut c = Clock::new("dev".into());
        let a = c.tick(1000);
        let b = c.tick(900); // wall clock went backwards
        let d = c.tick(900);
        assert!(a < b && b < d);
        assert_eq!(b.wall, 1000);

        // Remote ahead of us (skewed but within bounds): our next tick orders after it.
        let remote = hlc(5000, 7, "zz");
        c.observe(&remote, 1000);
        let e = c.tick(1001);
        assert!(e > remote, "{e} > {remote}");

        // Absurdly far-future remote does not drag the clock along.
        let far = hlc(1000 + MAX_DRIFT_MS * 10, 0, "zz");
        c.observe(&far, 1001);
        let f = c.tick(1002);
        assert!(f > e && f.wall < far.wall);
    }

    #[test]
    fn hlc_string_order_matches_ord() {
        let xs = [
            hlc(1, 0, "aaaa"),
            hlc(1, 0, "bbbb"),
            hlc(1, 1, "aaaa"),
            hlc(2, 0, "aaaa"),
            hlc(0x1_0000_0000, 0, "aaaa"),
        ];
        for w in xs.windows(2) {
            assert!(w[0] < w[1]);
            assert!(w[0].to_string() < w[1].to_string());
            assert_eq!(w[0].to_string().parse::<Hlc>().unwrap(), w[0]);
        }
    }

    #[test]
    fn snapshot_ops_recreate_state() {
        let mut s = ItemState::default();
        for op in [
            add("s", hlc(1, 0, "a")),
            pin("s", true, hlc(2, 0, "b")),
            add("s", hlc(3, 0, "c")),
        ] {
            s.apply(&op);
        }
        let mut copy = ItemState::default();
        for op in s.to_ops(&item_id("s"), Some(Content::Text("s"))) {
            copy.apply(&op);
        }
        assert_eq!(copy, s);

        s.apply(&del("s", hlc(9, 0, "a")));
        let mut copy = ItemState::default();
        for op in s.to_ops(&item_id("s"), None) {
            copy.apply(&op);
        }
        assert_eq!(copy.live, s.live);
        assert_eq!(copy.pinned, s.pinned);
    }

    #[test]
    fn op_json_roundtrip_and_validate() {
        let op = add("hello", hlc(7, 1, "0123456789abcdef"));
        let json = serde_json::to_string(&op).unwrap();
        let back: Op = serde_json::from_str(&json).unwrap();
        assert_eq!(back, op);
        assert!(back.validate().is_ok());
        let mut bad = op.clone();
        if let OpKind::Add { text, .. } = &mut bad.kind {
            *text = "tampered".into();
        }
        assert!(bad.validate().is_err());
    }

    /// `Op` exactly as devices before 0.1.7 (0.1.5 / 0.1.6) define it.
    mod v016 {
        use super::super::Hlc;
        use serde::Deserialize;

        #[derive(Debug, Deserialize, PartialEq)]
        #[serde(tag = "k", rename_all = "lowercase")]
        pub enum OpKind {
            Add {
                id: String,
                text: String,
                used: i64,
            },
            #[serde(rename = "img")]
            AddImage {
                id: String,
                w: u32,
                h: u32,
                bytes: i64,
                used: i64,
            },
            Pin {
                id: String,
                pinned: bool,
            },
            Delete {
                id: String,
            },
        }

        #[derive(Debug, Deserialize, PartialEq)]
        pub struct Op {
            pub hlc: Hlc,
            #[serde(flatten)]
            pub kind: OpKind,
        }
    }

    #[test]
    fn formats_travel_and_older_devices_ignore_them() {
        let mut op = add("rich", hlc(7, 1, "0123456789abcdef"));
        if let OpKind::Add { fmt, .. } = &mut op.kind {
            *fmt = Some(Formats::new(
                Some(b"<b>rich</b>".to_vec()),
                Some(b"{\\rtf1 rich}".to_vec()),
            ));
        }
        let json = serde_json::to_string(&op).unwrap();
        assert!(json.contains(r#""fmt":{"html":"#), "{json}");
        let back: Op = serde_json::from_str(&json).unwrap();
        assert_eq!(back, op);
        assert!(back.validate().is_ok());

        // A 0.1.6 device reads the same JSON as a plain Add (unknown field ignored).
        let old: v016::Op = serde_json::from_str(&json).unwrap();
        assert_eq!(
            old.kind,
            v016::OpKind::Add {
                id: item_id("rich"),
                text: "rich".into(),
                used: 7
            }
        );
        // ...also inside a sealed envelope, as it receives ops.
        let keys = crate::sync::crypto::Keys::from_master(&[7u8; 32]);
        let env = keys.seal("0123456789abcdef", 3, &op).unwrap();
        assert_eq!(keys.open(&env).unwrap(), op);

        // A 0.1.6 op (no `fmt`) is read here as "formats unknown"; a plain
        // copy from 0.1.7 says so explicitly (`{}`).
        let plain = add("rich", hlc(8, 0, "aa"));
        let old_json = serde_json::to_string(&plain).unwrap();
        assert!(!old_json.contains("fmt"), "{old_json}");
        assert_eq!(serde_json::from_str::<Op>(&old_json).unwrap(), plain);
        let explicit = r#"{"hlc":"00000000000800000000aa","k":"add","id":"ID","text":"rich","used":8,"fmt":{}}"#
            .replace("ID", &item_id("rich"));
        match serde_json::from_str::<Op>(&explicit).unwrap().kind {
            OpKind::Add { fmt, .. } => assert_eq!(fmt, Some(Formats::default())),
            other => panic!("{other:?}"),
        }
        assert!(serde_json::from_str::<v016::Op>(&explicit).is_ok());

        // Formats over the limit are refused like a tampered op.
        let mut big = op.clone();
        if let OpKind::Add { fmt, .. } = &mut big.kind {
            *fmt = Some(Formats {
                html: Some(vec![b'a'; crate::formats::MAX_FORMAT_BYTES + 1]),
                rtf: None,
            });
        }
        assert!(big.validate().is_err());
    }

    pub const IMG: &str = "00112233445566778899aabbccddeeff";

    pub fn add_image(id: &str, h: Hlc) -> Op {
        Op {
            kind: OpKind::AddImage {
                id: id.into(),
                w: 640,
                h: 360,
                bytes: 12_345,
                used: h.wall as i64,
            },
            hlc: h,
        }
    }

    #[test]
    fn image_ops_merge_like_texts() {
        let img = |id: &str, pinned: bool, h| Op {
            hlc: h,
            kind: OpKind::Pin {
                id: id.into(),
                pinned,
            },
        };
        let del_img = |id: &str, h| Op {
            hlc: h,
            kind: OpKind::Delete { id: id.into() },
        };
        let other = "ffeeddccbbaa99887766554433221100";
        let ops = vec![
            add_image(IMG, hlc(100, 0, "aa")),
            add_image(IMG, hlc(101, 0, "bb")), // same image on two devices
            img(IMG, true, hlc(105, 0, "bb")),
            add_image(other, hlc(102, 0, "aa")),
            del_img(other, hlc(110, 0, "bb")), // tombstone wins over the older add
            add("text", hlc(103, 0, "cc")),
        ];
        let mut reference = Replica::default();
        for op in &ops {
            reference.apply(op);
        }
        let expected = reference.view();
        assert_eq!(expected.len(), 2);
        assert!(expected.contains(&(format!("img:{IMG}"), true, 101)));
        let mut rng = Lcg(7);
        for _ in 0..200 {
            let mut shuffled = ops.clone();
            rng.shuffle(&mut shuffled);
            let mut r = Replica::default();
            for op in &shuffled {
                r.apply(op);
                r.apply(op);
            }
            assert_eq!(r.view(), expected);
        }
        // A newer copy of the deleted image resurrects it; snapshots recreate it.
        let mut s = ItemState::default();
        for op in [&ops[3], &ops[4]] {
            s.apply(op);
        }
        assert!(s.apply(&add_image(other, hlc(120, 0, "aa"))).resurrected);
        let content = Content::Image {
            w: 640,
            h: 360,
            bytes: 12_345,
        };
        let mut copy = ItemState::default();
        let re = s.to_ops(other, Some(content));
        assert!(matches!(re[0].kind, OpKind::AddImage { .. }));
        for op in re {
            copy.apply(&op);
        }
        assert_eq!(copy, s);
    }

    #[test]
    fn image_op_json_and_validate() {
        let op = add_image(IMG, hlc(7, 1, "0123456789abcdef"));
        let json = serde_json::to_string(&op).unwrap();
        assert!(json.contains(r#""k":"img""#), "{json}");
        let back: Op = serde_json::from_str(&json).unwrap();
        assert_eq!(back, op);
        assert!(back.validate().is_ok());
        let bad = |id: &str, w: u32, bytes: i64| {
            Op {
                hlc: hlc(7, 1, "d"),
                kind: OpKind::AddImage {
                    id: id.into(),
                    w,
                    h: 360,
                    bytes,
                    used: 7,
                },
            }
            .validate()
            .is_err()
        };
        assert!(!bad(IMG, 640, 1));
        assert!(bad("../etc/passwd", 640, 1));
        assert!(bad("00112233445566778899AABBCCDDEEFF", 640, 1));
        assert!(bad(IMG, 0, 1));
        assert!(bad(IMG, 9000, 1));
        let max = crate::sync::store::SYNC_MAX_IMAGE_BYTES as i64;
        assert!(!bad(IMG, 640, max));
        assert!(bad(IMG, 640, max + 1));
        assert!(bad(IMG, 640, 0));
    }
}
