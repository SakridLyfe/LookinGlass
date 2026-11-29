// Pass 1 (convert): raw capture bytes (R8Uint, one texel per byte, width =
// stride) -> RGBA8 texture at source size. Pass 2 (blit): RGBA8 -> swapchain,
// drawn into the fit/1:1 viewport.

struct Params {
    src_w: u32,
    src_h: u32,
    mode: u32,       // 0 = BGR24, 1 = YUYV
    full_range: u32, // 1 = full, 0 = limited (16-235 / 16-240)
    matrix: u32,     // 0 = BT.601, 1 = BT.709
    _p0: u32,
    _p1: u32,
    _p2: u32,
};

@group(0) @binding(0) var src: texture_2d<u32>;
@group(0) @binding(1) var<uniform> p: Params;


fn byte_at(x: u32, y: u32) -> f32 {
    return f32(textureLoad(src, vec2u(x, y), 0).r);
}

fn yuv_to_rgb(y8: f32, u8: f32, v8: f32) -> vec3f {
    var y: f32;
    var cb: f32;
    var cr: f32;
    if (p.full_range == 1u) {
        y = y8 / 255.0;
        cb = (u8 - 128.0) / 255.0;
        cr = (v8 - 128.0) / 255.0;
    } else {
        y = (y8 - 16.0) / 219.0;
        cb = (u8 - 128.0) / 224.0;
        cr = (v8 - 128.0) / 224.0;
    }
    var rgb: vec3f;
    if (p.matrix == 1u) {
        rgb = vec3f(y + 1.5748 * cr, y - 0.187324 * cb - 0.468124 * cr, y + 1.8556 * cb);
    } else {
        rgb = vec3f(y + 1.402 * cr, y - 0.344136 * cb - 0.714136 * cr, y + 1.772 * cb);
    }
    return clamp(rgb, vec3f(0.0), vec3f(1.0));
}

@fragment
fn fs_convert(in: VsOut) -> @location(0) vec4f {
    let x = u32(in.pos.x);
    let y = u32(in.pos.y);
    if (p.mode == 0u) {
        let b = x * 3u;
        var c = vec3f(byte_at(b + 2u, y), byte_at(b + 1u, y), byte_at(b, y));
        if (p.full_range == 1u) {
            c = c / 255.0;
        } else {
            c = clamp((c - 16.0) / 219.0, vec3f(0.0), vec3f(1.0));
        }
        return vec4f(c, 1.0);
    }
    // YUYV: each 4-byte macropixel is Y0 U Y1 V. Chroma is co-sited with the
    // even pixel; odd pixels average with the next macropixel's chroma.
    let base = (x >> 1u) * 4u;
    let yv = byte_at(base + (x & 1u) * 2u, y);
    var u = byte_at(base + 1u, y);
    var v = byte_at(base + 3u, y);
    if ((x & 1u) == 1u && x + 1u < p.src_w) {
        u = 0.5 * (u + byte_at(base + 5u, y));
        v = 0.5 * (v + byte_at(base + 7u, y));
    }
    return vec4f(yuv_to_rgb(yv, u, v), 1.0);
}

