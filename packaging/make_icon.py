#!/usr/bin/env python3
"""Generate the LookinGlass icon: a glass lens with a world inside it.

KDE/Plasma renders icons with Qt SVG, which ignores clipPath and mask, so
every shape that could cross the lens edge is pre-clipped here in code
(polygons by Sutherland-Hodgman against a fine polygonal circle, lines
analytically). The rim is a translucent glass ring the desktop shows through.

    python3 packaging/make_icon.py [scene] > packaging/lookinglass.svg   (default: grove)
    scenes: street, islands, aurora, cosmos, castle, reef, grove, dunes, skywhale
"""
import math
import random
import sys

CX, CY = 64.0, 64.0
R_SCENE = 47.5
R_GLASS_OUT = 55.0
N = 160


# ---------------------------------------------------------------- geometry

def circle_poly(r, cx=CX, cy=CY, n=N):
    return [(cx + r * math.cos(2 * math.pi * k / n), cy + r * math.sin(2 * math.pi * k / n)) for k in range(n)]


def _ccw(poly):
    area = sum(poly[i][0] * poly[(i + 1) % len(poly)][1] - poly[(i + 1) % len(poly)][0] * poly[i][1]
               for i in range(len(poly)))
    return poly if area > 0 else poly[::-1]


CLIP = _ccw(circle_poly(R_SCENE))


def clip_polygon(subject, clip=CLIP):
    """Sutherland-Hodgman: clip `subject` by the convex `clip` polygon."""
    def inside(p, a, b):
        return (b[0] - a[0]) * (p[1] - a[1]) - (b[1] - a[1]) * (p[0] - a[0]) >= 0

    def inter(p, q, a, b):
        x1, y1, x2, y2 = p[0], p[1], q[0], q[1]
        x3, y3, x4, y4 = a[0], a[1], b[0], b[1]
        den = (x1 - x2) * (y3 - y4) - (y1 - y2) * (x3 - x4)
        t = ((x1 - x3) * (y3 - y4) - (y1 - y3) * (x3 - x4)) / den
        return (x1 + t * (x2 - x1), y1 + t * (y2 - y1))

    out = subject
    for i in range(len(clip)):
        a, b = clip[i], clip[(i + 1) % len(clip)]
        inp, out = out, []
        if not inp:
            break
        s = inp[-1]
        for e in inp:
            if inside(e, a, b):
                if not inside(s, a, b):
                    out.append(inter(s, e, a, b))
                out.append(e)
            elif inside(s, a, b):
                out.append(inter(s, e, a, b))
            s = e
    return out


def clip_line(p, q, r=R_SCENE):
    dx, dy = q[0] - p[0], q[1] - p[1]
    fx, fy = p[0] - CX, p[1] - CY
    a = dx * dx + dy * dy
    b = 2 * (fx * dx + fy * dy)
    c = fx * fx + fy * fy - r * r
    disc = b * b - 4 * a * c
    if disc <= 0:
        return None
    sq = math.sqrt(disc)
    t0, t1 = max(0.0, (-b - sq) / (2 * a)), min(1.0, (-b + sq) / (2 * a))
    if t0 >= t1:
        return None
    return (p[0] + t0 * dx, p[1] + t0 * dy), (p[0] + t1 * dx, p[1] + t1 * dy)


def pathd(pts):
    return "M" + " L".join(f"{x:.2f} {y:.2f}" for x, y in pts) + " Z"


# ------------------------------------------------------------ svg helpers

def poly(pts, attrs, clip=True):
    """Polygon (optionally clipped to the lens)."""
    pts = clip_polygon(pts) if clip else pts
    return f'<path d="{pathd(pts)}" {attrs}/>' if len(pts) >= 3 else ""


def disc(cx, cy, r, attrs, n=48):
    """Circle; clipped as a polygon if it crosses the lens edge."""
    if math.hypot(cx - CX, cy - CY) + r <= R_SCENE:
        return f'<circle cx="{cx:.2f}" cy="{cy:.2f}" r="{r:.2f}" {attrs}/>'
    return poly(circle_poly(r, cx, cy, n), attrs)


def seg(p, q, attrs):
    s = clip_line(p, q)
    if not s:
        return ""
    (x1, y1), (x2, y2) = s
    return f'<path d="M{x1:.2f} {y1:.2f} L{x2:.2f} {y2:.2f}" {attrs}/>'


