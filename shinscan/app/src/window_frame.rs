//! The main window's size and place, remembered between runs (DESIGN §7c).
//!
//! rune has no getter for a window's screen position in app code, so on Windows the frame is
//! read with `GetWindowPlacement` on every `poll` and the last one is saved at quit (by then the
//! window is destroyed): its *normal* rectangle, so a maximized window still
//! remembers where it goes when restored. It's applied before the window exists (rune's
//! `WindowOptions` position and size, then `App::maximized`), so nothing jumps at start. A
//! frame on a display that's no longer connected keeps its size but not its place.

use serde::{Deserialize, Serialize};

/// Outer top-left in physical desktop pixels, content size in physical pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Frame {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
    pub maximized: bool,
}

/// Whether this run is a headless check (`--snap`, `--script`, `--tree`…): those keep the
/// spec's window size, whatever a real run saved.
pub fn headless() -> bool {
    std::env::args().skip(1).any(|a| a.starts_with("--"))
}

#[cfg(windows)]
mod win {
    use super::Frame;
    use std::ffi::c_void;

    type Hwnd = *mut c_void;
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct Rect {
        l: i32,
        t: i32,
        r: i32,
        b: i32,
    }
    #[repr(C)]
    #[derive(Default)]
    struct Placement {
        length: u32,
        flags: u32,
        show: u32,
        min: [i32; 2],
        max: [i32; 2],
        normal: Rect,
    }
    #[repr(C)]
    #[derive(Default)]
    struct MonitorInfo {
        size: u32,
        monitor: Rect,
        work: Rect,
        flags: u32,
    }
    const SW_SHOWMAXIMIZED: u32 = 3;
    const SW_SHOWMINIMIZED: u32 = 2;
    const GW_OWNER: u32 = 4;
    const GWL_STYLE: i32 = -16;
    const GWL_EXSTYLE: i32 = -20;
    const WS_MAXIMIZE: u32 = 0x0100_0000;
    const WS_MINIMIZE: u32 = 0x2000_0000;
    const MONITOR_DEFAULTTONULL: u32 = 0;
    const MONITOR_DEFAULTTONEAREST: u32 = 2;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn EnumWindows(f: unsafe extern "system" fn(Hwnd, isize) -> i32, l: isize) -> i32;
        fn GetWindowThreadProcessId(h: Hwnd, pid: *mut u32) -> u32;
        fn IsWindowVisible(h: Hwnd) -> i32;
        fn GetWindow(h: Hwnd, cmd: u32) -> Hwnd;
        fn GetWindowPlacement(h: Hwnd, p: *mut Placement) -> i32;
        fn GetWindowRect(h: Hwnd, r: *mut Rect) -> i32;
        fn GetWindowLongPtrW(h: Hwnd, i: i32) -> isize;
        fn GetDpiForWindow(h: Hwnd) -> u32;
        fn AdjustWindowRectExForDpi(r: *mut Rect, style: u32, menu: i32, ex: u32, dpi: u32) -> i32;
        fn MonitorFromRect(r: *const Rect, flags: u32) -> *mut c_void;
        fn GetMonitorInfoW(m: *mut c_void, i: *mut MonitorInfo) -> i32;
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcessId() -> u32;
    }

    /// Area of a window's frame, 0 when it can't be read.
    fn area(h: Hwnd) -> i64 {
        let mut r = Rect::default();
        // SAFETY: `r` is a valid local; `h` is a window handle (a stale one just fails).
        if unsafe { GetWindowRect(h, &mut r) } == 0 {
            return 0;
        }
        (r.r - r.l) as i64 * (r.b - r.t) as i64
    }

    unsafe extern "system" fn found(h: Hwnd, out: isize) -> i32 {
        // SAFETY: `out` is the `*mut Hwnd` passed below; `h` is a live window of this thread.
        unsafe {
            let best = &mut *(out as *mut Hwnd);
            let mut pid = 0u32;
            GetWindowThreadProcessId(h, &mut pid);
            if pid == GetCurrentProcessId() && IsWindowVisible(h) != 0 && GetWindow(h, GW_OWNER).is_null() && (best.is_null() || area(h) > area(*best)) {
                *best = h;
            }
        }
        1
    }

    /// The main window, found while it is shown and kept: by quit it may be hidden already.
    static MAIN: std::sync::atomic::AtomicPtr<c_void> = std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());

    /// Finds the app's main window: the largest visible, unowned top-level window of this
    /// process (rune keeps small helper windows too, and may run windows off the `poll` thread). Looks again only until a window of a
    /// real size is found, so it's cheap from `poll`.
    pub fn find() {
        use std::sync::atomic::Ordering;
        let kept = MAIN.load(Ordering::Relaxed);
        if !kept.is_null() && area(kept) >= 200 * 150 {
            return;
        }
        let mut h: Hwnd = std::ptr::null_mut();
        // SAFETY: the callback writes one pointer into `h`, which outlives the call.
        unsafe { EnumWindows(found, &mut h as *mut Hwnd as isize) };
        if !h.is_null() && area(h) >= 200 * 150 {
            MAIN.store(h, Ordering::Relaxed);
        }
    }

    fn main_window() -> Option<Hwnd> {
        let h = MAIN.load(std::sync::atomic::Ordering::Relaxed);
        (!h.is_null()).then_some(h)
    }

    fn monitor_info(r: &Rect, flags: u32) -> Option<MonitorInfo> {
        // SAFETY: plain Win32 queries with valid pointers to locals.
        unsafe {
            let m = MonitorFromRect(r, flags);
            if m.is_null() {
                return None;
            }
            let mut i = MonitorInfo { size: size_of::<MonitorInfo>() as u32, ..Default::default() };
            (GetMonitorInfoW(m, &mut i) != 0).then_some(i)
        }
    }

    /// The frame as last seen by [`track`]: at quit the window is already gone.
    static LAST: std::sync::Mutex<Option<Frame>> = std::sync::Mutex::new(None);

    /// Finds the main window and notes its frame; from `poll`, so the last one is known at quit.
    pub fn track() {
        find();
        if let Some(f) = read_now() {
            *LAST.lock().unwrap() = Some(f);
        }
    }

    pub fn read() -> Option<Frame> {
        read_now().or(*LAST.lock().unwrap())
    }

    fn read_now() -> Option<Frame> {
        let h = main_window()?;
        // SAFETY: `h` is this thread's live window; the structs are sized as Win32 expects.
        unsafe {
            let mut p = Placement { length: size_of::<Placement>() as u32, ..Default::default() };
            if GetWindowPlacement(h, &mut p) == 0 {
                return None;
            }
            // The normal rectangle is in work-area coordinates: shift by the taskbar's side.
            let mut n = p.normal;
            if let Some(m) = monitor_info(&n, MONITOR_DEFAULTTONEAREST) {
                let (dx, dy) = (m.work.l - m.monitor.l, m.work.t - m.monitor.t);
                n = Rect { l: n.l + dx, t: n.t + dy, r: n.r + dx, b: n.b + dy };
            }
            // Content size: the normal frame less the borders this window's style adds.
            let style = GetWindowLongPtrW(h, GWL_STYLE) as u32 & !(WS_MAXIMIZE | WS_MINIMIZE);
            let ex = GetWindowLongPtrW(h, GWL_EXSTYLE) as u32;
            let mut d = Rect::default();
            AdjustWindowRectExForDpi(&mut d, style, 0, ex, GetDpiForWindow(h));
            let w = (n.r - n.l) - (d.r - d.l);
            let hh = (n.b - n.t) - (d.b - d.t);
            if w < 200 || hh < 150 {
                return None;
            }
            let maximized = p.show == SW_SHOWMAXIMIZED || (p.show == SW_SHOWMINIMIZED && p.flags & 2 != 0);
            Some(Frame { x: n.l, y: n.t, w: w as u32, h: hh as u32, maximized })
        }
    }

    /// Whether the frame's top-left area lies on a connected display.
    pub fn on_screen(f: &Frame) -> bool {
        // The title bar's middle (where a user grabs it) must be visible.
        let r = Rect { l: f.x + 40, t: f.y, r: f.x + (f.w as i32).max(120) - 40, b: f.y + 30 };
        monitor_info(&r, MONITOR_DEFAULTTONULL).is_some()
    }
}

/// Notes the main window and its frame while it's shown (from `poll`, a few cheap Win32 calls),
/// so `read` knows it at quit, when the window is already destroyed.
pub fn track() {
    #[cfg(windows)]
    win::track();
}

/// The main window's frame: now, or as last tracked (call from `on_quit`).
pub fn read() -> Option<Frame> {
    #[cfg(windows)]
    return win::read();
    #[cfg(not(windows))]
    None
}

/// Window options for a saved frame: its size always, its place only on a connected display.
pub fn options(f: &Frame) -> rune::WindowOptions {
    let o = rune::WindowOptions::default().physical_size((f.w, f.h));
    #[cfg(windows)]
    if win::on_screen(f) {
        return o.position((f.x, f.y));
    }
    o
}
