//! Deterministic, single-input mutations. Seed an actual disk entry and
//! exercise the cut planner, including its live file check. A refusal is
//! required for unkeyable inputs and is a test failure for keyed controls.

use std::collections::HashSet;
use std::time::SystemTime;

use effectcraft_project::render_queue::{AlphaMode, Channels, CodecProfile, CurrentOrOff, ProxyUse, RenderQuality, RenderSettings};
use effectcraft_project::{BitDepth, ColorSpace, Expression, GroupKind, ItemId, ItemKind, Keyframe, LayerSource, Project, Solid, Value, build};
use effectcraft_render::NoFootage;
use effectcraft_render::reads::{FileStamp, ReadFile};
use effectcraft_time::FrameRate;

use super::{
    Comp, Cx, DiskCache, EncodedPacket, EncodedUnit, Job, JobRenderer, OutputFormat, OutputModule, Piece, RateControlMode, ReadFiles, Stream, StreamPlan,
};
use crate::JobOptions;

#[derive(Clone)]
pub(crate) struct Case {
    pub(crate) project: Project,
    pub(crate) id: ItemId,
    pub(crate) settings: RenderSettings,
    pub(crate) output: OutputModule,
    solid: ItemId,
    encoder: String,
    build_delta: u128,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Change {
    Graph,
    Unkeyable,
    Render,
    Output,
    // These two belong to persisted packets, outside the stable lifetime
    // of a single in-process intermediate or a private queue stage.
    Implementation,
}

impl Case {
    pub(crate) fn new() -> Self {
        let mut project = Project::default();
        let rate = FrameRate::FPS_25;
        let mut comp = Comp::new(96, 64, rate, rate.tick_of(3));
        let asset = Solid { width: 48, height: 32, pixel_aspect: 1.0, color: [0.2, 0.3, 0.4] };
        let solid = project.add_item("Panel", Default::default(), None, ItemKind::Solid(asset));
        let mut panel = build::layer(&mut project, &comp, "Panel", LayerSource::Solid { item: solid }, (48, 32), None);
        let noise = effectcraft_effects::instantiate(
            effectcraft_effects::find("ec.noise.fractal").unwrap(),
            &mut build::Ids(&mut project.next_id),
            "Noise",
            [48.0, 32.0],
        );
        panel.props.sub_mut("effects").unwrap().children.push(noise.into());
        panel.out_point = rate.tick_of(2);
        let mut title = build::layer(&mut project, &comp, "Title", LayerSource::Text, (96, 64), None);
        let Value::Text(doc) = &mut title.props.prop_mut("text/sourceText").unwrap().value else { panic!() };
        doc.text = "Panel".into();
        comp.layers.push(panel);
        comp.layers.push(title);
        let id = project.add_item("Shot", Default::default(), None, ItemKind::Comp(comp.into()));
        let mut output = OutputModule::for_format(OutputFormat::Av1);
        output.codec.rate_control = RateControlMode::Quality;
        output.keyframe_interval = 4;
        Self { project, id, settings: RenderSettings::default(), output, solid, encoder: "AV1".into(), build_delta: 0 }
    }

    pub(crate) fn job(&self) -> Job<'_> {
        Job {
            project: &self.project,
            footage: &NoFootage,
            expr: None,
            accel: None,
            comp: self.id,
            settings: &self.settings,
            output: &self.output,
            path: "shot.mp4",
            sink: None,
            nested_switches: true,
            options: JobOptions { strict_footage: true, ..Default::default() },
        }
    }

    fn comp(&mut self) -> &mut Comp {
        self.project.comp_mut(self.id).unwrap()
    }

