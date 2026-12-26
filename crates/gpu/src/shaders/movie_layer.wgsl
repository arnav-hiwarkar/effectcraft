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

fn canvas_pixel(pos: vec2<u32>) -> vec4<f32> {
    var dst = vec4<f32>(0.0);
    if (layer.clear_backdrop == 0u) {
        dst = textureLoad(frame, pos, 0);
    }
    let src = layer_pixel(pos, layer.origin, layer.filtered_axes);
    // warp_at skips hidden RGB before applying the layer opacity.
    if (!(src.a <= 0.0)) {
        let s = src * layer.opacity;
        dst = s + dst * (1.0 - s.a);
    }
    return finish_canvas(dst, layer.levels, layer.inv_levels);
}