def ridge(points, bottom=130):
    """Mountain/terrain silhouette: polyline across, closed at the bottom."""
    return [(points[0][0], bottom)] + points + [(points[-1][0], bottom)]


def lin(id_, x1, y1, x2, y2, stops):
    s = "".join(f'<stop offset="{o}" stop-color="{c}"' + (f' stop-opacity="{a}"' if a is not None else "") + "/>"
                for o, c, a in [(st + (None,))[:3] for st in stops])
    return (f'<linearGradient id="{id_}" x1="{x1}" y1="{y1}" x2="{x2}" y2="{y2}" '
            f'gradientUnits="userSpaceOnUse">{s}</linearGradient>')


def rad(id_, cx, cy, r, stops):
    s = "".join(f'<stop offset="{o}" stop-color="{c}"' + (f' stop-opacity="{a}"' if a is not None else "") + "/>"
                for o, c, a in [(st + (None,))[:3] for st in stops])
    return f'<radialGradient id="{id_}" cx="{cx}" cy="{cy}" r="{r}" gradientUnits="userSpaceOnUse">{s}</radialGradient>'


def stars(seed, count, y_max, color="#ffffff", rmin=0.45, rmax=1.1):
    rnd = random.Random(seed)
    out = []
    while len(out) < count:
        x, y = rnd.uniform(18, 110), rnd.uniform(16, y_max)
        if math.hypot(x - CX, y - CY) < R_SCENE - 3:
            r = rnd.uniform(rmin, rmax)
            out.append(f'<circle cx="{x:.1f}" cy="{y:.1f}" r="{r:.2f}" fill="{color}" fill-opacity="{rnd.uniform(0.55, 1):.2f}"/>')
    return out


def sky(grad_id):
    return f'<circle cx="{CX}" cy="{CY}" r="{R_SCENE}" fill="url(#{grad_id})"/>'


# ------------------------------------------------------------------ scenes

def scene_street():
    defs = [
        lin("sky", 0, 16, 0, 70, [(0, "#7cc4ff"), (1, "#e6f4ff")]),
        lin("street", 0, 62, 0, 112, [(0, "#a3acb9"), (1, "#374151")]),
        lin("left", 16, 0, 58, 0, [(0, "#ea580c"), (1, "#fdba74")]),
        lin("right", 112, 0, 70, 0, [(0, "#0d9488"), (1, "#99f6e4")]),
    ]
    el = [sky("sky"),
          poly([(0, 100), (58, 62), (70, 62), (128, 100), (128, 128), (0, 128)], 'fill="url(#street)"'),
          poly([(0, 8), (58, 52), (58, 62), (0, 100)], 'fill="url(#left)"'),
          poly([(128, 4), (70, 52), (70, 62), (128, 100)], 'fill="url(#right)"')]
    for p, q, c in [((6, 30), (50, 55), "#fff7ed"), ((6, 50), (50, 59), "#fff7ed"),
                    ((122, 28), (78, 55), "#f0fdfa"), ((122, 49), (78, 59), "#f0fdfa")]:
        el.append(seg(p, q, f'stroke="{c}" stroke-width="3" stroke-dasharray="4 3" fill="none" opacity="0.85"'))
    for p, q, w in [((62.5, 62), (40, 128), 2.6), ((65.5, 62), (88, 128), 2.6)]:
        el.append(seg(p, q, f'stroke="#f8fafc" stroke-width="{w}" stroke-linecap="round" fill="none"'))
    return defs, el


