use std::sync::atomic::{AtomicBool, Ordering};

use effectcraft_project::BitDepth;
use effectcraft_raster::yuv::{Codes420, Frame420, Planes, Yuv420};
use effectcraft_render::{Accelerator, Renderer};
use effectcraft_time::Tick;

use super::{Layout, PackedError, PackedFormat, PackedSubmission};
use crate::Gpu;
use crate::tests::{Pattern, Scene, gpu, opts};
use crate::yuv::tests::{assert_parity, ways};

// Diagnostic consumer only. Return every packed word for independent comparison
// after the ticket has released the producer buffer.
const DIAGNOSTIC: &str = r#"
@group(0) @binding(1) var<storage, read> src: array<u32>;
@group(0) @binding(2) var<storage, read_write> dst: array<u32>;

@compute @workgroup_size(64)
fn consume(@builtin(workgroup_id) id: vec3u, @builtin(num_workgroups) groups: vec3u, @builtin(local_invocation_index) lane: u32) {
    let start = (id.y * groups.x + id.x) * 64u + lane;
    for (var i = start; i < arrayLength(&src); i += groups.x * groups.y * 64u) {
        dst[i] = src[i];
    }
}
"#;

fn read_result(g: &Gpu, result: &wgpu::Buffer) -> Vec<u8> {
    let size = result.size();
    let staging = g.device().create_buffer(&wgpu::BufferDescriptor {
        label: Some("consumer diagnostic"),
        size,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut enc = g.device().create_command_encoder(&Default::default());
    enc.copy_buffer_to_buffer(result, 0, &staging, 0, size);
    g.ctx.submit_counted(enc, 1);
    g.ctx.read_buffer(&staging, size as usize, size as usize, 1).unwrap()
}

fn finish(g: &Gpu, ticket: &mut PackedSubmission<'_>) -> wgpu::Buffer {
    g.wait();
    let result = ticket.try_finish().unwrap().expect("completed consumer");
    assert!(matches!(ticket.try_finish(), Err(PackedError::AlreadyFinished)));
    result
}

fn format(scene: &Scene, conversion: Yuv420) -> PackedFormat {
    PackedFormat { width: scene.comp.width, height: scene.comp.height, conversion }
}

fn histogram<T: Copy + Into<usize>>(planes: &Planes<T>) -> Vec<u32> {
    let mut bins = vec![0; 3 * 1024];
    for (base, samples) in bins.chunks_mut(1024).zip([&planes.y, &planes.u, &planes.v]) {
        for &value in samples {
            base[value.into()] += 1;
        }
    }
    bins
}

#[test]
fn packed_consumer_matches_cpu_and_host_planes_without_a_final_readback() {
    let Some(g) = gpu() else { return };
    let cancel = AtomicBool::new(false);
    for (w, h) in [(96, 60), (97, 61)] {
        let mut s = Scene::new(BitDepth::Bpc8);
        s.comp.width = w;
        s.comp.height = h;
        *s.p.comp_mut(s.cid).unwrap() = s.comp.clone();
        let layer = s.solid([0.1, 0.4, 0.9], w - 32, h - 16);
        s.push(layer);
        let r = Renderer::new(&s.p, &Pattern, opts());
        let rgba = r.comp_frame_cpu(s.cid, Tick::ZERO);
        let bg = [0.8, 0.2, 0.3];
        for to in ways() {
            let layout = Layout::new(w, h, to, &g.device().limits()).unwrap();
            let reader = g.packed_consumer(format(&s, to), DIAGNOSTIC, layout.size()).unwrap();
            let counter = g.packed_histogram(format(&s, to)).unwrap();
            let before = g.ctx.transfer_stats();
            let mut ticket = g.submit_packed(&r, s.cid, Tick::ZERO, bg, &reader, &cancel).unwrap();
            let mut counts = g.submit_packed(&r, s.cid, Tick::ZERO, bg, &counter, &cancel).unwrap();
            let bins = finish(g, &mut counts);
            let result = finish(g, &mut ticket);
            assert_eq!(before.readbacks, g.ctx.transfer_stats().readbacks);

            let bytes = read_result(g, &result);
            let (frame, expected_bins) = if to.codes == Codes420::Ten {
                let planes = layout.read::<u16>(&bytes).unwrap();
                let bins = histogram(&planes);
                (Frame420::Bits10(planes), bins)
            } else {
                let planes = layout.read::<u8>(&bytes).unwrap();
                let bins = histogram(&planes);
                (Frame420::Bits8(planes), bins)
            };
            assert_eq!(read_result(g, &bins), bytemuck::cast_slice::<u32, u8>(&expected_bins));
            let host = g.comp_frame_yuv420(&r, s.cid, Tick::ZERO, bg, to).unwrap().finish().unwrap();
            assert_eq!(frame, host);
            assert_parity(g, &frame, &to.over(&rgba, bg), 0.006, "resident consumer");
        }
    }
}

#[test]
fn completed_inputs_stay_exclusive_until_release_and_trim_invalidates_both_sides() {
    let Some(g) = gpu() else { return };
    g.wait();
    let s = Scene::new(BitDepth::Bpc8);
    let r = Renderer::new(&s.p, &Pattern, opts());
    let cancel = AtomicBool::new(false);
    let reader = g.packed_histogram(format(&s, Default::default())).unwrap();
    let submit = |bg| g.submit_packed(&r, s.cid, Tick::ZERO, bg, &reader, &cancel);
    let mut tickets: Vec<_> = (0..crate::yuv::SLOTS).map(|i| submit([0.2 * i as f32; 3]).unwrap()).collect();
    g.wait();
    assert!(matches!(submit([0.5; 3]), Err(PackedError::Busy)));
    let mut last = tickets.pop().unwrap();
    let storage = last.flight.as_ref().unwrap().buffers.output.storage.clone();
    let first_result = finish(g, &mut last);
    let mut next = submit([1.0; 3]).unwrap();
    assert_eq!(next.flight.as_ref().unwrap().buffers.output.storage, storage);
    let next_result = finish(g, &mut next);
    assert_ne!(read_result(g, &first_result), read_result(g, &next_result));
    let pipe = g.ctx.yuv_pipe().unwrap();
    pipe.trim();
    assert!(matches!(submit([0.1; 3]), Err(PackedError::StaleGeneration)));
    for mut ticket in tickets {
        assert!(matches!(ticket.try_finish(), Err(PackedError::StaleGeneration)));
    }
    assert!(pipe.pool.lock().unwrap().free.is_empty());
}

#[test]
fn wrong_context_size_cancellation_and_device_loss_cannot_deliver_results() {
    let Some(other) = gpu() else { return };
    let g = Gpu::try_headless().unwrap();
    let s = Scene::new(BitDepth::Bpc8);
    let r = Renderer::new(&s.p, &Pattern, opts());
    let cancel = AtomicBool::new(false);
    let live = AtomicBool::new(false);
    let format = format(&s, Default::default());
    let reader = g.packed_histogram(format).unwrap();
    let wrong = g.packed_histogram(PackedFormat { width: format.width + 1, ..format }).unwrap();
    let bg = [0.2; 3];
    assert!(matches!(other.submit_packed(&r, s.cid, Tick::ZERO, bg, &reader, &live), Err(PackedError::WrongContext)));
    assert!(matches!(g.submit_packed(&r, s.cid, Tick::ZERO, bg, &wrong, &live), Err(PackedError::Unsupported)));
    let discarded = g.submit_packed(&r, s.cid, Tick::ZERO, bg, &reader, &live).unwrap();
    drop(discarded);
    g.wait();
    let pipe = g.ctx.yuv_pipe().unwrap();
    assert_eq!(pipe.bytes(), 0, "abandonment must release the credit without recycling the buffers");
    let mut abandoned = g.submit_packed(&r, s.cid, Tick::ZERO, bg, &reader, &cancel).unwrap();
    let mut independent = g.submit_packed(&r, s.cid, Tick::ZERO, bg, &reader, &live).unwrap();
    cancel.store(true, Ordering::Release);
    assert!(matches!(abandoned.try_finish(), Err(PackedError::Cancelled)));
    assert!(matches!(g.submit_packed(&r, s.cid, Tick::ZERO, bg, &reader, &cancel), Err(PackedError::Cancelled)));
    drop(finish(&g, &mut independent));
    let mut lost = g.submit_packed(&r, s.cid, Tick::ZERO, bg, &reader, &live).unwrap();
    g.context().device_failure_notifier()("lost during packed GPU consumption".into());
    assert!(matches!(lost.try_finish(), Err(PackedError::Device(_))));
    assert!(matches!(g.submit_packed(&r, s.cid, Tick::ZERO, bg, &reader, &live), Err(PackedError::Device(_))));
    assert!(g.ctx.yuv_pipe().unwrap().pool.lock().unwrap().free.is_empty());
}

// Only the matching word count leaves the device. The reference comes from the
// independent CPU surface writer, including the UV order and P010 low bits.
fn compare_surface(device: &wgpu::Device, enc: &mut wgpu::CommandEncoder, src: &wgpu::Buffer, expected: &[u8]) -> wgpu::Buffer {
    use wgpu::util::DeviceExt;
    assert_eq!(src.usage(), wgpu::BufferUsages::STORAGE);
    assert_eq!(src.size(), expected.len() as u64);
    let reference =
        device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("CPU surface"), contents: expected, usage: wgpu::BufferUsages::STORAGE });
    let matched = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("matching surface words"),
        size: 4,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
        mapped_at_creation: false,
    });
    let shader = r#"
        @group(0) @binding(0) var<storage, read> src: array<u32>;
        @group(0) @binding(1) var<storage, read> golden: array<u32>;
        @group(0) @binding(2) var<storage, read_write> matched: atomic<u32>;
        @compute @workgroup_size(64)
        fn compare(@builtin(global_invocation_id) id: vec3u) {
            if id.x < arrayLength(&src) && src[id.x] == golden[id.x] {
                atomicAdd(&matched, 1u);
            }
        }
    "#;
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: None, source: wgpu::ShaderSource::Wgsl(shader.into()) });
    let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
        label: None,
        layout: None,
        module: &module,
        entry_point: Some("compare"),
        compilation_options: Default::default(),
        cache: None,
    });
    let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: None,
        layout: &pipeline.get_bind_group_layout(0),
        entries: &[
            wgpu::BindGroupEntry { binding: 0, resource: src.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 1, resource: reference.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 2, resource: matched.as_entire_binding() },
        ],
    });
    let mut pass = enc.begin_compute_pass(&wgpu::ComputePassDescriptor { label: None, timestamp_writes: None });
    pass.set_pipeline(&pipeline);
    pass.set_bind_group(0, &group, &[]);
    pass.dispatch_workgroups((src.size() / 4).div_ceil(64) as u32, 1, 1);
    drop(pass);
    matched
}

