// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! The plain drawing: the body as traced from the photos, with generated
//! paint and leather instead of the photos themselves. Used until the
//! photos load, or when they aren't there.

use std::f32::consts::{FRAC_PI_2, TAU};
use std::sync::LazyLock;

use eframe::egui::{
    Color32, Mesh, Painter, Pos2, Shape, Stroke, TextureId, Vec2, epaint::Vertex, pos2, vec2,
};
use novem_s9::{Button, ModeDial};

use super::finish::Finish;
use super::geom::{self, Kind, Mark, Part, Print, Relief, Spot, Surface};
use super::print::{self, MOVIE, Type};
use super::space::{Side, View};

/// Toward the light on screen: up and a little left.
const LIGHT: Vec2 = vec2(-0.45, -0.89);

/// Mean brightness of the paint and leather textures.
const TEXTURE_MEAN: f32 = 0.62;

/// Base colours. Textured ones are multiplied by the texture, so they start
/// brighter than they end up.
const PAINT: Color32 = Color32::from_rgb(0x44, 0x45, 0x48);
const LEATHER: Color32 = Color32::from_rgb(0x52, 0x52, 0x53);
const PLASTIC: Color32 = Color32::from_rgb(0x20, 0x21, 0x23);
const HOLE: Color32 = Color32::from_rgb(0x08, 0x08, 0x09);
const LAMP: Color32 = Color32::from_rgb(0x5c, 0x5e, 0x62);
const INK: Color32 = Color32::from_rgb(0xdc, 0xdd, 0xe0);
const CAP: Color32 = Color32::from_rgb(0x26, 0x27, 0x29);
const REC: Color32 = Color32::from_rgb(0xc8, 0x2e, 0x2c);
const EDGE: Color32 = Color32::from_rgb(0x0a, 0x0a, 0x0b);

/// A part's outline in millimetres and its triangles, worked out once.
struct Prepared {
    mm: Vec<(f32, f32)>,
    tris: Vec<u32>,
}

fn prepare(parts: &[Part]) -> Vec<Prepared> {
    parts
        .iter()
        .map(|part| {
            let mm = part.mm();
            let tris = if part.outline.closed() {
                let pts: Vec<Pos2> = mm.iter().map(|&(a, b)| pos2(a, b)).collect();
                triangulate(&pts)
            } else {
                Vec::new()
            };
            Prepared { mm, tris }
        })
        .collect()
}

static REAR: LazyLock<Vec<Prepared>> = LazyLock::new(|| prepare(geom::parts(Side::Rear)));
static TOP: LazyLock<Vec<Prepared>> = LazyLock::new(|| prepare(geom::parts(Side::Top)));

fn cross(o: Pos2, a: Pos2, b: Pos2) -> f32 {
    (a - o).x * (b - o).y - (a - o).y * (b - o).x
}

/// Twice the signed area: positive when the points run clockwise on
/// screen.
fn area2(pts: &[Pos2]) -> f32 {
    let n = pts.len();
    (0..n)
        .map(|i| {
            let (a, b) = (pts[i], pts[(i + 1) % n]);
            a.x * b.y - b.x * a.y
        })
        .sum()
}

/// Triangles of a simple polygon, by ear clipping.
fn triangulate(pts: &[Pos2]) -> Vec<u32> {
    let n = pts.len();
    if n < 3 {
        return Vec::new();
    }
    let mut ring: Vec<usize> = if area2(pts) > 0.0 {
        (0..n).collect()
    } else {
        (0..n).rev().collect()
    };
    let mut out = Vec::with_capacity((n - 2) * 3);
    let mut i = 0;
    let mut misses = 0;
    while ring.len() > 3 {
        let m = ring.len();
        let (a, b, c) = (ring[(i + m - 1) % m], ring[i % m], ring[(i + 1) % m]);
        let (pa, pb, pc) = (pts[a], pts[b], pts[c]);
        let ear = cross(pa, pb, pc) >= 0.0
            && ring.iter().all(|&k| {
                k == a
                    || k == b
                    || k == c
                    || cross(pa, pb, pts[k]) < 0.0
                    || cross(pb, pc, pts[k]) < 0.0
                    || cross(pc, pa, pts[k]) < 0.0
            });
        // A polygon that isn't simple runs out of ears; take what's left.
        if ear || misses > m {
            out.extend([a as u32, b as u32, c as u32]);
            ring.remove(i % m);
            misses = 0;
        } else {
            i += 1;
            misses += 1;
        }
    }
    out.extend(ring.iter().map(|&k| k as u32));
    out
}

