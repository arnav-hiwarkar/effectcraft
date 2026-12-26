// One invocation per 8 by 2 block, matching the producer. Ignore every
// padded sample and count the partial chroma cell at an odd edge.
struct Params {
    size: vec4<u32>,
    bg: vec4<f32>,
}

@group(0) @binding(0) var<uniform> params: Params;
@group(0) @binding(1) var<storage, read> planes: array<u32>;
@group(0) @binding(2) var<storage, read_write> bins: array<atomic<u32>>;

fn count_code(sample_index: u32, base: u32, bits: u32) {
    let lanes = 32u / bits;
    let word = planes[sample_index / lanes];
    let code = word >> ((sample_index % lanes) * bits);
    let mask = select(255u, 1023u, bits == 16u);
    atomicAdd(&bins[base + (code & mask)], 1u);
}

@compute @workgroup_size(8, 8)
fn consume(@builtin(global_invocation_id) gid: vec3<u32>) {
    let w = params.size.x;
    let h = params.size.y;
    let stride = params.size.z;
    let x = gid.x * 8u;
    let y = gid.y * 2u;
    if (x >= w || y >= h) {
        return;
    }
    let bits = select(8u, 16u, (params.size.w & 1u) != 0u);
    for (var dx = 0u; dx < min(8u, w - x); dx++) {
        let offset = y * stride + x + dx;
        count_code(offset, 0u, bits);
        if (y + 1u < h) {
            count_code(offset + stride, 0u, bits);
        }
    }
    let chroma = stride * h + gid.y * (stride / 2u) + x / 2u;
    let plane = (stride / 2u) * ((h + 1u) / 2u);
    for (var dx = 0u; dx < min(4u, (w - x + 1u) / 2u); dx++) {
        count_code(chroma + dx, 1024u, bits);
        count_code(chroma + plane + dx, 2048u, bits);
    }
}
