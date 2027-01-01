//! "Liquid Glass Warp": macOS-style genie minimize / restore for dock clicks. The window is
//! snapshotted once (`PrintWindow`, else the screen), and every frame each pixel row of the funnel is
//! drawn from that picture into one click-through, top-most, per-pixel-alpha layered window
//! (`UpdateLayeredWindowIndirect`), on its own thread. Windows' own minimize / restore transition is
//! off for that window meanwhile (`DWMWA_TRANSITIONS_FORCEDISABLED`). The snapshot taken on minimize
//! is kept for the restore; without one (minimized elsewhere, resized, elevated, fullscreen, capture
//! failed) the click falls back to plain `shell::activate`. Geometry is pure and tested.
//!
//! Portions adapted from WinGlass (https://github.com/Ayoub-Yone/WinGlass),
//! Copyright (c) 2026 Ayoub-Yone, MIT License — see LICENSE-WinGlass.

use std::mem::size_of;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::core::{w, BOOL};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmFlush, DwmGetWindowAttribute, DwmSetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS, DWMWA_TRANSITIONS_FORCEDISABLED,
};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, GetMonitorInfoW, MonitorFromRect,
    ReleaseDC, SelectObject, AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
    BLENDFUNCTION, CAPTUREBLT, DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ, MONITORINFO, MONITOR_DEFAULTTONEAREST, SRCCOPY,
};
use windows::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
use windows::Win32::Storage::Xps::{PrintWindow, PRINT_WINDOW_FLAGS};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{
    GetCurrentThread, OpenProcess, OpenProcessToken, SetThreadPriority, PROCESS_QUERY_LIMITED_INFORMATION,
    THREAD_PRIORITY_HIGHEST,
};
use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::shell;

/// Length of the warp in ms (minimize; restore plays it backwards with its own ease); config `anim_ms`.
static MS: AtomicU64 = AtomicU64::new(400);

pub fn set_duration(ms: u64) {
    MS.store(ms, Ordering::Relaxed);
}
/// After a restore the landed picture stays over the window while the app presents its first
/// frames, then fades out.
const HOLD: Duration = Duration::from_millis(100);
const FADE: Duration = Duration::from_millis(120);
/// `PW_RENDERFULLCONTENT`: also captures DirectX / Chromium / UWP content.
const PW_RENDERFULLCONTENT: u32 = 2;
/// Snapshots kept for a later restore (~11 MB each with mips at 1080p).
const CACHE: usize = 4;

// ------------------------------------------------------------------ entry point

/// Dock click on a running app's window: restore if minimised, minimise if it was the active one,
/// else focus — animated into / out of `icon` (screen px) when given, plain `shell::activate` otherwise.
pub fn activate(hwnd: HWND, was_foreground: bool, icon: Option<RECT>) {
    let iconic = unsafe { IsIconic(hwnd).as_bool() };
    let Some(icon) = icon.filter(|_| (iconic || was_foreground) && !elevated(hwnd) && !crate::minanim::untouched(hwnd)) else {
        return shell::activate(hwnd, was_foreground);
    };
    if iconic {
        match restored_bounds(hwnd).and_then(|win| Some((win, recall(hwnd, win)?))) {
            Some((win, snap)) => restore(hwnd, win, Rf::from_rect(icon), snap),
            None => shell::activate(hwnd, was_foreground),
        }
    } else {
        match visible_bounds(hwnd).filter(|_| !fullscreen(hwnd)) {
            Some(win) => {
                // This minimize animates here: the title-bar one (`minanim`) stays out of it.
                crate::minanim::dock_animates(hwnd);
                minimize(hwnd, win, Rf::from_rect(icon))
            }
            None => shell::activate(hwnd, was_foreground),
        }
    }
}

fn minimize(hwnd: HWND, win: Rf, icon: Rf) {
    spawn(hwnd, move |h| {
        let funnel = capture(h, win).and_then(|snap| {
            remember(h, snap.clone());
            Funnel::new(win, icon, snap)
        });
        let Some(funnel) = funnel else { return shell::activate(h, true) };
        set_transitions(h, false);
        // The copy is on screen (show waits one DWM frame) before the window goes: no blank frame.
        funnel.frame(0.0);
        funnel.show();
        shell::activate(h, true);
        if wait_iconic(h) {
            run_frames(false, None, |p| funnel.frame(p));
        }
        set_transitions(h, true);
    });
}

fn restore(hwnd: HWND, win: Rf, icon: Rf, snap: Arc<Snap>) {
    spawn(hwnd, move |h| {
        let Some(funnel) = Funnel::new(win, icon, snap) else { return shell::activate(h, false) };
        set_transitions(h, false);
        funnel.frame(1.0);
        funnel.show();
        run_frames(true, Some(RESTORE_EASE), |p| funnel.frame(p));
        // The landed picture covers the window while it is restored under it (apps present nothing
        // for a few frames after SW_RESTORE), then fades: no blank or double frame.
        shell::activate(h, false);
        funnel.hold_and_fade(HOLD, FADE);
        set_transitions(h, true);
    });
}

/// Windows with an animation running and when it started. An entry is only trusted for `BUSY_TTL`
/// (a hung app or a panicked job must not make its icon dead forever).
static BUSY: Mutex<Vec<(isize, Instant)>> = Mutex::new(Vec::new());
/// An animation normally ends within this: a second click earlier is a double click and is ignored.
const BUSY_IGNORE: Duration = Duration::from_millis(700);
/// After this the entry is dropped; between `BUSY_IGNORE` and this a click falls back to the plain
/// (async, never blocking) `shell::activate`.
const BUSY_TTL: Duration = Duration::from_secs(2);

#[derive(Debug, PartialEq)]
enum Claim {
    /// Free: start the animation.
    Start,
    /// Animation just started: ignore the click.
    Ignore,
    /// Animation looks stuck: activate without animation.
    Fallback,
}

/// Pure bookkeeping of `BUSY`: expire old entries, then claim `key` if it is free.
fn claim(busy: &mut Vec<(isize, Instant)>, key: isize, now: Instant) -> Claim {
    busy.retain(|(_, t)| now.saturating_duration_since(*t) < BUSY_TTL);
    match busy.iter().find(|(k, _)| *k == key) {
        Some((_, t)) if now.saturating_duration_since(*t) < BUSY_IGNORE => Claim::Ignore,
        Some(_) => Claim::Fallback,
        None => {
            busy.push((key, now));
            Claim::Start
        }
    }
}

fn spawn(hwnd: HWND, job: impl FnOnce(HWND) + Send + 'static) {
    let key = hwnd.0 as isize;
    match claim(&mut BUSY.lock().unwrap_or_else(|e| e.into_inner()), key, Instant::now()) {
        Claim::Start => {}
        Claim::Ignore => return,
        Claim::Fallback => return shell::activate(hwnd, !unsafe { IsIconic(hwnd).as_bool() }),
    }
    let done = move || BUSY.lock().unwrap_or_else(|e| e.into_inner()).retain(|(k, _)| *k != key);
    let run = move || {
        // Frames must not wait behind the dock's own work.
        unsafe {
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
        }
        // A panicking job must still release the window.
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| job(HWND(key as _)))).is_err() {
            set_transitions(HWND(key as _), true);
        }
        done();
    };
    if std::thread::Builder::new().name("glass-warp".into()).spawn(run).is_err() {
        done();
        shell::activate(hwnd, !unsafe { IsIconic(hwnd).as_bool() });
    }
}

