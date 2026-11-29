// Pass 2 (blit): RGBA8 -> swapchain, drawn into the fit/1:1 viewport.

@group(0) @binding(0) var rgb_tex: texture_2d<f32>;
@group(0) @binding(1) var rgb_samp: sampler;

@fragment
fn fs_blit(in: VsOut) -> @location(0) vec4f {
    return textureSample(rgb_tex, rgb_samp, in.uv);
}
