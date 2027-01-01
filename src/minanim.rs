//! Minimize from the title bar (or Win+Down, or any app) flies into the window's dock button.
//!
//! Windows' own minimize animation flies toward its hidden taskbar and is not seen. On
//! EVENT_SYSTEM_MINIMIZESTART for a window the dock shows, a DWM thumbnail of that window (DWM
//! keeps the last picture of minimized windows) is drawn in a click-through top-most overlay and
//! its rectangle animated from the window's place into the button: composited by DWM on the GPU,
//! frame-paced by DwmFlush, no capture. Styles (config `min_anim`): genie (narrows first, then
//! drops into the button), scale (shrinks straight in), fade (sinks and fades in place), none.

use std::sync::atomic::{AtomicIsize, AtomicU32, AtomicUsize, Ordering};
use std::time::Instant;

use windows::core::w;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::{CreateSolidBrush, GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Accessibility::{SetWinEventHook, HWINEVENTHOOK};
use windows::Win32::UI::WindowsAndMessaging::*;

/// Index into `config::MIN_ANIMS`.
static STYLE: AtomicUsize = AtomicUsize::new(0);
/// Duration, ms.
static MS: AtomicU32 = AtomicU32::new(320);

/// Window classes the dock never animates or restyles: Windows' own animations stay.
/// Their content is drawn by the GPU into child windows, and those stay blank once the top window
/// is layered (even after the style is taken away again). To add an app, add its class here.
const UNTOUCHED: &[&str] = &[
    "UnityContainerWndClass", // Unity Editor: the main window and its floating panels
];

/// Whether `h` is one of the `UNTOUCHED` windows.
pub fn untouched(h: HWND) -> bool {
    let mut b = [0u16; 128];
    let n = unsafe { GetClassNameW(h, &mut b) }.max(0) as usize;
    let class = String::from_utf16_lossy(&b[..n]);
    UNTOUCHED.iter().any(|c| c.eq_ignore_ascii_case(&class))
}

/// Follow the config (called whenever it is applied).
pub fn configure(style: usize, ms: f32, drag: usize) {
    STYLE.store(style, Ordering::Relaxed);
    DRAG_STYLE.store(drag, Ordering::Relaxed);
    MS.store((ms * 0.8).clamp(160.0, 700.0) as u32, Ordering::Relaxed);
}

/// Start watching minimizes (once).
pub fn start() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        // The GPU wobble's first-time work, off the first drag.
        let _ = std::thread::Builder::new().name("cloth-warm".into()).spawn(|| {
            unsafe {
                let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
            }
            crate::cloth::host();
        });
        // Repair windows a previous run left invisible, then keep an eye out (a safety net only:
        // this run's own hides are put back by `Hidden`, so every few seconds is enough).
        let _ = std::thread::Builder::new().name("unhide".into()).spawn(|| loop {
            unhide_strays();
            std::thread::sleep(std::time::Duration::from_secs(3));
        });
        let _ = std::thread::Builder::new().name("minanim".into()).spawn(|| unsafe {
            let f = WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS;
            let hook = || {
                [
                    SetWinEventHook(EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZESTART, None, Some(on_minimize), 0, 0, f),
                    SetWinEventHook(EVENT_SYSTEM_MOVESIZESTART, EVENT_SYSTEM_MOVESIZEEND, None, Some(on_drag), 0, 0, f),
                    SetWinEventHook(EVENT_OBJECT_DESTROY, EVENT_OBJECT_HIDE, None, Some(on_gone), 0, 0, f),
                    SetWinEventHook(EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_LOCATIONCHANGE, None, Some(on_moved), 0, 0, f),
                ]
            };
            let mut hooks = Some(hook());
            // The mouse hook gets a thread that does nothing else: Windows holds every mouse move
            // until a low-level hook answers, so a busy hook thread freezes the pointer. It is
            // installed only while a close or drag animation is on (checked on a 1 s timer, so a
            // settings change takes effect): otherwise every click system-wide would pass through it.
            let _ = std::thread::Builder::new().name("mousehook".into()).spawn(|| {
                let mut hook: Option<HHOOK> = None;
                let _ = SetTimer(None, 0, 1000, None);
                let mut m = MSG::default();
                loop {
                    let want = !crate::game_paused() && ENABLED.load(Ordering::Relaxed) && (CLOSE_STYLE.load(Ordering::Relaxed) < 3 || DRAG_STYLE.load(Ordering::Relaxed) < 3);
                    match (want, hook) {
                        (true, None) => hook = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_ll), GetModuleHandleW(None).ok().map(|m| m.into()), 0).ok(),
                        (false, Some(h)) => {
                            let _ = UnhookWindowsHookEx(h);
                            hook = None;
                        }
                        _ => {}
                    }
                    if !GetMessageW(&mut m, None, 0, 0).as_bool() {
                        break;
                    }
                    let _ = DispatchMessageW(&m);
                }
            });
            // Off while a game runs (looked at once a second): every mouse move is a location change.
            let _ = SetTimer(None, 0, 1000, None);
            let mut m = MSG::default();
            while GetMessageW(&mut m, None, 0, 0).as_bool() {
                let _ = DispatchMessageW(&m);
                match (crate::game_paused(), &hooks) {
                    (true, Some(h)) => {
                        for h in h {
                            let _ = windows::Win32::UI::Accessibility::UnhookWinEvent(*h);
                        }
                        hooks = None;
                    }
                    (false, None) => hooks = Some(hook()),
                    _ => {}
                }
            }
        });
    });
}

unsafe extern "system" fn on_minimize(_: HWINEVENTHOOK, event: u32, hwnd: HWND, id_object: i32, _: i32, _: u32, _: u32) {
    if id_object != 0 || STYLE.load(Ordering::Relaxed) >= 3 || !ENABLED.load(Ordering::Relaxed) {
        return;
    }
    // Restores are the dock's (`genie`, on a click): Windows has already shown the window by
    // MINIMIZEEND, so one here would play the window twice.
    if event == EVENT_SYSTEM_MINIMIZEEND || DOCK_ANIM.lock().unwrap_or_else(|e| e.into_inner()).is_some_and(|(h, at)| h == hwnd.0 as isize && at.elapsed().as_millis() < 600) {
        return;
    }
    if untouched(hwnd) {
        return;
    }
    let Some(target) = crate::details::min_rect_of(hwnd) else { return };
    let Some(from) = restored_rect(hwnd) else { return };
    let h = hwnd.0 as isize;
    let _ = std::thread::Builder::new().name("minimize".into()).spawn(move || animate(HWND(h as _), from, target));
}

/// The window the dock itself animates (minimize / restore on a click), and when.
static DOCK_ANIM: std::sync::Mutex<Option<(isize, Instant)>> = std::sync::Mutex::new(None);

pub fn dock_animates(h: HWND) {
    *DOCK_ANIM.lock().unwrap_or_else(|e| e.into_inner()) = Some((h.0 as isize, Instant::now()));
}

