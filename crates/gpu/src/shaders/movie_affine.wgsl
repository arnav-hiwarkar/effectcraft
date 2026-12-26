// Two inverse rows and clipped bounds from ops::warp_plan. Host admission
// requires a constant homogeneous divisor of one and no mip reduction.
struct Shift {
    row0: vec4<f32>,
    row1: vec4<f32>,
    bounds: vec4<u32>,
}

fn shutter_sample(pos: vec2<u32>, shift: Shift) -> vec4<f32> {
    if (any(pos < shift.bounds.xy) || any(pos >= shift.bounds.zw)) {
        return vec4<f32>(0.0);
    }
    // Preserve warp_at's absolute pixel centres and operation order.
    let fx = f32(pos.x) + 0.5;
    let fy = f32(pos.y) + 0.5;
    let px = shift.row0.x * fx + shift.row0.y * fy + shift.row0.z;
    let py = shift.row1.x * fx + shift.row1.y * fy + shift.row1.z;
    let dims = textureDimensions(foreground);
    if (px < -1.0 || py < -1.0 || px > f32(dims.x) + 1.0 || py > f32(dims.y) + 1.0) {
        return vec4<f32>(0.0);
    }
    return layer_bilinear(vec2<f32>(px, py), vec2<i32>(dims), vec2<u32>(1u));
}