fn scale(c: Color32, k: f32) -> Color32 {
    let s = |v: u8| (f32::from(v) * k).round().clamp(0.0, 255.0) as u8;
    Color32::from_rgba_premultiplied(s(c.r()), s(c.g()), s(c.b()), c.a())
}

fn gray(k: f32) -> Color32 {
    let v = (k * 255.0).round().clamp(0.0, 255.0) as u8;
    Color32::from_rgb(v, v, v)
}

/// How brightly an edge facing `n` catches the light, -1 to 1.
fn lit(n: Vec2) -> f32 {
    n.normalized().dot(LIGHT)
}

/// Paints in one view, faded by `alpha` while the photos come in.
#[derive(Clone, Copy)]
pub struct Pen<'a> {
    pub p: &'a Painter,
    pub view: &'a View,
    pub finish: Option<&'a Finish>,
    pub alpha: f32,
}

impl std::fmt::Debug for Pen<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pen")
            .field("view", self.view)
            .field("alpha", &self.alpha)
            .finish_non_exhaustive()
    }
}

impl Pen<'_> {
    fn at(&self, (a, b): (f32, f32)) -> Pos2 {
        self.view.at(a, b)
    }

    fn len(&self, mm: f32) -> f32 {
        self.view.len(mm)
    }

    fn c(&self, c: Color32) -> Color32 {
        c.gamma_multiply(self.alpha)
    }

    /// Hairline width: thin, but never under a pixel.
    fn hair(&self, mm: f32) -> f32 {
        self.len(mm).max(1.0)
    }

    /// Fills an outline with a colour that runs from `tone.0` at the top to
    /// `tone.1` at the bottom, through a texture when given one.
    fn fill(
        &self,
        mm: &[(f32, f32)],
        tris: &[u32],
        base: Color32,
        grain: Option<(TextureId, f32)>,
        tone: (f32, f32),
    ) {
        let pts: Vec<Pos2> = mm.iter().map(|&q| self.at(q)).collect();
        let (top, bottom) = pts
            .iter()
            .fold((f32::MAX, f32::MIN), |(t, b), q| (t.min(q.y), b.max(q.y)));
        let mut mesh = Mesh::with_texture(grain.map_or(TextureId::default(), |g| g.0));
        for (q, &(a, b)) in pts.iter().zip(mm) {
            let t = (q.y - top) / (bottom - top).max(1e-3);
            let uv = grain.map_or(Pos2::ZERO, |(_, tile)| pos2(a / tile, b / tile));
            let color = self.c(scale(base, tone.0 + (tone.1 - tone.0) * t));
            mesh.vertices.push(Vertex { pos: *q, uv, color });
        }
        mesh.indices = tris.to_vec();
        self.p.add(mesh);
    }

    /// Fills an outline that's x-monotone in strips, each strip's
    /// brightness from the `sheen` stops.
    fn turned(
        &self,
        mm: &[(f32, f32)],
        base: Color32,
        grain: Option<(TextureId, f32)>,
        tone: (f32, f32),
        sheen: &[(f32, f32)],
    ) {
        const STRIPS: usize = 64;
        let (a0, a1) = mm.iter().fold((f32::MAX, f32::MIN), |(lo, hi), q| {
            (lo.min(q.0), hi.max(q.0))
        });
        let mut mesh = Mesh::with_texture(grain.map_or(TextureId::default(), |g| g.0));
        for k in 0..=STRIPS {
            let f = k as f32 / STRIPS as f32;
            let a = a0 + (a1 - a0) * f.clamp(1e-4, 1.0 - 1e-4);
            let (b0, b1) = span(mm, a).unwrap_or((0.0, 0.0));
            let (p0, p1) = (self.at((a, b0)), self.at((a, b1)));
            // The tone runs down the screen whichever way b points.
            let (t0, t1) = if p0.y <= p1.y {
                (tone.0, tone.1)
            } else {
                (tone.1, tone.0)
            };
            let s = along(sheen, f);
            for (p, b, t) in [(p0, b0, t0), (p1, b1, t1)] {
                let uv = grain.map_or(Pos2::ZERO, |(_, tile)| pos2(a / tile, b / tile));
                let color = self.c(scale(base, t * s));
                mesh.vertices.push(Vertex { pos: p, uv, color });
            }
        }
        for k in 0..STRIPS as u32 {
            let (a, b, c, d) = (2 * k, 2 * k + 1, 2 * k + 2, 2 * k + 3);
            mesh.add_triangle(a, b, d);
            mesh.add_triangle(a, d, c);
        }
        self.p.add(mesh);
    }

    /// Edges lit from the upper left: bright where a raised shape faces the
    /// light, dark where it faces away; the other way round when sunk.
    fn bevel(&self, pts: &[Pos2], relief: Relief, base: Color32, width: f32) {
        let n = pts.len();
        let sign = if area2(pts) > 0.0 { 1.0 } else { -1.0 };
        let depth = match relief {
            Relief::Raised => 1.0,
            Relief::Sunk => -1.0,
            Relief::Flat => 0.0,
        };
        for i in 0..n {
            let (a, b) = (pts[i], pts[(i + 1) % n]);
            let e = b - a;
            if e.length_sq() < 1e-6 {
                continue;
            }
            let k = lit(vec2(e.y, -e.x) * sign) * depth;
            let color = if k > 0.0 {
                base.lerp_to_gamma(Color32::WHITE, 0.28 * k)
            } else {
                base.lerp_to_gamma(EDGE, 0.85 * -k)
            };
            self.p
                .line_segment([a, b], Stroke::new(width, self.c(color)));
        }
    }

    /// A groove: a dark line with the light catching its far wall.
    fn seam(&self, pts: Vec<Pos2>, closed: bool) {
        let shift = -LIGHT * self.len(0.2);
        let lit: Vec<Pos2> = pts.iter().map(|&q| q + shift).collect();
        let dark = Stroke::new(self.hair(0.2), self.c(Color32::from_black_alpha(200)));
        let light = Stroke::new(self.hair(0.1), self.c(Color32::from_white_alpha(22)));
        if closed {
            self.p.add(Shape::closed_line(lit, light));
            self.p.add(Shape::closed_line(pts, dark));
        } else {
            self.p.add(Shape::line(lit, light));
            self.p.add(Shape::line(pts, dark));
        }
    }

    fn part(&self, part: &Part, prep: &Prepared) {
        let pts: Vec<Pos2> = prep.mm.iter().map(|&q| self.at(q)).collect();
        let paint = self.finish.map(|f| f.grain(false));
        let (base, grain, tone) = match part.surface {
            Surface::Paint(top, bottom) => (PAINT, paint, (top, bottom)),
            Surface::Leather => (LEATHER, self.finish.map(|f| f.grain(true)), (1.0, 0.9)),
            Surface::Metal(k) => (gray(k), None, (1.18, 0.85)),
            Surface::Plastic => (PLASTIC, None, (1.25, 0.9)),
            Surface::Hole => (HOLE, None, (1.0, 1.0)),
            Surface::Lamp => (LAMP, None, (1.3, 0.8)),
            Surface::Ink => (INK, None, (1.0, 1.0)),
            Surface::Seam => {
                self.seam(pts, part.outline.closed());
                return;
            }
            Surface::Crease => {
                let stroke = Stroke::new(self.hair(0.16), self.c(Color32::from_white_alpha(34)));
                self.p.add(Shape::line(pts, stroke));
                return;
            }
            Surface::Loop(px, k) => {
                self.strap(pts, self.len(px * part.photo.reg().k.recip()), gray(k));
                return;
            }
        };
        // Without the textures the paint would look too light.
        let base =
            if grain.is_none() && matches!(part.surface, Surface::Paint(..) | Surface::Leather) {
                scale(base, TEXTURE_MEAN)
            } else {
                base
            };
        if part.sheen.is_empty() {
            self.fill(&prep.mm, &prep.tris, base, grain, tone);
        } else {
            self.turned(&prep.mm, base, grain, tone, part.sheen);
        }
        let mid = scale(
            base,
            (tone.0 + tone.1) / 2.0 * if grain.is_some() { TEXTURE_MEAN } else { 1.0 },
        );
        match part.relief {
            Relief::Flat => {
                let edge = Stroke::new(self.hair(0.06), self.c(mid));
                self.p.add(Shape::closed_line(pts.clone(), edge));
            }
            relief => self.bevel(&pts, relief, mid, self.hair(0.2)),
        }
        if part.surface == Surface::Lamp {
            let (c, r) = circle_of(&pts);
            self.p.circle_filled(
                c + LIGHT * r * 0.35,
                r * 0.35,
                self.c(Color32::from_white_alpha(40)),
            );
        }
    }

    /// A strap lug's loop: a rounded bar with a highlight along it.
    fn strap(&self, pts: Vec<Pos2>, width: f32, base: Color32) {
        let shine: Vec<Pos2> = pts.iter().map(|&q| q + LIGHT * width * 0.16).collect();
        self.p.add(Shape::line(
            pts.clone(),
            Stroke::new(width + 1.5, self.c(EDGE)),
        ));
        self.p
            .add(Shape::line(pts, Stroke::new(width, self.c(base))));
        self.p.add(Shape::line(
            shine,
            Stroke::new(width * 0.4, self.c(scale(base, 1.45))),
        ));
    }

    fn mark(&self, mark: &Mark) {
        let reg = mark.photo.reg();
        let (a, b) = reg.mm(pos2(mark.at.0, mark.at.1));
        let at = self.view.at(a, b);
        let px = self.len(reg.k.recip());
        match mark.print {
            Print::Text(text, cap) => {
                let t = Type {
                    size: cap * px,
                    weight: 0.12,
                    angle: 0.0,
                    stretch: 1.35,
                };
                print::text(self.p, at, t, text, self.c(INK));
            }
            Print::Trash => print::trash(self.p, at, px, self.c(INK)),
            Print::FocalPlane => {
                // Engraved: its lower wall catches the light.
                let lit = at - LIGHT * px * 2.0;
                print::focal_plane(self.p, lit, px, self.c(Color32::from_white_alpha(30)));
                print::focal_plane(self.p, at, px, self.c(Color32::from_black_alpha(235)));
            }
        }
    }
}