/// Where the window was before it minimized: its maximized work area or its normal rect.
fn restored_rect(hwnd: HWND) -> Option<RECT> {
    unsafe {
        let mut wp = WINDOWPLACEMENT { length: std::mem::size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
        GetWindowPlacement(hwnd, &mut wp).ok()?;
        let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(mon, &mut mi);
        if wp.flags.0 & WPF_RESTORETOMAXIMIZED.0 != 0 || IsZoomed(hwnd).as_bool() {
            return Some(mi.rcWork);
        }
        // rcNormalPosition is in work-area coordinates.
        let r = wp.rcNormalPosition;
        let (dx, dy) = (mi.rcWork.left - mi.rcMonitor.left, mi.rcWork.top - mi.rcMonitor.top);
        Some(RECT { left: r.left + dx, top: r.top + dy, right: r.right + dx, bottom: r.bottom + dy })
    }
}

/// The thumbnail's rectangle at progress `t` (0..1) for `style`.
pub fn frame(style: usize, from: RECT, to: RECT, t: f32) -> (RECT, u8) {
    let lerp = |a: i32, b: i32, k: f32| (a as f32 + (b - a) as f32 * k).round() as i32;
    let ease_in = |k: f32| k * k * k;
    match style {
        // Genie: the window narrows toward the button's width first, then drops into it.
        0 => {
            let kx = 1.0 - (1.0 - t).powi(2);
            let ky = ease_in(t);
            let (cx0, cx1) = ((from.left + from.right) / 2, (to.left + to.right) / 2);
            let (w0, w1) = (from.right - from.left, to.right - to.left);
            let cx = lerp(cx0, cx1, kx);
            let w = lerp(w0, w1, kx);
            let top = lerp(from.top, to.top, ky);
            let bottom = lerp(from.bottom, to.bottom, (ky * 0.6 + kx * 0.4).min(1.0));
            (RECT { left: cx - w / 2, top, right: cx + w / 2, bottom: bottom.max(top + 4) }, (255.0 * (1.0 - 0.6 * t * t)) as u8)
        }
        // Scale: straight into the button, accelerating.
        1 => {
            let k = ease_in(t) * 0.7 + t * 0.3;
            (RECT { left: lerp(from.left, to.left, k), top: lerp(from.top, to.top, k), right: lerp(from.right, to.right, k), bottom: lerp(from.bottom, to.bottom, k) }, (255.0 * (1.0 - 0.5 * t)) as u8)
        }
        // Fade: sinks a little and fades out in place.
        _ => {
            let s = 1.0 - 0.08 * t;
            let (cx, cy) = ((from.left + from.right) as f32 / 2.0, (from.top + from.bottom) as f32 / 2.0 + 40.0 * t);
            let (hw, hh) = ((from.right - from.left) as f32 * s / 2.0, (from.bottom - from.top) as f32 * s / 2.0);
            (RECT { left: (cx - hw) as i32, top: (cy - hh) as i32, right: (cx + hw) as i32, bottom: (cy + hh) as i32 }, (255.0 * (1.0 - t)) as u8)
        }
    }
}

unsafe extern "system" fn overlay_proc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe { DefWindowProcW(h, m, wp, lp) }
}

fn animate(src: HWND, from: RECT, to: RECT) {
    unsafe {
        let Some((ov, vx, vy)) = overlay() else { return };
        let Ok(thumb) = DwmRegisterThumbnail(ov, src) else {
            let _ = DestroyWindow(ov);
            return;
        };
        let off = |r: RECT| RECT { left: r.left - vx, top: r.top - vy, right: r.right - vx, bottom: r.bottom - vy };
        let (from, to) = (off(from), off(to));
        let style = STYLE.load(Ordering::Relaxed);
        let set = |r: RECT, a: u8| {
            let p = DWM_THUMBNAIL_PROPERTIES {
                dwFlags: DWM_TNP_RECTDESTINATION | DWM_TNP_VISIBLE | DWM_TNP_OPACITY | DWM_TNP_SOURCECLIENTAREAONLY,
                rcDestination: r,
                opacity: a,
                fVisible: true.into(),
                fSourceClientAreaOnly: false.into(),
                ..Default::default()
            };
            let _ = DwmUpdateThumbnailProperties(thumb, &p);
        };
        set(from, 255);
        let _ = ShowWindow(ov, SW_SHOWNOACTIVATE);
        let ms = MS.load(Ordering::Relaxed) as f32;
        let t0 = Instant::now();
        loop {
            let t = (t0.elapsed().as_secs_f32() * 1000.0 / ms).min(1.0);
            let (r, a) = frame(style, from, to, t);
            set(r, a);
            let _ = DwmFlush();
            if t >= 1.0 {
                break;
            }
        }
        let _ = DwmUnregisterThumbnail(thumb);
        let _ = DestroyWindow(ov);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_style_starts_on_the_window_and_genie_scale_end_on_the_button() {
        let from = RECT { left: 100, top: 100, right: 900, bottom: 700 };
        let to = RECT { left: 480, top: 1380, right: 520, bottom: 1420 };
        for s in 0..3 {
            assert_eq!(frame(s, from, to, 0.0).0, from, "style {s}");
        }
        for s in 0..2 {
            assert_eq!(frame(s, from, to, 1.0).0, to, "style {s}");
        }
        assert_eq!(frame(2, from, to, 1.0).1, 0); // fade ends invisible
    }
}

/// A click-through top-most window over the whole virtual screen, black keyed out: only the DWM
/// thumbnails drawn into it show. Returns it and the virtual screen's origin.
fn overlay() -> Option<(HWND, i32, i32)> {
    unsafe {
        let inst = GetModuleHandleW(None).ok()?;
        let class = w!("LiqWinMinAnim");
        static REG: std::sync::Once = std::sync::Once::new();
        REG.call_once(|| {
            let wc = WNDCLASSW { lpfnWndProc: Some(overlay_proc), hInstance: inst.into(), lpszClassName: class, hbrBackground: CreateSolidBrush(COLORREF(0)), ..Default::default() };
            RegisterClassW(&wc);
        });
        let (vx, vy, vw, vh) = (GetSystemMetrics(SM_XVIRTUALSCREEN), GetSystemMetrics(SM_YVIRTUALSCREEN), GetSystemMetrics(SM_CXVIRTUALSCREEN), GetSystemMetrics(SM_CYVIRTUALSCREEN));
        let ex = WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
        let ov = CreateWindowExW(ex, class, w!(""), WS_POPUP, vx, vy, vw, vh, None, None, Some(inst.into()), None).ok()?;
        let _ = SetLayeredWindowAttributes(ov, COLORREF(0), 0, LWA_COLORKEY);
        Some((ov, vx, vy))
    }
}

/// Another app's window made (almost) invisible while its DWM thumbnail stands in for it: a
/// thumbnail keeps showing the window at full opacity. Undone by `restore`. Several animations
/// may hide the same window at once (a drag that starts while the last one still settles): the
/// original style is kept once per window and put back when the last of them ends.
struct Hidden {
    h: HWND,
}

/// Per hidden window: its original extended style, its own layered key/alpha/flags when it was
/// layered already, and how many animations hide it now.
type Saved = (isize, Option<(COLORREF, u8, LAYERED_WINDOW_ATTRIBUTES_FLAGS)>, u32);
static HIDDEN: std::sync::Mutex<Option<std::collections::HashMap<isize, Saved>>> = std::sync::Mutex::new(None);

impl Hidden {
    fn new(h: HWND) -> Option<Hidden> {
        // The callers skip these already: the last guard for the next caller.
        if untouched(h) {
            return None;
        }
        let mut g = HIDDEN.lock().unwrap_or_else(|e| e.into_inner());
        let map = g.get_or_insert_with(Default::default);
        if let Some(e) = map.get_mut(&(h.0 as isize)) {
            e.2 += 1;
            return Some(Hidden { h });
        }
        unsafe {
            let ex = GetWindowLongPtrW(h, GWL_EXSTYLE);
            let layered = ex & WS_EX_LAYERED.0 as isize != 0;
            let prev = if layered {
                // Per-pixel (UpdateLayeredWindow) windows have no attributes to put back: leave them.
                let (mut k, mut a, mut f) = (COLORREF(0), 0u8, LAYERED_WINDOW_ATTRIBUTES_FLAGS(0));
                GetLayeredWindowAttributes(h, Some(&mut k), Some(&mut a), Some(&mut f)).ok()?;
                // Left nearly invisible by an earlier run of the dock: its real look is opaque.
                if f.0 & LWA_ALPHA.0 != 0 && a == 1 {
                    a = 255;
                }
                Some((k, a, f))
            } else {
                SetWindowLongPtrW(h, GWL_EXSTYLE, ex | WS_EX_LAYERED.0 as isize);
                // Another integrity level refuses quietly.
                if GetWindowLongPtrW(h, GWL_EXSTYLE) & WS_EX_LAYERED.0 as isize == 0 {
                    return None;
                }
                None
            };
            if SetLayeredWindowAttributes(h, COLORREF(0), 1, LWA_ALPHA).is_err() {
                put_back(h, ex, prev);
                return None;
            }
            map.insert(h.0 as isize, (ex, prev, 1));
        }
        Some(Hidden { h })
    }

    /// Shows the window again (what dropping it does, named where the moment matters).
    fn restore(self) {}
}

/// On drop, so a panicking animation cannot leave the window invisible.
impl Drop for Hidden {
    fn drop(&mut self) {
        let mut g = HIDDEN.lock().unwrap_or_else(|e| e.into_inner());
        let Some(map) = g.as_mut() else { return };
        let key = self.h.0 as isize;
        let Some(e) = map.get_mut(&key) else { return };
        e.2 -= 1;
        if e.2 == 0 {
            let (ex, prev, _) = map.remove(&key).unwrap();
            put_back(self.h, ex, prev);
        }
    }
}

fn put_back(h: HWND, ex: isize, prev: Option<(COLORREF, u8, LAYERED_WINDOW_ATTRIBUTES_FLAGS)>) {
    unsafe {
        match prev {
            Some((k, a, f)) => {
                let _ = SetLayeredWindowAttributes(h, k, a, f);
            }
            // It stays layered, fully opaque: taking the style away makes the app repaint its
            // whole window, which shows as a blank flash / jump right where the animation lands.
            None => {
                let _ = ex;
                let _ = SetLayeredWindowAttributes(h, COLORREF(0), 255, LWA_ALPHA);
            }
        }
    }
}

/// Windows of other apps left at alpha 1 (by a dock that crashed or was killed mid-animation, or
/// the old double-hide bug) and not hidden by an animation now: made opaque again.
fn unhide_strays() {
    unsafe extern "system" fn each(h: HWND, _: LPARAM) -> windows::core::BOOL {
        unsafe {
            if GetWindowLongPtrW(h, GWL_EXSTYLE) & WS_EX_LAYERED.0 as isize != 0 && other_process(h) {
                let (mut k, mut a, mut f) = (COLORREF(0), 0u8, LAYERED_WINDOW_ATTRIBUTES_FLAGS(0));
                if GetLayeredWindowAttributes(h, Some(&mut k), Some(&mut a), Some(&mut f)).is_ok() && f.0 & LWA_ALPHA.0 != 0 && a == 1 {
                    let busy = HIDDEN.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|m| m.contains_key(&(h.0 as isize)));
                    if !busy {
                        let _ = SetLayeredWindowAttributes(h, k, 255, f);
                    }
                }
            }
        }
        true.into()
    }
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(0));
    }
}
/// Index into `config::DRAG_ANIMS`.
static DRAG_STYLE: AtomicUsize = AtomicUsize::new(0);
/// The window being dragged now (0: none).
static DRAGGING: AtomicIsize = AtomicIsize::new(0);
/// Counts drag starts: a wobble that ends late (still settling while the same window is dragged
/// again) must not clear the newer drag's `DRAGGING`.
static DRAG_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

