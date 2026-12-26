use effectcraft_color::Label;
use effectcraft_project::render_queue::{AlphaMode, Channels, OutputFormat, OutputModule, ProResProfile, RenderSettings};
use effectcraft_project::{BitDepth, ColorSpace, Comp, ItemId, ItemKind, LayerSource, Project, Solid, Value, build};
use effectcraft_render::NoFootage;
use effectcraft_time::{FrameRate, Tick};

use super::key::Keys;
use crate::{Cx, Job, JobOptions};

#[derive(Clone)]
struct Scene {
    project: Project,
    comp: ItemId,
    solid: ItemId,
    settings: RenderSettings,
    output: OutputModule,
    size: (u32, u32),
    build: [u8; 32],
    nested: bool,
}

impl Scene {
    fn new() -> Self {
        let mut project = Project::default();
        let rate = FrameRate::new(24, 1);
        let mut comp = Comp::new(64, 32, rate, rate.tick_of(7));
        let solid = project.add_item("Card", Label::Red, None, ItemKind::Solid(Solid { color: [1., 0., 0.], width: 32, height: 32, pixel_aspect: 1. }));
        let mut card = build::layer(&mut project, &comp, "Card", LayerSource::Solid { item: solid }, (32, 32), None);
        card.in_point = rate.tick_of(3);
        comp.layers.push(card);
        let comp = project.add_item("Test", Label::Red, None, ItemKind::Comp(comp.into()));
        Self {
            project,
            comp,
            solid,
            settings: RenderSettings::default(),
            output: OutputModule::for_format(OutputFormat::ProRes),
            size: (64, 32),
            build: [1; 32],
            nested: true,
        }
    }

    fn job<'a>(&'a self, path: &'a str) -> Job<'a> {
        Job {
            project: &self.project,
            comp: self.comp,
            output: &self.output,
            settings: &self.settings,
            path,
            footage: &NoFootage,
            expr: None,
            accel: None,
            nested_switches: self.nested,
            sink: None,
            options: JobOptions { strict_footage: true, ..Default::default() },
        }
    }

    fn keys(&self) -> Keys {
        let job = self.job("out.mov");
        let cx = Cx::new(&job);
        Keys::new(&cx, cx.comp().unwrap(), self.size, self.build).unwrap()
    }
}

#[test]
fn config_and_all_four_channels_key_the_sample() {
    let base = Scene::new();
    let bytes = [1, 2, 3, 4];
    let key = base.keys().pixels(&bytes);
    assert_eq!(key, base.keys().pixels(&bytes));
    for i in 0..4 {
        let mut changed = bytes;
        changed[i] += 1;
        assert_ne!(key, base.keys().pixels(&changed));
    }
    let edits: &[fn(&mut Scene)] = &[
        |s| s.size.0 += 2,
        |s| s.size.1 += 2,
        |s| s.settings.resolution = 0.5,
        |s| s.settings.frame_rate = Some(FrameRate::new(24000, 1001)),
        |s| s.output.format = OutputFormat::H264,
        |s| s.output.bitrate_kbps += 1,
        |s| s.output.keyframe_interval += 1,
        |s| s.output.codec.quality -= 1,
        |s| s.output.codec.level = Some(42),
        |s| s.output.prores_profile = ProResProfile::Proxy,
        |s| s.output.channels = Channels::Alpha,
        |s| s.output.alpha_mode = AlphaMode::Premultiplied,
        |s| s.project.settings.working_space = Some(ColorSpace::Rec2020),
        |s| s.project.settings.output_space = Some(ColorSpace::DisplayP3),
        |s| s.project.settings.bit_depth = BitDepth::Bpc16,
        |s| s.build[0] += 1,
        |s| s.nested = false,
    ];
    for (i, edit) in edits.iter().enumerate() {
        let mut changed = base.clone();
        edit(&mut changed);
        assert_ne!(key, changed.keys().pixels(&bytes), "edit {i}");
    }
}

#[test]
fn source_and_animation_edits_invalidate_only_the_active_span() {
    let base = Scene::new();
    let early = Tick::ZERO;
    let late = FrameRate::new(24, 1).tick_of(3);
    let key = |s: &Scene, t| s.keys().before_render(t).unwrap();
    assert_ne!(key(&base, late), key(&base, Tick(late.0 + 1)));
    let mut changed = base.clone();
    if let ItemKind::Solid(solid) = &mut changed.project.item_mut(changed.solid).unwrap().kind {
        solid.color[0] = 0.;
    }
    let mut moved = base.clone();
    moved.project.comp_mut(moved.comp).unwrap().layers[0].props.prop_mut("transform/position").unwrap().value = Value::Vec3([1., 2., 0.]);
    for edit in [&changed, &moved] {
        assert_eq!(key(&base, early), key(edit, early));
        assert_ne!(key(&base, late), key(edit, late));
    }
    let mut external = base.clone();
    external.project.comp_mut(external.comp).unwrap().layers[0].source = LayerSource::Text;
    assert!(external.keys().before_render(late).is_none());
    let mut invalid = base.clone();
    invalid.project.comp_mut(invalid.comp).unwrap().background[0] = f32::NAN;
    assert!(invalid.keys().before_render(late).is_none());
}