def scene_islands():
    """Dusk sky, two moons, a floating island with a waterfall over clouds."""
    defs = [
        lin("sky", 0, 16, 0, 100, [(0, "#2e1065"), (0.45, "#a855f7"), (0.75, "#f472b6"), (1, "#fcd34d")]),
        lin("grass", 0, 60, 0, 70, [(0, "#86efac"), (1, "#16a34a")]),
        lin("rock", 0, 66, 0, 100, [(0, "#7c3aed"), (1, "#312e81")]),
        lin("fall", 0, 68, 0, 100, [(0, "#e0f2fe"), (1, "#7dd3fc", 0.2)]),
        lin("cloud", 0, 88, 0, 112, [(0, "#fdf4ff"), (1, "#f0abfc")]),
        rad("moonglow", 84, 36, 16, [(0.5, "#fef9c3", 0.35), (1, "#fef9c3", 0)]),
    ]
    el = [sky("sky")]
    el += stars(7, 22, 56)
    el += [disc(84, 36, 16, 'fill="url(#moonglow)"'),
           disc(84, 36, 9, 'fill="#fefce8"'),
           disc(81, 33, 2.0, 'fill="#e7e5e4" fill-opacity="0.8"'),
           disc(87, 39, 1.3, 'fill="#e7e5e4" fill-opacity="0.8"'),
           disc(42, 30, 3.5, 'fill="#fbcfe8"')]
    # small distant island
    el += [poly([(92, 62), (106, 61), (104, 64), (99, 72), (95, 64)], 'fill="url(#rock)"', clip=True),
           poly([(91, 61.5), (107, 60.5), (106, 63), (92, 63.5)], 'fill="#4ade80"')]
    # main island: grassy top, rocky underside tapering down
    top = [(30, 66), (40, 61), (52, 59), (66, 58), (80, 60), (90, 64), (88, 68), (32, 69)]
    under = [(32, 68), (88, 67), (82, 76), (72, 84), (64, 98), (56, 86), (44, 78)]
    el += [poly(under, 'fill="url(#rock)"'),
           poly(top, 'fill="url(#grass)"')]
    # waterfall off the right edge, into the clouds
    el += [poly([(76, 66), (81, 66), (82, 100), (75, 100)], 'fill="url(#fall)"')]
    # tree and glowing crystal
    el += [poly([(46, 60), (51, 46), (56, 60)], 'fill="#15803d"'),
           poly([(48, 52), (51, 41), (54, 52)], 'fill="#22c55e"'),
           poly([(60, 58), (63, 48), (66, 58), (63, 61)], 'fill="#67e8f9"'),
           disc(63, 53, 5, 'fill="#a5f3fc" fill-opacity="0.25"')]
    # cloud sea
    el += [disc(x, y, r, 'fill="url(#cloud)"') for x, y, r in
           [(22, 104, 14), (40, 100, 12), (58, 106, 13), (78, 101, 12), (98, 104, 14), (64, 116, 18)]]
    return defs, el


def scene_aurora():
    """Night sky with aurora over snowy peaks and a lit tower by a frozen lake."""
    defs = [
        lin("sky", 0, 16, 0, 90, [(0, "#020617"), (0.7, "#1e1b4b"), (1, "#312e81")]),
        lin("aur1", 0, 22, 0, 66, [(0, "#a7f3d0", 0), (0.45, "#34d399", 0.85), (1, "#22d3ee", 0)]),
        lin("aur2", 0, 18, 0, 60, [(0, "#f0abfc", 0), (0.5, "#c084fc", 0.6), (1, "#818cf8", 0)]),
        lin("far", 0, 50, 0, 80, [(0, "#c7d2fe"), (1, "#6366f1")]),
        lin("near", 0, 58, 0, 90, [(0, "#f8fafc"), (1, "#94a3b8")]),
        lin("lake", 0, 84, 0, 112, [(0, "#a5b4fc"), (1, "#1e1b4b")]),
    ]
    el = [sky("sky")]
    el += stars(3, 26, 70)
    wave = lambda y0, amp, ph, thick: (
        [(x, y0 + amp * math.sin(x / 13 + ph)) for x in range(10, 120, 4)]
        + [(x, y0 + thick + amp * math.sin(x / 13 + ph + 0.6)) for x in range(118, 8, -4)])
    el += [poly(wave(26, 7, 0.5, 26), 'fill="url(#aur2)"'),
           poly(wave(30, 8, 2.0, 30), 'fill="url(#aur1)"')]
    el += [poly(ridge([(10, 76), (26, 58), (36, 66), (52, 50), (64, 62), (78, 48), (94, 64), (104, 56), (120, 72)]),
                'fill="url(#far)"'),
           poly(ridge([(10, 86), (30, 66), (44, 78), (60, 64), (74, 80), (90, 70), (120, 88)]), 'fill="url(#near)"')]
    el += [poly([(0, 88), (128, 88), (128, 128), (0, 128)], 'fill="url(#lake)"')]
    # aurora reflection on the lake
    el += [poly([(34, 92), (94, 92), (86, 104), (42, 104)], 'fill="#34d399" fill-opacity="0.22"')]
    # tower with warm window
    el += [poly([(77, 88), (77, 70), (79, 64), (81, 70), (81, 88)], 'fill="#1e293b"', clip=False),
           poly([(76, 71), (79, 61), (82, 71)], 'fill="#334155"', clip=False),
           f'<rect x="78.2" y="74" width="1.6" height="3" fill="#fbbf24"/>',
           disc(79, 75.5, 4, 'fill="#fbbf24" fill-opacity="0.25"')]
    return defs, el


