use std::sync::Arc;
use std::sync::atomic::AtomicUsize;

use effectcraft_project::BitDepth;
use effectcraft_raster::yuv::{Codes420, Frame420};
use effectcraft_render::Renderer;
use effectcraft_time::Tick;

use super::{Credit, GpuActor, HistogramSource, Status};
use crate::PackedError;
use crate::tests::{Pattern, Scene, gpu, opts};

fn source() -> HistogramSource {
    let scene = Scene::new(BitDepth::Bpc8);
    HistogramSource {
        project: Arc::new(scene.p),
        comp: scene.cid,
        footage: Arc::new(Pattern),
        expressions: None,
        options: opts(),
        conversion: Codes420::Ten.into(),
    }
}

#[test]
fn abandonment_cannot_steal_the_owners_credit() {
    let used = Arc::new(AtomicUsize::new(0));
    let caller = Credit::reserve(&used, 1).unwrap();
    let owner = caller.clone();
    drop(caller);
    assert!(matches!(Credit::reserve(&used, 1), Err(PackedError::Busy)));
    drop(owner);
    assert!(Credit::reserve(&used, 1).is_ok());
}

#[test]
fn ordered_stream_matches_cpu_codes_across_multiple_windows_and_a_short_tail() {
    let Some(_) = gpu() else { return };
    let source = source();
    let renderer = Renderer::new(&source.project, source.footage.as_ref(), source.options);
    let rgba = renderer.comp_frame_cpu(source.comp, Tick::ZERO);
    let inputs = [[0.0; 3], [1.0; 3], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
    let mut seen = Vec::new();
    source
        .for_each_histogram(inputs.map(|bg| (Tick::ZERO, bg)), 2, |result| {
            seen.push(result.background);
            let Frame420::Bits10(planes) = source.conversion.over(&rgba, result.background) else { panic!("wrong depth") };
            for (actual, codes) in result.planes().into_iter().zip([planes.y, planes.u, planes.v]) {
                let mut expected = vec![0; actual.len()];
                for code in codes {
                    expected[usize::from(code)] += 1;
                }
                assert_eq!(actual, expected);
            }
            Ok(())
        })
        .unwrap();
    assert_eq!(seen, inputs);
}

#[test]
fn idle_last_map_completes_with_an_unread_head_and_a_cancelled_neighbour() {
    let Some(_) = gpu() else { return };
    let actor = GpuActor::start(source(), 3).unwrap();
    let first = actor.try_histogram(Tick::ZERO, [0.0; 3]).unwrap();
    let cancelled = actor.try_histogram(Tick::ZERO, [0.5; 3]).unwrap();
    cancelled.cancel();
    let last = actor.try_histogram(Tick::ZERO, [1.0; 3]).unwrap();
    // No new command or shutdown to drive the last fence and map.
    let result = last.reply.recv_timeout(crate::readback::TIMEOUT * 3).unwrap().unwrap();
    drop(last);
    assert!(matches!(actor.try_histogram(Tick::ZERO, [0.0; 3]), Err(PackedError::Busy)));
    assert!(matches!(cancelled.wait(), Err(PackedError::Cancelled)));
    let tail = actor.try_histogram(Tick::ZERO, [1.0; 3]).unwrap();
    actor.finish().unwrap();
    assert_ne!(first.wait().unwrap().planes(), result.planes());
    assert_eq!(tail.wait().unwrap().planes(), result.planes());
}

#[test]
fn loss_refuses_unread_and_new_work_and_old_notifications_cannot_retire_a_restart() {
    let Some(_) = gpu() else { return };
    let mut actor = GpuActor::start(source(), 2).unwrap();
    let held = actor.try_histogram(Tick::ZERO, [0.0; 3]).unwrap().wait().unwrap();
    let before = actor.try_histogram(Tick::ZERO, [1.0; 3]).unwrap();
    let lose = match &*actor.generation.status.lock().unwrap() {
        Status::Live(context) => context.device_failure_notifier(),
        _ => panic!("expected a live generation"),
    };
    lose("injected loss".into());
    assert!(matches!(before.wait(), Err(PackedError::Device(_))));
    assert!(matches!(actor.try_histogram(Tick::ZERO, [0.0; 3]), Err(PackedError::Device(_))));
    actor.restart().unwrap();
    lose("late notification".into());
    let fresh = actor.try_histogram(Tick::ZERO, [0.0; 3]).unwrap();
    assert!(matches!(actor.try_histogram(Tick::ZERO, [0.0; 3]), Err(PackedError::Busy)));
    let fresh = fresh.wait().unwrap();
    assert_ne!(fresh.generation, held.generation);
    assert_eq!(fresh.planes(), held.planes());
    drop(held);
    drop(fresh);
    let old = actor.try_histogram(Tick::ZERO, [0.0; 3]).unwrap();
    actor.restart().unwrap();
    assert!(matches!(old.wait(), Err(PackedError::StaleGeneration)));
    actor.finish().unwrap();
}
