//! macOS: NSPasteboard change count / marker types, NSWorkspace frontmost app, AX trust.

use std::ffi::c_void;
use std::ptr::NonNull;

use objc2::rc::autoreleasepool;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2_app_kit::{
    NSApplicationActivationOptions, NSBitmapImageFileType, NSBitmapImageRep, NSPasteboard,
    NSPasteboardItem, NSPasteboardTypeHTML, NSPasteboardTypePNG, NSPasteboardTypeRTF,
    NSPasteboardTypeString, NSPasteboardTypeTIFF, NSPasteboardWriting, NSRunningApplication,
    NSWorkspace,
};
use objc2_foundation::{
    NSArray, NSData, NSDictionary, NSDistributedNotificationCenter, NSNotification, NSNumber,
    NSString,
};

use zeroize::Zeroizing;

use super::markers::{classify_mac, Marker};
use super::{SessionCallback, Snapshot, Snapshotted};
use crate::formats::{Formats, MAX_FORMAT_BYTES};
use crate::images::{self, ClipImage};

pub fn change_count() -> Option<i64> {
    autoreleasepool(|_| Some(NSPasteboard::generalPasteboard().changeCount() as i64))
}

/// Reads only the type list (http://nspasteboard.org/ markers), never the content.
pub fn clipboard_marker() -> Marker {
    autoreleasepool(|_| {
        let Some(types) = NSPasteboard::generalPasteboard().types() else {
            return Marker::None;
        };
        let names: Vec<String> = types.iter().map(|t| t.to_string()).collect();
        classify_mac(names.iter().map(String::as_str))
    })
}

/// Type list only: PNG or TIFF data present.
pub fn has_image() -> bool {
    autoreleasepool(|_| {
        let Some(types) = NSPasteboard::generalPasteboard().types() else {
            return false;
        };
        // SAFETY: framework-provided constant names.
        let (png, tiff) = unsafe { (NSPasteboardTypePNG, NSPasteboardTypeTIFF) };
        types.iter().any(|t| &*t == png || &*t == tiff)
    })
}

/// `public.png` as-is when present (screenshots, browsers); otherwise TIFF,
/// converted to PNG by AppKit after checking its size (no TIFF decoder here).
pub fn read_image() -> Option<ClipImage> {
    autoreleasepool(|_| {
        let pb = NSPasteboard::generalPasteboard();
        // SAFETY: framework-provided constant names.
        let (png_type, tiff_type) = unsafe { (NSPasteboardTypePNG, NSPasteboardTypeTIFF) };
        if let Some(png) = pb.dataForType(png_type) {
            if png.length() as u64 > images::MAX_RGBA_BYTES {
                return Some(ClipImage::TooLarge);
            }
            return Some(ClipImage::Png(png.to_vec()));
        }
        let tiff = pb.dataForType(tiff_type)?;
        let rep = NSBitmapImageRep::imageRepWithData(&tiff)?;
        let (w, h) = (rep.pixelsWide(), rep.pixelsHigh());
        let fits = match (u32::try_from(w), u32::try_from(h)) {
            (Ok(w), Ok(h)) => images::within_limits(w, h),
            _ => false,
        };
        if !fits {
            return Some(ClipImage::TooLarge);
        }
        let props = NSDictionary::<NSString, AnyObject>::new();
        // SAFETY: an empty properties dictionary of the documented key type.
        let png =
            unsafe { rep.representationUsingType_properties(NSBitmapImageFileType::PNG, &props) }?;
        Some(ClipImage::Png(png.to_vec()))
    })
}

