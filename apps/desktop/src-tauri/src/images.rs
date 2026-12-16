//! Image history: decoding what the clipboard holds, limits, content keys,
//! PNG files + thumbnails in `<app data>/images/`, and cleanup.
//!
//! Images never live in SQLite: a row only carries the key, size and byte count.
//! Files are `<key>.png` (full image) and `<key>.thumb.png` (at most
//! `THUMB_MAX` px on the long side), where `key` is 32 hex chars of
//! SHA-256(width, height, RGBA). Images are local only (never synced).

use std::io::Cursor;
use std::path::{Path, PathBuf};

use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::{ImageEncoder, ImageFormat, ImageReader, Limits, RgbaImage};
use rusqlite::Connection;
use sha2::{Digest, Sha256};

/// Larger images are not recorded (hole `too_large`).
pub const MAX_SIDE: u32 = 8192;
pub const MAX_RGBA_BYTES: u64 = 40 * 1024 * 1024;
/// Thumbnails fit in this many px (a 96 px box at 2x).
pub const THUMB_MAX: u32 = 192;
/// Hex characters of a key (128 bits).
const KEY_LEN: usize = 32;
const THUMB_SUFFIX: &str = ".thumb.png";

/// What the clipboard held, as read by `platform::read_image`.
pub enum ClipImage {
    /// Encoded PNG (macOS `public.png` / TIFF converted by AppKit, Windows "PNG").
    #[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
    Png(Vec<u8>),
    /// Already decoded RGBA8 (arboard on Windows DIB / Linux).
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    Rgba {
        width: u32,
        height: u32,
        bytes: Vec<u8>,
    },
    /// Known to be over the limits before decoding.
    TooLarge,
}

/// A decoded image ready to store.
pub struct Decoded {
    pub key: String,
    /// `items.hash` (first 8 bytes of the digest), for dedupe like texts.
    pub hash: i64,
    pub rgba: RgbaImage,
    /// The clipboard's own PNG, written as-is instead of re-encoding.
    pub source_png: Option<Vec<u8>>,
}

pub enum Prepared {
    Image(Decoded),
    TooLarge,
    Unreadable,
}

pub fn within_limits(width: u32, height: u32) -> bool {
    width > 0
        && height > 0
        && width <= MAX_SIDE
        && height <= MAX_SIDE
        && u64::from(width) * u64::from(height) * 4 <= MAX_RGBA_BYTES
}

fn decode_limits() -> Limits {
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    // 16-bit PNGs decode to twice the RGBA8 size before conversion.
    limits.max_alloc = Some(MAX_RGBA_BYTES * 2 + 1024 * 1024);
    limits
}

/// Decodes a PNG to RGBA8, refusing (cheaply, from the header) anything over the limits.
pub fn decode_png(png: &[u8]) -> Prepared {
    let header = ImageReader::with_format(Cursor::new(png), ImageFormat::Png);
    match header.into_dimensions() {
        Ok((w, h)) if !within_limits(w, h) => return Prepared::TooLarge,
        Ok(_) => {}
        Err(_) => return Prepared::Unreadable,
    }
    let mut reader = ImageReader::with_format(Cursor::new(png), ImageFormat::Png);
    reader.limits(decode_limits());
    match reader.decode() {
        Ok(img) => Prepared::Image(keyed(img.into_rgba8(), None)),
        Err(_) => Prepared::Unreadable,
    }
}

/// Limits, decode and key. Runs on the image worker, never the watcher thread.
pub fn prepare(clip: ClipImage) -> Prepared {
    match clip {
        ClipImage::TooLarge => Prepared::TooLarge,
        ClipImage::Png(png) => match decode_png(&png) {
            Prepared::Image(mut d) => {
                d.source_png = Some(png);
                Prepared::Image(d)
            }
            other => other,
        },
        ClipImage::Rgba {
            width,
            height,
            bytes,
        } => {
            if !within_limits(width, height) {
                return Prepared::TooLarge;
            }
            match RgbaImage::from_raw(width, height, bytes) {
                Some(img) => Prepared::Image(keyed(img, None)),
                None => Prepared::Unreadable,
            }
        }
    }
}

