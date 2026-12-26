// A single source, translated at each shutter sample. Each record is one
// uniform slot. The order and weight match ops::accumulate_warps.
struct Shift {
    origin: vec2<f32>,
    axes: vec2<u32>,
}

struct ShutterInput {
    opacity: f32,
    levels: f32,
    inv_levels: f32,
    weight: f32,
    clear_backdrop: u32,
    count: u32,
    preserve: u32,
    matte_kind: u32,
    bounds: vec4<u32>,
    shifts: array<Shift, 32>,
}

@group(1) @binding(0) var<uniform> shutter: ShutterInput;
@group(1) @binding(2) var matte_image: texture_2d<f32>;

fn shutter_pixel(pos: vec2<u32>) -> vec4<f32> {
    if (any(pos < shutter.bounds.xy) || any(pos >= shutter.bounds.zw)) {
        return vec4<f32>(0.0);
    }
    if (shutter.count == 1u) {
        let shift = shutter.shifts[0];
        return layer_pixel(pos, shift.origin, shift.axes);
    }
    // Include hidden RGB in every sample. Opacity, matte and coverage
    // belong to the accumulated picture, never to individual samples.
    var sum = vec4<f32>(0.0);
    for (var i = 0u; i < shutter.count; i++) {
        let shift = shutter.shifts[i];
        sum = sum + layer_pixel(pos, shift.origin, shift.axes) * shutter.weight;
    }
    return sum;
}

fn canvas_pixel(pos: vec2<u32>) -> vec4<f32> {
    var dst = vec4<f32>(0.0);
    if (shutter.clear_backdrop == 0u) {
        dst = textureLoad(frame, pos, 0);
    }
    var s = shutter_pixel(pos);
    if (shutter.matte_kind != 0u || shutter.preserve != 0u) {
        // Match the isolated Normal placement over transparent black.
        if (s.a <= 0.0) {
            s = vec4<f32>(0.0);
        } else {
            s = s + vec4<f32>(0.0) * (1.0 - s.a);
        }
        if (shutter.matte_kind != 0u) {
            let m = textureLoad(matte_image, pos, 0);
            var k = m.a;
            if (shutter.matte_kind >= 3u) {
                k = luma(m.rgb);
            }
            if (shutter.matte_kind == 2u || shutter.matte_kind == 4u) {
                k = 1.0 - k;
            }
            s *= clamp(k, 0.0, 1.0);
        }
        if (shutter.preserve != 0u) {
            s *= dst.a;
        }
    }
    if (!(s.a <= 0.0)) {
        s *= shutter.opacity;
        dst = s + dst * (1.0 - s.a);
    }
    return finish_canvas(dst, shutter.levels, shutter.inv_levels);
}
