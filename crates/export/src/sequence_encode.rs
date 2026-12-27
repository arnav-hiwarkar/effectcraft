//! Lossless PNG effort is independent of JPEG quality and EXR's explicit codec.
//! Resolve once per job, before looking up any previously compressed files.

use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::{ExtendedColorType, ImageEncoder};

use crate::{ExportError, OutputFormat, Result};

#[derive(Clone, Copy, Default)]
pub(crate) enum Png {
    #[default]
    Fast,
    Level(u8),
    #[cfg(not(target_arch = "wasm32"))]
    Exact(lastpng::Level),
}

impl Png {
    pub fn for_format(format: OutputFormat) -> Result<Self> {
        if format != OutputFormat::PngSequence || cfg!(target_arch = "wasm32") {
            return Ok(Self::Fast);
        }
        match std::env::var_os("EFFECTCRAFT_PNG_LEVEL") {
            None => Ok(Self::Fast),
            Some(v) => Self::parse(v.to_str().unwrap_or_default()),
        }
    }

    fn parse(value: &str) -> Result<Self> {
        match value.as_bytes() {
            [n @ b'0'..=b'9'] => Ok(Self::Level(n - b'0')),
            #[cfg(not(target_arch = "wasm32"))]
            b"draft" => Ok(Self::Exact(lastpng::Level::Ultrafast)),
            #[cfg(not(target_arch = "wasm32"))]
            b"balanced" => Ok(Self::Exact(lastpng::Level::Fast)),
            #[cfg(not(target_arch = "wasm32"))]
            b"quality" => Ok(Self::Exact(lastpng::Level::Balance)),
            _ => Err(ExportError::Unsupported("EFFECTCRAFT_PNG_LEVEL must be 0 to 9, draft, balanced or quality".into())),
        }
    }

    /// Keep default disk hits. An override must never pick up a differently compressed file.
    pub fn description(self) -> String {
        match self {
            Self::Fast => String::new(),
            #[cfg(not(target_arch = "wasm32"))]
            Self::Exact(level) => {
                let tier = match level {
                    lastpng::Level::Ultrafast => "draft",
                    lastpng::Level::Fast => "balanced",
                    _ => "quality",
                };
                format!("PNG {tier}, lastpng 0.6.0 exact {level:?}, file bytes may differ")
            }
            Self::Level(n) => format!("PNG lossless level {n}"),
        }
    }

