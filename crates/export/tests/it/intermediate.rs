//! Exercise the real encoder, import, provider, fallback and publication boundary.
use std::sync::Arc;

use effectcraft_color::Label;
use effectcraft_export::render_queue::{AudioOutput, Channels, FieldRender, OutputFormat, OutputModule, ProResProfile, RenderSettings, TimeSpan};
use effectcraft_export::{ExportError, Job, JobOptions, ProResIntermediate};
use effectcraft_keyframe::Value;
use effectcraft_media::MediaPool;
use effectcraft_project::{BitDepth, ColorSpace, Comp, ItemId, ItemKind, LayerSource, Project, build};
use effectcraft_render::passes::block_on;
use effectcraft_time::{FrameRate, Tick};

fn job<'a>(p: &'a Project, comp: ItemId, pool: &'a MediaPool, settings: &'a RenderSettings, output: &'a OutputModule, path: &'a str) -> Job<'a> {
    Job {
        project: p,
        comp,
        footage: pool,
        settings,
        output,
        path,
        expr: None,
        accel: None,
        sink: None,
        options: JobOptions { strict_footage: true, ..Default::default() },
        nested_switches: true,
    }
}

fn proxy() -> OutputModule {
    OutputModule { prores_profile: ProResProfile::Proxy, audio: AudioOutput::Off, ..OutputModule::for_format(OutputFormat::ProRes) }
}

fn make(pool: &MediaPool, output: &OutputModule) -> ProResIntermediate {
    let (p, id) = crate::support::project(None);
    let settings = RenderSettings::default();
    let source = job(&p, id, pool, &settings, output, "source.mov");
    block_on(ProResIntermediate::render(source, 1 << 20, &mut |_| true)).unwrap()
}

fn import(pool: &MediaPool, movie: &ProResIntermediate, path: &str) -> (Project, ItemId, ItemId) {
    import_bytes(pool, movie.bytes(), path)
}

fn import_bytes(pool: &MediaPool, bytes: Arc<[u8]>, path: &str) -> (Project, ItemId, ItemId) {
    let (f, _) = pool.probe_and_add_bytes(path, bytes, false).unwrap();
    let mut p = Project::default();
    let mut c = Comp::new(f.width, f.height, f.frame_rate, f.duration);
    let item = p.add_item("Source", Label::Aqua, None, ItemKind::Footage(f));
    c.layers.push(build::layer(&mut p, &c, "Source", LayerSource::Footage { item }, (c.width, c.height), None));
    let id = p.add_item("Comp", Label::Sandstone, None, ItemKind::Comp(c.into()));
    (p, id, item)
}

#[test]
fn fractional_proxy_duration_survives_the_movie_clock() {
    let pool = MediaPool::new();
    let output = proxy();
    let settings = RenderSettings::default();
    let (mut p, id) = crate::support::project(None);
    let rate = FrameRate::FPS_29_97;
    let comp = p.comp_mut(id).unwrap();
    comp.frame_rate = rate;
    comp.duration = rate.tick_of(7);
    comp.work_area = (Tick::ZERO, comp.duration);
    let source = job(&p, id, &pool, &settings, &output, "fractional.mov");
    let clip = block_on(ProResIntermediate::render(source, 1 << 20, &mut |_| true)).unwrap();
    let bytes = clip.bytes();
    let mov = craft_media::isobmff::open(bytes.as_ref()).unwrap();
    assert_eq!(mov.duration * rate.num as u64, 7 * rate.den as u64 * u64::from(mov.timescale));
    assert_eq!(mov.tracks[0].tkhd_duration, mov.duration);
}

#[test]
fn imported_proxy_keeps_every_sample_and_a_profile_change_reencodes() {
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("out.mov");
    let path = dest.to_str().unwrap();
    let pool = MediaPool::new();
    let output = proxy();
    let settings = RenderSettings::default();
    let movie = make(&pool, &output);
    let (p, id, _) = import(&pool, &movie, "clip.mov");
    let j = job(&p, id, &pool, &settings, &output, path);
    let report = block_on(movie.export(&j, &mut |_| true)).unwrap();
    assert!(report.timing.encoder.contains("intermediate passthrough"));
    assert!(!report.timing.encoder.contains("software encoder"));
    assert!(report.timing.encode_seconds.is_none());
    let bytes = std::fs::read(&dest).unwrap();
    assert_eq!(bytes.as_slice(), movie.bytes().as_ref());
    let mov = craft_media::isobmff::open(bytes.as_slice()).unwrap();
    let video = &mov.tracks[0];
    assert_eq!(video.entries[0].format.0, *b"apco");
    assert_eq!(video.samples.len() as u64, report.frames);
    let decode = |i| craft_video::prores::decode_frame(&mov.read_sample(bytes.as_slice(), 0, i).unwrap()).unwrap();
    let first = decode(0);
    assert_eq!(first.bit_depth, 10);
    assert_ne!(first.y, decode(video.samples.len() - 1).y);

    let hq = OutputModule { prores_profile: ProResProfile::Hq, ..output.clone() };
    let changed = job(&p, id, &pool, &settings, &hq, path);
    let report = block_on(movie.export(&changed, &mut |_| true)).unwrap();
    assert!(!report.timing.encoder.contains("passthrough"));
    let bytes = std::fs::read(dest).unwrap();
    let mov = craft_media::isobmff::open(bytes.as_slice()).unwrap();
    assert_eq!(mov.tracks[0].entries[0].format.0, *b"apch");
}

#[test]
fn full_chroma_trims_preserve_promoted_alpha_and_xq_samples_at_odd_sizes() {
    use ProResProfile::{Hq, P4444, P4444Xq};

    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("cut.mov");
    let path = dest.to_str().unwrap();
    let settings = RenderSettings::default();
    let (mut source, id) = crate::support::project(None);
    source.settings.bit_depth = BitDepth::Bpc32;
    let comp = source.comp_mut(id).unwrap();
    comp.width += 1;
    comp.height += 1;
    comp.layers[0].props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(50.05);
    for (profile, channels) in [(Hq, Channels::Rgba), (P4444Xq, Channels::Rgba), (P4444, Channels::Rgb)] {
        let pool = MediaPool::new();
        let output = OutputModule { channels, prores_profile: profile, ..proxy() };
        let capture = job(&source, id, &pool, &settings, &output, "source.mov");
        let clip = block_on(ProResIntermediate::render(capture, 1 << 20, &mut |_| true)).unwrap();
        let original = clip.bytes();
        let movie = craft_media::isobmff::open(original.as_ref()).unwrap();
        let (mut p, cid, _) = import(&pool, &clip, "clip.mov");
        p.settings = source.settings.clone();
        let comp = p.comp_mut(cid).unwrap();
        comp.work_area = (comp.frame_rate.tick_of(4), comp.frame_rate.tick_of(7));
        let cut = job(&p, cid, &pool, &settings, &output, path);
        let report = block_on(clip.export(&cut, &mut |_| true)).unwrap();
        assert!(report.timing.encoder.contains("remuxed original samples"), "{:?}", report.timing);
        assert!(report.timing.encoder.contains(output.effective_prores_profile().label()));
        let bytes = std::fs::read(&dest).unwrap();
        let delivered = craft_media::isobmff::open(bytes.as_slice()).unwrap();
        assert_eq!(delivered.tracks[0].entries, movie.tracks[0].entries);
        assert_eq!(delivered.tracks[0].samples.len(), 3);
        for (i, src) in (4..7).enumerate() {
            assert_eq!(delivered.read_sample(bytes.as_slice(), 0, i).unwrap(), movie.read_sample(original.as_ref(), 0, src).unwrap());
        }
        let frame = craft_video::prores::decode_frame(&delivered.read_sample(bytes.as_slice(), 0, 2).unwrap()).unwrap();
        assert_eq!(frame.cb.len(), frame.y.len());
        assert_eq!(frame.alpha.is_some(), channels == Channels::Rgba);
        if let Some(alpha) = frame.alpha {
            assert!(alpha.iter().min() < alpha.iter().max());
        }
    }
}

