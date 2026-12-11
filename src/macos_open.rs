//! macOS "open documents": Finder (double click, Dock drop, `open file`) does not pass the file as an
//! argument but sends an 'odoc' Apple Event, which AppKit forwards to the application delegate's
//! `application:openURLs:`. winit 0.30's delegate (src/platform_impl/macos/app_state.rs) implements only
//! `applicationDidFinishLaunching:` and `applicationWillTerminate:`, so the method is added to `NSObject`
//! (winit's delegate class derives from it) before the event loop exists. The paths go into a queue that
//! the app drains on every frame.

use std::ffi::{CStr, c_char};
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

use objc2::ffi::class_addMethod;
use objc2::runtime::{AnyClass, AnyObject, Sel};
use objc2::{msg_send, sel};

static QUEUE: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
static CONTEXT: OnceLock<eframe::egui::Context> = OnceLock::new();

/// Adds `application:openURLs:` to NSObject. Call at the start of `main`, before the event loop is
/// created (the 'odoc' event of a cold start arrives during `finishLaunching`).
pub fn install() {
    let Some(class) = AnyClass::get("NSObject") else { return };
    type Imp = extern "C" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject);
    let imp: Imp = open_urls;
    // SAFETY: the signature matches the type encoding "v@:@@" (void, self, _cmd, NSApplication*, NSArray*).
    // class_addMethod fails harmlessly (returns NO) if NSObject already has the method.
    unsafe {
        let imp: unsafe extern "C" fn() = std::mem::transmute(imp);
        class_addMethod(
            class as *const AnyClass as *mut _,
            sel!(application:openURLs:).as_ptr() as *const _,
            Some(imp),
            c"v@:@@".as_ptr(),
        );
    }
}

/// Remembers the context so later events can wake the UI.
pub fn set_context(ctx: &eframe::egui::Context) {
    let _ = CONTEXT.set(ctx.clone());
    if !QUEUE.lock().map(|q| q.is_empty()).unwrap_or(true) {
        ctx.request_repaint();
    }
}

/// The paths opened since the last call.
pub fn take() -> Vec<PathBuf> {
    QUEUE.lock().map(|mut q| std::mem::take(&mut *q)).unwrap_or_default()
}

extern "C" fn open_urls(_this: *mut AnyObject, _cmd: Sel, _app: *mut AnyObject, urls: *mut AnyObject) {
    if urls.is_null() {
        return;
    }
    let mut paths = Vec::new();
    // SAFETY: `urls` is an NSArray of NSURL, valid for the duration of the call.
    unsafe {
        let urls = &*urls;
        let count: usize = msg_send![urls, count];
        for i in 0..count {
            let url: *mut AnyObject = msg_send![urls, objectAtIndex: i];
            if url.is_null() {
                continue;
            }
            let path: *mut AnyObject = msg_send![&*url, path]; // nil for non-file URLs
            if path.is_null() {
                continue;
            }
            let utf8: *const c_char = msg_send![&*path, UTF8String];
            if !utf8.is_null() {
                paths.push(PathBuf::from(CStr::from_ptr(utf8).to_string_lossy().into_owned()));
            }
        }
    }
    if paths.is_empty() {
        return;
    }
    if let Ok(mut q) = QUEUE.lock() {
        q.extend(paths);
    }
    if let Some(ctx) = CONTEXT.get() {
        ctx.request_repaint();
    }
}