/// Where the vertical line through `a` crosses an outline: the lowest and
/// highest b.
fn span(mm: &[(f32, f32)], a: f32) -> Option<(f32, f32)> {
    let n = mm.len();
    let mut out: Option<(f32, f32)> = None;
    for i in 0..n {
        let (p, q) = (mm[i], mm[(i + 1) % n]);
        let (lo, hi) = (p.0.min(q.0), p.0.max(q.0));
        if a < lo || a > hi || hi - lo < 1e-6 {
            continue;
        }
        let b = p.1 + (q.1 - p.1) * (a - p.0) / (q.0 - p.0);
        out = Some(out.map_or((b, b), |(l, h)| (l.min(b), h.max(b))));
    }
    out
}

/// Piecewise linear value of `stops` at `t`.
fn along(stops: &[(f32, f32)], t: f32) -> f32 {
    let Some(&(t0, v0)) = stops.first() else {
        return 1.0;
    };
    if t <= t0 {
        return v0;
    }
    for w in stops.windows(2) {
        let ((ta, va), (tb, vb)) = (w[0], w[1]);
        if t <= tb {
            return va + (vb - va) * (t - ta) / (tb - ta).max(1e-6);
        }
    }
    stops.last().map_or(1.0, |s| s.1)
}

/// Centre and radius of a circle's outline points.
fn circle_of(pts: &[Pos2]) -> (Pos2, f32) {
    let n = pts.len().max(1) as f32;
    let c = pts.iter().fold(Vec2::ZERO, |s, q| s + q.to_vec2()) / n;
    let c = c.to_pos2();
    let r = pts.iter().map(|q| q.distance(c)).sum::<f32>() / n;
    (c, r)
}

