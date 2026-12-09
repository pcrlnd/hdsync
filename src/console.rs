//! The console: a short log when pitchcompare is started from a command line, and Ctrl+C to quit.
//!
//! On Windows the program is a console program, so a shell waits for it and
//! shows its log. Its manifest asks Windows 11 24H2 and later not to open a
//! console window when it is started from Explorer; on older versions the
//! console it got is released at once.

use eframe::egui;
use std::io::Write;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

static QUIT: AtomicBool = AtomicBool::new(false);
static CTX: OnceLock<egui::Context> = OnceLock::new();

/// Prints one line to the console, if there is one.
pub fn log(text: impl std::fmt::Display) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{text}");
    let _ = out.flush();
}

/// True once Ctrl+C was pressed in the console: the window should close (and save the settings).
pub fn quit_requested() -> bool {
    QUIT.load(Ordering::Relaxed)
}

/// Lets Ctrl+C close the window; called once the window exists.
pub fn set_context(ctx: &egui::Context) {
    let _ = CTX.set(ctx.clone());
}

#[cfg(windows)]
mod win {
    use super::{CTX, QUIT};
    use std::sync::atomic::Ordering;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetConsoleProcessList(list: *mut u32, count: u32) -> u32;
        fn FreeConsole() -> i32;
        fn SetConsoleCtrlHandler(handler: Option<unsafe extern "system" fn(u32) -> i32>, add: i32) -> i32;
    }

    unsafe extern "system" fn on_ctrl(_kind: u32) -> i32 {
        // The first Ctrl+C closes the window normally; a second one ends the program at once.
        if QUIT.swap(true, Ordering::Relaxed) {
            return 0;
        }
        match CTX.get() {
            Some(ctx) => {
                ctx.request_repaint();
                1
            }
            None => 0,
        }
    }

    pub fn init() {
        unsafe {
            let mut ids = [0u32; 4];
            // Only this process on the console: it was made for us (started from Explorer on Windows before 11 24H2).
            if GetConsoleProcessList(ids.as_mut_ptr(), ids.len() as u32) == 1 {
                FreeConsole();
            } else {
                SetConsoleCtrlHandler(Some(on_ctrl), 1);
            }
        }
    }
}

/// Call first thing in `main`.
pub fn init() {
    #[cfg(windows)]
    win::init();
}
