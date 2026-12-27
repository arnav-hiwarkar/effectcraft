// Native NV12 A/B control. Take the same RGB8 rounding step as yuv420,
// including its background and dither. The attachment handles BGRA order.
@vertex
fn bgra_vertex(@builtin(vertex_index) vertex: u32) -> @builtin(position) vec4<f32> {
    let x = select(-1.0, 3.0, vertex == 1u);
    let y = select(-1.0, 3.0, vertex == 2u);
    return vec4<f32>(x, y, 0.0, 1.0);
}

@fragment
fn bgra_pixel(@builtin(position) at: vec4<f32>) -> @location(0) vec4<f32> {
    return vec4<f32>(px(u32(at.x), u32(at.y)), 1.0);
}
