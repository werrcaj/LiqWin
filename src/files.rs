//! File search by name for the Start menu and the search popup: the names under the user's own
//! folders (Desktop, Documents, Downloads, Pictures, Videos, Music, also OneDrive's) are listed
//! on a background thread and kept in memory. Local only; file contents are never read.

use std::collections::VecDeque;
use std::os::windows::fs::MetadataExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use crate::search::{fold, PathHit};

const FOLDERS: [&str; 6] = ["Desktop", "Documents", "Downloads", "Pictures", "Videos", "Music"];
/// Ceilings keeping the list small: entries in all, and folders below a root.
const MAX_ENTRIES: usize = 200_000;
const MAX_DEPTH: usize = 7;
/// Listed again when a search comes this long after the last listing.
const STALE_S: u64 = 45;
/// Hidden | system | reparse point (junctions would loop).
const SKIP_ATTRS: u32 = 0x2 | 0x4 | 0x400;

struct Entry {
    /// Folded name, for matching.
    key: Box<str>,
    /// Full path; the name shown is its last part (nothing is kept twice: this list is long).
    path: Box<str>,
    depth: u8,
    is_dir: bool,
}

impl Entry {
    fn hit(&self) -> PathHit {
        let name = self.path.rsplit('\\').next().unwrap_or(&self.path).to_string();
        PathHit { path: self.path.to_string(), name, is_dir: self.is_dir }
    }
}

static INDEX: Mutex<Option<(Arc<Vec<Entry>>, Instant)>> = Mutex::new(None);
static SCANNING: AtomicBool = AtomicBool::new(false);

/// List the folders again (in the background) when there is no list yet or it is old.
pub fn refresh() {
    let stale = INDEX.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_none_or(|i| i.1.elapsed().as_secs() >= STALE_S);
    if stale && !SCANNING.swap(true, Relaxed) {
        let spawned = std::thread::Builder::new().name("files".into()).spawn(|| {
            let list = scan(roots());
            *INDEX.lock().unwrap_or_else(|e| e.into_inner()) = Some((Arc::new(list), Instant::now()));
            SCANNING.store(false, Relaxed);
        });
        if spawned.is_err() {
            SCANNING.store(false, Relaxed);
        }
    }
}

/// Up to `max` files and folders whose name holds every word of `query`, best first.
pub fn find(query: &str, max: usize) -> Vec<PathHit> {
    refresh();
    let list = INDEX.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|i| i.0.clone());
    list.map(|l| matches(&l, query, max)).unwrap_or_default()
}

fn roots() -> Vec<PathBuf> {
    let mut out = Vec::new();
    for base in ["USERPROFILE", "OneDrive"].iter().filter_map(std::env::var_os) {
        out.extend(FOLDERS.iter().map(|f| PathBuf::from(&base).join(f)).filter(|p| p.is_dir()));
    }
    out
}

/// Breadth first, so the files nearest the roots make it in if the ceiling is hit.
fn scan(roots: Vec<PathBuf>) -> Vec<Entry> {
    let mut queue: VecDeque<(PathBuf, usize)> = roots.into_iter().map(|r| (r, 0)).collect();
    let mut out = Vec::new();
    while let Some((dir, depth)) = queue.pop_front() {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            let Ok(meta) = e.metadata() else { continue };
            if name.starts_with('.') || name.starts_with('$') || name.starts_with("~$") || meta.file_attributes() & SKIP_ATTRS != 0 {
                continue;
            }
            let is_dir = meta.is_dir();
            let path = e.path();
            if is_dir && depth < MAX_DEPTH && !matches!(name.as_str(), "node_modules" | "target" | "__pycache__" | "site-packages" | "venv" | "vendor") {
                queue.push_back((path.clone(), depth + 1));
            }
            out.push(Entry { key: fold(&name).into(), path: path.to_string_lossy().into(), depth: depth as u8, is_dir });
            if out.len() >= MAX_ENTRIES {
                return out;
            }
        }
    }
    out
}

fn matches(list: &[Entry], query: &str, max: usize) -> Vec<PathHit> {
    let q = fold(query.trim());
    let words: Vec<&str> = q.split_whitespace().collect();
    // One letter matches nearly everything.
    if q.chars().count() < 2 || words.is_empty() {
        return Vec::new();
    }
    let mut found: Vec<(bool, &Entry)> = list.iter().filter(|e| words.iter().all(|w| e.key.contains(w))).map(|e| (e.key.starts_with(*words.first().unwrap_or(&"")), e)).collect();
    // Names starting with what was typed, then the shallower, then the shorter.
    found.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.depth.cmp(&b.1.depth)).then(a.1.key.len().cmp(&b.1.key.len())));
    found.into_iter().take(max).map(|f| f.1.hit()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, depth: u8) -> Entry {
        Entry { key: fold(name).into(), path: format!(r"C:\u\{name}").into(), depth, is_dir: false }
    }

    #[test]
    fn every_word_must_be_in_the_name_and_prefixes_come_first() {
        let list = vec![entry("eski rapor 2025.docx", 0), entry("Rapor.pdf", 2), entry("resim.png", 0), entry("Şifre notları.txt", 1)];
        let names = |q: &str| matches(&list, q, 5).into_iter().map(|h| h.name).collect::<Vec<_>>();
        assert_eq!(names("rapor"), ["Rapor.pdf", "eski rapor 2025.docx"]);
        assert_eq!(names("2025 rapor"), ["eski rapor 2025.docx"]);
        assert_eq!(names("sifre"), ["Şifre notları.txt"]);
        assert!(names("r").is_empty() && names("yok").is_empty());
    }

    #[test]
    fn scan_lists_nested_files_and_skips_junk() {
        let dir = std::env::temp_dir().join(format!("lgw-files-{}", std::process::id()));
        std::fs::create_dir_all(dir.join(r"a\b")).unwrap();
        std::fs::create_dir_all(dir.join("node_modules")).unwrap();
        for f in [r"a\b\deep.txt", r"node_modules\skip.txt", ".hidden"] {
            std::fs::write(dir.join(f), "x").unwrap();
        }
        let names: Vec<String> = scan(vec![dir.clone()]).into_iter().map(|e| e.hit().name).collect();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(names.contains(&"deep.txt".to_string()), "{names:?}");
        assert!(!names.contains(&"skip.txt".to_string()) && !names.contains(&".hidden".to_string()));
    }

    /// Times a listing of the real folders: `cargo test files_live -- --ignored --nocapture`.
    #[test]
    #[ignore = "reads the user's folders"]
    fn files_live() {
        let t = Instant::now();
        let n = scan(roots()).len();
        println!("files {n} in {:?}", t.elapsed());
    }
}
