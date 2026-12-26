//! A hint for the encoder's mode search, never evidence that pixels repeat.
//! One request spans the movie. A later photograph vetoes the whole hint.

use effectcraft_color::BlendMode;
use effectcraft_project::{Comp, LayerSource, PropGroup};
use effectcraft_time::Tick;

/// The first and last sampled comp times are inclusive. Counting intervening
/// layers even if no sample hits them errs towards ordinary adaptive search.
pub(super) fn graphics(comp: &Comp, first: Tick, last: Tick) -> bool {
    if comp.layers.len() > 512 || last < first {
        return false;
    }
    let mut found = false;
    let mut remaining = 8192;
    for layer in comp.layers.iter() {
        let switches = &layer.switches;
        if !switches.video || layer.out_point <= first || layer.in_point > last || matches!(layer.source, LayerSource::Null) {
            continue;
        }
        if switches.three_d
            || switches.adjustment
            || switches.motion_blur
            || layer.track_matte.is_some()
            || layer.blend_mode != BlendMode::Normal
            || !inspect(&layer.props, &mut remaining)
        {
            return false;
        }
        for group in layer.props.groups() {
            match group.match_id.as_str() {
                "effects" | "masks" if !group.children.is_empty() => return false,
                "layerStyles" => return false,
                _ => {}
            }
        }
        match layer.source {
            LayerSource::Text | LayerSource::Solid { .. } => found = true,
            LayerSource::Shape => {
                let Some(contents) = layer.props.sub("contents") else { return false };
                let mut painted = false;
                if !flat_shapes(contents, &mut remaining, 0, &mut painted) {
                    return false;
                }
                found |= painted;
            }
            _ => return false,
        }
    }
    found
}

// Charge before iterating, including properties and disabled siblings. Very
// large graphs get the default encoder behaviour without a recursive walk.
fn inspect(group: &PropGroup, remaining: &mut usize) -> bool {
    let Some(left) = remaining.checked_sub(group.children.len()) else { return false };
    *remaining = left;
    true
}

fn flat_shapes(contents: &PropGroup, remaining: &mut usize, depth: usize, painted: &mut bool) -> bool {
    if depth >= 16 || !inspect(contents, remaining) {
        return false;
    }
    for shape in contents.groups().filter(|s| s.enabled) {
        match shape.match_id.as_str() {
            "fill" | "stroke" => *painted = true,
            "rect" | "ellipse" | "star" | "path" => {}
            "group" => {
                if !inspect(shape, remaining) {
                    return false;
                }
                let Some(child) = shape.sub("contents") else { return false };
                if !flat_shapes(child, remaining, depth + 1, painted) {
                    return false;
                }
            }
            // Includes gradient fills/strokes and unknown operators.
            _ => return false,
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use effectcraft_project::{ItemId, Project, build};
    use effectcraft_time::FrameRate;

    #[test]
    fn later_footage_vetoes_the_entire_movie_but_not_a_title_only_trim() {
        let rate = FrameRate::FPS_25;
        let mut project = Project::default();
        let mut comp = Comp::new(3840, 2160, rate, rate.tick_of(60));
        let title = build::layer(&mut project, &comp, "Title", LayerSource::Text, (128, 64), None);
        comp.layers.push(title);
        let mut photo = build::layer(&mut project, &comp, "Photo", LayerSource::Footage { item: ItemId(42) }, (128, 64), None);
        photo.in_point = rate.tick_of(30);
        comp.layers.push(photo);
        assert!(graphics(&comp, Tick::ZERO, rate.tick_of(29)));
        assert!(!graphics(&comp, Tick::ZERO, rate.tick_of(30)));
        comp.layers[1].switches.video = false;
        assert!(graphics(&comp, Tick::ZERO, rate.tick_of(59)));
        comp.layers[0].switches.motion_blur = true;
        assert!(!graphics(&comp, Tick::ZERO, rate.tick_of(59)));
    }

    #[test]
    fn a_nested_gradient_disqualifies_an_otherwise_flat_card() {
        let mut project = Project::default();
        let mut comp = Comp::new(640, 480, FrameRate::FPS_25, FrameRate::FPS_25.tick_of(2));
        let mut layer = build::layer(&mut project, &comp, "Card", LayerSource::Shape, (640, 480), None);
        let ids = &mut build::Ids(&mut project.next_id);
        let rect = build::shape_rect(ids, [80.0, 80.0], [0.0; 2], 0.0);
        let fill = build::shape_fill(ids, [1.0; 4]);
        let card = build::shape_group(ids, "Card", vec![rect, fill]);
        layer.props.sub_mut("contents").unwrap().children.push(card.into());
        comp.layers.push(layer);
        assert!(graphics(&comp, Tick::ZERO, Tick::ZERO));
        let group = comp.layers[0].props.sub_mut("contents").unwrap().sub_mut("group").unwrap();
        group.sub_mut("contents").unwrap().children.push(ids.group("gfill", "Renamed").into());
        assert!(!graphics(&comp, Tick::ZERO, Tick::ZERO));
    }
}
