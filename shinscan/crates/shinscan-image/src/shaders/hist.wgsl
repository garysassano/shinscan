@group(0) @binding(1) var img: texture_2d<u32>;
@group(0) @binding(2) var<storage, read_write> bins: array<atomic<u32>, 768>;
var<workgroup> local_bins: array<atomic<u32>, 768>;

// One invocation per sample point (every `stride` pixels); per-workgroup bins, then merged.
@compute @workgroup_size(16, 16)
fn accumulate(@builtin(global_invocation_id) gid: vec3<u32>, @builtin(local_invocation_index) li: u32) {
    for (var i = li; i < 768u; i += 256u) { atomicStore(&local_bins[i], 0u); }
    workgroupBarrier();
    let stride = u32(P.misc.y);
    let p = gid.xy * stride;
    let dim = vec2<u32>(P.sizes.zw);
    if (all(p < dim)) {
        let raw = vec3<f32>(textureLoad(img, vec2<i32>(p), 0).rgb) / 65535.0;
        let c = develop(raw);
        let b = vec3<u32>(clamp(c * 255.0 + vec3<f32>(0.5), vec3<f32>(0.0), vec3<f32>(255.0)));
        atomicAdd(&local_bins[b.x], 1u);
        atomicAdd(&local_bins[256u + b.y], 1u);
        atomicAdd(&local_bins[512u + b.z], 1u);
    }
    workgroupBarrier();
    for (var i = li; i < 768u; i += 256u) {
        let v = atomicLoad(&local_bins[i]);
        if (v > 0u) { atomicAdd(&bins[i], v); }
    }
}
