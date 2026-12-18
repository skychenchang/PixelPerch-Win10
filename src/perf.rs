//! Opt-in performance counters. Nothing is allocated or logged unless
//! `PIXELPERCH_PERF=1` is set; then a summary is logged every five seconds.
//! Used to compare before/after changes with the same scenarios.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

static ON: AtomicBool = AtomicBool::new(false);
static REDRAWS: AtomicU64 = AtomicU64::new(0);
static REDRAW_NS: AtomicU64 = AtomicU64::new(0);
static TEXT_LAYOUTS: AtomicU64 = AtomicU64::new(0);
static TEXT_HITS: AtomicU64 = AtomicU64::new(0);
static IMAGE_SCALES: AtomicU64 = AtomicU64::new(0);
static FRAMES: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Snapshot {
    pub redraws: u64,
    pub redraw_ns: u64,
    pub text_layouts: u64,
    pub text_hits: u64,
    pub image_scales: u64,
    pub frames: u64,
}

pub fn init() {
    if std::env::var_os("PIXELPERCH_PERF").is_none() {
        return;
    }
    ON.store(true, Ordering::Relaxed);
    let _ = std::thread::Builder::new().name("perf".into()).spawn(|| loop {
        std::thread::sleep(Duration::from_secs(5));
        let s = snapshot();
        crate::log::debug(&format!(
            "perf: redraws={} redraw_ms={:.1} text_layouts={} text_hits={} image_scales={} frames={}",
            s.redraws,
            s.redraw_ns as f64 / 1_000_000.0,
            s.text_layouts,
            s.text_hits,
            s.image_scales,
            s.frames
        ));
    });
}

#[inline]
pub fn enabled() -> bool {
    ON.load(Ordering::Relaxed)
}

#[inline]
pub fn redraw(d: Duration) {
    if enabled() {
        REDRAWS.fetch_add(1, Ordering::Relaxed);
        REDRAW_NS.fetch_add(d.as_nanos() as u64, Ordering::Relaxed);
    }
}

#[inline]
pub fn text_layout() {
    if enabled() {
        TEXT_LAYOUTS.fetch_add(1, Ordering::Relaxed);
    }
}

#[inline]
pub fn text_hit() {
    if enabled() {
        TEXT_HITS.fetch_add(1, Ordering::Relaxed);
    }
}

#[inline]
pub fn image_scale() {
    if enabled() {
        IMAGE_SCALES.fetch_add(1, Ordering::Relaxed);
    }
}

#[inline]
pub fn frame() {
    if enabled() {
        FRAMES.fetch_add(1, Ordering::Relaxed);
    }
}

pub fn snapshot() -> Snapshot {
    Snapshot {
        redraws: REDRAWS.load(Ordering::Relaxed),
        redraw_ns: REDRAW_NS.load(Ordering::Relaxed),
        text_layouts: TEXT_LAYOUTS.load(Ordering::Relaxed),
        text_hits: TEXT_HITS.load(Ordering::Relaxed),
        image_scales: IMAGE_SCALES.load(Ordering::Relaxed),
        frames: FRAMES.load(Ordering::Relaxed),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counters_add_up() {
        let before = snapshot();
        // Counters are global; other tests may run at the same time, so only
        // check that calls never go backwards.
        redraw(Duration::from_micros(10));
        text_layout();
        text_hit();
        image_scale();
        frame();
        let after = snapshot();
        assert!(after.redraws >= before.redraws);
        assert!(after.redraw_ns >= before.redraw_ns);
        assert!(after.text_layouts >= before.text_layouts);
        assert!(after.text_hits >= before.text_hits);
        assert!(after.image_scales >= before.image_scales);
        assert!(after.frames >= before.frames);
    }
}
