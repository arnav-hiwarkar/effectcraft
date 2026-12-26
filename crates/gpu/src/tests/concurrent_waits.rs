//! Threads that wait for their own frames while others submit, as an export with several GPU
//! frames in flight does.
#![cfg(not(target_arch = "wasm32"))]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use crate::Gpu;
use crate::context::{Enc, Params};

const WORKERS: usize = 3;

/// Submit `passes` full-size kernels and read a few pixels of the result back.
fn frame(g: &crate::GpuContext, passes: usize) -> bool {
    let mut e = Enc::new(g);
    let (src, out) = (e.image(1024, 1024), e.image(1024, 1024));
    for _ in 0..passes {
        e.pixels("fill", &Params::default(), &src, None, &out, None);
    }
    e.download_rect(&out, [0, 0, 8, 8]).is_some()
}

/// A wait longer than one look at the device must survive the submits of other threads: with
/// `PollType::Wait` in 20 ms slices, wgpu 30 panicked when a slice timed out as another thread's
/// submit cleared the finished work ("If the queue is empty, the current submission index (185)
/// should be at least the wait submission index (187)"), which retired the context. A device of
/// its own: before the fix this test loses it.
#[test]
fn waits_survive_submits_of_other_threads() {
    crate::tests::hold_gpu_lock();
    let made = Gpu::try_headless();
    let Some(gpu) = crate::tests::require_gpu("concurrent waits", made.as_ref()) else {
        eprintln!("concurrent waits: no adapter, skipping");
        return;
    };
    let g = gpu.context();
    // As many passes as keep this device busy for longer than the former slice.
    let mut passes = 4;
    while passes < 2048 {
        let start = Instant::now();
        assert!(frame(g, passes));
        if start.elapsed() > Duration::from_millis(25) {
            break;
        }
        passes *= 2;
    }
    let left = AtomicUsize::new(WORKERS);
    std::thread::scope(|s| {
        for _ in 0..WORKERS {
            s.spawn(|| {
                let start = Instant::now();
                while start.elapsed() < Duration::from_secs(6) && frame(g, passes) {}
                left.fetch_sub(1, Ordering::SeqCst);
            });
        }
        s.spawn(|| {
            while left.load(Ordering::SeqCst) > 0 {
                g.queue.submit([]);
                std::thread::sleep(Duration::from_micros(50));
            }
        });
    });
    assert!(gpu.context().check_health().is_ok(), "the context was retired: {:?}", gpu.context().check_health());
}