#[test]
fn device_surface_matches_cpu_words_without_mapping_the_frame() {
    use effectcraft_raster::yuv::surface::{Colour, Format, Plane, Surface};
    let Some(g) = gpu() else { return };
    let cancel = AtomicBool::new(false);
    let bg = [0.125, 0.25, 0.5];
    for (width, format) in [(68, Format::Nv12 { dither: false }), (68, Format::Nv12 { dither: true }), (66, Format::P010Le)] {
        let height = 34;
        let mut s = Scene::new(BitDepth::Bpc32);
        s.comp.width = width;
        s.comp.height = height;
        *s.p.comp_mut(s.cid).unwrap() = s.comp.clone();
        let mut card = s.solid([0.75, 0.5, 0.25], 24, 12);
        card.switches.sampling = effectcraft_project::Sampling::Bilinear;
        s.push(card);
        let r = Renderer::new(&s.p, &Pattern, opts());
        let rgba = r.comp_frame_cpu(s.cid, Tick::ZERO);
        let stride = width as usize * if format == Format::P010Le { 2 } else { 1 };
        let len = stride * height as usize;
        let mut expected = vec![0; len + len / 2];
        let (y, uv) = expected.split_at_mut(len);
        Surface { format, colour: Colour::BT709_LIMITED, width, height, y: Plane { bytes: y, stride }, uv: Plane { bytes: uv, stride } }
            .write_over(&rgba, bg)
            .unwrap();
        let before = g.ctx.transfer_stats();
        let traffic = g.ctx.packed_movie_traffic();
        let ticket = g.submit_device_surface(&r, s.cid, Tick::ZERO, bg, format, &cancel).unwrap();
        assert!(ticket.fused());
        let mut fence = ticket.consume_fenced(g, (width, height), format, |device, enc, src| compare_surface(device, enc, src, &expected)).unwrap();
        g.wait();
        let result = fence.try_finish().unwrap().expect("completed consumer");
        assert!(matches!(fence.try_finish(), Err(PackedError::AlreadyFinished)));
        assert_eq!(before.readbacks, g.ctx.transfer_stats().readbacks);
        let after = g.ctx.packed_movie_traffic();
        assert_eq!(traffic.map_requests, after.map_requests);
        assert_eq!(after.device_surface.storage_writes - traffic.device_surface.storage_writes, expected.len() as u64);
        assert_eq!(after.device_surface.copy_bytes(), traffic.device_surface.copy_bytes());
        assert_eq!(read_result(g, &result), ((expected.len() / 4) as u32).to_le_bytes(), "{format:?}");
    }
}

