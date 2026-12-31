//! Song lyrics in the music player: fetched from LRCLIB (lrclib.net, free, no account) by the
//! track's title and artist, and only while the open player shows them; from NetEase Cloud Music
//! (music.163.com) when LRCLIB has no timed ones: it knows many remixes. Nothing else is sent.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui::{self, pos2, Color32, FontId, Rect, Sense, Vec2};

use crate::i18n::l;

/// Height the lyrics add to the player card.
pub const HEIGHT: f32 = 190.0;

#[derive(Default, Debug, PartialEq)]
pub struct Lyrics {
    /// (start ms, text), in order; an empty text is a break. Every start is 0 when not `synced`.
    lines: Vec<(i64, String)>,
    synced: bool,
}

#[derive(Clone)]
enum State {
    Loading,
    /// None: nobody has them.
    Done(Option<Arc<Lyrics>>),
    /// No answer (offline…), and when: asked again after a while.
    Failed(Instant),
}

/// The lyrics of the playing track and how the card is scrolled.
pub struct View {
    /// Tracks asked for, newest last: (title + artist, answer).
    known: Arc<Mutex<Vec<(String, State)>>>,
    /// The track showing and since when: a title that flits by is not asked for.
    track: (String, Instant),
    /// None: not shown yet, it starts at the sung line.
    scroll: Option<f32>,
    /// The user scrolled the lyrics: they stay there until this passes.
    free: Option<Instant>,
}

impl Default for View {
    fn default() -> Self {
        View { known: Default::default(), track: (String::new(), Instant::now()), scroll: None, free: None }
    }
}

impl View {
    /// Follow the playing track; asks for its lyrics when they are not known yet.
    pub fn track(&mut self, ctx: &egui::Context, title: &str, artist: &str, duration_ms: i64) {
        let key = format!("{title}\n{artist}");
        if self.track.0 != key {
            self.track = (key.clone(), Instant::now());
            (self.scroll, self.free) = (None, None);
        }
        // Players publish title, artist and length one after the other: let them settle.
        let wait = Duration::from_millis(if duration_ms > 0 { 800 } else { 3000 });
        let mut known = self.known.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(i) = known.iter().position(|k| k.0 == key) {
            if !matches!(known[i].1, State::Failed(at) if at.elapsed() > Duration::from_secs(30)) {
                return;
            }
            known.remove(i);
        }
        if title.is_empty() {
            return;
        }
        if self.track.1.elapsed() < wait {
            ctx.request_repaint_after(wait);
            return;
        }
        if known.len() > 40 {
            known.remove(0);
        }
        known.push((key.clone(), State::Loading));
        let (out, ctx, title, artist) = (self.known.clone(), ctx.clone(), title.to_string(), artist.to_string());
        std::thread::spawn(move || {
            let state = fetch(&title, &artist, duration_ms).map_or(State::Failed(Instant::now()), |l| State::Done(l.map(Arc::new)));
            if let Some(k) = out.lock().unwrap_or_else(|e| e.into_inner()).iter_mut().find(|k| k.0 == key) {
                k.1 = state;
            }
            ctx.request_repaint();
        });
    }

    fn state(&self) -> Option<State> {
        self.known.lock().unwrap_or_else(|e| e.into_inner()).iter().find(|k| k.0 == self.track.0).map(|k| k.1.clone())
    }

    /// The playing track has lyrics to show.
    pub fn ready(&self) -> bool {
        matches!(self.state(), Some(State::Done(Some(_))))
    }

    /// Looked up, and there are none.
    pub fn none(&self) -> bool {
        matches!(self.state(), Some(State::Done(None)))
    }