    // Each mutation starts from the original snapshot. Never let a
    // previous miss mask the next field, even within one category.
    pub(crate) fn mutations(&self, mut visit: impl FnMut(Change, &str, u8, &Self)) {
        use Change::*;
        let mut edit = |kind, label, n, apply: fn(&mut Self, u8)| {
            let mut case = self.clone();
            apply(&mut case, n);
            visit(kind, label, n, &case);
        };
        for n in 1..=16 {
            edit(Graph, "position", n, |c, n| {
                c.comp().layers[0].props.prop_mut("transform/position").unwrap().value = Value::Vec3([f64::from(n), 32.0, 0.0]);
            });
            edit(Graph, "opacity", n, |c, n| c.comp().layers[0].props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(f64::from(n)));
            edit(Graph, "second sample", n, |c, n| {
                let rate = FrameRate::FPS_25;
                c.comp().layers[0].props.prop_mut("transform/opacity").unwrap().keys =
                    vec![Keyframe::new(rate.tick_of(0), Value::Scalar(100.0)), Keyframe::new(rate.tick_of(1), Value::Scalar(f64::from(n)))];
            });
            edit(Graph, "source", n, |c, n| {
                let ItemKind::Solid(s) = &mut c.project.item_mut(c.solid).unwrap().kind else { panic!() };
                s.color[1] = f32::from(n) / 100.0;
            });
            edit(Graph, "seed", n, |c, n| {
                c.comp().layers[0].props.prop_mut("effects/#1/evolutionOptions/seed").unwrap().value = Value::Scalar(f64::from(n));
            });
            edit(Graph, "font", n, |c, n| {
                let Value::Text(doc) = &mut c.comp().layers[1].props.prop_mut("text/sourceText").unwrap().value else { panic!() };
                doc.font = format!("Identity Test Face {n}");
            });
            edit(Graph, "background", n, |c, n| c.comp().background[0] = f32::from(n) / 32.0);
            edit(Unkeyable, "expression", n, |c, n| {
                let prop = c.comp().layers[0].props.prop_mut("transform/opacity").unwrap();
                prop.expr = Some(Expression { enabled: true, text: format!("seedRandom({n}, true); random(100)") });
            });
            edit(Unkeyable, "external effect version", n, |c, n| {
                c.comp().layers[0].props.group_mut("effects/#1").unwrap().kind = GroupKind::Effect { effect: format!("external.noise.v{n}") };
            });
            edit(Render, "resolution", n, |c, n| c.settings.resolution = f64::from(n) / 20.0);
            edit(Render, "fps", n, |c, n| c.settings.frame_rate = Some(FrameRate::new((30 + n).into(), 1)));
            edit(Output, "crop", n, |c, n| {
                c.output.crop.enabled = true;
                c.output.crop.left = n.into();
            });
            edit(Output, "resize", n, |c, n| {
                c.output.resize.enabled = true;
                c.output.resize.width = 48 + u32::from(n);
                c.output.resize.height = 32;
            });
            edit(Output, "quality", n, |c, n| c.output.codec.quality = n);
            edit(Output, "bitrate", n, |c, n| c.output.bitrate_kbps = 1000 * u32::from(n) + 1);
            edit(Output, "key interval", n, |c, n| c.output.keyframe_interval = 4 + u32::from(n));
            edit(Implementation, "encoder description", n, |c, n| c.encoder = format!("AV1 revision {n}"));
            // Model a changed built-in implementation at the production
            // build boundary without replacing the running executable.
            edit(Implementation, "effect build", n, |c, n| c.build_delta = u128::from(n));
        }
        edit(Graph, "layer order", 0, |c, _| c.comp().layers.swap(0, 1));
        edit(Graph, "depth", 0, |c, _| c.project.settings.bit_depth = BitDepth::Bpc32);
        edit(Graph, "working space", 0, |c, _| c.project.settings.working_space = Some(ColorSpace::Rec709));
        edit(Graph, "output space", 0, |c, _| c.project.settings.output_space = Some(ColorSpace::Rec709));
        edit(Graph, "working gamma", 0, |c, _| c.project.settings.working_gamma = 2.4);
        edit(Graph, "linear blending", 0, |c, _| c.project.settings.blend_linear = true);
        edit(Render, "proxy selection", 0, |c, _| c.settings.proxy_use = ProxyUse::UseAll);
        edit(Render, "guide layers", 0, |c, _| c.settings.guide_layers = CurrentOrOff::Current);
        edit(Render, "draft", 0, |c, _| c.settings.quality = RenderQuality::Draft);
        edit(Render, "motion blur", 0, |c, _| c.settings.motion_blur = false);
        edit(Output, "alpha only", 0, |c, _| c.output.channels = Channels::Alpha);
        edit(Output, "alpha interpretation", 0, |c, _| c.output.alpha_mode = AlphaMode::Premultiplied);
        edit(Output, "profile", 0, |c, _| c.output.codec.profile = CodecProfile::Main10);
        edit(Output, "level", 0, |c, _| c.output.codec.level = Some(41));
        edit(Output, "encoder", 0, |c, _| c.output.format = OutputFormat::Hevc);
    }

