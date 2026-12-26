// Screen in the same order as common.wgsl's blend_pixel, mode 11.
// The coverage, matte, preserve and opacity operations precede this call.
// Screen supports HDR. Do not clamp straight colour or simplify away the
// two divisions, which would change rounding at encoder code boundaries.
fn movie_blend(dst: vec4<f32>, s: vec4<f32>) -> vec4<f32> {
    let sa = s.a;
    let da = dst.a;
    if (sa <= 0.0) {
        return dst;
    }
    if (da <= 0.0) {
        return s;
    }
    let cs = unpremul_rgb(s.rgb, sa);
    let cb = unpremul_rgb(dst.rgb, da);
    let ao = sa + da - sa * da;
    let b = cb + cs - cb * cs;
    return vec4<f32>((1.0 - da) * s.rgb + (1.0 - sa) * dst.rgb + sa * da * b, ao);
}
