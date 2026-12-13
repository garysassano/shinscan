@group(0) @binding(1) var<storage, read> bins: array<u32, 768>;

@vertex
fn vs(@builtin(vertex_index) i: u32) -> VOut { return quad(i); }

@fragment
fn fs(in: VOut) -> @location(0) vec4<f32> {
    // Scale to the tallest bin, ignoring the clipped ends.
    var top = 1u;
    for (var i = 1u; i < 255u; i++) {
        top = max(top, max(bins[i], max(bins[256u + i], bins[512u + i])));
    }
    let b = min(u32(in.uv.x * 256.0), 255u);
    let h = 1.0 - in.uv.y;
    let r = select(0.0, 1.0, f32(bins[b]) / f32(top) > h);
    let g = select(0.0, 1.0, f32(bins[256u + b]) / f32(top) > h);
    let bl = select(0.0, 1.0, f32(bins[512u + b]) / f32(top) > h);
    // misc.w > 0: drawn faint, as a backdrop (under the tone curve).
    let backdrop = P.misc.w > 0.0;
    let strength = select(0.8, P.misc.w, backdrop);
    // Outside the black and white points (tone.x, tone.y) everything is clipped: the ground is
    // darker and the bars amber, as many as there are (the levels markers sit below).
    let x = in.uv.x;
    let clipped = !backdrop && (x < P.tone.x || x > P.tone.y);
    if (clipped) {
        let any = max(r, max(g, bl));
        return encode_out(vec3<f32>(0.045) + vec3<f32>(0.95, 0.62, 0.12) * any * 0.85);
    }
    let c = vec3<f32>(0.09) + vec3<f32>(r, g, bl) * strength;
    return encode_out(c);
}
