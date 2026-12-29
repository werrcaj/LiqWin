//! Weather tile and popup. Only with a city typed in Settings: its name goes to open-meteo.com
//! (free, no account, no key), nothing else does. The PC's own location is never asked.

use std::time::{Duration, Instant};

use eframe::egui::{self, pos2, vec2, Align2, Color32, FontId, Painter, Pos2, Rect, RichText, Sense, Shape, Stroke, Vec2};
use windows::Data::Json::JsonObject;

use crate::i18n::l;
use crate::icons;
use crate::popup::Theme;
use crate::tray::Bg;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Sky {
    Clear,
    Partly,
    Cloudy,
    Fog,
    Rain,
    Snow,
    Storm,
}

/// WMO weather code.
fn sky(code: u32) -> Sky {
    match code {
        0 => Sky::Clear,
        1 | 2 => Sky::Partly,
        45 | 48 => Sky::Fog,
        51..=67 | 80..=82 => Sky::Rain,
        71..=77 | 85 | 86 => Sky::Snow,
        95..=99 => Sky::Storm,
        _ => Sky::Cloudy,
    }
}

fn name(s: Sky) -> &'static str {
    match s {
        Sky::Clear => l("Açık", "Clear"),
        Sky::Partly => l("Parçalı bulutlu", "Partly cloudy"),
        Sky::Cloudy => l("Bulutlu", "Cloudy"),
        Sky::Fog => l("Sisli", "Fog"),
        Sky::Rain => l("Yağmurlu", "Rain"),
        Sky::Snow => l("Karlı", "Snow"),
        Sky::Storm => l("Fırtınalı", "Storm"),
    }
}

#[derive(Clone, Debug)]
struct Report {
    place: String,
    temp: f64,
    feels: f64,
    humidity: f64,
    wind: f64,
    sky: Sky,
    day: bool,
    /// Date (2026-12-23), sky, lowest, highest.
    days: Vec<(String, Sky, f64, f64)>,
}

fn json(body: &str) -> Option<JsonObject> {
    JsonObject::Parse(&body.into()).ok()
}

/// (latitude, longitude, name) of the best match.
fn parse_place(body: &str) -> Option<(f64, f64, String)> {
    let o = json(body)?.GetNamedArray(&"results".into()).ok()?.GetObjectAt(0).ok()?;
    let n = |k: &str| o.GetNamedNumber(&k.into()).ok();
    Some((n("latitude")?, n("longitude")?, o.GetNamedString(&"name".into()).ok()?.to_string()))
}

fn parse_report(body: &str, place: String) -> Option<Report> {
    let o = json(body)?;
    let now = o.GetNamedObject(&"current".into()).ok()?;
    let n = |k: &str| now.GetNamedNumber(&k.into()).ok();
    let daily = o.GetNamedObject(&"daily".into()).ok()?;
    let list = |k: &str| daily.GetNamedArray(&k.into()).ok();
    let (dates, codes, lows, highs) = (list("time")?, list("weather_code")?, list("temperature_2m_min")?, list("temperature_2m_max")?);
    let days = (0..dates.Size().ok()?)
        .filter_map(|i| Some((dates.GetStringAt(i).ok()?.to_string(), sky(codes.GetNumberAt(i).ok()? as u32), lows.GetNumberAt(i).ok()?, highs.GetNumberAt(i).ok()?)))
        .collect();
    Some(Report {
        place,
        temp: n("temperature_2m")?,
        feels: n("apparent_temperature")?,
        humidity: n("relative_humidity_2m")?,
        wind: n("wind_speed_10m")?,
        sky: sky(n("weather_code")? as u32),
        day: n("is_day")? != 0.0,
        days,
    })
}

