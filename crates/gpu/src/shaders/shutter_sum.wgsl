// Ordered weighted warp accumulation. Each ten-float record contains
// warp_at's clipped canvas bounds and two rows of an affine inverse.
// u[0] = (origin x, origin y, active count, sampling), f[0].x = 1 / total count.
// Bit i of u[1].x repeats the preceding fetch, including its bounds miss.
@compute @workgroup_size(16, 16)
fn shutter_sum(@builtin(global_invocation_id) gid: vec3<u32>) {
    let p = vec2<i32>(gid.xy);
    if (any(p >= out_dims())) {
        return;
    }
    let xy = vec2<f32>(gid.xy + P.u[0].xy) + vec2<f32>(0.5);
    let sz = vec2<f32>(textureDimensions(src));
    var sum = vec4<f32>(0.0);
    var colour = vec4<f32>(0.0);
    var hit = false;
    for (var i = 0u; i < P.u[0].z; i++) {
        if ((P.u[1].x & (1u << i)) != 0u) {
            if (hit) {
                sum = sum + colour * P.f[0].x;
            }
            continue;
        }
        hit = false;
        let j = i * 10u;
        if (xy.x < data[j] || xy.y < data[j + 1u] || xy.x > data[j + 2u] || xy.y > data[j + 3u]) {
            continue;
        }
        let px = data[j + 4u] * xy.x + data[j + 5u] * xy.y + data[j + 6u];
        let py = data[j + 7u] * xy.x + data[j + 8u] * xy.y + data[j + 9u];
        if (px < -1.0 || py < -1.0 || px > sz.x + 1.0 || py > sz.y + 1.0) {
            continue;
        }
        colour = sample(src, P.u[0].w, px, py);
        hit = true;
        sum = sum + colour * P.f[0].x;
    }
    textureStore(out, p, sum);
}
