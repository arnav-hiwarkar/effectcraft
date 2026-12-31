// One pair of float vectors per grade. The low byte identifies the operation,
// the remaining bits select the channel or inversion mode. Inputs never
// depend on neighbouring pixels, so no workgroup synchronization is needed.
@compute @workgroup_size(16, 16)
fn grade_chain(@builtin(global_invocation_id) gid: vec3<u32>) {
    let p = vec2<i32>(gid.xy);
    let dims = out_dims();
    if (p.x >= dims.x || p.y >= dims.y) {
        return;
    }
    var px = textureLoad(src, p, 0);
    let depth = P.f[10].xy;
    for (var i = 0u; i < P.u[0].x; i++) {
        let tag = P.u[1u + i / 4u][i % 4u];
        var lo: vec4<f32>;
        var hi: vec4<f32>;
        if (i < 5u) {
            lo = P.f[2u * i];
            hi = P.f[2u * i + 1u];
        } else {
            // The uniform block reserves f[10] for depth. Only longer runs bind a tail.
            let j = (i - 5u) * 8u;
            lo = vec4<f32>(data[j], data[j+1u], data[j+2u], data[j+3u]);
            hi = vec4<f32>(data[j+4u], data[j+5u], data[j+6u], data[j+7u]);
        }
        px = grade_pixel(px, tag & 255u, tag >> 8u, lo, hi);
        if (depth.x > 0.0) {
            px = quantize_px(px, depth.x, depth.y);
        }
    }
    textureStore(out, p, px);
}