/// Turns Windows' own minimize / restore transition off (`false`) or back on for `hwnd`.
fn set_transitions(hwnd: HWND, enabled: bool) {
    let v = BOOL::from(!enabled);
    unsafe {
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_TRANSITIONS_FORCEDISABLED, &v as *const BOOL as _, size_of::<BOOL>() as u32);
    }
}

/// Waits up to 500 ms for `hwnd` to be minimized. False on timeout.
fn wait_iconic(hwnd: HWND) -> bool {
    let deadline = Instant::now() + Duration::from_millis(500);
    while unsafe { !IsIconic(hwnd).as_bool() } {
        if Instant::now() > deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    true
}

/// Elevated (or unreadable) process: no snapshot / ShowWindow from here, so no animation.
fn elevated(hwnd: HWND) -> bool {
    unsafe {
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return true };
        let mut token = HANDLE::default();
        let opened = OpenProcessToken(process, TOKEN_QUERY, &mut token).is_ok();
        let _ = CloseHandle(process);
        if !opened {
            return true;
        }
        let mut e = TOKEN_ELEVATION::default();
        let mut len = 0;
        let ok = GetTokenInformation(token, TokenElevation, Some(&mut e as *mut _ as _), size_of::<TOKEN_ELEVATION>() as u32, &mut len)
            .is_ok();
        let _ = CloseHandle(token);
        !ok || e.TokenIsElevated != 0
    }
}

/// True fullscreen (game, video, kiosk). Maximized windows are not: they get the warp too.
fn fullscreen(hwnd: HWND) -> bool {
    shell::fullscreen_window(hwnd).0
}

/// Visible frame (no invisible resize borders) of a shown window.
fn visible_bounds(hwnd: HWND) -> Option<Rf> {
    let mut r = RECT::default();
    unsafe { DwmGetWindowAttribute(hwnd, DWMWA_EXTENDED_FRAME_BOUNDS, &mut r as *mut RECT as _, size_of::<RECT>() as u32).ok()? };
    sane(Rf::from_rect(r))
}

/// Where a minimized window comes back: its restore rectangle, or its monitor's work area if it was maximized.
fn restored_bounds(hwnd: HWND) -> Option<Rf> {
    let mut wp = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
    let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    unsafe {
        GetWindowPlacement(hwnd, &mut wp).ok()?;
        if !GetMonitorInfoW(MonitorFromRect(&wp.rcNormalPosition, MONITOR_DEFAULTTONEAREST), &mut mi).as_bool() {
            return None;
        }
    }
    if wp.flags.0 & WPF_RESTORETOMAXIMIZED.0 != 0 {
        return sane(Rf::from_rect(mi.rcWork));
    }
    // rcNormalPosition is in workspace coordinates, with the invisible borders (left, right, bottom).
    let (dx, dy) = ((mi.rcWork.left - mi.rcMonitor.left) as f32, (mi.rcWork.top - mi.rcMonitor.top) as f32);
    let r = Rf::from_rect(wp.rcNormalPosition);
    let b = invisible_border(unsafe { GetDpiForWindow(hwnd) });
    sane(Rf { l: r.l + dx + b, t: r.t + dy, r: r.r + dx - b, b: r.b + dy - b })
}

/// Width of a window's invisible resize border at `dpi`: 7 px at 100 %, wider above.
fn invisible_border(dpi: u32) -> f32 {
    let dpi = if dpi == 0 { 96 } else { dpi };
    // All of the resize frame but its 1 px visible line.
    (unsafe { GetSystemMetricsForDpi(SM_CXSIZEFRAME, dpi) + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi) } - 1).max(0) as f32
}

#[cfg(test)]
#[test]
fn invisible_border_grows_with_the_scale() {
    let b = [96, 120, 144, 192].map(invisible_border);
    println!("{b:?}");
    assert_eq!(b[0], 7.0);
    assert!(b.windows(2).all(|w| w[0] <= w[1]) && b[3] > b[0]);
}

fn sane(r: Rf) -> Option<Rf> {
    (r.r - r.l >= 40.0 && r.b - r.t >= 40.0 && r.r - r.l < 20_000.0 && r.b - r.t < 20_000.0).then_some(r)
}

/// Calls `draw(p)` once per DWM frame for `MS` (`reverse`: p runs 1 -> 0), time optionally eased.
fn run_frames(reverse: bool, ease: Option<Bezier>, draw: impl Fn(f32)) {
    let start = Instant::now();
    let total = Duration::from_millis(MS.load(Ordering::Relaxed)).as_secs_f32();
    loop {
        let k = (start.elapsed().as_secs_f32() / total).min(1.0);
        let e = ease.map_or(k, |c| bezier(c, k));
        draw(if reverse { 1.0 - e } else { e });
        pump();
        if unsafe { DwmFlush() }.is_err() {
            std::thread::sleep(Duration::from_millis(16));
        }
        if k >= 1.0 {
            break;
        }
    }
}

