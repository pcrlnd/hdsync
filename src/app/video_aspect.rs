//! The video window keeps the shape of the video when it is resized.
//!
//! Windows: the window is subclassed and the rectangle of `WM_SIZING` is corrected for every edge and corner,
//! with the frame (the window minus the client area) taken into account. macOS: `setContentAspectRatio` of the
//! NSWindow. Elsewhere, and where those are not available: when the size stops changing (150 ms) it is corrected
//! once with `ViewportCommand::InnerSize`; if the system refuses, that is accepted (never tried again for the same
//! size, so there is no resize loop).

use crate::ffmpeg::VideoInfo;
use eframe::egui::{self, Vec2, ViewportCommand};
use std::time::{Duration, Instant};

/// Width and height the window never gets smaller than, in points.
pub const MIN_SIZE: Vec2 = Vec2::new(160.0, 90.0);
/// The size must not change for this long before it is corrected.
const SETTLE: Duration = Duration::from_millis(150);
/// Room kept free on the screen around the window (title bar, taskbar), in the unit of the sizes.
const SCREEN_MARGIN: f32 = 120.0;

/// Display aspect ratio of the picture (width / height).
pub fn display_aspect(info: &VideoInfo) -> f32 {
    (info.width as f64 * info.sar.0 as f64 / (info.height as f64 * info.sar.1 as f64)) as f32
}

/// Whether `size` has the shape `aspect` (within a couple of pixels).
fn has_shape(size: Vec2, aspect: f32) -> bool {
    (size.x - size.y * aspect).abs() <= (0.005 * size.x).max(2.0)
}

/// `size` brought to the shape `aspect`, keeping the width (`keep_width`) or the height, not smaller than `min`
/// and, where the screen is known, not larger than it (the shape wins over the kept side).
pub fn fit_shape(size: Vec2, aspect: f32, keep_width: bool, min: Vec2, screen: Option<Vec2>) -> Vec2 {
    let (mut w, mut h) = if keep_width { (size.x, size.x / aspect) } else { (size.y * aspect, size.y) };
    if let Some(s) = screen.filter(|s| s.x > 0.0 && s.y > 0.0) {
        let (max_w, max_h) = ((s.x - 20.0).max(min.x), (s.y - SCREEN_MARGIN).max(min.y));
        if h > max_h {
            (w, h) = (max_h * aspect, max_h);
        }
        if w > max_w {
            (w, h) = (max_w, max_w / aspect);
        }
    }
    if w < min.x {
        (w, h) = (min.x, min.x / aspect);
    }
    if h < min.y {
        (w, h) = (min.y * aspect, min.y);
    }
    Vec2::new(w.round(), h.round())
}

/// The size a window of the saved size gets when it opens: the width is kept, the height follows the video, and
/// the window stays on the screen.
pub fn fit_size(saved: Vec2, aspect: f32, screen: Option<Vec2>, min: Vec2) -> Vec2 {
    if !(aspect.is_finite() && aspect > 0.0) {
        return saved;
    }
    fit_shape(saved, aspect, true, min, screen)
}

// ------------------------------------------------------------------------------------------------ WM_SIZING

#[cfg(any(windows, test))]
pub const WMSZ_LEFT: u32 = 1;
#[cfg(any(windows, test))]
pub const WMSZ_RIGHT: u32 = 2;
#[cfg(any(windows, test))]
pub const WMSZ_TOP: u32 = 3;
#[cfg(any(windows, test))]
pub const WMSZ_TOPLEFT: u32 = 4;
#[cfg(any(windows, test))]
pub const WMSZ_TOPRIGHT: u32 = 5;
#[cfg(any(windows, test))]
pub const WMSZ_BOTTOM: u32 = 6;
#[cfg(any(windows, test))]
pub const WMSZ_BOTTOMLEFT: u32 = 7;
#[cfg(any(windows, test))]
pub const WMSZ_BOTTOMRIGHT: u32 = 8;

