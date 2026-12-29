//! Window layouts ("Oyun", "İş"...): which apps are open and where their windows stand, saved under
//! a name; one click opens what is missing and puts every window back in place.

use std::path::PathBuf;
use std::time::Duration;

use eframe::egui::{self, pos2, vec2, Rect, RichText, Sense, Stroke, StrokeKind, Vec2};
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Gdi::{MonitorFromRect, MONITOR_DEFAULTTONULL};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::i18n::l;
use crate::icons::{self, Icon};
use crate::popup::Theme;
use crate::{apps, shell};

#[derive(Clone, Copy, Debug, PartialEq)]
enum State {
    Normal,
    Max,
    Min,
}

#[derive(Clone, Debug, PartialEq)]
struct Place {
    /// What opens the app (exe or AppsFolder item) and `apps::key` of its windows.
    path: String,
    key: String,
    state: State,
    /// Screen px: left, top, right, bottom.
    rect: [i32; 4],
    title: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Layout {
    name: String,
    places: Vec<Place>,
}

fn dir() -> PathBuf {
    crate::config::path().with_file_name("layouts")
}

/// A name that can be a file name.
fn clean(name: &str) -> String {
    let s: String = name.chars().filter(|c| !c.is_control() && !r#"\/:*?"<>|"#.contains(*c)).take(40).collect();
    s.trim().trim_end_matches('.').to_string()
}

fn to_text(places: &[Place]) -> String {
    places
        .iter()
        .map(|p| {
            let s = match p.state {
                State::Normal => "normal",
                State::Max => "max",
                State::Min => "min",
            };
            let [a, b, c, d] = p.rect;
            format!("{s}\t{a}\t{b}\t{c}\t{d}\t{}\t{}\t{}\n", p.path, p.key, p.title.replace(['\t', '\n', '\r'], " "))
        })
        .collect()
}

/// Lines that do not read are left out.
fn parse(text: &str) -> Vec<Place> {
    text.lines()
        .filter_map(|line| {
            let f: Vec<&str> = line.splitn(8, '\t').collect();
            let state = match *f.first()? {
                "normal" => State::Normal,
                "max" => State::Max,
                "min" => State::Min,
                _ => return None,
            };
            let mut rect = [0; 4];
            for (r, s) in rect.iter_mut().zip(f.get(1..5)?) {
                *r = s.parse().ok()?;
            }
            Some(Place { state, rect, path: f.get(5)?.to_string(), key: f.get(6)?.to_string(), title: f.get(7)?.to_string() })
        })
        .collect()
}

fn list() -> Vec<Layout> {
    let mut v: Vec<Layout> = std::fs::read_dir(dir())
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "txt"))
        .filter_map(|p| Some(Layout { name: p.file_stem()?.to_string_lossy().into_owned(), places: parse(&std::fs::read_to_string(&p).ok()?) }))
        .collect();
    v.sort_by_key(|l| l.name.to_lowercase());
    v
}

fn arr(r: RECT) -> [i32; 4] {
    [r.left, r.top, r.right, r.bottom]
}