/// The body without its moving parts.
pub fn body(pen: &Pen<'_>, side: Side) {
    let prepared: &[Prepared] = match side {
        Side::Rear => &REAR,
        Side::Top => &TOP,
    };
    for (part, prep) in geom::parts(side).iter().zip(prepared) {
        pen.part(part, prep);
    }
    for mark in geom::marks(side) {
        pen.mark(mark);
    }
}

/// A fan of triangles from `centre` to the points of `rim`, coloured per
/// rim point.
fn fan(p: &Painter, centre: Pos2, mid: Color32, rim: &[(Pos2, Color32)]) {
    let mut mesh = Mesh::default();
    mesh.colored_vertex(centre, mid);
    for &(q, c) in rim {
        mesh.colored_vertex(q, c);
    }
    let n = rim.len() as u32;
    for k in 0..n {
        mesh.add_triangle(0, 1 + k, 1 + (k + 1) % n);
    }
    p.add(mesh);
}

/// A ring from `r.0` to `r.1`, its inner and outer edge coloured by angle.
fn band(
    p: &Painter,
    centre: Pos2,
    n: usize,
    (r0, r1): (f32, f32),
    color: impl Fn(f32) -> (Color32, Color32),
) {
    let mut mesh = Mesh::default();
    for k in 0..n {
        let a = k as f32 / n as f32 * TAU;
        let d = Vec2::angled(a);
        let (c0, c1) = color(a);
        mesh.colored_vertex(centre + d * r0, c0);
        mesh.colored_vertex(centre + d * r1, c1);
    }
    let n = n as u32;
    for k in 0..n {
        let (a, b) = (2 * k, 2 * k + 1);
        let (c, d) = (2 * ((k + 1) % n), 2 * ((k + 1) % n) + 1);
        mesh.add_triangle(a, b, d);
        mesh.add_triangle(a, d, c);
    }
    p.add(mesh);
}