#[test]
fn device_surface_declines_invalid_consumers_before_recording() {
    use effectcraft_raster::yuv::surface::Format;
    let Some(other) = gpu() else { return };
    let g = Gpu::try_headless().unwrap();
    let mut s = Scene::new(BitDepth::Bpc8);
    let size = (68, 34);
    s.comp.width = size.0;
    s.comp.height = size.1;
    *s.p.comp_mut(s.cid).unwrap() = s.comp.clone();
    let r = Renderer::new(&s.p, &Pattern, opts());
    let cancel = AtomicBool::new(false);
    let format = Format::Nv12 { dither: false };
    let submit = || g.submit_device_surface(&r, s.cid, Tick::ZERO, [0.0; 3], format, &cancel).unwrap();
    fn reject(_: &wgpu::Device, _: &mut wgpu::CommandEncoder, _: &wgpu::Buffer) {
        panic!("invalid consumer ran");
    }
    assert_eq!(submit().consume(other, size, format, reject), Err(PackedError::WrongContext));
    assert_eq!(submit().consume(&g, (34, 68), format, reject), Err(PackedError::Unsupported));
    assert_eq!(submit().consume(&g, size, Format::Nv12 { dither: true }, reject), Err(PackedError::Unsupported));
    g.wait();
    assert_eq!(submit().consume(&g, size, Format::P010Le, reject), Err(PackedError::Unsupported));
    let stale = submit();
    g.ctx.yuv_pipe().unwrap().trim();
    assert_eq!(stale.consume(&g, size, format, reject), Err(PackedError::StaleGeneration));
    let cancelled = submit();
    cancel.store(true, Ordering::Release);
    assert_eq!(cancelled.consume(&g, size, format, reject), Err(PackedError::Cancelled));
}