/// `public.html` / `public.rtf` next to the text, each when listed and
/// within the size limit (the length is checked before copying the data).
pub fn read_formats() -> Formats {
    autoreleasepool(|_| {
        let pb = NSPasteboard::generalPasteboard();
        let Some(types) = pb.types() else {
            return Formats::default();
        };
        let read = |t: &objc2_app_kit::NSPasteboardType| {
            if !types.iter().any(|x| &*x == t) {
                return None;
            }
            let data = pb.dataForType(t)?;
            (data.length() <= MAX_FORMAT_BYTES).then(|| data.to_vec())
        };
        // SAFETY: framework-provided constant names.
        let (html, rtf) = unsafe { (NSPasteboardTypeHTML, NSPasteboardTypeRTF) };
        Formats::new(read(html), read(rtf))
    })
}

/// One pasteboard item with the text, its HTML and its RTF (whichever exist),
/// written in one go.
pub fn write_rich(text: &str, formats: &Formats) -> Result<(), String> {
    autoreleasepool(|_| {
        // SAFETY: framework-provided constant names.
        let (string, html, rtf) = unsafe {
            (
                NSPasteboardTypeString,
                NSPasteboardTypeHTML,
                NSPasteboardTypeRTF,
            )
        };
        let item = NSPasteboardItem::new();
        if !item.setString_forType(&NSString::from_str(text), string) {
            return Err("テキストを書き込めません".to_string());
        }
        if let Some(h) = &formats.html {
            item.setData_forType(&NSData::with_bytes(h), html);
        }
        if let Some(r) = &formats.rtf {
            item.setData_forType(&NSData::with_bytes(r), rtf);
        }
        let pb = NSPasteboard::generalPasteboard();
        pb.clearContents();
        let writer: Retained<ProtocolObject<dyn NSPasteboardWriting>> =
            ProtocolObject::from_retained(item);
        if pb.writeObjects(&NSArray::from_retained_slice(&[writer])) {
            Ok(())
        } else {
            Err("テキストを書き込めません".to_string())
        }
    })
}

/// One pasteboard item with PNG and TIFF (older apps only read TIFF).
pub fn write_image(png: &[u8]) -> Result<(), String> {
    autoreleasepool(|_| {
        // SAFETY: framework-provided constant names.
        let (png_type, tiff_type) = unsafe { (NSPasteboardTypePNG, NSPasteboardTypeTIFF) };
        let data = NSData::with_bytes(png);
        let item = NSPasteboardItem::new();
        if !item.setData_forType(&data, png_type) {
            return Err("画像を書き込めません".to_string());
        }
        if let Some(tiff) =
            NSBitmapImageRep::imageRepWithData(&data).and_then(|r| r.TIFFRepresentation())
        {
            item.setData_forType(&tiff, tiff_type);
        }
        let pb = NSPasteboard::generalPasteboard();
        pb.clearContents();
        let writer: Retained<ProtocolObject<dyn NSPasteboardWriting>> =
            ProtocolObject::from_retained(item);
        if pb.writeObjects(&NSArray::from_retained_slice(&[writer])) {
            Ok(())
        } else {
            Err("画像を書き込めません".to_string())
        }
    })
}

/// Pasteboard type name (UTI or any custom string).
pub type FlavorId = String;

/// Copies every pasteboard item with every type and its data, so rich text,
/// file URLs, images and "do not record" markers all come back on restore.
/// Types whose data cannot be produced any more (e.g. the source app quit) are skipped.
pub fn snapshot(limit: usize) -> Result<Snapshotted, String> {
    autoreleasepool(|_| {
        let pb = NSPasteboard::generalPasteboard();
        let Some(items) = pb.pasteboardItems() else {
            return Ok(Snapshotted::Empty);
        };
        let mut out = Vec::new();
        let mut total = 0usize;
        for item in items.iter() {
            let mut flavors = Vec::new();
            for t in item.types().iter() {
                let Some(data) = item.dataForType(&t) else {
                    continue;
                };
                total = total.saturating_add(data.length());
                if total > limit {
                    return Ok(Snapshotted::TooLarge);
                }
                flavors.push((t.to_string(), Zeroizing::new(data.to_vec())));
            }
            if !flavors.is_empty() {
                out.push(flavors);
            }
        }
        Ok(if out.is_empty() {
            Snapshotted::Empty
        } else {
            Snapshotted::Taken(Snapshot { items: out })
        })
    })
}

