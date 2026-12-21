//! Formatting kept with a text item: HTML and RTF, next to the plain text.
//!
//! Stored as found (encrypted like the text, see `db::set_formats`), each at
//! most [`MAX_FORMAT_BYTES`]; a larger format is dropped and the text kept.
//! The plain text stays the item's identity (dedupe hash, search, previews).
//!
//! HTML is kept as an HTML document or fragment in UTF-8 on every platform:
//! Windows' "HTML Format" (CF_HTML) header is taken off when reading and put
//! back when writing ([`cf_html_extract`] / [`cf_html_wrap`]), so items
//! synced between macOS and Windows paste the same way. RTF is RTF everywhere.
//! Pure code: compiled and tested on every platform.
// The CF_HTML / RTF helpers are used by the Windows backend only.
#![cfg_attr(not(windows), allow(dead_code))]

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use serde::{Deserialize, Serialize};

/// Larger formats are not stored (the text is).
pub const MAX_FORMAT_BYTES: usize = 1024 * 1024;

/// The rich formats of one text item. Empty: a plain-text copy.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Formats {
    /// HTML (UTF-8), without the Windows CF_HTML header.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "b64_opt")]
    pub html: Option<Vec<u8>>,
    /// RTF, without trailing NULs.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "b64_opt")]
    pub rtf: Option<Vec<u8>>,
}

/// Database `item_formats.kind` values.
pub const KIND_HTML: &str = "html";
pub const KIND_RTF: &str = "rtf";