fn pump() {
    unsafe {
        let mut msg = MSG::default();
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

// ------------------------------------------------------------------ geometry (pure)

/// Screen rectangle in physical pixels, as floats.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rf {
    pub l: f32,
    pub t: f32,
    pub r: f32,
    pub b: f32,
}

impl Rf {
    fn from_rect(r: RECT) -> Self {
        Rf { l: r.left as f32, t: r.top as f32, r: r.right as f32, b: r.bottom as f32 }
    }
    fn flip(self) -> Self {
        Rf { l: self.l, t: -self.b, r: self.r, b: -self.t }
    }
}

type Bezier = (f32, f32, f32, f32);

/// Smootherstep: zero velocity and acceleration at both ends.
fn smooth(x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    x * x * x * (x * (6.0 * x - 15.0) + 10.0)
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

/// CSS `cubic-bezier(x1, y1, x2, y2)` at `x` (0..1), solved by bisection on the x curve.
fn bezier((x1, y1, x2, y2): Bezier, x: f32) -> f32 {
    if x <= 0.0 || x >= 1.0 {
        return x.clamp(0.0, 1.0);
    }
    let at = |t: f32, a: f32, b: f32| {
        let u = 1.0 - t;
        3.0 * u * u * t * a + 3.0 * u * t * t * b + t * t * t
    };
    let (mut lo, mut hi) = (0.0f32, 1.0f32);
    for _ in 0..24 {
        let mid = 0.5 * (lo + hi);
        if at(mid, x1, x2) < x { lo = mid } else { hi = mid }
    }
    at(0.5 * (lo + hi), y1, y2)
}

/// Phase A, neck pinch (p 0..0.58): the sides start bending at once.
const PINCH: Bezier = (0.22, 1.0, 0.36, 1.0);
const PINCH_END: f32 = 0.58;
/// Phase B, suction: the far edge pours into the icon (slow start, long tail); the near edge rides
/// the same curve a little ahead so the window never pauses between phases.
const POUR: Bezier = (0.32, 0.0, 0.15, 1.0);
const FAR_START: f32 = 0.22;
const NEAR_START: f32 = 0.06;
const NEAR_END: f32 = 0.88;
/// Restore: fast launch, soft landing.
const RESTORE_EASE: Bezier = (0.16, 1.0, 0.3, 1.0);

/// Genie frame at progress `p` (0 = the window, 1 = inside the icon), solved with the icon below the
/// window (a dock above is the mirror image).
#[derive(Clone, Copy, Debug)]
struct Shape {
    flipped: bool,
    w: Rf,
    i: Rf,
    /// Edge nearest the dock (leads) and farthest from it (follows), in the solved space.
    near: f32,
    far: f32,
    bend: f32,
    floor: f32,
}

impl Shape {
    fn at(win: Rf, icon: Rf, p: f32) -> Self {
        let flipped = (icon.t + icon.b) < (win.t + win.b);
        let (w, i) = if flipped { (win.flip(), icon.flip()) } else { (win, icon) };
        let near = lerp(w.b, i.b, bezier(POUR, (p - NEAR_START) / (NEAR_END - NEAR_START)));
        let far = lerp(w.t, i.t, bezier(POUR, (p - FAR_START) / (1.0 - FAR_START)));
        Shape { flipped, w, i, near, far, bend: bezier(PINCH, p / PINCH_END), floor: smooth(p) }
    }

    /// How far toward the icon width the row at source fraction `a` (top = 0) is pinched: the walls
    /// hold the window width, curve through the waist, then run as a narrow neck into the icon.
    fn pinch(&self, a: f32) -> f32 {
        let span = (self.i.t - self.w.t).max(1.0);
        let u = smooth(((lerp(self.far, self.near, a) - self.w.t) / span - 0.08) / 0.76);
        self.bend * u.max(self.floor)
    }

    /// Screen rows covered: (top, bottom), `None` when thinner than half a pixel.
    fn span(&self) -> Option<(f32, f32)> {
        (self.near - self.far >= 0.5).then(|| if self.flipped { (-self.near, -self.far) } else { (self.far, self.near) })
    }

    /// Row at screen `y`: (source fraction from the top, left, right), `None` outside the funnel.
    fn row(&self, y: f32) -> Option<(f32, f32, f32)> {
        let y = if self.flipped { -y } else { y };
        if self.near - self.far < 0.5 {
            return None;
        }
        let a = (y - self.far) / (self.near - self.far);
        if !(0.0..=1.0).contains(&a) {
            return None;
        }
        let pinch = self.pinch(a);
        let (l, r) = (lerp(self.w.l, self.i.l, pinch), lerp(self.w.r, self.i.r, pinch));
        Some((if self.flipped { 1.0 - a } else { a }, l, r))
    }
}

/// Fade into the icon over the last fifth so the hand-off to the dock icon is seamless.
fn opacity(p: f32) -> u8 {
    (255.0 * (1.0 - smooth((p - 0.76) / 0.24))).round() as u8
}

// ------------------------------------------------------------------ snapshot

/// One mip level: BGRA, opaque, top-down.
struct Level {
    w: usize,
    h: usize,
    px: Vec<u32>,
}

/// The window's picture and its mip chain (no shimmer when the neck squeezes text 20x).
pub struct Snap {
    levels: Vec<Level>,
}

impl Snap {
    fn new(w: usize, h: usize, px: Vec<u32>) -> Self {
        let mut levels = vec![Level { w, h, px }];
        while let Some(next) = levels.last().filter(|l| l.w >= 16 && l.h >= 16).map(half) {
            levels.push(next);
        }
        Snap { levels }
    }

    /// Same size (within 10 %) as `win`: a picture of a resized window is not reused.
    fn fits(&self, win: Rf) -> bool {
        let close = |a: usize, b: f32| (a as f32 - b).abs() <= 0.1 * b.max(1.0);
        close(self.levels[0].w, win.r - win.l) && close(self.levels[0].h, win.b - win.t)
    }
}

/// 2x2 box average, two channels per u32 lane (4 x 255 < 2^16).
fn half(l: &Level) -> Level {
    let (w, h) = (l.w / 2, l.h / 2);
    let mut px = Vec::with_capacity(w * h);
    for y in 0..h {
        let (a, b) = (&l.px[2 * y * l.w..][..l.w], &l.px[(2 * y + 1) * l.w..][..l.w]);
        for x in 0..w {
            let q = [a[2 * x], a[2 * x + 1], b[2 * x], b[2 * x + 1]];
            let lo: u32 = q.iter().map(|p| p & 0x00FF_00FF).sum();
            let hi: u32 = q.iter().map(|p| (p >> 8) & 0x00FF_00FF).sum();
            px.push(((lo >> 2) & 0x00FF_00FF) | (((hi >> 2) & 0x00FF_00FF) << 8));
        }
    }
    Level { w, h, px }
}

/// `a + (b - a) * f / 256` on all four channels at once.
#[inline]
fn mix(a: u32, b: u32, f: u32) -> u32 {
    let g = 256 - f;
    let lo = ((a & 0x00FF_00FF) * g + (b & 0x00FF_00FF) * f) >> 8;
    let hi = ((a >> 8) & 0x00FF_00FF) * g + ((b >> 8) & 0x00FF_00FF) * f;
    (lo & 0x00FF_00FF) | (hi & 0xFF00_FF00)
}

fn premultiply(px: u32, a: f32) -> u32 {
    let k = (a * 256.0) as u32;
    let ch = |shift: u32| (((px >> shift) & 0xFF) * k >> 8) << shift;
    ch(24) | ch(16) | ch(8) | ch(0)
}

static SNAPS: Mutex<Vec<(isize, Arc<Snap>)>> = Mutex::new(Vec::new());

fn remember(hwnd: HWND, snap: Arc<Snap>) {
    let mut cache = SNAPS.lock().unwrap_or_else(|e| e.into_inner());
    cache.retain(|(h, _)| *h != hwnd.0 as isize);
    cache.push((hwnd.0 as isize, snap));
    if cache.len() > CACHE {
        cache.remove(0);
    }
}

/// The picture taken when `hwnd` was minimized, if its size still matches `win`.
fn recall(hwnd: HWND, win: Rf) -> Option<Arc<Snap>> {
    let cache = SNAPS.lock().unwrap_or_else(|e| e.into_inner());
    cache.iter().find(|(h, _)| *h == hwnd.0 as isize).map(|(_, s)| s.clone()).filter(|s| s.fits(win))
}

/// A 32-bit top-down DIB selected into its own memory DC.
struct Dib {
    dc: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u32,
}

impl Dib {
    fn new(w: i32, h: i32) -> Option<Self> {
        unsafe {
            let dc = CreateCompatibleDC(None);
            if dc.is_invalid() {
                return None;
            }
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits = std::ptr::null_mut();
            let Ok(bmp) = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0) else {
                let _ = DeleteDC(dc);
                return None;
            };
            if bits.is_null() {
                let _ = DeleteObject(bmp.into());
                let _ = DeleteDC(dc);
                return None;
            }
            let old = SelectObject(dc, bmp.into());
            Some(Dib { dc, bmp, old, bits: bits as *mut u32 })
        }
    }
}

impl Drop for Dib {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(self.bmp.into());
            let _ = DeleteDC(self.dc);
        }
    }
}

