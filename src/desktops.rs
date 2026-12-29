//! Virtual desktops tile ("desktops"): the current desktop's number; its popup lists every desktop
//! (click = switch), adds a new one and opens Task View.
//!
//! Portions adapted from WinGlass (https://github.com/Ayoub-Yone/WinGlass), Copyright (c) 2026 Ayoub-Yone, MIT License — see LICENSE-WinGlass.
//!
//! The list and the current desktop come from Explorer's own registry state (the undocumented COM
//! interfaces change GUIDs with Windows builds). Switching and creating send the documented
//! shortcuts (Ctrl+Win+←/→, Ctrl+Win+D) on a worker thread, so Windows plays its own transition.

use eframe::egui;
use windows::core::PCWSTR;
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_BINARY, RRF_RT_REG_SZ};
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP,
    VIRTUAL_KEY, VK_D, VK_LCONTROL, VK_LEFT, VK_LWIN, VK_RIGHT, VK_TAB,
};

use crate::i18n::l;
use crate::icons::{self, Icon};
use crate::popup::Theme;
use crate::tray::{from_wide, spawn};

const ROOT: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\VirtualDesktops";

#[derive(Debug, Clone, PartialEq)]
pub struct List {
    /// One per desktop in Task View order: the user's name or "".
    pub names: Vec<String>,
    pub current: usize,
}

fn reg_binary(subkey: &str, value: &str) -> Option<Vec<u8>> {
    let (k, v) = (crate::wide(subkey), crate::wide(value));
    let mut size = 0u32;
    unsafe {
        RegGetValueW(HKEY_CURRENT_USER, PCWSTR(k.as_ptr()), PCWSTR(v.as_ptr()), RRF_RT_REG_BINARY, None, None, Some(&mut size)).ok().ok()?;
        let mut buf = vec![0u8; size as usize];
        RegGetValueW(HKEY_CURRENT_USER, PCWSTR(k.as_ptr()), PCWSTR(v.as_ptr()), RRF_RT_REG_BINARY, None, Some(buf.as_mut_ptr() as _), Some(&mut size))
            .ok()
            .ok()?;
        buf.truncate(size as usize);
        Some(buf)
    }
}

fn reg_string(subkey: &str, value: &str) -> Option<String> {
    let (k, v) = (crate::wide(subkey), crate::wide(value));
    let mut buf = vec![0u16; 260];
    let mut size = (buf.len() * 2) as u32;
    unsafe { RegGetValueW(HKEY_CURRENT_USER, PCWSTR(k.as_ptr()), PCWSTR(v.as_ptr()), RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr() as _), Some(&mut size)) }
        .ok()
        .ok()?;
    Some(from_wide(&buf))
}

/// A GUID's 16 in-memory bytes as its registry key name `{XXXXXXXX-XXXX-…}`.
fn guid_key(b: &[u8]) -> String {
    format!(
        "{{{:08X}-{:04X}-{:04X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}}}",
        u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
        u16::from_le_bytes([b[4], b[5]]),
        u16::from_le_bytes([b[6], b[7]]),
        b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]
    )
}

/// Index of `current` in the packed id list (0 when unknown).
fn current_index(ids: &[u8], current: Option<&[u8]>) -> usize {
    current.and_then(|c| ids.chunks_exact(16).position(|id| id == c)).unwrap_or(0)
}

/// Registry reads only: microseconds, fine on the UI thread once per tick.
pub fn list() -> List {
    let ids = reg_binary(ROOT, "VirtualDesktopIDs").unwrap_or_default();
    let current = reg_binary(ROOT, "CurrentVirtualDesktop").or_else(|| {
        let mut session = 0u32;
        unsafe { ProcessIdToSessionId(std::process::id(), &mut session) }.ok()?;
        reg_binary(&format!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\SessionInfo\{session}\VirtualDesktops"), "CurrentVirtualDesktop")
    });
    let names: Vec<String> =
        ids.chunks_exact(16).map(|id| reg_string(&format!(r"{ROOT}\Desktops\{}", guid_key(id)), "Name").unwrap_or_default()).collect();
    if names.is_empty() {
        return List { names: vec![String::new()], current: 0 };
    }
    List { current: current_index(&ids, current.as_deref()), names }
}

fn key(vk: VIRTUAL_KEY, up: bool) -> INPUT {
    let mut flags = if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) };
    if vk == VK_LEFT || vk == VK_RIGHT || vk == VK_LWIN {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: vk, wScan: 0, dwFlags: flags, time: 0, dwExtraInfo: 0 } } }
}

/// `mods` held, `keys` tapped one by one (Windows animates each), modifiers always released. Blocking.
pub(crate) fn chord(mods: &[VIRTUAL_KEY], keys: &[VIRTUAL_KEY]) {
    let send = |inputs: &[INPUT]| unsafe { SendInput(inputs, std::mem::size_of::<INPUT>() as i32) };
    let down: Vec<INPUT> = mods.iter().map(|&m| key(m, false)).collect();
    send(&down);
    for &k in keys {
        send(&[key(k, false), key(k, true)]);
        std::thread::sleep(std::time::Duration::from_millis(70));
    }
    let up: Vec<INPUT> = mods.iter().rev().map(|&m| key(m, true)).collect();
    send(&up);
}