/// Writes a snapshot back as the same items with the same types.
pub fn restore(s: &Snapshot) -> Result<(), String> {
    autoreleasepool(|_| {
        let writers: Vec<Retained<ProtocolObject<dyn NSPasteboardWriting>>> = s
            .items
            .iter()
            .map(|flavors| {
                let item = NSPasteboardItem::new();
                for (t, bytes) in flavors {
                    item.setData_forType(&NSData::with_bytes(bytes), &NSString::from_str(t));
                }
                ProtocolObject::from_retained(item)
            })
            .collect();
        let pb = NSPasteboard::generalPasteboard();
        pb.clearContents();
        if pb.writeObjects(&NSArray::from_retained_slice(&writers)) {
            Ok(())
        } else {
            Err("クリップボードを戻せません".to_string())
        }
    })
}

/// Writes `text` with `org.nspasteboard.ConcealedType`, so other clipboard
/// managers (and we ourselves) do not record it.
pub fn write_concealed(text: &str) -> Result<(), String> {
    use arboard::SetExtApple;
    let mut cb = arboard::Clipboard::new().map_err(|e| e.to_string())?;
    cb.set()
        .exclude_from_history()
        .text(text)
        .map_err(|e| e.to_string())
}

/// Observes sleep, display sleep, fast user switching and screen lock. Must be
/// called on the main thread; the observers live as long as the app.
pub fn watch_lock_and_sleep(on_event: SessionCallback) {
    use objc2_app_kit::{
        NSWorkspaceScreensDidSleepNotification, NSWorkspaceSessionDidResignActiveNotification,
        NSWorkspaceWillSleepNotification,
    };
    autoreleasepool(|_| {
        let cb = on_event.clone();
        let block = block2::RcBlock::new(move |_: NonNull<NSNotification>| cb());
        let workspace = NSWorkspace::sharedWorkspace().notificationCenter();
        // SAFETY: framework-provided constant names.
        let names = unsafe {
            [
                NSWorkspaceWillSleepNotification,
                NSWorkspaceScreensDidSleepNotification,
                NSWorkspaceSessionDidResignActiveNotification,
            ]
        };
        for name in names {
            // SAFETY: no object filter, default (posting) queue; the block only
            // touches Send + Sync state.
            let token = unsafe {
                workspace.addObserverForName_object_queue_usingBlock(Some(name), None, None, &block)
            };
            std::mem::forget(token);
        }
        let locked = NSString::from_str("com.apple.screenIsLocked");
        // SAFETY: as above.
        let token = unsafe {
            NSDistributedNotificationCenter::defaultCenter()
                .addObserverForName_object_queue_usingBlock(Some(&locked), None, None, &block)
        };
        std::mem::forget(token);
    })
}

/// The app a copy came from: the frontmost application when the change
/// counter moved (bundle identifier + localized name). Never ourselves.
pub fn source_app() -> Option<crate::apps::App> {
    autoreleasepool(|_| {
        let app = NSWorkspace::sharedWorkspace().frontmostApplication()?;
        if app.processIdentifier() as u32 == std::process::id() {
            return None;
        }
        let name = app
            .localizedName()
            .map(|n| n.to_string())
            .unwrap_or_default();
        let id = app
            .bundleIdentifier()
            .map(|b| b.to_string())
            .filter(|b| !b.is_empty())
            .unwrap_or_else(|| name.clone());
        (!id.is_empty()).then_some(crate::apps::App { id, name })
    })
}

