// Finished frame → BT.709 limited-range 4:2:0 (Y, U, V planes of 8-bit codes, or of 10-bit codes
// in 16-bit words), composited over the comp background: the GPU twin of
// `effectcraft_raster::yuv::Yuv420::over` or export's deep `Source::pack` (same order of float
// operations, the same rounding: `as u8` truncation of `x * 255 + 0.5`, `f32::round` half away
// from zero).

struct YP {
    // width, height, luma stride in samples (whole words), flags
    size: vec4<u32>,
    bg: vec4<f32>,
}

@group(0) @binding(0) var<uniform> Y: YP;
@group(0) @binding(1) var frame: texture_2d<f32>;
@group(0) @binding(2) var<storage, read_write> outw: array<u32>;

// Specialize the hardware layout separately so ordinary planar conversions
// and local consumers keep their existing packing loop.
override SEMIPLANAR: bool = false;
// Separate pipelines keep filtering out of the ordinary conversion.
override RESIZE: u32 = 0u; // 1 bilinear, 2 Catmull-Rom
const TEN_BIT = 1u;
const MEAN_COLOUR = 2u;
const DITHER = 4u;
const DEEP_RGB = 8u;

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

fn tap(p: vec2<i32>, src: vec2<u32>) -> vec4<f32> {
    if (any(p < vec2<i32>(0)) || any(p >= vec2<i32>(src))) {
        return vec4<f32>(0.0);
    }
    return textureLoad(frame, p, 0);
}

fn cubic_weights(t: f32) -> vec4<f32> {
    let t2 = t * t;
    let t3 = t2 * t;
    return vec4<f32>(-0.5 * t3 + t2 - 0.5 * t, 1.5 * t3 - 2.5 * t2 + 1.0,
                     -1.5 * t3 + 2.0 * t2 + 0.5 * t, 0.5 * t3 - 0.5 * t2);
}

fn bilinear_rgba(a: vec4<f32>, b: vec4<f32>, c: vec4<f32>, d: vec4<f32>, f: vec2<f32>) -> vec4<f32> {
    let top = a + (b - a) * f.x;
    let bot = c + (d - c) * f.x;
    let p = top + (bot - top) * f.y;
    // warp::resample draws visible samples onto a transparent canvas.
    return select(p, vec4<f32>(0.0), p.a <= 0.0);
}

fn normalize_cubic(premul: vec4<f32>) -> vec4<f32> {
    var p = premul;
    // Match normalize_bicubic, including overshoot at hard alpha edges.
    if (p.a > 1.0) {
        p *= 1.0 / p.a;
    }
    p = max(p, vec4<f32>(0.0));
    return vec4<f32>(p.rgb, min(p.a, 1.0));
}

// At exactly half size each centre is 2*i + 0.5 in texel space.
// Keep the CPU's row-major multiply-add order, including the incoming
// sum. A separable intermediate or a grouped row sum changes rounding.
fn half_cubic_row(sum: vec4<f32>, a: vec4<f32>, b: vec4<f32>, c: vec4<f32>, d: vec4<f32>, wy: f32) -> vec4<f32> {
    let outer = -0.0625 * wy;
    let inner = 0.5625 * wy;
    return sum + a * outer + b * inner + c * inner + d * outer;
}

struct CubicCell {
    tl: vec4<f32>,
    tr: vec4<f32>,
    bl: vec4<f32>,
    br: vec4<f32>,
}

// A full 2x2 cell has 64 filter contributions but only 36 source positions.
// Keep a single row live. No workgroup barrier or temporary texture.
fn half_cubic_cell(pos: vec2<u32>, src: vec2<u32>) -> CubicCell {
    let start = vec2<i32>(pos * 2u) - vec2<i32>(1);
    var cell: CubicCell;
    for (var j = 0; j < 6; j++) {
        let a = tap(start + vec2<i32>(0, j), src);
        let b = tap(start + vec2<i32>(1, j), src);
        let c = tap(start + vec2<i32>(2, j), src);
        let d = tap(start + vec2<i32>(3, j), src);
        let e = tap(start + vec2<i32>(4, j), src);
        let f = tap(start + vec2<i32>(5, j), src);
        if (j < 4) {
            let wy = select(0.5625f, -0.0625f, j == 0 || j == 3);
            cell.tl = half_cubic_row(cell.tl, a, b, c, d, wy);
            cell.tr = half_cubic_row(cell.tr, c, d, e, f, wy);
        }
        if (j >= 2) {
            let wy = select(0.5625f, -0.0625f, j == 2 || j == 5);
            cell.bl = half_cubic_row(cell.bl, a, b, c, d, wy);
            cell.br = half_cubic_row(cell.br, c, d, e, f, wy);
        }
    }
    return cell;
}