def scene_cosmos():
    """Nebula, a ringed planet, its moon and a comet."""
    defs = [
        rad("space", 58, 52, 60, [(0, "#4c1d95"), (0.55, "#1e1b4b"), (1, "#020617")]),
        rad("neb1", 44, 44, 26, [(0, "#f472b6", 0.55), (1, "#f472b6", 0)]),
        rad("neb2", 86, 82, 30, [(0, "#22d3ee", 0.45), (1, "#22d3ee", 0)]),
        lin("planet", 52, 52, 82, 84, [(0, "#fde68a"), (0.5, "#fb923c"), (1, "#9a3412")]),
        lin("ring", 30, 0, 98, 0, [(0, "#fef3c7", 0.2), (0.5, "#fef3c7", 0.95), (1, "#fef3c7", 0.2)]),
        lin("comet", 30, 30, 50, 44, [(0, "#ffffff", 0), (1, "#e0f2fe", 0.95)]),
    ]
    el = [sky("space"),
          disc(44, 44, 26, 'fill="url(#neb1)"'),
          disc(86, 82, 30, 'fill="url(#neb2)"')]
    el += stars(11, 34, 108, rmax=1.2)
    # ring behind the planet, planet, ring in front
    ring = 'fill="none" stroke="url(#ring)" stroke-width="3.2"'
    rot = 'transform="rotate(-18 66 68)"'
    el += [f'<path d="M37 68 A29 8 0 0 1 95 68" {ring} {rot}/>',
           disc(66, 68, 15, 'fill="url(#planet)"'),
           f'<path d="M57 62 Q66 60 76 63" stroke="#fef3c7" stroke-opacity="0.35" stroke-width="2" fill="none"/>',
           f'<path d="M95 68 A29 8 0 0 1 37 68" {ring} {rot}/>',
           disc(96, 44, 4, 'fill="#c7d2fe"'),
           disc(95, 43, 1, 'fill="#a5b4fc"')]
    # comet
    el += [poly([(26, 32), (48, 43), (49.5, 45.5), (25, 35)], 'fill="url(#comet)"'),
           disc(49, 44.5, 2.1, 'fill="#ffffff"')]
    return defs, el


