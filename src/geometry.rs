//! Portions adapted from WinGlass (https://github.com/Ayoub-Yone/WinGlass), Copyright (c) 2026 Ayoub-Yone, MIT License — see LICENSE-WinGlass.
//!
//! Pure dock geometry: placement per edge with the auto-hide slide, and the magnification falloff.

use windows::Win32::Foundation::RECT;

/// Physical px of a hidden dock left on screen: the cursor touching that edge hovers it (reveal zone).
pub const SLIVER: i32 = 2;
/// Default peak icon scale under the cursor (config `magnify_amount`).
pub const MAG_PEAK: f32 = 1.3;
/// Points the most magnified icon lifts toward the screen centre.
pub const MAG_LIFT: f32 = 4.0;
/// App button = icon + this (40 pt for the default 26 pt icon).
pub const BUTTON_PAD: f32 = 14.0;
/// Slots from the cursor at which the scale is back to 1 (the hovered icon plus ~1.5 neighbours grow).
const MAG_REACH: f32 = 2.5;

/// Top-left (physical px) of a dock window of `size` px: centred on `work` and moved `offset` px
/// right (kept inside `work`), `gap` px from its top or bottom edge. `hidden` (0 shown .. 1 hidden)
/// slides it past the `monitor` edge until `SLIVER` px remain.
pub fn dock_pos(work: RECT, monitor: RECT, size: (i32, i32), top: bool, gap: i32, offset: i32, hidden: f32) -> (i32, i32) {
    let centred = work.left + (work.right - work.left - size.0).div_euclid(2);
    let x = (centred + offset).min(work.right - size.0).max(work.left);
    let (shown, gone) = if top {
        (work.top + gap, monitor.top - size.1 + SLIVER)
    } else {
        (work.bottom - size.1 - gap, monitor.bottom - SLIVER)
    };
    (x, shown + ((gone - shown) as f32 * hidden.clamp(0.0, 1.0)).round() as i32)
}

/// Another display continues past the dock's edge of `mon` (below it, above for a `top` dock) over
/// `x0..x1`: the slid-away dock would show there.
pub fn screen_beyond(mon: RECT, all: &[RECT], top: bool, x0: i32, x1: i32) -> bool {
    all.iter().any(|m| m.left < x1 && m.right > x0 && if top { m.top < mon.top && m.bottom >= mon.top } else { m.bottom > mon.bottom && m.top <= mon.bottom })
}

/// `pos` (px), unless a window of `size` there would be out of reach (its display was unplugged):
/// at least 60 x 40 px of it must lie on one of the displays.
pub fn reachable(pos: (i32, i32), size: (i32, i32), all: &[RECT]) -> Option<(i32, i32)> {
    let on = |m: &RECT| (pos.0 + size.0).min(m.right) - pos.0.max(m.left) >= 60 && (pos.1 + size.1).min(m.bottom) - pos.1.max(m.top) >= 40;
    all.iter().any(on).then_some(pos)
}

/// Icon scale at `d` slots from the cursor: the icon under the cursor grows to `peak`, its
/// neighbours only a touch (~7 % of the growth), nothing past `MAG_REACH`. Continuous, so icons
/// swell smoothly as the cursor moves from one to the next.
pub fn magnify_scale(d: f32, peak: f32) -> f32 {
    let d = d.abs();
    if !(d < MAG_REACH) {
        return 1.0; // also NaN
    }
    let smooth = |a: f32, b: f32, x: f32| {
        let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
        t * t * (3.0 - 2.0 * t)
    };
    let core = 1.0 - smooth(0.35, 0.65, d);
    let tail = 0.12 * (1.0 - smooth(0.5, 1.6, d));
    1.0 + (peak - 1.0) * core.max(tail)
}

