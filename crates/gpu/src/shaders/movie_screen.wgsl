// Match blend_pixel's HDR Screen branch. Retain the division and
// premultiplication order even where an algebraic shortcut looks possible.
fn movie_blend(dst: vec4<f32>, s: vec4<f32>) -> vec4<f32> {
    let sa = s.a;
    let da = dst.a;
    if (sa <= 0.0) { return dst; }
    if (da <= 0.0) { return s; }
    let cs = unpremul_rgb(s.rgb, sa);
    let cb = unpremul_rgb(dst.rgb, da);
    let b = cb + cs - cb * cs;
    let ao = sa + da - sa * da;
    return vec4<f32>((1.0 - da) * s.rgb + (1.0 - sa) * dst.rgb + sa * da * b, ao);
}