/// How much a point on a rim at angle `a` faces the light, -1 to 1.
fn rim_light(a: f32) -> f32 {
    Vec2::angled(a).dot(LIGHT)
}

/// A domed cap: lighter toward the light, a bright rim on that side.
fn cap(pen: &Pen<'_>, c: Pos2, r: f32, base: Color32, pressed: f32) {
    let base = scale(base, 1.0 - 0.35 * pressed);
    let rim: Vec<(Pos2, Color32)> = (0..48)
        .map(|k| {
            let a = k as f32 / 48.0 * TAU;
            let l = rim_light(a);
            (c + Vec2::angled(a) * r, pen.c(scale(base, 1.0 + 0.35 * l)))
        })
        .collect();
    fan(pen.p, c, pen.c(base), &rim);
    let outline: Vec<Pos2> = rim.iter().map(|q| q.0).collect();
    pen.bevel(&outline, Relief::Raised, scale(base, 1.3), pen.hair(0.12));
}

/// A ring standing proud of the body round a key.
fn collar(pen: &Pen<'_>, c: Pos2, r0: f32, r1: f32, base: Color32) {
    band(pen.p, c, 64, (r0, r1), |a| {
        let l = rim_light(a);
        (
            pen.c(scale(base, 1.0 - 0.4 * l)),
            pen.c(scale(base, 1.0 + 0.6 * l)),
        )
    });
    pen.p
        .circle_stroke(c, r1, Stroke::new(pen.hair(0.08), pen.c(EDGE)));
}

fn label_type(size: f32) -> Type {
    Type {
        size,
        weight: 0.16,
        angle: 0.0,
        stretch: 1.0,
    }
}

/// A key at rest or pressed by `t`.
pub fn key(pen: &Pen<'_>, spot: &Spot, t: f32) {
    let view = pen.view;
    match spot.shape {
        geom::Shape::Circle { c, r } => {
            let centre = view.at(c.0, c.1);
            let rr = view.len(r);
            let button = match spot.kind {
                Kind::Press(b) => Some(b),
                _ => None,
            };
            let ink = pen.c(INK.gamma_multiply(1.0 - 0.3 * t));
            match button {
                Some(Button::MenuSet) => {}
                Some(Button::ExposureComp) => collar(pen, centre, rr, rr * 1.3, gray(0.15)),
                Some(Button::VideoRec) => {
                    collar(pen, centre, rr * 1.08, rr * 1.33, gray(0.24));
                }
                None => {}
                Some(_) => collar(pen, centre, rr, rr * 1.24, gray(0.14)),
            }
            pen.p.circle_filled(centre, rr, pen.c(HOLE));
            let (base, k) = match button {
                Some(Button::VideoRec) => (REC, 0.86),
                Some(Button::ExposureComp) => (scale(CAP, 0.85), 0.86),
                None => (gray(0.23), geom::SHUTTER_CAP / r),
                Some(_) => (CAP, 0.86),
            };
            cap(pen, centre, rr * k * (1.0 - 0.04 * t), base, t);
            let at = centre + vec2(0.0, view.len(0.1) * t);
            match button {
                Some(Button::Playback) => print::play(pen.p, at, rr, ink),
                Some(Button::CancelDelete) => print::back(pen.p, at, rr, ink),
                Some(Button::ExposureComp) => print::exposure(pen.p, at, rr, ink, pen.c(CAP)),
                Some(Button::VideoRec) | None => {}
                Some(b) => {
                    if let Some(text) = spot.label {
                        let size = match b {
                            Button::MenuSet => 0.42,
                            Button::QuickMenu => 0.68,
                            _ => 0.5,
                        } * rr;
                        print::text(pen.p, at, label_type(size), text, ink);
                    }
                }
            }
        }
        geom::Shape::Sector { .. } => {
            let ink = pen.c(INK.gamma_multiply(1.0 - 0.3 * t));
            let px = view.len(geom::REAR_PX);
            let at = |q: (f32, f32)| view.at(q.0, q.1);
            match spot.kind {
                Kind::Press(Button::Left) => print::af_area(pen.p, at(geom::AF_ICON), px, ink),
                Kind::Press(Button::Down) => {
                    print::drive(pen.p, at(geom::DRIVE_ICON), px, ink);
                    print::timer(pen.p, at(geom::TIMER_ICON), px, ink);
                }
                _ => {
                    if let Some(text) = spot.label {
                        let size = 12.0 * px;
                        print::text(pen.p, spot.shape.centre(view), label_type(size), text, ink);
                    }
                }
            }
        }
        geom::Shape::Rect { a, b } => {
            let rect = view.rect(a.0, a.1, b.0, b.1);
            let pts = print::rounded(rect.min, rect.max, view.len(0.6));
            let base = scale(gray(0.2), 1.0 - 0.3 * t);
            pen.p.add(Shape::convex_polygon(
                pts.clone(),
                pen.c(base),
                Stroke::NONE,
            ));
            pen.bevel(&pts, Relief::Raised, base, pen.hair(0.18));
        }
        geom::Shape::Ring { .. } => {}
    }
}