    fn probe(&self, cache: &DiskCache) -> (Option<u128>, bool) {
        let mut job = self.job();
        job.options.kept = Some(cache);
        let mut cx = Cx::new(&job);
        cx.kept.get_mut().unwrap().build ^= self.build_delta;
        let plan = StreamPlan::mp4(&self.output, self.output.keyframe_interval, 3);
        let mut stream = Stream::new(&cx, cx.comp().unwrap(), plan, || self.encoder.clone()).unwrap();
        // Exercise real short-group capture and lookup without changing a
        // process-wide opt-in while other tests may be running.
        stream.anchors = Some(super::anchors::Anchors::for_test(vec![0, 2, 3]));
        let keys = stream.frame_keys(JobRenderer::Cpu);
        let key = stream.piece_key(0..2, &keys, JobRenderer::Cpu);
        let hit = stream.pieces().iter().any(|p| matches!(p, Piece::Kept { .. }));
        (key, hit)
    }
}

#[test]
fn identity_fuzz_repackaged_builtins_cannot_inherit_the_previous_build() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("image");
    std::fs::write(&path, b"effect-1").unwrap();
    let original = std::fs::metadata(&path).unwrap();
    let before = super::build_at(&path).unwrap();
    // Keep the original file alive so the filesystem cannot recycle its
    // identity even if both writes occur in a single timestamp tick.
    std::fs::rename(&path, dir.path().join("old-image")).unwrap();
    assert!(super::build_at(&path).is_none());
    std::fs::write(&path, b"effect-2").unwrap();
    std::fs::File::options().write(true).open(&path).unwrap().set_modified(original.modified().unwrap()).unwrap();
    let replacement = std::fs::metadata(&path).unwrap();
    assert_eq!(original.len(), replacement.len());
    assert_eq!(original.modified().unwrap(), replacement.modified().unwrap());
    let after = super::build_at(&path).unwrap();
    assert_ne!(before, after);
    assert_eq!(Some(after), super::build_at(&path));
}

#[test]
fn identity_fuzz_anchored_packets_reject_every_mutation_and_replaced_source() {
    let dir = tempfile::tempdir().unwrap();
    let cache = DiskCache::open(dir.path().join("cache"), 1 << 28).unwrap();
    let base = Case::new();
    let (Some(key), false) = base.probe(&cache) else { panic!("expected a cold key") };
    let source = dir.path().join("asset");
    std::fs::write(&source, b"original").unwrap();
    let meta = std::fs::metadata(&source).unwrap();
    let mut reads = ReadFiles::default();
    reads.add(ReadFile::from_open_file(source.to_str().unwrap(), &meta, Some(b"original")));
    let unit = EncodedUnit {
        packets: (0..2).map(|i| EncodedPacket { data: vec![i], key: i == 0, offset: 0, after: u32::from(i) + 1 }).collect(),
    };
    let mut weak = ReadFiles::default();
    weak.add(ReadFile::from_cached_stamp(source.to_str().unwrap(), FileStamp::of_metadata(&meta)));
    assert!(!cache.put_encoded(key, unit.clone(), &weak, cache.drop_generation(), SystemTime::now()));
    let mut incomplete = reads.clone();
    incomplete.mark_incomplete();
    assert!(!cache.put_encoded(key, unit.clone(), &incomplete, cache.drop_generation(), SystemTime::now()));
    assert!(cache.put_encoded(key, unit.clone(), &reads, cache.drop_generation(), SystemTime::now()));
    cache.flush();
    assert_eq!(cache.get_encoded(key), Some(unit));
    assert_eq!(base.probe(&cache), (Some(key), true));
    let mut renamed = base.clone();
    renamed.output.name = "Another delivery".into();
    renamed.output.output = "elsewhere.mp4".into();
    assert_eq!(renamed.probe(&cache), (Some(key), true));

    let mut count = 0;
    let mut addresses = HashSet::from([key]);
    base.mutations(|kind, field, n, case| {
        let (candidate, hit) = case.probe(&cache);
        assert!(!hit, "cut-anchored wrong hit for {field} {n}");
        assert_eq!(candidate.is_none(), kind == Change::Unkeyable, "unexpected key admission for {field} {n}");
        if let Some(address) = candidate {
            // Also catch two different edits that invalidate the original
            // entry but alias each other, e.g. two second-frame values.
            assert!(addresses.insert(address), "cut-anchored address alias for {field} {n}");
        }
        count += 1;
    });
    assert!(count >= 200);
    assert_eq!(base.probe(&cache), (Some(key), true), "the controls must still hit");
    // Same path, size and mtime, different file. Address equality cannot
    // replace source validation, including for font and footage reads.
    std::fs::rename(&source, dir.path().join("old-asset")).unwrap();
    std::fs::write(&source, b"replaced").unwrap();
    std::fs::File::options().write(true).open(&source).unwrap().set_modified(meta.modified().unwrap()).unwrap();
    assert_eq!(base.probe(&cache), (Some(key), false));
    assert!(cache.get_encoded(key).is_none());
}
