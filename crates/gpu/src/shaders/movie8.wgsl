// Compiled with yuv.wgsl only when a movie requests byte RGB or VP9 with alpha.
// Reuse its threshold, code and luma functions. No ten-bit conversion here.
const ALPHA_PLANE = 16u;
const STRAIGHT = 32u;
const PREMULTIPLIED = 64u;
const MATTE = 128u;

// Keep the CPU's two roundings even on drivers that contract multiply-add.
// Compare the rounded product's bits with the exact half step. Only the
// predecessor of 0.5 can round up to an integer when adding 0.5 below a tie.
fn alpha_byte(a: f32) -> f32 {
    let scaled = a * 255.0;
    let i = floor(scaled);
    let bits = bitcast<u32>(scaled) & 0x7fffffffu;
    let tie = select(bitcast<u32>(i + 0.5), 0x3effffffu, i == 0.0);
    return select(i, i + 1.0, bits >= tie);
}

fn movie_pixel(x: u32, y: u32) -> vec4<f32> {
    let p = canvas_pixel(vec2<u32>(x, y));
    let na = is_nan(p.w);
    let t = threshold(x, y);
    if (has(STRAIGHT) || has(PREMULTIPLIED) || has(MATTE)) {
        let a = select(clamp(p.w, 0.0, 1.0), 0.0, na);
        let a8 = alpha_byte(a);
        if (has(MATTE)) {
            return vec4<f32>(a8, a8, a8, 255.0);
        }
        if (has(PREMULTIPLIED)) {
            let c = clamp(p.xyz, vec3<f32>(0.0), vec3<f32>(a));
            let rgb = vec3<f32>(q8(c.x, is_nan(p.x), t), q8(c.y, is_nan(p.y), t), q8(c.z, is_nan(p.z), t));
            return vec4<f32>(min(rgb, vec3<f32>(a8)), a8);
        }
        // Image::to_rgba8 multiplies by the reciprocal of the original alpha.
        if (a == 0.0 || bitcast<u32>(p.w) == 0x7f800000u) {
            return vec4<f32>(0.0, 0.0, 0.0, a8);
        }
        let inv = 1.0 / p.w;
        let c = p.xyz * inv;
        return vec4<f32>(
            q8(c.x, is_nan(p.x) || is_nan(c.x), t),
            q8(c.y, is_nan(p.y) || is_nan(c.y), t),
            q8(c.z, is_nan(p.z) || is_nan(c.z), t),
            a8,
        );
    }
    // A NaN alpha makes every channel NaN over a background (k is NaN).
    let k = select(1.0 - clamp(p.w, 0.0, 1.0), 0.0, na);
    let c = vec3<f32>(
        q8(p.x + Y.bg.x * k, na || is_nan(p.x), t),
        q8(p.y + Y.bg.y * k, na || is_nan(p.y), t),
        q8(p.z + Y.bg.z * k, na || is_nan(p.z), t),
    );
    return vec4<f32>(c, 255.0);
}

// One invocation owns eight columns of two rows, including one complete
// word in each chroma plane. RGBA has no row padding.
@compute @workgroup_size(8, 8)
fn movie8(@builtin(global_invocation_id) local_id: vec3<u32>) {
    let gid = movie_invocation(local_id);
    let w = Y.size.x;
    let h = Y.size.y;
    let x0 = gid.x * 8u;
    let y0 = gid.y * 2u;
    if (x0 >= w || y0 >= h) {
        return;
    }
    if (!has(ALPHA_PLANE)) {
        for (var y = y0; y < min(y0 + 2u, h); y++) {
            for (var x = x0; x < min(x0 + 8u, w); x++) {
                let p = vec4<u32>(movie_pixel(x, y));
                outw[y * w + x] = p.x | (p.y << 8u) | (p.z << 16u) | (p.w << 24u);
            }
        }
        return;
    }
    var yw = vec4<u32>(0u);
    var aw = vec4<u32>(0u);
    var uw = 0u;
    var vw = 0u;
    for (var q = 0u; q < 4u; q++) {
        if (x0 + q * 2u >= w) {
            break;
        }
        var mean = vec3<f32>(0.0);
        for (var dy = 0u; dy < 2u; dy++) {
            for (var dx = 0u; dx < 2u; dx++) {
                let s = q * 2u + dx;
                let x = x0 + s;
                let y = y0 + dy;
                // Repeat odd edges for the mean, never for luma or coverage.
                let p = movie_pixel(min(x, w - 1u), min(y, h - 1u));
                let rgb = p.xyz / 255.0;
                mean += rgb / 4.0;
                if (x < w && y < h) {
                    let i = dy * 2u + s / 4u;
                    let shift = (s % 4u) * 8u;
                    yw[i] |= code(16.0 + 219.0 * luma(rgb)) << shift;
                    aw[i] |= u32(p.w) << shift;
                }
            }
        }
        let l = luma(mean);
        uw |= code(128.0 + 224.0 * ((mean.z - l) / 1.8556)) << (q * 8u);
        vw |= code(128.0 + 224.0 * ((mean.x - l) / 1.5748)) << (q * 8u);
    }
    let row = Y.size.z / 4u;
    let c_row = (row + 1u) / 2u;
    let plane = c_row * ((h + 1u) / 2u);
    let chroma = row * h + gid.y * c_row + gid.x;
    outw[chroma] = uw;
    outw[chroma + plane] = vw;
    let coverage = row * h + 2u * plane;
    for (var dy = 0u; dy < 2u && y0 + dy < h; dy++) {
        for (var dx = 0u; dx < 2u && gid.x * 2u + dx < row; dx++) {
            let dst = (y0 + dy) * row + gid.x * 2u + dx;
            outw[dst] = yw[dy * 2u + dx];
            outw[coverage + dst] = aw[dy * 2u + dx];
        }
    }
}