#[test]
fn a_matte_or_premultiplied_capture_cannot_bypass_import_interpretation() {
    use effectcraft_export::render_queue::AlphaMode;

    for (channels, alpha_mode) in [(Channels::Alpha, AlphaMode::Straight), (Channels::Rgba, AlphaMode::Premultiplied)] {
        let pool = MediaPool::new();
        let settings = RenderSettings::default();
        let output = OutputModule { channels, alpha_mode, prores_profile: ProResProfile::P4444, ..proxy() };
        let clip = make(&pool, &output);
        let (p, id, _) = import(&pool, &clip, "clip.mov");
        let mut j = job(&p, id, &pool, &settings, &output, "deliver.mov");
        j.sink = Some(&|_, _| {});
        let report = block_on(clip.export(&j, &mut |_| true)).unwrap();
        assert!(!report.timing.encoder.contains("passthrough"));
    }
}

#[test]
fn one_changed_parameter_always_defeats_passthrough() {
    let pool = MediaPool::new();
    let settings = RenderSettings::default();
    let output = proxy();
    let movie = make(&pool, &output);
    let (p, id, item) = import(&pool, &movie, "clip.mov");
    let copied = |p: &Project, settings: &RenderSettings, output: &OutputModule| {
        let mut j = job(p, id, &pool, settings, output, "deliver.mov");
        j.sink = Some(&|_, _| {});
        block_on(movie.export(&j, &mut |_| true)).unwrap().timing.encoder.contains("intermediate passthrough")
    };
    assert!(copied(&p, &settings, &output));
    let mut crop = output.clone();
    crop.crop.enabled = true;
    crop.crop.left = 1;
    crop.crop.right = -1;
    assert!(!copied(&p, &settings, &crop));
    let mut resize = output.clone();
    resize.resize.enabled = true;
    resize.resize.width = crate::support::W;
    resize.resize.height = crate::support::H;
    assert!(!copied(&p, &settings, &resize));
    assert!(!copied(&p, &settings, &OutputModule { channels: Channels::Rgba, ..output.clone() }));
    assert!(!copied(&p, &settings, &OutputModule { audio: AudioOutput::On, ..output.clone() }));
    assert!(!copied(&p, &RenderSettings { field_render: FieldRender::UpperFirst, ..settings.clone() }, &output));
    assert!(!copied(&p, &RenderSettings { resolution: 0.5, ..settings.clone() }, &output));
    assert!(!copied(&p, &RenderSettings { frame_rate: Some(FrameRate::new(99, 10)), ..settings.clone() }, &output));
    // Identical frame count and coded dimensions do not establish identity.
    let mut edited = p.clone();
    edited.settings.bit_depth = BitDepth::Bpc16;
    assert!(!copied(&edited, &settings, &output));
    let mut edited = p.clone();
    edited.settings.output_space = Some(ColorSpace::Rec709);
    assert!(!copied(&edited, &settings, &output));
    let mut edited = p.clone();
    edited.comp_mut(id).unwrap().layers[0].props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(99.0);
    assert!(!copied(&edited, &settings, &output));
    let mut edited = p.clone();
    edited.comp_mut(id).unwrap().layers[0].start_time = Tick(1);
    assert!(!copied(&edited, &settings, &output));
    let mut edited = p.clone();
    let spec = effectcraft_effects::find("ec.generate.gradientramp").unwrap();
    let effect = effectcraft_effects::instantiate(spec, &mut build::Ids(&mut edited.next_id), spec.name, [64.0, 48.0]);
    edited.comp_mut(id).unwrap().layers[0].props.sub_mut("effects").unwrap().children.push(effect.into());
    assert!(!copied(&edited, &settings, &output));
    let mut edited = p.clone();
    let extra = build::layer(&mut edited, p.comp(id).unwrap(), "Extra", LayerSource::Null, (0, 0), None);
    edited.comp_mut(id).unwrap().layers.push(extra);
    assert!(!copied(&edited, &settings, &output));
    let mut edited = p.clone();
    let ItemKind::Footage(f) = &mut edited.item_mut(item).unwrap().kind else { panic!("expected footage") };
    f.loop_count = 2;
    assert!(!copied(&edited, &settings, &output));
}

#[test]
fn neither_capture_nor_passthrough_can_exceed_the_sink_budget() {
    let pool = MediaPool::new();
    let settings = RenderSettings::default();
    let output = proxy();
    let (p, id) = crate::support::project(None);
    let source = job(&p, id, &pool, &settings, &output, "source.mov");
    assert!(matches!(block_on(ProResIntermediate::render(source, 1, &mut |_| true)), Err(ExportError::Io(_))));
    let movie = make(&pool, &output);
    let (p, id, _) = import(&pool, &movie, "clip.mov");
    let mut j = job(&p, id, &pool, &settings, &output, "deliver.mov");
    j.options.strict_sink_budget = Some(movie.bytes().len() as u64 - 1);
    j.sink = Some(&|path, _| assert!(!path.ends_with(".mov"), "published oversized movie"));
    assert!(matches!(block_on(movie.export(&j, &mut |_| true)), Err(ExportError::Io(_))));
}

#[test]
fn cancellation_and_late_source_replacement_leave_the_destination_intact() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("source.mov");
    let dest = dir.path().join("out.mov");
    std::fs::write(&dest, b"previous").unwrap();
    let pool = MediaPool::new();
    let output = proxy();
    let settings = RenderSettings::default();
    let movie = make(&pool, &output);
    std::fs::write(&src, movie.bytes()).unwrap();
    let (p, id, _) = import(&pool, &movie, src.to_str().unwrap());
    // A pool with no virtual file must verify the disk bytes.
    let disk = MediaPool::new();
    let j = job(&p, id, &disk, &settings, &output, dest.to_str().unwrap());
    assert!(matches!(block_on(movie.export(&j, &mut |p| p.done < p.total)), Err(ExportError::Cancelled)));
    assert_eq!(std::fs::read(&dest).unwrap(), b"previous");
    let mut changed = movie.bytes().to_vec();
    let at = changed.len() / 2;
    changed[at] ^= 1;
    let error = block_on(movie.export(&j, &mut |p| {
        if p.done == p.total {
            std::fs::write(&src, &changed).unwrap();
        }
        true
    }))
    .unwrap_err();
    assert!(error.to_string().contains("Source changed"), "{error}");
    assert_eq!(std::fs::read(&dest).unwrap(), b"previous");

    let j = job(&p, id, &pool, &settings, &output, dest.to_str().unwrap());
    let changed: Arc<[u8]> = changed.into();
    let error = block_on(movie.export(&j, &mut |p| {
        if p.done == p.total {
            pool.add_bytes(src.to_str().unwrap(), changed.clone());
        }
        true
    }))
    .unwrap_err();
    assert!(error.to_string().contains("Source changed"), "{error}");
    assert_eq!(std::fs::read(&dest).unwrap(), b"previous");
}