fn keyed(rgba: RgbaImage, source_png: Option<Vec<u8>>) -> Decoded {
    let (key, hash) = content_key(rgba.width(), rgba.height(), rgba.as_raw());
    Decoded {
        key,
        hash,
        rgba,
        source_png,
    }
}

/// SHA-256 over (width, height, RGBA): the same pixels are the same item,
/// whatever format the clipboard carried them in.
pub fn content_key(width: u32, height: u32, rgba: &[u8]) -> (String, i64) {
    let mut h = Sha256::new();
    h.update(width.to_le_bytes());
    h.update(height.to_le_bytes());
    h.update(rgba);
    let digest = h.finalize();
    let key = hex::encode(&digest[..KEY_LEN / 2]);
    let mut first = [0u8; 8];
    first.copy_from_slice(&digest[..8]);
    (key, i64::from_be_bytes(first))
}

pub fn is_key(s: &str) -> bool {
    s.len() == KEY_LEN && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn encode_png(img: &RgbaImage, compression: CompressionType) -> image::ImageResult<Vec<u8>> {
    let mut out = Vec::new();
    PngEncoder::new_with_quality(&mut out, compression, FilterType::Adaptive).write_image(
        img.as_raw(),
        img.width(),
        img.height(),
        image::ExtendedColorType::Rgba8,
    )?;
    Ok(out)
}

/// Fits `img` into `THUMB_MAX` × `THUMB_MAX` (never upscales).
pub fn thumbnail(img: &RgbaImage) -> RgbaImage {
    let (w, h) = img.dimensions();
    if w <= THUMB_MAX && h <= THUMB_MAX {
        return img.clone();
    }
    let scale = f64::from(THUMB_MAX) / f64::from(w.max(h));
    let tw = ((f64::from(w) * scale).round() as u32).clamp(1, THUMB_MAX);
    let th = ((f64::from(h) * scale).round() as u32).clamp(1, THUMB_MAX);
    // Area averaging: fast and clean for large reductions.
    image::imageops::thumbnail(img, tw, th)
}

/// Encoded files for one image, built off the database lock.
pub struct Encoded {
    pub png: Vec<u8>,
    pub thumb: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

/// Consumes the decoded pixels (they are dropped as soon as encoding is done).
pub fn encode(d: Decoded) -> image::ImageResult<Encoded> {
    let (width, height) = d.rgba.dimensions();
    let thumb = encode_png(&thumbnail(&d.rgba), CompressionType::Default)?;
    let png = match d.source_png {
        Some(png) => png,
        None => encode_png(&d.rgba, CompressionType::Fast)?,
    };
    Ok(Encoded {
        png,
        thumb,
        width,
        height,
    })
}

/// Full image decoded for pasting (arboard; macOS hands AppKit the PNG itself).
#[cfg(not(target_os = "macos"))]
pub fn decode_for_paste(png: &[u8]) -> Result<RgbaImage, String> {
    match decode_png(png) {
        Prepared::Image(d) => Ok(d.rgba),
        Prepared::TooLarge => Err("画像が大きすぎます".into()),
        Prepared::Unreadable => Err("画像を読み込めません".into()),
    }
}

/// `<app data>/images`.
pub struct ImageStore {
    dir: PathBuf,
}

impl ImageStore {
    pub fn new(dir: PathBuf) -> std::io::Result<Self> {
        std::fs::create_dir_all(&dir)?;
        Ok(Self { dir })
    }

    pub fn full_path(&self, key: &str) -> PathBuf {
        self.dir.join(format!("{key}.png"))
    }

    pub fn thumb_path(&self, key: &str) -> PathBuf {
        self.dir.join(format!("{key}{THUMB_SUFFIX}"))
    }

    /// Writes both files (temp + rename, so a reader never sees half a file).
    pub fn write(&self, key: &str, enc: &Encoded) -> std::io::Result<()> {
        write_atomic(&self.full_path(key), &enc.png)?;
        write_atomic(&self.thumb_path(key), &enc.thumb)
    }

    pub fn read_png(&self, key: &str) -> std::io::Result<Vec<u8>> {
        if !is_key(key) {
            return Err(std::io::Error::other("invalid image key"));
        }
        std::fs::read(self.full_path(key))
    }

    fn remove(&self, key: &str) {
        for path in [self.full_path(key), self.thumb_path(key)] {
            match std::fs::remove_file(&path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => eprintln!("pastetense: remove {}: {e}", path.display()),
            }
        }
    }

    /// Deletes the files of image rows deleted since the last sweep (any path:
    /// delete, clear, prune, sync). A key copied again in the meantime is kept.
    pub fn sweep(&self, conn: &Connection) -> rusqlite::Result<usize> {
        let keys: Vec<String> = conn
            .prepare(
                "SELECT key FROM image_trash
                 WHERE key NOT IN (SELECT image_key FROM items WHERE image_key IS NOT NULL)",
            )?
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        for key in keys.iter().filter(|k| is_key(k)) {
            self.remove(key);
        }
        conn.execute("DELETE FROM image_trash", [])?;
        Ok(keys.len())
    }

    /// At startup: removes files no row refers to (crash between writing files
    /// and inserting the row, leftovers of an interrupted sweep, temp files).
    pub fn cleanup_orphans(&self, conn: &Connection) -> rusqlite::Result<usize> {
        self.sweep(conn)?;
        let Ok(dir) = std::fs::read_dir(&self.dir) else {
            return Ok(0);
        };
        let mut known = std::collections::HashSet::new();
        let mut stmt = conn.prepare("SELECT image_key FROM items WHERE image_key IS NOT NULL")?;
        for key in stmt.query_map([], |r| r.get::<_, String>(0))? {
            known.insert(key?);
        }
        let mut n = 0;
        for entry in dir.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            let keep = file_key(name).is_some_and(|k| known.contains(k));
            if !keep
                && entry.file_type().is_ok_and(|t| t.is_file())
                && std::fs::remove_file(entry.path()).is_ok()
            {
                n += 1;
            }
        }
        Ok(n)
    }

    /// Resolves a request path of the thumbnail scheme to a file in this
    /// directory. Only `<key>.thumb.png` is served; anything else is refused.
    pub fn resolve_thumb(&self, request_path: &str) -> Option<PathBuf> {
        let name = request_path.strip_prefix('/').unwrap_or(request_path);
        let key = name.strip_suffix(THUMB_SUFFIX)?;
        is_key(key).then(|| self.thumb_path(key))
    }
}

/// `<key>.png` / `<key>.thumb.png` → key.
fn file_key(name: &str) -> Option<&str> {
    let key = name
        .strip_suffix(THUMB_SUFFIX)
        .or_else(|| name.strip_suffix(".png"))?;
    is_key(key).then_some(key)
}

fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)
}

