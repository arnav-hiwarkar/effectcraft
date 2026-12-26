// The final Normal warp, restricted to an integer translation with one
// source texel per pixel. Group zero and the colour conversion belong to yuv.wgsl.
struct LayerInput {
    origin: vec2<i32>,
    opacity: f32,
    levels: f32,
    inv_levels: f32,
    clear_backdrop: u32,
}

@group(1) @binding(0) var<uniform> layer: LayerInput;
@group(1) @binding(1) var foreground: texture_2d<f32>;

fn canvas_pixel(pos: vec2<u32>) -> vec4<f32> {
    var dst = vec4<f32>(0.0);
    if (layer.clear_backdrop == 0u) {
        dst = textureLoad(frame, pos, 0);
    }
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

// Surface admission guarantees whole words and even height. Each invocation
// owns one word on each Y row and one word on the UV row. Adjacent invocations
// store adjacent words, without private arrays or partial-word writes.
@compute @workgroup_size(8, 8)
fn composite420(@builtin(global_invocation_id) gid: vec3<u32>) {
    let bits = select(8u, 16u, has(TEN_BIT));
    let per = 32u / bits;
    let row = Y.size.x / per;
    let y0 = gid.y * 2u;
    if (gid.x >= row || y0 >= Y.size.y) {
        return;
    }
    var top = 0u;
    var bottom = 0u;
    var uv = 0u;
    // Two chroma cells for NV12, one for P010. Accumulate each in raster order.
    for (var i = 0u; i < per; i += 2u) {
        var cb = 0.0;
        var cr = 0.0;
        for (var j = 0u; j < 4u; j++) {
            let lane = i + (j % 2u);
            let x = gid.x * per + lane;
            let y = y0 + j / 2u;
            let c = rgb_over(canvas_pixel(vec2<u32>(x, y)), x, y);
            let l = luma(c);
            let packed_y = code(16.0 + 219.0 * l) << (bits * lane);
            if (j < 2u) {
                top |= packed_y;
            } else {
                bottom |= packed_y;
            }
            cb += (c.z - l) / 1.8556;
            cr += (c.x - l) / 1.5748;
        }
        let u = code(128.0 + 224.0 * cb * 0.25);
        let v = code(128.0 + 224.0 * cr * 0.25);
        uv |= (u | (v << bits)) << (bits * i);
    }
    let first = y0 * row + gid.x;
    outw[first] = top;
    outw[first + row] = bottom;
    outw[(Y.size.y + gid.y) * row + gid.x] = uv;
}