struct Movie {
    bytes: Vec<u8>,
    progress: Vec<u64>,
    hits: [u64; 2],
}

impl Scene {
    // Inject the directory and build ID without mutating the test process's
    // environment. Exercise the actual batch loop, PCM interleave and muxer.
    fn movie(&self, root: &std::path::Path, verify: Option<bool>) -> crate::Result<Movie> {
        use std::sync::{Arc, atomic::Ordering};

        let destination = tempfile::tempdir().unwrap();
        let path = destination.path().join("out.mov");
        let job = self.job(path.to_str().unwrap());
        let cx = Cx::new(&job);
        let comp = cx.comp().unwrap();
        let cache = verify.map(|verify| {
            Arc::new(super::Cache {
                keys: Keys::new(&cx, comp, self.size, self.build).unwrap(),
                store: super::Store::open(root, 1 << 20).unwrap(),
                verify,
                early: Default::default(),
                late: Default::default(),
            })
        });
        let mut progress = Vec::new();
        let mut state = crate::State {
            t0: web_time::Instant::now(),
            total: self.settings.frame_count(comp),
            done: 0,
            vector_failure: &cx.vector_failure,
            progress: &mut |p| {
                progress.push(p.done);
                true
            },
        };
        let result = effectcraft_render::passes::block_on(crate::encode::movie_with_cache(&cx, comp, self.size.0, self.size.1, &mut state, cache.clone()));
        if let Err(error) = result {
            let _ = cx.remove_written_outputs();
            return Err(error);
        }
        cx.publish_replacements()?;
        let hits = cache.map_or([0, 0], |c| [c.early.load(Ordering::Relaxed), c.late.load(Ordering::Relaxed)]);
        Ok(Movie { bytes: std::fs::read(&path).unwrap(), progress, hits })
    }
}

#[test]
fn warm_and_partially_edited_movies_match_uncached_video_and_pcm() {
    let dir = tempfile::tempdir().unwrap();
    let mut scene = Scene::new();
    scene.output.audio = effectcraft_project::render_queue::AudioOutput::On;
    scene.output.channels = Channels::Rgba;
    scene.output.alpha_mode = AlphaMode::Premultiplied;
    scene.project.settings.bit_depth = BitDepth::Bpc16;
    let render = |scene: &Scene, verify| scene.movie(dir.path(), verify).unwrap();
    let fresh = render(&scene, None);
    let cold = render(&scene, Some(false));
    assert_eq!(cold.hits, [0, 0]);
    assert_eq!(cold.bytes, fresh.bytes);
    for verify in [false, true] {
        let warm = render(&scene, Some(verify));
        assert_eq!(warm.hits, [*fresh.progress.last().unwrap(), 0]);
        assert_eq!(warm.bytes, fresh.bytes);
        assert_eq!(warm.progress, fresh.progress);
    }
    if let ItemKind::Solid(solid) = &mut scene.project.item_mut(scene.solid).unwrap().kind {
        solid.color = [0., 1., 0.];
    }
    let edited = render(&scene, Some(false));
    assert!(edited.hits[0] > 0 && edited.hits[0] < *fresh.progress.last().unwrap());
    assert_ne!(edited.bytes, fresh.bytes);
    assert_eq!(edited.bytes, render(&scene, None).bytes);
    assert_eq!(edited.progress, fresh.progress);
}

#[test]
fn late_hits_reuse_only_matching_rendered_frames() {
    let dir = tempfile::tempdir().unwrap();
    let mut scene = Scene::new();
    let effect = effectcraft_effects::find("ec.channel.invert").unwrap();
    let invert = effectcraft_effects::instantiate(effect, &mut build::Ids(&mut scene.project.next_id), effect.name, [32., 32.]);
    let layer = &mut scene.project.comp_mut(scene.comp).unwrap().layers[0];
    layer.props.sub_mut("effects").unwrap().children.push(invert.into());
    assert!(scene.keys().before_render(Tick::ZERO).is_none());
    let cold = scene.movie(dir.path(), Some(false)).unwrap();
    let warm = scene.movie(dir.path(), Some(false)).unwrap();
    assert_eq!(warm.hits, [0, *cold.progress.last().unwrap()]);
    assert_eq!(warm.bytes, cold.bytes);
    let layer = &mut scene.project.comp_mut(scene.comp).unwrap().layers[0];
    layer.props.prop_mut("effects/#1/blend").unwrap().value = Value::Scalar(50.);
    let edited = scene.movie(dir.path(), Some(false)).unwrap();
    assert_ne!(edited.bytes, cold.bytes);
    assert_eq!(edited.bytes, scene.movie(dir.path(), None).unwrap().bytes);
}

#[test]
fn verification_rejects_and_invalidates_a_well_formed_but_wrong_record() {
    let scene = Scene::new();
    let dir = tempfile::tempdir().unwrap();
    let key = scene.keys().before_render(Tick::ZERO).unwrap();
    super::Store::open(dir.path(), 1 << 20).unwrap().put(key, b"stale").unwrap();
    assert!(matches!(scene.movie(dir.path(), Some(true)), Err(crate::ExportError::Encode(e)) if e.contains("differs")));
    assert!(super::Store::open(dir.path(), 1 << 20).unwrap().get(key).is_none());
}