/// URL of a thumbnail for the webview (custom scheme, see `lib.rs`).
pub fn thumb_url(key: &str) -> String {
    if cfg!(windows) {
        format!("http://{SCHEME}.localhost/{key}{THUMB_SUFFIX}")
    } else {
        format!("{SCHEME}://localhost/{key}{THUMB_SUFFIX}")
    }
}

pub const SCHEME: &str = "pastetense-img";

#[cfg(test)]
pub mod tests {
    use super::*;

    /// A small RGBA test image whose pixels depend on `seed`.
    pub fn sample(width: u32, height: u32, seed: u8) -> RgbaImage {
        RgbaImage::from_fn(width, height, |x, y| {
            image::Rgba([
                (x as u8).wrapping_add(seed),
                (y as u8).wrapping_mul(3),
                seed,
                if (x + y) % 7 == 0 { 0 } else { 255 },
            ])
        })
    }

    pub fn png_of(img: &RgbaImage) -> Vec<u8> {
        encode_png(img, CompressionType::Fast).unwrap()
    }

    #[test]
    fn limits() {
        assert!(within_limits(1, 1));
        assert!(within_limits(8192, 1));
        assert!(!within_limits(8193, 1));
        assert!(!within_limits(0, 10));
        // 4000 × 3000 × 4 = 48 MB > 40 MB
        assert!(!within_limits(4000, 3000));
        assert!(within_limits(3840, 2160));
    }