    /// Hover text of the lyrics button.
    pub fn tip(&self, on: bool) -> &'static str {
        match self.state() {
            _ if !on => l("Şarkı sözlerini göster", "Show lyrics"),
            Some(State::Done(Some(_))) => l("Şarkı sözlerini gizle", "Hide lyrics"),
            Some(State::Done(None)) => l("Bu şarkının sözü bulunamadı", "No lyrics found for this song"),
            Some(State::Failed(_)) => l("Söz sunucusuna ulaşılamadı", "Could not reach the lyrics server"),
            _ => l("Sözler aranıyor…", "Looking for lyrics…"),
        }
    }

    /// The lines flowing through `r`: the sung one large and filling up with `glow`, the others
    /// smaller and fading toward the edges. Returns where a clicked line starts, ms.
    pub fn show(&mut self, ui: &mut egui::Ui, r: Rect, pos_ms: i64, duration_ms: i64, playing: bool, glow: Color32, dt: f32) -> Option<i64> {
        let Some(State::Done(Some(ly))) = self.state() else { return None };
        let p = ui.painter().with_clip_rect(r.intersect(ui.clip_rect()));
        let ctx = ui.ctx().clone();
        let area = ui.interact(r, ui.id().with("lyrics"), Sense::click());
        let cur = if ly.synced { ly.lines.iter().rposition(|x| x.0 <= pos_ms) } else { None };

        // Every line laid out at its full size (egui caches it), then placed one under the other.
        let wrap = r.width() - 56.0;
        let galleys: Vec<_> = ly
            .lines
            .iter()
            .map(|(_, s)| {
                let mut job = egui::text::LayoutJob::simple(if s.is_empty() { "•••" } else { s }.to_string(), FontId::proportional(20.0), Color32::PLACEHOLDER, wrap);
                job.halign = egui::Align::Center; // x = 0 is then the middle of the line
                ui.fonts(|f| f.layout_job(job))
            })
            .collect();
        const GAP: f32 = 11.0;
        let mut y = 0.0;
        let mids: Vec<f32> = galleys
            .iter()
            .map(|g| {
                let m = y + g.size().y / 2.0;
                y += g.size().y + GAP;
                m
            })
            .collect();

        // The sung line glides to the middle; lyrics without times drift along with the song.
        let want = match cur {
            Some(i) => mids[i],
            None if ly.synced => mids[0],
            None => y * (pos_ms as f32 / duration_ms.max(1) as f32).clamp(0.0, 1.0),
        };
        let mut scroll = self.scroll.unwrap_or(want);
        if area.hovered() {
            let d = ui.input(|i| i.smooth_scroll_delta.y);
            if d != 0.0 {
                scroll = (scroll - d).clamp(0.0, y);
                self.free = Some(Instant::now() + Duration::from_secs(3));
            }
        }
        if self.free.is_none_or(|t| t < Instant::now()) {
            self.free = None;
            scroll += (want - scroll) * (1.0 - (-7.0 * dt).exp());
        }
        self.scroll = Some(scroll);
        if playing || (scroll - want).abs() > 0.5 {
            ctx.request_repaint_after(Duration::from_millis(33));
        }

        let pointer = area.hover_pos();
        let mut seek = None;
        for (i, g) in galleys.iter().enumerate() {
            let mid = r.center().y + mids[i] - scroll;
            let half = g.size().y / 2.0;
            if mid + half < r.top() || mid - half > r.bottom() {
                continue;
            }
            let sung = cur == Some(i);
            let act = ctx.animate_bool_with_time(area.id.with((&self.track.0, i)), sung, 0.35);
            let row = Rect::from_center_size(pos2(r.center().x, mid), Vec2::new(g.size().x + 24.0, g.size().y + GAP));
            let hot = ly.synced && pointer.is_some_and(|q| row.contains(q));
            // Fading out toward the top and bottom of the view.
            let edge = (1.0 - (mid - r.center().y).abs() / (r.height() / 2.0 + 6.0)).clamp(0.0, 1.0);
            let rest = if hot { 0.85 } else if ly.synced { 0.42 } else { 0.85 };
            let alpha = (egui::lerp(rest..=1.0, act) * (edge * 1.9).min(1.0)).clamp(0.0, 1.0);
            let k = 0.80 + 0.20 * act;
            let at = pos2(r.center().x, mid - half * k);
            let line = |p: &egui::Painter, c: Color32| {
                let mut s = egui::Shape::from(egui::epaint::TextShape::new(pos2(0.0, 0.0), g.clone(), c));
                s.transform(egui::emath::TSTransform::new(at.to_vec2(), k));
                p.add(s);
            };
            // Under the fill the sung line is dimmer than white, so the sweep reads.
            line(&p, Color32::WHITE.gamma_multiply(alpha * (1.0 - 0.45 * act)));
            if act > 0.02 {
                let next = ly.lines.get(i + 1).map_or(duration_ms.max(ly.lines[i].0 + 4000), |n| n.0);
                let frac = if cur > Some(i) { 1.0 } else { sung_part(&ly.lines[i].1, ly.lines[i].0, next, pos_ms) };
                // Row by row, for a line that wraps.
                let total: f32 = g.rows.iter().map(|x| x.rect().width()).sum();
                let mut left = frac * total;
                for row in &g.rows {
                    let q = row.rect();
                    let w = left.clamp(0.0, q.width());
                    left -= w;
                    if w <= 0.0 {
                        break;
                    }
                    let x0 = at.x + q.left() * k;
                    let full = Rect::from_min_max(pos2(x0 - 2.0, at.y + q.top() * k), pos2(x0 + w * k, at.y + q.bottom() * k));
                    // The front is soft: a few steps, each fainter.
                    for (dx, a) in [(0.0, 1.0), (5.0, 0.55), (10.0, 0.25)] {
                        let part = Rect::from_min_max(pos2(if dx == 0.0 { full.left() } else { full.right() + dx - 5.0 }, full.top()), pos2(full.right() + dx, full.bottom()));
                        line(&p.with_clip_rect(part.intersect(p.clip_rect())), Color32::WHITE.lerp_to_gamma(glow, 0.25).gamma_multiply(alpha * act * a));
                    }
                }
            }
            if hot {
                ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
                if area.clicked() {
                    seek = Some(ly.lines[i].0);
                    self.free = None;
                }
            }
        }
        seek
    }

    #[cfg(test)]
    pub fn sample(title: &str, artist: &str, synced: bool) -> Self {
        let text = ["Morning light on quiet streets", "Every window starts to glow", "", "Let the colours carry me home", "Over the hills and along the river, all the way to where the evening begins", "Hold the light a little longer", "One more song", "Then we go"];
        let ly = Lyrics { lines: text.iter().enumerate().map(|(i, s)| (if synced { i as i64 * 5000 } else { 0 }, s.to_string())).collect(), synced };
        let key = format!("{title}\n{artist}");
        View { known: Arc::new(Mutex::new(vec![(key.clone(), State::Done(Some(Arc::new(ly))))])), track: (key, Instant::now()), ..Default::default() }
    }
}