#[test]
fn device_surface_completion_cannot_publish_a_discarded_result() {
    use effectcraft_raster::yuv::surface::Format;
    if gpu().is_none() {
        return;
    }
    let g = Gpu::try_headless().unwrap();
    let mut s = Scene::new(BitDepth::Bpc8);
    let size = (68, 34);
    s.comp.width = size.0;
    s.comp.height = size.1;
    *s.p.comp_mut(s.cid).unwrap() = s.comp.clone();
    let r = Renderer::new(&s.p, &Pattern, opts());
    let format = Format::Nv12 { dither: false };
    let cancel = AtomicBool::new(false);
    let queue = || {
        let ticket = g.submit_device_surface(&r, s.cid, Tick::ZERO, [0.0; 3], format, &cancel).unwrap();
        ticket.consume_fenced(&g, size, format, |_, _, src| src.size()).unwrap()
    };
    drop(queue());
    g.wait();
    let pipe = g.ctx.yuv_pipe().unwrap();
    assert_eq!(pipe.bytes(), 0, "abandoned storage must be released without recycling");

    let mut stale = queue();
    g.wait();
    pipe.trim();
    assert_eq!(stale.try_finish(), Err(PackedError::StaleGeneration));
    assert_eq!(stale.try_finish(), Err(PackedError::AlreadyFinished));

    let mut cancelled = queue();
    cancel.store(true, Ordering::Release);
    assert_eq!(cancelled.try_finish(), Err(PackedError::Cancelled));
    g.wait();
    assert_eq!(cancelled.try_finish(), Err(PackedError::AlreadyFinished));
    assert_eq!(pipe.bytes(), 0);

    cancel.store(false, Ordering::Release);
    let mut lost = queue();
    g.wait();
    g.context().device_failure_notifier()("lost before surface delivery".into());
    assert!(matches!(lost.try_finish(), Err(PackedError::Device(_))));
}

