// The CPU already resolved placement and track matte. One f32 per pixel,
// tightly packed in data. u[1].xy and .zw locate the patch in src and aux.
// u[0].x = blend mode, f[0] = opacity, levels, reciprocal levels.
@compute @workgroup_size(16, 16)
fn adjust_alpha(@builtin(global_invocation_id) gid: vec3<u32>) {
    let dims = out_dims();
    let p = vec2<i32>(gid.xy);
    if (any(p >= dims)) {
        return;
    }
    let coverage = data[gid.y * u32(dims.x) + gid.x];
    let base = textureLoad(src, p + vec2<i32>(P.u[1].xy), 0);
    let adjusted = textureLoad(aux, p + vec2<i32>(P.u[1].zw), 0);
    let mode = P.u[0].x;
    let opacity = P.f[0].x;
    var result = base;
    if (mode == 0u) {
        // Normal is adjustment interpolation, including unclamped coverage.
        result = base + (adjusted - base) * (coverage * opacity);
    } else {
        // Screen follows matte(Alpha) then blend_full. Test transparency
        // before applying layer opacity, exactly as blend_full does.
        let masked = adjusted * clamp(coverage, 0.0, 1.0);
        if (!(masked.w <= 0.0)) {
            result = blend_pixel(mode, base, masked * opacity, 0.5);
        }
    }
    store_q(p, result, P.f[0].y, P.f[0].z);
}