/// How much of the line is sung (0..1) at `pos`. The times only give each line's start: its length
/// is guessed from its letters, so a line before a long break does not crawl.
fn sung_part(text: &str, start: i64, next: i64, pos: i64) -> f32 {
    let room = (next - start).max(1) as f32;
    let guess = if text.is_empty() { room } else { 900.0 + 85.0 * text.chars().count() as f32 };
    ((pos - start) as f32 / (room * 0.92).min(guess)).clamp(0.0, 1.0)
}

/// `[mm:ss.xx] text` lines, sorted; several times before one text repeat it.
fn parse_lrc(s: &str) -> Vec<(i64, String)> {
    let mut out = Vec::new();
    let mut offset = 0;
    for line in s.lines() {
        let (mut rest, mut at) = (line.trim(), Vec::new());
        while let Some((tag, tail)) = rest.strip_prefix('[').and_then(|r| r.split_once(']')) {
            if let Some(v) = tag.strip_prefix("offset:") {
                offset = v.trim().parse().unwrap_or(0);
            }
            let Some((m, sec)) = tag.split_once(':').and_then(|(m, s)| Some((m.parse::<i64>().ok()?, s.parse::<f64>().ok()?))) else {
                if at.is_empty() {
                    rest = ""; // [ar:…] and the like
                }
                break;
            };
            at.push(m * 60_000 + (sec * 1000.0).round() as i64);
            rest = tail.trim();
        }
        out.extend(at.into_iter().map(|t| (t, rest.to_string())));
    }
    out.sort_by_key(|l| l.0);
    // A positive offset shows the lyrics sooner.
    out.iter_mut().for_each(|l| l.0 = (l.0 - offset).max(0));
    out
}