/// `https://host/path` through WinHTTP: the forecast server asks for a client certificate, and the
/// WinRT client of `lyrics::get` gives up on that (0x80072F8F) instead of going on without one.
fn get(url: &str) -> Option<String> {
    use windows::Win32::Networking::WinHttp::*;
    use windows::core::{HSTRING, PCWSTR, w};
    struct Handle(*mut std::ffi::c_void);
    impl Drop for Handle {
        fn drop(&mut self) {
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
    let open = |h: *mut std::ffi::c_void| (!h.is_null()).then_some(Handle(h));
    let (host, path) = url.strip_prefix("https://")?.split_once('/')?;
    unsafe {
        let session = open(WinHttpOpen(w!("Mozilla/5.0"), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, PCWSTR::null(), PCWSTR::null(), 0))?;
        WinHttpSetTimeouts(session.0, 10_000, 10_000, 10_000, 10_000).ok()?;
        let server = open(WinHttpConnect(session.0, &HSTRING::from(host), 443, 0))?;
        let ask = open(WinHttpOpenRequest(server.0, w!("GET"), &HSTRING::from(format!("/{path}")), PCWSTR::null(), PCWSTR::null(), std::ptr::null(), WINHTTP_FLAG_SECURE))?;
        // "No client certificate" (WINHTTP_NO_CLIENT_CERT_CONTEXT) is an answer the server takes.
        let _ = WinHttpSetOption(Some(ask.0), WINHTTP_OPTION_CLIENT_CERT_CONTEXT, None);
        WinHttpSendRequest(ask.0, None, None, 0, 0, 0).ok()?;
        WinHttpReceiveResponse(ask.0, std::ptr::null_mut()).ok()?;
        let (mut body, mut part) = (Vec::new(), [0u8; 8192]);
        loop {
            let mut n = 0u32;
            WinHttpReadData(ask.0, part.as_mut_ptr() as _, part.len() as u32, &mut n).ok()?;
            if n == 0 || body.len() > 1 << 20 {
                return String::from_utf8(body).ok();
            }
            body.extend_from_slice(&part[..n as usize]);
        }
    }
}

fn fetch(city: &str) -> Option<Report> {
    let ask = format!("https://geocoding-api.open-meteo.com/v1/search?count=1&language={}&name={}", crate::i18n::code(), crate::lyrics::escape(city));
    let (lat, lon, place) = parse_place(&crate::lyrics::get(&ask)?)?;
    let url = format!(
        "https://api.open-meteo.com/v1/forecast?latitude={lat}&longitude={lon}&timezone=auto&forecast_days=5\
         &current=temperature_2m,apparent_temperature,relative_humidity_2m,wind_speed_10m,weather_code,is_day\
         &daily=weather_code,temperature_2m_max,temperature_2m_min"
    );
    parse_report(&get(&url)?, place)
}

/// "-0" reads 0.
fn deg(t: f64) -> String {
    format!("{}°", t.round() as i32)
}

pub struct Weather {
    city: String,
    report: Option<Report>,
    /// City asked for, and the answer.
    job: Bg<(String, Option<Report>)>,
    next: Instant,
    /// When `report` came.
    got: Instant,
}

impl Weather {
    pub fn new() -> Self {
        Self { city: String::new(), report: None, job: Bg::new(), next: Instant::now(), got: Instant::now() }
    }

    /// Once a second: a new report every half hour (after a failure, in two minutes).
    pub fn tick(&mut self, city: &str) {
        if city != self.city {
            (self.city, self.report, self.next) = (city.into(), None, Instant::now());
        }
        if let Some((_, r)) = self.job.take().filter(|(c, _)| *c == self.city) {
            match r {
                Some(r) => self.report = Some(r),
                // Offline: the last report stays up to three hours, then the tile goes.
                None => {
                    self.next = Instant::now() + Duration::from_secs(120);
                    if self.got.elapsed() > Duration::from_secs(3 * 3600) {
                        self.report = None;
                    }
                    return;
                }
            }
            self.got = Instant::now();
        }
        if !self.city.is_empty() && Instant::now() >= self.next {
            self.next = Instant::now() + Duration::from_secs(1800);
            let c = self.city.clone();
            self.job.run(move || {
                let r = fetch(&c);
                (c, r)
            });
        }
    }

    pub fn any(&self) -> bool {
        self.report.is_some()
    }

    pub fn tip(&self) -> String {
        self.report.as_ref().map_or(String::new(), |r| format!("{}: {}", r.place, name(r.sky)))
    }

    pub fn tile(&self, ui: &mut egui::Ui, theme: Theme) -> egui::Response {
        let k = icons::tile_k();
        let (r, resp) = ui.allocate_exact_size(Vec2::new(68.0 * k, icons::tile_h()), Sense::click());
        ui.painter().rect_filled(r, 8, theme.card);
        if let Some(w) = &self.report {
            paint(ui.painter(), pos2(r.left() + 21.0 * k, r.center().y), 20.0 * k, w.sky, w.day, theme.fg);
            ui.painter().text(pos2(r.left() + 37.0 * k, r.center().y), Align2::LEFT_CENTER, deg(w.temp), FontId::proportional(15.0 * k), theme.fg);
        }
        resp
    }

    pub fn popup(&self, ui: &mut egui::Ui, theme: Theme) {
        let Some(w) = &self.report else { return };
        let dim = theme.fg.gamma_multiply(0.65);
        let (r, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 62.0), Sense::hover());
        let p = ui.painter();
        paint(p, pos2(r.left() + 30.0, r.center().y), 46.0, w.sky, w.day, theme.fg);
        p.text(pos2(r.left() + 66.0, r.center().y), Align2::LEFT_CENTER, deg(w.temp), FontId::proportional(38.0), theme.fg);
        p.text(pos2(r.right(), r.center().y - 10.0), Align2::RIGHT_CENTER, &w.place, FontId::proportional(15.0), theme.fg);
        p.text(pos2(r.right(), r.center().y + 10.0), Align2::RIGHT_CENTER, name(w.sky), FontId::proportional(12.0), dim);
        ui.label(
            RichText::new(format!("{} {}   {} {}   {} {:.0} {}", l("Hissedilen", "Feels like"), deg(w.feels), l("Nem", "Humidity"), crate::i18n::pct(w.humidity as f32), l("Rüzgar", "Wind"), w.wind, l("km/sa", "km/h")))
                .size(11.5)
                .color(dim),
        );
        ui.add_space(6.0);
        // The week's span: each day's bar shows where it lies in it.
        let come = icons::grow(ui, 0.1, 0.5);
        let (lo, hi) = w.days.iter().fold((f64::MAX, f64::MIN), |a, d| (a.0.min(d.2), a.1.max(d.3)));
        icons::card(ui, theme, |ui| for (i, (date, s, min, max)) in w.days.iter().enumerate() {
            let (r, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 27.0), Sense::hover());
            let r = r.shrink2(vec2(6.0, 0.0));
            let (p, y) = (ui.painter(), r.center().y);
            let day = if i == 0 { l("Bugün", "Today") } else { crate::calendar::day_name(date).unwrap_or("") };
            p.text(pos2(r.left(), y), Align2::LEFT_CENTER, day, FontId::proportional(13.0), theme.fg);
            paint(p, pos2(r.left() + 92.0, y), 18.0, *s, true, theme.fg);
            p.text(pos2(r.left() + 140.0, y), Align2::RIGHT_CENTER, deg(*min), FontId::proportional(13.0), dim);
            p.text(pos2(r.right(), y), Align2::RIGHT_CENTER, deg(*max), FontId::proportional(13.0), theme.fg);
            let track = Rect::from_min_max(pos2(r.left() + 150.0, y - 2.0), pos2(r.right() - 34.0, y + 2.0));
            let at = |t: f64| track.left() + track.width() * ((t - lo) / (hi - lo).max(1.0)) as f32;
            p.rect_filled(track, 2, theme.fg.gamma_multiply(0.12));
            p.rect_filled(Rect::from_min_max(pos2(at(*min), track.top()), pos2((at(*min) + (at(*max) - at(*min)) * come).max(at(*min) + 4.0), track.bottom())), 2, theme.accent);
        });
        ui.add_space(2.0);
        ui.label(RichText::new("open-meteo.com").size(10.0).color(theme.fg.gamma_multiply(0.4)));
    }
}