unsafe extern "system" fn on_drag(_: HWINEVENTHOOK, event: u32, hwnd: HWND, id_object: i32, _: i32, _: u32, _: u32) {
    if id_object != 0 {
        return;
    }
    if event == EVENT_SYSTEM_MOVESIZEEND {
        let _ = DRAGGING.compare_exchange(hwnd.0 as isize, 0, Ordering::Relaxed, Ordering::Relaxed);
        return;
    }
    let style = DRAG_STYLE.load(Ordering::Relaxed);
    if style >= 3 || !ENABLED.load(Ordering::Relaxed) || unsafe { GetAncestor(hwnd, GA_ROOT) } != hwnd || untouched(hwnd) {
        return;
    }
    // One at a time.
    if DRAGGING.compare_exchange(0, hwnd.0 as isize, Ordering::Relaxed, Ordering::Relaxed).is_err() {
        return;
    }
    let h = hwnd.0 as isize;
    let gen = DRAG_GEN.fetch_add(1, Ordering::Relaxed) + 1;
    let _ = std::thread::Builder::new().name("wobble".into()).spawn(move || {
        wobble(HWND(h as _), style);
        if DRAG_GEN.load(Ordering::Relaxed) == gen {
            let _ = DRAGGING.compare_exchange(h, 0, Ordering::Relaxed, Ordering::Relaxed);
        }
    });
}

/// Whether the drag of `h`, begun at `since`, is still held. The end event can get lost (a hung or
/// elevated app): Windows' own "in a move loop" flag is asked too, or the window would stay hidden
/// and follow the pointer forever.
fn still_dragged(h: HWND, since: Instant) -> bool {
    if DRAGGING.load(Ordering::Relaxed) != h.0 as isize {
        return false;
    }
    if since.elapsed().as_millis() < 300 {
        return true;
    }
    unsafe {
        let mut g = GUITHREADINFO { cbSize: std::mem::size_of::<GUITHREADINFO>() as u32, ..Default::default() };
        let thread = GetWindowThreadProcessId(h, None);
        // Unknown: trust the event.
        GetGUIThreadInfo(thread, &mut g).is_err() || g.flags.0 & GUI_INMOVESIZE.0 != 0
    }
}

/// Horizontal strips the dragged window is cut into. Strips (not a grid of tiles) keep every line
/// of the window whole: no stair-steps, and few thumbnails to move each frame.
const STRIPS: usize = 48;

/// After the release: stiff and nearly critically damped, so the window lands at once (~0.2 s)
/// instead of swinging on for a second or more.
const SETTLE: (f32, f32, f32) = (2600.0, 2600.0, 95.0);

/// Spring stiffness at the grabbed point and far from it, and damping, per drag style:
/// wobbly (cloth: soft far edge), jelly (bouncier), elastic (stiff, quick).
pub fn drag_params(style: usize) -> (f32, f32, f32) {
    match style {
        0 => (1100.0, 120.0, 10.0),
        1 => (900.0, 75.0, 5.0),
        _ => (1600.0, 340.0, 22.0),
    }
}

/// One step of the springs: every node pulled toward its rest place, stiffer near the grabbed
/// point. Distance is measured in window sizes (`size`), the height counting most: the rows far
/// from the grab lag, a row swings as a whole.
pub fn mesh_step(pos: &mut [(f32, f32)], vel: &mut [(f32, f32)], rest: &[(f32, f32)], grab: (f32, f32), size: (f32, f32), params: (f32, f32, f32), dt: f32) {
    let (kn, kf, c) = params;
    for i in 0..pos.len() {
        let (dx, dy) = ((rest[i].0 - grab.0) / (size.0 * 2.5).max(1.0), (rest[i].1 - grab.1) / size.1.max(1.0));
        let d = (dx * dx + dy * dy).sqrt().min(1.0);
        let k = kn + (kf - kn) * d.sqrt();
        // Implicit in the spring: stable for any stiffness and frame time.
        let damp = 1.0 + c * dt + k * dt * dt;
        for (p, v, r) in [(&mut pos[i].0, &mut vel[i].0, rest[i].0), (&mut pos[i].1, &mut vel[i].1, rest[i].1)] {
            *v = (*v + k * (r - *p) * dt) / damp;
            *p += *v * dt;
        }
    }
}