    #[test]
    fn too_large_png_is_refused_from_the_header() {
        // A 9000 × 1 PNG is tiny on disk but over the side limit.
        let wide = png_of(&RgbaImage::new(9000, 1));
        assert!(matches!(prepare(ClipImage::Png(wide)), Prepared::TooLarge));
        assert!(matches!(
            prepare(ClipImage::Rgba {
                width: 9000,
                height: 1,
                bytes: vec![0; 9000 * 4]
            }),
            Prepared::TooLarge
        ));
        assert!(matches!(
            prepare(ClipImage::Png(b"not a png".to_vec())),
            Prepared::Unreadable
        ));
    }

    #[test]
    fn same_pixels_same_key_whatever_the_format() {
        let img = sample(40, 30, 1);
        let Prepared::Image(a) = prepare(ClipImage::Png(png_of(&img))) else {
            panic!()
        };
        let Prepared::Image(b) = prepare(ClipImage::Rgba {
            width: 40,
            height: 30,
            bytes: img.as_raw().clone(),
        }) else {
            panic!()
        };
        assert_eq!(a.key, b.key);
        assert_eq!(a.hash, b.hash);
        assert!(is_key(&a.key));
        let (other, _) = content_key(30, 40, img.as_raw());
        assert_ne!(other, a.key, "dimensions are part of the key");
    }

    #[test]
    fn thumbnail_fits_and_keeps_aspect() {
        assert_eq!(thumbnail(&sample(1280, 720, 0)).dimensions(), (192, 108));
        assert_eq!(thumbnail(&sample(300, 1200, 0)).dimensions(), (48, 192));
        assert_eq!(thumbnail(&sample(4000, 2, 0)).dimensions(), (192, 1));
        assert_eq!(
            thumbnail(&sample(50, 20, 0)).dimensions(),
            (50, 20),
            "no upscaling"
        );
        let Prepared::Image(d) = prepare(ClipImage::Png(png_of(&sample(640, 480, 2)))) else {
            panic!()
        };
        let enc = encode(d).unwrap();
        assert_eq!((enc.width, enc.height), (640, 480));
        let Prepared::Image(t) = decode_png(&enc.thumb) else {
            panic!()
        };
        assert_eq!(t.rgba.dimensions(), (192, 144));
    }

    #[test]
    fn thumb_paths_are_validated() {
        let dir = tempfile::tempdir().unwrap();
        let store = ImageStore::new(dir.path().join("images")).unwrap();
        let key = "0123456789abcdef0123456789abcdef";
        assert_eq!(
            store.resolve_thumb(&format!("/{key}.thumb.png")),
            Some(store.thumb_path(key))
        );
        for bad in [
            "/../history.sqlite3",
            "/..%2Fhistory.sqlite3",
            &format!("/{key}.png"),
            &format!("/../{key}.thumb.png"),
            &format!("/sub/{key}.thumb.png"),
            "/0123456789ABCDEF0123456789ABCDEF.thumb.png",
            "/0123456789abcdef.thumb.png",
            "/.thumb.png",
            "",
            "/",
            &format!("/{key}.thumb.png/.."),
            &format!("/{key}.thumb.png?x=1"),
            &format!("/{}.thumb.png", "z".repeat(32)),
        ] {
            assert_eq!(store.resolve_thumb(bad), None, "{bad}");
        }
        assert!(store.read_png("../x").is_err());
    }
}