/// A toothed rim from `r.0` out to `r.1`, turned `turn` radians; `shown`
/// scales the teeth by screen angle.
fn gear(
    pen: &Pen<'_>,
    centre: Pos2,
    r: (f32, f32),
    (teeth, base): (usize, f32),
    turn: f32,
    shown: impl Fn(f32) -> f32,
) {
    let step = TAU / teeth as f32;
    let rim: Vec<(Pos2, Color32)> = (0..teeth * 4)
        .map(|k| {
            let t = (k / 4) as f32 * step + turn;
            let (a, out) = match k % 4 {
                0 => (t, 0.0),
                1 => (t + step * 0.3, 1.0),
                2 => (t + step * 0.5, 1.0),
                _ => (t + step * 0.8, 0.0),
            };
            let rad = r.0 + (r.1 - r.0) * out * shown(a);
            let shade = scale(gray(base), 1.0 + 0.5 * rim_light(a));
            (centre + Vec2::angled(a) * rad, pen.c(shade))
        })
        .collect();
    fan(pen.p, centre, pen.c(gray(base * 0.8)), &rim);
    let outline: Vec<Pos2> = rim.iter().map(|q| q.0).collect();
    pen.p.add(Shape::closed_line(
        outline,
        Stroke::new(pen.hair(0.06), pen.c(EDGE)),
    ));
}

/// A dial seen face-on, turned `angle` degrees clockwise.
pub fn ring(pen: &Pen<'_>, spot: &Spot, angle: f32, knurl: f32) {
    let geom::Shape::Ring { c, r0, r1 } = spot.shape else {
        return;
    };
    let view = pen.view;
    let centre = view.at(c.0, c.1);
    let turn = angle.to_radians();
    match spot.side {
        Side::Rear => {
            let (a, b) = (view.len(r0), view.len(r1));
            band(pen.p, centre, 96, (a, b), |t| {
                let l = rim_light(t);
                (
                    pen.c(scale(gray(0.15), 1.0 - 0.2 * l)),
                    pen.c(scale(gray(0.15), 1.0 + 0.3 * l)),
                )
            });
            let n = (360.0 / knurl).round() as usize;
            let notch = Stroke::new(view.len(geom::REAR_PX * 3.4), pen.c(gray(0.05)));
            let edge = Stroke::new(pen.hair(0.08), pen.c(gray(0.28)));
            for k in 0..n {
                let t = k as f32 / n as f32 * TAU + turn;
                let d = Vec2::angled(t);
                let (q0, q1) = (
                    centre + d * (a + (b - a) * 0.22),
                    centre + d * (b - (b - a) * 0.14),
                );
                pen.p.line_segment([q0, q1], notch);
                let side = d.rot90() * notch.width * 0.5 * rim_light(t + FRAC_PI_2).signum();
                pen.p.line_segment([q0 + side, q1 + side], edge);
            }
            pen.p
                .circle_stroke(centre, b, Stroke::new(pen.hair(0.12), pen.c(EDGE)));
            pen.p
                .circle_stroke(centre, a, Stroke::new(pen.hair(0.1), pen.c(EDGE)));
        }
        Side::Top => {
            let inner = geom::SPOTS
                .iter()
                .find(|s| s.kind == Kind::Shutter)
                .and_then(|s| match s.shape {
                    geom::Shape::Circle { r, .. } => Some(r),
                    _ => None,
                })
                .unwrap_or(r0 * 0.8);
            let lit_band = |from: f32, to: f32, base: Color32, k: f32| {
                let (a, b) = (view.len(from), view.len(to));
                band(pen.p, centre, 96, (a, b), |t| {
                    let c = pen.c(scale(base, 1.0 + k * rim_light(t)));
                    (c, c)
                });
            };
            lit_band(inner, geom::FRONT_COLLAR, gray(0.27), 0.25);
            lit_band(geom::FRONT_COLLAR, geom::FRONT_BEVEL.0, gray(0.21), 0.08);
            // Teeth round the edge, one per detent.
            let teeth = (360.0 / knurl).round() as usize;
            let (root, tip) = (view.len(geom::FRONT_BEVEL.1), view.len(r1));
            gear(pen, centre, (root, tip), (teeth, 0.22), turn, |_| 1.0);
            lit_band(geom::FRONT_BEVEL.0, geom::FRONT_BEVEL.1, gray(0.29), 0.45);
            pen.p.circle_stroke(
                centre,
                view.len(inner),
                Stroke::new(pen.hair(0.08), pen.c(EDGE)),
            );
        }
    }
}

