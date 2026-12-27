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
            var mean = vec3<f32>(0.0);
            var n = 0u;
            // Match yuv420's raster order and rounding before subsampling.
            for (var j = 0u; j < 4u; j++) {
                let lane = i + (j % 2u);
                let x = x0 + lane;
                let y = y0 + j / 2u;
                let inside = x < Y.size.x && y < Y.size.y;
                if (!inside && !has(MEAN_COLOUR)) {
                    continue;
                }
                // VP9 repeats the *quantized* edge colour. Clamp the
                // coordinate before sampling and before looking up dither.
                let pos = min(vec2<u32>(x, y), Y.size.xy - vec2<u32>(1u));
                let c = rgb_over(canvas_pixel(pos), pos.x, pos.y);
                let l = luma(c);
                if (inside) {
                    let packed_y = code(16.0 + 219.0 * l) << (bits * lane);
                    if (j < 2u) {
                        top |= packed_y;
                    } else {
                        bottom |= packed_y;
                    }
                }
                if (has(MEAN_COLOUR)) {
                    mean += c / 4.0;
                } else {
                    cb += (c.z - l) / 1.8556;
                    cr += (c.x - l) / 1.5748;
                    n += 1u;
                }
            }
            if (has(MEAN_COLOUR)) {
                let l = luma(mean);
                cb = 224.0 * ((mean.z - l) / 1.8556);
                cr = 224.0 * ((mean.x - l) / 1.5748);
            } else {
                // Ordinary edge cells average the 1, 2 or 4 real pixels only.
                let inv = select(select(0.25, 0.5, n == 2u), 1.0, n == 1u);
                cb = 224.0 * cb * inv;
                cr = 224.0 * cr * inv;
            }
            let u = code(128.0 + cb);
            let v = code(128.0 + cr);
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
