//! Shared-folder transport (Dropbox / iCloud Drive / OneDrive / NAS ...).
//!
//! Layout: `<folder>/clipkeep-sync/<group_id>/<device_id>.log`, append-only,
//! one JSON envelope per line. Each device writes only its own file and reads
//! the others from a remembered byte offset. A trailing partial line (sync
//! client still copying) is left for the next poll.
//!
//! TODO(compaction): logs grow forever. Rewriting a log in place is unsafe
//! with cloud sync clients (a reader may see a half-replaced file), so a
//! future version should switch to a new generation file
//! (`<device>.<gen>.log`) containing `queue_snapshot` output and delete the
//! old one after a grace period.

use std::collections::HashMap;
use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::transport::{Envelope, Incoming, Transport};

pub const POLL_INTERVAL: Duration = Duration::from_secs(10);
/// Bytes read per file per poll (bounds memory for huge backlogs).
const READ_CHUNK: u64 = 4 * 1024 * 1024;

pub struct FolderTransport {
    dir: PathBuf,
    device: String,
    offsets: HashMap<String, u64>,
    interval: Duration,
    poll_now: bool,
}

impl FolderTransport {
    pub fn new(
        root: &Path,
        group_id: &str,
        device: &str,
        checkpoint: Option<String>,
    ) -> Result<Self, String> {
        if root.as_os_str().is_empty() || !root.is_dir() {
            return Err(format!("同期フォルダが見つかりません: {}", root.display()));
        }
        let dir = root.join("clipkeep-sync").join(group_id);
        fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let offsets = checkpoint
            .and_then(|c| serde_json::from_str(&c).ok())
            .unwrap_or_default();
        Ok(Self {
            dir,
            device: device.to_string(),
            offsets,
            interval: POLL_INTERVAL,
            poll_now: true,
        })
    }

    pub fn with_interval(mut self, interval: Duration) -> Self {
        self.interval = interval;
        self
    }
}

fn is_device_id(s: &str) -> bool {
    !s.is_empty() && s.len() <= 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn append(path: &Path, lines: &[u8]) -> std::io::Result<()> {
    let mut f = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .read(true)
        .open(path)?;
    let len = f.metadata()?.len();
    if len > 0 {
        // Repair a torn last line (e.g. crash mid-write) so ours starts cleanly.
        let mut last = [0u8; 1];
        f.seek(SeekFrom::Start(len - 1))?;
        f.read_exact(&mut last)?;
        if last[0] != b'\n' {
            f.write_all(b"\n")?;
        }
    }
    f.write_all(lines)?;
    f.sync_data()
}

struct ScanResult {
    envelopes: Vec<Envelope>,
    offsets: HashMap<String, u64>,
    more: bool,
}

fn scan(dir: &Path, own: &str, mut offsets: HashMap<String, u64>) -> std::io::Result<ScanResult> {
    let mut envelopes = Vec::new();
    let mut more = false;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(device) = name.strip_suffix(".log") else {
            continue;
        };
        if device == own || !is_device_id(device) {
            continue;
        }
        let mut f = match fs::File::open(entry.path()) {
            Ok(f) => f,
            Err(_) => continue, // e.g. placeholder of a not-yet-downloaded cloud file
        };
        let len = f.metadata()?.len();
        let mut offset = offsets.get(&name).copied().unwrap_or(0);
        if len < offset {
            // File was replaced / truncated: re-read (ops are idempotent, seq dedupes).
            offset = 0;
        }
        if len == offset {
            continue;
        }
        let want = (len - offset).min(READ_CHUNK);
        more |= len - offset > READ_CHUNK;
        f.seek(SeekFrom::Start(offset))?;
        let mut buf = Vec::with_capacity(want as usize);
        f.take(want).read_to_end(&mut buf)?;
        let Some(end) = buf.iter().rposition(|&b| b == b'\n') else {
            continue; // only a partial line so far
        };
        for line in buf[..end].split(|&b| b == b'\n') {
            if line.is_empty() {
                continue;
            }
            match serde_json::from_slice::<Envelope>(line) {
                Ok(env) if env.d == device => envelopes.push(env),
                _ => {} // torn / foreign line: skip
            }
        }
        offsets.insert(name, offset + end as u64 + 1);
    }
    Ok(ScanResult {
        envelopes,
        offsets,
        more,
    })
}

