// A single source, translated at each shutter sample. Each record is one
// uniform slot. The order and weight match ops::accumulate_warps.
struct Shift {
    origin: vec2<f32>,
    axes: vec2<u32>,
}

fn shutter_sample(pos: vec2<u32>, shift: Shift) -> vec4<f32> {
    return layer_pixel(pos, shift.origin, shift.axes);
}