/// Arrow taps that move from `from` to `to`.
fn steps(from: usize, to: usize) -> Vec<VIRTUAL_KEY> {
    let arrow = if to > from { VK_RIGHT } else { VK_LEFT };
    vec![arrow; from.abs_diff(to)]
}

/// A new desktop (Windows switches to it).
pub fn new_desktop() {
    spawn(|| chord(&[VK_LCONTROL, VK_LWIN], &[VK_D]));
}

pub struct Desktops {
    list: List,
}

impl Desktops {
    #[cfg(test)]
    pub fn sample(n: usize) -> Self {
        Self { list: List { names: vec![String::new(); n], current: 1 } }
    }

    pub fn new() -> Self {
        Self { list: list() }
    }

    pub fn tick(&mut self) {
        self.list = list();
    }

    /// Desktops icon + number tile; the caller toggles the "desktops" popup on click. Scroll switches desktops.
    pub fn tile(&mut self, ui: &mut egui::Ui, theme: Theme) -> egui::Response {
        let resp = icons::tile(ui, theme, 52.0, Icon::Desktops, Some(&(self.list.current + 1).to_string()));
        if resp.hovered() {
            let d = ui.input(|i| i.raw_scroll_delta.y);
            // One switch per 400 ms: a wheel/touchpad burst would interleave Ctrl+Win+arrow chords.
            static LAST: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
            let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
            if d != 0.0 && last.is_none_or(|t| t.elapsed() > std::time::Duration::from_millis(400)) {
                *last = Some(std::time::Instant::now());
                drop(last);
                let to = if d < 0.0 { self.list.current + 1 } else { self.list.current.saturating_sub(1) };
                self.switch(to);
            }
        }
        resp
    }

    fn name(&self, i: usize) -> String {
        match self.list.names.get(i).filter(|n| !n.is_empty()) {
            Some(n) => n.clone(),
            None => format!("{} {}", l("Masaüstü", "Desktop"), i + 1),
        }
    }

    fn switch(&mut self, to: usize) {
        if to >= self.list.names.len() || to == self.list.current {
            return;
        }
        let keys = steps(self.list.current, to);
        self.list.current = to;
        spawn(move || chord(&[VK_LCONTROL, VK_LWIN], &keys));
    }

    pub fn popup(&mut self, ui: &mut egui::Ui, theme: Theme) -> bool {
        icons::header(ui, theme, l("Sanal masaüstleri", "Virtual desktops"), Some(self.list.names.len().to_string()), |_| {});
        let mut close = false;
        // Leaves room for the title and the two rows below in the 420 pt popup.
        icons::card(ui, theme, |ui| crate::popup::scroll(ui, 280.0, |ui| {
            for i in 0..self.list.names.len() {
                let cur = i == self.list.current;
                if icons::row(ui, theme, Some(if cur { Icon::Dot } else { Icon::Ring }), &self.name(i), cur.then_some(theme.fg), cur.then_some("✔")).clicked() {
                    self.switch(i);
                    close = true;
                }
            }
        }));
        ui.add_space(5.0);
        icons::card(ui, theme, |ui| {
        if icons::row(ui, theme, Some(Icon::Add), l("Yeni masaüstü", "New desktop"), None, None).clicked() {
            new_desktop();
            close = true;
        }
        if icons::row(ui, theme, Some(Icon::TaskView), l("Görev görünümü", "Task View"), None, None).clicked() {
            spawn(|| chord(&[VK_LWIN], &[VK_TAB]));
            close = true;
        }
        });
        !close
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guids_and_current_index() {
        let bytes = [0x78, 0x56, 0x34, 0x12, 0xbc, 0x9a, 0xf0, 0xde, 1, 2, 3, 4, 5, 6, 7, 8];
        assert_eq!(guid_key(&bytes), "{12345678-9ABC-DEF0-0102-030405060708}");
        let ids: Vec<u8> = (0..48).collect();
        assert_eq!(current_index(&ids, Some(&ids[16..32])), 1);
        assert_eq!(current_index(&ids, Some(&[9u8; 16])), 0);
        assert_eq!(current_index(&ids, None), 0);
        assert_eq!(steps(0, 2), vec![VK_RIGHT, VK_RIGHT]);
        assert_eq!(steps(3, 1), vec![VK_LEFT, VK_LEFT]);
        assert!(steps(1, 1).is_empty());
    }

    /// Reads the registry only.
    #[test]
    #[ignore = "reads this PC's desktops"]
    fn real_list() {
        let d = list();
        eprintln!("{d:?}");
        assert!(d.current < d.names.len());
    }
}
