// Optional third input. The map pass already applied fitting and inversion.
@group(1) @binding(0) var blur_map: texture_2d<f32>;

@compute @workgroup_size(16, 16)
fn fxn_cb_direct(@builtin(global_invocation_id) gid: vec3<u32>) {
    let p = fxn_pixel(gid);
    if (p.x >= 0) {
        fxn_cb_mix(p, textureLoad(blur_map, p, 0).x);
    }
}