/// Rest places of the strip corners: (left, right) of every row edge from the top.
fn strip_rest(left: f32, top: f32, w: f32, h: f32) -> Vec<(f32, f32)> {
    let mut v = Vec::with_capacity(2 * (STRIPS + 1));
    for j in 0..=STRIPS {
        let y = top + h * j as f32 / STRIPS as f32;
        v.push((left, y));
        v.push((left + w, y));
    }
    v
}

/// Where the pointer holds the dragged window, from the window's corner.
struct Grab {
    at: (f32, f32),
    seen: ((i32, i32), (i32, i32)),
    since: Instant,
}

impl Grab {
    /// `cur` and `win` (pointer, window corner) read at the same moment: any time between them is
    /// an offset the drawn window keeps until it is let go.
    fn new(cur: (i32, i32), win: (i32, i32)) -> Grab {
        Grab { at: ((cur.0 - win.0) as f32, (cur.1 - win.1) as f32), seen: (cur, win), since: Instant::now() }
    }

    /// Once pointer and window have both rested, the real window has caught up: hold it exactly there.
    fn follow(&mut self, cur: (i32, i32), win: (i32, i32), now: Instant) {
        if self.seen != (cur, win) {
            (self.seen, self.since) = ((cur, win), now);
        } else if now.duration_since(self.since).as_millis() >= 60 {
            self.at = ((cur.0 - win.0) as f32, (cur.1 - win.1) as f32);
        }
    }
}

/// While `src` is dragged it is hidden and drawn as STRIPS DWM thumbnail strips whose corners lag
/// behind on springs, so it ripples like cloth; on release it settles, then the real window comes
/// back. A resize (or a snap) ends it at once.
fn wobble(src: HWND, style: usize) {
    if cloth_wobble(src, style) {
        return;
    }
    wobble_strips(src, style);
}

/// The window's visible frame (without the invisible resize borders) in screen pixels.
fn frame_bounds(h: HWND) -> Option<RECT> {
    let mut r = RECT::default();
    unsafe { DwmGetWindowAttribute(h, DWMWA_EXTENDED_FRAME_BOUNDS, &mut r as *mut _ as _, std::mem::size_of::<RECT>() as u32).ok()? };
    (r.right > r.left && r.bottom > r.top).then_some(r)
}

/// The smooth wobble: the window captured live and drawn as a GPU mesh (`cloth`). False when it
/// could not start (then the strips take over); true once it ran, or had nothing to do.
fn cloth_wobble(src: HWND, style: usize) -> bool {
    use crate::cloth::grid;
    unsafe {
        if IsZoomed(src).as_bool() {
            return true;
        }
        let (Some(f0), mut wr0) = (frame_bounds(src), RECT::default()) else { return false };
        if GetWindowRect(src, &mut wr0).is_err() {
            return false;
        }
        // Before the capture is set up: that takes long enough for the pointer to run ahead.
        let mut cur = POINT::default();
        let _ = GetCursorPos(&mut cur);
        // Frame bounds from the window rect, later, without asking DWM every frame.
        let (fx, fy) = (f0.left - wr0.left, f0.top - wr0.top);
        let (w0, h0) = ((f0.right - f0.left) as f32, (f0.bottom - f0.top) as f32);
        let (vx, vy) = (GetSystemMetrics(SM_XVIRTUALSCREEN), GetSystemMetrics(SM_YVIRTUALSCREEN));
        let started = Instant::now();
        let Some(mut cloth) = crate::cloth::lease() else { return false };
        if !cloth.begin(src, ((fx, fy), (f0.right - f0.left, f0.bottom - f0.top))) {
            return false;
        }
        let mut grab = Grab::new((cur.x, cur.y), (f0.left, f0.top));
        let me = src.0 as isize;
        let rest_now = || -> Vec<(f32, f32)> {
            let mut r = RECT::default();
            let _ = GetWindowRect(src, &mut r);
            grid((r.left + fx - vx) as f32, (r.top + fy - vy) as f32, w0, h0)
        };
        // The first picture, before the window is hidden (a short wait; the drag may end first).
        let t0 = Instant::now();
        while !cloth.poll() {
            if t0.elapsed().as_millis() > 400 || DRAGGING.load(Ordering::Relaxed) != me {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(4));
        }
        let mut pos = rest_now();
        crate::popup::dbg_log(&format!("cloth: ready in {} ms", started.elapsed().as_millis()));
        cloth.draw(&pos, 1.0);
        let Some(hidden) = Hidden::new(src) else { return true };
        let params = drag_params(style);
        let began = Instant::now();
        let mut vel = vec![(0.0f32, 0.0f32); pos.len()];
        let mut last = Instant::now();
        let mut released: Option<Instant> = None;
        loop {
            let mut r = RECT::default();
            if GetWindowRect(src, &mut r).is_err() || (r.right - r.left - (wr0.right - wr0.left)).abs() > 2 || (r.bottom - r.top - (wr0.bottom - wr0.top)).abs() > 2 {
                break;
            }
            if released.is_none() && !still_dragged(src, began) {
                released = Some(Instant::now());
            }
            // While held, follow the pointer itself (the window's rect lags behind its app).
            let rest = if released.is_none() {
                let _ = GetCursorPos(&mut cur);
                grab.follow((cur.x, cur.y), (r.left + fx, r.top + fy), Instant::now());
                grid(cur.x as f32 - grab.at.0 - vx as f32, cur.y as f32 - grab.at.1 - vy as f32, w0, h0)
            } else {
                rest_now()
            };
            let g = (rest[0].0 + grab.at.0, rest[0].1 + grab.at.1);
            let dt = last.elapsed().as_secs_f32().clamp(0.001, 1.0 / 30.0);
            last = Instant::now();
            mesh_step(&mut pos, &mut vel, &rest, g, (w0 * 0.45, h0), if released.is_some() { SETTLE } else { params }, dt);
            // The window goes on living while it is dragged (video, scrolling text).
            cloth.poll();
            cloth.draw(&pos, 1.0);
            if let Some(t) = released {
                let still = pos.iter().zip(&rest).all(|(p, q)| (p.0 - q.0).abs() < 0.5 && (p.1 - q.1).abs() < 0.5) && vel.iter().all(|v| v.0.abs() + v.1.abs() < 6.0);
                if still || t.elapsed().as_secs_f32() > 0.3 {
                    break;
                }
            }
        }
        // Land exactly on the window, show it under the last frame, then let go.
        cloth.draw(&rest_now(), 1.0);
        hidden.restore();
        let _ = DwmFlush();
        let _ = DwmFlush();
        drop(cloth);
        true
    }
}

