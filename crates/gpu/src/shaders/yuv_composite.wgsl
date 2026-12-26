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

// Only hardware surfaces require complete 2x2 cells. A thread owns one chroma
// word per plane, hence one Y word per row for UV and two for separate
// U and V. The last planar invocation may own only one Y word. Padding
// lanes stay zero even when the storage buffer came from another layout.
@compute @workgroup_size(8, 8)
fn composite420(@builtin(global_invocation_id) gid: vec3<u32>) {
    let bits = select(8u, 16u, has(TEN_BIT));
    let per = 32u / bits;
    let words = select(2u, 1u, SEMIPLANAR);
    let row = Y.size.z / per;
    let col = gid.x * words;
    let y0 = gid.y * 2u;
    if (col >= row || y0 >= Y.size.y) {
        return;
    }
    var u_word = 0u;
    var v_word = 0u;
    for (var word = 0u; word < words; word++) {
        if (col + word >= row) {
            break;
        }
        let x0 = (col + word) * per;
        var top = 0u;
        var bottom = 0u;
        for (var i = 0u; i < per; i += 2u) {
            if (x0 + i >= Y.size.x) {
                break;
            }
            var cb = 0.0;
            var cr = 0.0;
            var n = 0u;
            // Match yuv420's raster order and rounding before subsampling.
            for (var j = 0u; j < 4u; j++) {
                let lane = i + (j % 2u);
                let x = x0 + lane;
                let y = y0 + j / 2u;
                if (!SEMIPLANAR && (x >= Y.size.x || y >= Y.size.y)) {
                    continue;
                }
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
                n += 1u;
            }
            // Planar edge cells average the 1, 2 or 4 real pixels only.
            let inv = select(select(0.25, 0.5, n == 2u), 1.0, n == 1u);
            let u = code(128.0 + 224.0 * cb * inv);
            let v = code(128.0 + 224.0 * cr * inv);
            if (SEMIPLANAR) {
                u_word |= (u | (v << bits)) << (bits * i);
            } else {
                let shift = bits * ((word * per + i) / 2u);
                u_word |= u << shift;
                v_word |= v << shift;
            }
        }
        let first = y0 * row + col + word;
        outw[first] = top;
        if (SEMIPLANAR || y0 + 1u < Y.size.y) {
            outw[first + row] = bottom;
        }
    }
    let chroma_row = (row + words - 1u) / words;
    let offset = Y.size.y * row + gid.y * chroma_row + gid.x;
    outw[offset] = u_word;
    if (!SEMIPLANAR) {
        outw[offset + chroma_row * ((Y.size.y + 1u) / 2u)] = v_word;
    }
}
