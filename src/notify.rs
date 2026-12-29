//! Windows' notifications on the dock ("notifications"): a bell with the number of unread ones, a
//! popup that lists them, and the live info pill (`island.rs`) for each new one.
//!
//! Read with `UserNotificationListener`, what Windows' own notification centre holds; nothing is
//! stored. It can not press a notification's own buttons: a click opens the app.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui::{self, pos2, vec2, Align2, Color32, ColorImage, FontId, Pos2, Rect, Sense, TextureHandle, TextureOptions, Vec2};
use windows::UI::Notifications::Management::{UserNotificationListener, UserNotificationListenerAccessStatus as Access};
use windows::UI::Notifications::{KnownNotificationBindings, NotificationKinds, UserNotification};

use crate::i18n::l;
use crate::icons::{self, line, pill, Icon};
use crate::popup::Theme;

/// The listener's change event needs a packaged app, so the list is read this often.
const EVERY: Duration = Duration::from_millis(1500);
/// Notifications of one app shown before "n more".
const FOLD: usize = 3;
/// Length of the bell's swing.
const RING_S: f32 = 0.9;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Item {
    pub id: u32,
    pub app: String,
    pub aumid: String,
    pub title: String,
    pub body: String,
    /// 100 ns since 1601, like FILETIME.
    pub time: i64,
}

enum Cmd {
    Remove(Vec<u32>),
}

/// `Shared::access`; 0 = not asked yet.
const ALLOWED: u8 = 1;
const DENIED: u8 = 2;

#[derive(Default)]
struct Shared {
    items: Mutex<Vec<Item>>,
    icons: Mutex<HashMap<String, Option<ColorImage>>>,
    on: AtomicBool,
    access: AtomicU8,
    read: AtomicBool,
}

#[derive(Default)]
pub struct Notify {
    shared: Arc<Shared>,
    tx: Option<Sender<Cmd>>,
    items: Vec<Item>,
    /// Ids already told on the dock (None: before the first list).
    told: Option<HashSet<u32>>,
    /// Ids that were in the list while the popup was open.
    read: HashSet<u32>,
    icons: HashMap<String, Option<TextureHandle>>,
    /// Unread when the popup opened, or came while it is open.
    fresh: HashSet<u32>,
    /// Apps whose whole list is shown.
    more: HashSet<String>,
    /// On their way out of the popup: when each starts to go.
    leaving: HashMap<u32, Instant>,
    /// When the last one left while the popup was open: "no notifications" fades in.
    emptied: Option<Instant>,
    /// When the popup was drawn last.
    seen: Option<Instant>,
    /// When the last new one came.
    rang: Option<Instant>,
}

/// The new ones since the last list, oldest first. What was there at the start is not news.
fn news(told: &mut Option<HashSet<u32>>, items: &[Item]) -> Vec<Item> {
    let ids = items.iter().map(|i| i.id).collect();
    let Some(before) = told.replace(ids) else { return Vec::new() };
    let mut v: Vec<Item> = items.iter().filter(|i| !before.contains(&i.id)).cloned().collect();
    v.sort_by_key(|i| i.time);
    v
}

fn read_one(n: &UserNotification) -> windows::core::Result<Item> {
    let mut it = Item { id: n.Id()?, time: n.CreationTime()?.UniversalTime, ..Default::default() };
    if let Ok(a) = n.AppInfo() {
        it.aumid = a.AppUserModelId().map(|s| s.to_string()).unwrap_or_default();
        it.app = a.DisplayInfo().and_then(|d| d.DisplayName()).map(|s| s.to_string()).unwrap_or_default();
    }
    let lines: Vec<String> = n
        .Notification()?
        .Visual()?
        .GetBinding(&KnownNotificationBindings::ToastGeneric()?)?
        .GetTextElements()?
        .into_iter()
        .filter_map(|t| t.Text().ok())
        .map(|s| s.to_string().split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|s| !s.is_empty())
        .collect();
    it.title = lines.first().cloned().unwrap_or_default();
    it.body = lines.get(1..).unwrap_or_default().join(" · ");
    Ok(it)
}

