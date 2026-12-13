@group(0) @binding(1) var img: texture_2d<u32>;

fn raw_at(p: vec2<i32>) -> vec3<f32> {
    let dim = vec2<i32>(P.sizes.zw);
    let q = clamp(p, vec2<i32>(0), dim - vec2<i32>(1));
    return vec3<f32>(textureLoad(img, q, 0).rgb) / 65535.0;
}

fn bilinear(p: vec2<f32>) -> vec3<f32> {
    let q = p - vec2<f32>(0.5);
    let i = vec2<i32>(floor(q));
    let f = fract(q);
    let top = mix(raw_at(i), raw_at(i + vec2<i32>(1, 0)), f.x);
    let bottom = mix(raw_at(i + vec2<i32>(0, 1)), raw_at(i + vec2<i32>(1, 1)), f.x);
    return mix(top, bottom, f.y);
}

@vertex
fn vs(@builtin(vertex_index) i: u32) -> VOut { return quad(i); }

@fragment
fn fs(in: VOut) -> @location(0) vec4<f32> {
    let local = in.uv * P.rect.zw;
    let zoom = P.view.z;
    let ip = P.view.xy + (local - P.rect.zw * 0.5) / zoom;
    if (any(ip < vec2<f32>(0.0)) || any(ip >= P.sizes.zw)) {
        if (P.misc.w < 0.0) {
            discard;
        }
        return encode_out(vec3<f32>(P.misc.w)); // the canvas backdrop
    }
    var raw: vec3<f32>;
    if (zoom >= 1.0) {
        raw = bilinear(ip);
    } else {
        // Box filter over the pixel's footprint, up to 6×6 taps.
        let foot = 1.0 / zoom;
        let n = clamp(i32(ceil(foot)), 1, 6);
        let step = foot / f32(n);
        var acc = vec3<f32>(0.0);
        for (var y = 0; y < n; y++) {
            for (var x = 0; x < n; x++) {
                let o = (vec2<f32>(f32(x), f32(y)) + vec2<f32>(0.5)) * step - vec2<f32>(foot * 0.5);
                acc += raw_at(vec2<i32>(floor(ip + o)));
            }
        }
        raw = acc / f32(n * n);
    }
    return encode_out(develop(raw));
}