/// Snapshot the visible frame `vis` of a shown window: `PrintWindow` first, the screen when that
/// fails or comes back blank.
fn capture(hwnd: HWND, vis: Rf) -> Option<Arc<Snap>> {
    let mut wr = RECT::default();
    unsafe { GetWindowRect(hwnd, &mut wr).ok()? };
    let (ww, wh) = (wr.right - wr.left, wr.bottom - wr.top);
    let (ox, oy) = ((vis.l.round() as i32 - wr.left).max(0), (vis.t.round() as i32 - wr.top).max(0));
    let (sw, sh) = ((vis.r - vis.l).round() as i32, (vis.b - vis.t).round() as i32);
    if ww <= 0 || wh <= 0 || sw <= 0 || sh <= 0 || ox + sw > ww || oy + sh > wh {
        return None;
    }
    let dib = Dib::new(ww, wh)?;
    let full = unsafe { std::slice::from_raw_parts(dib.bits, (ww * wh) as usize) };
    let printed = unsafe { PrintWindow(hwnd, dib.dc, PRINT_WINDOW_FLAGS(PW_RENDERFULLCONTENT)).as_bool() };
    let blank = |buf: &[u32]| buf.iter().step_by(97).all(|p| p & 0x00FF_FFFF == 0);
    if !printed || blank(full) {
        unsafe {
            let screen = GetDC(None);
            let ok = BitBlt(dib.dc, 0, 0, ww, wh, Some(screen), wr.left, wr.top, SRCCOPY | CAPTUREBLT).is_ok();
            ReleaseDC(None, screen);
            if !ok {
                return None;
            }
        }
    }
    let mut px = Vec::with_capacity((sw * sh) as usize);
    for row in 0..sh {
        let start = ((oy + row) * ww + ox) as usize;
        px.extend(full[start..start + sw as usize].iter().map(|p| p | 0xFF00_0000));
    }
    Some(Arc::new(Snap::new(sw as usize, sh as usize, px)))
}

// ------------------------------------------------------------------ overlay

unsafe extern "system" fn overlay_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_NCHITTEST {
        return LRESULT(HTTRANSPARENT as isize);
    }
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

fn register_class() -> bool {
    static CLASS: OnceLock<bool> = OnceLock::new();
    *CLASS.get_or_init(|| unsafe {
        let instance = GetModuleHandleW(None).unwrap_or_default();
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(overlay_proc),
            hInstance: instance.into(),
            lpszClassName: w!("LiquidGlassWarp"),
            ..Default::default()
        }) != 0
    })
}

/// One layered window covering the window and the icon, redrawn per frame from the snapshot.
struct Funnel {
    hwnd: HWND,
    dib: Dib,
    origin: (i32, i32),
    size: (i32, i32),
    win: Rf,
    icon: Rf,
    snap: Arc<Snap>,
    /// Rows [top, bottom) drawn last frame: only those (plus the new ones) are cleared.
    drawn: std::cell::Cell<(i32, i32)>,
}

impl Funnel {
    fn new(win: Rf, icon: Rf, snap: Arc<Snap>) -> Option<Self> {
        if !register_class() {
            return None;
        }
        let (l, t) = (win.l.min(icon.l).floor() as i32, win.t.min(icon.t).floor() as i32);
        let (r, b) = (win.r.max(icon.r).ceil() as i32, win.b.max(icon.b).ceil() as i32);
        let (w, h) = (r - l, b - t);
        if w <= 0 || h <= 0 {
            return None;
        }
        let dib = Dib::new(w, h)?;
        let hwnd = unsafe {
            let instance = GetModuleHandleW(None).ok()?;
            CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT,
                w!("LiquidGlassWarp"),
                w!(""),
                WS_POPUP,
                l,
                t,
                w,
                h,
                None,
                None,
                Some(instance.into()),
                None,
            )
            .ok()?
        };
        Some(Funnel { hwnd, dib, origin: (l, t), size: (w, h), win, icon, snap, drawn: std::cell::Cell::new((0, h)) })
    }

    /// Shows the window and waits for the composition that puts it on screen.
    fn show(&self) {
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
            let _ = DwmFlush();
        }
    }

    fn frame(&self, p: f32) {
        let (w, h) = self.size;
        let (ox, oy) = (self.origin.0 as f32, self.origin.1 as f32);
        let buf = unsafe { std::slice::from_raw_parts_mut(self.dib.bits, (w * h) as usize) };
        let (prev_t, prev_b) = self.drawn.get();
        for row in prev_t.max(0)..prev_b.min(h) {
            buf[(row * w) as usize..((row + 1) * w) as usize].fill(0);
        }
        let shape = Shape::at(self.win, self.icon, p);
        let base = &self.snap.levels[0];
        let (mut top, mut bottom) = (h, 0);
        if let Some((span_t, span_b)) = shape.span() {
            let squeeze_v = base.h as f32 / (span_b - span_t);
            for row in ((span_t - oy).floor() as i32).max(0)..((span_b - oy).ceil() as i32).min(h) {
                let y = oy + row as f32;
                let cover_y = ((y + 1.0).min(span_b) - y.max(span_t)).clamp(0.0, 1.0);
                if cover_y <= 0.0 {
                    continue;
                }
                let Some((v, l, r)) = shape.row((y + 0.5).clamp(span_t + 1e-3, span_b - 1e-3)) else { continue };
                let (l, r) = (l - ox, r - ox);
                if r - l < 0.25 {
                    continue;
                }
                top = top.min(row);
                bottom = bottom.max(row + 1);
                let line = &mut buf[(row * w) as usize..((row + 1) * w) as usize];
                draw_row(&self.snap, line, v, l, r, (base.w as f32 / (r - l)).max(squeeze_v), cover_y);
            }
        }
        self.drawn.set((top, bottom.max(top)));
        let dirty = RECT { left: 0, top: prev_t.min(top).max(0), right: w, bottom: prev_b.max(bottom).min(h) };
        self.present(opacity(p), (dirty.bottom > dirty.top).then_some(dirty));
    }

    /// Pushes the bitmap (only `dirty` rows re-read) with a constant `alpha` over its per-pixel alpha.
    fn present(&self, alpha: u8, dirty: Option<RECT>) {
        let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: alpha, AlphaFormat: AC_SRC_ALPHA as u8 };
        let pos = POINT { x: self.origin.0, y: self.origin.1 };
        let size = SIZE { cx: self.size.0, cy: self.size.1 };
        let src = POINT::default();
        let info = UPDATELAYEREDWINDOWINFO {
            cbSize: size_of::<UPDATELAYEREDWINDOWINFO>() as u32,
            hdcDst: HDC::default(),
            pptDst: &pos,
            psize: &size,
            hdcSrc: self.dib.dc,
            pptSrc: &src,
            pblend: &blend,
            dwFlags: ULW_ALPHA,
            prcDirty: dirty.as_ref().map_or(std::ptr::null(), |d| d as *const RECT),
            ..Default::default()
        };
        unsafe {
            let _ = UpdateLayeredWindowIndirect(self.hwnd, &info);
        }
    }

    /// Holds the landed picture for `hold`, then fades it out over `fade`.
    fn hold_and_fade(&self, hold: Duration, fade: Duration) {
        let start = Instant::now();
        let one = Some(RECT { left: 0, top: 0, right: 1, bottom: 1 }); // only the alpha changes
        while start.elapsed() < hold + fade {
            let k = (start.elapsed().saturating_sub(hold).as_secs_f32() / fade.as_secs_f32()).min(1.0);
            self.present((255.0 * (1.0 - k * k * (3.0 - 2.0 * k))).round() as u8, one);
            pump();
            if unsafe { DwmFlush() }.is_err() {
                std::thread::sleep(Duration::from_millis(16));
            }
        }
    }
}