/// The windows open now.
fn capture() -> Vec<Place> {
    let own = std::env::current_exe().map(|p| p.to_string_lossy().to_lowercase()).unwrap_or_default();
    shell::open_windows()
        .iter()
        .filter(|w| apps::key(w) != own)
        .filter_map(|w| {
            let path = crate::window_path(Some(w))?.to_string_lossy().into_owned();
            let mut wp = WINDOWPLACEMENT { length: std::mem::size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
            let mut r = RECT::default();
            unsafe {
                GetWindowPlacement(w.hwnd, &mut wp).ok()?;
                GetWindowRect(w.hwnd, &mut r).ok()?;
            }
            let state = match unsafe { (IsIconic(w.hwnd).as_bool(), IsZoomed(w.hwnd).as_bool()) } {
                (true, _) => State::Min,
                (_, true) => State::Max,
                _ => State::Normal,
            };
            // A window snapped to an edge stands where `GetWindowRect` says, not at its "normal"
            // place. A maximized one keeps its own, unless that lies on another screen.
            let n = wp.rcNormalPosition;
            let mid = POINT { x: (n.left + n.right) / 2, y: (n.top + n.bottom) / 2 };
            let on = mid.x >= r.left && mid.x < r.right && mid.y >= r.top && mid.y < r.bottom;
            let rect = match state {
                State::Normal => arr(r),
                State::Max if !on => {
                    let (dx, dy) = ((r.right - r.left) / 8, (r.bottom - r.top) / 8);
                    [r.left + dx, r.top + dy, r.right - dx, r.bottom - dy]
                }
                _ => arr(n),
            };
            Some(Place { path, key: apps::key(w), state, rect, title: w.title.clone() })
        })
        .collect()
}

/// Which open window (key, title) each place gets: the same app, first of all the same title. No
/// window is taken twice.
fn assign(places: &[Place], open: &[(String, String)]) -> Vec<Option<usize>> {
    let mut used = vec![false; open.len()];
    let mut out = vec![None; places.len()];
    for same_title in [true, false] {
        for (p, o) in places.iter().zip(&mut out).filter(|(_, o)| o.is_none()) {
            *o = open.iter().enumerate().position(|(i, w)| !used[i] && w.0 == p.key && (!same_title || w.1 == p.title));
            if let Some(i) = *o {
                used[i] = true;
            }
        }
    }
    out
}

fn put(h: HWND, p: &Place) {
    let [left, top, right, bottom] = p.rect;
    let rect = RECT { left, top, right, bottom };
    let place = |cmd: SHOW_WINDOW_CMD| {
        let wp = WINDOWPLACEMENT { length: std::mem::size_of::<WINDOWPLACEMENT>() as u32, flags: WPF_ASYNCWINDOWPLACEMENT, showCmd: cmd.0 as u32, rcNormalPosition: rect, ..Default::default() };
        unsafe {
            let _ = SetWindowPlacement(h, &wp);
        }
    };
    unsafe {
        match p.state {
            State::Min => place(SW_SHOWMINNOACTIVE),
            State::Max => {
                // Down first: a window already maximized would stay on its screen.
                place(SW_SHOWNOACTIVATE);
                place(SW_SHOWMAXIMIZED);
            }
            State::Normal => {
                place(SW_SHOWNOACTIVATE);
                // Its screen may be unplugged by now: then Windows' own choice above stands.
                if !MonitorFromRect(&rect, MONITOR_DEFAULTTONULL).is_invalid() {
                    let _ = SetWindowPos(h, None, left, top, right - left, bottom - top, SWP_NOZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS);
                }
            }
        }
    }
}

/// Opens and places everything, on a thread of its own.
fn apply(l: Layout) {
    std::thread::spawn(move || {
        let com = unsafe { windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED) }.is_ok();
        let mut todo = l.places;
        // Windows already given a place.
        let mut done: Vec<isize> = Vec::new();
        let mut round = |todo: &mut Vec<Place>| {
            let open: Vec<_> = shell::open_windows().into_iter().filter(|w| !done.contains(&(w.hwnd.0 as isize))).collect();
            let names: Vec<_> = open.iter().map(|w| (apps::key(w), w.title.clone())).collect();
            let got = assign(todo, &names);
            let mut placed: Vec<(isize, Place)> = Vec::new();
            for (p, i) in todo.iter().zip(&got) {
                if let Some(i) = i {
                    put(open[*i].hwnd, p);
                    done.push(open[*i].hwnd.0 as isize);
                    placed.push((open[*i].hwnd.0 as isize, p.clone()));
                }
            }
            let mut it = got.iter();
            todo.retain(|_| it.next().is_some_and(|g| g.is_none()));
            placed
        };
        round(&mut todo);
        // ponytail: each missing app is started once; its second window is placed only when the app
        // brings it back by itself (browsers do).
        let mut started: Vec<String> = Vec::new();
        for p in &todo {
            if !started.contains(&p.path) {
                started.push(p.path.clone());
                crate::open(&p.path);
            }
        }
        let mut late: Vec<(isize, Place)> = Vec::new();
        for _ in 0..50 {
            if todo.is_empty() && late.is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(500));
            // Once more half a second later: many apps move their window right after showing it.
            for (h, p) in late.drain(..) {
                put(HWND(h as _), &p);
            }
            late = round(&mut todo);
        }
        if com {
            unsafe { windows::Win32::System::Com::CoUninitialize() };
        }
    });
}