def scene_castle():
    """Fantasy castle on a cliff, two moons, layered peaks, a glowing path."""
    defs = [
        lin("sky", 0, 16, 0, 90, [(0, "#0f766e"), (0.5, "#5eead4"), (1, "#fed7aa")]),
        lin("far", 0, 50, 0, 90, [(0, "#a78bfa"), (1, "#7c3aed")]),
        lin("mid", 0, 60, 0, 100, [(0, "#6d28d9"), (1, "#3b0764")]),
        lin("cliff", 0, 60, 0, 112, [(0, "#4c1d95"), (1, "#1e1b4b")]),
        lin("path", 0, 70, 0, 112, [(0, "#fde68a"), (1, "#f59e0b")]),
    ]
    el = [sky("sky")]
    el += stars(5, 10, 40, color="#f0fdfa", rmax=0.9)
    el += [disc(40, 34, 7, 'fill="#fff7ed"'),
           disc(37.5, 32, 7, 'fill="#5eead4" fill-opacity="0.0"'),
           disc(86, 28, 4, 'fill="#fde68a"')]
    el += [poly(ridge([(10, 72), (24, 58), (34, 66), (46, 54), (58, 66), (72, 56), (86, 68), (100, 58), (120, 72)]),
                'fill="url(#far)"'),
           poly(ridge([(10, 84), (28, 72), (40, 80), (54, 74), (62, 82), (120, 90)]), 'fill="url(#mid)"')]
    # cliff on the right with castle
    el += [poly([(70, 128), (72, 84), (80, 70), (100, 66), (112, 74), (128, 80), (128, 128)], 'fill="url(#cliff)"')]
    c = 'fill="#1e1b4b"'
    el += [poly([(80, 70), (80, 56), (104, 56), (104, 70)], c, clip=False),
           poly([(78, 58), (80, 42), (82, 58)], c, clip=False), f'<rect x="79" y="56" width="2" height="1" {c}/>',
           poly([(86, 56), (86, 40), (88, 32), (90, 40), (90, 56)], c, clip=False),
           poly([(96, 56), (96, 44), (98, 38), (100, 44), (100, 56)], c, clip=False),
           poly([(102, 58), (104, 47), (106, 58)], c, clip=False)]
    win = 'fill="#fde68a"'
    el += [f'<rect x="87.4" y="44" width="1.3" height="2.5" {win}/>',
           f'<rect x="97.4" y="48" width="1.3" height="2.5" {win}/>',
           f'<rect x="91" y="62" width="2" height="3" {win}/>',
           disc(88, 45, 3.5, 'fill="#fde68a" fill-opacity="0.25"')]
    # glowing winding path from the foreground up to the castle
    el += [f'<path d="M40 108 C52 100 46 92 60 88 S76 80 82 72" fill="none" stroke="url(#path)" '
           f'stroke-width="3" stroke-linecap="round"/>',
           f'<path d="M40 108 C52 100 46 92 60 88 S76 80 82 72" fill="none" stroke="#fef3c7" '
           f'stroke-width="7" stroke-linecap="round" stroke-opacity="0.18"/>']
    # foreground meadow
    el += [poly(ridge([(10, 104), (30, 98), (50, 104), (72, 100), (120, 110)]), 'fill="#14532d"')]
    return defs, el


def scene_reef():
    """Underwater: light shafts from the surface, a sunken arch, coral, jellyfish."""
    defs = [
        lin("sea", 0, 16, 0, 112, [(0, "#67e8f9"), (0.35, "#0891b2"), (1, "#082f49")]),
        lin("shaft", 0, 16, 0, 100, [(0, "#ecfeff", 0.55), (1, "#ecfeff", 0)]),
        lin("sand", 0, 92, 0, 112, [(0, "#fcd34d"), (1, "#b45309")]),
        lin("arch", 0, 50, 0, 100, [(0, "#5eead4"), (1, "#115e59")]),
        rad("jelly", 0, 0, 1, [(0, "#f5d0fe"), (1, "#e879f9")]),
    ]
    el = [sky("sea")]
    # light shafts fanning down from the surface
    for x0, x1, w in [(40, 30, 5), (58, 54, 7), (78, 84, 5), (94, 104, 4)]:
        el.append(poly([(x0 - w, 14), (x0 + w, 14), (x1 + w * 2, 100), (x1 - w * 2, 100)], 'fill="url(#shaft)"'))
    # sunken arch (ruin)
    el += [poly([(66, 96), (66, 62), (70, 54), (78, 50), (86, 54), (90, 62), (90, 96), (84, 96), (84, 64),
                 (81, 58), (75, 58), (72, 64), (72, 96)], 'fill="url(#arch)"', clip=False)]
    # sand floor
    el += [poly(ridge([(10, 98), (34, 92), (56, 96), (80, 93), (120, 99)]), 'fill="url(#sand)"')]
    # coral fans and fronds
    el += [poly([(30, 98), (26, 84), (22, 76), (27, 80), (30, 72), (33, 80), (38, 74), (35, 86)], 'fill="#fb7185"', clip=False),
           poly([(44, 98), (42, 86), (46, 80), (48, 90)], 'fill="#f97316"', clip=False),
           poly([(96, 97), (94, 84), (98, 78), (100, 86), (104, 80), (103, 92)], 'fill="#a3e635"', clip=False)]
    # jellyfish with glow
    for (x, y, r) in [(46, 46, 7), (98, 58, 4.5)]:
        el += [disc(x, y, r * 1.9, 'fill="#f0abfc" fill-opacity="0.22"'),
               f'<path d="M{x - r:.1f} {y:.1f} A{r:.1f} {r:.1f} 0 0 1 {x + r:.1f} {y:.1f} Z" fill="#f5d0fe"/>']
        for k in range(4):
            tx = x - r * 0.7 + k * r * 0.47
            el.append(f'<path d="M{tx:.1f} {y:.1f} q-1.5 {r * 0.6:.1f} 0 {r * 1.2:.1f} t0 {r * 1.2:.1f}" '
                      f'stroke="#f5d0fe" stroke-width="1" fill="none" stroke-opacity="0.85"/>')
    # bubbles
    el += [disc(x, y, r, 'fill="none" stroke="#ecfeff" stroke-width="0.8" stroke-opacity="0.8"')
           for x, y, r in [(60, 40, 1.6), (63, 32, 1.1), (58, 25, 0.8), (82, 36, 1.2)]]
    return defs, el