#[test]
fn compiled_surface_consumer_recycles_only_after_delivery() {
    use effectcraft_raster::yuv::surface::Format;
    let Some(g) = gpu() else { return };
    let isolated = Gpu::from_context(g.ctx.without_kernel("pointwise"));
    let g = &isolated;
    let shader = r#"
        @group(0) @binding(1) var<storage, read> src: array<u32>;
        @group(0) @binding(2) var<storage, read_write> edges: array<u32>;
        @compute @workgroup_size(1)
        fn consume(@builtin(global_invocation_id) id: vec3u) {
            if all(id == vec3u(0u)) {
                edges[0] = src[0];
                edges[1] = src[arrayLength(&src) - 1u];
            }
        }
    "#;
    let cancel = AtomicBool::new(false);
    for (width, format) in [(68, Format::Nv12 { dither: false }), (66, Format::P010Le)] {
        let mut s = Scene::new(BitDepth::Bpc32);
        s.comp.width = width;
        s.comp.height = 34;
        *s.p.comp_mut(s.cid).unwrap() = s.comp.clone();
        let r = Renderer::new(&s.p, &Pattern, opts());
        let reader = g.surface_consumer((width, 34), format, shader, 8).unwrap();
        let submit = |bg| g.submit_packed(&r, s.cid, Tick::ZERO, bg, &reader, &cancel).unwrap();
        let storage = |ticket: &PackedSubmission<'_>| ticket.flight.as_ref().unwrap().buffers.output.storage.clone();
        let before = g.ctx.packed_movie_traffic();
        let mut first = submit([0.0; 3]);
        let input = storage(&first);
        g.wait();
        let mut second = submit([1.0; 3]);
        assert_ne!(input, storage(&second));
        let black = finish(g, &mut first);
        let mut third = submit([1.0, 0.0, 0.0]);
        assert_eq!(input, storage(&third));
        let white = finish(g, &mut second);
        let red = finish(g, &mut third);
        let after = g.ctx.packed_movie_traffic();
        assert_eq!(after.device_surface.frames - before.device_surface.frames, 3);
        assert_eq!(after.map_requests, before.map_requests);
        assert_eq!(after.copy_bytes(), before.copy_bytes());
        let black = read_result(g, &black);
        let white = read_result(g, &white);
        let red = read_result(g, &red);
        assert_ne!(black[..4], white[..4]);
        assert_eq!(black[4..], white[4..]);
        assert_ne!(black[4..], red[4..]);
    }
}

#[test]
fn sparse_device_surface_matches_a_fresh_pack_and_replays_the_consumer_on_hold() {
    use crate::tests::v3;
    use effectcraft_keyframe::Keyframe;
    use effectcraft_raster::yuv::surface::Format;
    use effectcraft_render::{Backend, LayerCache, RenderOpts};
    let Some(g) = gpu() else { return };
    let mut ctx = g.ctx.without_kernel("pointwise");
    ctx.damage = Some(Default::default());
    let tiled = Gpu::from_context(ctx);
    let mut s = Scene::new(BitDepth::Bpc32);
    s.comp.width = 100;
    s.comp.height = 62;
    *s.p.comp_mut(s.cid).unwrap() = s.comp.clone();
    let mut card = s.solid([0.95, 0.32, 0.14], 5, 5);
    let moved = Tick::from_seconds_f64(0.5);
    card.props.prop_mut("transform/position").unwrap().keys = vec![Keyframe::new(Tick::ZERO, v3(72.5, 55.5)), Keyframe::new(moved, v3(96.5, 60.5))];
    s.push(card);
    let cache = LayerCache::new(8 << 20);
    let mut r = Renderer::new(&s.p, &Pattern, RenderOpts { backend: Backend::Gpu, motion_blur: false, ..Default::default() });
    r.cache = Some(&cache);
    let cancel = AtomicBool::new(false);
    for format in [Format::Nv12 { dither: true }, Format::P010Le] {
        tiled.ctx.clear_uploads();
        let bytes = 100 * 62 * 3 / if format == Format::P010Le { 1 } else { 2 };
        let reader = tiled.surface_consumer((100, 62), format, DIAGNOSTIC, bytes).unwrap();
        let render = |time| {
            let mut ticket = tiled.submit_packed(&r, s.cid, time, [0.1, 0.4, 0.6], &reader, &cancel).unwrap();
            let result = finish(&tiled, &mut ticket);
            read_result(&tiled, &result)
        };
        let first = render(Tick::ZERO);
        let before = tiled.ctx.packed_movie_traffic();
        let second = render(moved);
        let after = tiled.ctx.packed_movie_traffic();
        assert_ne!(first, second);
        let written = after.device_surface.storage_writes - before.device_surface.storage_writes;
        assert!(written > 0 && written < bytes);
        assert_eq!(second, render(moved));
        assert_eq!(after.submissions, tiled.ctx.packed_movie_traffic().submissions);
        // Trimming also invalidates compiled consumers. Recompile the
        // reference pass so no allocation or frame history can survive.
        tiled.ctx.clear_uploads();
        let fresh = tiled.surface_consumer((100, 62), format, DIAGNOSTIC, bytes).unwrap();
        let mut ticket = tiled.submit_packed(&r, s.cid, moved, [0.1, 0.4, 0.6], &fresh, &cancel).unwrap();
        let reference = finish(&tiled, &mut ticket);
        assert_eq!(second, read_result(&tiled, &reference));
    }
}
