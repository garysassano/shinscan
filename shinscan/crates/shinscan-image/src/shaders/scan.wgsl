// The scan, uploaded with as few bytes a pixel as hold it (see `Texel`).
@group(0) @binding(1) var img: texture_2d<u32>;

fn texel(p: vec2<i32>) -> vec3<f32> {
    let t = textureLoad(img, p, 0).rgb;
    // As 16 bits first, so that every kind of texture gives the very same number.
    let wide = select(t, t.rrr, P.lv_white.w > 0.5) * u32(P.lv_black.w);
    return vec3<f32>(wide) / 65535.0;
}