/// For the settings list.
pub fn icon(p: &Painter, c: Pos2, col: Color32) {
    cloud(p, c, 20.0, Color32::from_rgb(col.r(), col.g(), col.b()));
}

fn cloud(p: &Painter, c: Pos2, s: f32, col: Color32) {
    // One colour, no see-through overlaps: the parts are drawn opaque.
    for (x, y, r) in [(-0.24, 0.08, 0.17), (0.0, -0.05, 0.24), (0.24, 0.07, 0.18)] {
        p.circle_filled(c + vec2(x, y) * s, r * s, col);
    }
    p.rect_filled(Rect::from_min_max(c + vec2(-0.26, 0.04) * s, c + vec2(0.26, 0.25) * s), 0, col);
}

fn paint(p: &Painter, c: Pos2, s: f32, sky: Sky, day: bool, fg: Color32) {
    let (gold, blue) = (Color32::from_rgb(255, 196, 60), Color32::from_rgb(90, 170, 255));
    let dark = fg.r() < 128;
    let grey = if dark { Color32::from_rgb(105, 112, 124) } else { Color32::from_rgb(222, 228, 236) };
    let sun = |c: Pos2, s: f32| {
        if !day {
            icons::paint(p, icons::Icon::Sleep, Rect::from_center_size(c, Vec2::splat(s * 0.9)), if dark { fg } else { Color32::from_rgb(214, 222, 255) });
            return;
        }
        p.circle_filled(c, 0.23 * s, gold);
        for i in 0..8 {
            let d = Vec2::angled(i as f32 * std::f32::consts::FRAC_PI_4);
            p.line_segment([c + d * 0.34 * s, c + d * 0.46 * s], Stroke::new((0.075 * s).max(1.2), gold));
        }
    };
    let up = c - vec2(0.0, 0.12 * s);
    match sky {
        Sky::Clear => sun(c, s),
        Sky::Partly => {
            sun(c + vec2(0.16, -0.16) * s, s * 0.78);
            cloud(p, c + vec2(-0.08, 0.14) * s, s * 0.85, grey);
        }
        Sky::Cloudy => cloud(p, c, s, grey),
        Sky::Fog => {
            for (i, w) in [0.32, 0.42, 0.3].iter().enumerate() {
                let y = (i as f32 - 1.0) * 0.22 * s;
                p.line_segment([c + vec2(-w * s, y), c + vec2(w * s, y)], Stroke::new((0.09 * s).max(1.5), grey));
            }
        }
        Sky::Rain => {
            cloud(p, up, s * 0.9, grey);
            for x in [-0.18, 0.02, 0.22] {
                p.line_segment([c + vec2(x, 0.2) * s, c + vec2(x - 0.07, 0.42) * s], Stroke::new((0.08 * s).max(1.4), blue));
            }
        }
        Sky::Snow => {
            cloud(p, up, s * 0.9, grey);
            for (x, y) in [(-0.2, 0.26), (0.02, 0.38), (0.22, 0.26)] {
                p.circle_filled(c + vec2(x, y) * s, (0.06 * s).max(1.2), if dark { blue } else { Color32::WHITE });
            }
        }
        Sky::Storm => {
            cloud(p, up, s * 0.9, grey);
            let b = [(0.06, 0.08), (-0.1, 0.28), (0.0, 0.28), (-0.06, 0.48), (0.14, 0.22), (0.03, 0.22)].map(|(x, y)| c + vec2(x, y) * s);
            p.add(Shape::convex_polygon(vec![b[0], b[1], b[2], b[5]], gold, Stroke::NONE));
            p.add(Shape::convex_polygon(vec![b[2], b[3], b[4], b[5]], gold, Stroke::NONE));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BODY: &str = r#"{"current":{"time":"2026-12-29T12:00","temperature_2m":-0.4,"apparent_temperature":-3.2,"relative_humidity_2m":81,"wind_speed_10m":12.3,"weather_code":71,"is_day":1},
        "daily":{"time":["2026-12-29","2026-12-30","2026-12-31"],"weather_code":[71,3,95],"temperature_2m_max":[2.1,4.0,9.4],"temperature_2m_min":[-5.0,-2.2,1.0]}}"#;

    #[test]
    fn reads_the_answers() {
        assert_eq!(parse_place(r#"{"results":[{"name":"Ankara","latitude":39.9,"longitude":32.8}]}"#), Some((39.9, 32.8, "Ankara".into())));
        assert_eq!(parse_place(r#"{"generationtime_ms":0.5}"#), None); // no such city
        let r = parse_report(BODY, "X".into()).unwrap();
        assert_eq!((deg(r.temp).as_str(), r.sky, r.day, r.days.len()), ("0°", Sky::Snow, true, 3));
        assert_eq!(r.days[2], ("2026-12-31".into(), Sky::Storm, 1.0, 9.4));
        assert!(parse_report("<html>", "X".into()).is_none());
    }

    #[test]
    #[ignore = "asks open-meteo.com"]
    fn a_real_city_answers() {
        let r = fetch("İstanbul").expect("an answer");
        assert!(r.days.len() == 5 && (-40.0..50.0).contains(&r.temp), "{r:?}");
        assert!(fetch("qqqqzzzzxx").is_none());
    }

    #[test]
    #[ignore = "draws to target/shots"]
    fn shot_weather() {
        let w = Weather { report: parse_report(BODY, "Ankara".into()), ..Weather::new() };
        crate::popup::shot("weather", Vec2::new(300.0, 260.0), move |ui, th| w.popup(ui, th));
        crate::popup::shot("weather-icons", Vec2::new(330.0, 60.0), |ui, th| {
            let (r, _) = ui.allocate_exact_size(Vec2::new(300.0, 36.0), Sense::hover());
            for (i, s) in [Sky::Clear, Sky::Partly, Sky::Cloudy, Sky::Fog, Sky::Rain, Sky::Snow, Sky::Storm].into_iter().enumerate() {
                paint(ui.painter(), pos2(r.left() + 18.0 + i as f32 * 38.0, r.center().y), 30.0, s, true, th.fg);
            }
            paint(ui.painter(), pos2(r.left() + 18.0 + 7.0 * 38.0, r.center().y), 30.0, Sky::Partly, false, th.fg);
        });
    }
}
