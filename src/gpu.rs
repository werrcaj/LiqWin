//! GPU load in %, as Task Manager counts it: the "GPU Engine" performance counters, summed over
//! all processes per engine (3D, Compute, Copy, video…); the busiest engine is the GPU's load.
//! Sampled every 2 s on its own thread, which runs only while asked (stops ~3 s after the last
//! `start` / `load`, restarts on the next).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use windows::core::{w, PCWSTR};
use windows::Win32::System::Performance::*;

/// f32 bits of the last load.
static LOAD: AtomicU32 = AtomicU32::new(0);

static RUNNING: AtomicBool = AtomicBool::new(false);
/// `now_ms()` of the last `start` / `load`: the sampler stops ~3 s after it.
static ASKED: AtomicU64 = AtomicU64::new(0);

fn now_ms() -> u64 {
    static T0: OnceLock<Instant> = OnceLock::new();
    T0.get_or_init(Instant::now).elapsed().as_millis() as u64
}

fn asked_lately() -> bool {
    now_ms().saturating_sub(ASKED.load(Ordering::Relaxed)) < 3000
}

/// Last sampled load, 0..100 (0 where Windows has no GPU counters). Keeps the sampler alive.
pub fn load() -> f32 {
    ASKED.store(now_ms(), Ordering::Relaxed);
    f32::from_bits(LOAD.load(Ordering::Relaxed))
}

/// Starts the sampler unless it runs; call it (or `load`) at least every ~3 s to keep it going.
pub fn start() {
    ASKED.store(now_ms(), Ordering::Relaxed);
    if !RUNNING.swap(true, Ordering::Relaxed) && std::thread::Builder::new().name("gpu-load".into()).spawn(sampler).is_err() {
        RUNNING.store(false, Ordering::Relaxed);
    }
}

/// Busiest engine of `(instance name, %)` pairs. Names look like
/// `pid_4242_luid_0x00000000_0x0000D3F2_phys_0_eng_0_engtype_3D`: the process id is dropped, the
/// rest names the engine.
fn busiest(items: &[(String, f64)]) -> f32 {
    let mut per_engine: HashMap<&str, f64> = HashMap::new();
    for (name, v) in items {
        let engine = name.find("_luid_").map_or(name.as_str(), |i| &name[i..]);
        *per_engine.entry(engine).or_default() += v;
    }
    per_engine.values().copied().fold(0.0, f64::max).clamp(0.0, 100.0) as f32
}

fn sampler() {
    unsafe {
        let mut query = PDH_HQUERY::default();
        if PdhOpenQueryW(PCWSTR::null(), 0, &mut query) == 0 {
            let mut counter = PDH_HCOUNTER::default();
            if PdhAddEnglishCounterW(query, w!(r"\GPU Engine(*)\Utilization Percentage"), 0, &mut counter) == 0 {
                PdhCollectQueryData(query);
                while asked_lately() {
                    std::thread::sleep(Duration::from_secs(2));
                    PdhCollectQueryData(query);
                    let items = read(counter);
                    LOAD.store(busiest(&items).to_bits(), Ordering::Relaxed);
                }
            }
            // Also when adding the counter failed: the query would leak.
            PdhCloseQuery(query);
        }
    }
    RUNNING.store(false, Ordering::Relaxed);
}

unsafe fn read(counter: PDH_HCOUNTER) -> Vec<(String, f64)> {
    let (mut bytes, mut count) = (0u32, 0u32);
    // First call: how big the answer is (PDH_MORE_DATA).
    unsafe { PdhGetFormattedCounterArrayW(counter, PDH_FMT_DOUBLE, &mut bytes, &mut count, None) };
    if bytes == 0 {
        return Vec::new();
    }
    // u64 elements: the items need 8-byte alignment.
    let mut buf = vec![0u64; (bytes as usize).div_ceil(8)];
    let items = buf.as_mut_ptr() as *mut PDH_FMT_COUNTERVALUE_ITEM_W;
    if unsafe { PdhGetFormattedCounterArrayW(counter, PDH_FMT_DOUBLE, &mut bytes, &mut count, Some(items)) } != 0 {
        return Vec::new();
    }
    (0..count as usize)
        .filter_map(|i| {
            let it = unsafe { &*items.add(i) };
            // PDH_CSTATUS_VALID_DATA (0) or PDH_CSTATUS_NEW_DATA (1): both valid.
            (it.FmtValue.CStatus <= 1).then(|| (unsafe { it.szName.to_string() }.unwrap_or_default(), unsafe { it.FmtValue.Anonymous.doubleValue }))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn busiest_engine_across_processes() {
        let items = vec![
            ("pid_1_luid_0x0_0x1_phys_0_eng_0_engtype_3D".to_string(), 30.0),
            ("pid_2_luid_0x0_0x1_phys_0_eng_0_engtype_3D".to_string(), 25.0),
            ("pid_2_luid_0x0_0x1_phys_0_eng_3_engtype_Copy".to_string(), 90.0),
        ];
        // 3D: 30 + 25 = 55; Copy: 90.
        assert_eq!(busiest(&items), 90.0);
        assert_eq!(busiest(&[]), 0.0);
        assert_eq!(busiest(&[("pid_1_luid_a_eng_0_engtype_3D".into(), 70.0), ("pid_2_luid_a_eng_0_engtype_3D".into(), 70.0)]), 100.0);
    }

    /// Needs Windows' GPU counters (Windows 10 1709+ with a WDDM 2 driver).
    #[test]
    #[ignore = "uses the real GPU counters"]
    fn real_counters_answer() {
        start();
        std::thread::sleep(Duration::from_millis(2500));
        eprintln!("gpu load {}", load());
        assert!((0.0..=100.0).contains(&load()));
    }
}