def scene_grove():
    """Enchanted forest: a giant glowing tree, fireflies, mushrooms, mist."""
    defs = [
        lin("sky", 0, 16, 0, 100, [(0, "#1e1b4b"), (0.6, "#134e4a"), (1, "#0f766e")]),
        rad("treeglow", 64, 50, 34, [(0, "#a7f3d0", 0.55), (1, "#a7f3d0", 0)]),
        lin("trunk", 56, 0, 72, 0, [(0, "#3f2a1d"), (0.5, "#7c5a3a"), (1, "#3f2a1d")]),
        lin("ground", 0, 86, 0, 112, [(0, "#14532d"), (1, "#052e16")]),
        lin("mist", 0, 78, 0, 96, [(0, "#ccfbf1", 0), (0.5, "#ccfbf1", 0.35), (1, "#ccfbf1", 0)]),
    ]
    el = [sky("sky")]
    el += stars(21, 10, 40, color="#ccfbf1", rmax=0.8)
    # background trees
    for x, h in [(24, 52), (34, 44), (96, 46), (106, 54)]:
        el.append(poly([(x - 7, 96), (x, 96 - h), (x + 7, 96)], 'fill="#0f3d36"'))
    el += [disc(64, 50, 34, 'fill="url(#treeglow)"')]
    # giant tree: trunk with roots, layered canopy
    el += [poly([(58, 98), (60, 66), (57, 56), (62, 60), (64, 50), (66, 60), (71, 56), (68, 66), (70, 98),
                 (76, 100), (52, 100)], 'fill="url(#trunk)"', clip=False)]
    for cx_, cy_, r, col in [(64, 40, 17, "#059669"), (50, 46, 12, "#10b981"), (78, 46, 12, "#10b981"),
                             (64, 30, 11, "#34d399")]:
        el.append(disc(cx_, cy_, r, f'fill="{col}"'))
    # glowing blossoms in the canopy
    el += [disc(x, y, 1.6, 'fill="#fef9c3"') for x, y in [(56, 36), (70, 32), (62, 44), (76, 42), (50, 48), (66, 26)]]
    el += [poly(ridge([(10, 96), (40, 92), (64, 96), (90, 92), (120, 97)]), 'fill="url(#ground)"')]
    # mushrooms
    for x, y, s, col in [(40, 98, 1.0, "#f43f5e"), (86, 99, 0.8, "#fb923c")]:
        el += [f'<rect x="{x - 1.2 * s:.1f}" y="{y - 6 * s:.1f}" width="{2.4 * s:.1f}" height="{6 * s:.1f}" fill="#fef3c7"/>',
               f'<path d="M{x - 6 * s:.1f} {y - 5 * s:.1f} A{6 * s:.1f} {5 * s:.1f} 0 0 1 {x + 6 * s:.1f} {y - 5 * s:.1f} Z" fill="{col}"/>',
               disc(x - 2 * s, y - 7.5 * s, 0.9 * s, 'fill="#fff7ed"')]
    el += [poly([(0, 80), (128, 76), (128, 96), (0, 98)], 'fill="url(#mist)"')]
    # fireflies
    rnd = random.Random(4)
    for _ in range(9):
        x, y = rnd.uniform(26, 102), rnd.uniform(56, 92)
        el += [disc(x, y, 2.4, 'fill="#fde047" fill-opacity="0.25"'), disc(x, y, 0.9, 'fill="#fef9c3"')]
    return defs, el


