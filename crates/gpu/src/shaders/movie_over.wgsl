fn movie_blend(dst: vec4<f32>, s: vec4<f32>) -> vec4<f32> {
    return s + dst * (1.0 - s.a);
}
