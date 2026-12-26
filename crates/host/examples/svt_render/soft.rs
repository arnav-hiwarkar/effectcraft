//! Conservative whole-composition gate. Glow alone leaves sharp edges.
//! Require a fixed, full-strength final blur over the whole output span.

use effectcraft_engine::color::BlendMode;
use effectcraft_project::{AutoOrient, Comp, GroupKind, ItemKind, LayerSource, Project, PropGroup, Quality, Renderer, Value};
use effectcraft_time::Tick;

fn fixed<'a>(group: &'a PropGroup, key: &str) -> Option<&'a Value> {
    group.prop(key).filter(|p| p.keys.is_empty() && p.expr.is_none()).map(|p| &p.value)
}

fn blurred(group: &PropGroup, adjustment: bool) -> bool {
    group.enabled
        && matches!(&group.kind, GroupKind::Effect { effect } if effect == "ec.blur.gaussian")
        && matches!(fixed(group, "blurriness"), Some(Value::Scalar(x)) if x.is_finite() && *x >= 8.0)
        && fixed(group, "dimensions") == Some(&Value::Enum(0))
        && (adjustment || fixed(group, "repeatEdge") == Some(&Value::Bool(true)))
}

pub(super) fn admit(project: &Project, comp: &Comp) -> Result<(), &'static str> {
    let (w, h) = (comp.width, comp.height);
    if !(128..=4096).contains(&w) || !(128..=2160).contains(&h) || (w | h) & 1 != 0 || comp.pixel_aspect != 1.0 {
        return Err("requires even square-pixel dimensions between 128×128 and 4096×2160");
    }
    if comp.renderer != Renderer::Classic3D || comp.duration <= Tick::ZERO {
        return Err("requires a positive duration and the classic compositor");
    }
    for layer in comp.layers.iter() {
        let s = &layer.switches;
        let LayerSource::Solid { item } = &layer.source else { return Err("only generated solids are eligible") };
        if !matches!(project.item(*item).map(|i| &i.kind), Some(ItemKind::Solid(_)))
            || !s.video
            || s.solo
            || s.guide
            || s.three_d
            || s.quality != Quality::Best
            || layer.props.any_prop(&mut |p| p.expr.is_some())
            || layer.track_matte.is_some()
            || layer.props.sub("layerStyles").is_some()
        {
            return Err("unsupported solid, switch, expression, matte or style");
        }
        if let Some(effects) = layer.effects() {
            for fx in effects.groups().filter(|g| g.enabled) {
                let GroupKind::Effect { effect } = &fx.kind else { return Err("unrecognised effect group") };
                if !matches!(
                    effect.as_str(),
                    "ec.blur.gaussian" | "ec.stylize.glow" | "ec.noise.fractal" | "ec.noise.turbulent" | "ec.generate.gradientramp" | "ec.generate.fourcolor"
                ) {
                    return Err("unsupported effect in delivery recipe");
                }
            }
        }
    }
    let top = comp.layers.first().ok_or("empty composition")?;
    let Some(ItemKind::Solid(solid)) = top.source.item().and_then(|id| project.item(id)).map(|item| &item.kind) else {
        return Err("expected a solid covering the composition");
    };
    let center = Value::Vec3([f64::from(w) / 2.0, f64::from(h) / 2.0, 0.0]);
    let tr = top.transform().ok_or("missing transform")?;
    if (solid.width, solid.height) != (w, h)
        || solid.pixel_aspect != 1.0
        || top.switches.adjustment != (comp.layers.len() > 1)
        || top.parent.is_some()
        || top.auto_orient != AutoOrient::Off
        || top.in_point > Tick::ZERO
        || top.out_point < comp.duration
        || top.blend_mode != BlendMode::Normal
        || top.preserve_transparency
        || top.masks().is_some_and(|m| !m.children.is_empty())
        || fixed(tr, "opacity") != Some(&Value::Scalar(100.0))
        || fixed(tr, "rotation") != Some(&Value::Scalar(0.0))
        || fixed(tr, "scale") != Some(&Value::Vec3([100.0; 3]))
        || fixed(tr, "anchor") != Some(&center)
        || fixed(tr, "position") != Some(&center)
    {
        return Err("requires one full-frame solid or a full-span top adjustment over solids");
    }
    let fx = top.effects().filter(|fx| top.switches.effects && fx.enabled).ok_or("effects disabled")?;
    if !fx.groups().filter(|g| g.enabled).last().is_some_and(|g| blurred(g, top.switches.adjustment)) {
        return Err("final effect must be a fixed two-axis Gaussian blur of at least 8 with edge coverage");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use effectcraft_engine::{color::Label, effects};
    use effectcraft_project::{Solid, build};
    use effectcraft_time::FrameRate;

    fn scene() -> (Project, Comp) {
        let mut project = Project::default();
        let mut comp = Comp::new(320, 180, FrameRate::FPS_30, Tick::from_seconds_f64(2.0));
        let solid = Solid { color: [0.5; 3], width: 320, height: 180, pixel_aspect: 1.0 };
        let item = project.add_item("Source", Label::Red, None, ItemKind::Solid(solid));
        let mut layer = build::layer(&mut project, &comp, "Source", LayerSource::Solid { item }, (320, 180), None);
        let mut blur = effects::instantiate(effects::find("ec.blur.gaussian").unwrap(), &mut build::Ids(&mut project.next_id), "Blur", [320.0, 180.0]);
        blur.prop_mut("blurriness").unwrap().value = Value::Scalar(12.0);
        blur.prop_mut("repeatEdge").unwrap().value = Value::Bool(true);
        layer.props.sub_mut("effects").unwrap().children.push(blur.into());
        comp.layers.push(layer);
        (project, comp)
    }

    #[test]
    fn reject_interrupted_blur_and_late_titles() {
        let (mut project, mut comp) = scene();
        assert!(admit(&project, &comp).is_ok());
        let mut trimmed = comp.clone();
        trimmed.layers[0].out_point = Tick::from_seconds_f64(1.0);
        assert!(admit(&project, &trimmed).is_err());
        let mut title = build::layer(&mut project, &comp, "Late", LayerSource::Text, (320, 180), None);
        title.in_point = Tick::from_seconds_f64(1.0);
        comp.layers[0].switches.adjustment = true;
        comp.layers.push(title);
        assert!(admit(&project, &comp).is_err());
    }

    #[test]
    fn animated_or_directional_blur_cannot_qualify_the_whole_movie() {
        let (project, comp) = scene();
        for key in ["dimensions", "blurriness"] {
            let mut changed = comp.clone();
            let blur = changed.layers[0].props.sub_mut("effects").unwrap().sub_mut("ec.blur.gaussian").unwrap();
            if key == "dimensions" {
                blur.prop_mut(key).unwrap().value = Value::Enum(2);
            } else {
                blur.prop_mut(key).unwrap().set_animated(Tick::ZERO, true);
            }
            assert!(admit(&project, &changed).is_err());
        }
    }
}