fn list(ls: &UserNotificationListener) -> windows::core::Result<Vec<Item>> {
    let all = ls.GetNotificationsAsync(NotificationKinds::Toast)?.get()?;
    // One that can not be read (its app is gone) does not hide the others.
    let mut v: Vec<Item> = all.into_iter().filter_map(|n| read_one(&n).ok()).filter(|i| !(i.title.is_empty() && i.body.is_empty())).collect();
    v.sort_by_key(|i| std::cmp::Reverse(i.time));
    Ok(v)
}

fn worker(s: Arc<Shared>, rx: std::sync::mpsc::Receiver<Cmd>, ctx: egui::Context) {
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
    }
    let ls = match UserNotificationListener::Current() {
        Ok(l) => l,
        Err(e) => {
            crate::life_log(&format!("notifications: no listener: {e}"));
            s.access.store(DENIED, Ordering::Relaxed);
            return;
        }
    };
    let mut said = String::new();
    loop {
        match rx.recv_timeout(EVERY) {
            Ok(Cmd::Remove(ids)) => ids.into_iter().for_each(|id| {
                let _ = ls.RemoveNotification(id);
            }),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
        if !s.on.load(Ordering::Relaxed) || crate::game_paused() {
            continue;
        }
        let ok = ls.GetAccessStatus().is_ok_and(|a| a == Access::Allowed);
        s.access.store(if ok { ALLOWED } else { DENIED }, Ordering::Relaxed);
        let got = if ok { list(&ls) } else { Ok(Vec::new()) };
        // Only how it went, never what they say.
        let now = match &got {
            Ok(_) if ok => "notifications: reading".to_string(),
            Ok(_) => "notifications: access denied".to_string(),
            Err(e) => format!("notifications: {e}"),
        };
        if now != said {
            crate::life_log(&now);
            said = now;
        }
        let Ok(items) = got else { continue };
        for i in &items {
            let known = s.icons.lock().unwrap_or_else(|e| e.into_inner()).contains_key(&i.aumid);
            if !known {
                let img = (!i.aumid.is_empty()).then(|| crate::apps::shell_item_icon(&crate::apps::apps_folder(&i.aumid), true)).flatten();
                s.icons.lock().unwrap_or_else(|e| e.into_inner()).insert(i.aumid.clone(), img);
            }
        }
        let mut cur = s.items.lock().unwrap_or_else(|e| e.into_inner());
        let changed = *cur != items;
        *cur = items;
        drop(cur);
        if ok {
            s.read.store(true, Ordering::Release);
        }
        if changed {
            ctx.request_repaint();
        }
    }
}

/// "şimdi", "5 dk", "3 sa", "2 g" since `time`.
fn ago(time: i64) -> String {
    let now = unsafe { windows::Win32::System::SystemInformation::GetSystemTimeAsFileTime() };
    let now = ((now.dwHighDateTime as i64) << 32) | now.dwLowDateTime as i64;
    let s = ((now - time) / 10_000_000).max(0);
    match s {
        0..=59 => l("şimdi", "now").to_string(),
        60..=3599 => format!("{} {}", s / 60, l("dk", "min")),
        3600..=86_399 => format!("{} {}", s / 3600, l("sa", "h")),
        _ => format!("{} {}", s / 86_400, l("g", "d")),
    }
}

/// Shell name that opens the app of `aumid`; None for Windows' own and made-up ids, which open nothing.
pub fn target(aumid: &str) -> Option<String> {
    let none = aumid.is_empty() || ["Windows.", "NotifyIconGeneratedAumid_"].iter().any(|p| aumid.starts_with(p));
    (!none).then(|| crate::apps::apps_folder(aumid))
}

impl Notify {
    /// Once a second: takes the newest list; the notifications that just came.
    /// Made-up notifications.
    #[cfg(test)]
    pub fn sample() -> Self {
        let now = unsafe { windows::Win32::System::SystemInformation::GetSystemTimeAsFileTime() };
        let now = ((now.dwHighDateTime as i64) << 32) | now.dwLowDateTime as i64;
        let of = |id: u32, app: &str, min: i64, title: &str, body: &str| Item { id, app: app.into(), aumid: app.into(), title: title.into(), body: body.into(), time: now - min * 600_000_000 };
        let items = vec![
            of(9, "Discord", 0, "Emma", "Are you joining the game tonight? We start at nine, do not be late, everyone will be there and seats may run out."),
            of(8, "Discord", 4, "Lucas", "Sounds good"),
            of(7, "Google Chrome", 12, "Download complete", ""),
            of(6, "Discord", 50, "Movie night on Friday: who is coming, and what do we watch?", "Vote in the channel"),
            of(5, "Discord", 90, "Emma", "Where are you?"),
            of(4, "Steam", 3000, "Game updated", "Ready to play"),
        ];
        Self { items, read: [4, 5, 6].into(), ..Default::default() }
    }