#[derive(Default)]
pub struct Layouts {
    list: Vec<Layout>,
    name: String,
    /// Asked once more before a layout is deleted.
    sure: Option<String>,
    error: Option<String>,
}

impl Layouts {
    /// Before the popup opens.
    pub fn refresh(&mut self) {
        (self.list, self.sure, self.error) = (list(), None, None);
    }

    fn save(&mut self) {
        let name = clean(&self.name);
        let r = std::fs::create_dir_all(dir()).and_then(|_| std::fs::write(dir().join(format!("{name}.txt")), to_text(&capture())));
        self.refresh();
        match r {
            Ok(()) => self.name.clear(),
            Err(e) => self.error = Some(format!("{}: {e}", l("Kaydedilemedi", "Could not save"))),
        }
    }

    /// False: close the popup.
    pub fn popup(&mut self, ui: &mut egui::Ui, theme: Theme) -> bool {
        icons::header(ui, theme, l("Pencere düzenleri", "Window layouts"), (!self.list.is_empty()).then(|| self.list.len().to_string()), |_| {});
        let mut stay = true;
        if self.list.is_empty() {
            ui.label(RichText::new(l("Pencerelerini yerleştir, bir ad yaz, kaydet. Tek tıkla geri gelir.", "Arrange your windows, type a name, save. One click brings them back.")).size(12.0).color(theme.fg.gamma_multiply(0.65)));
            ui.add_space(4.0);
        }
        let mut gone = None;
        crate::popup::scroll(ui, 300.0, |ui| {
            for lay in &self.list {
                ui.horizontal(|ui| {
                    let (r, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width() - 34.0, 46.0), Sense::click());
                    let p = ui.painter();
                    p.rect_filled(r, 12, if resp.hovered() { theme.fg.gamma_multiply(0.14) } else { theme.card });
                    sketch(p, Rect::from_center_size(pos2(r.left() + 34.0, r.center().y), vec2(52.0, 30.0)), &lay.places, theme);
                    p.text(pos2(r.left() + 70.0, r.center().y - 8.0), egui::Align2::LEFT_CENTER, &lay.name, egui::FontId::proportional(14.0), theme.fg);
                    p.text(pos2(r.left() + 70.0, r.center().y + 9.0), egui::Align2::LEFT_CENTER, format!("{} {}", lay.places.len(), if lay.places.len() == 1 { l("pencere", "window") } else { l("pencere", "windows") }), egui::FontId::proportional(11.0), theme.fg.gamma_multiply(0.6));
                    if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                        apply(lay.clone());
                        stay = false;
                    }
                    let sure = self.sure.as_deref() == Some(lay.name.as_str());
                    let (icon, tip) = if sure { (Icon::Check, l("Silinsin mi? Bir daha tıkla", "Delete it? Click again")) } else { (Icon::Close, l("Sil", "Delete")) };
                    if icons::button(ui, theme, icon, tip).clicked() {
                        if sure {
                            gone = Some(lay.name.clone());
                        } else {
                            self.sure = Some(lay.name.clone());
                        }
                    }
                });
            }
        });
        if let Some(n) = gone {
            let _ = std::fs::remove_file(dir().join(format!("{n}.txt")));
            self.refresh();
        }
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            let v = &mut ui.visuals_mut().widgets;
            for w in [&mut v.inactive, &mut v.hovered, &mut v.active] {
                w.corner_radius = 10.into();
            }
            let edit = ui.add(egui::TextEdit::singleline(&mut self.name).hint_text(l("Ad: Oyun, İş…", "Name: Game, Work…")).desired_width(ui.available_width() - 90.0).margin(vec2(8.0, 6.0)).background_color(theme.fg.gamma_multiply(0.1)));
            let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            let name = clean(&self.name);
            let replace = self.list.iter().any(|x| x.name.to_lowercase() == name.to_lowercase());
            let text = if replace { l("Değiştir", "Replace") } else { l("Kaydet", "Save") };
            let hit = ui.add_enabled(!name.is_empty(), egui::Button::new(text).fill(theme.card).corner_radius(14).min_size(vec2(72.0, 28.0))).clicked();
            if (hit || enter) && !name.is_empty() {
                self.save();
            }
        });
        if let Some(e) = &self.error {
            ui.label(RichText::new(e).size(11.0).color(egui::Color32::from_rgb(255, 120, 110)));
        }
        stay
    }
}

