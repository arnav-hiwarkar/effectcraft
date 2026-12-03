//! Movie exports pinned byte for byte: a comp longer than one render batch, with a rotating
//! stroked ring (mostly transparent, bilinear), a fading half-transparent solid at a fractional
//! position and a Screen-mode shape, in 8 bpc. The comp is at most four macroblock rows high,
//! so the H.264 encoder writes one slice per frame on any number of cores. The hashes are those of the files written before
//! frames rendered while the previous batch encoded, before transparent source tiles were
//! skipped and before blended pixels were quantised as they were drawn: those changes must not
//! move a single byte.

use effectcraft_color::{BlendMode, Label};
use effectcraft_export::render_queue::{Channels, OutputFormat, OutputModule, RenderSettings, TimeSpan, WebmVideoCodec};
use effectcraft_export::{Job, Sink, export};
use effectcraft_keyframe::{Keyframe, Value};
use effectcraft_project::build::{self, Ids};
use effectcraft_project::{Comp, ItemId, ItemKind, LayerSource, Project, Solid};
use effectcraft_render::NoFootage;
use effectcraft_time::{FrameRate, Tick};

fn fnv1a(data: &[u8]) -> u64 {
    data.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &b| (h ^ b as u64).wrapping_mul(0x100_0000_01b3))
}

fn project() -> (Project, ItemId) {
    let mut p = Project::default();
    let mut comp = Comp::new(160, 64, FrameRate::new(30, 1), Tick::from_seconds_f64(2.0));
    comp.background = [0.05, 0.1, 0.3];
    let t = Tick::from_seconds_f64;

    let sid = p.add_item("Half", Label::Red, None, ItemKind::Solid(Solid { color: [0.9, 0.5, 0.1], width: 70, height: 40, pixel_aspect: 1.0 }));
    let mut solid = build::layer(&mut p, &comp, "Half", LayerSource::Solid { item: sid }, (70, 40), None);
    if let Some(pr) = solid.props.prop_mut("transform/position") {
        pr.value = Value::Vec3([60.25, 36.5, 0.0]);
    }
    if let Some(pr) = solid.props.prop_mut("transform/opacity") {
        pr.keys = vec![Keyframe::new(t(0.0), Value::Scalar(20.0)), Keyframe::new(t(2.0), Value::Scalar(70.0))];
    }

    let mut ring = build::layer(&mut p, &comp, "Ring", LayerSource::Shape, (160, 64), None);
    let mut box_ = build::layer(&mut p, &comp, "Box", LayerSource::Shape, (160, 64), None);
    let mut next = p.next_id;
    {
        let mut ids = Ids(&mut next);
        let e = build::shape_ellipse(&mut ids, [56.0, 56.0], [0.0, 0.0]);
        let s = build::shape_stroke(&mut ids, [0.3, 0.8, 1.0, 1.0], 3.0);
        let g = build::shape_group(&mut ids, "Ring", vec![e, s]);
        if let Some(c) = ring.props.sub_mut("contents") {
            c.children.push(g.into());
        }
        let r = build::shape_rect(&mut ids, [30.0, 20.0], [25.0, -10.0], 4.0);
        let f = build::shape_fill(&mut ids, [0.2, 1.0, 0.4, 0.8]);
        let g = build::shape_group(&mut ids, "Box", vec![r, f]);
        if let Some(c) = box_.props.sub_mut("contents") {
            c.children.push(g.into());
        }
    }
    p.next_id = next;
    if let Some(pr) = ring.props.prop_mut("transform/rotation") {
        pr.keys = vec![Keyframe::new(t(0.0), Value::Scalar(0.0)), Keyframe::new(t(2.0), Value::Scalar(130.0))];
    }
    if let Some(pr) = box_.props.prop_mut("transform/position") {
        pr.keys = vec![Keyframe::new(t(0.0), Value::Vec3([70.0, 30.0, 0.0])), Keyframe::new(t(2.0), Value::Vec3([95.5, 38.25, 0.0]))];
    }
    box_.blend_mode = BlendMode::Screen;

    comp.layers = vec![box_, ring, solid].into();
    let cid = p.add_item("Comp 1", Label::Sandstone, None, ItemKind::Comp(comp.into()));
    (p, cid)
}

fn export_bytes(format: OutputFormat, name: &str) -> Vec<u8> {
    export_module(&OutputModule::for_format(format), name)
}