/// Returns the pid of the frontmost application (unless it is us).
pub fn frontmost_app() -> Option<i64> {
    autoreleasepool(|_| {
        let app = NSWorkspace::sharedWorkspace().frontmostApplication()?;
        let pid = app.processIdentifier();
        (pid > 0 && pid as u32 != std::process::id()).then_some(i64::from(pid))
    })
}

pub fn restore_app(pid: i64) {
    autoreleasepool(|_| {
        let Ok(pid) = i32::try_from(pid) else { return };
        if let Some(app) = NSRunningApplication::runningApplicationWithProcessIdentifier(pid) {
            // `IgnoringOtherApps` is a no-op on macOS 14+, but still needed on 12/13.
            #[allow(deprecated)]
            let opts = NSApplicationActivationOptions::ActivateIgnoringOtherApps;
            app.activateWithOptions(opts);
        }
    })
}

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    // Boolean AXIsProcessTrustedWithOptions(CFDictionaryRef options);
    fn AXIsProcessTrustedWithOptions(options: *const c_void) -> u8;
}

/// Checks Accessibility (TCC) trust. With `prompt`, macOS shows its "grant access" dialog.
pub fn accessibility_trusted(prompt: bool) -> bool {
    autoreleasepool(|_| {
        // NSDictionary is toll-free bridged to CFDictionary.
        // kAXTrustedCheckOptionPrompt == CFSTR("AXTrustedCheckOptionPrompt").
        let key = NSString::from_str("AXTrustedCheckOptionPrompt");
        let value = NSNumber::new_bool(prompt);
        let dict: objc2::rc::Retained<NSDictionary<NSString, NSNumber>> =
            NSDictionary::from_slices(&[&*key], &[&*value]);
        let ptr: *const NSDictionary<NSString, NSNumber> = &*dict;
        // SAFETY: valid CFDictionaryRef for the duration of the call.
        unsafe { AXIsProcessTrustedWithOptions(ptr.cast()) != 0 }
    })
}

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGEventSourceCreate(state_id: i32) -> *mut c_void;
    fn CGEventCreateKeyboardEvent(source: *mut c_void, keycode: u16, key_down: bool)
        -> *mut c_void;
    fn CGEventSetFlags(event: *mut c_void, flags: u64);
    fn CGEventPost(tap: u32, event: *mut c_void);
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFRelease(cf: *const c_void);
}

/// Posts ⌘V as raw CGEvents, without the Accessibility pre-check that enigo
/// makes. Used when `AXIsProcessTrusted()` is false: on macOS 27.3+ a
/// permission scoped to chosen apps can still deliver the events, otherwise the
/// OS silently drops them (CGEventPost reports nothing either way).
/// The V key is the ANSI/JIS key code (layout-independent shortcuts match it on
/// QWERTY-family and "Dvorak – QWERTY ⌘" layouts).
pub fn post_paste_keystroke() -> Result<(), String> {
    const COMBINED_SESSION_STATE: i32 = 0;
    const HID_EVENT_TAP: u32 = 0;
    const KEY_COMMAND: u16 = 0x37;
    const KEY_V: u16 = 0x09;
    const FLAG_COMMAND: u64 = 0x0010_0000;

    // SAFETY: plain CoreGraphics calls; every created object is released once.
    unsafe {
        let source = CGEventSourceCreate(COMBINED_SESSION_STATE);
        let steps = [
            (KEY_COMMAND, true, FLAG_COMMAND),
            (KEY_V, true, FLAG_COMMAND),
            (KEY_V, false, FLAG_COMMAND),
            (KEY_COMMAND, false, 0),
        ];
        let mut result = Ok(());
        for (key, down, flags) in steps {
            let event = CGEventCreateKeyboardEvent(source, key, down);
            if event.is_null() {
                result = Err("could not create a key event".to_string());
                continue;
            }
            CGEventSetFlags(event, flags);
            CGEventPost(HID_EVENT_TAP, event);
            CFRelease(event);
        }
        if !source.is_null() {
            CFRelease(source);
        }
        result
    }
}
