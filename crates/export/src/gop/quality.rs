//! Compare video payloads without container overhead or audio.

use super::{Cx, Gops, Restart, Result};
use crate::encode::{Codes, VideoEncoder, encode_gop_frame};
use crate::hevc_av1::{Av1, Hevc, hevc_config};
use craft_video::{av1, hevc, vp9};
use effectcraft_project::{
    Comp,
    render_queue::{OutputFormat, OutputModule, RateControlMode, WebmVideoCodec},
};
use effectcraft_project::{ItemKind, Project, render_queue::RenderSettings};
use effectcraft_render::{NoFootage, passes::block_on};
use effectcraft_time::FrameRate;

const W: u32 = 64;
const H: u32 = 48;
const N: u64 = 48;
const FPS: FrameRate = FrameRate::FPS_25;

// A moving grey ramp with stronger grain in the second half.
fn pixels(k: u64) -> Vec<u8> {
    let mut seed = k as u32 + 1;
    (0..W * H)
        .flat_map(|i| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let grain = if k < N / 2 { 32 } else { 48 };
            let grey = (40 + (i % W + k as u32) % W * 2 + i / W + (seed >> 24) * grain / 256 - grain / 2) as u8;
            [grey, grey, grey, 255]
        })
        .collect()
}

fn packets<E: Restart + Send>(
    cx: &Cx<'_>,
    serial: bool,
    make: impl Fn() -> Result<E>,
    encode: impl Fn(&mut E, &[u8], u64) -> Result<(Vec<u8>, usize)> + Sync,
) -> Vec<Vec<u8>> {
    if serial {
        let mut enc = make().unwrap();
        return (0..N).map(|k| encode(&mut enc, &pixels(k), k).unwrap().0).collect();
    }
    let mut gops = Gops::new(cx, cx.output.keyframe_interval, W, H, N, make).unwrap();
    block_on(gops.batch(cx, 0..N, async |ks: Vec<u64>| ks.iter().map(|k| std::sync::Arc::new(pixels(*k))).collect(), encode)).unwrap()
}

fn measure(output: &OutputModule, serial: bool) -> (f64, f64) {
    let mut project = Project::default();
    let comp = Comp::new(W, H, FPS, FPS.tick_of(N as i64));
    let id = project.add_item("Comp", effectcraft_color::Label::Sandstone, None, ItemKind::Comp(comp.into()));
    let job = crate::Job {
        project: &project,
        footage: &NoFootage,
        expr: None,
        accel: None,
        comp: id,
        settings: &RenderSettings::default(),
        output,
        path: "video",
        sink: None,
        nested_switches: true,
        options: Default::default(),
    };
    let cx = Cx::new(&job);
    let codes = Codes { primaries: 1, transfer: 1, matrix: 1 };
    let data = if output.format == OutputFormat::WebM {
        let cfg = vp9::EncoderConfig {
            width: W,
            height: H,
            frame_rate: FPS.as_f64(),
            target_kbps: Some(output.bitrate_kbps),
            keyframe_interval: output.keyframe_interval,
            ..Default::default()
        };
        packets(
            &cx,
            serial,
            || Ok((vp9::Vp9Encoder::new(cfg.clone()), None)),
            |enc, px, _| {
                let (y, u, v) = vp9::rgba_to_yuv420(px, W, H, false);
                let p = enc.0.encode_frame(&y, &u, &v, false);
                let len = p.data.len();
                Ok((p.data, len))
            },
        )
    } else {
        packets(
            &cx,
            serial,
            || -> Result<Box<dyn VideoEncoder>> {
                Ok(if output.format == OutputFormat::Hevc {
                    Box::new(Hevc::new(W, H, FPS, output, codes, N, None)?)
                } else {
                    Box::new(Av1::new(W, H, FPS, output, codes)?)
                })
            },
            |enc, px, k| encode_gop_frame(enc.as_mut(), px, k).map(|(p, len)| (p.data, len)),
        )
    };
    let kbps = data.iter().map(Vec::len).sum::<usize>() as f64 * 8. * FPS.as_f64() / N as f64 / 1000.;
    let mut luma = Vec::new();
    match output.format {
        OutputFormat::Hevc => {
            let enc = hevc::Encoder::new(hevc_config(W, H, FPS, output)).unwrap();
            let mut dec = hevc::decode::Decoder::from_hvcc(&enc.hvcc()).unwrap();
            let mut pics = Vec::new();
            for (k, p) in data.iter().enumerate() {
                pics.extend(dec.decode(p, k as i64).unwrap());
            }
            pics.extend(dec.flush());
            for p in pics {
                luma.push(crop(p.y.as_u8().unwrap(), p.y_stride));
            }
        }
        OutputFormat::Av1 => {
            let mut dec = av1::decode::Decoder::with_threads(1);
            for p in data {
                for pic in dec.decode(&p).unwrap() {
                    luma.push(pic.planes[0].clone());
                }
            }
        }
        _ => {
            let mut dec = vp9::decode::Decoder::with_threads(1);
            for (k, p) in data.iter().enumerate() {
                for pic in dec.decode(p, k as i64).unwrap() {
                    luma.push(crop(pic.y.as_u8().unwrap(), pic.y_stride));
                }
            }
        }
    }
    assert_eq!(luma.len() as u64, N);
    let mut sse = 0.;
    for (k, got) in luma.into_iter().enumerate() {
        let (want, _, _) = vp9::rgba_to_yuv420(&pixels(k as u64), W, H, false);
        assert_eq!(want.len(), got.len());
        sse += want.iter().zip(got).map(|(&x, y)| (f64::from(x) - f64::from(y)).powi(2)).sum::<f64>();
    }
    (kbps, 10. * (255. * 255. * f64::from(W * H) * N as f64 / sse).log10())
}

fn crop(y: &[u8], stride: usize) -> Vec<u16> {
    y.chunks(stride).take(H as usize).flat_map(|row| row[..W as usize].iter().copied().map(u16::from)).collect()
}

#[test]
fn tracks_bitrate_and_serial_psnr_across_a_change_in_complexity() {
    for format in [OutputFormat::Hevc, OutputFormat::Av1, OutputFormat::WebM] {
        let mut om = OutputModule::for_format(format);
        om.codec.rate_control = RateControlMode::Bitrate;
        om.codec.profile = effectcraft_project::render_queue::CodecProfile::Main;
        om.webm_codec = WebmVideoCodec::Vp9;
        om.webm_bitrate = true;
        om.keyframe_interval = 6;
        om.bitrate_kbps = 90;
        let (rate, db) = measure(&om, false);
        assert!((rate / f64::from(om.bitrate_kbps) - 1.).abs() < 0.12, "{format:?}: {rate} kbps");
        // Interpolate between measured serial rates bracketing our payload.
        let mut serial = |kbps| {
            om.bitrate_kbps = kbps;
            measure(&om, true)
        };
        let (mut low, mut a) = serial((rate * 0.8) as u32);
        let (mut high, mut b) = serial((rate * 1.2) as u32);
        // Frequent key pictures can make the serial encoder overshoot.
        if low > rate {
            (low, a) = serial(50);
        }
        if high < rate {
            (high, b) = serial((rate * 1.6) as u32);
        }
        assert!((low..=high).contains(&rate), "{format:?}: {rate} outside {low}..{high}");
        let reference = a + (b - a) * (rate - low) / (high - low);
        assert!(db > 29. && db >= reference - 0.75, "{format:?} at {rate} kbps: {db} dB vs serial {reference} dB");
    }
}