#[test]
fn trimmed_intermediate_rebases_the_clock_without_changing_a_sample() {
    let pool = MediaPool::new();
    let output = proxy();
    let settings = RenderSettings::default();
    let (mut p, id) = crate::support::project(None);
    let rate = FrameRate::FPS_29_97;
    // The complete 30-frame movie fits a millisecond clock. Neither cut does.
    let comp = p.comp_mut(id).unwrap();
    comp.frame_rate = rate;
    comp.duration = rate.tick_of(30);
    comp.work_area = (Tick::ZERO, comp.duration);
    comp.layers[0].in_point = rate.tick_of(5);
    comp.layers[0].out_point = rate.tick_of(29);
    let source = job(&p, id, &pool, &settings, &output, "source.mov");
    let clip = block_on(ProResIntermediate::render(source, 1 << 20, &mut |_| true)).unwrap();
    let original = clip.bytes();
    let movie = craft_media::isobmff::open(original.as_ref()).unwrap();
    let (mut p, id, _) = import(&pool, &clip, "clip.mov");
    p.comp_mut(id).unwrap().work_area = (rate.tick_of(3), rate.tick_of(8));
    let tail = TimeSpan::Custom { start: rate.tick_of(28), end: rate.tick_of(30) };
    for (time_span, range) in [(TimeSpan::WorkArea, 3..8), (tail, 28..30)] {
        let settings = RenderSettings { time_span, ..Default::default() };
        let delivered = Arc::new(std::sync::OnceLock::new());
        let captured = delivered.clone();
        let sink = move |path: &str, bytes: Vec<u8>| {
            if path.ends_with(".mov") {
                assert!(captured.set(bytes).is_ok());
            }
        };
        let mut j = job(&p, id, &pool, &settings, &output, "cut.mov");
        j.sink = Some(&sink);
        j.options.strict_sink_budget = Some(original.len() as u64 - 1);
        let report = block_on(clip.export(&j, &mut |_| true)).unwrap();
        assert!(report.timing.encoder.contains("remuxed original samples"), "{:?}", report.timing);
        assert!(report.timing.encode_seconds.is_none());
        let bytes = delivered.get().unwrap().as_slice();
        let cut = craft_media::isobmff::open(bytes).unwrap();
        let video = &cut.tracks[0];
        assert_eq!(video.entries, movie.tracks[0].entries);
        assert_eq!(video.timescale, movie.tracks[0].timescale);
        assert_eq!(video.samples.len(), range.len());
        assert_eq!(report.frames, range.len() as u64);
        assert_eq!(cut.duration * rate.num as u64, report.frames * rate.den as u64 * u64::from(cut.timescale));
        assert_eq!(video.tkhd_duration, cut.duration);
        assert!(video.edits.is_empty());
        for (i, src) in range.enumerate() {
            let s = &video.samples[i];
            assert!(s.is_sync);
            assert_eq!(s.pts, i as i64 * rate.den);
            assert_eq!(s.dts, s.pts);
            assert_eq!(i64::from(s.duration), rate.den);
            assert_eq!(cut.read_sample(bytes, 0, i).unwrap(), movie.read_sample(original.as_ref(), 0, src).unwrap());
        }
        assert_ne!(cut.read_sample(bytes, 0, 0).unwrap(), cut.read_sample(bytes, 0, video.samples.len() - 1).unwrap());
        j.options.strict_sink_budget = Some(report.bytes - 1);
        assert!(matches!(block_on(clip.export(&j, &mut |_| true)), Err(ExportError::Io(_))));
    }
}

#[test]
fn a_trim_still_requires_frame_boundaries_and_an_unchanged_layer_and_source() {
    let pool = MediaPool::new();
    let settings = RenderSettings::default();
    let output = proxy();
    let clip = make(&pool, &output);
    let (mut p, id, _) = import(&pool, &clip, "clip.mov");
    let rate = p.comp(id).unwrap().frame_rate;
    let start = rate.tick_of(3);
    let end = rate.tick_of(7);
    for span in [(start + Tick(1), end), (start, end - Tick(1)), (start, start)] {
        p.comp_mut(id).unwrap().work_area = span;
        let mut j = job(&p, id, &pool, &settings, &output, "cut.mov");
        j.sink = Some(&|_, _| {});
        let report = block_on(clip.export(&j, &mut |_| true)).unwrap();
        assert!(!report.timing.encoder.contains("passthrough"));
    }
    p.comp_mut(id).unwrap().work_area = (start, end);
    let mut edited = p.clone();
    edited.comp_mut(id).unwrap().layers[0].start_time = rate.tick_of(1);
    let mut changed = job(&edited, id, &pool, &settings, &output, "cut.mov");
    changed.sink = Some(&|_, _| {});
    assert!(!block_on(clip.export(&changed, &mut |_| true)).unwrap().timing.encoder.contains("passthrough"));

    let mut j = job(&p, id, &pool, &settings, &output, "cut.mov");
    j.sink = Some(&|path, _| assert!(!path.ends_with(".mov"), "published a cancelled or stale cut"));
    assert!(matches!(block_on(clip.export(&j, &mut |p| p.done < p.total)), Err(ExportError::Cancelled)));
    let error = block_on(clip.export(&j, &mut |p| {
        if p.done == p.total {
            pool.add_bytes("clip.mov", Arc::from([0u8]));
        }
        true
    }))
    .unwrap_err();
    assert!(error.to_string().contains("Source changed"), "{error}");
}

#[test]
fn straight_cuts_follow_timeline_order_even_when_the_output_has_the_original_length() {
    let pool = MediaPool::new();
    let output = proxy();
    let clip = make(&pool, &output);
    let original = clip.bytes();
    let source = craft_media::isobmff::open(original.as_ref()).unwrap();
    let (mut p, id, item) = import(&pool, &clip, "source.mov");
    let c = p.comp(id).unwrap().clone();
    let at = |i| c.frame_rate.tick_of(i);
    let mut cut = |name, start, end, offset| {
        let mut layer = build::layer(&mut p, &c, name, LayerSource::Footage { item }, (c.width, c.height), None);
        layer.in_point = at(start);
        layer.out_point = at(end);
        layer.start_time = at(offset);
        layer
    };
    // Stack order deliberately differs from presentation order. Use the same
    // bright section twice with the dark opening inserted in between.
    let layers = vec![cut("End", 8, 12, 3), cut("Start", 0, 4, -5), cut("Middle", 4, 8, 4)];
    p.comp_mut(id).unwrap().layers = layers.into();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cuts.mov");
    let run = |p: &Project| {
        let settings = RenderSettings::default();
        let j = job(p, id, &pool, &settings, &output, path.to_str().unwrap());
        block_on(clip.export(&j, &mut |_| true)).unwrap().timing.encoder
    };
    assert!(run(&p).contains("remuxed original samples"));
    let bytes = std::fs::read(&path).unwrap();
    let movie = craft_media::isobmff::open(bytes.as_slice()).unwrap();
    assert_eq!(movie.tracks[0].samples.len(), source.tracks[0].samples.len());
    for (i, src) in (5..9).chain(0..4).chain(5..9).enumerate() {
        assert_eq!(movie.read_sample(bytes.as_slice(), 0, i).unwrap(), source.read_sample(original.as_ref(), 0, src).unwrap());
    }

    // A gap, overlap, fractional shift, source overrun or edit on a later
    // layer must not pass on the strength of the first layer's identity.
    for start in [3, 5] {
        let mut edited = p.clone();
        edited.comp_mut(id).unwrap().layers[2].in_point = at(start);
        assert!(!run(&edited).contains("passthrough"));
    }
    for offset in [Tick(1), at(-6)] {
        let mut edited = p.clone();
        edited.comp_mut(id).unwrap().layers[2].start_time = offset;
        assert!(!run(&edited).contains("passthrough"));
    }
    let mut edited = p.clone();
    edited.comp_mut(id).unwrap().layers[2].props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(50.0);
    assert!(!run(&edited).contains("passthrough"));

    for layer in &mut p.comp_mut(id).unwrap().layers {
        layer.start_time = Tick::ZERO;
    }
    assert!(run(&p).contains("original MOV bytes"));
    assert_eq!(std::fs::read(path).unwrap(), original.as_ref());
}