/// A video title as a song title: no "(Official Video)", "[Lyrics]", "feat. …".
fn clean(title: &str) -> String {
    const NOISE: [&str; 15] = ["official", "video", "lyric", "audio", "visuali", "remaster", "hd", "hq", "4k", "mv", "m/v", "klip", "sözleri", "feat", "ft."];
    let (mut out, mut depth, mut part) = (String::new(), 0, String::new());
    for c in title.chars() {
        match c {
            '(' | '[' => {
                depth += 1;
                part.push(c);
            }
            ')' | ']' if depth > 0 => {
                depth -= 1;
                part.push(c);
                if depth == 0 {
                    let low = part.to_lowercase();
                    let noise = low.split(|c: char| c.is_whitespace() || "()[]".contains(c)).any(|w| NOISE.iter().any(|n| if n.len() <= 3 { w == *n } else { w.starts_with(n) }));
                    if !noise {
                        out.push_str(&part);
                    }
                    part.clear();
                }
            }
            _ if depth > 0 => part.push(c),
            _ => out.push(c),
        }
    }
    out.push_str(&part);
    for cut in [" feat. ", " ft. ", " | "] {
        if let Some(i) = out.find(cut) {
            out.truncate(i);
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// One search hit.
struct Hit {
    secs: f64,
    synced: String,
    plain: String,
}

/// The hit whose length fits the track best. Times fit only the same recording, so they count
/// within 3 s (any length when the player gives none); otherwise its words without times.
fn choose(hits: &[Hit], duration_ms: i64) -> Option<Lyrics> {
    let off = |h: &Hit| if duration_ms > 0 { (h.secs - duration_ms as f64 / 1000.0).abs() } else { 0.0 };
    let best = |ok: &dyn Fn(&Hit) -> bool| hits.iter().filter(|h| ok(h)).min_by(|a, b| off(a).total_cmp(&off(b)));
    if let Some(h) = best(&|h| !h.synced.is_empty() && off(h) <= 3.0) {
        let lines = parse_lrc(&h.synced);
        if !lines.is_empty() {
            return Some(Lyrics { lines, synced: true });
        }
    }
    let h = best(&|h| !h.plain.is_empty() && off(h) <= 30.0)?;
    Some(Lyrics { lines: h.plain.lines().filter(|s| !s.trim().is_empty()).map(|s| (0, s.trim().to_string())).collect(), synced: false }).filter(|l| !l.lines.is_empty())
}

/// None: no answer from the server. Some(None): there are no lyrics.
fn fetch(title: &str, artist: &str, duration_ms: i64) -> Option<Option<Lyrics>> {
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
    }
    let artist = artist.trim_end_matches(" - Topic").trim();
    let song = clean(title);
    let first = lrclib(&song, artist, duration_ms);
    if let Some(Some(l)) = &first {
        if l.synced {
            return first;
        }
    }
    let second = netease(&song, artist, duration_ms).map(|hits| choose(&hits, duration_ms));
    match (first, second) {
        (_, Some(Some(l))) if l.synced => Some(Some(l)),
        (Some(Some(l)), _) | (_, Some(Some(l))) => Some(Some(l)),
        // LRCLIB did not answer: asked again later.
        (first, _) => first,
    }
}

/// Same words, whatever the case, spacing and brackets: one name holds the other.
fn alike(a: &str, b: &str) -> bool {
    let flat = |s: &str| s.to_lowercase().chars().filter(|c| c.is_alphanumeric()).collect::<String>();
    let (a, b) = (flat(a), flat(b));
    !a.is_empty() && !b.is_empty() && (a.contains(&b) || b.contains(&a))
}

/// NetEase puts who wrote the song into its lyrics ("作词 : …"), and a note into instrumentals.
fn netease_lines(lrc: &str) -> Vec<(i64, String)> {
    let cjk = |s: &str| s.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c));
    let mut lines = parse_lrc(lrc);
    if lines.iter().any(|l| l.1.contains("纯音乐")) {
        return Vec::new();
    }
    lines.retain(|l| !l.1.split_once([':', '：']).is_some_and(|(who, _)| who.chars().count() <= 10 && cjk(who)));
    if lines.iter().all(|l| l.1.is_empty()) { Vec::new() } else { lines }
}