    pub fn tick(&mut self, ctx: &egui::Context, on: bool) -> Vec<Item> {
        #[cfg(test)]
        if crate::popup::SAMPLE.load(std::sync::atomic::Ordering::Relaxed) {
            return Vec::new();
        }
        self.shared.on.store(on, Ordering::Relaxed);
        if !on {
            // Turned on again later: what came meanwhile is not news.
            self.told = None;
            self.shared.read.store(false, Ordering::Relaxed);
            return Vec::new();
        }
        if self.tx.is_none() {
            let (tx, rx) = channel();
            let (s, c) = (self.shared.clone(), ctx.clone());
            let _ = std::thread::Builder::new().name("notify".into()).spawn(move || worker(s, rx, c));
            self.tx = Some(tx);
        }
        if !self.shared.read.load(Ordering::Acquire) {
            return Vec::new();
        }
        self.sweep(); // the popup closed meanwhile
        self.items = self.shared.items.lock().unwrap_or_else(|e| e.into_inner()).clone();
        self.read.retain(|id| self.items.iter().any(|i| i.id == *id));
        let v = news(&mut self.told, &self.items);
        if !v.is_empty() {
            self.rang = Some(Instant::now());
        }
        v
    }

    pub fn icon(&mut self, ctx: &egui::Context, aumid: &str) -> Option<TextureHandle> {
        if let Some(t) = self.icons.get(aumid) {
            return t.clone();
        }
        let img = self.shared.icons.lock().unwrap_or_else(|e| e.into_inner()).get(aumid)?.clone();
        let tex = img.map(|i| ctx.load_texture(format!("notify-{aumid}"), crate::apps::dock_icon(i, ctx.pixels_per_point()), TextureOptions::LINEAR));
        self.icons.insert(aumid.to_string(), tex.clone());
        tex
    }

    fn unread(&self) -> usize {
        self.items.iter().filter(|i| !self.read.contains(&i.id)).count()
    }

    pub fn tip(&self) -> String {
        match self.unread() {
            0 => l("Bildirimler", "Notifications").to_string(),
            1 => format!("1 {}", l("yeni bildirim", "new notification")),
            n => format!("{n} {}", l("yeni bildirim", "new notifications")),
        }
    }

    /// Bell with the unread count; it swings when something comes.
    pub fn tile(&self, ui: &mut egui::Ui, theme: Theme) -> egui::Response {
        let resp = crate::tray::glyph_tile(ui, theme, 36.0, "");
        let p = ui.painter();
        let t = self.rang.map_or(1.0, |r| (r.elapsed().as_secs_f32() / RING_S).min(1.0));
        if t < 1.0 {
            ui.ctx().request_repaint();
        }
        let swing = (t * 30.0).sin() * 3.0 * (1.0 - t);
        let c = resp.rect.center() + vec2(swing, 0.0);
        icons::paint(p, Icon::Bell, Rect::from_center_size(c, Vec2::splat(18.0)), theme.fg);
        let n = self.unread();
        if n > 0 {
            let text = if n > 9 { "9+".to_string() } else { n.to_string() };
            let g = p.layout_no_wrap(text, FontId::proportional(9.5), Color32::WHITE);
            let grow = 1.0 + 0.35 * (t * std::f32::consts::PI).sin().max(0.0);
            let r = Rect::from_center_size(resp.rect.center() + vec2(8.0, -8.0), vec2((g.size().x + 7.0).max(14.0), 14.0) * grow);
            p.rect_filled(r, r.height() / 2.0, Color32::from_rgb(235, 64, 64));
            p.galley(r.center() - g.size() / 2.0, g, Color32::WHITE);
        }
        resp
    }

