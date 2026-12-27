//! One fresh process per CPU export.
mod scenes;

use effectcraft_export::render_queue::{AudioOutput, Channels, CodecProfile, OutputFormat, OutputModule, RenderSettings, TimeSpan};
use effectcraft_export::{Job, JobOptions, export};
use effectcraft_project::{BitDepth, Footage, FootageKind, ItemId, Project};
use effectcraft_raster::Image;
use effectcraft_render::FootageSource;
use effectcraft_time::Tick;
use scenes::{RATE, scene};
use std::sync::Arc;

// Deterministic generated footage exercises the frame callback, never file I/O or movie decode.
struct Frames;
impl FootageSource for Frames {
    fn frame(&self, _: ItemId, f: &Footage, t: Tick) -> Option<Arc<Image>> {
        let mut img = Image::new(f.width, f.height);
        let k = if f.kind == FootageKind::Still { 0 } else { RATE.frame_at(t) as u32 };
        for (i, pixel) in img.data.iter_mut().enumerate() {
            let (x, y) = (i as u32 % f.width, i as u32 / f.width);
            let noise = (i as u32 ^ k).wrapping_mul(0x9e3779b9).rotate_left(11);
            *pixel = [((x + k * 11) % 256) as f32 / 255.0, (y % 256) as f32 / 255.0, (noise % 1024) as f32 / 1023.0, 1.0];
        }
        Some(Arc::new(img))
    }
}

// Keep instrumentation out of timed runs. Only the renderer census and
// confirmed culls go to stderr, separately from the timing receipt.
struct Census;

impl log::Log for Census {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        matches!(metadata.target(), "effectcraft_export" | "effectcraft_cover")
    }

    fn log(&self, record: &log::Record<'_>) {
        use std::io::Write;
        if self.enabled(record.metadata()) {
            let message = record.args().to_string();
            if message.starts_with("split_census ") || message.starts_with("cpu_") {
                let _ = writeln!(std::io::stderr().lock(), "{message}");
            }
        }
    }

    fn flush(&self) {}
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    if std::env::var_os("EFFECTCRAFT_SPLIT_CENSUS").is_some_and(|v| v == "1") {
        log::set_logger(&Census).map_err(|_| "census logger already in use")?;
        log::set_max_level(log::LevelFilter::Trace);
    }
    let args: Vec<_> = std::env::args().skip(1).collect();
    let [name, codec, width, height, count, path] = args.as_slice() else { return Err("scene codec width height frames path".into()) };
    let (mut project, comp) = scene(name, (width.parse()?, height.parse()?));
    if codec == "reference16" {
        project.settings.bit_depth = BitDepth::Bpc16;
        return reference(&project, comp, count.parse()?, path);
    }
    let format = match codec.as_str() {
        "raw" => OutputFormat::Uncompressed,
        "h264" => OutputFormat::H264,
        "hevc" | "main10" => OutputFormat::Hevc,
        "av1" => OutputFormat::Av1,
        "prores" => OutputFormat::ProRes,
        _ => return Err("unknown codec".into()),
    };
    let mut output = OutputModule::for_format(format);
    output.audio = AudioOutput::Off;
    output.bitrate_kbps = 4500;
    if codec == "main10" {
        project.settings.bit_depth = BitDepth::Bpc16;
        output.codec.profile = CodecProfile::Main10;
    }
    if name == "alpha" {
        output.channels = Channels::Rgba;
    }
    let rate = project.comp(comp).ok_or("missing comp")?.frame_rate;
    let frames: i64 = count.parse()?;
    if !(1..=300).contains(&frames) || rate.tick_of(12 + frames) > project.comp(comp).ok_or("missing comp")?.duration {
        return Err("expected 1 to 300 frames within the composition".into());
    }
    let settings = RenderSettings {
        time_span: TimeSpan::Custom { start: rate.tick_of(12), end: rate.tick_of(12 + frames) },
        ..Default::default()
    };
    let job = Job {
        project: &project,
        comp,
        settings: &settings,
        output: &output,
        path,
        expr: None,
        footage: &Frames,
        accel: None,
        nested_switches: true,
        sink: None,
        options: JobOptions { strict_footage: true, ..Default::default() },
    };
    let report = export(&job, &mut |_| true)?;
    if report.frames != frames as u64 {
        return Err(format!("expected {frames} frames, got {}", report.frames).into());
    }
    let t = report.timing;
    println!("{} {} {} {} {:.9} {:.9} {:?}", report.width, report.height, report.frames, report.bytes, t.wall_seconds, t.render_seconds, t.encode_seconds);
    Ok(())
}

// Independent of the export packer and encoders. Preserve the premultiplied
// float samples and the legacy 8-bit dithered input as separate references.
fn reference(project: &Project, id: ItemId, frames: i64, path: &str) -> Result<(), Box<dyn std::error::Error>> {
    use effectcraft_render::{RenderOpts, Renderer};
    use std::io::{BufWriter, Write};

    if !(1..=60).contains(&frames) {
        return Err("expected 1 to 60 frames".into());
    }
    let c = project.comp(id).ok_or("missing comp")?;
    let opts = RenderOpts { proxy: RenderSettings::default().proxy_use, ..Default::default() };
    let renderer = Renderer::new(project, &Frames, opts);
    let mut out = BufWriter::new(std::fs::File::create_new(path)?);
    for channel in c.background {
        out.write_all(&channel.to_le_bytes())?;
    }
    for frame in 12..12 + frames {
        let image = renderer.comp_frame_cpu(id, c.frame_rate.tick_of(frame));
        if (image.width, image.height) != (c.width, c.height) {
            return Err("unexpected reference size".into());
        }
        for channel in image.data.iter().flatten() {
            out.write_all(&channel.to_le_bytes())?;
        }
        out.write_all(&image.to_rgba8_over_dithered(c.background))?;
    }
    out.flush()?;
    Ok(())
}
