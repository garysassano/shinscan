// Histogram plot drawn straight from the GPU bins (R, G, B, luminance; 256 each).
struct HP {
    a: vec4<f32>, // w, h (px), output already encoded, log scale
    b: vec4<f32>, // black, white, channel (0 RGB, 1..3 one, 4 luma), backdrop mode
};
@group(0) @binding(0) var<uniform> P: HP;
@group(0) @binding(1) var<storage, read> bins: array<u32, 1024>;

struct VOut { @builtin(position) pos: vec4<f32>, @location(0) uv: vec2<f32> };

// The viewport is the slot (rune-gpu-widget's Draw::quad), so the quad is the whole viewport.
@vertex
fn vs(@builtin(vertex_index) i: u32) -> VOut {
    let c = vec2<f32>(f32(i & 1u), f32(i >> 1u));
    var o: VOut;
    o.pos = vec4<f32>(c.x * 2.0 - 1.0, 1.0 - c.y * 2.0, 0.0, 1.0);
    o.uv = c;
    return o;
}

fn shown(ch: u32) -> bool {
    let sel = u32(P.b.z + 0.5);
    if (sel == 0u) { return ch < 3u; }
    return ch == sel - 1u;
}

fn level(v: f32, top: f32) -> f32 {
    if (P.a.w > 0.5) { return log2(1.0 + v) / log2(1.0 + top); }
    return v / top;
}

fn tint(ch: u32) -> vec3<f32> {
    switch ch {
        case 0u: { return vec3<f32>(0.92, 0.28, 0.26); }
        case 1u: { return vec3<f32>(0.30, 0.82, 0.38); }
        case 2u: { return vec3<f32>(0.32, 0.52, 1.0); }
        default: { return vec3<f32>(0.82, 0.82, 0.85); }
    }
}

@fragment
fn fs(in: VOut) -> @location(0) vec4<f32> {
    // Spike: per-fragment scans of the bins. The app does these sums once, in the compute pass
    // that builds the bins (a small header: top, total, shadow and highlight clip counts).
    let lo = u32(clamp(P.b.x, 0.0, 1.0) * 255.0);
    let hi = u32(clamp(P.b.y, 0.0, 1.0) * 255.0);
    var top = 1.0;
    var total = 0.0;
    var under = 0.0;
    var over = 0.0;
    for (var ch = 0u; ch < 4u; ch++) {
        if (!shown(ch)) { continue; }
        for (var i = 0u; i < 256u; i++) {
            let v = f32(bins[ch * 256u + i]);
            if (i > 0u && i < 255u) { top = max(top, v); }
            total += v;
            if (i <= lo) { under += v; }
            if (i >= hi) { over += v; }
        }
    }
    let backdrop = P.b.w > 0.5;
    let b = min(u32(in.uv.x * 256.0), 255u);
    let h = 1.0 - in.uv.y;
    var c = vec3<f32>(0.0);
    for (var ch = 0u; ch < 4u; ch++) {
        if (shown(ch) && level(f32(bins[ch * 256u + b]), top) > h) { c += tint(ch) * 0.75; }
    }
    if (backdrop) {
        c = vec3<f32>(0.075) + c * 0.22;
    } else {
        c = vec3<f32>(0.075) + c;
        // Inputs the levels clip: dimmed.
        if (in.uv.x < P.b.x || in.uv.x > P.b.y) { c = c * 0.4; }
        // Clipping indicators: a corner triangle when > 0.2% of pixels clip.
        let px = in.uv * P.a.xy;
        let size = 22.0;
        if (under / max(total, 1.0) > 0.002 && px.x + px.y < size) { c = vec3<f32>(0.35, 0.6, 1.0); }
        if (over / max(total, 1.0) > 0.002 && (P.a.x - px.x) + px.y < size) { c = vec3<f32>(1.0, 0.35, 0.3); }
    }
    c = min(c, vec3<f32>(1.0));
    return vec4<f32>(select(pow(c, vec3<f32>(2.2)), c, P.a.z > 0.5), 1.0);
}
