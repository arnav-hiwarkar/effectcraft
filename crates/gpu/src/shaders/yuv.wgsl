// Finished frame → BT.709 limited-range 4:2:0 (Y, U, V planes of 8-bit codes, or of 10-bit codes
// in 16-bit words), composited over the comp background: the GPU twin of
// `effectcraft_raster::yuv::Yuv420::over`, operation for operation (same order of float
// operations, the same rounding: `as u8` truncation of `x * 255 + 0.5`, `f32::round` half away
// from zero).

struct YP {
    // width, height, luma stride in samples (a multiple of 8; chroma: half), flags
    size: vec4<u32>,
    bg: vec4<f32>,
}

@group(0) @binding(0) var<uniform> Y: YP;
@group(0) @binding(1) var frame: texture_2d<f32>;
@group(0) @binding(2) var<storage, read_write> outw: array<u32>;

const TEN_BIT = 1u;
const MEAN_COLOUR = 2u;
const DITHER = 4u;
const INTERLEAVED = 8u;
const ALPHA_PLANE = 16u;
const STRAIGHT = 32u;
const PREMULTIPLIED = 64u;
const MATTE = 128u;
const RGBA = 256u;

fn has(flag: u32) -> bool {
    return (Y.size.w & flag) != 0u;
}

// NaN by its bits: drivers may assume arithmetic never sees NaN.
fn is_nan(x: f32) -> bool {
    return (bitcast<u32>(x) & 0x7fffffffu) > 0x7f800000u;
}

// What is added before the 8-bit code is cut off: a half, or `dither_u8`'s threshold of the pixel
// (`hash_noise`, with its seed already multiplied in).
fn threshold(x: u32, y: u32) -> f32 {
    if (!has(DITHER)) {
        return 0.5;
    }
    var h = (x * 0x8da6b343u) ^ (y * 0xd8163841u) ^ 0xc4e0780bu;
    h ^= h >> 13u;
    h *= 0x5bd1e995u;
    h ^= h >> 15u;
    return f32(h & 0x00ffffffu) / 16777216.0 * (1.0f - 2e-4f) + 1e-4f;
}

// `(c.clamp(0, 1) * 255 + t) as u8`; the CPU's `as u8` turns NaN into 0.
fn q8(c: f32, nan: bool, t: f32) -> f32 {
    if (nan) {
        return 0.0;
    }
    return floor(clamp(c, 0.0, 1.0) * 255.0 + t);
}

// f32::round for x >= 0 (half away from zero).
fn round_pos(x: f32) -> f32 {
    let f = floor(x);
    return select(f, f + 1.0, x - f >= 0.5);
}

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