impl Transport for FolderTransport {
    fn name(&self) -> &'static str {
        "folder"
    }

    async fn push(&mut self, envelopes: Vec<Envelope>) -> Result<(), String> {
        if envelopes.is_empty() {
            return Ok(());
        }
        let mut lines = Vec::new();
        for env in &envelopes {
            serde_json::to_writer(&mut lines, env).map_err(|e| e.to_string())?;
            lines.push(b'\n');
        }
        let path = self.dir.join(format!("{}.log", self.device));
        tokio::task::spawn_blocking(move || append(&path, &lines))
            .await
            .map_err(|e| e.to_string())?
            .map_err(|e| format!("同期フォルダに書き込めません: {e}"))
    }

    async fn recv(&mut self) -> Result<Incoming, String> {
        if self.poll_now {
            self.poll_now = false;
        } else {
            tokio::time::sleep(self.interval).await;
        }
        let dir = self.dir.clone();
        let own = self.device.clone();
        let offsets = self.offsets.clone();
        let res = tokio::task::spawn_blocking(move || scan(&dir, &own, offsets))
            .await
            .map_err(|e| e.to_string())?
            .map_err(|e| format!("同期フォルダを読めません: {e}"))?;
        // Only now (after the last await) commit state: keeps recv cancel-safe.
        self.offsets = res.offsets;
        self.poll_now = res.more;
        Ok(Incoming {
            envelopes: res.envelopes,
            checkpoint: serde_json::to_string(&self.offsets).ok(),
            ..Default::default()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(d: &str, s: u64) -> Envelope {
        Envelope {
            d: d.into(),
            s,
            c: format!("c{s}"),
        }
    }

    #[test]
    fn scan_tolerates_partial_lines_and_truncation() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let other = dir.join("bbbb.log");
        let line = |e: &Envelope| format!("{}\n", serde_json::to_string(e).unwrap());

        fs::write(
            &other,
            format!("{}{}", line(&env("bbbb", 1)), "{\"d\":\"bb"),
        )
        .unwrap();
        fs::write(dir.join("aaaa.log"), line(&env("aaaa", 1))).unwrap(); // own: ignored
        fs::write(dir.join("notes.txt"), "x").unwrap();

        let r = scan(dir, "aaaa", HashMap::new()).unwrap();
        assert_eq!(r.envelopes, [env("bbbb", 1)]);
        let off = r.offsets["bbbb.log"];

        // Complete the partial line and add another.
        let full = format!(
            "{}{}{}",
            line(&env("bbbb", 1)),
            line(&env("bbbb", 2)),
            line(&env("bbbb", 3))
        );
        fs::write(&other, &full).unwrap();
        let r = scan(dir, "aaaa", r.offsets).unwrap();
        assert_eq!(r.envelopes, [env("bbbb", 2), env("bbbb", 3)]);
        assert!(r.offsets["bbbb.log"] > off);

        // Truncated / replaced file: read from the start again.
        fs::write(&other, line(&env("bbbb", 9))).unwrap();
        let r = scan(dir, "aaaa", r.offsets).unwrap();
        assert_eq!(r.envelopes, [env("bbbb", 9)]);
    }

    #[test]
    fn append_repairs_torn_last_line() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("x.log");
        fs::write(&p, "{\"torn").unwrap();
        append(&p, b"{\"ok\":1}\n").unwrap();
        assert_eq!(fs::read_to_string(&p).unwrap(), "{\"torn\n{\"ok\":1}\n");
    }
}