impl Formats {
    /// Keeps each format that is non-empty and within [`MAX_FORMAT_BYTES`].
    pub fn new(html: Option<Vec<u8>>, rtf: Option<Vec<u8>>) -> Self {
        let keep = |v: Option<Vec<u8>>| v.filter(|b| !b.is_empty() && b.len() <= MAX_FORMAT_BYTES);
        Self {
            html: keep(html),
            rtf: keep(rtf),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.html.is_none() && self.rtf.is_none()
    }

    /// Bytes of all formats together.
    pub fn len(&self) -> usize {
        self.html.as_ref().map_or(0, Vec::len) + self.rtf.as_ref().map_or(0, Vec::len)
    }

    /// Every format within the size limit (a check for data from elsewhere, e.g. sync).
    pub fn within_limits(&self) -> bool {
        [&self.html, &self.rtf]
            .into_iter()
            .flatten()
            .all(|b| !b.is_empty() && b.len() <= MAX_FORMAT_BYTES)
    }

    /// `(kind, bytes)` of each present format, as stored.
    pub fn parts(&self) -> impl Iterator<Item = (&'static str, &[u8])> {
        [(KIND_HTML, &self.html), (KIND_RTF, &self.rtf)]
            .into_iter()
            .filter_map(|(k, v)| v.as_deref().map(|b| (k, b)))
    }
}

/// `Option<Vec<u8>>` as an optional base64 string (sync ops).
mod b64_opt {
    use super::{Engine, B64};
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(v: &Option<Vec<u8>>, s: S) -> Result<S::Ok, S::Error> {
        match v {
            Some(b) => s.serialize_str(&B64.encode(b)),
            None => s.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Vec<u8>>, D::Error> {
        Option::<String>::deserialize(d)?
            .map(|s| B64.decode(s.as_bytes()).map_err(serde::de::Error::custom))
            .transpose()
    }
}

/// RTF as found on the clipboard: Windows may pad it with NULs.
pub fn trim_rtf(mut raw: Vec<u8>) -> Vec<u8> {
    while raw.last() == Some(&0) {
        raw.pop();
    }
    raw
}

const START_FRAGMENT: &str = "<!--StartFragment-->";
const END_FRAGMENT: &str = "<!--EndFragment-->";

/// Offset value of `name:` in a CF_HTML header (`-1` and missing are `None`).
fn header_offset(header: &str, name: &str) -> Option<usize> {
    header.lines().find_map(|line| {
        let value = line.strip_prefix(name)?.strip_prefix(':')?;
        value
            .trim()
            .parse::<i64>()
            .ok()
            .and_then(|v| usize::try_from(v).ok())
    })
}

/// The HTML of a Windows "HTML Format" clipboard entry (CF_HTML): the part
/// from `StartHTML` to `EndHTML` (or the fragment when no HTML range is
/// given). `None` if the header is unreadable or the HTML is empty.
pub fn cf_html_extract(raw: &[u8]) -> Option<Vec<u8>> {
    let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
    let raw = &raw[..end];
    // The header is ASCII and ends where the HTML starts; never longer than this.
    let head = String::from_utf8_lossy(&raw[..raw.len().min(512)]);
    let range = |start: &str, end: &str| {
        let (s, e) = (header_offset(&head, start)?, header_offset(&head, end)?);
        (s < e && e <= raw.len()).then_some(s..e)
    };
    let span = range("StartHTML", "EndHTML").or_else(|| range("StartFragment", "EndFragment"))?;
    let html = raw[span].to_vec();
    (!html.iter().all(u8::is_ascii_whitespace)).then_some(html)
}

/// Case-insensitive search for an ASCII `needle` from `from`.
fn find_ascii(hay: &[u8], needle: &str, from: usize) -> Option<usize> {
    let n = needle.as_bytes();
    hay.get(from..)?
        .windows(n.len())
        .position(|w| w.eq_ignore_ascii_case(n))
        .map(|p| p + from)
}

fn rfind_ascii(hay: &[u8], needle: &str) -> Option<usize> {
    let n = needle.as_bytes();
    hay.windows(n.len())
        .rposition(|w| w.eq_ignore_ascii_case(n))
}

/// Windows "HTML Format" (CF_HTML) bytes for `html`: the header with byte
/// offsets, then the HTML with fragment markers. HTML that already has the
/// markers (it came from Windows) is used as is; a document with a `<body>`
/// gets them inside the body; anything else is wrapped in `<html><body>`.
pub fn cf_html_wrap(html: &[u8]) -> Vec<u8> {
    let marked = find_ascii(html, START_FRAGMENT, 0)
        .zip(find_ascii(html, END_FRAGMENT, 0))
        .is_some_and(|(s, e)| s < e);
    let doc: Vec<u8> = if marked {
        html.to_vec()
    } else {
        let body = find_ascii(html, "<body", 0)
            .and_then(|b| find_ascii(html, ">", b))
            .map(|gt| gt + 1)
            .zip(rfind_ascii(html, "</body"))
            .filter(|(open, close)| open <= close);
        let mut doc = Vec::with_capacity(html.len() + 64);
        match body {
            Some((open, close)) => {
                doc.extend_from_slice(&html[..open]);
                doc.extend_from_slice(START_FRAGMENT.as_bytes());
                doc.extend_from_slice(&html[open..close]);
                doc.extend_from_slice(END_FRAGMENT.as_bytes());
                doc.extend_from_slice(&html[close..]);
            }
            None => {
                doc.extend_from_slice(b"<html><body>");
                doc.extend_from_slice(START_FRAGMENT.as_bytes());
                doc.extend_from_slice(html);
                doc.extend_from_slice(END_FRAGMENT.as_bytes());
                doc.extend_from_slice(b"</body></html>");
            }
        }
        doc
    };
    let frag_start = find_ascii(&doc, START_FRAGMENT, 0).map_or(0, |p| p + START_FRAGMENT.len());
    let frag_end = find_ascii(&doc, END_FRAGMENT, frag_start).unwrap_or(doc.len());
    // Fixed-width offsets, so the header length does not depend on them.
    let header_len = format!(
        "Version:0.9\r\nStartHTML:{0:010}\r\nEndHTML:{0:010}\r\nStartFragment:{0:010}\r\nEndFragment:{0:010}\r\n",
        0
    )
    .len();
    let header = format!(
        "Version:0.9\r\nStartHTML:{:010}\r\nEndHTML:{:010}\r\nStartFragment:{:010}\r\nEndFragment:{:010}\r\n",
        header_len,
        header_len + doc.len(),
        header_len + frag_start,
        header_len + frag_end,
    );
    let mut out = header.into_bytes();
    out.extend_from_slice(&doc);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caps_and_empties_are_dropped() {
        let f = Formats::new(
            Some(vec![b'a'; MAX_FORMAT_BYTES + 1]),
            Some(b"{\\rtf1}".to_vec()),
        );
        assert_eq!(f.html, None, "over the cap: dropped");
        assert_eq!(f.rtf.as_deref(), Some(&b"{\\rtf1}"[..]));
        assert!(Formats::new(Some(Vec::new()), None).is_empty());
        let max = Formats::new(Some(vec![b'a'; MAX_FORMAT_BYTES]), None);
        assert!(max.html.is_some() && max.within_limits());
        assert_eq!(max.len(), MAX_FORMAT_BYTES);
        assert!(!Formats {
            html: Some(Vec::new()),
            rtf: None
        }
        .within_limits());
    }

    #[test]
    fn rtf_padding_is_trimmed() {
        assert_eq!(trim_rtf(b"{\\rtf1 x}\0\0".to_vec()), b"{\\rtf1 x}");
        assert_eq!(trim_rtf(b"{\\rtf1}".to_vec()), b"{\\rtf1}");
    }

    #[test]
    fn cf_html_round_trip() {
        for html in [
            &b"<b>bold</b> text"[..],
            b"<html><head><meta charset=\"utf-8\"></head><BODY class=x><p>\xe6\x97\xa5\xe6\x9c\xac</p></BODY></html>",
            b"<html><body><!--StartFragment--><i>x</i><!--EndFragment--></body></html>",
        ] {
            let wrapped = cf_html_wrap(html);
            let text = String::from_utf8(wrapped.clone()).unwrap();
            let off = |n: &str| header_offset(&text, n).unwrap();
            // Offsets point at what they claim.
            assert!(text[off("StartHTML")..].starts_with('<'), "{text}");
            assert_eq!(off("EndHTML"), wrapped.len());
            assert!(text[..off("StartFragment")].ends_with(START_FRAGMENT));
            assert!(text[off("EndFragment")..].starts_with(END_FRAGMENT));
            let back = cf_html_extract(&wrapped).unwrap();
            // The content survives (markers added at most once).
            let back_s = String::from_utf8(back.clone()).unwrap();
            let inner = std::str::from_utf8(html).unwrap();
            let core = inner
                .replace(START_FRAGMENT, "")
                .replace(END_FRAGMENT, "");
            assert!(
                back_s.replace(START_FRAGMENT, "").replace(END_FRAGMENT, "").contains(
                    core.trim_start_matches("<html><body>")
                        .trim_end_matches("</body></html>")
                ),
                "{back_s}"
            );
            assert_eq!(back_s.matches(START_FRAGMENT).count(), 1);
            // Wrapping again (Windows → store → Windows) is stable.
            assert_eq!(cf_html_wrap(&back), wrapped);
        }
    }

    #[test]
    fn cf_html_from_other_apps() {
        // As written by browsers (CRLF, trailing NUL, a SourceURL line).
        let body = "<html>\r\n<body>\r\n<!--StartFragment--><b>Hi</b><!--EndFragment-->\r\n</body>\r\n</html>";
        let head_len = 105 + "SourceURL:https://example.com/\r\n".len();
        let header = format!(
            "Version:0.9\r\nStartHTML:{:010}\r\nEndHTML:{:010}\r\nStartFragment:{:010}\r\nEndFragment:{:010}\r\nSourceURL:https://example.com/\r\n",
            head_len,
            head_len + body.len(),
            head_len + body.find("<b>").unwrap(),
            head_len + body.find("<!--End").unwrap(),
        );
        assert_eq!(header.len(), head_len);
        let mut raw = format!("{header}{body}").into_bytes();
        raw.extend_from_slice(&[0, 0]);
        assert_eq!(cf_html_extract(&raw).unwrap(), body.as_bytes());
        // Only a fragment range (StartHTML -1).
        let frag = format!(
            "Version:1.0\r\nStartHTML:-1\r\nEndHTML:-1\r\nStartFragment:{:010}\r\nEndFragment:{:010}\r\n<i>ok</i>",
            89, 98
        );
        assert_eq!(&frag[89..98], "<i>ok</i>");
        assert_eq!(cf_html_extract(frag.as_bytes()).unwrap(), b"<i>ok</i>");
        // Garbage and empty ranges.
        assert_eq!(cf_html_extract(b"not a header"), None);
        assert_eq!(cf_html_extract(b"StartHTML:50\r\nEndHTML:10\r\n"), None);
        assert_eq!(cf_html_extract(b"StartHTML:999\r\nEndHTML:1000\r\n"), None);
    }

    #[test]
    fn sync_json_is_base64_and_optional() {
        let f = Formats::new(Some(b"<b>x</b>".to_vec()), None);
        let json = serde_json::to_string(&f).unwrap();
        assert_eq!(json, r#"{"html":"PGI+eDwvYj4="}"#);
        assert_eq!(serde_json::from_str::<Formats>(&json).unwrap(), f);
        assert_eq!(serde_json::to_string(&Formats::default()).unwrap(), "{}");
        assert_eq!(
            serde_json::from_str::<Formats>("{}").unwrap(),
            Formats::default()
        );
        assert!(serde_json::from_str::<Formats>(r#"{"html":"!!"}"#).is_err());
    }
}
