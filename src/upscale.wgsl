// FSR 1 style spatial upscaling for a video feed, written from the published
// FidelityFX Super Resolution 1.0 algorithm (AMD, MIT licence):
//   EASU — edge-adaptive spatial upsampling: a 12-tap, direction-aware,
//          Lanczos-like kernel, de-ringed against the nearest 2×2 texels.
//   RCAS — robust contrast-adaptive sharpening: a 5-tap cross whose
//          strength is limited so it can't overshoot local min/max.
// Works on the converted picture (SDR gamma or HDR PQ values), single frame,
// no motion vectors needed.

struct Up {
    src_w: f32,
    src_h: f32,
    out_w: f32,
    out_h: f32,
    // Viewport origin in the target (RCAS reads its input 1:1 from here).
    org_x: f32,
    org_y: f32,
    // RCAS strength: exp2(-stops), 1.0 = maximum.
    sharp: f32,
    _pad: f32,
};

@group(0) @binding(0) var tex_in: texture_2d<f32>;
@group(0) @binding(1) var<uniform> u: Up;

fn tap(p: vec2i) -> vec3f {
    let size = vec2i(textureDimensions(tex_in));
    return textureLoad(tex_in, clamp(p, vec2i(0), size - vec2i(1)), 0).rgb;
}

fn luma(c: vec3f) -> f32 {
    return c.b * 0.5 + (c.r * 0.5 + c.g);
}

// Accumulate direction and edge length for one of the four bilinear
// quadrants around the sample point.
fn easu_set(w: f32, la: f32, lb: f32, lc: f32, ld: f32, le: f32, dir: ptr<function, vec2f>, len: ptr<function, f32>) {
    let dc = ld - lc;
    let cb = lc - lb;
    var len_x = max(abs(dc), abs(cb));
    len_x = select(1.0 / len_x, 0.0, len_x == 0.0);
    let dir_x = ld - lb;
    len_x = clamp(abs(dir_x) * len_x, 0.0, 1.0);
    len_x = len_x * len_x;
    let ec = le - lc;
    let ca = lc - la;
    var len_y = max(abs(ec), abs(ca));
    len_y = select(1.0 / len_y, 0.0, len_y == 0.0);
    let dir_y = le - la;
    len_y = clamp(abs(dir_y) * len_y, 0.0, 1.0);
    len_y = len_y * len_y;
    *dir = *dir + vec2f(dir_x, dir_y) * w;
    *len = *len + (len_x + len_y) * w;
}

// One kernel tap: rotate the offset into the edge direction, scale by the
// anisotropic length, evaluate the windowed lobe.
fn easu_tap(off: vec2f, dir: vec2f, len2: vec2f, lob: f32, clp: f32, c: vec3f, acc: ptr<function, vec4f>) {
    var v = vec2f(off.x * dir.x + off.y * dir.y, off.x * (-dir.y) + off.y * dir.x);
    v = v * len2;
    let d2 = min(v.x * v.x + v.y * v.y, clp);
    var wb = 2.0 / 5.0 * d2 - 1.0;
    var wa = lob * d2 - 1.0;
    wb = wb * wb;
    wa = wa * wa;
    wb = 25.0 / 16.0 * wb - (25.0 / 16.0 - 1.0);
    let w = wb * wa;
    *acc = *acc + vec4f(c * w, w);
}

