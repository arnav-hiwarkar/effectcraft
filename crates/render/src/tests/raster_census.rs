//! The opt-in raster census counts drawing, not requests, and leaves the pixels alone. Its switch
//! is read once per process, so the census runs in a child process and the parent has it off.
#![cfg(not(target_arch = "wasm32"))]

use effectcraft_color::Label;
use effectcraft_keyframe::{ShapePath, TextDoc, Value};
use effectcraft_project::build::{self, Ids};
use effectcraft_project::{Comp, ItemId, ItemKind, LayerSource, MaskMode, Project, Solid};
use effectcraft_time::{FrameRate, Tick};

use crate::{LayerCache, NoFootage, RenderOpts, Renderer};

const KINDS: [&str; 3] = ["Text", "Shape", "Mask"];

/// One text layer, one shape layer and one masked solid.
fn project(text: &str, fill: [f32; 4]) -> (Project, ItemId) {
    let mut p = Project::default();
    let comp = Comp::new(200, 100, FrameRate::FPS_30, Tick::from_seconds_f64(1.0));
    let mut words = build::layer(&mut p, &comp, "Text", LayerSource::Text, (200, 100), None);
    words.props.prop_mut("text/sourceText").unwrap().value = Value::Text(Box::new(TextDoc { text: text.into(), size: 40.0, fill, ..Default::default() }));
    let mut shape = build::layer(&mut p, &comp, "Shape", LayerSource::Shape, (200, 100), None);
    let sid = p.add_item("S", Label::Red, None, ItemKind::Solid(Solid { color: [1.0; 3], width: 60, height: 60, pixel_aspect: 1.0 }));
    let mut solid = build::layer(&mut p, &comp, "Solid", LayerSource::Solid { item: sid }, (60, 60), None);
    let mut next = p.next_id;
    let mut ids = Ids(&mut next);
    let rect = build::shape_rect(&mut ids, [50.0, 30.0], [0.0, 0.0], 0.0);
    let paint = build::shape_fill(&mut ids, fill.map(f64::from));
    let group = build::shape_group(&mut ids, "Box", vec![rect, paint]);
    let mask = build::mask(&mut ids, "Mask", ShapePath::rect([30.0, 30.0], 20.0, 20.0), MaskMode::Add, [255, 0, 0]);
    p.next_id = next;
    shape.props.sub_mut("contents").unwrap().children.push(group.into());
    solid.props.sub_mut("masks").unwrap().children.push(mask.into());
    let cid = p.add_item("C", Label::Sandstone, None, ItemKind::Comp(comp.into()));
    p.comp_mut(cid).unwrap().layers.extend([words, shape, solid]);
    (p, cid)
}

fn draw((p, cid): &(Project, ItemId), scale: f64, cache: Option<&LayerCache>) -> Vec<u8> {
    let mut r = Renderer::new(p, &NoFootage, RenderOpts { scale, ..Default::default() });
    r.cache = cache;
    r.comp_frame(*cid, Tick::ZERO).data.iter().flatten().flat_map(|v| v.to_ne_bytes()).collect()
}

/// `field` of each kind in the report so far.
fn count(field: &str) -> [u64; 3] {
    let report = crate::raster_census::report().unwrap();
    KINDS.map(|kind| {
        let part = report.split(" | ").find(|part| part.starts_with(kind)).unwrap();
        part.split(' ').find_map(|word| word.strip_prefix(field)?.strip_prefix('=')).unwrap().parse().unwrap()
    })
}

#[test]
fn the_census_separates_repeats_from_new_artwork_without_changing_pixels() {
    const CHILD: &str = "EFFECTCRAFT_RASTER_CENSUS_TEST";
    let base = project("Ab", [1.0, 0.5, 0.0, 1.0]);
    let Some(expected) = std::env::var_os(CHILD) else {
        assert!(crate::raster_census::report().is_none(), "off by default");
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), draw(&base, 1.0, None)).unwrap();
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "tests::raster_census::the_census_separates_repeats_from_new_artwork_without_changing_pixels", "--nocapture"])
            .env("EFFECTCRAFT_RASTER_CENSUS", "1")
            .env(CHILD, file.path())
            .output()
            .unwrap();
        let log = String::from_utf8_lossy(&child.stderr);
        assert!(child.status.success() && log.contains("census checked"), "{log}");
        return;
    };

    assert!(draw(&base, 1.0, None) == std::fs::read(expected).unwrap(), "the census changed the picture");
    let first = count("rasters");
    assert!(first.iter().all(|&n| n > 0), "{first:?}");
    assert_eq!(count("exact"), [0; 3]);

    // Without a cache the same frame is drawn again; new ink is not a new outline.
    draw(&project("Ab", [0.0, 0.5, 1.0, 1.0]), 1.0, None);
    assert_eq!(count("rasters"), first.map(|n| 2 * n));
    assert_eq!(count("exact"), first);
    assert_eq!(count("exact_pixels").map(|n| 2 * n), count("pixels"));

    // Another resolution draws known outlines at a new size.
    assert_eq!(count("moved"), [0; 3]);
    draw(&base, 0.5, None);
    assert_eq!(count("moved"), first);
    assert_eq!(count("exact"), first);

    // Other words are new outlines.
    let known = count("outlines");
    draw(&project("Xy", [1.0, 0.5, 0.0, 1.0]), 1.0, None);
    let [text, shape, mask] = count("outlines");
    assert!(text > known[0]);
    assert_eq!([shape, mask], [known[1], known[2]]);

    // A frame served by the layer cache draws nothing, so it counts nothing.
    let cache = LayerCache::default();
    draw(&base, 1.0, Some(&cache));
    let drawn = count("rasters");
    draw(&base, 1.0, Some(&cache));
    assert_eq!(count("rasters"), drawn);
    eprintln!("census checked");
}
