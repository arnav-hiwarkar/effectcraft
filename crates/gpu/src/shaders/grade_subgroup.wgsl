// Vote before any edge lane exits. No assumption about subgroup width or
// the mapping of local IDs to lanes. Signed zero and hidden RGB take the
// original arithmetic path, as does every mixed subgroup.
@compute @workgroup_size(16, 16)
fn grade_subgroup(@builtin(global_invocation_id) gid: vec3<u32>) {
    let p = vec2<i32>(gid.xy);
    let inside = all(p < out_dims());
    var px = vec4<f32>(0.0);
    if (inside) {
        px = textureLoad(src, p, 0);
    }
    let empty = subgroupAll(all(bitcast<vec4<u32>>(px) == vec4<u32>(0u)));
    if (!inside) {
        return;
    }
    if (!empty) {
        let depth = bitcast<vec2<f32>>(P.u[0].yz);
        for (var i = 0u; i < P.u[0].x; i++) {
            let tag = P.u[1u + i / 4u][i % 4u];
            let base = tag >> 16u;
            let op = tag & 255u;
            let hi = P.f[base + select(0u, 1u, op == 1u)];
            px = grade_pixel(px, op, (tag >> 8u) & 255u, P.f[base], hi);
            if (depth.x > 0.0) {
                px = quantize_px(px, depth.x, depth.y);
            }
        }
    }
    textureStore(out, p, px);
}
