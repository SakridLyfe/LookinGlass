// Pass 1 (convert): raw capture bytes (R8Uint, one texel per byte, width =
// stride) -> 10-bit RGB texture at source size (SDR, PQ, or tonemapped). Pass 2 (blit): RGBA8 -> swapchain,
// drawn into the fit/1:1 viewport.

struct Params {
    src_w: u32,
    src_h: u32,
    mode: u32,       // 0 = BGR24, 1 = YUYV
    full_range: u32, // 1 = full, 0 = limited (16-235 / 16-240)
    matrix: u32,     // 0 = BT.601, 1 = BT.709, 2 = BT.2020
    hdr_in: u32,     // 1 = source is HDR10 (PQ, BT.2020)
    hdr_out: u32,    // 1 = swapchain is HDR10: pass PQ through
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
    if (p.matrix == 2u) {
        rgb = vec3f(y + 1.4746 * cr, y - 0.16455 * cb - 0.57135 * cr, y + 1.8814 * cb);
    } else if (p.matrix == 1u) {
        rgb = vec3f(y + 1.5748 * cr, y - 0.187324 * cb - 0.468124 * cr, y + 1.8556 * cb);
    } else {
        rgb = vec3f(y + 1.402 * cr, y - 0.344136 * cb - 0.714136 * cr, y + 1.772 * cb);
    }
    return clamp(rgb, vec3f(0.0), vec3f(1.0));
}

// ---- HDR10 → SDR (used when the source is HDR but the display path isn't)

// SMPTE ST 2084 (PQ) signal [0,1] → luminance in nits.
fn pq_to_nits(e: vec3f) -> vec3f {
    let m1 = 0.1593017578125;
    let m2 = 78.84375;
    let c1 = 0.8359375;
    let c2 = 18.8515625;
    let c3 = 18.6875;
    let ep = pow(max(e, vec3f(0.0)), vec3f(1.0 / m2));
    let num = max(ep - c1, vec3f(0.0));
    let den = c2 - c3 * ep;
    return 10000.0 * pow(num / den, vec3f(1.0 / m1));
}

fn srgb_oetf(l: vec3f) -> vec3f {
    let lo = l * 12.92;
    let hi = 1.055 * pow(l, vec3f(1.0 / 2.4)) - 0.055;
    return select(hi, lo, l <= vec3f(0.0031308));
}

// Nits shown as SDR white when tonemapping. BT.2408 says 203; 140 matches
// the card's own (Elgato) HDR→SDR conversion in mid-tones while keeping
// more highlight detail (measured on a dusk scene: median luma 55 vs 60).
const SDR_WHITE: f32 = 140.0;

// PQ BT.2020 → sRGB BT.709 at SDR_WHITE.
// Like BT.2390's EETF: luminance up to a knee (75 % of SDR white) is left
// untouched; above it, highlights roll off smoothly (C1-continuous) so that
// 1000 nits lands exactly on SDR white.
fn tonemap_pq_to_srgb(pq: vec3f) -> vec3f {
    let lin2020 = pq_to_nits(pq) / SDR_WHITE;
    let r = 1.6605 * lin2020.r - 0.5876 * lin2020.g - 0.0728 * lin2020.b;
    let g = -0.1246 * lin2020.r + 1.1329 * lin2020.g - 0.0083 * lin2020.b;
    let b = -0.0182 * lin2020.r - 0.1006 * lin2020.g + 1.1187 * lin2020.b;
    var c = max(vec3f(r, g, b), vec3f(0.0));
    let lum = dot(c, vec3f(0.2126, 0.7152, 0.0722));
    let knee = 0.75;
    let wp = 1000.0 / SDR_WHITE;
    if (lum > knee) {
        let t = (lum - knee) / (1.0 - knee);
        let tw = (wp - knee) / (1.0 - knee);
        let m = t * (1.0 + t / (tw * tw)) / (1.0 + t);
        let mapped = knee + (1.0 - knee) * min(m, 1.0);
        c = c * (mapped / lum);
    }
    return srgb_oetf(clamp(c, vec3f(0.0), vec3f(1.0)));
}

// Signal [0,1] → what the intermediate texture holds: the same signal
// (SDR, or PQ for an HDR10 swapchain), or tonemapped sRGB.
fn finish(c: vec3f) -> vec4f {
    if (p.hdr_in == 1u && p.hdr_out == 0u) {
        return vec4f(tonemap_pq_to_srgb(c), 1.0);
    }
    return vec4f(c, 1.0);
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
        return finish(c);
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
    return finish(yuv_to_rgb(yv, u, v));
}