fn split_imports(pool: &MediaPool, clip: &ProResIntermediate) -> (Project, ItemId, ItemId) {
    let (mut p, id, _) = import(pool, clip, "first.mov");
    // The second import deliberately owns a separate allocation.
    let (f, _) = pool.probe_and_add_bytes("second.mov", clip.bytes().to_vec().into(), false).unwrap();
    let item = p.add_item("Second", Label::Aqua, None, ItemKind::Footage(f));
    let c = p.comp(id).unwrap().clone();
    let mut tail = build::layer(&mut p, &c, "Second", LayerSource::Footage { item }, (c.width, c.height), None);
    tail.in_point = c.frame_rate.tick_of(5);
    let layers = &mut p.comp_mut(id).unwrap().layers;
    layers[0].out_point = tail.in_point;
    layers.push(tail);
    (p, id, item)
}

#[test]
fn prores_duplicate_imports_replan_after_trim_and_slip() {
    let pool = MediaPool::new();
    let output = proxy();
    let settings = RenderSettings::default();
    let clip = make(&pool, &output);
    let original = clip.bytes();
    let source = craft_media::isobmff::open(original.as_ref()).unwrap();
    let (mut p, id, _) = split_imports(&pool, &clip);
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("cuts.mov");
    let run = |p: &Project| {
        let j = job(p, id, &pool, &settings, &output, dest.to_str().unwrap());
        block_on(clip.export(&j, &mut |_| true)).unwrap().timing.encoder
    };
    assert!(run(&p).contains("original MOV bytes"));
    assert_eq!(std::fs::read(&dest).unwrap(), original.as_ref());

    let rate = p.comp(id).unwrap().frame_rate;
    p.comp_mut(id).unwrap().work_area = (rate.tick_of(3), rate.tick_of(8));
    // Same output length and same handles. Slipping the second import
    // moves its first picture from the bright section to the dark one.
    for (offset, expected) in [(0, [3, 4, 5, 6, 7]), (5, [3, 4, 0, 1, 2])] {
        p.comp_mut(id).unwrap().layers[1].start_time = rate.tick_of(offset);
        assert!(run(&p).contains("remuxed original samples"));
        let bytes = std::fs::read(&dest).unwrap();
        let movie = craft_media::isobmff::open(bytes.as_slice()).unwrap();
        assert_eq!(movie.tracks[0].samples.len(), expected.len());
        for (i, src) in expected.into_iter().enumerate() {
            assert_eq!(movie.tracks[0].samples[i].pts, i as i64 * rate.den);
            assert_eq!(movie.read_sample(bytes.as_slice(), 0, i).unwrap(), source.read_sample(original.as_ref(), 0, src).unwrap());
        }
    }
}

#[test]
fn prores_duplicate_imports_recheck_each_item_even_after_coalescing() {
    let pool = MediaPool::new();
    let output = proxy();
    let settings = RenderSettings::default();
    let clip = make(&pool, &output);
    let (p, id, second) = split_imports(&pool, &clip);
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("out.mov");
    let path = dest.to_str().unwrap();
    let copied = |p: &Project| {
        let j = job(p, id, &pool, &settings, &output, path);
        block_on(clip.export(&j, &mut |_| true)).unwrap().timing.encoder.contains("passthrough")
    };
    let mut edited = p.clone();
    let ItemKind::Footage(f) = &mut edited.item_mut(second).unwrap().kind else { panic!("expected footage") };
    // Sharing the first path cannot vouch for a different interpretation.
    f.path = "first.mov".into();
    assert!(copied(&edited));
    let ItemKind::Footage(f) = &mut edited.item_mut(second).unwrap().kind else { panic!("expected footage") };
    f.loop_count = 2;
    assert!(!copied(&edited));
    let mut edited = p.clone();
    let ItemKind::Footage(f) = &mut edited.item_mut(second).unwrap().kind else { panic!("expected footage") };
    f.pixel_aspect = 2.0;
    assert!(!copied(&edited));

    // Change only the file type minor version. Same length, decodable
    // pictures and native geometry, but no longer the sealed movie.
    let mut changed = clip.bytes().to_vec();
    assert_eq!(&changed[4..8], b"ftyp");
    changed[15] ^= 1;
    let changed: Arc<[u8]> = changed.into();
    pool.add_bytes("second.mov", changed.clone());
    assert!(!copied(&p));
    pool.add_bytes("second.mov", clip.bytes());
    assert!(copied(&p));

    std::fs::write(&dest, b"previous").unwrap();
    let j = job(&p, id, &pool, &settings, &output, path);
    let error = block_on(clip.export(&j, &mut |progress| {
        if progress.done == progress.total {
            pool.add_bytes("second.mov", changed.clone());
        }
        true
    }))
    .unwrap_err();
    assert!(error.to_string().contains("Source changed"), "{error}");
    assert_eq!(std::fs::read(dest).unwrap(), b"previous");
}

#[test]
fn replacing_registered_bytes_requires_a_fresh_native_interpretation() {
    use effectcraft_render::FootageSource;

    let pool = MediaPool::new();
    let output = proxy();
    let clip = make(&pool, &output);
    let (p, id, item) = import(&pool, &clip, "same.mov");
    let ItemKind::Footage(f) = &p.item(item).unwrap().kind else { panic!("expected footage") };
    assert!(pool.matches_movie(item, f, &clip.bytes()));

    // Same path and codec, but a different duration. The old interpretation
    // must not vouch for these new bytes even when their Arc is shared.
    let settings = RenderSettings { time_span: TimeSpan::Custom { start: Tick::ZERO, end: f.frame_rate.tick_of(3) }, ..Default::default() };
    let j = job(&p, id, &pool, &settings, &output, "short.mov");
    let short = block_on(ProResIntermediate::render(j, 1 << 20, &mut |_| true)).unwrap();
    pool.add_bytes(&f.path, short.bytes());
    assert!(!pool.matches_movie(item, f, &short.bytes()));
    let native = effectcraft_media::probe_bytes(&f.path, short.bytes()).unwrap();
    assert!(pool.matches_movie(item, &native, &short.bytes()));
    assert!(!pool.matches_movie(item, f, &clip.bytes()));
    // A byte-identical independent allocation is also a valid match.
    let copy: Arc<[u8]> = short.bytes().to_vec().into();
    assert!(pool.matches_movie(item, &native, &copy));
}

fn check_avc_display_ranges(movie: &craft_media::isobmff::Mp4File, bytes: &[u8], den: i64) {
    use craft_media::isobmff::CodecConfig;
    use craft_video::h264::decode::Decoder;
    let track = &movie.tracks[0];
    let CodecConfig::Avc(config) = &track.entries[0].codec else { panic!("expected AVC") };
    for range in [0..2, 2..6, 6..8, 8..10] {
        let mut decoder = Decoder::with_threads(1);
        decoder.configure_avcc(&config.to_bytes()).unwrap();
        let mut displayed = Vec::new();
        for i in range.clone() {
            let sample = &track.samples[i];
            assert_eq!(sample.is_sync, i == range.start);
            let packet = movie.read_sample(bytes, 0, i).unwrap();
            displayed.extend(decoder.decode(&packet, sample.pts + track.edit_offset).unwrap());
        }
        displayed.extend(decoder.flush());
        assert!(decoder.take_error().is_none());
        assert!(displayed.iter().map(|p| p.pts).eq(range.map(|i| i as i64 * den)));
    }
}

fn check_avc_edge_display(movie: &craft_media::isobmff::Mp4File, bytes: &[u8], source: &craft_media::isobmff::Mp4File, original: &[u8], den: i64) {
    use craft_media::isobmff::CodecConfig;
    use craft_video::h264::decode::Decoder;
    let track = &movie.tracks[0];
    let CodecConfig::Avc(config) = &track.entries[0].codec else { panic!("expected AVC") };
    let mut decoder = Decoder::with_threads(1);
    decoder.configure_avcc(&config.to_bytes()).unwrap();
    let mut displayed = Vec::new();
    for (i, sample) in track.samples.iter().enumerate() {
        assert_eq!(sample.is_sync, matches!(i, 0 | 5 | 7));
        let packet = movie.read_sample(bytes, 0, i).unwrap();
        if i >= 5 {
            assert_eq!(packet, source.read_sample(original, 0, i + 2).unwrap());
        }
        displayed.extend(decoder.decode(&packet, sample.pts + track.edit_offset).unwrap());
    }
    displayed.extend(decoder.flush());
    assert!(decoder.take_error().is_none());
    assert!(displayed.iter().map(|p| p.pts).eq((0..10).map(|i| i * den)));
}

