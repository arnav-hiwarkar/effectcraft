//! The UI-pass probe behind the `ui.perf` control method: an opt-in measurement window that
//! counts, separately, the repaint requests the app received (by call site), the UI passes that
//! completed, and the distinct comp frames whose live image the Composition viewer submitted.
//! Nothing is recorded while no window is open.
//!
//! Everything is keyed to the beginning of the app's tick ([`crate::EffectcraftApp::tick`], the
//! entry the desktop, web and headless hosts all call, in a UI pass or a hidden logic-only
//! tick). There the probe reads egui's own record of the requests that led to the tick
//! ([`egui::Context::repaint_causes`]: every `request_repaint*` call, from any thread, since the
//! previous pass or tick began), so several requests one pass satisfies count as several
//! requests and one pass, and starts the pass timer. A request counts when a window was open
//! at the beginning of the tick that collects it; a pass counts, with its time, when its tick
//! began in an open window and the pass completed (not discarded). The integration's repaint
//! callback and scheduling are left alone.
//!
//! The boundary is the app's root UI submission: stock eframe at the pinned revision does not
//! tell the app whether the backend presented a frame, so no count here is a display present.

use std::collections::BTreeMap;

use serde_json::{Value, json};

/// Distinct request causes kept; later new causes are counted under `otherCauses`.
const MAX_CAUSES: usize = 128;
/// Pass times kept (about two minutes at 120 passes a second); later ones are counted as dropped.
const MAX_SAMPLES: usize = 16_384;

#[derive(Default)]
pub(crate) struct PerfProbe {
    window: Option<Window>,
}

struct Window {
    started_at: f64,
    passes: u64,
    requests: u64,
    by_cause: BTreeMap<String, u64>,
    other_causes: u64,
    viewer_frames: u64,
    last_viewer_frame: Option<(u64, i64)>,
    drawn_viewer_frame: Option<(u64, i64)>,
    pass_ms: Vec<f32>,
    dropped_samples: u64,
    tick_started: Option<web_time::Instant>,
}

impl PerfProbe {
    /// Open a new window (dropping any open one) at app time `now`.
    pub(crate) fn start(&mut self, now: f64) {
        self.window = Some(Window {
            started_at: now,
            passes: 0,
            requests: 0,
            by_cause: BTreeMap::new(),
            other_causes: 0,
            viewer_frames: 0,
            last_viewer_frame: None,
            drawn_viewer_frame: None,
            pass_ms: vec![],
            dropped_samples: 0,
            tick_started: None,
        });
    }

    pub(crate) fn stop(&mut self) {
        self.window = None;
    }

    /// The app's tick began (in a UI pass or logic-only): count the requests that led to it and
    /// time the pass from here.
    pub(crate) fn begin_tick(&mut self, ctx: &egui::Context) {
        let Some(w) = &mut self.window else { return };
        w.tick_started = Some(web_time::Instant::now());
        w.drawn_viewer_frame = None;
        for cause in ctx.repaint_causes() {
            w.requests += 1;
            let key = cause_key(&cause);
            if let Some(n) = w.by_cause.get_mut(&key) {
                *n += 1;
            } else if w.by_cause.len() < MAX_CAUSES {
                w.by_cause.insert(key, 1);
            } else {
                w.other_causes += 1;
            }
        }
    }

    /// The root Composition viewer handed the live image to the painter.
    pub(crate) fn note_viewer_frame(&mut self, ctx: &egui::Context, key: crate::frames::FrameKey) {
        if let Some(w) = &mut self.window
            && ctx.viewport_id() == egui::ViewportId::ROOT
        {
            w.drawn_viewer_frame = Some((key.comp, key.frame));
        }
    }

    /// A root UI pass completed. Count it only if its tick began within the window.
    pub(crate) fn end_pass(&mut self) {
        let Some(w) = &mut self.window else { return };
        let Some(t0) = w.tick_started.take() else { return };
        w.passes += 1;
        if w.pass_ms.len() < MAX_SAMPLES {
            w.pass_ms.push(t0.elapsed().as_secs_f32() * 1000.0);
        } else {
            w.dropped_samples += 1;
        }
        let viewer_frame = w.drawn_viewer_frame.take();
        if viewer_frame.is_some() && viewer_frame != w.last_viewer_frame {
            w.viewer_frames += 1;
            w.last_viewer_frame = viewer_frame;
        }
    }

