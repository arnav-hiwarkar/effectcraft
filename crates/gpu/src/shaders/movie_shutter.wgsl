struct ShutterInput {
    opacity: f32,
    levels: f32,
    inv_levels: f32,
    weight: f32,
    // Bit 0 clears the backdrop. Bit i>0 reuses sample i-1 at sample i.
    flags: u32,
    count: u32,
    preserve: u32,
    matte_kind: u32,
    bounds: vec4<u32>,
    matte_bounds: vec4<u32>,
    shifts: array<Shift, 32>,
}

@group(1) @binding(0) var<uniform> shutter: ShutterInput;
@group(1) @binding(2) var matte_image: texture_2d<f32>;

fn shutter_pixel(pos: vec2<u32>) -> vec4<f32> {
    if (any(pos < shutter.bounds.xy) || any(pos >= shutter.bounds.zw)) {
        return vec4<f32>(0.0);
    }
    var colour = shutter_sample(pos, shutter.shifts[0]);
    // A shutter can have a single visible pose and additional misses.
    // Only an actual one-sample placement bypasses weighted accumulation.
    if (shutter.weight == 1.0) { return colour; }
    // Include hidden RGB in every sample. Opacity, matte and coverage
    // belong to the accumulated picture, never to individual samples.
    var sum = vec4<f32>(0.0) + colour * shutter.weight;
    for (var i = 1u; i < shutter.count; i++) {
        if ((shutter.flags & (1u << i)) == 0u) {
            colour = shutter_sample(pos, shutter.shifts[i]);
        }
        // Repeat the addition, not a scaled weight, to retain rounding.
        sum = sum + colour * shutter.weight;
    }
    return sum;
}

fn canvas_pixel(pos: vec2<u32>) -> vec4<f32> {
    var dst = vec4<f32>(0.0);
    if ((shutter.flags & 1u) == 0u) {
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
            // Outside a placed matte use black *before* inversion. Never
            // subtract the unsigned origin until both lower bounds hold.
            let rect = shutter.matte_bounds;
            var m = vec4<f32>(0.0);
            if (all(pos >= rect.xy) && all(pos < rect.zw)) {
                m = textureLoad(matte_image, pos - rect.xy, 0);
            }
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
        dst = movie_blend(dst, s);
    }
    return finish_canvas(dst, shutter.levels, shutter.inv_levels);
}
