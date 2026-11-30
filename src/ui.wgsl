// Pass 3 (UI composite): the overlay/menus, rendered by egui into an RGBA8
// texture (premultiplied, sRGB-encoded), blended over the swapchain. On an
// HDR10 swapchain the UI is converted to PQ at SDR reference white so it
// looks the same as in SDR (not washed out, not blinding).

struct UiParams {
    hdr: u32,
    white_nits: f32,
    _a: u32,
    _b: u32,
};

@group(0) @binding(0) var ui_tex: texture_2d<f32>;
@group(0) @binding(1) var ui_samp: sampler;
@group(0) @binding(2) var<uniform> up: UiParams;

fn srgb_to_linear(c: vec3f) -> vec3f {
    let lo = c / 12.92;
    let hi = pow((c + 0.055) / 1.055, vec3f(2.4));
    return select(hi, lo, c <= vec3f(0.04045));
}

fn nits_to_pq(n: vec3f) -> vec3f {
    let m1 = 0.1593017578125;
    let m2 = 78.84375;
    let c1 = 0.8359375;
    let c2 = 18.8515625;
    let c3 = 18.6875;
    let y = pow(clamp(n / 10000.0, vec3f(0.0), vec3f(1.0)), vec3f(m1));
    return pow((c1 + c2 * y) / (1.0 + c3 * y), vec3f(m2));
}

@fragment
fn fs_ui(in: VsOut) -> @location(0) vec4f {
    let c = textureSample(ui_tex, ui_samp, in.uv);
    if (up.hdr == 0u) {
        return c;
    }
    if (c.a <= 0.0) {
        return vec4f(0.0);
    }
    let lin709 = srgb_to_linear(clamp(c.rgb / c.a, vec3f(0.0), vec3f(1.0)));
    let lin2020 = vec3f(
        0.6274 * lin709.r + 0.3293 * lin709.g + 0.0433 * lin709.b,
        0.0691 * lin709.r + 0.9195 * lin709.g + 0.0114 * lin709.b,
        0.0164 * lin709.r + 0.0880 * lin709.g + 0.8956 * lin709.b,
    );
    return vec4f(nits_to_pq(lin2020 * up.white_nits) * c.a, c.a);
}