fn netease(song: &str, artist: &str, duration_ms: i64) -> Option<Vec<Hit>> {
    use windows::Data::Json::JsonObject;
    let ask = |url: String| JsonObject::Parse(&windows::core::HSTRING::from(get(&url)?)).ok();
    let key = |s: &str| windows::core::HSTRING::from(s);
    let found = ask(format!("https://music.163.com/api/search/get?type=1&limit=10&s={}", escape(&format!("{song} {artist}"))))?;
    let Some(songs) = found.GetNamedObject(&key("result")).and_then(|r| r.GetNamedArray(&key("songs"))).ok() else { return Some(Vec::new()) };
    let mut same: Vec<(f64, f64)> = (0..songs.Size().ok()?)
        .filter_map(|i| {
            let s = songs.GetObjectAt(i).ok()?;
            let by = s.GetNamedArray(&key("artists")).ok()?;
            let ours = (0..by.Size().ok()?).filter_map(|j| Some(by.GetObjectAt(j).ok()?.GetNamedString(&key("name")).ok()?.to_string())).any(|n| alike(&n, artist) || (n.chars().count() > 3 && alike(song, &n)));
            let named = alike(&s.GetNamedString(&key("name")).ok()?.to_string(), song);
            (ours && named).then_some((s.GetNamedNumber(&key("id")).ok()?, s.GetNamedNumber(&key("duration")).ok()? / 1000.0))
        })
        .collect();
    if duration_ms > 0 {
        let len = duration_ms as f64 / 1000.0;
        same.sort_by(|a, b| (a.1 - len).abs().total_cmp(&(b.1 - len).abs()));
    }
    let hits = same.into_iter().take(3).filter_map(|(id, secs)| {
        let lrc = ask(format!("https://music.163.com/api/song/lyric?id={id:.0}&lv=1"))?.GetNamedObject(&key("lrc")).ok()?.GetNamedString(&key("lyric")).ok()?.to_string();
        let lines = netease_lines(&lrc);
        let plain = lines.iter().map(|l| l.1.as_str()).collect::<Vec<_>>().join("\n");
        let synced = lines.iter().map(|(t, s)| format!("[{}:{:.3}]{s}\n", t / 60_000, (t % 60_000) as f64 / 1000.0)).collect();
        Some(Hit { secs, synced, plain })
    });
    Some(hits.collect())
}

fn lrclib(song: &str, artist: &str, duration_ms: i64) -> Option<Option<Lyrics>> {
    let mut asks = vec![vec![("track_name", song.to_string()), ("artist_name", artist.to_string())]];
    // A video named "Artist - Song", uploaded by whoever.
    if let Some((a, s)) = song.split_once(" - ") {
        asks.push(vec![("track_name", s.to_string()), ("artist_name", a.to_string())]);
    }
    asks.push(vec![("q", format!("{song} {artist}"))]);
    let mut words = None;
    for ask in asks {
        match choose(&search(&ask)?, duration_ms) {
            Some(l) if l.synced => return Some(Some(l)),
            Some(l) => words = words.or(Some(l)),
            None => {}
        }
    }
    Some(words)
}

fn search(ask: &[(&str, String)]) -> Option<Vec<Hit>> {
    let query: Vec<String> = ask.iter().map(|(k, v)| format!("{k}={}", escape(v))).collect();
    parse_hits(&get(&format!("https://lrclib.net/api/search?{}", query.join("&")))?)
}

/// The text at `url`; None: no answer.
pub(crate) fn get(url: &str) -> Option<String> {
    (|| -> windows::core::Result<String> {
        use windows::Web::Http::Filters::{HttpBaseProtocolFilter, HttpCookieUsageBehavior};
        // No cookies: with the ones Windows would keep, NetEase answers any search with its charts.
        let plain = HttpBaseProtocolFilter::new()?;
        plain.SetCookieUsageBehavior(HttpCookieUsageBehavior::NoCookies)?;
        let http = windows::Web::Http::HttpClient::Create(&plain)?;
        Ok(http.GetStringAsync(&windows::Foundation::Uri::CreateUri(&windows::core::HSTRING::from(url))?)?.get()?.to_string())
    })()
    .ok()
}

