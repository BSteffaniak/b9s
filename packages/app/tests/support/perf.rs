//! What the performance baselines share (`graph_perf.rs`, `table_perf.rs`):
//! a counting allocator, the measures, and checking (or rewriting) a
//! baseline file.
//!
//! Two kinds of measure:
//!
//! * **Work** (deterministic, checked strictly): heap allocations and bytes
//!   allocated on this thread, counted by a counting global allocator (each
//!   test binary that includes this module), recorded per build profile,
//!   plus the size of what was produced (`output`). Allocations fail the
//!   check when they grow more than [`WORK_SLACK`]; the sizes must match
//!   exactly.
//! * **Time** (machine-dependent, checked loosely): wall time, recorded per
//!   build profile on the machine that wrote the baseline. A measurement
//!   fails only when it is more than [`TIME_FACTOR`] times its baseline
//!   *and* at least [`TIME_FLOOR_MS`] slower. Set `B9S_PERF_NO_TIMING=1` to
//!   skip the timing check.
//!
//! `B9S_UPDATE_PERF=1` rewrites the baseline for the current profile.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::PathBuf;
use std::time::Duration;

/// Allocations may grow this much (as a fraction) before the check fails.
pub const WORK_SLACK: f64 = 0.10;
/// A time fails only beyond this multiple of its baseline...
pub const TIME_FACTOR: f64 = 10.0;
/// ...and this many milliseconds over it.
pub const TIME_FLOOR_MS: f64 = 500.0;

thread_local! {
    static ALLOCATIONS: Cell<u64> = const { Cell::new(0) };
    static BYTES: Cell<u64> = const { Cell::new(0) };
}

/// Counts allocations made on the current thread, then defers to the
/// system allocator.
pub struct Counting;

fn count(size: usize) {
    let _ = ALLOCATIONS.try_with(|c| c.set(c.get() + 1));
    let _ = BYTES.try_with(|c| c.set(c.get() + size as u64));
}

// SAFETY: every call forwards to `System` with the same arguments; the
// counters are const-initialized thread-locals without destructors, so
// touching them never allocates or re-enters the allocator.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count(layout.size());
        // SAFETY: the caller upholds `GlobalAlloc::alloc`'s contract.
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        count(layout.size());
        // SAFETY: the caller upholds `GlobalAlloc::alloc_zeroed`'s contract.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: `ptr` came from this allocator, which is `System`.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        count(new_size);
        // SAFETY: the caller upholds `GlobalAlloc::realloc`'s contract.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

/// Allocations and bytes on this thread while `f` runs, with its result.
pub fn work<T>(f: impl FnOnce() -> T) -> (u64, u64, T) {
    let (a0, b0) = (ALLOCATIONS.with(Cell::get), BYTES.with(Cell::get));
    let out = f();
    let (a1, b1) = (ALLOCATIONS.with(Cell::get), BYTES.with(Cell::get));
    (a1 - a0, b1 - b0, out)
}

/// What one run measured.
#[derive(Debug, Default, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Measures {
    /// Deterministic sizes of what was produced.
    pub output: BTreeMap<String, u64>,
    /// Deterministic allocation counts and bytes, by build profile.
    pub work: BTreeMap<String, BTreeMap<String, u64>>,
    /// Milliseconds, by build profile.
    pub timing: BTreeMap<String, BTreeMap<String, f64>>,
}

/// The build profile measured.
pub const fn profile() -> &'static str {
    if cfg!(debug_assertions) {
        "debug"
    } else {
        "release"
    }
}

/// Milliseconds, to two places.
pub fn ms(d: Duration) -> f64 {
    (d.as_secs_f64() * 1000.0 * 100.0).round() / 100.0
}

/// `perf/<file>` in the app package.
pub fn baseline_path(file: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("perf")
        .join(file)
}

/// Align each table's `=` signs, as `taplo fmt` does (`align_entries`).
pub fn align(text: &str) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < lines.len() {
        let end = (i..lines.len())
            .find(|j| !lines[*j].contains(" = "))
            .unwrap_or(lines.len());
        if end == i {
            out.push_str(lines[i]);
            out.push('\n');
            i += 1;
            continue;
        }
        let entries: Vec<(&str, &str)> = lines[i..end]
            .iter()
            .filter_map(|l| l.split_once(" = "))
            .collect();
        let width = entries
            .iter()
            .map(|(k, _)| k.chars().count())
            .max()
            .unwrap_or(0);
        for (k, v) in entries {
            let _ = writeln!(out, "{k:<width$} = {v}");
        }
        i = end;
    }
    out
}

/// Compare `now` with the baseline in `perf/<file>` (or rewrite it with
/// `B9S_UPDATE_PERF=1`, keeping the other profile's numbers).
pub fn check(file: &str, header: &str, what: &str, now: Measures) {
    let path = baseline_path(file);
    let saved: Option<Measures> = std::fs::read_to_string(&path)
        .ok()
        .map(|text| toml::from_str(&text).expect("a readable baseline"));
    if std::env::var_os("B9S_UPDATE_PERF").is_some() {
        let mut next = now;
        if let Some(saved) = saved {
            for (profile, counts) in saved.work {
                next.work.entry(profile).or_insert(counts);
            }
            for (profile, times) in saved.timing {
                next.timing.entry(profile).or_insert(times);
            }
        }
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let text = align(&toml::to_string(&next).unwrap());
        std::fs::write(&path, format!("{header}{text}")).unwrap();
        return;
    }
    let saved = saved.unwrap_or_else(|| {
        panic!(
            "no baseline {}: run with B9S_UPDATE_PERF=1 to create it\n{now:#?}",
            path.display()
        )
    });
    let mut failures = Vec::new();
    if now.output != saved.output {
        failures.push(format!(
            "what is produced changed:\n  was {:?}\n  now {:?}",
            saved.output, now.output
        ));
    }
    let empty = BTreeMap::new();
    let counts = now.work.get(profile()).unwrap_or(&empty);
    for (name, was) in saved.work.get(profile()).unwrap_or(&empty) {
        let is = counts.get(name).copied().unwrap_or_default();
        #[allow(clippy::cast_precision_loss)] // counts far below 2^52
        let limit = (*was as f64) * (1.0 + WORK_SLACK);
        #[allow(clippy::cast_precision_loss)] // counts far below 2^52
        if is as f64 > limit {
            failures.push(format!(
                "{name}: {is}, baseline {was} (+{WORK_SLACK} allowed)"
            ));
        }
    }
    let timing_off = std::env::var_os("B9S_PERF_NO_TIMING").is_some();
    if let (false, Some(was), Some(is)) = (
        timing_off,
        saved.timing.get(profile()),
        now.timing.get(profile()),
    ) {
        for (name, was) in was {
            let is = is.get(name).copied().unwrap_or_default();
            if is > was * TIME_FACTOR && is - was > TIME_FLOOR_MS {
                failures.push(format!(
                    "{name}: {is} ms, baseline {was} ms ({profile} build)",
                    profile = profile()
                ));
            }
        }
    }
    println!("measured: {now:#?}");
    assert!(
        failures.is_empty(),
        "{what} got slower (B9S_UPDATE_PERF=1 rewrites the baseline after an intended change):\n{}",
        failures.join("\n")
    );
}