/// The window rectangle `[left, top, right, bottom]` of a `WM_SIZING` message for the edge `edge`, corrected so
/// that the client area (the window minus `frame` = (width, height) of the frame) has the shape `aspect` and is
/// not smaller than `min_client`. The side opposite to the dragged edge or corner stays where it is; dragging a
/// side (left, right) changes the height at the bottom, dragging top or bottom changes the width at the right.
/// Corners follow the larger of the two wishes, so the window never gets smaller than the mouse says.
#[cfg(any(windows, test))]
pub fn sizing_rect(rect: [i32; 4], edge: u32, aspect: f64, frame: (i32, i32), min_client: (i32, i32)) -> [i32; 4] {
    let [l, t, r, b] = rect;
    if !(aspect.is_finite() && aspect > 0.0) {
        return rect;
    }
    let mut w = ((r - l) - frame.0).max(1) as f64;
    let mut h = ((b - t) - frame.1).max(1) as f64;
    match edge {
        WMSZ_LEFT | WMSZ_RIGHT => h = w / aspect,
        WMSZ_TOP | WMSZ_BOTTOM => w = h * aspect,
        _ => {
            if w / aspect > h {
                h = w / aspect;
            } else {
                w = h * aspect;
            }
        }
    }
    let (min_w, min_h) = (min_client.0.max(1) as f64, min_client.1.max(1) as f64);
    if w < min_w {
        (w, h) = (min_w, min_w / aspect);
    }
    if h < min_h {
        (w, h) = (min_h * aspect, min_h);
    }
    let ow = w.round() as i32 + frame.0;
    let oh = h.round() as i32 + frame.1;
    match edge {
        WMSZ_LEFT => [r - ow, t, r, t + oh],
        WMSZ_RIGHT => [l, t, l + ow, t + oh],
        WMSZ_TOP => [l, b - oh, l + ow, b],
        WMSZ_BOTTOM => [l, t, l + ow, t + oh],
        WMSZ_TOPLEFT => [r - ow, b - oh, r, b],
        WMSZ_TOPRIGHT => [l, b - oh, l + ow, b],
        WMSZ_BOTTOMLEFT => [r - ow, t, r, t + oh],
        WMSZ_BOTTOMRIGHT => [l, t, l + ow, t + oh],
        _ => rect,
    }
}

// ------------------------------------------------------------------------------------------------ the fallback

/// Corrects a window size once when it stops changing; remembers the sizes it tried to leave.
pub struct SizeFix {
    /// The size seen last, and when it was first seen.
    last: Vec2,
    since: Instant,
    /// The size the window had when it was last in shape (or at the start): which side was dragged is told by
    /// the change from there.
    anchor: Vec2,
    /// Sizes a correction was asked from (the system may have refused).
    tried: Vec<Vec2>,
}

impl SizeFix {
    pub fn new(now: Instant) -> Self {
        Self { last: Vec2::ZERO, since: now, anchor: Vec2::ZERO, tried: Vec::new() }
    }

    /// Looks at the window size. `Some(size)`: set that size now. The second value: look again after this long.
    pub fn step(&mut self, now: Instant, size: Vec2, aspect: f32, min: Vec2, screen: Option<Vec2>) -> (Option<Vec2>, Option<Duration>) {
        let moved = (size - self.last).abs().max_elem() > 0.5;
        if moved {
            if self.anchor == Vec2::ZERO {
                self.anchor = size;
            }
            self.last = size;
            self.since = now;
            return (None, Some(SETTLE));
        }
        let waited = now.saturating_duration_since(self.since);
        if waited < SETTLE {
            return (None, Some(SETTLE - waited));
        }
        if has_shape(size, aspect) {
            self.anchor = size;
            return (None, None);
        }
        if self.tried.iter().any(|t| (*t - size).abs().max_elem() <= 0.5) {
            // Asked before and the system kept this size: accepted.
            return (None, None);
        }
        let a = if self.anchor == Vec2::ZERO { size } else { self.anchor };
        let (dw, dh) = ((size.x - a.x).abs() / a.x.max(1.0), (size.y - a.y).abs() / a.y.max(1.0));
        let target = fit_shape(size, aspect, dw >= dh, min, screen);
        if self.tried.len() >= 8 {
            self.tried.remove(0);
        }
        self.tried.push(size);
        if (target - size).abs().max_elem() <= 0.5 {
            return (None, None);
        }
        (Some(target), None)
    }
}