/// The layout drawn small.
fn sketch(p: &egui::Painter, r: Rect, places: &[Place], theme: Theme) {
    let (x, y, w, h) = unsafe { (GetSystemMetrics(SM_XVIRTUALSCREEN), GetSystemMetrics(SM_YVIRTUALSCREEN), GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1), GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1)) };
    p.rect_filled(r, 4, theme.fg.gamma_multiply(0.1));
    let p = p.with_clip_rect(r);
    let at = |px: i32, py: i32| pos2(r.left() + r.width() * (px - x) as f32 / w as f32, r.top() + r.height() * (py - y) as f32 / h as f32);
    // Topmost first in the list: drawn last.
    for q in places.iter().rev().filter(|q| q.state != State::Min) {
        let mut b = Rect::from_min_max(at(q.rect[0], q.rect[1]), at(q.rect[2], q.rect[3]));
        if q.state == State::Max {
            b = r; // ponytail: over all screens; its own screen's rect with several
        }
        p.rect(b.shrink(1.0), 2, theme.accent.gamma_multiply(0.35), Stroke::new(1.0_f32, theme.accent.gamma_multiply(0.9)), StrokeKind::Inside);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn place(key: &str, title: &str) -> Place {
        Place { path: format!(r"C:\{key}"), key: key.into(), state: State::Normal, rect: [-5, 10, 800, 600], title: title.into() }
    }

    #[test]
    fn text_round_trips_and_names_are_safe() {
        let v = vec![place("a.exe", "Bir\tbaşlık"), Place { state: State::Max, ..place("b.exe", "") }];
        let back = parse(&(to_text(&v) + "garbage\nmax\t1\tx\n"));
        assert_eq!((back.len(), back[0].title.as_str(), &back[1]), (2, "Bir başlık", &v[1]));
        assert_eq!((clean(r"..\..\a/b"), clean("  İş. "), clean("???")), ("....ab".into(), "İş".into(), String::new()));
    }

    #[test]
    fn windows_go_to_their_own_places() {
        let w = |k: &str, t: &str| (k.to_string(), t.to_string());
        let places = [place("c", "Mail"), place("c", "Video"), place("n", "x")];
        assert_eq!(assign(&places, &[w("c", "Video"), w("c", "News"), w("z", "x")]), [Some(1), Some(0), None]);
        assert_eq!(assign(&places, &[w("c", "New")]), [Some(0), None, None]);
    }

    /// Moves a real window of this test's own (Notepad-free: a plain STATIC one).
    #[test]
    fn a_window_goes_back() {
        unsafe {
            let h = CreateWindowExW(WS_EX_TOOLWINDOW, windows::core::w!("STATIC"), windows::core::w!("lgw-layout"), WS_OVERLAPPEDWINDOW, 10, 10, 200, 150, None, None, None, None).unwrap();
            let p = Place { rect: [120, 130, 520, 430], ..place("k", "t") };
            put(h, &p);
            let mut r = RECT::default();
            GetWindowRect(h, &mut r).unwrap();
            let _ = DestroyWindow(h);
            assert_eq!(arr(r), p.rect);
        }
    }

    #[test]
    #[ignore = "draws to target/shots"]
    fn shot_layouts() {
        let a = Place { rect: [0, 0, 960, 1080], ..place("a", "") };
        let b = Place { rect: [960, 0, 1920, 540], ..place("b", "") };
        let mut l = Layouts { list: vec![Layout { name: "İş".into(), places: vec![a.clone(), b] }, Layout { name: "Oyun".into(), places: vec![Place { state: State::Max, ..a }] }], ..Default::default() };
        crate::popup::shot("layouts", Vec2::new(300.0, 210.0), move |ui, th| {
            l.popup(ui, th);
        });
    }
}