def scene_dunes():
    """Alien desert: twin suns, a giant planet rising, a ring-shaped portal."""
    defs = [
        lin("sky", 0, 16, 0, 80, [(0, "#7c2d12"), (0.5, "#f97316"), (1, "#fde68a")]),
        lin("planet", 68, 30, 100, 64, [(0, "#c4b5fd"), (1, "#6d28d9")]),
        lin("dune1", 0, 66, 0, 100, [(0, "#fdba74"), (1, "#c2410c")]),
        lin("dune2", 0, 76, 0, 112, [(0, "#fb923c"), (1, "#7c2d12")]),
        rad("portal", 0, 0, 1, [(0, "#a5f3fc"), (1, "#22d3ee")]),
        rad("portalglow", 66, 66, 22, [(0.4, "#67e8f9", 0.45), (1, "#67e8f9", 0)]),
    ]
    el = [sky("sky"),
          disc(84, 46, 19, 'fill="url(#planet)"'),
          f'<path d="M67 42 Q84 37 102 44" stroke="#ddd6fe" stroke-opacity="0.4" stroke-width="2" fill="none"/>',
          f'<path d="M66 50 Q84 46 102 52" stroke="#4c1d95" stroke-opacity="0.35" stroke-width="1.5" fill="none"/>',
          disc(40, 44, 5.5, 'fill="#fff7ed"'), disc(40, 44, 10, 'fill="#fff7ed" fill-opacity="0.22"'),
          disc(52, 36, 3, 'fill="#fef3c7"'), disc(52, 36, 5.5, 'fill="#fef3c7" fill-opacity="0.2"')]
    el += [poly(ridge([(10, 76), (30, 68), (52, 72), (76, 66), (98, 72), (120, 68)]), 'fill="url(#dune1)"')]
    # portal ring standing on the dunes
    el += [disc(66, 66, 22, 'fill="url(#portalglow)"'),
           '<ellipse cx="66" cy="66" rx="10" ry="15" fill="#cffafe" fill-opacity="0.55"/>',
           '<ellipse cx="66" cy="66" rx="10" ry="15" fill="none" stroke="#164e63" stroke-width="3.2"/>',
           '<ellipse cx="66" cy="66" rx="10" ry="15" fill="none" stroke="#67e8f9" stroke-width="1"/>']
    el += [poly(ridge([(10, 92), (36, 82), (60, 88), (84, 80), (120, 90)]), 'fill="url(#dune2)"')]
    # long shadow ripples
    el += [seg((20, 100), (60, 94), 'stroke="#7c2d12" stroke-opacity="0.35" stroke-width="1.2"'),
           seg((70, 98), (112, 92), 'stroke="#7c2d12" stroke-opacity="0.35" stroke-width="1.2"')]
    return defs, el


def scene_skywhale():
    """A great whale swimming through a starry sky above a sea of clouds."""
    defs = [
        lin("sky", 0, 16, 0, 100, [(0, "#0c4a6e"), (0.5, "#0369a1"), (1, "#7dd3fc")]),
        lin("whale", 30, 40, 96, 80, [(0, "#bae6fd"), (1, "#3b82f6")]),
        lin("belly", 0, 60, 0, 76, [(0, "#f0f9ff"), (1, "#bfdbfe")]),
        lin("cloud", 0, 86, 0, 112, [(0, "#ffffff"), (1, "#bae6fd")]),
    ]
    el = [sky("sky")]
    el += stars(9, 24, 60)
    el += [disc(96, 32, 6, 'fill="#fef9c3"'), disc(96, 32, 10, 'fill="#fef9c3" fill-opacity="0.2"')]
    # whale body, belly and tail
    body = [(28, 60), (36, 50), (52, 45), (70, 46), (84, 52), (92, 58), (100, 52), (108, 46), (106, 58),
            (110, 66), (100, 64), (90, 66), (74, 72), (52, 74), (36, 70)]
    el += [poly(body, 'fill="url(#whale)"', clip=False),
           poly([(34, 66), (52, 71), (74, 69), (86, 64), (72, 66), (52, 67), (38, 63)], 'fill="url(#belly)"', clip=False),
           poly([(56, 70), (62, 80), (66, 70)], 'fill="#60a5fa"', clip=False),
           disc(38, 57, 1.4, 'fill="#0c4a6e"')]
    for k in range(4):
        el.append(seg((44 + k * 4, 66), (46 + k * 4, 71), 'stroke="#93c5fd" stroke-width="0.8"'))
    # little island riding on its back
    el += [poly([(58, 46), (62, 40), (66, 46)], 'fill="#15803d"', clip=False),
           poly([(64, 46), (67, 38), (70, 46)], 'fill="#22c55e"', clip=False),
           f'<rect x="54" y="44" width="18" height="2.5" rx="1" fill="#166534"/>']
    el += [disc(x, y, r, 'fill="url(#cloud)"') for x, y, r in
           [(22, 102, 12), (42, 98, 11), (62, 104, 13), (84, 99, 11), (104, 103, 12), (64, 116, 18)]]
    return defs, el