impl Drop for Funnel {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

/// One destination row: source row `v` stretched over [l, r) (bitmap px), from the mip level that
/// matches `squeeze` (source px per screen px), bilinear inside it, with fractional coverage on the
/// sides and `cover_y` for the top / bottom rows. Premultiplied.
fn draw_row(snap: &Snap, line: &mut [u32], v: f32, l: f32, r: f32, squeeze: f32, cover_y: f32) {
    let lv = (squeeze.max(1.0).log2() as usize).min(snap.levels.len() - 1);
    let level = &snap.levels[lv];
    let sy = (v * level.h as f32 - 0.5).clamp(0.0, (level.h - 1) as f32);
    let y0 = sy as usize;
    let fy = ((sy - y0 as f32) * 256.0) as u32;
    let row0 = &level.px[y0 * level.w..][..level.w];
    let row1 = &level.px[(y0 + 1).min(level.h - 1) * level.w..][..level.w];
    let step = level.w as f32 / (r - l);
    let (x0, x1) = ((l.floor() as i32).max(0), (r.ceil() as i32).min(line.len() as i32));
    // Source x in 16.16 fixed point, stepped per pixel.
    let mut sx = (((x0 as f32 + 0.5 - l) * step - 0.5) * 65536.0) as i64;
    let inc = (step * 65536.0) as i64;
    let max = ((level.w - 1) as i64) << 16;
    let last = level.w - 1;
    for x in x0..x1 {
        let c = sx.clamp(0, max);
        sx += inc;
        let i = (c >> 16) as usize;
        let j = (i + 1).min(last);
        let fx = ((c >> 8) & 0xFF) as u32;
        let top = mix(row0[i], row0[j], fx);
        let px = if fy == 0 { top } else { mix(top, mix(row1[i], row1[j], fx), fy) } | 0xFF00_0000;
        let cover = if x == x0 || x == x1 - 1 {
            let xf = x as f32;
            ((xf + 1.0).min(r) - xf.max(l)).clamp(0.0, 1.0) * cover_y
        } else {
            cover_y
        };
        line[x as usize] = if cover >= 0.999 { px } else { premultiply(px, cover) };
    }
}

/// The animation of a window picture as images, for the README's film.
#[cfg(test)]
pub struct Film(Funnel);

#[cfg(test)]
impl Film {
    /// `win`, `icon`: left, top, right, bottom in px.
    pub fn new(win: [f32; 4], icon: [f32; 4], shot: &eframe::egui::ColorImage) -> Film {
        let rf = |r: [f32; 4]| Rf { l: r[0], t: r[1], r: r[2], b: r[3] };
        let px = shot.pixels.iter().map(|c| 0xFF00_0000 | (c.r() as u32) << 16 | (c.g() as u32) << 8 | c.b() as u32).collect();
        Film(Funnel::new(rf(win), rf(icon), Arc::new(Snap::new(shot.size[0], shot.size[1], px))).unwrap())
    }