/// Fallback wobble: DWM thumbnail strips (no capture needed).
fn wobble_strips(src: HWND, style: usize) {
    unsafe {
        let mut r0 = RECT::default();
        if GetWindowRect(src, &mut r0).is_err() || IsZoomed(src).as_bool() {
            return;
        }
        let Some((ov, vx, vy)) = overlay() else { return };
        let mut thumbs = Vec::new();
        for _ in 0..STRIPS {
            match DwmRegisterThumbnail(ov, src) {
                Ok(t) => thumbs.push(t),
                Err(_) => break,
            }
        }
        let cleanup = |thumbs: &[isize]| {
            for t in thumbs {
                let _ = DwmUnregisterThumbnail(*t);
            }
            let _ = DestroyWindow(ov);
        };
        let size = thumbs.first().and_then(|t| DwmQueryThumbnailSourceSize(*t).ok()).unwrap_or_default();
        if thumbs.len() < STRIPS || size.cx <= 0 || size.cy <= 0 {
            cleanup(&thumbs);
            return;
        }
        let (w0, h0) = ((r0.right - r0.left) as f32, (r0.bottom - r0.top) as f32);
        let mut cur = POINT::default();
        let _ = GetCursorPos(&mut cur);
        let mut grab = Grab::new((cur.x, cur.y), (r0.left, r0.top));
        let rest_of = |r: &RECT| strip_rest((r.left - vx) as f32, (r.top - vy) as f32, w0, h0);
        let mut pos = rest_of(&r0);
        let mut vel = vec![(0.0f32, 0.0f32); pos.len()];
        let draw = |pos: &[(f32, f32)]| {
            for j in 0..STRIPS {
                let (a, b, c, d) = (pos[2 * j], pos[2 * j + 1], pos[2 * j + 2], pos[2 * j + 3]);
                let (l, rr) = (((a.0 + c.0) / 2.0).round() as i32, ((b.0 + d.0) / 2.0).round() as i32);
                let (t, bt) = (((a.1 + b.1) / 2.0).round() as i32, ((c.1 + d.1) / 2.0).round() as i32);
                let props = DWM_THUMBNAIL_PROPERTIES {
                    dwFlags: DWM_TNP_RECTDESTINATION | DWM_TNP_RECTSOURCE | DWM_TNP_VISIBLE | DWM_TNP_OPACITY | DWM_TNP_SOURCECLIENTAREAONLY,
                    // 1 px overlap below: no seam between strips.
                    rcDestination: RECT { left: l, top: t, right: rr.max(l + 1), bottom: bt.max(t + 1) + 1 },
                    rcSource: RECT { left: 0, top: size.cy * j as i32 / STRIPS as i32, right: size.cx, bottom: size.cy * (j as i32 + 1) / STRIPS as i32 },
                    opacity: 255,
                    fVisible: true.into(),
                    fSourceClientAreaOnly: false.into(),
                    ..Default::default()
                };
                let _ = DwmUpdateThumbnailProperties(thumbs[j], &props);
            }
        };
        draw(&pos);
        let _ = ShowWindow(ov, SW_SHOWNOACTIVATE);
        let _ = DwmFlush();
        let Some(hidden) = Hidden::new(src) else {
            cleanup(&thumbs);
            return;
        };
        let params = drag_params(style);
        let began = Instant::now();
        let mut last = Instant::now();
        let mut released: Option<Instant> = None;
        loop {
            let mut r = RECT::default();
            if GetWindowRect(src, &mut r).is_err() || (r.right - r.left - (r0.right - r0.left)).abs() > 2 || (r.bottom - r.top - (r0.bottom - r0.top)).abs() > 2 {
                break;
            }
            if released.is_none() && !still_dragged(src, began) {
                released = Some(Instant::now());
            }
            // While held, follow the pointer itself: the window's own rect only moves when its app
            // gets round to it, which made the mesh stutter.
            let rest = if released.is_none() {
                let mut cur = POINT::default();
                let _ = GetCursorPos(&mut cur);
                grab.follow((cur.x, cur.y), (r.left, r.top), Instant::now());
                strip_rest(cur.x as f32 - grab.at.0 - vx as f32, cur.y as f32 - grab.at.1 - vy as f32, w0, h0)
            } else {
                rest_of(&r)
            };
            let g = (rest[0].0 + grab.at.0, rest[0].1 + grab.at.1);
            let dt = last.elapsed().as_secs_f32().clamp(0.001, 1.0 / 30.0);
            last = Instant::now();
            mesh_step(&mut pos, &mut vel, &rest, g, (w0, h0), if released.is_some() { SETTLE } else { params }, dt);
            draw(&pos);
            let _ = DwmFlush();
            if let Some(t) = released {
                let still = pos.iter().zip(&rest).all(|(p, q)| (p.0 - q.0).abs() < 0.6 && (p.1 - q.1).abs() < 0.6) && vel.iter().all(|v| v.0.abs() + v.1.abs() < 8.0);
                if still || t.elapsed().as_secs_f32() > 0.3 {
                    break;
                }
            }
        }
        // Land exactly on the window, then show it under the last frame: no jump.
        let mut r = RECT::default();
        if GetWindowRect(src, &mut r).is_ok() {
            draw(&rest_of(&r));
            let _ = DwmFlush();
        }
        hidden.restore();
        let _ = DwmFlush();
        let _ = DwmFlush();
        cleanup(&thumbs);
    }
}

#[cfg(test)]
mod drag_tests {
    use super::*;

    #[test]
    fn untouched_windows_never_become_layered() {
        unsafe {
            let layered = |h: HWND| GetWindowLongPtrW(h, GWL_EXSTYLE) & WS_EX_LAYERED.0 as isize != 0;
            let class = w!("UnityContainerWndClass");
            let wc = WNDCLASSW { lpfnWndProc: Some(overlay_proc), lpszClassName: class, ..Default::default() };
            RegisterClassW(&wc);
            let unity = CreateWindowExW(WINDOW_EX_STYLE(0), class, w!(""), WS_POPUP, 0, 0, 10, 10, None, None, None, None).unwrap();
            let other = CreateWindowExW(WINDOW_EX_STYLE(0), w!("STATIC"), w!(""), WS_POPUP, 0, 0, 10, 10, None, None, None, None).unwrap();
            assert!(untouched(unity) && !untouched(other));
            assert!(Hidden::new(unity).is_none() && !layered(unity));
            // Every other app is still hidden behind its animation.
            assert!(Hidden::new(other).is_some() && layered(other));
            let _ = DestroyWindow(unity);
            let _ = DestroyWindow(other);
        }
    }

    #[test]
    fn a_panicking_animation_shows_its_window_again() {
        unsafe {
            let h = CreateWindowExW(WS_EX_LAYERED, w!("STATIC"), w!(""), WS_POPUP, 0, 0, 10, 10, None, None, None, None).unwrap();
            SetLayeredWindowAttributes(h, COLORREF(0), 200, LWA_ALPHA).unwrap();
            let alpha = || {
                let mut a = 0u8;
                GetLayeredWindowAttributes(h, None, Some(&mut a), None).unwrap();
                a
            };
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let (_a, _b) = (Hidden::new(h).unwrap(), Hidden::new(h).unwrap());
                assert_eq!(alpha(), 1);
                panic!("on purpose");
            }));
            assert_eq!(alpha(), 200);
            let _ = DestroyWindow(h);
        }
    }

    #[test]
    fn the_drawn_window_rests_on_the_real_one() {
        let ms = std::time::Duration::from_millis;
        // Read 40 px late: the offset stays while moving, and goes once both rest.
        let mut g = Grab::new((140, 20), (0, 0));
        let t = Instant::now();
        g.follow((300, 20), (200, 0), t);
        g.follow((300, 20), (200, 0), t + ms(30));
        assert_eq!(g.at, (140.0, 20.0));
        g.follow((300, 20), (200, 0), t + ms(70));
        assert_eq!(g.at, (100.0, 20.0));
    }

    #[test]
    fn strips_lag_far_from_the_grab_and_settle() {
        let rest0 = strip_rest(0.0, 0.0, 800.0, 600.0);
        let mut pos = rest0.clone();
        let mut vel = vec![(0.0, 0.0); pos.len()];
        // The window jumps 200 px right, grabbed at its title bar.
        let rest: Vec<(f32, f32)> = rest0.iter().map(|p| (p.0 + 200.0, p.1)).collect();
        let grab = (rest[0].0 + 400.0, 10.0);
        for _ in 0..3 {
            mesh_step(&mut pos, &mut vel, &rest, grab, (800.0, 600.0), drag_params(0), 1.0 / 120.0);
        }
        let n = pos.len();
        let lag = |i: usize| rest[i].0 - pos[i].0;
        assert!(lag(0) < lag(n - 2) - 10.0, "top {} bottom {}", lag(0), lag(n - 2)); // bottom lags more
        for _ in 0..3000 {
            mesh_step(&mut pos, &mut vel, &rest, grab, (800.0, 600.0), drag_params(0), 1.0 / 240.0);
        }
        assert!(pos.iter().zip(&rest).all(|(p, q)| (p.0 - q.0).abs() < 0.5 && (p.1 - q.1).abs() < 0.5));
        // A huge frame time stays stable.
        let mut pos2 = rest0.clone();
        let mut vel2 = vec![(0.0, 0.0); n];
        mesh_step(&mut pos2, &mut vel2, &rest, grab, (800.0, 600.0), drag_params(2), 0.5);
        assert!(pos2.iter().zip(&rest).all(|(p, q)| p.0.is_finite() && p.0 <= q.0 + 1.0)); // no overshoot blow-up
    }
}
// ------------------------------------------------------------------ close / maximize