/// Dock bar height (points) for `icon` pt icons, `tile` pt widget tiles, `pad` pt padding and a
/// `peak` magnification: the tallest item plus padding, and always room for the magnified, lifted
/// icon (hover lift 2 + base offset 2 + `MAG_LIFT`, both sides) without clipping.
pub fn dock_height(icon: f32, tile: f32, pad: f32, peak: f32) -> f32 {
    let items = (icon + BUTTON_PAD).max(tile) + 2.0 * pad;
    let magnified = icon * peak.max(1.0) + 2.0 * (4.0 + MAG_LIFT) + 4.0;
    items.max(magnified).ceil()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
        RECT { left, top, right, bottom }
    }

    #[test]
    fn placement_per_edge_and_slide() {
        let mon = r(0, 0, 1920, 1080);
        // Bottom, taskbar hidden: centred, gap above the screen edge.
        assert_eq!(dock_pos(mon, mon, (800, 60), false, 8, 0, 0.0), (560, 1012));
        // Top.
        assert_eq!(dock_pos(mon, mon, (800, 60), true, 8, 0, 0.0), (560, 8));
        // Odd remainder: off by at most 1 px.
        let (x, _) = dock_pos(mon, mon, (801, 60), false, 8, 0, 0.0);
        assert!(((x - mon.left) - (mon.right - x - 801)).abs() <= 1);
        // Taskbar visible: sits above the work area, still hides at the monitor edge.
        let work = r(0, 0, 1920, 1032);
        assert_eq!(dock_pos(work, mon, (800, 60), false, 8, 0, 0.0).1, 964);
        // Hidden: exactly SLIVER px stay on screen at the docked edge (the reveal zone).
        let (_, y) = dock_pos(work, mon, (800, 60), false, 8, 0, 1.0);
        assert_eq!(mon.bottom - y, SLIVER);
        let (_, y) = dock_pos(mon, mon, (800, 60), true, 8, 0, 1.0);
        assert_eq!(y + 60 - mon.top, SLIVER);
        // Half way.
        assert_eq!(dock_pos(mon, mon, (800, 60), false, 8, 0, 0.5).1, (1012 + 1078) / 2);
        // Secondary monitor left of the primary (negative coordinates).
        let m2 = r(-2560, 0, 0, 1440);
        assert_eq!(dock_pos(m2, m2, (800, 60), false, 8, 0, 0.0), (-1680, 1372));
        // Horizontal offset, clamped to the work area; a full-width dock sits at its left edge.
        assert_eq!(dock_pos(mon, mon, (800, 60), false, 8, 100, 0.0).0, 660);
        assert_eq!(dock_pos(mon, mon, (800, 60), false, 8, 5000, 0.0).0, 1120);
        assert_eq!(dock_pos(mon, mon, (800, 60), false, 8, -5000, 0.0).0, 0);
        assert_eq!(dock_pos(m2, m2, (2560, 48), false, 0, 0, 0.0), (-2560, 1392));
    }

    #[test]
    fn more_displays() {
        let mon = r(0, 0, 1920, 1080);
        let (left, below, above) = (r(-2560, 0, 0, 1440), r(0, 1080, 1920, 2160), r(200, -1080, 2120, 0));
        assert!(!screen_beyond(mon, &[mon, left], false, 560, 1360)); // beside it: nothing shows there
        assert!(screen_beyond(mon, &[mon, below], false, 560, 1360) && !screen_beyond(mon, &[mon, below], true, 560, 1360));
        assert!(screen_beyond(mon, &[mon, above], true, 560, 1360) && !screen_beyond(mon, &[mon, above], true, 0, 200));
        let s = (540, 264);
        assert_eq!(reachable((-2000, 100), s, &[mon, left]), Some((-2000, 100)));
        assert_eq!(reachable((300, -900), s, &[mon, above]), Some((300, -900)));
        assert_eq!(reachable((-2000, 100), s, &[mon]), None); // unplugged
        assert_eq!(reachable((-30, 100), s, &[mon]), Some((-30, 100))); // a little over the edge is fine
    }

    #[test]
    fn bar_height() {
        // Defaults reproduce the original 60 pt bar.
        assert_eq!(dock_height(26.0, 44.0, 8.0, MAG_PEAK), 60.0);
        // The magnified, lifted icon always fits inside the window, whatever the settings.
        for icon in [16.0, 26.0, 36.0, 44.0] {
            for peak in [1.0, 1.3, 1.8] {
                for pad in [2.0, 8.0, 20.0] {
                    let h = dock_height(icon, 32.0, pad, peak);
                    let half = icon * peak / 2.0;
                    assert!(h / 2.0 - (2.0 + 2.0 + MAG_LIFT) - half >= 0.0 && h >= icon + BUTTON_PAD + 2.0 * pad, "{icon} {peak} {pad}");
                }
            }
        }
    }

    #[test]
    fn magnification_falloff() {
        assert_eq!(magnify_scale(0.0, MAG_PEAK), MAG_PEAK);
        assert_eq!(magnify_scale(MAG_REACH, MAG_PEAK), 1.0);
        assert_eq!(magnify_scale(10.0, MAG_PEAK), 1.0);
        assert_eq!(magnify_scale(f32::NAN, MAG_PEAK), 1.0);
        // Only the hovered icon really grows: a neighbour stays within 3 %, two slots away untouched.
        assert!(magnify_scale(0.3, MAG_PEAK) == MAG_PEAK && magnify_scale(1.0, MAG_PEAK) < 1.03 && magnify_scale(2.0, MAG_PEAK) == 1.0);
        assert_eq!(magnify_scale(-1.3, MAG_PEAK), magnify_scale(1.3, MAG_PEAK));
        let s: Vec<f32> = (0..=25).map(|i| magnify_scale(i as f32 / 10.0, MAG_PEAK)).collect();
        assert!(s.windows(2).all(|w| w[1] <= w[0]), "falloff must not increase");
    }
}