    fn remove(&mut self, ids: Vec<u32>) {
        self.items.retain(|i| !ids.contains(&i.id));
        // The list the worker already has too, or they would come back for a moment.
        self.shared.items.lock().unwrap_or_else(|e| e.into_inner()).retain(|i| !ids.contains(&i.id));
        if let Some(tx) = &self.tx {
            let _ = tx.send(Cmd::Remove(ids));
        }
    }

    /// The notification that was clicked (it leaves the list): the caller opens its app.
    pub fn popup(&mut self, ui: &mut egui::Ui, theme: Theme) -> Option<Item> {
        // Just opened: what is unread now keeps its dot while the popup is up.
        let now = Instant::now();
        if self.seen.is_none_or(|t| now - t > Duration::from_millis(400)) {
            self.fresh.clear();
            self.more.clear();
        }
        self.seen = Some(now);
        self.sweep();
        self.fresh.extend(self.items.iter().map(|i| i.id).filter(|id| !self.read.contains(id)));
        self.fresh.retain(|id| self.items.iter().any(|i| i.id == *id));
        self.read = self.items.iter().map(|i| i.id).collect();
        let (mut open, mut gone) = (None, Vec::new());
        let new = (!self.fresh.is_empty()).then(|| format!("{} {}", self.fresh.len(), l("yeni", "new")));
        icons::header(ui, theme, l("Bildirimler", "Notifications"), new, |ui| {
            if icons::button(ui, theme, Icon::Gear, l("Windows bildirim ayarları", "Windows notification settings")).clicked() {
                crate::open("ms-settings:notifications");
            }
            if !self.items.is_empty() && pill(ui, l("Tümünü temizle", "Clear all"), theme.card, theme.fg, true).clicked() {
                gone = self.items.iter().map(|i| i.id).collect();
            }
        });
        if self.items.is_empty() {
            let k = self.emptied.map_or(1.0, |t| (t.elapsed().as_secs_f32() / 0.25).min(1.0));
            if k < 1.0 {
                ui.ctx().request_repaint();
            }
            ui.scope(|ui| {
                ui.multiply_opacity(k);
                self.empty(ui, theme);
            });
        } else {
            let items = self.items.clone();
            let groups = groups(&items);
            crate::popup::scroll(ui, 440.0, |ui| {
                ui.spacing_mut().item_spacing.y = 8.0;
                // What comes while the popup is open opens from nothing.
                let new = icons::since(ui) > 0.5;
                for g in &groups {
                    let id = egui::Id::new(("notify-app", group_key(g[0])));
                    // All of it goes: as one card, when the last of its notifications does.
                    let all = g.iter().map(|i| self.leaving.get(&i.id)).collect::<Option<Vec<_>>>().and_then(|v| v.into_iter().max().copied());
                    match all.filter(|t| *t <= now) {
                        Some(t) => icons::leave(ui, id, (now - t).as_secs_f32(), |ui| self.group(ui, theme, g, new, Some(t), &mut open, &mut gone)),
                        None => icons::fold(ui, id, new, true, |ui, _| self.group(ui, theme, g, new, None, &mut open, &mut gone)),
                    }
                }
            });
        }
        if let Some(i) = &open {
            gone.push(i.id);
        }
        // One card after the other, at most a quarter of a second in all; an app's go together.
        let mut keys: Vec<String> = Vec::new();
        for i in self.items.iter().filter(|i| gone.contains(&i.id)) {
            let key = group_key(i);
            let n = keys.iter().position(|k| k == key).unwrap_or_else(|| {
                keys.push(key.to_string());
                keys.len() - 1
            });
            let wait = Duration::from_millis(if icons::moving() { (n as u64 * 60).min(240) } else { 0 });
            self.leaving.entry(i.id).or_insert(now + wait);
        }
        if !self.leaving.is_empty() {
            ui.ctx().request_repaint();
        }
        open
    }

    /// Removes the notifications whose way out is over.
    fn sweep(&mut self) {
        let over = Duration::from_secs_f32(if icons::moving() { icons::LEAVE_S } else { 0.0 });
        let ids: Vec<u32> = self.leaving.iter().filter(|(_, t)| Instant::now() > **t + over).map(|(id, _)| *id).collect();
        if !ids.is_empty() {
            self.leaving.retain(|id, _| !ids.contains(id));
            self.remove(ids);
            if self.items.is_empty() {
                self.emptied = Some(Instant::now());
            }
        }
    }