/// Index into `config::CLOSE_ANIMS` / `config::MAX_ANIMS`.
static CLOSE_STYLE: AtomicUsize = AtomicUsize::new(0);
static MAX_STYLE: AtomicUsize = AtomicUsize::new(0);

/// The dock's own "Animations" switch. (Windows' "Animation effects" was followed before, but
/// tuning tools switch that off now and then, and the animations then quietly stopped.)
static ENABLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

pub fn set_enabled(on: bool) {
    ENABLED.store(on, Ordering::Relaxed);
}

pub fn configure_more(close: usize, max: usize, open: usize) {
    CLOSE_STYLE.store(close, Ordering::Relaxed);
    MAX_STYLE.store(max, Ordering::Relaxed);
    OPEN_STYLE.store(open, Ordering::Relaxed);
}

/// Index into `config::OPEN_ANIMS`.
static OPEN_STYLE: AtomicUsize = AtomicUsize::new(0);

/// The thumbnail's rectangle and opacity at progress `t` of a window opening: zoom (grows from
/// 88 %), rise (slides up), fade.
pub fn open_frame(style: usize, r: RECT, t: f32) -> (RECT, u8) {
    let e = 1.0 - (1.0 - t).powi(3);
    let (w, h) = ((r.right - r.left) as f32, (r.bottom - r.top) as f32);
    let (cx, cy) = ((r.left + r.right) as f32 / 2.0, (r.top + r.bottom) as f32 / 2.0);
    let (s, dy) = match style {
        0 => (0.88 + 0.12 * e, 0.0),
        1 => (0.97 + 0.03 * e, 48.0 * (1.0 - e)),
        _ => (1.0, 0.0),
    };
    let (hw, hh) = (w * s / 2.0, h * s / 2.0);
    let a = (t * 1.6).min(1.0);
    (RECT { left: (cx - hw).round() as i32, top: (cy - hh + dy).round() as i32, right: (cx + hw).round() as i32, bottom: (cy + hh + dy).round() as i32 }, (255.0 * a) as u8)
}

/// Windows that played their opening lately (one per show, not on every repaint of a flaky app).
static OPENED: std::sync::Mutex<Vec<(isize, Instant)>> = std::sync::Mutex::new(Vec::new());

/// A window was shown: an app's main window (caption, no owner, not a tool window, a real size)
/// plays its opening.
fn on_show(h: HWND) {
    let style = OPEN_STYLE.load(Ordering::Relaxed);
    if style >= 3 || !ENABLED.load(Ordering::Relaxed) {
        return;
    }
    unsafe {
        if GetAncestor(h, GA_ROOT) != h || !other_process(h) || IsIconic(h).as_bool() || untouched(h) {
            return;
        }
        let st = GetWindowLongPtrW(h, GWL_STYLE);
        let ex = GetWindowLongPtrW(h, GWL_EXSTYLE);
        if st & WS_CAPTION.0 as isize != WS_CAPTION.0 as isize || ex & (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0) as isize != 0 {
            return;
        }
        if GetWindow(h, GW_OWNER).is_ok_and(|o| !o.is_invalid()) {
            return;
        }
        let mut r = RECT::default();
        if GetWindowRect(h, &mut r).is_err() || r.right - r.left < 240 || r.bottom - r.top < 160 {
            return;
        }
        {
            let mut seen = OPENED.lock().unwrap_or_else(|e| e.into_inner());
            seen.retain(|s| s.1.elapsed().as_secs() < 3);
            if seen.iter().any(|s| s.0 == h.0 as isize) {
                return;
            }
            seen.push((h.0 as isize, Instant::now()));
        }
        let key = h.0 as isize;
        let _ = std::thread::Builder::new().name("openanim".into()).spawn(move || open_anim(HWND(key as _), style));
    }
}

/// The new window, hidden at once, grows in as its live thumbnail; then shown for real.
fn open_anim(src: HWND, style: usize) {
    unsafe {
        let Some(hidden) = Hidden::new(src) else { return };
        let Some((ov, vx, vy)) = overlay() else { return hidden.restore() };
        let Ok(thumb) = DwmRegisterThumbnail(ov, src) else {
            let _ = DestroyWindow(ov);
            return hidden.restore();
        };
        let mut r = RECT::default();
        let _ = GetWindowRect(src, &mut r);
        let off = |q: RECT| RECT { left: q.left - vx, top: q.top - vy, right: q.right - vx, bottom: q.bottom - vy };
        let set = |q: RECT, a: u8| {
            let p = DWM_THUMBNAIL_PROPERTIES { dwFlags: DWM_TNP_RECTDESTINATION | DWM_TNP_VISIBLE | DWM_TNP_OPACITY, rcDestination: off(q), opacity: a, fVisible: true.into(), ..Default::default() };
            let _ = DwmUpdateThumbnailProperties(thumb, &p);
        };
        set(open_frame(style, r, 0.0).0, 0);
        let _ = ShowWindow(ov, SW_SHOWNOACTIVATE);
        // The app needs a frame or two to draw its first picture.
        let _ = DwmFlush();
        let _ = DwmFlush();
        let ms = (MS.load(Ordering::Relaxed) as f32 * 0.8).clamp(160.0, 420.0);
        let t0 = Instant::now();
        loop {
            let t = (t0.elapsed().as_secs_f32() * 1000.0 / ms).min(1.0);
            // The window may still move / resize as it opens: follow it.
            let _ = GetWindowRect(src, &mut r);
            let (q, a) = open_frame(style, r, t);
            set(q, a);
            let _ = DwmFlush();
            if t >= 1.0 {
                break;
            }
        }
        hidden.restore();
        let _ = DwmFlush();
        let _ = DwmUnregisterThumbnail(thumb);
        let _ = DestroyWindow(ov);
    }
}

/// The thumbnail's rectangle and opacity at progress `t` of a close: fade (sinks back a little),
/// shrink (into its centre), fall (drops and tips away).
pub fn close_frame(style: usize, r: RECT, t: f32) -> (RECT, u8) {
    let ease = 1.0 - (1.0 - t).powi(3);
    let (w, h) = ((r.right - r.left) as f32, (r.bottom - r.top) as f32);
    let (cx, cy) = ((r.left + r.right) as f32 / 2.0, (r.top + r.bottom) as f32 / 2.0);
    let (s, dy, a) = match style {
        0 => (1.0 - 0.08 * ease, 0.0, 1.0 - ease),
        1 => (1.0 - 0.75 * t * t, 0.0, 1.0 - t * t),
        _ => (1.0 - 0.12 * t, h * 0.35 * t * t, 1.0 - t * t),
    };
    let (hw, hh) = (w * s / 2.0, h * s / 2.0);
    (RECT { left: (cx - hw) as i32, top: (cy - hh + dy) as i32, right: (cx + hw) as i32, bottom: (cy + hh + dy) as i32 }, (255.0 * a.clamp(0.0, 1.0)) as u8)
}