    pub fn write(self, file: impl std::io::Write, data: &[u8], w: u32, h: u32, ct: ExtendedColorType) -> Result<()> {
        let encoder = match self {
            Self::Fast => PngEncoder::new(file),
            #[cfg(not(target_arch = "wasm32"))]
            Self::Exact(level) => return write_exact(file, data, w, h, ct, level),
            // Filtering stored blocks costs time but cannot reduce their size.
            Self::Level(0) => PngEncoder::new_with_quality(file, CompressionType::Uncompressed, FilterType::NoFilter),
            Self::Level(n) => PngEncoder::new_with_quality(file, CompressionType::Level(n), FilterType::Adaptive),
        };
        encoder.write_image(data, w, h, ct).map_err(|e| ExportError::Encode(e.to_string()))
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn write_exact(file: impl std::io::Write, data: &[u8], w: u32, h: u32, ct: ExtendedColorType, level: lastpng::Level) -> Result<()> {
    use lastpng::{BitDepth, ColorType, Encoder, EncoderOptions, PixelFormat, PixelLayout};
    let (color, depth) = match ct {
        ExtendedColorType::L8 => (ColorType::Grayscale, BitDepth::Eight),
        ExtendedColorType::Rgb8 => (ColorType::Rgb, BitDepth::Eight),
        ExtendedColorType::Rgba8 => (ColorType::Rgba, BitDepth::Eight),
        ExtendedColorType::L16 => (ColorType::Grayscale, BitDepth::Sixteen),
        ExtendedColorType::Rgb16 => (ColorType::Rgb, BitDepth::Sixteen),
        ExtendedColorType::Rgba16 => (ColorType::Rgba, BitDepth::Sixteen),
        _ => return Err(ExportError::Unsupported(format!("Unsupported PNG sample format {ct:?}"))),
    };
    // The still packer supplies native-endian samples. Only deep LE needs a copy.
    let mut network;
    let pixels = if cfg!(target_endian = "little") && depth == BitDepth::Sixteen {
        network = data.to_vec();
        for pair in network.chunks_exact_mut(2) {
            pair.swap(0, 1);
        }
        &network[..]
    } else {
        data
    };
    let format = PixelFormat::new(color, depth, PixelLayout::Packed);
    // By default the optimizer may discard RGB under zero alpha.
    let options = EncoderOptions { level, preserve_color_space: true, exact: true };
    Encoder::from_buffer(w, h, format, pixels, options).and_then(|encoder| encoder.write_png(file)).map_err(|e| ExportError::Encode(e.to_string()))
}

/// EXR owns the finished render. Reuse its allocation when no cropping or padding
/// remains. The codec still owns scan-line order, compression and half rounding.
pub(crate) fn linear_pixels(img: crate::Image, (w, h): (u32, u32), parallel: bool, convert: impl Fn([f32; 4]) -> [f32; 4] + Sync) -> Vec<[f32; 4]> {
    use rayon::prelude::*;
    if parallel && (img.width, img.height) == (w, h) {
        let mut pixels = img.data;
        let apply = |p: &mut [f32; 4]| *p = convert(*p);
        // A chunk is 256 KiB. Tiny images stay on the calling worker.
        const GRAIN: usize = 16 * 1024;
        if pixels.len() >= 2 * GRAIN && rayon::current_num_threads() > 1 {
            pixels.par_iter_mut().with_min_len(GRAIN).for_each(apply);
        } else {
            pixels.iter_mut().for_each(apply);
        }
        return pixels;
    }
    let mut pixels = Vec::with_capacity(w as usize * h as usize);
    for y in 0..h {
        for x in 0..w {
            let p = if x < img.width && y < img.height { img.data[img.idx(x, y)] } else { [0.0; 4] };
            pixels.push(convert(p));
        }
    }
    pixels
}

/// A slow first encoder pins all later files until the scope joins. Bound that
/// backlog in large windows without blocking a worker on a full queue. Budget
/// by float image size because a queued task can still own its entire render.
/// Keep at least two render groups so compression can overlap the next draw.
/// This is a scheduling target, not a replacement for admission accounting.
pub(crate) fn ordered<I: Send, T: Send>(
    indices: &[u64],
    cap: usize,
    output: crate::StillOutput,
    live: impl Fn() -> bool + Sync,
    render: impl Fn(u64) -> I + Sync,
    encode: impl Fn(u64, I) -> T + Sync,
    mut publish: impl FnMut(u64, T) -> Result<()>,
) -> Result<()> {
    let limit = if matches!(output.format, OutputFormat::PngSequence | OutputFormat::ExrSequence) {
        const TARGET: usize = 128 << 20;
        let (w, h) = output.size;
        let frame = (w as usize).saturating_mul(h as usize).saturating_mul(size_of::<[f32; 4]>());
        (TARGET / frame.max(1)).max(cap.saturating_mul(2))
    } else {
        indices.len()
    };
    for batch in indices.chunks(limit.max(1)) {
        let files = overlap(batch, cap, &live, &render, &encode);
        for (&k, file) in batch.iter().zip(files) {
            publish(k, file)?;
        }
    }
    Ok(())
}

/// One batch. Only rendering consumes GPU slots. Each finished group
/// can compress while the next group renders. Separate output slots keep errors
/// and bytes in input order even when later encoders finish first.
fn overlap<I: Send, T: Send>(
    indices: &[u64],
    cap: usize,
    live: impl Fn() -> bool + Sync,
    render: impl Fn(u64) -> I + Sync,
    encode: impl Fn(u64, I) -> T + Sync,
) -> Vec<T> {
    use rayon::prelude::*;
    let cap = cap.max(1);
    let mut groups: Vec<Vec<T>> = (0..indices.len().div_ceil(cap)).map(|_| Vec::new()).collect();
    let encode = &encode;
    rayon::scope(|scope| {
        let mut remaining = indices;
        for slot in &mut groups {
            if remaining.is_empty() {
                break;
            }
            // Losing the device releases its cap. The caller has already
            // restricted the entire window to the CPU and host memory limits.
            let count = if live() { remaining.len().min(cap) } else { remaining.len() };
            let (chunk, rest) = remaining.split_at(count);
            remaining = rest;
            let ready: Vec<_> = chunk.par_iter().map(|&k| (k, render(k))).collect();
            scope.spawn(move |_| {
                *slot = ready.into_par_iter().map(|(k, img)| encode(k, img)).collect();
            });
        }
    });
    groups.into_iter().flatten().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parallel_pack_matches_ordinary_files_for_deep_odd_alpha_and_rgb() -> std::result::Result<(), Box<dyn std::error::Error>> {
        use crate::{Channels, Comp, Cx, Job, OutputModule, Project, StillOutput, write_still};
        use effectcraft_time::{FrameRate, Tick};

        let size = (257, 133);
        let mut img = crate::Image::new(size.0, size.1);
        for (i, p) in img.data.iter_mut().enumerate() {
            let a = (i % 1024) as f32 / 1023.0;
            *p = [a * 2.0, a * 0.25, a * a, a];
        }
        let mut project = Project::default();
        project.settings.bit_depth = effectcraft_project::BitDepth::Bpc32;
        let mut comp = Comp::new(size.0, size.1, FrameRate::FPS_25, Tick::from_seconds_f64(1.0));
        comp.background = [0.1, 0.6, 0.3];
        let id = project.add_item("test", effectcraft_color::Label::Sandstone, None, effectcraft_project::ItemKind::Comp(comp.into()));
        for (format, channels) in [
            (OutputFormat::PngSequence, Channels::Alpha),
            (OutputFormat::PngSequence, Channels::Rgb),
            (OutputFormat::ExrSequence, Channels::Rgba),
            (OutputFormat::TargaSequence, Channels::Alpha),
            (OutputFormat::TargaSequence, Channels::Rgb),
            (OutputFormat::TargaSequence, Channels::Rgba),
        ] {
            let output = OutputModule { channels, ..OutputModule::for_format(format) };
            let job = Job {
                project: &project,
                footage: &effectcraft_render::NoFootage,
                expr: None,
                accel: None,
                comp: id,
                settings: &crate::RenderSettings::default(),
                output: &output,
                path: "unused",
                sink: None,
                nested_switches: true,
                options: Default::default(),
            };
            let cx = Cx::new(&job);
            let encode = |parallel| -> Result<Vec<u8>> {
                let mut buf = std::io::Cursor::new(Vec::new());
                let still = StillOutput { format, channels, size, quality: output.quality, png: Png::Fast, parallel };
                write_still(&cx, &mut buf, img.clone(), cx.comp().ok_or(ExportError::NoComp)?, still)?;
                Ok(buf.into_inner())
            };
            let packed = encode(true)?;
            assert!(encode(false)? == packed, "different bytes for {format:?} {channels:?}");
            if format == OutputFormat::TargaSequence && channels == Channels::Alpha {
                let decoded = image::load_from_memory_with_format(&packed, image::ImageFormat::Tga)?.into_luma8();
                assert_eq!(decoded.dimensions(), size);
                assert!(decoded.into_raw().iter().zip(&img.data).all(|(&v, p)| v == (p[3] * 255.0).round() as u8));
            }
        }
        Ok(())
    }

    // Model large renders with small owned payloads. The dimensions select the
    // scheduling regime without allocating gigabytes on the test runner.
    fn large_output(format: OutputFormat) -> crate::StillOutput {
        crate::StillOutput { format, channels: crate::Channels::Rgba, size: (3841, 2161), quality: 100, png: Png::Fast, parallel: true }
    }

    #[test]
    fn slow_first_still_releases_later_buffers_before_the_next_batch() -> std::result::Result<(), Box<dyn std::error::Error>> {
        use std::sync::{Arc, Mutex, Weak, mpsc};
        let indices = [0, 3, 8, 9, 12, 20, 22];
        let pool = rayon::ThreadPoolBuilder::new().num_threads(4).build()?;
        let measure = |output: crate::StillOutput, bounded: bool| -> Result<_> {
            let (send, receive) = mpsc::channel();
            let receive = Mutex::new(receive);
            let buffers = Mutex::new(Vec::<Weak<Vec<u8>>>::new());
            let mut published = Vec::new();
            let encode = |k, sample| {
                if k == 0 {
                    // Force the second file to finish first. A timeout only
                    // guards against a future scheduler deadlock.
                    receive.lock().unwrap().recv_timeout(std::time::Duration::from_secs(30)).unwrap();
                }
                let data = Arc::new(vec![sample; 4096]);
                buffers.lock().unwrap().push(Arc::downgrade(&data));
                if k == 3 {
                    send.send(()).unwrap();
                }
                data
            };
            let render = |k: u64| k as u8;
            let mut peak = 0;
            let mut publish = |k, file: Arc<Vec<u8>>| {
                let live = buffers.lock().unwrap().iter().filter_map(Weak::upgrade).map(|v| v.capacity()).sum::<usize>();
                peak = peak.max(live);
                published.push((k, file[0]));
                Ok(())
            };
            if bounded {
                ordered(&indices, 1, output, || true, render, encode, &mut publish)?;
            } else {
                let files = overlap(&indices, 1, || true, render, encode);
                for (k, file) in indices.into_iter().zip(files) {
                    publish(k, file)?;
                }
            }
            assert!(buffers.into_inner().unwrap().iter().all(|v| v.upgrade().is_none()));
            Ok((published, peak))
        };
        for format in [OutputFormat::PngSequence, OutputFormat::ExrSequence] {
            let output = large_output(format);
            let (baseline, full) = pool.install(|| measure(output, false))?;
            let (actual, bounded) = pool.install(|| measure(output, true))?;
            assert_eq!(actual, baseline);
            assert_eq!(actual, indices.map(|k| (k, k as u8)));
            assert!(bounded < full);
            eprintln!("{format:?} peak live result capacity in bytes, full {full}, bounded {bounded}");
        }
        Ok(())
    }

    #[test]
    fn cancelled_still_drain_stops_before_later_renders_even_after_device_loss() {
        use std::sync::Mutex;
        let indices = [2, 5, 7, 12, 15, 18, 23];
        let rendered = Mutex::new(Vec::new());
        let mut written = Vec::new();
        let result = ordered(
            &indices,
            1,
            large_output(OutputFormat::ExrSequence),
            || false,
            |k| rendered.lock().unwrap().push(k),
            |k, ()| k,
            |k, data| {
                if k == 5 {
                    return Err(ExportError::Cancelled);
                }
                written.push(data);
                Ok(())
            },
        );
        assert!(matches!(result, Err(ExportError::Cancelled)));
        assert_eq!(written, [indices[0]]);
        let rendered = rendered.into_inner().unwrap();
        assert!(rendered.contains(&5) && rendered.len() < indices.len());
    }

    #[test]
    fn sparse_frames_keep_their_names_and_errors_when_the_device_stops() -> std::result::Result<(), rayon::ThreadPoolBuildError> {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        let indices = [0, 3, 8, 9, 12, 20, 22];
        for workers in [1, 4] {
            let pool = rayon::ThreadPoolBuilder::new().num_threads(workers).build()?;
            for lose_gpu in [false, true] {
                let active = AtomicUsize::new(0);
                let available = AtomicBool::new(true);
                let actual = pool.install(|| {
                    overlap(
                        &indices,
                        2,
                        || available.load(Ordering::SeqCst),
                        |k| {
                            let n = active.fetch_add(1, Ordering::SeqCst) + 1;
                            if available.load(Ordering::SeqCst) {
                                assert!(n <= 2);
                            }
                            if k == 3 && lose_gpu {
                                available.store(false, Ordering::SeqCst);
                            }
                            active.fetch_sub(1, Ordering::SeqCst);
                            k + 40
                        },
                        |k, pixel| {
                            if k == 8 {
                                return Err(k);
                            }
                            Ok((crate::sequence_path("out_[###].png", k as i64 - 1), pixel))
                        },
                    )
                });
                assert_eq!(
                    actual,
                    [
                        Ok(("out_-01.png".into(), 40)),
                        Ok(("out_002.png".into(), 43)),
                        Err(8),
                        Ok(("out_008.png".into(), 49)),
                        Ok(("out_011.png".into(), 52)),
                        Ok(("out_019.png".into(), 60)),
                        Ok(("out_021.png".into(), 62)),
                    ]
                );
            }
        }
        Ok(())
    }

    #[test]
    fn parallel_exr_keeps_sample_order_and_reuses_the_render_only_at_matching_size() -> std::result::Result<(), rayon::ThreadPoolBuildError> {
        let pool = rayon::ThreadPoolBuilder::new().num_threads(3).build()?;
        let size = (257, 259);
        let mut img = crate::Image::new(size.0, size.1);
        for (i, p) in img.data.iter_mut().enumerate() {
            *p = [i as f32 / 1023.0, -1.0, 0.25, (i % 1024) as f32 / 1023.0];
        }
        let convert = |[r, g, b, a]: [f32; 4]| [r * a, g.max(0.0), b, a];
        for dims in [size, (255, 261)] {
            let expected = linear_pixels(img.clone(), dims, false, convert);
            let source = img.clone();
            let allocation = source.data.as_ptr();
            let actual = pool.install(|| linear_pixels(source, dims, true, convert));
            assert_eq!(actual, expected);
            if dims == size {
                assert_eq!(allocation, actual.as_ptr());
            }
        }
        Ok(())
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn exact_tiers_keep_hidden_rgb_and_propagate_short_writes() -> std::result::Result<(), Box<dyn std::error::Error>> {
        let (w, h) = (257, 19);
        let rgba: Vec<u8> = (0..w * h).flat_map(|i| [i as u8, (i / w) as u8, 123, if i % 3 == 0 { 0 } else { 213 }]).collect();
        let mut keys = std::collections::HashSet::from([Png::Fast.description(), Png::Level(1).description()]);
        for tier in ["draft", "balanced", "quality"] {
            let png = Png::parse(tier)?;
            assert!(keys.insert(png.description()));
            let mut buf = Vec::new();
            png.write(&mut buf, &rgba, w, h, ExtendedColorType::Rgba8)?;
            let decoded = image::load_from_memory(&buf)?.into_rgba8();
            assert_eq!(decoded.dimensions(), (w, h));
            assert_eq!(decoded.into_raw(), rgba);
            assert!(png.write(&mut [0; 12][..], &rgba, w, h, ExtendedColorType::Rgba8).is_err());
        }
        Ok(())
    }

    #[test]
    fn png_effort_preserves_odd_rgba16_and_rejects_out_of_range_levels() -> std::result::Result<(), Box<dyn std::error::Error>> {
        let (w, h) = (67, 33);
        let samples: Vec<u16> = (0..w * h).flat_map(|i| [(i % w) as u16, 65535, 32769, (i * 29) as u16]).collect();
        let data: Vec<u8> = samples.iter().flat_map(|v| v.to_ne_bytes()).collect();
        let encode = |level: &str| -> Result<Vec<u8>> {
            let mut buf = Vec::new();
            Png::parse(level)?.write(&mut buf, &data, w, h, ExtendedColorType::Rgba16)?;
            Ok(buf)
        };
        let stored = encode("0")?;
        let levels = ["0", "1", "9"];
        #[cfg(not(target_arch = "wasm32"))]
        let levels = levels.into_iter().chain(["draft", "balanced", "quality"]);
        for level in levels {
            let bytes = encode(level)?;
            let decoded = image::load_from_memory(&bytes)?.into_rgba16();
            assert_eq!(decoded.dimensions(), (w, h));
            assert_eq!(decoded.into_raw(), samples);
            if level != "0" {
                assert!(bytes.len() < stored.len());
            }
        }
        for bad in ["", "-1", "10", "fast"] {
            assert!(encode(bad).is_err());
        }
        Ok(())
    }
}