fn filtered(pos: vec2<u32>) -> vec4<f32> {
    if (RESIZE == 0u) {
        return textureLoad(frame, vec2<i32>(pos), 0);
    }
    let src = textureDimensions(frame, 0);
    let dst = Y.size.xy;
    if (RESIZE == 1u && all(src == dst * 2u)) {
        // Every output pixel owns a complete, in-bounds 2x2 source block.
        let p = pos * 2u;
        return bilinear_rgba(textureLoad(frame, p, 0), textureLoad(frame, p + vec2<u32>(1u, 0u), 0),
                             textureLoad(frame, p + vec2<u32>(0u, 1u), 0), textureLoad(frame, p + vec2<u32>(1u), 0),
                             vec2<f32>(0.5));
    }
    // ((pos + 0.5) * src / dst - 0.5) + 1. The bias keeps even the
    // first upscaled tap unsigned. Divide before converting the remainder
    // to float so UHD coordinates retain the full fractional precision.
    let den = dst * 2u;
    var num = (pos * 2u + vec2<u32>(1u)) * src + dst;
    if (RESIZE == 2u) {
        // Image::resize_bicubic clamps centres but not the exterior taps.
        num = clamp(num, den, src * den);
    }
    let base = vec2<i32>(num / den) - vec2<i32>(1);
    let f = vec2<f32>(num % den) / vec2<f32>(den);
    if (RESIZE == 1u) {
        let a = tap(base, src);
        let b = tap(base + vec2<i32>(1, 0), src);
        let c = tap(base + vec2<i32>(0, 1), src);
        let d = tap(base + vec2<i32>(1, 1), src);
        return bilinear_rgba(a, b, c, d, f);
    }
    let wx = cubic_weights(f.x);
    let wy = cubic_weights(f.y);
    var p = vec4<f32>(0.0);
    for (var j = 0; j < 4; j++) {
        for (var i = 0; i < 4; i++) {
            p += tap(base + vec2<i32>(i - 1, j - 1), src) * (wx[i] * wy[j]);
        }
    }
    return normalize_cubic(p);
}

fn px(x: u32, y: u32) -> vec3<f32> {
    return rgb_over(filtered(vec2<u32>(x, y)), x, y);
}

fn rgb_over(p: vec4<f32>, x: u32, y: u32) -> vec3<f32> {
    if (has(DEEP_RGB)) {
        // Source::pixel treats NaN coverage as transparent and NaN colour as black.
        // Keep premultiplied colour until after compositing, then clamp once.
        let a = select(clamp(p.w, 0.0, 1.0), 0.0, is_nan(p.w));
        let rgb = clamp(p.xyz + Y.bg.xyz * (1.0 - a), vec3<f32>(0.0), vec3<f32>(1.0));
        return select(rgb, vec3<f32>(0.0), vec3<bool>(is_nan(p.x), is_nan(p.y), is_nan(p.z)));
    }
    // A NaN alpha makes every channel NaN on the CPU (k is NaN).
    let na = is_nan(p.w);
    let k = select(1.0 - clamp(p.w, 0.0, 1.0), 0.0, na);
    let t = threshold(x, y);
    let c = vec3<f32>(
        q8(p.x + Y.bg.x * k, na || is_nan(p.x), t),
        q8(p.y + Y.bg.y * k, na || is_nan(p.y), t),
        q8(p.z + Y.bg.z * k, na || is_nan(p.z), t),
    );
    return c / 255.0;
}

fn luma(c: vec3<f32>) -> f32 {
    return 0.2126 * c.x + 0.7152 * c.y + 0.0722 * c.z;
}

// The code of a value in 8-bit units.
fn code(v: f32) -> u32 {
    if (has(TEN_BIT)) {
        // Scaling the unrounded code by four gives Y = 64 + 876L and C = 512 + 896C'.
        return u32(clamp(round_pos(v * 4.0), 4.0, 1019.0)) << select(0u, 6u, SEMIPLANAR);
    }
    return u32(clamp(round_pos(v), 1.0, 254.0));
}

