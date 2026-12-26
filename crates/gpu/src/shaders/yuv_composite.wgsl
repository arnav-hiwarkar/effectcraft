// The final Normal warp, restricted to an integer translation with one
// source texel per pixel. Group zero and the packing loop belong to yuv.wgsl.
struct LayerInput {
    origin: vec2<i32>,
    opacity: f32,
    levels: f32,
    inv_levels: f32,
}

@group(1) @binding(0) var<uniform> layer: LayerInput;
@group(1) @binding(1) var foreground: texture_2d<f32>;

fn canvas_pixel(pos: vec2<u32>) -> vec4<f32> {
    var dst = textureLoad(frame, pos, 0);
    let p = vec2<i32>(pos) - layer.origin;
    if (all(p >= vec2<i32>(0)) && all(p < vec2<i32>(textureDimensions(foreground)))) {
        let src = textureLoad(foreground, p, 0);
        // warp_at skips hidden RGB before applying the layer opacity.
        if (!(src.a <= 0.0)) {
            let s = src * layer.opacity;
            dst = s + dst * (1.0 - s.a);
        }
    }
    // Match quantize_px before compositing over the export background.
    if (layer.levels > 0.0) {
        let a = floor(clamp(dst.a, 0.0, 1.0) * layer.levels + 0.5) * layer.inv_levels;
        let rgb = floor(clamp(dst.rgb, vec3<f32>(0.0), vec3<f32>(a)) * layer.levels + 0.5) * layer.inv_levels;
        dst = vec4<f32>(rgb, a);
    }
    return dst;
}