fn check_mixed_audio_video(movie: &craft_media::isobmff::Mp4File, bytes: &[u8], source: &craft_media::isobmff::Mp4File, original: &[u8]) {
    let video = &movie.tracks[0];
    assert_eq!(video.edit_offset, source.tracks[0].edit_offset);
    assert_eq!(video.samples.len(), source.tracks[0].samples.len());
    for (i, sample) in video.samples.iter().enumerate() {
        let input = &source.tracks[0].samples[i];
        assert_eq!((sample.dts, sample.pts, sample.duration), (input.dts, input.pts, input.duration));
        assert_eq!(movie.read_sample(bytes, 0, i).unwrap(), source.read_sample(original, 0, i).unwrap());
    }
}

fn check_trimmed_samples(movie: &craft_media::isobmff::Mp4File, bytes: &[u8], source: &craft_media::isobmff::Mp4File, original: &[u8]) {
    assert_eq!(movie.tracks[0].samples.len(), 10);
    for i in 3..9 {
        assert_eq!(movie.read_sample(bytes, 0, i - 1).unwrap(), source.read_sample(original, 0, i).unwrap());
    }
}

#[test]
fn avc_trim_keeps_complete_groups_and_drains_both_edges_in_display_order() {
    use craft_media::isobmff::open;
    use effectcraft_export::AvcIntermediate;
    use effectcraft_export::render_queue::H264Preset;

    let pool = MediaPool::new();
    let (p, id) = crate::support::project(None);
    let rate = p.comp(id).unwrap().frame_rate;
    let settings = RenderSettings::default();
    let output =
        OutputModule { keyframe_interval: 8, audio: AudioOutput::Off, h264_preset: H264Preset::Balanced, ..OutputModule::for_format(OutputFormat::H264) };
    let cuts = [3, 7, 9].map(|i| rate.tick_of(i));
    let source = job(&p, id, &pool, &settings, &output, "source.mp4");
    let clip = block_on(AvcIntermediate::render(source, &cuts, 1 << 20, &mut |_| true)).unwrap();
    let original = clip.bytes();
    let source = open(original.as_ref()).unwrap();
    let (p, id, _) = import_bytes(&pool, clip.bytes(), "clip.mp4");
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("edit.mp4");
    let path = dest.to_str().unwrap();
    let whole = job(&p, id, &pool, &settings, &output, path);
    let report = block_on(clip.export(&whole, &mut |_| true)).unwrap();
    assert!(report.timing.encoder.contains("12 samples copied, 0 re-encoded"));
    assert!(report.timing.encode_seconds.is_none());
    assert_eq!(std::fs::read(&dest).unwrap().as_slice(), original.as_ref());

    // A new audio track requires a new container even for an identity edit.
    let audio = OutputModule { audio: AudioOutput::On, ..output.clone() };
    let mixed = job(&p, id, &pool, &settings, &audio, path);
    let report = block_on(clip.export(&mixed, &mut |_| true)).unwrap();
    assert!(report.audio);
    assert!(report.timing.encoder.contains("12 samples copied, 0 re-encoded"));
    assert_eq!(report.timing.movie.as_ref().unwrap().choice, effectcraft_export::render_queue::EncoderChoice::IntermediateCopy);
    let mixed_bytes = std::fs::read(&dest).unwrap();
    let mixed_movie = open(mixed_bytes.as_slice()).unwrap();
    assert!(mixed_movie.tracks.iter().any(|track| track.kind == craft_media::isobmff::TrackKind::Audio));
    check_mixed_audio_video(&mixed_movie, mixed_bytes.as_slice(), &source, original.as_ref());

    let trim = RenderSettings { time_span: TimeSpan::Custom { start: rate.tick_of(1), end: rate.tick_of(11) }, ..settings.clone() };
    let edited = job(&p, id, &pool, &trim, &output, path);
    use effectcraft_export::AvcEligibility;
    let LayerSource::Footage { item } = p.comp(id).unwrap().layers[0].source else { panic!("expected footage") };
    let sources = std::collections::BTreeMap::from([(item, clip.clone())]);
    assert_eq!(AvcIntermediate::census(&edited, &sources), AvcEligibility::Eligible { copied: 6, rendered: 4 });
    assert_eq!(AvcIntermediate::census(&edited, &Default::default()), AvcEligibility::Unverified);
    let report = block_on(clip.export(&edited, &mut |_| true)).unwrap();
    assert!(report.timing.encoder.contains("6 samples copied, 4 re-encoded"));
    let bytes = std::fs::read(&dest).unwrap();
    let movie = open(bytes.as_slice()).unwrap();
    check_trimmed_samples(&movie, bytes.as_slice(), &source, original.as_ref());
    check_avc_display_ranges(&movie, bytes.as_slice(), rate.den);

    // Start one picture before an IDR. The first fragment cannot stand
    // alone, so encode [2,7) and preserve the two later groups verbatim.
    let edge = RenderSettings { time_span: TimeSpan::Custom { start: rate.tick_of(2), end: rate.tick_of(12) }, ..settings.clone() };
    let edited = job(&p, id, &pool, &edge, &output, path);
    let report = block_on(clip.export(&edited, &mut |_| true)).unwrap();
    assert!(report.timing.encoder.contains("5 samples copied, 5 re-encoded"));
    let edge_bytes = std::fs::read(&dest).unwrap();
    let edge_movie = open(edge_bytes.as_slice()).unwrap();
    check_avc_edge_display(&edge_movie, edge_bytes.as_slice(), &source, original.as_ref(), rate.den);

    let other = OutputModule { h264_preset: H264Preset::Speed, ..output.clone() };
    let changed = job(&p, id, &pool, &trim, &other, path);
    let report = block_on(clip.export(&changed, &mut |_| true)).unwrap();
    assert!(!report.timing.encoder.contains("passthrough"));

    let previous = std::fs::read(&dest).unwrap();
    // Only a clean decline hands control back to the queue's file exporter.
    let mut unexpected = |_: &effectcraft_export::Progress| -> bool { panic!("preflight must not start export") };
    assert!(block_on(AvcIntermediate::try_export_assembly(&changed, &sources, false, &mut unexpected)).is_none());
    let stop = std::sync::atomic::AtomicBool::new(true);
    for recipe in [&other, &output] {
        let mut stopped = job(&p, id, &pool, &settings, recipe, path);
        stopped.options.stop = Some(&stop);
        let result = block_on(AvcIntermediate::try_export_assembly(&stopped, &sources, false, &mut unexpected));
        assert!(matches!(result, Some(Err(ExportError::Cancelled))));
    }
    assert_eq!(std::fs::read(&dest).unwrap(), previous);

    let result = block_on(AvcIntermediate::try_export_assembly(&whole, &sources, false, &mut |progress| {
        if progress.done == progress.total {
            pool.add_bytes("clip.mp4", Arc::from([0u8]));
        }
        true
    }));
    assert!(matches!(result, Some(Err(ExportError::Io(_)))));
    assert_eq!(std::fs::read(&dest).unwrap(), previous);
    pool.add_bytes("clip.mp4", clip.bytes());

    let error = block_on(clip.export(&whole, &mut |progress| {
        if progress.done == progress.total {
            pool.add_bytes("clip.mp4", Arc::from([0u8]));
        }
        true
    }))
    .unwrap_err();
    assert!(matches!(error, ExportError::Io(_)));
    assert_eq!(std::fs::read(dest).unwrap(), previous);
}