// The high 24 flag bits select the first 64×16 group of a native update.
// All movie kernels use absolute invocation IDs for reads, stores and dither.
fn movie_invocation(id: vec3<u32>) -> vec3<u32> {
    let offset = vec3<u32>((Y.size.w >> 8u) & 4095u, Y.size.w >> 20u, 0u);
    return id + offset * 8u;
}

// One invocation: 4 chroma samples = 8 × 2 pixels. Samples past the frame's edge stay 0.
@compute @workgroup_size(8, 8)
fn yuv420(@builtin(global_invocation_id) local_id: vec3<u32>) {
    let gid = movie_invocation(local_id);
    let w = Y.size.x;
    let h = Y.size.y;
    let stride = Y.size.z;
    let x0 = gid.x * 8u;
    let y0 = gid.y * 2u;
    if (x0 >= w || y0 >= h) {
        return;
    }
    // Bits of a sample, samples of a word, words of 8 luma samples.
    let bits = select(8u, 16u, has(TEN_BIT));
    let per = 32u / bits;
    let words = 8u / per;
    // Two rows of up to 4 words, then up to 2 words of each chroma plane.
    var yw = array<u32, 8>(0u, 0u, 0u, 0u, 0u, 0u, 0u, 0u);
    var uw = array<u32, 4>(0u, 0u, 0u, 0u);
    var vw = array<u32, 2>(0u, 0u);
    let src = textureDimensions(frame, 0);
    let half_cubic = RESIZE == 2u && all(src == Y.size.xy * 2u);
    for (var q = 0u; q < 4u; q++) {
        let left = x0 + q * 2u;
        if (left >= w) {
            break;
        }
        // Partial cells keep the general path, including repeated mean-colour edges.
        let shared_taps = half_cubic && left + 1u < w && y0 + 1u < h;
        var cell: CubicCell;
        if (shared_taps) {
            cell = half_cubic_cell(vec2<u32>(left, y0), src);
        }
        // Accumulate in the CPU's order: row 0 left, right; row 1 left, right.
        var a0 = 0.0;
        var a1 = 0.0;
        var mean = vec3<f32>(0.0);
        var n = 0u;
        for (var dy = 0u; dy < 2u; dy++) {
            for (var dx = 0u; dx < 2u; dx++) {
                let x = left + dx;
                let y = y0 + dy;
                let inside = x < w && y < h;
                if (!inside && !has(MEAN_COLOUR)) {
                    continue;
                }
                var c: vec3<f32>;
                if (shared_taps) {
                    let top = select(cell.tl, cell.tr, dx == 1u);
                    let bot = select(cell.bl, cell.br, dx == 1u);
                    c = rgb_over(normalize_cubic(select(top, bot, dy == 1u)), x, y);
                } else {
                    c = px(min(x, w - 1u), min(y, h - 1u));
                }
                let l = luma(c);
                if (inside) {
                    let s = q * 2u + dx;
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
        if (SEMIPLANAR) {
            let lane = q * 2u;
            uw[lane / per] |= (u | (v << bits)) << (bits * (lane % per));
        } else {
            uw[q / per] |= u << (bits * (q % per));
            vw[q / per] |= v << (bits * (q % per));
        }
    }
    let row = stride / per;
    let r0 = y0 * row + gid.x * words;
    let has_r1 = y0 + 1u < h;
    // Movie rows end on a word boundary, even partway through a block.
    // Clamp both stores independently so no lane writes the next row.
    let y_words = min(words, row - gid.x * words);
    for (var i = 0u; i < y_words; i++) {
        outw[r0 + i] = yw[i];
        if (has_r1) {
            outw[r0 + row + i] = yw[4u + i];
        }
    }
    if (SEMIPLANAR) {
        let uv = row * h + gid.y * row + gid.x * words;
        for (var i = 0u; i < y_words; i++) {
            outw[uv + i] = uw[i];
        }
        return;
    }
    let c_row = (row + 1u) / 2u;
    let c_x = gid.x * (words / 2u);
    let chroma = row * h + gid.y * c_row + c_x;
    let plane = c_row * ((h + 1u) / 2u);
    let c_words = min(words / 2u, c_row - c_x);
    for (var i = 0u; i < c_words; i++) {
        outw[chroma + i] = uw[i];
        outw[chroma + plane + i] = vw[i];
    }
}