    /// Nothing to show: why, in the middle.
    fn empty(&self, ui: &mut egui::Ui, theme: Theme) {
        let denied = self.shared.access.load(Ordering::Relaxed) == DENIED;
        let (title, sub) = if denied {
            (l("Bildirimler okunamıyor", "Notifications can not be read"), l("Windows izin vermiyor", "Windows does not allow it"))
        } else {
            (l("Hepsi bu kadar", "All caught up"), l("Yeni bildirim yok", "No new notifications"))
        };
        icons::empty(ui, theme, Icon::Bell, title, sub);
        if denied {
            ui.vertical_centered(|ui| {
                if pill(ui, l("İzin ayarını aç", "Open the permission"), theme.accent.gamma_multiply(0.35), theme.fg, true).clicked() {
                    crate::open("ms-settings:privacy-notifications");
                }
            });
        }
    }

    /// One app's card: its icon and name, then its notifications, newest first.
    fn group(&mut self, ui: &mut egui::Ui, theme: Theme, g: &[&Item], new: bool, whole: Option<Instant>, open: &mut Option<Item>, gone: &mut Vec<u32>) {
        let key = group_key(g[0]);
        let all = self.more.contains(key);
        let tex = self.icon(ui.ctx(), &g[0].aumid);
        icons::card(ui, theme, |ui| {
            let (r, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 28.0), Sense::hover());
            let slot = Rect::from_center_size(pos2(r.left() + 17.0, r.center().y), Vec2::splat(20.0));
            match &tex {
                Some(t) => {
                    ui.painter().image(t.id(), slot, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
                }
                None => icons::paint(ui.painter(), Icon::Bell, slot.shrink(2.0), theme.fg),
            }
            let name = if g[0].app.is_empty() { "Windows" } else { &g[0].app };
            let name = line(ui, name, 12.5, theme.fg.gamma_multiply(0.85), 1, r.width() - 110.0);
            let x = slot.right() + 9.0;
            let end = x + name.size().x;
            ui.painter().galley(pos2(x, r.center().y - name.size().y / 2.0), name, theme.fg);
            if g.len() > 1 {
                let n = line(ui, &g.len().to_string(), 10.5, theme.fg.gamma_multiply(0.8), 1, 60.0);
                let b = Rect::from_center_size(pos2(end + 16.0, r.center().y), vec2((n.size().x + 10.0).max(18.0), 16.0));
                ui.painter().rect_filled(b, 8, theme.fg.gamma_multiply(0.12));
                ui.painter().galley(b.center() - n.size() / 2.0, n, theme.fg);
                if cross(ui, theme, pos2(r.right() - 16.0, r.center().y), resp.id.with("all"), resp.contains_pointer()) {
                    gone.extend(g.iter().map(|i| i.id));
                }
            }
            let mut n = 0;
            for i in g {
                // Together with its whole app (`whole`) it goes as part of the card.
                let left = self.leaving.get(&i.id).copied().filter(|t| *t <= Instant::now() && Some(*t) != whole);
                let goes = left.is_some();
                let show = all || n < FOLD;
                n += usize::from(!goes);
                let id = egui::Id::new(("notify", i.id));
                let fresh = self.fresh.contains(&i.id);
                let hit = match left {
                    Some(_) if !show => None,
                    Some(t) => icons::leave(ui, id, t.elapsed().as_secs_f32(), |ui| entry(ui, theme, i, fresh)),
                    // Past the first ones: closed until "n more" is clicked.
                    None => icons::fold(ui, id, new || n > FOLD, show, |ui, _| entry(ui, theme, i, fresh)),
                };
                match hit {
                    _ if goes => {}
                    Some(true) => *open = Some((*i).clone()),
                    Some(false) => gone.push(i.id),
                    None => {}
                }
            }
            icons::fold(ui, egui::Id::new(("notify-more", key)), n <= FOLD, n > FOLD, |ui, _| {
                let text = if all { l("Daha az göster", "Show less").to_string() } else { format!("{} {}", n.saturating_sub(FOLD).max(1), l("bildirim daha", "more")) };
                let (r, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 26.0), Sense::click());
                if resp.hovered() {
                    ui.painter().rect_filled(r, 9, theme.fg.gamma_multiply(0.08));
                }
                ui.painter().text(r.center(), Align2::CENTER_CENTER, text, FontId::proportional(12.0), theme.fg.gamma_multiply(if resp.hovered() { 0.95 } else { 0.65 }));
                if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() && !self.more.remove(key) {
                    self.more.insert(key.to_string());
                }
            });
        });
    }
}

