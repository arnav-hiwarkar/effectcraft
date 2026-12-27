@group(1) @binding(1) var foreground: texture_2d<f32>;

fn layer_tap(p: vec2<i32>, dims: vec2<i32>) -> vec4<f32> {
    if (any(p < vec2<i32>(0)) || any(p >= dims)) {
        return vec4<f32>(0.0);
    }
    let value = textureLoad(foreground, p, 0);
    // Reproduce quantize_px at each UNORM neighbour before the lerp,
    // including the premultiplied colour ceiling and host reciprocal.
    let inv = tap_reciprocal();
    if (inv > 0.0) {
        return finish_canvas(value, 255.0, inv);
    }
    return value;
}

fn layer_row(p: vec2<i32>, dims: vec2<i32>, tx: f32, use_second: bool) -> vec4<f32> {
    let a = layer_tap(p, dims);
    if (!use_second) {
        return a;
    }
    let b = layer_tap(p + vec2<i32>(1, 0), dims);
    return a + (b - a) * tx;
}

fn layer_pixel(pos: vec2<u32>, origin: vec2<f32>, axes: vec2<u32>) -> vec4<f32> {
    let dims = vec2<i32>(textureDimensions(foreground));
    let local = vec2<i32>(pos) - vec2<i32>(ceil(origin));
    if (any(local < -vec2<i32>(axes)) || any(local >= dims)) {
        return vec4<f32>(0.0);
    }
    if (all(axes == vec2<u32>(0u))) {
        return textureLoad(foreground, local, 0);
    }
    // Preserve warp_at's pixel-centre arithmetic, including rounding near
    // the far edge, and sample_bilinear's transparent exterior taps.
    let center = vec2<f32>(pos) + vec2<f32>(0.5) - origin;
    return layer_bilinear(center, dims, axes);
}

fn layer_bilinear(center: vec2<f32>, dims: vec2<i32>, axes: vec2<u32>) -> vec4<f32> {
    let coord = center - vec2<f32>(0.5);
    let base = vec2<i32>(floor(coord));
    let f = coord - floor(coord);
    let top = layer_row(base, dims, f.x, axes.x != 0u);
    if (axes.y == 0u) {
        return top;
    }
    let bot = layer_row(base + vec2<i32>(0, 1), dims, f.x, axes.x != 0u);
    return top + (bot - top) * f.y;
}

fn finish_canvas(colour: vec4<f32>, levels: f32, inv_levels: f32) -> vec4<f32> {
    var dst = colour;
    // Match quantize_px before compositing over the export background.
    if (levels > 0.0) {
        let a = floor(clamp(dst.a, 0.0, 1.0) * levels + 0.5) * inv_levels;
        let rgb = floor(clamp(dst.rgb, vec3<f32>(0.0), vec3<f32>(a)) * levels + 0.5) * inv_levels;
        dst = vec4<f32>(rgb, a);
    }
    return dst;
}
