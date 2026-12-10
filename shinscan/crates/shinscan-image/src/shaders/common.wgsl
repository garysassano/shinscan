// Shared by every scan-core shader. Keep `Params` in sync with shinscan_image::Params.
struct Params {
    rect: vec4<f32>,   // x, y, w, h in target pixels
    sizes: vec4<f32>,  // target w, h, image w, h
    view: vec4<f32>,   // centre x, y (image px), zoom (target px per image px), encoded flag
    base: vec4<f32>,   // film base rgb, invert flag
    tone: vec4<f32>,   // black, white, gamma, exposure (stops)
    misc: vec4<f32>,   // dmax (stops), histogram stride, sRGB-input flag, backdrop grey
    lv_black: vec4<f32>, // per-channel levels (samplers): black rgb
    lv_white: vec4<f32>, // white rgb
    lv_gamma: vec4<f32>, // gamma rgb
};
@group(0) @binding(0) var<uniform> P: Params;

fn srgb_to_linear(c: vec3<f32>) -> vec3<f32> {
    return select(pow((c + vec3<f32>(0.055)) / 1.055, vec3<f32>(2.4)), c / 12.92, c <= vec3<f32>(0.04045));
}

// Raw scanner values (0..1; linear, or sRGB-encoded when misc.z is set) to display-encoded
// values (0..1).
fn develop(raw: vec3<f32>) -> vec3<f32> {
    let srgb = P.misc.z > 0.5;
    var v = raw;
    if (P.base.w > 0.5) {
        // Negative: density above the film base, in stops, over the density range.
        var lin = v;
        var base = P.base.rgb;
        if (srgb) {
            lin = srgb_to_linear(v);
            base = srgb_to_linear(base);
        }
        let d = log2(max(base, vec3<f32>(1e-6)) / max(lin, vec3<f32>(1e-6)));
        v = max(d, vec3<f32>(0.0)) / max(P.misc.x, 1e-3);
    } else if (!srgb) {
        v = pow(max(v, vec3<f32>(0.0)), vec3<f32>(1.0 / 2.2));
    }
    v = v * exp2(P.tone.w);
    v = clamp((v - P.lv_black.rgb) / max(P.lv_white.rgb - P.lv_black.rgb, vec3<f32>(1e-4)), vec3<f32>(0.0), vec3<f32>(1.0));
    v = pow(v, 1.0 / max(P.lv_gamma.rgb, vec3<f32>(1e-3)));
    v = clamp((v - vec3<f32>(P.tone.x)) / max(P.tone.y - P.tone.x, 1e-4), vec3<f32>(0.0), vec3<f32>(1.0));
    return pow(v, vec3<f32>(1.0 / max(P.tone.z, 1e-3)));
}

struct VOut { @builtin(position) pos: vec4<f32>, @location(0) uv: vec2<f32> };

// A rect drawn as a 4-vertex triangle strip.
fn quad(i: u32) -> VOut {
    let corner = vec2<f32>(f32(i & 1u), f32(i >> 1u));
    let at = (P.rect.xy + corner * P.rect.zw) / P.sizes.xy * 2.0 - 1.0;
    var o: VOut;
    o.pos = vec4<f32>(at.x, -at.y, 0.0, 1.0);
    o.uv = corner;
    return o;
}

// Display-encoded colour to what the target wants (it encodes on write when not `encoded`).
fn encode_out(c: vec3<f32>) -> vec4<f32> {
    return vec4<f32>(select(pow(c, vec3<f32>(2.2)), c, P.view.w > 0.5), 1.0);
}