    /// The window's counts at app time `now`; `None` with no window.
    pub(crate) fn snapshot(&self, now: f64) -> Option<Value> {
        let w = self.window.as_ref()?;
        let mut sorted = w.pass_ms.clone();
        sorted.sort_by(f32::total_cmp);
        Some(json!({
            "elapsedS": now - w.started_at,
            "repaintRequests": {"total": w.requests, "byCause": w.by_cause, "otherCauses": w.other_causes},
            "uiPasses": w.passes,
            "viewerFrames": w.viewer_frames,
            "passMs": {
                "samples": sorted.len(),
                "dropped": w.dropped_samples,
                "p50": nearest_rank(&sorted, 50),
                "p95": nearest_rank(&sorted, 95),
                "max": sorted.last(),
            },
        }))
    }
}

/// `file:line` of the request (`file:line reason` when it gives one). Workspace files keep their
/// relative path; an absolute path is cut to `<crate dir>/src/...`, or to its file name when it
/// has no `src` directory, so no machine path leaves the app.
fn cause_key(cause: &egui::RepaintCause) -> String {
    let file = cause.file.replace('\\', "/");
    let file = if file.starts_with('/') || file.contains(":/") {
        match file.rfind("/src/") {
            Some(src) => file[file[..src].rfind('/').map_or(0, |i| i + 1)..].to_string(),
            None => file.rsplit('/').next().unwrap_or_default().to_string(),
        }
    } else {
        file
    };
    if cause.reason.is_empty() { format!("{file}:{}", cause.line) } else { format!("{file}:{} {}", cause.line, cause.reason) }
}

