//! Challenge the production source linker with one real capture. Reusing
//! the immutable capture keeps each edit independent of encoder startup.

use effectcraft_media::MediaPool;
use effectcraft_project::render_queue::AudioOutput;
use effectcraft_project::{Comp, Expression, ItemId, ItemKind, LayerSource, Project, Value, build};
use effectcraft_render::passes::block_on;

use super::{AvcIntermediate, H264Preset, Job, OutputFormat, OutputModule, Tick};
use crate::kept::identity::{Case, Change};

#[test]
fn identity_fuzz_passthrough_requires_the_same_recipe_layers_and_live_movie() {
    let mut base = Case::new();
    base.output = OutputModule {
        audio: AudioOutput::Off,
        h264_preset: H264Preset::Speed,
        keyframe_interval: 4,
        ..OutputModule::for_format(OutputFormat::H264)
    };
    let mut capture = base.clone();
    capture.project.comp_mut(capture.id).unwrap().layers.clear();
    let clip = block_on(AvcIntermediate::render(capture.job(), &[], 1 << 20, &mut |_| true)).unwrap();
    let pool = MediaPool::new();
    let path = "identity.mp4";
    let (media, _) = pool.probe_and_add_bytes(path, clip.bytes(), false).unwrap();
    let mut project = Project::default();
    let mut comp = Comp::new(media.width, media.height, media.frame_rate, media.duration);
    let item = project.add_item("Clip", Default::default(), None, ItemKind::Footage(media));
    let size = (comp.width, comp.height);
    comp.layers.push(build::layer(&mut project, &comp, "Clip", LayerSource::Footage { item }, size, None));
    let id = project.add_item("Edit", Default::default(), None, ItemKind::Comp(comp.into()));
    let resolve = |source: ItemId| (source == item).then_some(&clip);
    let original = Job { project: &project, comp: id, footage: &pool, ..base.job() };
    let (_, link) = AvcIntermediate::plan(&original, resolve).expect("the original movie must copy");
    assert!(link.current(&original));
    let hit = |graph: &Project, recipe: &Case| {
        let job = Job { project: graph, comp: id, footage: &pool, ..recipe.job() };
        AvcIntermediate::plan(&job, resolve).is_some()
    };

    let mut count = 0;
    base.mutations(|kind, field, n, edited| {
        if matches!(kind, Change::Render | Change::Output) {
            assert!(!hit(&project, edited), "AVC passthrough accepted {field} {n}");
            count += 1;
        }
    });
    for n in 1..=16 {
        let mut reject = |name, edit: fn(&mut Comp, u8)| {
            let mut changed = project.clone();
            edit(changed.comp_mut(id).unwrap(), n);
            assert!(!hit(&changed, &base), "AVC passthrough accepted {name} {n}");
            count += 1;
        };
        reject("opacity", |c, n| c.layers[0].props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(f64::from(n)));
        reject("position", |c, n| c.layers[0].props.prop_mut("transform/position").unwrap().value = Value::Vec3([f64::from(n), 32.0, 0.0]));
        reject("subframe slip", |c, n| c.layers[0].start_time = Tick(i64::from(n)));
        reject("uncovered head", |c, n| c.layers[0].in_point = Tick(i64::from(n)));
        reject("expression", |c, n| {
            c.layers[0].props.prop_mut("transform/opacity").unwrap().expr = Some(Expression { text: format!("random({n})"), enabled: true });
        });
        let mut changed = project.clone();
        let ItemKind::Footage(media) = &mut changed.item_mut(item).unwrap().kind else { panic!() };
        media.loop_count = 1 + u32::from(n);
        assert!(!hit(&changed, &base), "AVC passthrough accepted another source interpretation {n}");
        count += 1;
    }
    assert!(count >= 200);
    assert!(hit(&project, &base));

    // A registration can change after planning, even under the same path
    // and byte count. Both a fresh plan and the late read must decline.
    let mut bytes = clip.bytes().to_vec();
    for n in 0..16 {
        bytes[n] ^= 1;
        pool.add_bytes(path, bytes.clone().into());
        assert!(!hit(&project, &base) && !link.current(&original), "stale AVC registration {n}");
        bytes[n] ^= 1;
    }
    pool.add_bytes(path, clip.bytes());
    assert!(hit(&project, &base) && link.current(&original));
}
