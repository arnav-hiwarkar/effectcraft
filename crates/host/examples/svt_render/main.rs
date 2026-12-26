//! Headless producer for helpers/svt/delivery.py. Full-display I420 is the
//! SVT input contract even when the composition was drawn on a smaller grid.

mod restore;
mod soft;

use std::io::{self, Write};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use effectcraft_engine::render::RenderOpts;
use effectcraft_project::render_queue::{ProxyUse, RenderSettings, TimeSpan};
use effectcraft_project::{BitDepth, ColorSpace, ItemId};
use effectcraft_raster::yuv::{Frame420, Yuv420};
use serde_json::json;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    let [action, project, id, denom] = args.as_slice() else {
        return Err("usage: svt_render plan|frames PROJECT COMP_ID DENOM".into());
    };
    let denom: u32 = denom.parse()?;
    if !matches!(denom, 8 | 10..=16) || !matches!(action.as_str(), "plan" | "frames") {
        return Err("expected plan or frames and denominator 8 (control) or 10 through 16".into());
    }
    let mut session = effectcraft_host::headless_session();
    session.execute("file.open", json!({"path": project})).map_err(|e| e.to_string())?;
    let id = ItemId(id.parse()?);
    let comp = session.project.comp(id).ok_or("unknown composition ID")?;
    let settings = &session.project.settings;
    if settings.bit_depth != BitDepth::Bpc8 || !matches!(settings.working_space.and(settings.output_space), None | Some(ColorSpace::Rec709 | ColorSpace::Srgb)) {
        return Err("requires an 8-bit composition with Rec.709-compatible output".into());
    }
    soft::admit(&session.project, comp)?;
    let (w, h) = (comp.width, comp.height);
    let render = RenderSettings { resolution: 8.0 / f64::from(denom), time_span: TimeSpan::LengthOfComp, ..RenderSettings::default() };
    let (rw, rh) = render.output_size(comp);
    let rate = render.rate(comp);
    let frames = render.frame_count(comp);
    if !(1..=1001).contains(&rate.den) || !(rate.den..=120 * rate.den).contains(&rate.num) || !(1..=10_000).contains(&frames) {
        return Err("expected 1–120 fps, denominator ≤1001 and at most 10000 frames".into());
    }
    if action == "plan" {
        println!(
            "{}",
            json!({"width": w, "height": h, "render_width": rw, "render_height": rh, "denom": denom,
                   "frames": frames, "num": rate.num, "den": rate.den, "class": "blurred-solids", "format": "yuv420p"})
        );
        return Ok(());
    }

    let failed = OnceLock::new();
    let partial = AtomicBool::new(false);
    let mut renderer = session.renderer(RenderOpts { scale: render.effective_scale(comp), proxy: ProxyUse::UseNone, ..RenderOpts::default() });
    renderer.partial = Some(&partial);
    renderer.vector_failure = Some(&failed);
    let mut output = io::stdout().lock();
    for i in 0..frames {
        let image = renderer.comp_frame(id, render.frame_time(comp, i));
        if partial.load(Ordering::Relaxed) || failed.get().is_some() || (image.width, image.height) != (rw, rh) {
            return Err(format!("incomplete or incorrectly sized render at frame {i}").into());
        }
        if image.data.iter().any(|px| px[3] != 1.0 || px.iter().any(|c| !c.is_finite())) {
            return Err(format!("transparency or invalid pixel at frame {i}").into());
        }
        let planes = if (rw, rh) == (w, h) {
            Yuv420::default().over_pairs(&image, comp.background)
        } else {
            restore::i420(&image, w, h).map(Frame420::Bits8)
        };
        let Some(Frame420::Bits8(p)) = planes else {
            return Err("unable to produce limited-range I420".into());
        };
        for plane in [&p.y, &p.u, &p.v] {
            output.write_all(plane)?;
        }
    }
    output.flush()?;
    Ok(())
}