/// A dial seen edge-on, its surface turned `angle` degrees: straight ribs,
/// or the mode dial's diamond knurl.
pub fn edge(pen: &Pen<'_>, spot: &Spot, angle: f32, knurl: f32, diamond: bool) {
    let geom::Shape::Rect { a, b } = spot.shape else {
        return;
    };
    let rect = pen.view.rect(a.0, a.1, b.0, b.1);
    let pts = print::rounded(rect.min, rect.max, rect.height() * 0.12);
    pen.p.add(Shape::convex_polygon(
        pts.clone(),
        pen.c(gray(0.1)),
        Stroke::NONE,
    ));
    let half = rect.width() / 2.0;
    let x_of = |phi: f32| rect.center().x + phi.sin() * half;
    let shade = |phi: f32, k: f32| pen.c(gray((0.03 + 0.11 * phi.cos()) * k));
    let offset = angle.rem_euclid(knurl);
    let n = (180.0 / knurl).round() as i32 + 1;
    if diamond {
        let rows = 3;
        let h = rect.height() / rows as f32;
        for row in 0..rows {
            let y0 = rect.top() + h * row as f32;
            let shift = if row % 2 == 1 { knurl / 2.0 } else { 0.0 };
            for k in -1..=n {
                let phi = (k as f32 * knurl - 90.0 + offset + shift).to_radians();
                let (p0, p1) = (
                    phi - (knurl / 2.0).to_radians(),
                    phi + (knurl / 2.0).to_radians(),
                );
                if p1 <= -FRAC_PI_2 || p0 >= FRAC_PI_2 {
                    continue;
                }
                let (p0, p1) = (p0.max(-FRAC_PI_2), p1.min(FRAC_PI_2));
                let (x0, x1, xm) = (x_of(p0), x_of(p1), x_of(phi.clamp(p0, p1)));
                let (top, mid, bottom) = (y0 + 1.0, y0 + h / 2.0, y0 + h - 1.0);
                let apex = pos2(xm, mid);
                let faces = [
                    ([pos2(x0, mid), pos2(xm, top), apex], 1.6),
                    ([pos2(xm, top), pos2(x1, mid), apex], 1.1),
                    ([pos2(x1, mid), pos2(xm, bottom), apex], 0.55),
                    ([pos2(xm, bottom), pos2(x0, mid), apex], 0.8),
                ];
                for (tri, k) in faces {
                    pen.p.add(Shape::convex_polygon(
                        tri.to_vec(),
                        shade(phi, k),
                        Stroke::NONE,
                    ));
                }
            }
        }
    } else {
        for k in -1..=n {
            let phi = (k as f32 * knurl - 90.0 + offset).to_radians();
            let (p0, p1) = (
                phi - (knurl * 0.3).to_radians(),
                phi + (knurl * 0.3).to_radians(),
            );
            if p1 <= -FRAC_PI_2 || p0 >= FRAC_PI_2 {
                continue;
            }
            let (x0, x1) = (x_of(p0.max(-FRAC_PI_2)), x_of(p1.min(FRAC_PI_2)));
            let rib = eframe::egui::Rect::from_x_y_ranges(
                x0..=x1,
                rect.top() + 1.0..=rect.bottom() - 1.0,
            );
            pen.p.rect_filled(rib, 0.0, shade(phi, 1.4));
        }
    }
    pen.p.add(Shape::closed_line(
        pts,
        Stroke::new(pen.hair(0.08), pen.c(EDGE)),
    ));
}