fn px(x: u32, y: u32) -> vec4<f32> {
    let p = textureLoad(frame, vec2<i32>(i32(x), i32(y)), 0);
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

fn luma(c: vec3<f32>) -> f32 {
    return 0.2126 * c.x + 0.7152 * c.y + 0.0722 * c.z;
}

// The code of a value in 8-bit units.
fn code(v: f32) -> u32 {
    if (has(TEN_BIT)) {
        let ten = u32(clamp(round_pos(v * 4.0), 4.0, 1019.0));
        return select(ten, ten << 6u, has(INTERLEAVED));
    }
    return u32(clamp(round_pos(v), 1.0, 254.0));
}

// One invocation: 4 chroma samples = 8 × 2 pixels. Samples past the frame's edge stay 0.
@compute @workgroup_size(8, 8)
fn yuv420(@builtin(global_invocation_id) gid: vec3<u32>) {
    let w = Y.size.x;
    let h = Y.size.y;
    let stride = Y.size.z;
    let x0 = gid.x * 8u;
    let y0 = gid.y * 2u;
    if (x0 >= w || y0 >= h) {
        return;
    }
    if (has(RGBA)) {
        for (var y = y0; y < min(y0 + 2u, h); y++) {
            for (var x = x0; x < min(x0 + 8u, w); x++) {
                let p = vec4<u32>(px(x, y));
                outw[y * stride + x] = p.x | (p.y << 8u) | (p.z << 16u) | (p.w << 24u);
            }
        }
        return;
    }
    // Bits of a sample, samples of a word, words of 8 luma samples.
    let bits = select(8u, 16u, has(TEN_BIT));
    let per = 32u / bits;
    let words = 8u / per;
    // Two rows of up to 4 words, then up to 2 words of each chroma plane.
    var yw = array<u32, 8>(0u, 0u, 0u, 0u, 0u, 0u, 0u, 0u);
    // For interleaved output uw holds both U and V.
    var uw = array<u32, 4>(0u, 0u, 0u, 0u);
    var aw = array<u32, 4>(0u, 0u, 0u, 0u);
    var vw = array<u32, 2>(0u, 0u);
    for (var q = 0u; q < 4u; q++) {
        if (x0 + q * 2u >= w) {
            break;
        }
        // Accumulate in the CPU's order: row 0 left, right; row 1 left, right.
        var a0 = 0.0;
        var a1 = 0.0;
        var mean = vec3<f32>(0.0);
        var n = 0u;
        for (var dy = 0u; dy < 2u; dy++) {
            for (var dx = 0u; dx < 2u; dx++) {
                let x = x0 + q * 2u + dx;
                let y = y0 + dy;
                let inside = x < w && y < h;
                if (!inside && !has(MEAN_COLOUR)) {
                    continue;
                }
                // (the mean colour repeats the last column and row)
                let p = px(min(x, w - 1u), min(y, h - 1u));
                let c = p.xyz / 255.0;
                let l = luma(c);
                if (inside) {
                    let s = q * 2u + dx;
                    if (has(ALPHA_PLANE)) {
                        aw[dy * 2u + s / 4u] |= u32(p.w) << (8u * (s % 4u));
                    }
                    yw[dy * 4u + s / per] |= code(16.0 + 219.0 * l) << (bits * (s % per));
                }
                a0 += (c.z - l) / 1.8556;
                a1 += (c.x - l) / 1.5748;
                mean += c / 4.0;
                n += 1u;
            }
        }
        var cb: f32;
        var cr: f32;
        if (has(MEAN_COLOUR)) {
            let l = luma(mean);
            cb = 224.0 * ((mean.z - l) / 1.8556);
            cr = 224.0 * ((mean.x - l) / 1.5748);
        } else {
            // 1, 2 or 4 pixels: the inverse is exact.
            let inv = select(select(0.25, 0.5, n == 2u), 1.0, n == 1u);
            cb = 224.0 * a0 * inv;
            cr = 224.0 * a1 * inv;
        }
        let u = code(128.0 + cb);
        let v = code(128.0 + cr);
        if (has(INTERLEAVED)) {
            uw[2u * q / per] |= (u | (v << bits)) << (bits * (2u * q % per));
        } else {
            uw[q / per] |= u << (bits * (q % per));
            vw[q / per] |= v << (bits * (q % per));
        }
    }
    let row = stride / per;
    let r0 = y0 * row + gid.x * words;
    let has_r1 = y0 + 1u < h;
    for (var i = 0u; i < words; i++) {
        outw[r0 + i] = yw[i];
        if (has_r1) {
            outw[r0 + row + i] = yw[4u + i];
        }
    }
    if (has(INTERLEAVED)) {
        let uv = (h + gid.y) * row + gid.x * words;
        for (var i = 0u; i < words; i++) {
            outw[uv + i] = uw[i];
        }
        return;
    }
    let chroma = row * h + gid.y * (row / 2u) + gid.x * (words / 2u);
    let plane = (row / 2u) * ((h + 1u) / 2u);
    if (has(ALPHA_PLANE)) {
        let alpha = row * h + 2u * plane + r0;
        for (var i = 0u; i < 2u; i++) {
            outw[alpha + i] = aw[i];
            if (has_r1) {
                outw[alpha + row + i] = aw[2u + i];
            }
        }
    }
    for (var i = 0u; i < words / 2u; i++) {
        outw[chroma + i] = uw[i];
        outw[chroma + plane + i] = vw[i];
    }
}