fn parse_hits(body: &str) -> Option<Vec<Hit>> {
    use windows::Data::Json::{JsonArray, JsonValueType};
    let all = JsonArray::Parse(&windows::core::HSTRING::from(body)).ok()?;
    let hits = (0..all.Size().ok()?).filter_map(|i| {
        let o = all.GetObjectAt(i).ok()?;
        // Missing or null: empty.
        let text = |k: &str| {
            let v = o.GetNamedValue(&k.into()).ok()?;
            (v.ValueType().ok()? == JsonValueType::String).then(|| v.GetString().ok()).flatten().map(|s| s.to_string())
        };
        Some(Hit { secs: o.GetNamedNumber(&"duration".into()).unwrap_or(0.0), synced: text("syncedLyrics").unwrap_or_default(), plain: text("plainLyrics").unwrap_or_default() })
    });
    Some(hits.collect())
}

pub(crate) fn escape(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lrc_times_offsets_and_repeats() {
        let l = parse_lrc("[ar:Biri]\n[offset:+500]\n[00:10.50] a\n[01:02.00][00:05.00] b\n[00:20.00]\nno time\n");
        assert_eq!(l, vec![(4500, "b".into()), (10_000, "a".into()), (19_500, "".into()), (61_500, "b".into())]);
    }

    #[test]
    fn video_titles_become_song_titles() {
        assert_eq!(clean("Song Name (Official Video) [4K]"), "Song Name");
        assert_eq!(clean("Song (TikTok Version) ft. Someone"), "Song (TikTok Version)");
        assert_eq!(clean("Şarkı (Sözleri / Lyrics)"), "Şarkı");
        assert_eq!(clean("Half (open"), "Half (open");
        assert_eq!(escape("ı&b c"), "%C4%B1%26b%20c");
    }

    #[test]
    fn times_only_from_the_same_recording() {
        let hits = parse_hits(r#"[{"duration":200.0,"syncedLyrics":"[00:01.00] far","plainLyrics":"far"},{"duration":181,"syncedLyrics":"[00:01.00] near","plainLyrics":"near"},{"duration":180,"syncedLyrics":null,"plainLyrics":"words"}]"#).unwrap();
        assert_eq!(choose(&hits, 180_000).unwrap().lines[0].1, "near");
        let far = choose(&hits, 190_000).unwrap();
        assert!(!far.synced);
        assert!(choose(&hits, 400_000).is_none());
        assert!(choose(&hits, 0).unwrap().synced);
    }

    #[test]
    fn a_line_before_a_break_is_not_stretched() {
        assert_eq!(sung_part("abc", 0, 60_000, 2000), 1.0);
        assert!(sung_part("abc", 0, 1000, 460) == 0.5);
        assert!(sung_part("", 0, 10_000, 4600) == 0.5);
    }

    /// `LGW_SONG="title|artist|seconds" cargo test live_lyrics -- --ignored --nocapture`; prints
    /// counts, not the words.
    #[test]
    fn netease_credits_and_instrumentals_are_left_out() {
        let l = netease_lines("[00:00.00] 作词 : Biri\n[00:01.00] 作曲：Öteki\n[00:12.50]Örnek satır: bir\n[00:15.00]\n");
        assert_eq!(l, [(12_500, "Örnek satır: bir".to_string()), (15_000, String::new())]);
        assert!(netease_lines("[00:00.00]纯音乐，请欣赏").is_empty());
        assert!(netease_lines("[00:00.00] 作词 : Biri\n[00:03.00]\n").is_empty());
        assert!(alike("Örnek (HardTekk )", "örnek (hardtekk)") && alike("Sanatçı", "sanatçı, Diğeri") && !alike("Biri", "Öteki") && !alike("", "a"));
    }

    #[test]
    #[ignore = "asks lrclib.net"]
    fn live_lyrics() {
        let song = std::env::var("LGW_SONG").expect("LGW_SONG");
        let v: Vec<&str> = song.split('|').collect();
        let l = fetch(v[0], v[1], v[2].parse::<i64>().unwrap() * 1000).expect("no answer");
        let other = netease(&clean(v[0]), v[1], v[2].parse::<i64>().unwrap() * 1000).map(|h| choose(&h, v[2].parse::<i64>().unwrap() * 1000).map(|l| (l.synced, l.lines.len())));
        println!("netease alone: {other:?}");
        println!("{:?}", l.map(|l| (l.synced, l.lines.len(), l.lines.first().map(|x| x.0), l.lines.last().map(|x| x.0))));
    }
}