// ------------------------------------------------------------------------------------------------ the platforms

/// What the app holds: whether the system keeps the shape, and the fallback.
pub struct Aspect {
    native: bool,
    fix: SizeFix,
}

impl Aspect {
    pub fn new() -> Self {
        Self { native: false, fix: SizeFix::new(Instant::now()) }
    }

    /// There is no video window now (closed, or never opened): the next one gets its shape applied afresh.
    /// Cheap enough to be called every frame.
    pub fn closed(&mut self) {
        platform::forget();
        self.native = false;
        self.fix = SizeFix::new(Instant::now());
    }

    /// Called every frame of the video window's pass with the shape of the video (`None`: no video yet).
    pub fn update(&mut self, ctx: &egui::Context, aspect: Option<f32>) {
        let Some(aspect) = aspect.filter(|a| a.is_finite() && *a > 0.0) else { return };
        let ppp = ctx.pixels_per_point();
        let min_px = ((MIN_SIZE.x * ppp).round() as i32, (MIN_SIZE.y * ppp).round() as i32);
        self.native = platform::set(aspect as f64, min_px);
        if self.native {
            return;
        }
        let (inner, full, max, min) = ctx.input(|i| {
            let v = i.viewport();
            (v.inner_rect, v.fullscreen.unwrap_or(false), v.maximized.unwrap_or(false), v.minimized.unwrap_or(false))
        });
        let Some(inner) = inner else { return };
        if full || max || min {
            // Not corrected; what is seen then is not the size the user chose.
            self.fix = SizeFix::new(Instant::now());
            return;
        }
        let screen = ctx.input(|i| i.viewport().monitor_size);
        let (target, again) = self.fix.step(Instant::now(), inner.size(), aspect, MIN_SIZE, screen);
        if let Some(t) = target {
            ctx.send_viewport_cmd(ViewportCommand::InnerSize(t));
        }
        if let Some(d) = again {
            ctx.request_repaint_after(d + Duration::from_millis(10));
        }
    }
}