fn export_module(om: &OutputModule, name: &str) -> Vec<u8> {
    let (p, cid) = project();
    let settings = RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() };
    let out = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let file = out.clone();
    let sink: &Sink = &move |_: &str, data: Vec<u8>| *file.lock().unwrap() = data;
    let job = Job {
        project: &p,
        footage: &NoFootage,
        expr: None,
        accel: None,
        comp: cid,
        settings: &settings,
        output: om,
        path: name,
        sink: Some(sink),
        options: Default::default(),
        nested_switches: true,
    };
    let r = export(&job, &mut |_| true).expect("export");
    assert_eq!(r.frames, 60);
    std::mem::take(&mut *out.lock().unwrap())
}

#[test]
fn h264_movie_bytes_are_pinned() {
    let data = export_bytes(OutputFormat::H264, "/out/pinned.mp4");
    // The shared encoder revision includes craft-video's later motion-search work (four-axis
    // sub-pel refinement and gating 16x8/8x16 searches on the 8x8 result). The app's encoder
    // configuration and input path are unchanged, but its coded decisions and output bytes differ
    // from the earlier craft-video pin. craft-video pins those decisions and checks bit-exact
    // decoding against its reconstruction with FFmpeg/ffprobe oracles.
    assert_eq!((data.len(), fnv1a(&data)), (102_462, 9_984_203_720_367_148_918), "H.264 MP4");
}

#[test]
fn prores_movie_bytes_are_pinned() {
    let data = export_bytes(OutputFormat::ProRes, "/out/pinned.mov");
    // The `nclc` colr atom (#2801) adds exactly 18 bytes; the frames don't move.
    assert_eq!((data.len(), fnv1a(&data)), (270_112, 2_693_123_490_992_200_481), "ProRes MOV");
}

/// One EBML element at `at`: (id, body start, body end).
fn element(d: &[u8], at: usize) -> (u32, usize, usize) {
    let id_len = d[at].leading_zeros() as usize + 1;
    let id = d[at..at + id_len].iter().fold(0u32, |a, &b| (a << 8) | u32::from(b));
    let s = at + id_len;
    let size_len = d[s].leading_zeros() as usize + 1;
    let size = d[s..s + size_len].iter().fold(0u64, |a, &b| (a << 8) | u64::from(b)) & ((1u64 << (7 * size_len)) - 1);
    let body = s + size_len;
    (id, body, (body + size as usize).min(d.len()))
}

/// A WebM's blocks in file order, each as its absolute time and its bytes with the time relative
/// to its Cluster zeroed: the coded streams, whatever the Cluster layout.
fn webm_blocks(d: &[u8]) -> Vec<(i64, Vec<u8>)> {
    let (_, _, header_end) = element(d, 0);
    let (_, mut at, segment_end) = element(d, header_end);
    let mut out = vec![];
    while at < segment_end {
        let (id, body, end) = element(d, at);
        let mut c = if id == 0x1F43_B675 { body } else { end };
        let mut base = 0i64;
        while c < end {
            let (cid, cbody, cend) = element(d, c);
            if cid == 0xE7 {
                base = d[cbody..cend].iter().fold(0i64, |a, &b| (a << 8) | i64::from(b));
            } else {
                // A SimpleBlock, or a BlockGroup whose first child is its Block; after the
                // one-byte track number comes the 16-bit time relative to the Cluster.
                let block = if cid == 0xA0 { element(d, cbody).1 } else { cbody };
                let rel = i16::from_be_bytes([d[block + 1], d[block + 2]]);
                let mut bytes = d[c..cend].to_vec();
                bytes[block + 1 - c..block + 3 - c].fill(0);
                out.push((base + i64::from(rel), bytes));
            }
            c = cend;
        }
        at = end;
    }
    out
}

/// WebM writes one Cluster per render batch, and each batch encodes while the next one renders:
/// the coded streams must not depend on the batch size (frames per batch follow the threads).
#[test]
fn webm_streams_do_not_depend_on_the_batch_size() {
    let vp9 = OutputModule { channels: Channels::Rgba, ..OutputModule::for_format(OutputFormat::WebM) };
    let av1 = OutputModule { webm_codec: WebmVideoCodec::Av1, ..OutputModule::for_format(OutputFormat::WebM) };
    for (om, name) in [(vp9, "/out/batch-vp9.webm"), (av1, "/out/batch-av1.webm")] {
        let [two, three] = [2, 3].map(|n| rayon::ThreadPoolBuilder::new().num_threads(n).build().unwrap().install(|| export_module(&om, name)));
        assert!(two != three, "{name}: a Cluster per batch");
        let blocks = webm_blocks(&two);
        assert!(blocks.len() >= 60, "{name}: {} blocks", blocks.len());
        assert!(blocks == webm_blocks(&three), "{name}: the streams moved with the batch size");
    }
}