@fragment
fn fs_easu(in: VsOut) -> @location(0) vec4f {
    // Output pixel centre → input texel space.
    let scale = vec2f(u.src_w / u.out_w, u.src_h / u.out_h);
    var pp = floor(in.pos.xy) * scale + (0.5 * scale - 0.5);
    let fp = floor(pp);
    pp = pp - fp;
    let o = vec2i(fp);
    //     b c
    //   e f g h
    //   i j k l
    //     n o
    let b = tap(o + vec2i(0, -1));
    let c = tap(o + vec2i(1, -1));
    let e = tap(o + vec2i(-1, 0));
    let f = tap(o + vec2i(0, 0));
    let g = tap(o + vec2i(1, 0));
    let h = tap(o + vec2i(2, 0));
    let i = tap(o + vec2i(-1, 1));
    let j = tap(o + vec2i(0, 1));
    let k = tap(o + vec2i(1, 1));
    let l = tap(o + vec2i(2, 1));
    let n = tap(o + vec2i(0, 2));
    let oo = tap(o + vec2i(1, 2));
    let bl = luma(b);
    let cl = luma(c);
    let el = luma(e);
    let fl = luma(f);
    let gl = luma(g);
    let hl = luma(h);
    let il = luma(i);
    let jl = luma(j);
    let kl = luma(k);
    let ll = luma(l);
    let nl = luma(n);
    let ol = luma(oo);

    var dir = vec2f(0.0);
    var len = 0.0;
    easu_set((1.0 - pp.x) * (1.0 - pp.y), bl, el, fl, gl, jl, &dir, &len);
    easu_set(pp.x * (1.0 - pp.y), cl, fl, gl, hl, kl, &dir, &len);
    easu_set((1.0 - pp.x) * pp.y, fl, il, jl, kl, nl, &dir, &len);
    easu_set(pp.x * pp.y, gl, jl, kl, ll, ol, &dir, &len);

    let dir2 = dir * dir;
    var dir_r = dir2.x + dir2.y;
    let zro = dir_r < (1.0 / 32768.0);
    dir_r = select(inverseSqrt(dir_r), 1.0, zro);
    dir = select(dir, vec2f(1.0, dir.y), zro);
    dir = dir * dir_r;
    len = len * 0.5;
    len = len * len;
    let stretch = (dir.x * dir.x + dir.y * dir.y) / max(abs(dir.x), abs(dir.y));
    let len2 = vec2f(1.0 + (stretch - 1.0) * len, 1.0 - 0.5 * len);
    let lob = 0.5 + ((1.0 / 4.0 - 0.04) - 0.5) * len;
    let clp = 1.0 / lob;

    var acc = vec4f(0.0);
    easu_tap(vec2f(0.0, -1.0) - pp, dir, len2, lob, clp, b, &acc);
    easu_tap(vec2f(1.0, -1.0) - pp, dir, len2, lob, clp, c, &acc);
    easu_tap(vec2f(-1.0, 1.0) - pp, dir, len2, lob, clp, i, &acc);
    easu_tap(vec2f(0.0, 1.0) - pp, dir, len2, lob, clp, j, &acc);
    easu_tap(vec2f(0.0, 0.0) - pp, dir, len2, lob, clp, f, &acc);
    easu_tap(vec2f(-1.0, 0.0) - pp, dir, len2, lob, clp, e, &acc);
    easu_tap(vec2f(1.0, 1.0) - pp, dir, len2, lob, clp, k, &acc);
    easu_tap(vec2f(2.0, 1.0) - pp, dir, len2, lob, clp, l, &acc);
    easu_tap(vec2f(2.0, 0.0) - pp, dir, len2, lob, clp, h, &acc);
    easu_tap(vec2f(1.0, 0.0) - pp, dir, len2, lob, clp, g, &acc);
    easu_tap(vec2f(1.0, 2.0) - pp, dir, len2, lob, clp, oo, &acc);
    easu_tap(vec2f(0.0, 2.0) - pp, dir, len2, lob, clp, n, &acc);

    // De-ring: stay within the 2×2 neighbourhood's range.
    let mn = min(min(f, g), min(j, k));
    let mx = max(max(f, g), max(j, k));
    return vec4f(clamp(acc.rgb / acc.w, mn, mx), 1.0);
}

@fragment
fn fs_rcas(in: VsOut) -> @location(0) vec4f {
    //    b
    //  d e f
    //    h
    let p = vec2i(floor(in.pos.xy - vec2f(u.org_x, u.org_y)));
    let b = tap(p + vec2i(0, -1));
    let d = tap(p + vec2i(-1, 0));
    let e = tap(p);
    let f = tap(p + vec2i(1, 0));
    let h = tap(p + vec2i(0, 1));
    let mn4 = min(min(b, d), min(f, h));
    let mx4 = max(max(b, d), max(f, h));
    // How much negative lobe the neighbourhood can take before clipping.
    let hit_min = min(mn4, e) / (4.0 * mx4 + vec3f(1e-5));
    let hit_max = (1.0 - max(mx4, e)) / (4.0 * mn4 - 4.0 - vec3f(1e-5));
    let lobe_rgb = max(-hit_min, hit_max);
    let limit = 0.25 - 1.0 / 16.0;
    let lobe = max(-limit, min(max(lobe_rgb.r, max(lobe_rgb.g, lobe_rgb.b)), 0.0)) * u.sharp;
    let c = (lobe * (b + d + f + h) + e) / (4.0 * lobe + 1.0);
    return vec4f(clamp(c, vec3f(0.0), vec3f(1.0)), 1.0);
}
