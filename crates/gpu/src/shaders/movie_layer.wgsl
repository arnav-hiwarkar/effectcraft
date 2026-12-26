// The final Normal warp, restricted to translations. Group zero and the
// colour conversion belong to yuv.wgsl.
struct LayerInput {
    origin: vec2<f32>,
    opacity: f32,
    levels: f32,
    inv_levels: f32,
    clear_backdrop: u32,
    filtered_axes: vec2<u32>,
}

@group(1) @binding(0) var<uniform> layer: LayerInput;
@group(1) @binding(1) var foreground: texture_2d<f32>;

fn layer_tap(p: vec2<i32>, dims: vec2<i32>) -> vec4<f32> {
    if (any(p < vec2<i32>(0)) || any(p >= dims)) {
        return vec4<f32>(0.0);
    }
    return textureLoad(foreground, p, 0);
}

fn layer_row(p: vec2<i32>, dims: vec2<i32>, tx: f32) -> vec4<f32> {
    let a = layer_tap(p, dims);
    if (layer.filtered_axes.x == 0u) {
        return a;
    }
    let b = layer_tap(p + vec2<i32>(1, 0), dims);
    return a + (b - a) * tx;
}

fn layer_pixel(pos: vec2<u32>) -> vec4<f32> {
    let dims = vec2<i32>(textureDimensions(foreground));
    let local = vec2<i32>(pos) - vec2<i32>(ceil(layer.origin));
    if (any(local < -vec2<i32>(layer.filtered_axes)) || any(local >= dims)) {
        return vec4<f32>(0.0);
    }
    if (all(layer.filtered_axes == vec2<u32>(0u))) {
        return textureLoad(foreground, local, 0);
    }
    // Preserve warp_at's pixel-centre arithmetic, including rounding near
    // the far edge, and sample_bilinear's transparent exterior taps.
    let center = vec2<f32>(pos) + vec2<f32>(0.5) - layer.origin;
    let coord = center - vec2<f32>(0.5);
    let base = vec2<i32>(floor(coord));
    let f = coord - floor(coord);
    let top = layer_row(base, dims, f.x);
    if (layer.filtered_axes.y == 0u) {
        return top;
    }
    let bot = layer_row(base + vec2<i32>(0, 1), dims, f.x);
    return top + (bot - top) * f.y;
}

fn canvas_pixel(pos: vec2<u32>) -> vec4<f32> {
    var dst = vec4<f32>(0.0);
    if (layer.clear_backdrop == 0u) {
        dst = textureLoad(frame, pos, 0);
    }
    let src = layer_pixel(pos);
    // warp_at skips hidden RGB before applying the layer opacity.
    if (!(src.a <= 0.0)) {
        let s = src * layer.opacity;
        dst = s + dst * (1.0 - s.a);
    }
    // Match quantize_px before compositing over the export background.
    if (layer.levels > 0.0) {
        let a = floor(clamp(dst.a, 0.0, 1.0) * layer.levels + 0.5) * layer.inv_levels;
        let rgb = floor(clamp(dst.rgb, vec3<f32>(0.0), vec3<f32>(a)) * layer.levels + 0.5) * layer.inv_levels;
        dst = vec4<f32>(rgb, a);
    }
    return dst;
}