/// The mode dial from above, turned `angle` degrees from the photo.
pub fn mode_disc(pen: &Pen<'_>, c: (f32, f32), r: f32, angle: f32) {
    let view = pen.view;
    let centre = view.at(c.0, c.1);
    let d = &geom::MODE_DIAL;
    let turn = angle.to_radians();
    // Fifty teeth, as on the dial. The photo looks a little from behind, so
    // they show along the far half only.
    let (root, tip) = (view.len(geom::MODE_FACE), view.len(r));
    let shown = |a: f32| {
        let deg = (a.to_degrees() + 150.0).rem_euclid(360.0);
        let ramp = |x: f32| (x / 25.0).clamp(0.0, 1.0);
        ramp(deg).min(ramp(170.0 - deg))
    };
    gear(pen, centre, (root, tip), (50, 0.16), turn, shown);
    let face: Vec<(Pos2, Color32)> = (0..72)
        .map(|k| {
            let a = k as f32 / 72.0 * TAU;
            let c = scale(gray(0.13), 1.0 + 0.12 * rim_light(a));
            (centre + Vec2::angled(a) * root, pen.c(c))
        })
        .collect();
    fan(pen.p, centre, pen.c(gray(0.125)), &face);
    for (k, mode) in ModeDial::ALL.iter().enumerate() {
        let a = d.label_angle[k] + angle;
        let at = centre + Vec2::angled(a.to_radians()) * view.len(d.label_radius);
        let text = match mode {
            ModeDial::CreativeVideo => format!("{MOVIE}M"),
            m => m.short().to_owned(),
        };
        let t = Type {
            size: view.len(geom::TOP_PX * 27.0),
            weight: 0.12,
            angle: (a - d.index_angle).to_radians(),
            stretch: 1.35,
        };
        print::text(pen.p, at, t, &text, pen.c(INK));
    }
}

/// The power lever's tab at `angle` degrees round the mode dial.
pub fn lever(pen: &Pen<'_>, angle: f32) {
    let l = &geom::LEVER;
    let delta = (angle - l.off).to_radians();
    let pts: Vec<Pos2> = l
        .tab
        .iter()
        .map(|&q| {
            let rel = q - l.pivot;
            let q = l.pivot + Vec2::angled(rel.angle() + delta) * rel.length();
            let (a, b) = geom::TOP.mm(q);
            pen.view.at(a, b)
        })
        .collect();
    let base = gray(0.2);
    pen.p.add(Shape::convex_polygon(
        pts.clone(),
        pen.c(base),
        Stroke::NONE,
    ));
    pen.bevel(&pts, Relief::Raised, base, pen.hair(0.22));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn area_of(pts: &[Pos2], tris: &[u32]) -> f32 {
        tris.chunks(3)
            .map(|t| cross(pts[t[0] as usize], pts[t[1] as usize], pts[t[2] as usize]).abs() / 2.0)
            .sum()
    }

    #[test]
    fn ear_clipping_covers_a_concave_outline_once() {
        // An L shape, both ways round.
        let mut pts = vec![
            pos2(0.0, 0.0),
            pos2(4.0, 0.0),
            pos2(4.0, 1.0),
            pos2(1.0, 1.0),
            pos2(1.0, 3.0),
            pos2(0.0, 3.0),
        ];
        for _ in 0..2 {
            let tris = triangulate(&pts);
            assert_eq!(tris.len(), (pts.len() - 2) * 3);
            assert!((area_of(&pts, &tris) - 6.0).abs() < 1e-4);
            pts.reverse();
        }
    }

    #[test]
    fn every_traced_outline_triangulates_to_its_area() {
        for side in [Side::Rear, Side::Top] {
            for part in geom::parts(side).iter().filter(|p| p.outline.closed()) {
                let pts: Vec<Pos2> = part.mm().iter().map(|&(a, b)| pos2(a, b)).collect();
                let tris = triangulate(&pts);
                let want = area2(&pts).abs() / 2.0;
                let got = area_of(&pts, &tris);
                assert!(
                    (got - want).abs() < want * 1e-3 + 1e-3,
                    "{part:?}: {got} vs {want}"
                );
            }
        }
    }
}
