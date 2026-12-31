//! The console: a short log when hdsync is started from a command line, and Ctrl+C to quit.
//!
//! On Windows the program is a console program, so a shell waits for it and
//! shows its log. Its manifest asks Windows 11 24H2 and later not to open a
//! console window when it is started from Explorer; on older versions the
//! console it got is released at once.

use eframe::egui;
use std::io::Write;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

/// A Ctrl+C that the window has not acted on yet.
static QUIT: AtomicBool = AtomicBool::new(false);
/// Ctrl+C was pressed: the next one ends the program at once.
static PRESSED: AtomicBool = AtomicBool::new(false);
static CTX: OnceLock<egui::Context> = OnceLock::new();

/// Prints one line to the console, if there is one.
pub fn log(text: impl std::fmt::Display) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{text}");
    let _ = out.flush();
}

/// True once for each Ctrl+C in the console: the window should close (and save the settings).
pub fn quit_requested() -> bool {
    QUIT.swap(false, Ordering::Relaxed)
}

/// The user kept the window open: the next Ctrl+C asks again.
pub fn rearm() {
    PRESSED.store(false, Ordering::Relaxed);
}

/// Lets Ctrl+C close the window; called once the window exists.
pub fn set_context(ctx: &egui::Context) {
    let _ = CTX.set(ctx.clone());
    // A signal handler may only set the flags, so a thread wakes the window.
    #[cfg(unix)]
    {
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            loop {
                if QUIT.load(Ordering::Relaxed) {
                    ctx.request_repaint();
                }
                std::thread::sleep(std::time::Duration::from_millis(200));
            }
        });
    }
}

#[cfg(unix)]
extern "C" fn on_sigint(_signal: libc::c_int) {
    // Only async-signal-safe calls here.
    if PRESSED.swap(true, Ordering::Relaxed) {
        unsafe { libc::_exit(130) }
    }
    QUIT.store(true, Ordering::Relaxed);
}

#[cfg(windows)]
mod win {
    use super::{CTX, PRESSED, QUIT};
    use std::sync::atomic::Ordering;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetConsoleProcessList(list: *mut u32, count: u32) -> u32;
        fn FreeConsole() -> i32;
        fn SetConsoleCtrlHandler(handler: Option<unsafe extern "system" fn(u32) -> i32>, add: i32) -> i32;
        fn GetStdHandle(n: u32) -> *mut core::ffi::c_void;
        fn GetConsoleMode(h: *mut core::ffi::c_void, mode: *mut u32) -> i32;
        fn SetConsoleMode(h: *mut core::ffi::c_void, mode: u32) -> i32;
        fn GetCurrentProcessId() -> u32;
        fn CreateToolhelp32Snapshot(flags: u32, pid: u32) -> *mut core::ffi::c_void;
        fn Process32FirstW(snap: *mut core::ffi::c_void, entry: *mut ProcessEntry32W) -> i32;
        fn Process32NextW(snap: *mut core::ffi::c_void, entry: *mut ProcessEntry32W) -> i32;
        fn CloseHandle(h: *mut core::ffi::c_void) -> i32;
    }

    #[repr(C)]
    struct ProcessEntry32W {
        size: u32,
        usage: u32,
        process_id: u32,
        default_heap_id: usize,
        module_id: u32,
        threads: u32,
        parent_process_id: u32,
        pri_class_base: i32,
        flags: u32,
        exe_file: [u16; 260],
    }

    /// True if the parent process is `wsl.exe` (started from a WSL terminal).
    fn parent_is_wsl() -> bool {
        const TH32CS_SNAPPROCESS: u32 = 0x2;
        unsafe {
            let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snap.is_null() || snap == -1isize as *mut core::ffi::c_void {
                return false;
            }
            let mut entry: ProcessEntry32W = core::mem::zeroed();
            entry.size = size_of::<ProcessEntry32W>() as u32;
            // (pid, parent pid, exe name)
            let mut all: Vec<(u32, u32, String)> = Vec::new();
            let mut ok = Process32FirstW(snap, &mut entry) != 0;
            while ok {
                let len = entry.exe_file.iter().position(|&c| c == 0).unwrap_or(entry.exe_file.len());
                all.push((entry.process_id, entry.parent_process_id, String::from_utf16_lossy(&entry.exe_file[..len])));
                ok = Process32NextW(snap, &mut entry) != 0;
            }
            CloseHandle(snap);
            let me = GetCurrentProcessId();
            let Some(parent) = all.iter().find(|p| p.0 == me).map(|p| p.1) else {
                return false;
            };
            all.iter().any(|p| p.0 == parent && p.2.eq_ignore_ascii_case("wsl.exe"))
        }
    }

    unsafe extern "system" fn on_ctrl(_kind: u32) -> i32 {
        // The first Ctrl+C closes the window normally; a second one ends the program at once.
        if PRESSED.swap(true, Ordering::Relaxed) {
            return 0;
        }
        QUIT.store(true, Ordering::Relaxed);
        match CTX.get() {
            Some(ctx) => {
                ctx.request_repaint();
                1
            }
            None => 0,
        }
    }

    /// Switches virtual terminal processing on for stdout.
    pub fn enable_vt() -> bool {
        const ENABLE_VIRTUAL_TERMINAL_PROCESSING: u32 = 0x0004;
        unsafe {
            let h = GetStdHandle(-11i32 as u32); // STD_OUTPUT_HANDLE
            if h.is_null() || h == -1isize as *mut core::ffi::c_void {
                return false;
            }
            let mut mode = 0u32;
            if GetConsoleMode(h, &mut mode) == 0 {
                return false;
            }
            if mode & ENABLE_VIRTUAL_TERMINAL_PROCESSING != 0 {
                return true;
            }
            SetConsoleMode(h, mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING) != 0
        }
    }

    pub fn init() {
        unsafe {
            let mut ids = [0u32; 4];
            // Only this process on the console: it was made for us (started from Explorer on Windows before 11 24H2).
            // WSL gives a Windows program started from its terminal a console of its own too, with only
            // this process on it; that console shows the log in the WSL terminal, so it is kept.
            if GetConsoleProcessList(ids.as_mut_ptr(), ids.len() as u32) == 1 && !parent_is_wsl() {
                FreeConsole();
            } else {
                SetConsoleCtrlHandler(Some(on_ctrl), 1);
            }
        }
    }
}

/// Lets the console interpret escape codes (colors). The classic conhost
/// console shows them as text unless this is switched on; returns false where
/// it can't be, which then gets plain text.
#[cfg(windows)]
pub fn enable_vt() -> bool {
    win::enable_vt()
}

/// Called in `main` before the window opens, after the command-line-only actions.
pub fn init() {
    #[cfg(windows)]
    win::init();
    #[cfg(unix)]
    unsafe {
        libc::signal(libc::SIGINT, on_sigint as extern "C" fn(libc::c_int) as libc::sighandler_t);
    }
}