#[test]
fn avc_overlay_redraws_only_the_touched_group_and_solo_refuses_reuse() {
    use craft_media::isobmff::{CodecConfig, open};
    use craft_video::h264::decode::Decoder;
    use effectcraft_export::AvcIntermediate;
    use effectcraft_export::render_queue::H264Preset;
    use effectcraft_project::Solid;

    let pool = MediaPool::new();
    let (p, id) = crate::support::project(None);
    let rate = p.comp(id).unwrap().frame_rate;
    let settings = RenderSettings::default();
    let output =
        OutputModule { keyframe_interval: 8, audio: AudioOutput::Off, h264_preset: H264Preset::Balanced, ..OutputModule::for_format(OutputFormat::H264) };
    let source = job(&p, id, &pool, &settings, &output, "source.mp4");
    let clip = block_on(AvcIntermediate::render(source, &[rate.tick_of(3), rate.tick_of(7)], 1 << 20, &mut |_| true)).unwrap();
    let original = clip.bytes();
    let source = open(original.as_ref()).unwrap();
    let (mut edit, id, _) = import_bytes(&pool, clip.bytes(), "clip.mp4");
    let scene = edit.comp(id).unwrap().clone();
    let size = (scene.width, scene.height);
    let white = Solid { color: [1.0; 3], width: size.0, height: size.1, pixel_aspect: 1.0 };
    let item = edit.add_item("White", Label::Red, None, ItemKind::Solid(white));
    let mut overlay = build::layer(&mut edit, &scene, "Flash", LayerSource::Solid { item }, size, None);
    overlay.in_point = rate.tick_of(3) + Tick(1);
    overlay.out_point = rate.tick_of(6);
    edit.comp_mut(id).unwrap().layers.insert(0, overlay);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("flash.mp4");
    let run = |project: &Project| {
        let target = job(project, id, &pool, &settings, &output, path.to_str().unwrap());
        block_on(clip.export(&target, &mut |_| true)).unwrap()
    };
    let report = run(&edit);
    assert!(report.timing.encoder.contains("8 samples copied, 4 re-encoded"));
    let bytes = std::fs::read(&path).unwrap();
    let movie = open(bytes.as_slice()).unwrap();
    let track = &movie.tracks[0];
    let CodecConfig::Avc(config) = &track.entries[0].codec else { panic!("expected AVC") };
    let mut decoder = Decoder::with_threads(1);
    decoder.configure_avcc(&config.to_bytes()).unwrap();
    let mut displayed = Vec::new();
    for (i, sample) in track.samples.iter().enumerate() {
        let packet = movie.read_sample(bytes.as_slice(), 0, i).unwrap();
        if !(3..7).contains(&i) {
            assert_eq!(packet, source.read_sample(original.as_ref(), 0, i).unwrap());
        }
        displayed.extend(decoder.decode(&packet, sample.pts + track.edit_offset).unwrap());
    }
    displayed.extend(decoder.flush());
    assert!(decoder.take_error().is_none());
    assert_eq!(displayed.len(), 12);
    for (i, frame) in displayed.iter().enumerate() {
        assert_eq!(frame.pts, i as i64 * rate.den);
        assert_eq!(frame.y[0] > 180, (4..6).contains(&i));
    }

    // Solo affects the backing clip even outside the overlay interval.
    edit.comp_mut(id).unwrap().layers[0].switches.solo = true;
    assert!(!run(&edit).timing.encoder.contains("passthrough"));
}

#[test]
fn avc_assembly_uses_the_right_source_even_when_adjacent_sample_numbers_match() {
    use std::collections::BTreeMap;

    use craft_media::isobmff::open;
    use effectcraft_export::AvcIntermediate;
    use effectcraft_export::render_queue::H264Preset;

    let pool = MediaPool::new();
    let settings = RenderSettings::default();
    let output =
        OutputModule { keyframe_interval: 8, audio: AudioOutput::Off, h264_preset: H264Preset::Balanced, ..OutputModule::for_format(OutputFormat::H264) };
    let rate = FrameRate::new(10, 1);
    let mut edit = Project::default();
    let mut sources = BTreeMap::new();
    let mut capture = |name: &str, background: [f32; 3], length: i64, cuts: &[i64]| {
        let (mut p, id) = crate::support::project(None);
        let comp = p.comp_mut(id).unwrap();
        comp.background = background;
        comp.duration = rate.tick_of(length);
        comp.work_area = (Tick::ZERO, comp.duration);
        let cuts = cuts.iter().map(|&i| rate.tick_of(i)).collect::<Vec<_>>();
        let source = job(&p, id, &pool, &settings, &output, name);
        let clip = block_on(AvcIntermediate::render(source, &cuts, 1 << 20, &mut |_| true)).unwrap();
        let (footage, _) = pool.probe_and_add_bytes(name, clip.bytes(), false).unwrap();
        let item = edit.add_item(name, Label::Aqua, None, ItemKind::Footage(footage));
        sources.insert(item, clip);
        item
    };
    let a = capture("a.mp4", [0.1, 0.8, 0.3], 12, &[3, 6, 9]);
    let b = capture("b.mp4", [0.2, 0.1, 0.9], 6, &[]);
    let ItemKind::Footage(f) = &edit.item(a).unwrap().kind else { panic!("expected footage") };
    let mut comp = Comp::new(f.width, f.height, rate, rate.tick_of(15));
    // Stack order differs from display order. B[0..6] and A[6..12] must
    // never coalesce even though the source sample numbers are contiguous.
    for (item, name, start, end, from) in [(a, "tail", 9, 15, 6), (b, "middle", 3, 9, 0), (a, "head", 0, 3, 0)] {
        let mut layer = build::layer(&mut edit, &comp, name, LayerSource::Footage { item }, (comp.width, comp.height), None);
        layer.start_time = rate.tick_of(start - from);
        layer.in_point = rate.tick_of(start);
        layer.out_point = rate.tick_of(end);
        comp.layers.push(layer);
    }
    let id = edit.add_item("Assembly", Label::Sandstone, None, ItemKind::Comp(comp.into()));
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("assembly.mp4");
    let target = job(&edit, id, &pool, &settings, &output, path.to_str().unwrap());
    let report = block_on(AvcIntermediate::export_assembly(&target, &sources, &mut |_| true)).unwrap();
    assert!(report.timing.encoder.contains("15 samples copied, 0 re-encoded"));
    let bytes = std::fs::read(&path).unwrap();
    let output_movie = open(bytes.as_slice()).unwrap();
    let mut dst = 0;
    for (item, range) in [(a, 0..3), (b, 0..6), (a, 6..12)] {
        let input = sources[&item].bytes();
        let movie = open(input.as_ref()).unwrap();
        for src in range {
            assert_eq!(output_movie.read_sample(bytes.as_slice(), 0, dst).unwrap(), movie.read_sample(input.as_ref(), 0, src).unwrap());
            dst += 1;
        }
    }
    // Either registration can stand alone. An unregistered shot remains
    // ordinary footage even when it precedes the first registered layer.
    for (item, receipt) in [(a, "9 samples copied, 6 re-encoded"), (b, "6 samples copied, 9 re-encoded")] {
        let partial = BTreeMap::from([(item, sources[&item].clone())]);
        let report = block_on(AvcIntermediate::export_assembly(&target, &partial, &mut |_| true)).unwrap();
        assert!(report.timing.encoder.contains(receipt));
        let partial_bytes = std::fs::read(&path).unwrap();
        let result = open(partial_bytes.as_slice()).unwrap();
        assert_eq!(result.tracks[0].samples.len(), dst);
        for i in (0..dst).filter(|i| (3..9).contains(i) == (item == b)) {
            assert_eq!(result.read_sample(partial_bytes.as_slice(), 0, i).unwrap(), output_movie.read_sample(bytes.as_slice(), 0, i).unwrap());
        }
    }
    // The fresh insert is one picture longer than the key interval.
    // Retain both complete flanks without forcing a one-picture interior GOP.
    let mut insert = Comp::new(crate::support::W, crate::support::H, rate, rate.tick_of(21));
    for (item, start, end) in [(b, 0, 6), (a, 6, 15), (b, 15, 21)] {
        let mut layer = build::layer(&mut edit, &insert, "shot", LayerSource::Footage { item }, (insert.width, insert.height), None);
        layer.start_time = rate.tick_of(start);
        layer.in_point = rate.tick_of(start);
        layer.out_point = rate.tick_of(end);
        insert.layers.push(layer);
    }
    let insert_id = edit.add_item("Insert", Label::Sandstone, None, ItemKind::Comp(insert.into()));
    let partial = BTreeMap::from([(b, sources[&b].clone())]);
    let insert_job = job(&edit, insert_id, &pool, &settings, &output, path.to_str().unwrap());
    let report = block_on(AvcIntermediate::export_assembly(&insert_job, &partial, &mut |_| true)).unwrap();
    assert!(report.timing.encoder.contains("12 samples copied, 9 re-encoded"), "{}", report.timing.encoder);
    let assembled = std::fs::read(&path).unwrap();
    let result = open(assembled.as_slice()).unwrap();
    let input = sources[&b].bytes();
    let original = open(input.as_ref()).unwrap();
    assert_eq!(result.tracks[0].samples.len(), 21);
    for (src, dst) in (0..6).chain(0..6).zip((0..6).chain(15..21)) {
        assert_eq!(result.read_sample(assembled.as_slice(), 0, dst).unwrap(), original.read_sample(input.as_ref(), 0, src).unwrap());
    }

    // Preserve both the duration and the number of complete groups while
    // swapping the two halves. Copying the original file would undo the edit.
    let original = sources[&a].bytes();
    let source = open(original.as_ref()).unwrap();
    let mut swapped = Comp::new(crate::support::W, crate::support::H, rate, rate.tick_of(12));
    for (start, from) in [(0, 6), (6, 0)] {
        let mut layer = build::layer(&mut edit, &swapped, "half", LayerSource::Footage { item: a }, (swapped.width, swapped.height), None);
        layer.start_time = rate.tick_of(start - from);
        layer.in_point = rate.tick_of(start);
        layer.out_point = rate.tick_of(start + 6);
        swapped.layers.push(layer);
    }
    let swapped_id = edit.add_item("Swap", Label::Sandstone, None, ItemKind::Comp(swapped.into()));
    let swap = job(&edit, swapped_id, &pool, &settings, &output, path.to_str().unwrap());
    let report = block_on(sources[&a].export(&swap, &mut |_| true)).unwrap();
    assert!(report.timing.encoder.contains("12 samples copied, 0 re-encoded"));
    assert_eq!(report.timing.movie.as_ref().unwrap().choice, effectcraft_export::render_queue::EncoderChoice::IntermediateCopy);
    let swapped_bytes = std::fs::read(&path).unwrap();
    let result = open(swapped_bytes.as_slice()).unwrap();
    for i in 0..12 {
        assert_eq!(result.read_sample(swapped_bytes.as_slice(), 0, i).unwrap(), source.read_sample(original.as_ref(), 0, (i + 6) % 12).unwrap());
    }

    // Same recipe, dimensions and sample clock cannot vouch for another file.
    let wrong = sources[&a].clone();
    sources.insert(b, wrong);
    let target = job(&edit, id, &pool, &settings, &output, path.to_str().unwrap());
    let report = block_on(AvcIntermediate::export_assembly(&target, &sources, &mut |_| true)).unwrap();
    assert!(!report.timing.encoder.contains("passthrough"));
}