/// Rectangle between `a` and `b` at progress `t` of a maximize / restore: ease-out, or a spring
/// that overshoots a touch (`spring`).
pub fn morph_frame(spring: bool, a: RECT, b: RECT, t: f32) -> RECT {
    let k = if spring {
        let c1 = 1.70158 * 0.9;
        1.0 + (c1 + 1.0) * (t - 1.0).powi(3) + c1 * (t - 1.0).powi(2)
    } else {
        1.0 - (1.0 - t).powi(3)
    };
    let l = |x: i32, y: i32| (x as f32 + (y - x) as f32 * k).round() as i32;
    RECT { left: l(a.left, b.left), top: l(a.top, b.top), right: l(a.right, b.right), bottom: l(a.bottom, b.bottom) }
}

/// A window someone pressed the close button of: its picture, taken before it goes.
struct Doomed {
    h: isize,
    rect: RECT,
    bmp: isize,
    at: Instant,
}
static DOOMED: std::sync::Mutex<Option<Doomed>> = std::sync::Mutex::new(None);
static DOOMED_H: AtomicIsize = AtomicIsize::new(0);
static PRESS_TX: std::sync::OnceLock<std::sync::Mutex<std::sync::mpsc::Sender<POINT>>> = std::sync::OnceLock::new();

/// Mouse presses go to the watcher thread (never work in a low-level hook: Windows drops slow hooks).
unsafe extern "system" fn mouse_ll(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code == 0 && wp.0 as u32 == WM_LBUTTONDOWN && (CLOSE_STYLE.load(Ordering::Relaxed) < 3 || DRAG_STYLE.load(Ordering::Relaxed) < 3) {
        let m = unsafe { &*(lp.0 as *const MSLLHOOKSTRUCT) };
        let tx = PRESS_TX.get_or_init(|| {
            let (tx, rx) = std::sync::mpsc::channel::<POINT>();
            let _ = std::thread::Builder::new().name("closewatch".into()).spawn(move || {
                for pt in rx {
                    on_press(pt);
                }
            });
            std::sync::Mutex::new(tx)
        });
        let _ = tx.lock().map(|t| t.send(m.pt));
    }
    unsafe { CallNextHookEx(None, code, wp, lp) }
}

fn other_process(h: HWND) -> bool {
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
    pid != 0 && pid != std::process::id()
}

/// A press on a window's close button: keep a picture of the window for its close animation.
fn on_press(pt: POINT) {
    use windows::Win32::Graphics::Gdi::{CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC, ReleaseDC, SelectObject, HBITMAP};
    use windows::Win32::Storage::Xps::{PrintWindow, PRINT_WINDOW_FLAGS};
    unsafe {
        let h = GetAncestor(WindowFromPoint(pt), GA_ROOT);
        if h.is_invalid() || !other_process(h) || untouched(h) {
            return;
        }
        let mut hit = 0usize;
        let lp = LPARAM(((pt.y as u16 as isize) << 16) | pt.x as u16 as isize);
        let ok = SendMessageTimeoutW(h, WM_NCHITTEST, WPARAM(0), lp, SMTO_ABORTIFHUNG, 80, Some(&mut hit));
        if ok.0 == 0 {
            return;
        }
        // A press on the title bar may start a drag: make the window layered (still opaque) now.
        // The app repaints its whole window once when that changes; done here it is over before
        // the drag moves anything, instead of a stutter at its start.
        if hit as u32 == HTCAPTION && DRAG_STYLE.load(Ordering::Relaxed) < 3 && !IsZoomed(h).as_bool() {
            let ex = GetWindowLongPtrW(h, GWL_EXSTYLE);
            if ex & WS_EX_LAYERED.0 as isize == 0 {
                SetWindowLongPtrW(h, GWL_EXSTYLE, ex | WS_EX_LAYERED.0 as isize);
                let _ = SetLayeredWindowAttributes(h, COLORREF(0), 255, LWA_ALPHA);
            }
            return;
        }
        if hit as u32 != HTCLOSE || CLOSE_STYLE.load(Ordering::Relaxed) >= 3 {
            return;
        }
        let mut wr = RECT::default();
        if GetWindowRect(h, &mut wr).is_err() {
            return;
        }
        let (w, hh) = (wr.right - wr.left, wr.bottom - wr.top);
        if w <= 0 || hh <= 0 || w > 10000 || hh > 10000 {
            return;
        }
        let screen = GetDC(None);
        let dc = CreateCompatibleDC(Some(screen));
        let bmp = CreateCompatibleBitmap(screen, w, hh);
        let old = SelectObject(dc, bmp.into());
        // PW_RENDERFULLCONTENT: DirectX / browser windows too.
        let ok = PrintWindow(h, dc, PRINT_WINDOW_FLAGS(2)).as_bool();
        SelectObject(dc, old);
        let _ = DeleteDC(dc);
        ReleaseDC(None, screen);
        if !ok {
            let _ = DeleteObject(bmp.into());
            return;
        }
        let mut slot = DOOMED.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(prev) = slot.take() {
            let _ = DeleteObject(HBITMAP(prev.bmp as _).into());
        }
        *slot = Some(Doomed { h: h.0 as isize, rect: wr, bmp: bmp.0 as isize, at: Instant::now() });
        DOOMED_H.store(h.0 as isize, Ordering::Relaxed);
    }
}

unsafe extern "system" fn on_gone(_: HWINEVENTHOOK, event: u32, hwnd: HWND, id_object: i32, _: i32, _: u32, _: u32) {
    if id_object == 0 && event == EVENT_OBJECT_SHOW && !hwnd.is_invalid() {
        on_show(hwnd);
        return;
    }
    if id_object != 0 || event == EVENT_OBJECT_SHOW || hwnd.0 as isize != DOOMED_H.load(Ordering::Relaxed) || hwnd.is_invalid() {
        return;
    }
    DOOMED_H.store(0, Ordering::Relaxed);
    let Some(d) = DOOMED.lock().unwrap_or_else(|e| e.into_inner()).take() else { return };
    if d.at.elapsed() > std::time::Duration::from_secs(4) || d.h != hwnd.0 as isize {
        unsafe {
            let _ = windows::Win32::Graphics::Gdi::DeleteObject(windows::Win32::Graphics::Gdi::HBITMAP(d.bmp as _).into());
        }
        return;
    }
    let style = CLOSE_STYLE.load(Ordering::Relaxed);
    let _ = std::thread::Builder::new().name("closeanim".into()).spawn(move || close_anim(d, style));
}

unsafe extern "system" fn ghost_proc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    use windows::Win32::Graphics::Gdi::*;
    unsafe {
        if m == WM_PAINT {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(h, &mut ps);
            let bmp = HBITMAP(GetWindowLongPtrW(h, GWLP_USERDATA) as _);
            let mem = CreateCompatibleDC(Some(dc));
            let old = SelectObject(mem, bmp.into());
            let mut r = RECT::default();
            let _ = GetClientRect(h, &mut r);
            let _ = BitBlt(dc, 0, 0, r.right, r.bottom, Some(mem), 0, 0, SRCCOPY);
            SelectObject(mem, old);
            let _ = DeleteDC(mem);
            let _ = EndPaint(h, &ps);
            return LRESULT(0);
        }
        DefWindowProcW(h, m, wp, lp)
    }
}