impl Default for Aspect {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(windows)]
mod platform {
    use super::sizing_rect;
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicI32, AtomicU64, AtomicUsize, Ordering};

    type Hwnd = *mut c_void;

    #[repr(C)]
    #[derive(Default, Clone, Copy)]
    struct Rect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }

    type SubclassProc = unsafe extern "system" fn(Hwnd, u32, usize, isize, usize, usize) -> isize;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn EnumThreadWindows(thread: u32, callback: unsafe extern "system" fn(Hwnd, isize) -> i32, lparam: isize) -> i32;
        fn GetWindowTextW(hwnd: Hwnd, text: *mut u16, max: i32) -> i32;
        fn GetWindowRect(hwnd: Hwnd, rect: *mut Rect) -> i32;
        fn GetClientRect(hwnd: Hwnd, rect: *mut Rect) -> i32;
        fn IsZoomed(hwnd: Hwnd) -> i32;
        fn IsWindow(hwnd: Hwnd) -> i32;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentThreadId() -> u32;
    }

    #[link(name = "comctl32")]
    unsafe extern "system" {
        fn SetWindowSubclass(hwnd: Hwnd, proc_: SubclassProc, id: usize, data: usize) -> i32;
        fn RemoveWindowSubclass(hwnd: Hwnd, proc_: SubclassProc, id: usize) -> i32;
        fn DefSubclassProc(hwnd: Hwnd, msg: u32, wparam: usize, lparam: isize) -> isize;
    }

    const WM_SIZING: u32 = 0x0214;
    const WM_NCDESTROY: u32 = 0x0082;
    const SUBCLASS_ID: usize = 0x6864_7376;
    const TITLE: &str = "hdsync - video";

    /// The shape wanted (f64 bits; 0: none) and the smallest client size in pixels, read by the window procedure.
    static ASPECT: AtomicU64 = AtomicU64::new(0);
    static MIN_W: AtomicI32 = AtomicI32::new(160);
    static MIN_H: AtomicI32 = AtomicI32::new(90);
    /// The subclassed window (0: none).
    static INSTALLED: AtomicUsize = AtomicUsize::new(0);

    unsafe extern "system" fn proc_(hwnd: Hwnd, msg: u32, wparam: usize, lparam: isize, id: usize, _data: usize) -> isize {
        // SAFETY: called by the system with the window's own message; `lparam` of WM_SIZING points to its RECT.
        unsafe {
            match msg {
                WM_SIZING if lparam != 0 && IsZoomed(hwnd) == 0 => {
                    let aspect = f64::from_bits(ASPECT.load(Ordering::Relaxed));
                    if aspect.is_finite() && aspect > 0.0 {
                        let rect = &mut *(lparam as *mut Rect);
                        let (mut win, mut client) = (Rect::default(), Rect::default());
                        if GetWindowRect(hwnd, &mut win) != 0 && GetClientRect(hwnd, &mut client) != 0 {
                            let frame = ((win.right - win.left) - (client.right - client.left), (win.bottom - win.top) - (client.bottom - client.top));
                            let min = (MIN_W.load(Ordering::Relaxed), MIN_H.load(Ordering::Relaxed));
                            let [l, t, r, b] = sizing_rect([rect.left, rect.top, rect.right, rect.bottom], wparam as u32, aspect, frame, min);
                            *rect = Rect { left: l, top: t, right: r, bottom: b };
                            return 1;
                        }
                    }
                    DefSubclassProc(hwnd, msg, wparam, lparam)
                }
                WM_NCDESTROY => {
                    RemoveWindowSubclass(hwnd, proc_, id);
                    if INSTALLED.load(Ordering::Relaxed) == hwnd as usize {
                        INSTALLED.store(0, Ordering::Relaxed);
                    }
                    DefSubclassProc(hwnd, msg, wparam, lparam)
                }
                _ => DefSubclassProc(hwnd, msg, wparam, lparam),
            }
        }
    }

    unsafe extern "system" fn find_cb(hwnd: Hwnd, lparam: isize) -> i32 {
        let mut buf = [0u16; 64];
        // SAFETY: `buf` is large enough for the length passed; `lparam` is the address of a `Hwnd` of our caller.
        unsafe {
            let n = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
            if n > 0 && String::from_utf16_lossy(&buf[..n as usize]) == TITLE {
                *(lparam as *mut Hwnd) = hwnd;
                return 0;
            }
        }
        1
    }

    /// The video window among the windows of this thread (eframe gives no handle for a child viewport).
    fn find() -> Option<Hwnd> {
        let mut found: Hwnd = std::ptr::null_mut();
        // SAFETY: the callback only writes the window found into `found`, which outlives the call.
        unsafe {
            EnumThreadWindows(GetCurrentThreadId(), find_cb, &mut found as *mut Hwnd as isize);
        }
        (!found.is_null()).then_some(found)
    }

    /// Nothing to forget: a new window is found by `IsWindow` and `WM_NCDESTROY` of the subclass.
    pub fn forget() {}

    /// Makes the window keep the shape `aspect`. False while the window is not found or cannot be subclassed.
    pub fn set(aspect: f64, min_px: (i32, i32)) -> bool {
        ASPECT.store(aspect.to_bits(), Ordering::Relaxed);
        MIN_W.store(min_px.0, Ordering::Relaxed);
        MIN_H.store(min_px.1, Ordering::Relaxed);
        let have = INSTALLED.load(Ordering::Relaxed);
        // SAFETY: IsWindow accepts any handle value.
        if have != 0 && unsafe { IsWindow(have as Hwnd) } != 0 {
            return true;
        }
        INSTALLED.store(0, Ordering::Relaxed);
        let Some(hwnd) = find() else { return false };
        // SAFETY: `hwnd` is a window of this thread (SetWindowSubclass needs the creating thread); the procedure
        // removes itself on WM_NCDESTROY.
        let ok = unsafe { SetWindowSubclass(hwnd, proc_, SUBCLASS_ID, 0) } != 0;
        if ok {
            INSTALLED.store(hwnd as usize, Ordering::Relaxed);
        }
        ok
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use objc2::encode::{Encode, Encoding};
    use objc2::msg_send;
    use objc2::runtime::{AnyClass, AnyObject};
    use std::ffi::{CStr, c_char};
    use std::sync::Mutex;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct NsSize {
        width: f64,
        height: f64,
    }

    // SAFETY: NSSize is two doubles, as CGSize.
    unsafe impl Encode for NsSize {
        const ENCODING: Encoding = Encoding::Struct("CGSize", &[Encoding::Double, Encoding::Double]);
    }

    /// The shape set last, so the window is looked up only when it changes (or was not found).
    static APPLIED: Mutex<Option<u64>> = Mutex::new(None);

    /// The window is gone: the next one gets `setContentAspectRatio:` again.
    pub fn forget() {
        if let Ok(mut a) = APPLIED.lock() {
            *a = None;
        }
    }

    /// `setContentAspectRatio:` of the window titled "hdsync - video" (found among the application's windows).
    pub fn set(aspect: f64, _min_px: (i32, i32)) -> bool {
        if APPLIED.lock().is_ok_and(|a| *a == Some(aspect.to_bits())) {
            return true;
        }
        // SAFETY: plain Objective-C messages to AppKit objects on the main thread; every pointer is checked for nil
        // before it is used, and the array is not kept.
        let done = unsafe {
            let Some(class) = AnyClass::get("NSApplication") else { return false };
            let app: *mut AnyObject = msg_send![class, sharedApplication];
            if app.is_null() {
                return false;
            }
            let windows: *mut AnyObject = msg_send![&*app, windows];
            if windows.is_null() {
                return false;
            }
            let count: usize = msg_send![&*windows, count];
            let mut done = false;
            for i in 0..count {
                let w: *mut AnyObject = msg_send![&*windows, objectAtIndex: i];
                if w.is_null() {
                    continue;
                }
                let title: *mut AnyObject = msg_send![&*w, title];
                if title.is_null() {
                    continue;
                }
                let utf8: *const c_char = msg_send![&*title, UTF8String];
                if utf8.is_null() || CStr::from_ptr(utf8).to_bytes() != b"hdsync - video" {
                    continue;
                }
                let size = NsSize { width: aspect * 1000.0, height: 1000.0 };
                let _: () = msg_send![&*w, setContentAspectRatio: size];
                done = true;
            }
            done
        };
        if done {
            if let Ok(mut a) = APPLIED.lock() {
                *a = Some(aspect.to_bits());
            }
        }
        done
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
mod platform {
    pub fn forget() {}

    /// No native way here: the fallback corrects the size.
    pub fn set(_aspect: f64, _min_px: (i32, i32)) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Client size of a rectangle with this frame.
    fn client(r: [i32; 4], frame: (i32, i32)) -> (i32, i32) {
        (r[2] - r[0] - frame.0, r[3] - r[1] - frame.1)
    }

    const FRAME: (i32, i32) = (16, 39);
    const MIN: (i32, i32) = (160, 90);

    #[test]
    fn every_edge_and_corner_keeps_the_shape_and_the_opposite_side() {
        let a = 16.0 / 9.0;
        // Mouse dragged: 1000 x 700 client, window at (100, 100).
        let rect = [100, 100, 100 + 1000 + FRAME.0, 100 + 700 + FRAME.1];
        for edge in [WMSZ_LEFT, WMSZ_RIGHT, WMSZ_TOP, WMSZ_BOTTOM, WMSZ_TOPLEFT, WMSZ_TOPRIGHT, WMSZ_BOTTOMLEFT, WMSZ_BOTTOMRIGHT] {
            let out = sizing_rect(rect, edge, a, FRAME, MIN);
            let (w, h) = client(out, FRAME);
            assert!((w as f64 / h as f64 - a).abs() < 0.01, "edge {edge}: {w}x{h}");
            // The side opposite to the dragged one does not move.
            match edge {
                WMSZ_LEFT => assert_eq!((out[2], out[1]), (rect[2], rect[1])),
                WMSZ_RIGHT => assert_eq!((out[0], out[1]), (rect[0], rect[1])),
                WMSZ_TOP => assert_eq!((out[0], out[3]), (rect[0], rect[3])),
                WMSZ_BOTTOM => assert_eq!((out[0], out[1]), (rect[0], rect[1])),
                WMSZ_TOPLEFT => assert_eq!((out[2], out[3]), (rect[2], rect[3])),
                WMSZ_TOPRIGHT => assert_eq!((out[0], out[3]), (rect[0], rect[3])),
                WMSZ_BOTTOMLEFT => assert_eq!((out[2], out[1]), (rect[2], rect[1])),
                _ => assert_eq!((out[0], out[1]), (rect[0], rect[1])),
            }
        }
        // Dragging the right edge: the width is the mouse's, the height follows.
        let out = sizing_rect(rect, WMSZ_RIGHT, a, FRAME, MIN);
        assert_eq!(client(out, FRAME), (1000, 563));
        // Dragging the bottom edge: the height is the mouse's, the width follows.
        let out = sizing_rect(rect, WMSZ_BOTTOM, a, FRAME, MIN);
        assert_eq!(client(out, FRAME), (1244, 700));
        // A corner takes the larger wish: 1000 wide wants 563, the mouse says 700: height wins.
        let out = sizing_rect(rect, WMSZ_BOTTOMRIGHT, a, FRAME, MIN);
        assert_eq!(client(out, FRAME), (1244, 700));
        let wide = [100, 100, 100 + 1400 + FRAME.0, 100 + 300 + FRAME.1];
        let out = sizing_rect(wide, WMSZ_BOTTOMRIGHT, a, FRAME, MIN);
        assert_eq!(client(out, FRAME), (1400, 788));
    }

    #[test]
    fn the_minimum_size_is_kept_in_shape() {
        let a = 4.0 / 3.0;
        // Dragged far too small.
        let rect = [0, 0, 50 + FRAME.0, 20 + FRAME.1];
        for edge in [WMSZ_LEFT, WMSZ_RIGHT, WMSZ_TOP, WMSZ_BOTTOM, WMSZ_TOPLEFT, WMSZ_TOPRIGHT, WMSZ_BOTTOMLEFT, WMSZ_BOTTOMRIGHT] {
            let out = sizing_rect(rect, edge, a, FRAME, MIN);
            let (w, h) = client(out, FRAME);
            assert!(w >= MIN.0 && h >= MIN.1, "edge {edge}: {w}x{h}");
            assert!((w as f64 / h as f64 - a).abs() < 0.02, "edge {edge}: {w}x{h}");
        }
        // A bad shape changes nothing.
        assert_eq!(sizing_rect(rect, WMSZ_LEFT, 0.0, FRAME, MIN), rect);
        assert_eq!(sizing_rect(rect, WMSZ_LEFT, f64::NAN, FRAME, MIN), rect);
        // No frame at all (borderless) works too.
        let out = sizing_rect([0, 0, 800, 500], WMSZ_RIGHT, 2.0, (0, 0), (1, 1));
        assert_eq!(out, [0, 0, 800, 400]);
    }

    #[test]
    fn saved_sizes_are_fitted_to_the_video() {
        let min = MIN_SIZE;
        // Same width, new height.
        assert_eq!(fit_size(Vec2::new(640.0, 360.0), 4.0 / 3.0, None, min), Vec2::new(640.0, 480.0));
        assert_eq!(fit_size(Vec2::new(640.0, 360.0), 16.0 / 9.0, None, min), Vec2::new(640.0, 360.0));
        // Too tall for the screen: height limited, width follows.
        let s = fit_size(Vec2::new(1200.0, 900.0), 1.0, Some(Vec2::new(1920.0, 1080.0)), min);
        assert_eq!(s, Vec2::new(960.0, 960.0));
        // A portrait video in a wide saved size stays on the screen.
        let s = fit_size(Vec2::new(1600.0, 900.0), 9.0 / 16.0, Some(Vec2::new(1920.0, 1080.0)), min);
        assert!(s.y <= 960.0 && (s.x / s.y - 9.0 / 16.0).abs() < 0.01);
        // Never below the minimum; a bad shape leaves the saved size.
        let s = fit_size(Vec2::new(100.0, 50.0), 16.0 / 9.0, None, min);
        assert!(s.x >= 160.0 && s.y >= 90.0);
        assert_eq!(fit_size(Vec2::new(640.0, 360.0), 0.0, None, min), Vec2::new(640.0, 360.0));
        assert!((display_aspect(&anamorphic()) - 4.0 / 3.0).abs() < 0.01);
    }

    fn anamorphic() -> VideoInfo {
        VideoInfo {
            stream_index: 0,
            codec: String::new(),
            width: 720,
            height: 576,
            sar: (16, 15),
            fps: (25, 1),
            start: 0.0,
            container_start: 0.0,
            audio_start: 0.0,
            transfer: String::new(),
            primaries: String::new(),
            matrix: String::new(),
            high_bit_depth: false,
            duration: None,
        }
    }

    #[test]
    fn a_wrong_size_is_corrected_once_and_never_in_a_loop() {
        let t0 = Instant::now();
        let ms = |n: u64| t0 + Duration::from_millis(n);
        let a = 16.0 / 9.0;
        let mut f = SizeFix::new(t0);
        let right = Vec2::new(640.0, 360.0);
        // In shape: nothing, however long.
        assert_eq!(f.step(ms(0), right, a, MIN_SIZE, None).0, None);
        assert_eq!(f.step(ms(500), right, a, MIN_SIZE, None).0, None);
        // The user drags the width: while it changes, nothing; 150 ms after it stopped, one correction.
        assert_eq!(f.step(ms(600), Vec2::new(700.0, 360.0), a, MIN_SIZE, None).0, None);
        assert_eq!(f.step(ms(650), Vec2::new(800.0, 360.0), a, MIN_SIZE, None).0, None);
        assert_eq!(f.step(ms(700), Vec2::new(800.0, 360.0), a, MIN_SIZE, None).0, None);
        // The width changed most: the width is kept.
        let fixed = f.step(ms(820), Vec2::new(800.0, 360.0), a, MIN_SIZE, None).0;
        assert_eq!(fixed, Some(Vec2::new(800.0, 450.0)));
        // The system refuses and the size stays: not tried again, however often it is looked at.
        for k in 0..20 {
            assert_eq!(f.step(ms(830 + k * 100), Vec2::new(800.0, 360.0), a, MIN_SIZE, None).0, None);
        }
        // The system accepted another one: the window is in shape, nothing more.
        let mut g = SizeFix::new(t0);
        g.step(ms(0), right, a, MIN_SIZE, None);
        g.step(ms(10), Vec2::new(640.0, 500.0), a, MIN_SIZE, None);
        // The height changed most: the height is kept.
        assert_eq!(g.step(ms(200), Vec2::new(640.0, 500.0), a, MIN_SIZE, None).0, Some(Vec2::new(889.0, 500.0)));
        g.step(ms(210), Vec2::new(889.0, 500.0), a, MIN_SIZE, None);
        assert_eq!(g.step(ms(400), Vec2::new(889.0, 500.0), a, MIN_SIZE, None).0, None);
        // A system that moves the size to another wrong size each time is followed only through new sizes, a few times.
        let mut h = SizeFix::new(t0);
        h.step(ms(0), right, a, MIN_SIZE, None);
        let mut corrections = 0;
        let mut size = Vec2::new(800.0, 400.0);
        for k in 0..50u64 {
            if h.step(ms(1000 + k * 200), size, a, MIN_SIZE, None).0.is_some() {
                corrections += 1;
                // The system answers with the same wrong size.
                size = Vec2::new(800.0, 400.0);
            }
        }
        assert_eq!(corrections, 1);
    }

    #[test]
    fn the_fallback_keeps_the_screen_and_the_minimum() {
        let a = 16.0 / 9.0;
        let t = fit_shape(Vec2::new(300.0, 2000.0), a, false, MIN_SIZE, Some(Vec2::new(1920.0, 1080.0)));
        assert!(t.x <= 1900.0 && t.y <= 960.0);
        let t = fit_shape(Vec2::new(10.0, 10.0), a, true, MIN_SIZE, None);
        assert!(t.x >= 160.0 && t.y >= 90.0);
    }
}
