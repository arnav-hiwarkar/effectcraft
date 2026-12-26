// Tags store the operation, mode and first parameter vector. A one-vector
// grade ignores its second argument, which can be the depth vector.
@compute @workgroup_size(16, 16)
fn grade_chain(@builtin(global_invocation_id) gid: vec3<u32>) {
    let p = vec2<i32>(gid.xy);
    let dims = out_dims();
    if (p.x >= dims.x || p.y >= dims.y) {
        return;
    }
    var px = textureLoad(src, p, 0);
    let depth = P.f[11].xy;
    for (var i = 0u; i < P.u[0].x; i++) {
        let tag = P.u[1u + i / 4u][i % 4u];
        let slot = tag >> 16u;
        px = grade_pixel(px, tag & 255u, (tag >> 8u) & 255u, P.f[slot], P.f[slot + 1u]);
        if (depth.x > 0.0) {
            px = quantize_px(px, depth.x, depth.y);
        }
    }
    textureStore(out, p, px);
}