/// What a notification is grouped by: its app.
fn group_key(i: &Item) -> &str {
    if i.aumid.is_empty() { &i.app } else { &i.aumid }
}

/// The notifications by app, the app with the newest one first (`items` is newest first).
fn groups(items: &[Item]) -> Vec<Vec<&Item>> {
    let mut out: Vec<Vec<&Item>> = Vec::new();
    for i in items {
        match out.iter_mut().find(|g| group_key(g[0]) == group_key(i)) {
            Some(g) => g.push(i),
            None => out.push(vec![i]),
        }
    }
    out
}

/// Round × at `c`, seen with `show`. True when clicked.
fn cross(ui: &egui::Ui, theme: Theme, c: Pos2, id: egui::Id, show: bool) -> bool {
    let resp = ui.interact(Rect::from_center_size(c, Vec2::splat(20.0)), id, Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
    if show || resp.hovered() {
        ui.painter().circle_filled(c, 9.0, theme.fg.gamma_multiply(if resp.hovered() { 0.24 } else { 0.1 }));
        icons::paint(ui.painter(), Icon::Close, Rect::from_center_size(c, Vec2::splat(9.0)), theme.fg.gamma_multiply(0.85));
    }
    resp.clicked()
}

/// One notification in its app's card: Some(true) = clicked, Some(false) = its × was.
fn entry(ui: &mut egui::Ui, theme: Theme, i: &Item, fresh: bool) -> Option<bool> {
    let w = ui.available_width();
    let time = line(ui, &ago(i.time), 11.0, theme.fg.gamma_multiply(0.55), 1, 60.0);
    let title = line(ui, if i.title.is_empty() { &i.body } else { &i.title }, 13.5, theme.fg, 2, w - 36.0 - 20.0 - time.size().x);
    let body = (!i.title.is_empty() && !i.body.is_empty()).then(|| line(ui, &i.body, 12.0, theme.fg.gamma_multiply(0.68), 3, w - 48.0));
    let h = 14.0 + title.size().y + body.as_ref().map_or(0.0, |b| b.size().y + 2.0);
    let (r, resp) = ui.allocate_exact_size(Vec2::new(w, h), Sense::click());
    let over = resp.contains_pointer();
    let k = icons::ease(ui, resp.id.with("h"), over, 0.12);
    if k > 0.0 {
        ui.painter().rect_filled(r, 9, theme.fg.gamma_multiply(k * if resp.is_pointer_button_down_on() { 0.14 } else { 0.08 }));
    }
    let top = r.top() + 7.0;
    let mid = top + 9.0;
    if fresh {
        ui.painter().circle_filled(pos2(r.left() + 17.0, mid), 3.5, theme.accent);
    }
    let x = r.left() + 36.0;
    let below = top + title.size().y + 2.0;
    ui.painter().galley(pos2(x, top), title, theme.fg);
    if let Some(b) = body {
        ui.painter().galley(pos2(x, below), b, theme.fg);
    }
    // The × takes the time's place under the pointer.
    if !over {
        ui.painter().galley(pos2(r.right() - 9.0 - time.size().x, mid - time.size().y / 2.0), time, theme.fg);
    }
    if cross(ui, theme, pos2(r.right() - 16.0, mid), resp.id.with("x"), over) {
        return Some(false);
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked().then_some(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: u32, title: &str, body: &str) -> Item {
        Item { id, app: "Discord".into(), title: title.into(), body: body.into(), time: id as i64, ..Default::default() }
    }

    #[test]
    fn only_what_comes_after_the_first_list_is_news() {
        let mut told = None;
        assert!(news(&mut told, &[item(1, "a", "")]).is_empty());
        let ids = |v: Vec<Item>| v.iter().map(|i| i.id).collect::<Vec<_>>();
        assert_eq!(ids(news(&mut told, &[item(3, "c", ""), item(2, "b", ""), item(1, "a", "")])), [2, 3]);
        assert!(news(&mut told, &[item(3, "c", "")]).is_empty());
    }

    #[test]
    fn grouped_by_app_newest_app_first() {
        let of = |id, aumid: &str| Item { aumid: aumid.into(), ..item(id, "t", "") };
        let v = [of(5, "b"), of(4, "a"), of(3, "b"), of(2, "c")];
        assert_eq!(groups(&v).iter().map(|g| g.iter().map(|i| i.id).collect()).collect::<Vec<Vec<u32>>>(), [vec![5, 3], vec![4], vec![2]]);
    }

    #[test]
    fn thrown_out_ones_leave_after_their_animation() {
        let mut n = Notify { items: vec![item(2, "b", ""), item(1, "a", "")], ..Default::default() };
        let now = Instant::now();
        n.leaving = [(1, now - Duration::from_secs(1)), (2, now + Duration::from_secs(5))].into();
        n.sweep();
        assert_eq!((n.items.len(), n.items[0].id, n.leaving.len()), (1, 2, 1));
        assert!(n.emptied.is_none());
        n.leaving = [(2, now - Duration::from_secs(1))].into();
        n.sweep();
        assert!(n.items.is_empty() && n.leaving.is_empty() && n.emptied.is_some());
    }

    #[test]
    fn only_real_apps_open() {
        assert!(target("Chrome").is_some() && target("Claude_x!Claude").is_some());
        assert!(target("").is_none() && target("Windows.SystemToast.Usb").is_none() && target("NotifyIconGeneratedAumid_12").is_none());
    }

    #[test]
    #[ignore = "reads this PC's notifications"]
    fn real_list() {
        let v = list(&UserNotificationListener::Current().unwrap()).unwrap();
        eprintln!("{} read, {} without an app name", v.len(), v.iter().filter(|i| i.app.is_empty()).count());
    }

    #[test]
    #[ignore = "draws to target/shots"]
    fn shot_notify() {
        let mk = Notify::sample;
        let past = |n: &mut Notify| {
            n.seen = Some(Instant::now());
        };
        let mut n = mk();
        crate::popup::shot("notify", Vec2::new(360.0, 520.0), move |ui, th| {
            past(&mut n);
            n.popup(ui, th);
        });
        // Half way: Lucas's leaves, and so does all of Chrome.
        let mut n = mk();
        crate::popup::shot("notify-move", Vec2::new(360.0, 520.0), move |ui, th| {
            n.seen = Some(Instant::now());
            n.leaving = [(8, Instant::now()), (7, Instant::now())].into(); // each frame: never over
            n.popup(ui, th);
        });
        let mut n = mk();
        crate::popup::shot("notify-open", Vec2::new(360.0, 520.0), move |ui, th| {
            icons::set_opened(ui.ctx(), Instant::now() - Duration::from_millis(150));
            n.seen = Some(Instant::now());
            n.popup(ui, th);
        });
        // They come in, one is thrown out, then the rest.
        let t0 = |t: f32| Instant::now() - Duration::from_secs_f32(t);
        let mut n = mk();
        crate::popup::film("notify", Vec2::new(360.0, 520.0), 5.0, move |ui, th, t| {
            n.seen = Some(Instant::now());
            let start = t0(t);
            // As a click on Chrome's × and on "Clear all" does it.
            for (at, ids) in [(1.6, &[(7, 0)][..]), (3.0, &[(9, 0), (8, 0), (6, 0), (5, 0), (4, 60)])] {
                if t >= at && t < at + 0.3 {
                    for (id, wait) in ids.iter().filter(|(id, _)| n.items.iter().any(|i| i.id == *id)) {
                        n.leaving.entry(*id).or_insert(start + Duration::from_secs_f32(at) + Duration::from_millis(*wait));
                    }
                }
            }
            n.popup(ui, th);
        });
        let mut n = Notify::default();
        crate::popup::shot("notify-empty", Vec2::new(360.0, 200.0), move |ui, th| {
            n.popup(ui, th);
        });
        let n = mk();
        crate::popup::shot("notify-tile", Vec2::new(70.0, 70.0), move |ui, th| {
            n.tile(ui, th);
        });
    }
}
