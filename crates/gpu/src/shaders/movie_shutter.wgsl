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
    shifts: array<Shift, 32>,
    matte_bounds: vec4<u32>,
    // xy are the bin-width exponents. z selects dense, empty-bin
    // rejection, or ordered set-bit traversal for a bounded sprite.
    cull: vec4<u32>,
    bins: array<vec4<u32>, 16>,
}

@group(1) @binding(0) var<uniform> shutter: ShutterInput;
@group(1) @binding(2) var matte_image: texture_2d<f32>;

// The last culling word selects byte recovery before filtering each pose.
fn tap_reciprocal() -> f32 {
    return select(0.0, shutter.inv_levels, shutter.cull.w != 0u);
}

fn shutter_pixel(pos: vec2<u32>) -> vec4<f32> {
    if (any(pos < shutter.bounds.xy) || any(pos >= shutter.bounds.zw)) {
        return vec4<f32>(0.0);
    }
    if (shutter.cull.z != 0u) {
        let bin = (pos - shutter.bounds.xy) >> shutter.cull.xy;
        let columns = shutter.bins[bin.x >> 2u][bin.x & 3u];
        let rows = shutter.bins[8u + (bin.y >> 2u)][bin.y & 3u];
        var candidates = columns & rows;
        if (candidates == 0u) { return vec4<f32>(0.0); }
        if (shutter.cull.z == 2u) {
            var weighted = vec4<f32>(0.0);
            var previous = vec4<f32>(0.0);
            while (candidates != 0u) {
                let pose = firstTrailingBit(candidates);
                // Equal records have identical coverage, so a reused
                // pose always follows its predecessor in this bin.
                if (pose == 0u || (shutter.flags & (1u << pose)) == 0u) {
                    previous = shutter_sample(pos, shutter.shifts[pose]);
                }
                weighted = weighted + previous * shutter.weight;
                candidates = candidates & (candidates - 1u);
            }
            return weighted;
        }
    }
    var colour = shutter_sample(pos, shutter.shifts[0]);
    if (shutter.count == 1u) { return colour; }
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
            // Pooled textures may be larger than their logical window.
            // The exterior is transparent before luma and inversion.
            var m = vec4<f32>(0.0);
            let rect = shutter.matte_bounds;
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
        dst = s + dst * (1.0 - s.a);
    }
    return finish_canvas(dst, shutter.levels, shutter.inv_levels);
}