    /// The picture at `p` and its corner.
    pub fn frame(&self, p: f32) -> (eframe::egui::ColorImage, (f32, f32)) {
        self.0.frame(p);
        let (w, h) = self.0.size;
        let buf = unsafe { std::slice::from_raw_parts(self.0.dib.bits, (w * h) as usize) };
        let k = opacity(p) as f32 / 255.0;
        let px = buf.iter().map(|c| eframe::egui::Color32::from_rgba_premultiplied((c >> 16) as u8, (c >> 8) as u8, *c as u8, (c >> 24) as u8).gamma_multiply(k)).collect();
        (eframe::egui::ColorImage::new([w as usize, h as usize], px), (self.0.origin.0 as f32, self.0.origin.1 as f32))
    }
}

#[cfg(test)]
pub fn restore_ease(k: f32) -> f32 {
    bezier(RESTORE_EASE, k)
}

// ------------------------------------------------------------------ dock shadow

/// A soft shadow around the dock: a click-through layered window right under it, with a hole where
/// the dock is. Redrawn only when the dock's place or size changes.
#[derive(Default)]
pub struct Shadow {
    win: Option<Funnel>,
    drawn: Option<(RECT, f32, bool)>,
    raised: Option<Instant>,
}

/// Shadow strength at (x, y), px from the dock's top left corner: 0 inside the dock.
fn shadow_at(x: f32, y: f32, w: f32, h: f32, corner: f32, ppp: f32) -> f32 {
    let r = corner.min(w / 2.0).min(h / 2.0);
    let sd = |x: f32, y: f32| {
        let (qx, qy) = ((x - w / 2.0).abs() - w / 2.0 + r, (y - h / 2.0).abs() - h / 2.0 + r);
        (qx.max(0.0).powf(2.5) + qy.max(0.0).powf(2.5)).powf(0.4) + qx.max(qy).min(0.0) - r
    };
    let d = (sd(x, y - 3.0 * ppp).max(0.0) / (SHADOW_PT * ppp)).min(1.0);
    0.38 * (1.0 - d) * (1.0 - d) * (sd(x, y) + 0.5).clamp(0.0, 1.0)
}

/// The dock's glass paints the same shadow where it smooths its corners.
pub static SHADOW_ON: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Reach of the shadow, points.
const SHADOW_PT: f32 = 16.0;

impl Shadow {
    /// Called every dock frame. `on`: false while the dock is away (hidden, fullscreen app).
    pub fn follow(&mut self, dock: HWND, on: bool, corner: f32, ppp: f32) {
        let mut r = RECT::default();
        if unsafe { GetWindowRect(dock, &mut r) }.is_err() {
            return;
        }
        if self.drawn != Some((r, corner, on)) {
            self.drawn = Some((r, corner, on));
            self.raised = None;
            SHADOW_ON.store(on, std::sync::atomic::Ordering::Relaxed);
            if !on {
                self.win = None;
                return;
            }
            let pad = ((SHADOW_PT + 4.0) * ppp).ceil() as i32;
            let (dw, dh) = (r.right - r.left, r.bottom - r.top);
            let (w, h) = (dw + 2 * pad, dh + 2 * pad);
            let origin = (r.left - pad, r.top - pad);
            let fits = self.win.as_ref().is_some_and(|f| f.size == (w, h));
            if let Some(f) = self.win.as_mut().filter(|_| fits) {
                f.origin = origin;
                f.present(255, None);
            } else {
                let area = Rf { l: origin.0 as f32, t: origin.1 as f32, r: (origin.0 + w) as f32, b: (origin.1 + h) as f32 };
                // The new one is shown before the old one goes: no blink.
                let Some(f) = Funnel::new(area, area, Arc::new(Snap::new(1, 1, vec![0]))) else { return };
                let buf = unsafe { std::slice::from_raw_parts_mut(f.dib.bits, (w * h) as usize) };
                for (i, p) in buf.iter_mut().enumerate() {
                    let (x, y) = ((i as i32 % w - pad) as f32 + 0.5, (i as i32 / w - pad) as f32 + 0.5);
                    *p = ((shadow_at(x, y, dw as f32, dh as f32, corner, ppp) * 255.0).round() as u32) << 24;
                }
                crate::dda::exclude(f.hwnd); // not in the dock's own glass
                f.present(255, None);
                unsafe {
                    let _ = SetWindowPos(f.hwnd, Some(dock), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW);
                }
                self.win = Some(f);
            }
        }
        // Right under the dock, whatever was raised since.
        if let Some(f) = self.win.as_ref().filter(|_| self.raised.is_none_or(|t| t.elapsed() > Duration::from_secs(1))) {
            self.raised = Some(Instant::now());
            unsafe {
                let _ = SetWindowPos(f.hwnd, Some(dock), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            }
        }
    }
}

// ------------------------------------------------------------------ Start button burst

/// The Start button's click animation past the edges of the dock: a layered window of its own, as
/// nothing drawn by the dock can leave the dock's window.
pub struct Burst {
    /// Centre of the button and size of its picture at rest, screen px.
    pub at: (f32, f32),
    pub size: f32,
    /// Where the panes rise to: -1 up (dock at the bottom), 1 down.
    pub dir: f32,
    /// RGB of the ring.
    pub ring: [u8; 3],
    /// Index into `config::START_ANIMS`.
    pub anim: usize,
}

/// The burst is on screen: the dock leaves its own picture out.
static BURST_SHOWN: AtomicBool = AtomicBool::new(false);
static BURST_RUNS: AtomicBool = AtomicBool::new(false);

pub fn burst_shown() -> bool {
    BURST_SHOWN.load(Ordering::Relaxed)
}

/// The Start picture, premultiplied RGBA 0..1.
struct Pic {
    w: usize,
    px: Vec<[f32; 4]>,
}

impl Pic {
    /// Bilinear at `u`, `v` (0..1), averaged over a square of `step` (one screen px there).
    fn at(&self, u: f32, v: f32, step: f32) -> [f32; 4] {
        let mut out = [0.0; 4];
        for (dx, dy) in [(-0.25, -0.25), (0.25, -0.25), (-0.25, 0.25), (0.25, 0.25)] {
            let max = (self.w - 1) as f32;
            let x = ((u + dx * step) * self.w as f32 - 0.5).clamp(0.0, max);
            let y = ((v + dy * step) * self.w as f32 - 0.5).clamp(0.0, max);
            let (x0, y0) = (x as usize, y as usize);
            let (x1, y1) = ((x0 + 1).min(self.w - 1), (y0 + 1).min(self.w - 1));
            let (fx, fy) = (x - x0 as f32, y - y0 as f32);
            for (k, o) in out.iter_mut().enumerate() {
                let p = |x: usize, y: usize| self.px[y * self.w + x][k];
                *o += 0.25 * ((p(x0, y0) * (1.0 - fx) + p(x1, y0) * fx) * (1.0 - fy) + (p(x0, y1) * (1.0 - fx) + p(x1, y1) * fx) * fy);
            }
        }
        out
    }
}

/// One frame (`t` 0..1) of the click animation (`startpic::pose`) into a `side` x `side` bitmap,
/// premultiplied. At 0 and 1 it is the picture at rest.
fn burst_frame(buf: &mut [u32], side: usize, pic: &Pic, b: &Burst, t: f32) {
    let ease = 1.0 - (1.0 - t).powi(3);
    let pose = crate::startpic::pose(b.anim, t, 1.0);
    let half = b.size * pose.grow / 4.0;
    let gap = pose.gap * b.size;
    let (sin, cos) = pose.angle.sin_cos();
    let mid = side as f32 / 2.0;
    let cy = mid + b.dir * pose.lift * b.size;
    let (ring_r, ring_w) = (b.size * (0.45 + 1.1 * ease), b.size * 0.1 * (1.0 - t));
    let ring_a = if pose.ring { 1.0 - t } else { 0.0 };
    for (i, out) in buf.iter_mut().enumerate() {
        let (x, y) = ((i % side) as f32 + 0.5 - mid, (i / side) as f32 + 0.5);
        let d = ((x * x + (y - mid) * (y - mid)).sqrt() - ring_r).abs();
        let a = (ring_w / 2.0 + 0.5 - d).clamp(0.0, 1.0) * ring_a;
        let mut c = [b.ring[0] as f32 / 255.0 * a, b.ring[1] as f32 / 255.0 * a, b.ring[2] as f32 / 255.0 * a, a];
        // Turned back, the panes are four upright squares.
        let (px, py) = (x * cos + (y - cy) * sin, (y - cy) * cos - x * sin);
        let (sx, sy) = (if px < 0.0 { -1.0 } else { 1.0 }, if py < 0.0 { -1.0 } else { 1.0 });
        let (qx, qy) = (px - sx * (half + gap), py - sy * (half + gap));
        // Inner edges stay solid while the panes touch: no seam at rest.
        let cover = |q: f32, s: f32| if gap < 0.5 && q * s < 0.0 { 1.0 } else { (half + 0.5 - q.abs()).clamp(0.0, 1.0) };
        let k = cover(qx, sx) * cover(qy, sy);
        if k > 0.0 {
            let uv = |q: f32, s: f32| 0.5 + s * 0.25 + (q / half).clamp(-1.0, 1.0) * 0.25;
            let p = pic.at(uv(qx, sx), uv(qy, sy), 0.25 / half);
            let under = 1.0 - p[3] * k;
            c = std::array::from_fn(|j| p[j] * k + c[j] * under);
        }
        let [r, g, bl, a] = c.map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u32);
        *out = a << 24 | r << 16 | g << 8 | bl;
    }
}

static PIC: Mutex<Option<Arc<Pic>>> = Mutex::new(None);

/// The (square) picture the next `burst` shows.
pub fn set_start_picture(img: &eframe::egui::ColorImage) {
    let px = img.pixels.iter().map(|c| c.to_array().map(|v| v as f32 / 255.0)).collect();
    *PIC.lock().unwrap_or_else(|e| e.into_inner()) = (img.size[0] == img.size[1]).then(|| Arc::new(Pic { w: img.size[0], px }));
}

/// Plays the burst on its own thread; `done` is called when the dock should draw its picture again.
/// False when it cannot (one is already running): the caller animates inside the dock.
pub fn burst(b: Burst, ms: f32, done: impl Fn() + Send + 'static) -> bool {
    let Some(pic) = PIC.lock().unwrap_or_else(|e| e.into_inner()).clone() else { return false };
    if BURST_RUNS.swap(true, Ordering::Relaxed) {
        return false;
    }
    // At once: the caller's frame already leaves its picture out.
    BURST_SHOWN.store(true, Ordering::Relaxed);
    std::thread::spawn(move || {
        // Room for the corners of the turning panes and the whole ring.
        let side = (b.size * 3.8).ceil() as i32;
        let (l, t) = ((b.at.0 - side as f32 / 2.0).round(), (b.at.1 - side as f32 / 2.0).round());
        let area = Rf { l, t, r: l + side as f32, b: t + side as f32 };
        if let Some(f) = Funnel::new(area, area, Arc::new(Snap::new(1, 1, vec![0]))) {
            crate::dda::exclude(f.hwnd); // the dock's glass must not mirror it
            let draw = |t: f32| {
                burst_frame(unsafe { std::slice::from_raw_parts_mut(f.dib.bits, (side * side) as usize) }, side as usize, &pic, &b, t);
                f.present(255, None);
            };
            draw(0.0);
            f.show();
            let start = Instant::now();
            loop {
                let t = (start.elapsed().as_secs_f32() * 1000.0 / ms).min(1.0);
                draw(t);
                // Over the Start menu too, which opens meanwhile.
                let _ = unsafe { SetWindowPos(f.hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE) };
                pump();
                if t >= 1.0 {
                    break;
                }
                if unsafe { DwmFlush() }.is_err() {
                    std::thread::sleep(Duration::from_millis(16));
                }
            }
            // The dock's own picture is back before this one goes.
            BURST_SHOWN.store(false, Ordering::Relaxed);
            done();
            std::thread::sleep(Duration::from_millis(50));
        }
        if BURST_SHOWN.swap(false, Ordering::Relaxed) {
            done(); // no window to be had
        }
        BURST_RUNS.store(false, Ordering::Relaxed);
    });
    true
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_shadow_leaves_the_dock_clear_and_fades_out() {
        use super::*;
        let at = |x: f32, y: f32| shadow_at(x, y, 400.0, 60.0, 8.0, 1.0);
        assert!(at(200.0, 30.0) == 0.0 && at(3.5, 30.0) == 0.0 && at(200.0, 1.0) == 0.0);
        assert!(at(200.0, 61.0) > 0.3 && at(200.0, -2.0) > 0.1 && at(200.0, 70.0) < at(200.0, 61.0));
        for (x, y) in [(200.0, 79.5), (200.0, -19.5), (-19.5, 30.0), (419.5, 30.0)] {
            assert!(at(x, y) < 0.004, "{x} {y}");
        }
    }

    #[test]
    fn start_burst_rests_at_both_ends_and_leaves_the_dock() {
        use super::*;
        let pic = Pic { w: 8, px: vec![[1.0; 4]; 64] };
        let b = Burst { at: (0.0, 0.0), size: 40.0, dir: -1.0, ring: [0, 0, 255], anim: 0 };
        let side = 152; // 3.8 sizes
        let frame = |t: f32| {
            let mut buf = vec![0; side * side];
            burst_frame(&mut buf, side, &pic, &b, t);
            buf
        };
        // At rest: a solid 40 px square in the middle, nothing else.
        for t in [0.0, 1.0] {
            let f = frame(t);
            for y in 0..side {
                for x in 0..side {
                    let inside = (57..95).contains(&x) && (57..95).contains(&y);
                    let outside = !(55..97).contains(&x) || !(55..97).contains(&y);
                    assert!(!(inside && f[y * side + x] != u32::MAX) && !(outside && f[y * side + x] != 0), "{t} {x} {y}");
                }
            }
        }
        // Midway it reaches well past a 62 px dock, and is never cut by its own window.
        let mid = frame(0.4);
        assert!(mid[..(side / 2 - 40) * side].iter().any(|p| p >> 24 > 200));
        for k in 0..=40 {
            let f = frame(k as f32 / 40.0);
            assert!((0..side).all(|i| f[i] >> 24 < 8 && f[i * side] >> 24 < 8 && f[i * side + side - 1] >> 24 < 8), "{k}");
        }
    }


    #[test]
    fn busy_entries_expire_and_fall_back() {
        use super::*;
        let t0 = Instant::now();
        let mut busy = Vec::new();
        assert_eq!(claim(&mut busy, 1, t0), Claim::Start);
        assert_eq!(claim(&mut busy, 2, t0), Claim::Start);
        // Double click right after: ignored.
        assert_eq!(claim(&mut busy, 1, t0 + Duration::from_millis(100)), Claim::Ignore);
        // Still "busy" after the animation should be over: plain activate.
        assert_eq!(claim(&mut busy, 1, t0 + Duration::from_millis(1000)), Claim::Fallback);
        // A hung job never blocks the icon beyond the TTL.
        assert_eq!(claim(&mut busy, 1, t0 + BUSY_TTL + Duration::from_millis(1)), Claim::Start);
        assert_eq!(busy.len(), 1);
    }

    use super::*;

    const WIN: Rf = Rf { l: 100.0, t: 100.0, r: 900.0, b: 700.0 };
    const ICON: Rf = Rf { l: 480.0, t: 1000.0, r: 520.0, b: 1040.0 };

    fn row(p: f32, y: f32) -> Option<(f32, f32, f32)> {
        Shape::at(WIN, ICON, p).row(y)
    }

    #[test]
    fn starts_as_the_window_and_ends_in_the_icon() {
        let (v, l, r) = row(0.0, 400.0).unwrap();
        assert!((v - 0.5).abs() < 0.01 && (l - 100.0).abs() < 0.5 && (r - 900.0).abs() < 0.5);
        assert!(row(0.0, 800.0).is_none());
        let (_, l, r) = row(1.0, 1020.0).unwrap();
        assert!((l - 480.0).abs() < 0.5 && (r - 520.0).abs() < 0.5);
        assert_eq!((opacity(0.0), opacity(1.0)), (255, 0));
    }

    #[test]
    fn mid_flight_sides_narrow_toward_the_dock() {
        let widths: Vec<f32> = (0..2000).filter_map(|y| row(0.5, y as f32).map(|(_, l, r)| r - l)).collect();
        assert!(widths.len() > 100);
        assert!(widths[0] > widths[widths.len() - 1] * 3.0);
        assert!(widths.windows(2).all(|w| w[1] <= w[0] + 0.01));
    }

    #[test]
    fn dock_on_top_is_the_mirror_image() {
        let (v, l, r) = row(0.4, 650.0).unwrap();
        let (v2, l2, r2) = Shape::at(WIN.flip(), ICON.flip(), 0.4).row(-650.0).unwrap();
        assert!((v - (1.0 - v2)).abs() < 1e-4 && (l - l2).abs() < 1e-3 && (r - r2).abs() < 1e-3);
    }

    #[test]
    fn eases_hit_their_ends_and_never_go_back() {
        assert!((bezier((0.25, 0.1, 0.25, 1.0), 0.5) - 0.8024).abs() < 2e-3); // CSS `ease`
        for c in [PINCH, POUR, RESTORE_EASE] {
            assert!(bezier(c, 0.0).abs() < 1e-4 && (bezier(c, 1.0) - 1.0).abs() < 1e-4);
            let v: Vec<f32> = (0..=100).map(|i| bezier(c, i as f32 / 100.0)).collect();
            assert!(v.windows(2).all(|w| w[1] >= w[0] - 1e-5));
        }
        // Something moves between every 1 % step: no stall mid-way.
        let mut prev = Shape::at(WIN, ICON, 0.0);
        for k in 1..=100 {
            let s = Shape::at(WIN, ICON, k as f32 / 100.0);
            assert!((s.near - prev.near).abs() + (s.far - prev.far).abs() + 800.0 * (s.pinch(0.9) - prev.pinch(0.9)).abs() > 0.05);
            prev = s;
        }
    }

    #[test]
    fn pixels_mix_premultiply_and_mip() {
        assert_eq!(mix(0xFF00_0000, 0xFFFF_FFFF, 128), 0xFF7F_7F7F);
        assert_eq!(premultiply(0xFF80_4020, 0.5), 0x7F40_2010);
        let px = (0..32 * 32).map(|i| if (i % 32 + i / 32) % 2 == 0 { 0xFF00_0000 } else { 0xFFFF_FFFF }).collect();
        let snap = Snap::new(32, 32, px);
        assert_eq!(snap.levels.iter().map(|l| l.w).collect::<Vec<_>>(), vec![32, 16, 8]);
        assert!(snap.levels[1].px.iter().all(|&p| p == 0xFF7F_7F7F));
        // Squeezed 8x the checkerboard reads grey (no shimmer); a half-covered edge gets half alpha.
        let mut line = vec![0u32; 16];
        draw_row(&snap, &mut line, 0.5, 4.0, 12.0, 8.0, 1.0);
        assert!(line[5..11].iter().all(|&p| (0x70..=0x90).contains(&(p & 0xFF))));
        let mut line = vec![0u32; 8];
        draw_row(&snap, &mut line, 0.5, 2.5, 6.0, 1.0, 1.0);
        assert_eq!((line[1], line[2] >> 24), (0, 0x7F));
        assert!(snap.fits(Rf { l: 0.0, t: 0.0, r: 33.0, b: 31.0 }) && !snap.fits(Rf { l: 0.0, t: 0.0, r: 64.0, b: 32.0 }));
    }

    /// Per-frame cost at 1920x1032 into a 40 px icon, on a window never shown.
    /// `cargo test --release frame_cost -- --ignored --nocapture`
    #[test]
    #[ignore = "benchmark"]
    fn frame_cost() {
        let win = Rf { l: 0.0, t: 0.0, r: 1920.0, b: 1032.0 };
        let icon = Rf { l: 940.0, t: 1040.0, r: 980.0, b: 1080.0 };
        let px = (0..1920 * 1032).map(|i| 0xFF00_0000 | (i as u32 * 2654435761)).collect();
        let funnel = Funnel::new(win, icon, Arc::new(Snap::new(1920, 1032, px))).unwrap();
        let (n, start) = (120, Instant::now());
        for k in 0..n {
            funnel.frame(k as f32 / n as f32);
        }
        println!("WARP avg frame {:.2} ms", start.elapsed().as_secs_f64() * 1000.0 / n as f64);
    }

    /// Minimizes a throw-away window into a fake icon at the bottom centre and restores it.
    #[test]
    #[ignore = "draws on the real desktop"]
    fn live_demo() {
        unsafe {
            let (sw, sh) = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
            let text = w!("Liquid Glass Warp demo\r\n\r\nThe quick brown fox jumps over the lazy dog. 0123456789");
            let h = CreateWindowExW(WINDOW_EX_STYLE(0), w!("EDIT"), text, WS_OVERLAPPEDWINDOW | WINDOW_STYLE(ES_MULTILINE as u32),
                sw / 2 - 500, sh / 2 - 400, 1000, 700, None, None, None, None).unwrap();
            let _ = ShowWindow(h, SW_SHOWNORMAL);
            let wait = |ms| { let end = Instant::now() + Duration::from_millis(ms); while Instant::now() < end { pump(); std::thread::sleep(Duration::from_millis(5)); } };
            wait(800);
            let icon = RECT { left: sw / 2 - 20, top: sh - 60, right: sw / 2 + 20, bottom: sh - 20 };
            println!("DEMO minimize at {:?}", std::time::SystemTime::now());
            activate(h, true, Some(icon));
            wait(1500);
            assert!(IsIconic(h).as_bool());
            println!("DEMO restore");
            activate(h, false, Some(icon));
            wait(1500);
            assert!(!IsIconic(h).as_bool());
            let _ = DestroyWindow(h);
        }
    }

}

#[cfg(test)]
mod external {
    use super::*;
    /// Minimize + restore a window of ANOTHER process titled "GenieTest" (start it first).
    #[test]
    #[ignore = "needs an external GenieTest window"]
    fn external_window() {
        unsafe {
            let title: Vec<u16> = std::env::var("GENIE_TITLE").unwrap_or("GenieTest".into()).encode_utf16().chain(Some(0)).collect();
            let h = FindWindowW(None, windows::core::PCWSTR(title.as_ptr())).expect("test window");
            let (sw, sh) = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
            let icon = RECT { left: sw / 2 - 20, top: sh - 60, right: sw / 2 + 20, bottom: sh - 20 };
            let _ = SetForegroundWindow(h);
            std::thread::sleep(Duration::from_millis(500));
            activate(h, true, Some(icon));
            std::thread::sleep(Duration::from_millis(1500));
            println!("EXT after minimize iconic={}", IsIconic(h).as_bool());
            activate(h, false, Some(icon));
            std::thread::sleep(Duration::from_millis(1500));
            println!("EXT after restore iconic={} visible={}", IsIconic(h).as_bool(), IsWindowVisible(h).as_bool());
        }
    }
}