/// The nearest-rank percentile `p` of ascending `sorted`; `None` when empty.
fn nearest_rank(sorted: &[f32], p: usize) -> Option<f32> {
    let rank = (p * sorted.len()).div_ceil(100).max(1);
    sorted.get(rank - 1).copied()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::EffectcraftApp;
    use crate::control::ControlRequest;
    use effectcraft_engine::Session;
    use effectcraft_engine::commands::viewer_cmds::FastPreviews;
    use effectcraft_engine::preview::{PlayFrom, PreviewPreset, PreviewRange, PreviewResolution};
    use std::sync::mpsc::{Receiver, Sender, channel};

    #[test]
    fn nearest_rank_picks_a_sample_at_or_above_the_rank() {
        let sorted: Vec<f32> = (1..=20).map(|i| i as f32).collect();
        assert_eq!(nearest_rank(&sorted, 50), Some(10.0));
        assert_eq!(nearest_rank(&sorted, 95), Some(19.0));
        assert_eq!(nearest_rank(&[7.0], 95), Some(7.0));
        assert_eq!(nearest_rank(&[], 50), None);
    }

    #[test]
    fn no_absolute_path_leaves_the_app() {
        let at = |file| cause_key(&egui::RepaintCause { file, line: 7, reason: "".into() });
        assert_eq!(at("/home/ci/.cargo/git/checkouts/egui-1/b977/crates/egui/src/context.rs"), "egui/src/context.rs:7");
        assert_eq!(at("C:\\Users\\ci\\.cargo\\registry\\src\\x\\winit-1\\src\\lib.rs"), "winit-1/src/lib.rs:7");
        assert_eq!(at("/Users/someone/build/generated.rs"), "generated.rs:7");
        assert_eq!(at("crates/ui-egui/src/app/frame.rs"), "crates/ui-egui/src/app/frame.rs:7");
    }

    /// A host shaped like eframe's (`epi_integration`: the raw-input hook, then `App::logic` and
    /// `App::ui` inside one `run_ui`, or `App::logic` alone in `run_logic` while hidden), whose
    /// logic calls the shared `tick` directly as the desktop and web hosts do.
    struct Host {
        ctx: egui::Context,
        frame: eframe::Frame,
        app: EffectcraftApp,
        control: Sender<ControlRequest>,
    }

    impl Host {
        fn new() -> Host {
            let mut s = Session::default();
            s.execute("comp.new", json!({"name": "Probe", "width": 64, "height": 36, "frameRate": 24, "duration": 2})).unwrap();
            s.execute("layer.newSolid", json!({"color": "#3080ff", "width": 16, "height": 16})).unwrap();
            let mut app = EffectcraftApp::new(s);
            app.ui.start_screen = false;
            app.ui.show_menu_bar = false;
            app.use_manual_clock();
            let (control, rx) = channel();
            app.control_rx = Some(rx);
            let ctx = egui::Context::default();
            crate::framework::install_headless(&ctx);
            Host { ctx, frame: eframe::Frame::_new_kittest(), app, control }
        }

        fn raw(&self) -> egui::RawInput {
            let size = egui::vec2(960.0, 640.0);
            egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)), ..Default::default() }
        }

        /// The desktop/web hosts' `logic`, as far as the shared app goes.
        fn logic(app: &mut EffectcraftApp, ctx: &egui::Context, frame: &eframe::Frame) {
            app.tick(ctx, frame);
            app.finish_ime_logic(ctx);
            app.close_path(ctx);
        }

        /// One visible frame; `replay`: the first pass is discarded and laid out again.
        fn visible(&mut self, replay: bool) {
            let mut raw = self.raw();
            eframe::App::raw_input_hook(&mut self.app, &self.ctx, &mut raw);
            let (app, frame) = (&mut self.app, &mut self.frame);
            let mut out = self.ctx.run_ui(raw, |ui| {
                if replay && ui.ctx().current_pass_index() == 0 {
                    ui.ctx().request_discard("perf probe test replay");
                }
                Host::logic(app, ui.ctx(), frame);
                eframe::App::ui(app, ui, frame);
            });
            out.textures_delta.clear();
        }

        /// One logic-only tick of a hidden window.
        fn hidden(&mut self) {
            let mut raw = self.raw();
            eframe::App::raw_input_hook(&mut self.app, &self.ctx, &mut raw);
            let (app, frame) = (&mut self.app, &self.frame);
            let _ = self.ctx.run_logic(&raw, |ctx| Host::logic(app, ctx, frame));
        }

        /// Three repaint requests from this file, as three wake-ups before one tick.
        fn wake(&self) {
            for _ in 0..3 {
                self.ctx.request_repaint();
            }
        }

        /// Queue `ui.perf {action}` on the control channel; its reply after the next tick.
        fn perf(&self, action: &str) -> Receiver<Value> {
            let (req, reply) = ControlRequest::new("ui.perf", json!({"action": action}));
            self.control.send(req).unwrap();
            reply
        }

        /// Visible frames until the viewer's live texture holds comp frame `n`, then one more;
        /// the frame is rendered on the worker pool, so wait for it (bounded) and fail loudly.
        /// Returns the visible frames run.
        fn show_frame(&mut self, n: i64) -> u64 {
            self.app.session.execute("time.set", json!({"frame": n})).unwrap();
            for i in 1..=2000 {
                self.visible(false);
                if self.app.viewer_tex.as_ref().is_some_and(|(_, k, _)| k.frame == n) {
                    self.visible(false);
                    return i + 1;
                }
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            panic!("comp frame {n} never reached the viewer");
        }
    }

    fn ours(v: &Value) -> u64 {
        v["repaintRequests"]["byCause"].as_object().unwrap().iter().filter(|(k, _)| k.contains("perf_probe.rs")).map(|(_, n)| n.as_u64().unwrap()).sum()
    }

    fn answer(reply: &Receiver<Value>) -> Value {
        let v = reply.try_recv().expect("ui.perf answers within the tick");
        assert_eq!(v["ok"], true, "{v}");
        v["result"].clone()
    }

    #[test]
    fn a_24_fps_preview_reports_48_viewer_frames_on_a_120_hz_clock() {
        let mut h = Host::new();
        h.show_frame(0);
        let shortcut = h.app.session.prefs.preview.current;
        *h.app.session.prefs.preview.get_mut(shortcut) = PreviewPreset {
            include_audio: false,
            loop_: false,
            cache_before_playback: true,
            range: PreviewRange::EntireDuration,
            play_from: PlayFrom::RangeStart,
            resolution: PreviewResolution::Full,
            ..Default::default()
        };
        h.app.play(0.0);
        // Let the real cache fill without advancing the fake clock or measuring worker waits.
        for _ in 0..2000 {
            h.visible(false);
            if !h.app.playback.caching {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(h.app.playback.playing && !h.app.playback.caching, "the 48-frame cache must be ready before playback");
        let started = h.perf("start");
        h.visible(false);
        assert!(answer(&started).is_null());

        for _ in 0..240 {
            h.app.clock_mut().advance(1.0 / 120.0);
            h.wake();
            h.visible(false);
        }
        let stopped = h.perf("stop");
        h.visible(false);
        let v = answer(&stopped);
        assert_eq!(v["uiPasses"], 240, "{v}");
        assert_eq!(v["viewerFrames"], 48, "{v}");
        assert_eq!(ours(&v), 720, "{v}");
    }

    /// Through the host's own tick: requests, passes and live viewer frames are counted apart;
    /// the window starts and ends at the beginning of the tick that handles the command; hidden
    /// ticks count requests but not passes; a replayed pass counts once with one time sample;
    /// a viewer that draws no live image (wireframes) adds no frame.
    #[test]
    fn the_host_tick_counts_requests_passes_and_live_viewer_frames_apart() {
        let mut h = Host::new();
        for _ in 0..4 {
            h.visible(false);
        }
        assert!(h.app.is_ready(), "fonts are ready after the warm-up passes");
        h.show_frame(0);
        // Requests before the start's tick belong to no window.
        h.wake();
        let started = h.perf("start");
        h.visible(false);
        assert!(answer(&started).is_null());

        let (mut passes, mut wakes) = (0u64, 0u64);
        for _ in 0..10 {
            h.wake();
            h.visible(false);
            (passes, wakes) = (passes + 1, wakes + 1);
        }
        for _ in 0..5 {
            h.wake();
            h.hidden();
            wakes += 1;
        }
        h.wake();
        h.visible(true);
        (passes, wakes) = (passes + 1, wakes + 1);
        // The snapshot's own tick: its requests are in, its pass is not yet.
        h.wake();
        let snap = h.perf("snapshot");
        h.visible(false);
        wakes += 1;
        let v = answer(&snap);
        assert_eq!(v["uiPasses"].as_u64(), Some(passes), "visible frames, the replay once, hidden ticks never: {v}");
        assert_eq!(ours(&v), 3 * wakes, "every request counts, though one tick served three: {v}");
        assert!(v["repaintRequests"]["total"].as_u64().unwrap() >= ours(&v));
        let ms = &v["passMs"];
        assert_eq!(ms["samples"].as_u64().unwrap() + ms["dropped"].as_u64().unwrap(), passes, "one time per counted pass");
        assert!(ms["p50"].as_f64().unwrap() <= ms["p95"].as_f64().unwrap());
        passes += 1;

        // Live frames: each distinct frame the viewer drew counts once, however many passes show it.
        let before = v["viewerFrames"].as_u64().unwrap();
        assert_eq!(before, 1, "frame 0, drawn again and again, counts once: {v}");
        for n in 1..=3 {
            passes += h.show_frame(n);
        }
        let options = &mut h.app.session.state.viewer;
        let normal = std::mem::replace(&mut options.fast_previews, FastPreviews::Wireframe);
        h.app.session.execute("time.set", json!({"frame": 7})).unwrap();
        for _ in 0..30 {
            h.visible(false);
            passes += 1;
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        let wire = h.perf("snapshot");
        h.visible(false);
        let v = answer(&wire);
        assert_eq!(v["viewerFrames"].as_u64(), Some(before + 3), "frames 1-3 once each, nothing for wireframes: {v}");
        assert_eq!(v["uiPasses"].as_u64(), Some(passes));
        passes += 1;
        h.app.session.state.viewer.fast_previews = normal;
        passes += h.show_frame(7);

        let stopped = h.perf("stop");
        h.visible(false);
        let v = answer(&stopped);
        assert_eq!(v["viewerFrames"].as_u64(), Some(before + 4), "{v}");
        assert_eq!(v["uiPasses"].as_u64(), Some(passes));
        let after = h.perf("snapshot");
        h.visible(false);
        assert_eq!(after.try_recv().unwrap()["ok"], false, "no window after stop");
    }
}
