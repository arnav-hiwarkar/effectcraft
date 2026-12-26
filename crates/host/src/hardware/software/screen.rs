//! A tune hint for a single aomenc process. Never use this classification
//! to skip a draw, reuse pixels or change the requested output format.

use effectcraft_project::render_queue::{ProxyUse, RenderSettings};
use effectcraft_project::{Comp, LayerSource, Node, PropGroup};

pub(crate) fn graphics(comp: &Comp, settings: &RenderSettings) -> bool {
    let (start, end) = settings.span(comp);
    if start >= end || settings.proxy_use != ProxyUse::UseNone || comp.layers.len() > 4096 {
        return false;
    }
    let mut found = false;
    let mut remaining = 32_768;
    for layer in comp.layers.iter() {
        let switches = &layer.switches;
        if !switches.video || layer.out_point <= start || layer.in_point >= end || matches!(layer.source, LayerSource::Null) {
            continue;
        }
        if layer.props.children.len() > remaining {
            return false;
        }
        remaining -= layer.props.children.len();
        if switches.adjustment
            || switches.motion_blur
            || switches.three_d
            || layer.track_matte.is_some()
            || layer.layer_styles().is_some()
            || layer.effects().is_none_or(|fx| !fx.children.is_empty())
            || layer.props.sub("masks").is_some_and(|masks| !masks.children.is_empty())
        {
            return false;
        }
        match layer.source {
            LayerSource::Text | LayerSource::Solid { .. } => {}
            LayerSource::Shape if layer.props.sub("contents").is_some_and(|g| flat_shapes(g, 16, &mut remaining)) => {}
            _ => return false,
        }
        found = true;
    }
    found
}

// Animated geometry and flat paints are fine. Reject gradient paints,
// procedural operators and unrecognised groups even inside nested shapes.
fn flat_shapes(group: &PropGroup, depth: usize, remaining: &mut usize) -> bool {
    if depth == 0 || group.children.len() > *remaining {
        return false;
    }
    *remaining -= group.children.len();
    group.children.iter().all(|node| match node {
        Node::Prop(_) => true,
        Node::Group(g) => {
            matches!(
                g.match_id.as_str(),
                "contents" | "group" | "transform" | "rect" | "ellipse" | "star" | "path" | "fill" | "stroke" | "dashes" | "taper" | "wave"
            ) && flat_shapes(g, depth - 1, remaining)
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use effectcraft_project::render_queue::TimeSpan;
    use effectcraft_project::{ItemId, Project, build};
    use effectcraft_time::{FrameRate, Tick};

    #[test]
    fn a_later_footage_cut_only_disqualifies_spans_that_include_it() {
        let mut project = Project::default();
        let cut = Tick::from_seconds_f64(1.0);
        let mut comp = Comp::new(1920, 1080, FrameRate::FPS_30, Tick::from_seconds_f64(2.0));
        let title = build::layer(&mut project, &comp, "Title", LayerSource::Text, (640, 80), Some(cut));
        let mut footage = build::layer(&mut project, &comp, "Video", LayerSource::Footage { item: ItemId(17) }, (1920, 1080), None);
        footage.in_point = cut;
        comp.layers.push(title);
        comp.layers.push(footage);
        let mut settings = RenderSettings { time_span: TimeSpan::LengthOfComp, ..RenderSettings::default() };
        assert!(!graphics(&comp, &settings));
        settings.time_span = TimeSpan::Custom { start: Tick::ZERO, end: cut };
        assert!(graphics(&comp, &settings));
        comp.layers[0].switches.motion_blur = true;
        assert!(!graphics(&comp, &settings));
        comp.layers[0].switches.video = false;
        assert!(!graphics(&comp, &settings));
    }

    #[test]
    fn nested_gradient_paint_or_exhausted_budget_keeps_default_tuning() {
        let paint = |id| PropGroup::new(1, "contents", "").with(PropGroup::new(2, "group", "").with(PropGroup::new(3, id, "")));
        assert!(flat_shapes(&paint("fill"), 16, &mut 10));
        assert!(!flat_shapes(&paint("gfill"), 16, &mut 10));
        assert!(!flat_shapes(&paint("gstroke"), 16, &mut 10));
        assert!(!flat_shapes(&paint("stroke"), 16, &mut 1));
    }
}