#[test]
fn avc_bridge_restarts_after_a_full_interval_and_refuses_changed_pictures() {
    use craft_media::isobmff::{CodecConfig, open};
    use craft_video::h264::decode::Decoder;
    use effectcraft_export::render_queue::H264Preset;
    use effectcraft_export::{AvcEligibility, AvcIntermediate};

    let pool = MediaPool::new();
    let (p, id) = crate::support::project(None);
    let rate = p.comp(id).unwrap().frame_rate;
    let settings = RenderSettings::default();
    let output =
        OutputModule { keyframe_interval: 4, audio: AudioOutput::Off, h264_preset: H264Preset::Balanced, ..OutputModule::for_format(OutputFormat::H264) };
    let source = job(&p, id, &pool, &settings, &output, "source.mp4");
    let clip = block_on(AvcIntermediate::render(source, &[rate.tick_of(4), rate.tick_of(8)], 1 << 20, &mut |_| true)).unwrap();
    let original = clip.bytes();
    let (p, id, item) = import_bytes(&pool, original.clone(), "bridge.mp4");
    let sources = std::collections::BTreeMap::from([(item, clip)]);
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("edit.mp4");
    let path = dest.to_str().unwrap();
    let trim = RenderSettings { time_span: TimeSpan::Custom { start: rate.tick_of(3), end: rate.tick_of(12) }, ..settings };
    let target = job(&p, id, &pool, &trim, &output, path);
    assert_eq!(AvcIntermediate::census(&target, &sources), AvcEligibility::Bridge { copied: 4, rendered: 5 });
    // A partial group has no donor. With one complete group after the
    // singleton the bridge must sacrifice it, leaving nothing to copy.
    for (end, expected) in [(6, AvcEligibility::NoWholeGroup), (8, AvcEligibility::NoLegalJoin)] {
        let short = RenderSettings { time_span: TimeSpan::Custom { start: rate.tick_of(3), end: rate.tick_of(end) }, ..trim.clone() };
        assert_eq!(AvcIntermediate::census(&job(&p, id, &pool, &short, &output, path), &sources), expected);
    }
    let png = OutputModule::for_format(OutputFormat::PngSequence);
    assert_eq!(AvcIntermediate::census(&job(&p, id, &pool, &trim, &png, path), &sources), AvcEligibility::Unverified);
    assert!(!dest.exists());
    let report = block_on(AvcIntermediate::export_bridged(&target, &sources, &mut |_| true)).unwrap();
    assert!(report.timing.encoder.contains("4 samples copied, 5 re-encoded"));
    let bytes = std::fs::read(&dest).unwrap();
    let movie = open(bytes.as_slice()).unwrap();
    let source = open(original.as_ref()).unwrap();
    let track = &movie.tracks[0];
    let CodecConfig::Avc(config) = &track.entries[0].codec else { panic!("expected AVC") };
    let mut decoder = Decoder::with_threads(1);
    decoder.configure_avcc(&config.to_bytes()).unwrap();
    let mut displayed = Vec::new();
    for (i, sample) in track.samples.iter().enumerate() {
        let packet = movie.read_sample(bytes.as_slice(), 0, i).unwrap();
        if i >= 5 {
            assert_eq!(packet, source.read_sample(original.as_ref(), 0, i + 3).unwrap());
        }
        displayed.extend(decoder.decode(&packet, sample.pts + track.edit_offset).unwrap());
    }
    displayed.extend(decoder.flush());
    assert!(decoder.take_error().is_none());
    assert!(displayed.iter().map(|p| p.pts).eq((0..9).map(|i| i * rate.den)));

    let mut colour = p.clone();
    colour.settings.output_space = Some(ColorSpace::Rec709);
    let mut opacity = p.clone();
    opacity.comp_mut(id).unwrap().layers[0].props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(99.0);
    for changed in [&colour, &opacity] {
        let target = job(changed, id, &pool, &trim, &output, path);
        assert_eq!(AvcIntermediate::census(&target, &sources), AvcEligibility::Unverified);
        let report = block_on(AvcIntermediate::export_bridged(&target, &sources, &mut |_| true)).unwrap();
        assert!(!report.timing.encoder.contains("passthrough"));
    }
    pool.add_bytes("bridge.mp4", Arc::from([0u8]));
    assert_eq!(AvcIntermediate::census(&target, &sources), AvcEligibility::Unverified);
}

