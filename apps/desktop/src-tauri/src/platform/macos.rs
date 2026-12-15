//! macOS: NSPasteboard change count / marker types, NSWorkspace frontmost app, AX trust.

use std::ffi::c_void;
use std::ptr::NonNull;

use objc2::rc::autoreleasepool;
use objc2_app_kit::{
    NSApplicationActivationOptions, NSPasteboard, NSRunningApplication, NSWorkspace,
};
use objc2_foundation::{
    NSDictionary, NSDistributedNotificationCenter, NSNotification, NSNumber, NSString,
};

use super::markers::{classify_mac, Marker};
use super::SessionCallback;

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
