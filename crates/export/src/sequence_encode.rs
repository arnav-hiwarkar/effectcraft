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
            _ => Err(ExportError::Unsupported("EFFECTCRAFT_PNG_LEVEL must be a digit from 0 to 9".into())),
        }
    }

    /// Keep default disk hits. An override must never pick up a differently compressed file.
    pub fn description(self) -> String {
        match self {
            Self::Fast => String::new(),
            Self::Level(n) => format!("PNG lossless level {n}"),
        }
    }

    pub fn write(self, file: impl std::io::Write, data: &[u8], w: u32, h: u32, ct: ExtendedColorType) -> Result<()> {
        let encoder = match self {
            Self::Fast => PngEncoder::new(file),
            // Filtering stored blocks costs time but cannot reduce their size.
            Self::Level(0) => PngEncoder::new_with_quality(file, CompressionType::Uncompressed, FilterType::NoFilter),
            Self::Level(n) => PngEncoder::new_with_quality(file, CompressionType::Level(n), FilterType::Adaptive),
        };
        encoder.write_image(data, w, h, ct).map_err(|e| ExportError::Encode(e.to_string()))
    }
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

/// A single encoded picture can have several destinations. Check between
/// them and before returning control to the next render batch. A failed
/// write must keep its I/O error even if a stop arrived during the call.
pub(crate) fn write_run(run: &[u64], stop: Option<&std::sync::atomic::AtomicBool>, mut write: impl FnMut(u64) -> Result<u64>) -> Result<u64> {
    let stopped = || stop.is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Relaxed));
    let mut written = 0;
    for &k in run {
        if stopped() {
            return Err(ExportError::Cancelled);
        }
        written += write(k)?;
    }
    if stopped() {
        return Err(ExportError::Cancelled);
    }
    Ok(written)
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
        img.data[0] = [0.0, 0.0, 0.0, 1.0]; // Opaque black.
        img.data[1] = [1.0, 0.5, 0.25, 0.0]; // Hidden color.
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
            let still = StillOutput { format, channels, size, quality: output.quality, png: Png::Fast, parallel: false };
            let encode = |parallel| -> Result<Vec<u8>> {
                let mut buf = std::io::Cursor::new(Vec::new());
                write_still(&cx, &mut buf, img.clone(), cx.comp().ok_or(ExportError::NoComp)?, StillOutput { parallel, ..still })?;
                Ok(buf.into_inner())
            };
            let packed = encode(true)?;
            assert!(encode(false)? == packed, "different bytes for {format:?} {channels:?}");
            if format == OutputFormat::PngSequence && channels == Channels::Alpha {
                // Both scheduling modes now bypass RGBA staging. Keep the
                // packed partial-draw writer as an independent reference.
                let px = img.packed(effectcraft_raster::Pack::Alpha);
                let mut reference = std::io::Cursor::new(Vec::new());
                crate::write_pixels(&cx, &mut reference, &px, still)?;
                assert!(packed == reference.into_inner(), "direct PNG differs from packed matte");
                let gray = image::load_from_memory(&packed)?.into_luma8();
                assert_eq!(gray.dimensions(), size);
                assert_eq!(&gray.as_raw()[..2], &[255, 0]);
                assert!(gray.as_raw().iter().zip(px.as_chunks::<4>().0.iter()).all(|(&v, p)| v == p[0]));
            }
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
    fn abort_drops_out_of_order_stills_and_preserves_a_failed_write() -> std::result::Result<(), Box<dyn std::error::Error>> {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::{Arc, Mutex, OnceLock, mpsc};

        let pool = rayon::ThreadPoolBuilder::new().num_threads(4).build()?;
        // The first picture serves a sparse hold. Frame 5 ends the first
        // batch, so a stop there must also prevent rendering frame 8.
        for (stop_at, fail) in [(0, false), (2, true), (5, false)] {
            let stop = AtomicBool::new(false);
            let rendered = Mutex::new(Vec::new());
            let mut attempts = Vec::new();
            let later = OnceLock::new();
            let (tx, rx) = mpsc::channel();
            let rx = Mutex::new(rx);
            let result = pool.install(|| {
                ordered(
                    &[0, 5, 8, 11],
                    1,
                    large_output(OutputFormat::ExrSequence),
                    || true,
                    |k| rendered.lock().unwrap().push(k),
                    |k, ()| {
                        if k == 0 {
                            rx.lock().unwrap().recv_timeout(std::time::Duration::from_secs(30)).unwrap();
                        }
                        let file = Arc::new(vec![k as u8; 4096]);
                        if k == 5 {
                            later.set(Arc::downgrade(&file)).unwrap();
                            tx.send(()).unwrap();
                        }
                        file
                    },
                    |k, file| {
                        let run = if k == 0 { &[0, 2][..] } else { std::slice::from_ref(&k) };
                        write_run(run, Some(&stop), |destination| {
                            attempts.push((destination, file[0]));
                            if destination == stop_at {
                                stop.store(true, Ordering::Relaxed);
                                if fail {
                                    return Err(ExportError::Io("disk full".into()));
                                }
                            }
                            Ok(file.len() as u64)
                        })?;
                        Ok(())
                    },
                )
            });
            if fail {
                assert!(matches!(result, Err(ExportError::Io(why)) if why == "disk full"));
            } else {
                assert!(matches!(result, Err(ExportError::Cancelled)));
            }
            let expected = [(0, 0), (2, 0), (5, 5)];
            assert_eq!(attempts, expected.into_iter().filter(|&(k, _)| k <= stop_at).collect::<Vec<_>>());
            assert!(rendered.into_inner().unwrap().iter().all(|&k| k <= 5));
            assert!(later.get().unwrap().upgrade().is_none());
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
        for level in ["0", "1", "9"] {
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