#[cfg(feature = "sealed-track")]
#[test]
fn sealed_track_keeps_all_video_across_a_gain_edit_but_refuses_picture_changes() {
    use craft_media::isobmff::open;
    use effectcraft_export::render_queue::H264Preset;
    use effectcraft_export::{SealedAvcTrack, TrackMismatch};

    let dir = tempfile::tempdir().unwrap();
    let wav = dir.path().join("sound.wav");
    crate::support::write_tone(&wav, 2.0);
    let (mut p, id) = crate::support::project(Some(&wav));
    let pool = MediaPool::new();
    let settings = RenderSettings::default();
    let output = OutputModule { audio: AudioOutput::On, h264_preset: H264Preset::Balanced, ..OutputModule::for_format(OutputFormat::H264) };
    let render = |p: &Project| block_on(SealedAvcTrack::render(job(p, id, &pool, &settings, &output, "seed.mp4"), 1 << 20, &mut |_| true)).unwrap();
    let seed = render(&p);
    p.comp_mut(id).unwrap().layers[1].props.prop_mut("audio/levels").unwrap().value = Value::Vec2([-12.0, -12.0]);
    let revision = render(&p);
    seed.compare_video(&revision).unwrap();
    let a = open(seed.bytes()).unwrap();
    let b = open(revision.bytes()).unwrap();
    assert_eq!(a.tracks[0].samples.len() as u64, seed.report().frames);
    assert_eq!(b.tracks[0].samples.len(), a.tracks[0].samples.len());
    for i in 0..a.tracks[0].samples.len() {
        assert_eq!(a.read_sample(seed.bytes(), 0, i).unwrap(), b.read_sample(revision.bytes(), 0, i).unwrap());
    }
    assert!((0..a.tracks[1].samples.len()).any(|i| a.read_sample(seed.bytes(), 1, i).unwrap() != b.read_sample(revision.bytes(), 1, i).unwrap()));

    // Same layer IDs, range and number of pictures, different referenced solid.
    let LayerSource::Solid { item } = p.comp(id).unwrap().layers[0].source else { panic!() };
    let ItemKind::Solid(solid) = &mut p.items.get_mut(&item).unwrap().kind else { panic!() };
    solid.color = [0.0, 1.0, 0.0];
    assert_eq!(seed.compare_video(&render(&p)), Err(TrackMismatch::Picture));

    // A solo soundtrack can hide the solid. It must never be stripped as independent.
    p.comp_mut(id).unwrap().layers[1].switches.solo = true;
    let solo = job(&p, id, &pool, &settings, &output, "seed.mp4");
    assert!(matches!(block_on(SealedAvcTrack::render(solo, 1 << 20, &mut |_| true)), Err(ExportError::Unsupported(_))));
}

#[cfg(feature = "sealed-track")]
#[test]
fn sealed_track_requires_commit_and_records_actual_provider_fallback() {
    use effectcraft_export::render_queue::{EncoderChoice, H264Preset};
    use effectcraft_export::{HardwareJob, HardwareRefusal, HardwareRequest, HardwareVideo, SealedAvcTrack, TrackMismatch};
    use std::sync::atomic::{AtomicBool, Ordering};

    struct Refuse {
        opened: AtomicBool,
        required: bool,
    }
    impl HardwareVideo for Refuse {
        fn requires_hardware_api(&self) -> bool {
            self.required
        }

        fn open<'a>(&'a self, _: &HardwareRequest, _: Option<&'a AtomicBool>) -> Result<Box<dyn HardwareJob + 'a>, HardwareRefusal> {
            self.opened.store(true, Ordering::Relaxed);
            Err(HardwareRefusal::Declined("unavailable".into()))
        }
    }

    let pool = MediaPool::new();
    let (p, id) = crate::support::project(None);
    let settings = RenderSettings::default();
    let output = OutputModule { audio: AudioOutput::Off, h264_preset: H264Preset::Balanced, ..OutputModule::for_format(OutputFormat::H264) };
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("previous.mp4");
    std::fs::write(&dest, b"previous").unwrap();
    let make = || job(&p, id, &pool, &settings, &output, dest.to_str().unwrap());
    assert!(block_on(SealedAvcTrack::render(make(), 1, &mut |_| true)).is_err());
    let cancelled = block_on(SealedAvcTrack::render(make(), 1 << 20, &mut |progress| progress.done < progress.total));
    assert!(matches!(cancelled, Err(ExportError::Cancelled)));

    let seed = block_on(SealedAvcTrack::render(make(), 1 << 20, &mut |_| true)).unwrap();
    let provider = Refuse { opened: AtomicBool::new(false), required: false };
    let mut request = make();
    request.options.hardware = Some(&provider);
    request.sink = Some(&|_, _| {});
    effectcraft_export::export(&request, &mut |_| true).unwrap();
    assert!(!provider.opened.load(Ordering::Relaxed));
    request.sink = None;
    let fallback = block_on(SealedAvcTrack::render(request, 1 << 20, &mut |_| true)).unwrap();
    assert!(provider.opened.load(Ordering::Relaxed));
    assert_eq!(fallback.report().timing.movie.as_ref().unwrap().choice, EncoderChoice::OpenDeclined);
    assert_eq!(seed.compare_video(&fallback), Err(TrackMismatch::Provider));
    let required = Refuse { opened: AtomicBool::new(false), required: true };
    let mut forced = make();
    forced.options.hardware = Some(&required);
    assert!(matches!(block_on(SealedAvcTrack::render(forced, 1 << 20, &mut |_| true)), Err(ExportError::Encode(_))));
    assert_eq!(std::fs::read(dest).unwrap(), b"previous");
}

#[cfg(feature = "sealed-track")]
#[test]
fn abandoned_sealed_track_never_publishes_and_allows_a_fresh_capture() {
    use std::sync::atomic::{AtomicBool, Ordering};

    use effectcraft_export::{Progress, SealedAvcTrack};

    let pool = MediaPool::new();
    let (p, id) = crate::support::project(None);
    let settings = RenderSettings::default();
    let output = OutputModule { audio: AudioOutput::Off, h264_preset: H264Preset::Balanced, ..OutputModule::for_format(OutputFormat::H264) };
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("previous.mp4");
    std::fs::write(&dest, b"previous").unwrap();
    let make = || job(&p, id, &pool, &settings, &output, dest.to_str().unwrap());
    let check_private = || {
        assert_eq!(std::fs::read(&dest).unwrap(), b"previous");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    };

    let stop = AtomicBool::new(true);
    let mut pending = make();
    pending.options.stop = Some(&stop);
    let early = block_on(SealedAvcTrack::render(pending, 1 << 20, &mut |_| panic!("abandoned before admission")));
    assert!(matches!(early, Err(ExportError::Cancelled)));
    check_private();

    // Revoke the host grant at final progress without vetoing the callback.
    stop.store(false, Ordering::Relaxed);
    let mut running = make();
    running.options.stop = Some(&stop);
    let late = block_on(SealedAvcTrack::render(running, 1 << 20, &mut |progress: &Progress| {
        if progress.done == progress.total {
            stop.store(true, Ordering::Relaxed);
        }
        true
    }));
    assert!(stop.load(Ordering::Relaxed));
    assert!(matches!(late, Err(ExportError::Cancelled)));
    check_private();

    let fresh = block_on(SealedAvcTrack::render(make(), 1 << 20, &mut |_| true)).unwrap();
    assert!(!fresh.bytes().is_empty());
    check_private();
}