/// The closed window's picture, held by an invisible stand-in window, flown away as a thumbnail.
fn close_anim(d: Doomed, style: usize) {
    use windows::Win32::Graphics::Gdi::{DeleteObject, UpdateWindow, HBITMAP};
    unsafe {
        let bmp = HBITMAP(d.bmp as _);
        let done = || {
            let _ = DeleteObject(bmp.into());
        };
        let Ok(inst) = GetModuleHandleW(None) else { return done() };
        let class = w!("LiqWinGhost");
        static REG: std::sync::Once = std::sync::Once::new();
        REG.call_once(|| {
            let wc = WNDCLASSW { lpfnWndProc: Some(ghost_proc), hInstance: inst.into(), lpszClassName: class, ..Default::default() };
            RegisterClassW(&wc);
        });
        let r = d.rect;
        let ex = WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
        let Ok(ghost) = CreateWindowExW(ex, class, w!(""), WS_POPUP, r.left, r.top, r.right - r.left, r.bottom - r.top, None, None, Some(inst.into()), None) else { return done() };
        SetWindowLongPtrW(ghost, GWLP_USERDATA, d.bmp);
        let _ = SetLayeredWindowAttributes(ghost, COLORREF(0), 1, LWA_ALPHA);
        let _ = ShowWindow(ghost, SW_SHOWNOACTIVATE);
        let _ = UpdateWindow(ghost);
        let _ = DwmFlush();
        let Some((ov, vx, vy)) = overlay() else {
            let _ = DestroyWindow(ghost);
            return done();
        };
        let Ok(thumb) = DwmRegisterThumbnail(ov, ghost) else {
            let _ = DestroyWindow(ghost);
            let _ = DestroyWindow(ov);
            return done();
        };
        let off = |q: RECT| RECT { left: q.left - vx, top: q.top - vy, right: q.right - vx, bottom: q.bottom - vy };
        let set = |q: RECT, a: u8| {
            let p = DWM_THUMBNAIL_PROPERTIES { dwFlags: DWM_TNP_RECTDESTINATION | DWM_TNP_VISIBLE | DWM_TNP_OPACITY, rcDestination: off(q), opacity: a, fVisible: true.into(), ..Default::default() };
            let _ = DwmUpdateThumbnailProperties(thumb, &p);
        };
        set(r, 255);
        let _ = ShowWindow(ov, SW_SHOWNOACTIVATE);
        let ms = 260.0;
        let t0 = Instant::now();
        loop {
            let t = (t0.elapsed().as_secs_f32() * 1000.0 / ms).min(1.0);
            let (q, a) = close_frame(style, r, t);
            set(q, a);
            let _ = DwmFlush();
            if t >= 1.0 {
                break;
            }
        }
        let _ = DwmUnregisterThumbnail(thumb);
        let _ = DestroyWindow(ov);
        let _ = DestroyWindow(ghost);
        done();
    }
}

/// Last known place of each top-level window: (maximized or fullscreen, its last small rect,
/// its last big rect).
static PLACES: std::sync::Mutex<Option<std::collections::HashMap<isize, (bool, RECT, RECT)>>> = std::sync::Mutex::new(None);
/// A morph runs for this window now.
static MORPHING: AtomicIsize = AtomicIsize::new(0);

/// Maximized, or covering its whole monitor (fullscreen).
fn is_big(h: HWND, r: &RECT) -> bool {
    unsafe {
        if IsZoomed(h).as_bool() {
            return true;
        }
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST), &mut mi);
        let m = mi.rcMonitor;
        r.left <= m.left && r.top <= m.top && r.right >= m.right && r.bottom >= m.bottom
    }
}

unsafe extern "system" fn on_moved(_: HWINEVENTHOOK, _: u32, hwnd: HWND, id_object: i32, _: i32, _: u32, _: u32) {
    if id_object != 0 || hwnd.is_invalid() {
        return;
    }
    unsafe {
        if GetAncestor(hwnd, GA_ROOT) != hwnd || !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return;
        }
        // Only windows the dock deals with: with a caption, not tool windows.
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        if style & WS_CAPTION.0 as isize == 0 && !IsZoomed(hwnd).as_bool() || ex & WS_EX_TOOLWINDOW.0 as isize != 0 {
            return;
        }
        let mut r = RECT::default();
        if GetWindowRect(hwnd, &mut r).is_err() {
            return;
        }
        let big = is_big(hwnd, &r);
        let key = hwnd.0 as isize;
        let mut g = PLACES.lock().unwrap_or_else(|e| e.into_inner());
        let map = g.get_or_insert_with(Default::default);
        if map.len() > 400 {
            map.retain(|h, _| IsWindow(Some(HWND(*h as _))).as_bool());
        }
        let Some(e) = map.get_mut(&key) else {
            map.insert(key, (big, r, r));
            return;
        };
        let (was_big, small, large) = *e;
        if big {
            e.2 = r;
        } else {
            e.1 = r;
        }
        e.0 = big;
        drop(g);
        let mstyle = MAX_STYLE.load(Ordering::Relaxed);
        if big == was_big || mstyle >= 2 || !ENABLED.load(Ordering::Relaxed) || DRAGGING.load(Ordering::Relaxed) == key || untouched(hwnd) {
            return;
        }
        if MORPHING.compare_exchange(0, key, Ordering::Relaxed, Ordering::Relaxed).is_err() {
            return;
        }
        let from = if big { small } else { large };
        let _ = std::thread::Builder::new().name("morph".into()).spawn(move || {
            morph(HWND(key as _), from, r, mstyle == 1);
            MORPHING.store(0, Ordering::Relaxed);
        });
    }
}

/// The window, hidden, drawn as its thumbnail growing (or shrinking) from `from` to `to`.
fn morph(src: HWND, from: RECT, to: RECT, spring: bool) {
    unsafe {
        let Some((ov, vx, vy)) = overlay() else { return };
        let Ok(thumb) = DwmRegisterThumbnail(ov, src) else {
            let _ = DestroyWindow(ov);
            return;
        };
        let off = |q: RECT| RECT { left: q.left - vx, top: q.top - vy, right: q.right - vx, bottom: q.bottom - vy };
        let set = |q: RECT| {
            let p = DWM_THUMBNAIL_PROPERTIES { dwFlags: DWM_TNP_RECTDESTINATION | DWM_TNP_VISIBLE | DWM_TNP_OPACITY, rcDestination: off(q), opacity: 255, fVisible: true.into(), ..Default::default() };
            let _ = DwmUpdateThumbnailProperties(thumb, &p);
        };
        set(from);
        let _ = ShowWindow(ov, SW_SHOWNOACTIVATE);
        let _ = DwmFlush();
        let hidden = Hidden::new(src);
        if hidden.is_some() {
            let ms = if spring { 380.0 } else { 240.0 };
            let t0 = Instant::now();
            loop {
                let t = (t0.elapsed().as_secs_f32() * 1000.0 / ms).min(1.0);
                set(morph_frame(spring, from, to, t));
                let _ = DwmFlush();
                if t >= 1.0 {
                    break;
                }
            }
        }
        if let Some(h) = hidden {
            h.restore();
            let _ = DwmFlush();
        }
        let _ = DwmUnregisterThumbnail(thumb);
        let _ = DestroyWindow(ov);
    }
}

#[cfg(test)]
mod close_tests {
    use super::*;

    #[test]
    fn close_and_morph_frames_start_and_end_right() {
        let r = RECT { left: 100, top: 100, right: 900, bottom: 700 };
        for s in 0..3 {
            assert_eq!(close_frame(s, r, 0.0), (r, 255), "style {s}");
            assert_eq!(close_frame(s, r, 1.0).1, 0, "style {s}");
        }
        for s in 0..3 {
            assert_eq!(open_frame(s, r, 1.0), (r, 255), "open style {s}");
            assert_eq!(open_frame(s, r, 0.0).1, 0, "open style {s}");
        }
        let big = RECT { left: 0, top: 0, right: 2560, bottom: 1400 };
        for spring in [false, true] {
            assert_eq!(morph_frame(spring, r, big, 0.0), r);
            assert_eq!(morph_frame(spring, r, big, 1.0), big);
        }
        // The spring overshoots on the way.
        assert!((0..100).any(|i| morph_frame(true, r, big, i as f32 / 100.0).right > big.right));
    }
}