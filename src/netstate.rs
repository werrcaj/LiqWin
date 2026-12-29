//! Connection state for the dock's network tile, the way the Windows taskbar shows it (Ethernet,
//! Wi-Fi bars, no internet, disconnected), and the painted network icons.
//!
//! Portions adapted from WinGlass (https://github.com/Ayoub-Yone/WinGlass), Copyright (c) 2026 Ayoub-Yone, MIT License — see LICENSE-WinGlass.
//!
//! Reads Windows' own connectivity verdict (WinRT NetworkInformation); never sends a packet.
//! Call `read` on a worker thread.

use eframe::egui::{self, Color32, Pos2, Shape, Stroke, Vec2};
use windows::Networking::Connectivity::{NetworkConnectivityLevel, NetworkInformation};

use crate::i18n::l;

#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub enum Net {
    Ethernet,
    /// Lit arcs above the dot, 0..=3.
    Wifi(u8),
    /// Connected, but Windows found no internet (local only, or a captive portal).
    NoInternet,
    #[default]
    Disconnected,
}

/// `level` None = no connection profile at all.
fn classify(level: Option<NetworkConnectivityLevel>, wlan: bool, bars: Option<u8>) -> Net {
    match level {
        None | Some(NetworkConnectivityLevel::None) => Net::Disconnected,
        Some(NetworkConnectivityLevel::InternetAccess) if wlan => Net::Wifi(arcs(bars.unwrap_or(5))),
        Some(NetworkConnectivityLevel::InternetAccess) => Net::Ethernet,
        Some(_) => Net::NoInternet,
    }
}

/// Windows' 0..=5 signal bars onto the icon's 0..=3 arcs.
fn arcs(bars: u8) -> u8 {
    ((bars.min(5) as u32 * 3 + 4) / 5) as u8
}

/// The connection Windows routes internet traffic through. ponytail: a VPN profile shows as
/// Ethernet; check the underlying adapter if that matters.
pub fn read() -> Net {
    let Ok(p) = NetworkInformation::GetInternetConnectionProfile() else { return Net::Disconnected };
    let level = p.GetNetworkConnectivityLevel().ok();
    let wlan = p.IsWlanConnectionProfile().unwrap_or(false);
    let bars = p.GetSignalBars().ok().and_then(|r| r.Value().ok());
    classify(level, wlan, bars)
}

pub fn label(net: Net) -> &'static str {
    match net {
        Net::Ethernet => "Ethernet",
        Net::Wifi(_) => "Wi-Fi",
        Net::NoInternet => l("İnternet erişimi yok", "No internet access"),
        Net::Disconnected => l("Bağlı değil", "Not connected"),
    }
}

/// Points of an arc around `c`, angles in degrees (y down, so -90 is up).
pub(crate) fn arc_points(c: Pos2, r: f32, from: f32, to: f32) -> Vec<Pos2> {
    (0..=12)
        .map(|k| {
            let a = (from + (to - from) * k as f32 / 12.0).to_radians();
            c + Vec2::new(r * a.cos(), r * a.sin())
        })
        .collect()
}

/// Wi-Fi fan in a ~18 px box: a dot and three arcs, the first `lit` arcs full colour.
pub fn paint_wifi(p: &egui::Painter, c: Pos2, lit: u8, color: Color32) {
    let base = c + Vec2::new(0.0, 6.0);
    p.circle_filled(base, 1.7, color);
    for i in 1..=3u8 {
        let col = if i <= lit { color } else { color.gamma_multiply(0.3) };
        p.add(Shape::line(arc_points(base, 4.2 * i as f32, -135.0, -45.0), Stroke::new(1.6_f32, col)));
    }
}

fn paint_ethernet(p: &egui::Painter, c: Pos2, color: Color32) {
    let s = Stroke::new(1.4_f32, color);
    let bx = |o: Vec2| p.rect_stroke(egui::Rect::from_center_size(c + o, Vec2::new(6.0, 4.5)), 1, s, egui::StrokeKind::Middle);
    bx(Vec2::new(0.0, -5.5));
    bx(Vec2::new(-5.5, 5.0));
    bx(Vec2::new(5.5, 5.0));
    p.line_segment([c + Vec2::new(0.0, -3.2), c + Vec2::new(0.0, 0.0)], s);
    p.line_segment([c + Vec2::new(-5.5, 0.0), c + Vec2::new(5.5, 0.0)], s);
    p.line_segment([c + Vec2::new(-5.5, 0.0), c + Vec2::new(-5.5, 2.7)], s);
    p.line_segment([c + Vec2::new(5.5, 0.0), c + Vec2::new(5.5, 2.7)], s);
}

fn paint_globe(p: &egui::Painter, c: Pos2, color: Color32) {
    let s = Stroke::new(1.3_f32, color);
    p.circle_stroke(c, 7.0, s);
    let meridian: Vec<Pos2> = (0..=24)
        .map(|k| {
            let a = (k as f32 / 24.0) * std::f32::consts::TAU;
            c + Vec2::new(3.2 * a.cos(), 7.0 * a.sin())
        })
        .collect();
    p.add(Shape::line(meridian, s));
    p.line_segment([c + Vec2::new(-7.0, 0.0), c + Vec2::new(7.0, 0.0)], s);
}

/// The dock tile's icon for `net`.
pub fn paint(p: &egui::Painter, c: Pos2, net: Net, color: Color32) {
    match net {
        Net::Ethernet => paint_ethernet(p, c, color),
        Net::Wifi(lit) => paint_wifi(p, c, lit, color),
        Net::NoInternet => {
            // Globe with a small "no entry" badge, like the Windows tray.
            paint_globe(p, c - Vec2::new(1.5, 1.5), color);
            let b = c + Vec2::new(5.5, 5.5);
            p.circle_filled(b, 4.2, Color32::from_black_alpha(140));
            p.circle_stroke(b, 3.4, Stroke::new(1.2_f32, color));
            p.line_segment([b + Vec2::new(-2.3, 2.3), b + Vec2::new(2.3, -2.3)], Stroke::new(1.2_f32, color));
        }
        Net::Disconnected => {
            paint_globe(p, c, color.gamma_multiply(0.75));
            p.line_segment([c + Vec2::new(-8.0, 8.0), c + Vec2::new(8.0, -8.0)], Stroke::new(1.6_f32, color));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connectivity_maps_like_the_taskbar() {
        use NetworkConnectivityLevel as L;
        assert_eq!(classify(None, false, None), Net::Disconnected);
        assert_eq!(classify(Some(L::None), true, Some(4)), Net::Disconnected);
        assert_eq!(classify(Some(L::InternetAccess), false, None), Net::Ethernet);
        assert_eq!(classify(Some(L::InternetAccess), true, Some(2)), Net::Wifi(2));
        assert_eq!(classify(Some(L::InternetAccess), true, None), Net::Wifi(3));
        assert_eq!(classify(Some(L::LocalAccess), true, Some(5)), Net::NoInternet);
        assert_eq!(classify(Some(L::ConstrainedInternetAccess), false, None), Net::NoInternet);
    }

    #[test]
    fn signal_bars_fill_three_arcs() {
        assert_eq!([0, 1, 2, 3, 4, 5, 9].map(arcs), [0, 1, 2, 2, 3, 3, 3]);
    }
}

#[cfg(test)]
mod live {
    /// Live: prints this PC's connection state.
    #[test]
    #[ignore]
    fn reads_live_state() {
        println!("{:?}", super::read());
    }
}
