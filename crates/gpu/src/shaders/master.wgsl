// Compiled with yuv.wgsl. Each invocation owns 8 columns in two independent
// rows. Every plane has a whole-word pitch, even at an odd right edge.
const FULL_CHROMA = 16u;
const UNMATTE = 32u;
const MATTED = 64u;
const ALPHA_ONLY = 128u;

fn master_pixel(x: u32, y: u32) -> vec4<f32> {
    let p = textureLoad(frame, vec2<i32>(i32(x), i32(y)), 0);
    let a = select(clamp(p.a, 0.0, 1.0), 0.0, is_nan(p.a));
    var rgb: vec3<f32>;
    if (has(ALPHA_ONLY)) {
        rgb = vec3<f32>(a);
    } else if (has(UNMATTE) || has(MATTED)) {
        let bad = vec3<bool>(is_nan(p.x), is_nan(p.y), is_nan(p.z));
        if (has(MATTED)) {
            rgb = clamp(p.rgb, vec3<f32>(0.0), vec3<f32>(a));
        } else if (a > 0.0 && bitcast<u32>(p.a) != 0x7f800000u) {
            rgb = clamp(p.rgb / p.a, vec3<f32>(0.0), vec3<f32>(1.0));
        }
        rgb = select(rgb, vec3<f32>(0.0), bad);
    } else {
        rgb = rgb_over(p, x, y);
    }
    let l = luma(rgb);
    return vec4<f32>(64.0 + 876.0 * l, (rgb.b - l) / 1.8556, (rgb.r - l) / 1.5748, a);
}

fn master_pair(a: f32, b: f32) -> u32 {
    return u32(round_pos(a)) | (u32(round_pos(b)) << 16u);
}

@compute @workgroup_size(8, 8)
fn master(@builtin(global_invocation_id) local_id: vec3<u32>) {
    let gid = movie_invocation(local_id);
    let w = Y.size.x;
    let h = Y.size.y;
    let pitch = Y.size.z / 2u;
    let plane = pitch * h;
    let c_pitch = (pitch + 1u) / 2u;
    let x0 = gid.x * 8u;
    let y0 = gid.y * 2u;
    if (x0 >= w || y0 >= h) { return; }
    for (var y = y0; y < min(y0 + 2u, h); y++) {
        var cb = 0u;
        var cr = 0u;
        for (var x = x0; x < min(x0 + 8u, w); x += 2u) {
            let left = master_pixel(x, y);
            var right = left;
            if (x + 1u < w) { right = master_pixel(x + 1u, y); }
            let i = y * pitch + x / 2u;
            if (has(FULL_CHROMA)) {
                outw[i] = master_pair(left.x * 4.0, right.x * 4.0);
                let u = (vec2<f32>(left.y, right.y) * 896.0 + vec2<f32>(512.0)) * 4.0;
                let v = (vec2<f32>(left.z, right.z) * 896.0 + vec2<f32>(512.0)) * 4.0;
                outw[i + plane] = master_pair(u.x, u.y);
                outw[i + plane * 2u] = master_pair(v.x, v.y);
                if (has(UNMATTE) || has(MATTED)) {
                    outw[i + plane * 3u] = master_pair(left.w * 4095.0, right.w * 4095.0);
                }
            } else {
                outw[i] = master_pair(left.x, right.x);
                let c = vec2<f32>(512.0) + (left.yz + right.yz) * 448.0;
                let shift = (x & 2u) * 8u;
                cb |= u32(round_pos(c.x)) << shift;
                cr |= u32(round_pos(c.y)) << shift;
                if (shift != 0u || x + 2u >= w) {
                    let j = plane + y * c_pitch + x / 4u;
                    outw[j] = cb;
                    outw[j + c_pitch * h] = cr;
                    cb = 0u;
                    cr = 0u;
                }
            }
        }
    }
}