SCENES = {"street": scene_street, "islands": scene_islands, "aurora": scene_aurora,
          "cosmos": scene_cosmos, "castle": scene_castle,
          "reef": scene_reef, "grove": scene_grove, "dunes": scene_dunes, "skywhale": scene_skywhale}


# -------------------------------------------------------------------- lens

def ring_path(r_out, r_in):
    def circ(r):
        return (f"M{CX + r:.2f} {CY:.2f} A{r:.2f} {r:.2f} 0 1 0 {CX - r:.2f} {CY:.2f} "
                f"A{r:.2f} {r:.2f} 0 1 0 {CX + r:.2f} {CY:.2f} Z")
    return circ(r_out) + " " + circ(r_in)


def arc(r, a0, a1):
    x0, y0 = CX + r * math.cos(math.radians(a0)), CY + r * math.sin(math.radians(a0))
    x1, y1 = CX + r * math.cos(math.radians(a1)), CY + r * math.sin(math.radians(a1))
    large = 1 if (a1 - a0) % 360 > 180 else 0
    return f"M{x0:.2f} {y0:.2f} A{r:.2f} {r:.2f} 0 {large} 1 {x1:.2f} {y1:.2f}"


def build(name):
    defs, el = SCENES[name]()
    defs += [
        rad("depth", CX, CY, R_SCENE, [(0.7, "#0b1220", 0), (1, "#0b1220", 0.35)]),
        rad("glass", CX, CY, R_GLASS_OUT, [(0.86, "#e0f2fe", 0.10), (0.97, "#ffffff", 0.35), (1, "#ffffff", 0.15)]),
    ]
    hx = CX + (R_GLASS_OUT - 3.6) * math.cos(math.radians(262))
    hy = CY + (R_GLASS_OUT - 3.6) * math.sin(math.radians(262))
    body = "\n  ".join(e for e in el if e)
    return f'''<svg xmlns="http://www.w3.org/2000/svg" width="128" height="128" viewBox="0 0 128 128">
  <!-- LookinGlass icon ({name}). Generated by packaging/make_icon.py; shapes are
       pre-clipped to the lens because Qt SVG (used by Plasma) ignores clipPath. -->
  <defs>
    {"".join(defs)}
  </defs>
  {body}
  <circle cx="{CX}" cy="{CY}" r="{R_SCENE}" fill="url(#depth)"/>
  <path d="{ring_path(R_GLASS_OUT, R_SCENE)}" fill="url(#glass)" fill-rule="evenodd"/>
  <circle cx="{CX}" cy="{CY}" r="{R_GLASS_OUT - 0.6}" fill="none" stroke="#ffffff" stroke-opacity="0.75" stroke-width="1.2"/>
  <circle cx="{CX}" cy="{CY}" r="{R_SCENE}" fill="none" stroke="#ffffff" stroke-opacity="0.55" stroke-width="1"/>
  <path d="{arc(R_GLASS_OUT - 3.6, 200, 250)}" fill="none" stroke="#ffffff" stroke-width="3.4" stroke-linecap="round" stroke-opacity="0.85"/>
  <path d="{arc(R_SCENE - 7, 205, 240)}" fill="none" stroke="#ffffff" stroke-width="3" stroke-linecap="round" stroke-opacity="0.35"/>
  <circle cx="{hx:.2f}" cy="{hy:.2f}" r="2" fill="#ffffff" fill-opacity="0.9"/>
  <path d="{arc(R_GLASS_OUT - 3.6, 25, 60)}" fill="none" stroke="#ffffff" stroke-width="2" stroke-linecap="round" stroke-opacity="0.4"/>
</svg>
'''


if __name__ == "__main__":
    print(build(sys.argv[1] if len(sys.argv) > 1 else "grove"), end="")
