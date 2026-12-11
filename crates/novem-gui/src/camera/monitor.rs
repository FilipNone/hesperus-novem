// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! The free-angle monitor as a 3D panel on its two hinges: projection into
//! either view, touch mapping, and dragging it by hand.

use eframe::egui::{Color32, Mesh, Painter, Pos2, TextureId, pos2};
use novem_s9::{Monitor, spec};

use super::gesture::{CLICK, Grab, Hinge};
use super::space::{Side, V3, View, v3};

/// Monitor assembly in body millimetres, measured in the closed, facing-out
/// pose.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Geometry {
    /// Panel box.
    pub x: (f32, f32),
    pub y: (f32, f32),
    pub z: (f32, f32),
    /// Display glass on the front face.
    pub lcd_x: (f32, f32),
    pub lcd_y: (f32, f32),
    /// Vertical hinge axis as (x, z).
    pub hinge: (f32, f32),
    /// Horizontal turn axis as (y, z).
    pub axis: (f32, f32),
}

impl Geometry {
    fn turn_centre(&self) -> V3 {
        v3(0.0, self.axis.0, self.axis.1)
    }

    fn hinge_centre(&self) -> V3 {
        v3(self.hinge.0, 0.0, self.hinge.1)
    }

    /// World position of a point given in the closed pose.
    pub fn place(&self, pose: Monitor, p: V3) -> V3 {
        self.place_at(pose.swing(), pose.turn(), p)
    }

    fn place_at(&self, swing: f32, turn: f32, p: V3) -> V3 {
        p.about_x(self.turn_centre(), turn - 180.0)
            .about_y(self.hinge_centre(), swing)
    }

    /// The arm turns with the swing only.
    fn place_arm(&self, pose: Monitor, p: V3) -> V3 {
        p.about_y(self.hinge_centre(), pose.swing())
    }

    fn turn_normal(&self, pose: Monitor, n: V3) -> V3 {
        n.about_x(V3::default(), pose.turn() - 180.0)
            .about_y(V3::default(), pose.swing())
    }
}

/// Which surface of the panel a face is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Face {
    Display,
    Back,
    Top,
    Bottom,
    HingeEdge,
    FreeEdge,
}

/// A texture and where each corner of a face samples it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Skin {
    pub texture: TextureId,
    /// UVs for the face corners in the order of [`corners`].
    pub uv: [Pos2; 4],
    /// Normal of this face in the pose the texture was photographed in.
    pub lit_normal: V3,
}

/// Textures for every panel surface, plus flat colours as a fallback.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Look {
    pub display: Option<Skin>,
    /// Display face as photographed swung out, blended in with the swing.
    pub display_open: Option<Skin>,
    pub back: Option<Skin>,
    pub top: Option<Skin>,
    /// Untouched photo pixels around the monitor, drawn instead of the 3D
    /// panel while it sits where the photo shows it.
    pub rest: Option<(TextureId, eframe::egui::Rect)>,
    /// The arm's face toward the user when closed, and its other face,
    /// photographed swung out.
    pub arm_closed: Option<Skin>,
    pub arm: Option<Skin>,
    pub panel: Color32,
    pub edge: Color32,
    pub glass: Color32,
    /// A tiling texture and the millimetres one tile covers, for the faces
    /// without a skin.
    pub grain: Option<(TextureId, f32)>,
}

/// Corners of a face in the closed pose, clockwise as seen from outside,
/// starting at the corner that is top-left in the photo of that face.
pub fn corners(g: &Geometry, face: Face) -> ([V3; 4], V3) {
    let (x0, x1) = g.x;
    let (y0, y1) = g.y;
    let (z0, z1) = g.z;
    match face {
        Face::Display => (
            [
                v3(x0, y1, z1),
                v3(x1, y1, z1),
                v3(x1, y0, z1),
                v3(x0, y0, z1),
            ],
            v3(0.0, 0.0, 1.0),
        ),
        Face::Back => (
            [
                v3(x1, y1, z0),
                v3(x0, y1, z0),
                v3(x0, y0, z0),
                v3(x1, y0, z0),
            ],
            v3(0.0, 0.0, -1.0),
        ),
        Face::Top => (
            [
                v3(x0, y1, z0),
                v3(x1, y1, z0),
                v3(x1, y1, z1),
                v3(x0, y1, z1),
            ],
            v3(0.0, 1.0, 0.0),
        ),
        Face::Bottom => (
            [
                v3(x0, y0, z1),
                v3(x1, y0, z1),
                v3(x1, y0, z0),
                v3(x0, y0, z0),
            ],
            v3(0.0, -1.0, 0.0),
        ),
        Face::HingeEdge => (
            [
                v3(x0, y1, z0),
                v3(x0, y1, z1),
                v3(x0, y0, z1),
                v3(x0, y0, z0),
            ],
            v3(-1.0, 0.0, 0.0),
        ),
        Face::FreeEdge => (
            [
                v3(x1, y1, z1),
                v3(x1, y1, z0),
                v3(x1, y0, z0),
                v3(x1, y0, z1),
            ],
            v3(1.0, 0.0, 0.0),
        ),
    }
}

const FACES: [Face; 6] = [
    Face::Display,
    Face::Back,
    Face::Top,
    Face::Bottom,
    Face::HingeEdge,
    Face::FreeEdge,
];

const LIGHT: V3 = v3(-0.32, 0.62, 0.71);

fn shade(n: V3) -> f32 {
    0.55 + 0.45 * n.dot(LIGHT).max(0.0)
}

/// Brightness relative to how the face was lit in its photo.
fn relight(now: V3, photographed: V3) -> f32 {
    (shade(now) / shade(photographed)).clamp(0.3, 1.0)
}

fn tint(color: Color32, k: f32, alpha: f32) -> Color32 {
    let [r, g, b, _] = color.to_array();
    let s = |v: u8| (f32::from(v) * k).round().clamp(0.0, 255.0) as u8;
    Color32::from_rgb(s(r), s(g), s(b)).gamma_multiply(alpha)
}

fn quad(painter: &Painter, texture: TextureId, pts: [Pos2; 4], uv: [Pos2; 4], color: Color32) {
    let mut mesh = Mesh::with_texture(texture);
    for (p, uv) in pts.into_iter().zip(uv) {
        mesh.vertices
            .push(eframe::egui::epaint::Vertex { pos: p, uv, color });
    }
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(0, 2, 3);
    painter.add(mesh);
}

const WHITE_UV: [Pos2; 4] = [Pos2::ZERO; 4];

/// Texture and UVs for a face without a skin: the grain laid at its real
/// size, or plain white.
fn grained(grain: Option<(TextureId, f32)>, c: &[V3; 4]) -> (TextureId, [Pos2; 4]) {
    let Some((texture, tile)) = grain else {
        return (TextureId::default(), WHITE_UV);
    };
    let len = |a: V3, b: V3| (a - b).dot(a - b).sqrt() / tile;
    let (u, v) = (len(c[1], c[0]), len(c[3], c[0]));
    (
        texture,
        [pos2(0.0, 0.0), pos2(u, 0.0), pos2(u, v), pos2(0.0, v)],
    )
}

/// Everything needed to draw and hit-test the monitor in one view.
#[derive(Debug, Clone, Copy)]
pub struct Projected {
    pub view: View,
    pub pose: Monitor,
    pub geometry: Geometry,
    /// Hinge arm as x and y ranges in the closed pose.
    pub arm: ((f32, f32), (f32, f32)),
    /// 0 hides the monitor, 1 shows it fully.
    pub opacity: f32,
}

impl Projected {
    fn facing(&self, n: V3) -> f32 {
        self.geometry
            .turn_normal(self.pose, n)
            .dot(self.view.toward_viewer())
    }

    fn screen(&self, p: V3) -> Pos2 {
        self.view.project(self.geometry.place(self.pose, p))
    }

    pub fn paint(&self, painter: &Painter, look: &Look, lcd: TextureId, lit: f32) {
        if self.opacity <= 0.0 {
            return;
        }
        if let Some((texture, rect)) = look.rest {
            painter.image(
                texture,
                rect,
                eframe::egui::Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)),
                Color32::WHITE.gamma_multiply(self.opacity),
            );
            self.paint_lcd(painter, lcd, lit);
            return;
        }
        let g = &self.geometry;
        let mut faces: Vec<(f32, Face)> = FACES
            .iter()
            .filter(|f| self.facing(corners(g, **f).1) > 1e-3)
            .map(|f| {
                let (c, _) = corners(g, *f);
                let mid = (c[0] + c[2]) * 0.5;
                (self.view.depth(g.place(self.pose, mid)), *f)
            })
            .collect();
        faces.sort_by(|a, b| a.0.total_cmp(&b.0));
        self.paint_arm(painter, look);
        for (_, face) in faces {
            self.paint_face(painter, look, face, lcd, lit);
        }
    }

    fn paint_arm(&self, painter: &Painter, look: &Look) {
        let g = &self.geometry;
        let reveal = match self.view.side {
            Side::Rear => (self.pose.swing() / 8.0).clamp(0.0, 1.0),
            Side::Top => 0.0,
        } * self.opacity;
        if reveal <= 0.0 {
            return;
        }
        let ((x0, x1), (y0, y1)) = self.arm;
        let z = g.z.1;
        let local = [v3(x0, y1, z), v3(x1, y1, z), v3(x1, y0, z), v3(x0, y0, z)];
        let pts = local.map(|p| self.view.project(g.place_arm(self.pose, p)));
        // The face that was toward the user turns away past 90°.
        let n = v3(0.0, 0.0, 1.0).about_y(V3::default(), self.pose.swing());
        let (n, skin) = if n.dot(self.view.toward_viewer()) < 0.0 {
            (n * -1.0, look.arm)
        } else {
            (n, look.arm_closed)
        };
        match skin {
            Some(s) => {
                let k = relight(n, s.lit_normal);
                quad(
                    painter,
                    s.texture,
                    pts,
                    s.uv,
                    tint(Color32::WHITE, k, reveal),
                );
            }
            None => {
                let k = relight(n, v3(0.0, 0.0, 1.0));
                let (texture, uv) = grained(look.grain, &local);
                quad(painter, texture, pts, uv, tint(look.edge, k, reveal));
            }
        }
    }

    fn paint_face(&self, painter: &Painter, look: &Look, face: Face, lcd: TextureId, lit: f32) {
        let g = &self.geometry;
        let (c, normal) = corners(g, face);
        let pts = c.map(|p| self.screen(p));
        let now = self.geometry.turn_normal(self.pose, normal);
        let alpha = self.opacity;
        let skin = match face {
            Face::Display => look.display,
            Face::Back => look.back,
            Face::Top | Face::Bottom => look.top,
            Face::HingeEdge | Face::FreeEdge => None,
        };
        match skin {
            Some(s) => {
                let k = relight(now, s.lit_normal);
                quad(
                    painter,
                    s.texture,
                    pts,
                    s.uv,
                    tint(Color32::WHITE, k, alpha),
                );
            }
            None => {
                let base = match face {
                    Face::Display | Face::Back => look.panel,
                    _ => look.edge,
                };
                let k = relight(now, v3(0.0, 0.0, 1.0));
                let (texture, uv) = grained(look.grain, &c);
                quad(painter, texture, pts, uv, tint(base, k, alpha));
            }
        }
        if face != Face::Display {
            return;
        }
        if let Some(open) = look.display_open {
            let mix = (self.pose.swing() / Monitor::SWING_MAX).clamp(0.0, 1.0) * alpha;
            if mix > 0.0 {
                let k = relight(now, open.lit_normal);
                quad(
                    painter,
                    open.texture,
                    pts,
                    open.uv,
                    tint(Color32::WHITE, k, mix),
                );
            }
        }
        if look.display.is_none() {
            let glass = self.lcd_corners().map(|p| self.screen(p));
            quad(
                painter,
                TextureId::default(),
                glass,
                WHITE_UV,
                tint(look.glass, 1.0, alpha),
            );
        }
        self.paint_lcd(painter, lcd, lit);
    }

    fn paint_lcd(&self, painter: &Painter, lcd: TextureId, lit: f32) {
        if lit <= 0.0 || self.facing(v3(0.0, 0.0, 1.0)) <= 1e-3 {
            return;
        }
        let now = self.geometry.turn_normal(self.pose, v3(0.0, 0.0, 1.0));
        let glass = self.lcd_corners().map(|p| self.screen(p));
        let uv = [
            pos2(0.0, 0.0),
            pos2(1.0, 0.0),
            pos2(1.0, 1.0),
            pos2(0.0, 1.0),
        ];
        let k = relight(now, v3(0.0, 0.0, 1.0)).max(0.75);
        let tint = tint(Color32::WHITE, k, lit * self.opacity);
        quad(painter, lcd, glass, uv, tint);
    }

    fn lcd_corners(&self) -> [V3; 4] {
        let g = &self.geometry;
        let z = g.z.1;
        let (x0, x1) = g.lcd_x;
        let (y0, y1) = g.lcd_y;
        [v3(x0, y1, z), v3(x1, y1, z), v3(x1, y0, z), v3(x0, y0, z)]
    }

    /// LCD pixel under a screen point, when the display faces this view.
    pub fn touch(&self, p: Pos2) -> Option<(u16, u16)> {
        if self.opacity < 0.5 || self.facing(v3(0.0, 0.0, 1.0)) < 0.3 {
            return None;
        }
        let [a, b, _, d] = self.lcd_corners().map(|c| self.screen(c));
        let (u, v) = unmix(a, b, d, p)?;
        if !(0.0..=1.0).contains(&u) || !(0.0..=1.0).contains(&v) {
            return None;
        }
        let (w, h) = (spec::LCD.width as f32, spec::LCD.height as f32);
        Some((
            (u * w).clamp(0.0, w - 1.0) as u16,
            (v * h).clamp(0.0, h - 1.0) as u16,
        ))
    }

    /// Outline of the whole panel on screen.
    pub fn outline(&self) -> Vec<Pos2> {
        let g = &self.geometry;
        let mut pts: Vec<Pos2> = [g.x.0, g.x.1]
            .into_iter()
            .flat_map(|x| [g.y.0, g.y.1].map(|y| (x, y)))
            .flat_map(|(x, y)| [g.z.0, g.z.1].map(|z| self.screen(v3(x, y, z))))
            .collect();
        hull(&mut pts)
    }

    /// Screen point at a fraction of the picture, which the camera turns
    /// upright when the panel hangs upside down.
    pub fn picture_point(&self, u: f32, v: f32) -> Pos2 {
        let (u, v) = if self.pose.is_upside_down() {
            (1.0 - u, 1.0 - v)
        } else {
            (u, v)
        };
        let [a, b, _, d] = self.lcd_corners().map(|p| self.screen(p));
        a + (b - a) * u + (d - a) * v
    }

    /// Screen point of the display centre, for tests and hints.
    pub fn lcd_centre(&self) -> Pos2 {
        let [a, _, c, _] = self.lcd_corners().map(|p| self.screen(p));
        a + (c - a) * 0.5
    }

    /// The point of the panel under the screen point, in closed-pose
    /// millimetres, taking the face nearest the viewer.
    pub fn grab(&self, p: Pos2) -> Option<V3> {
        if self.opacity < 0.5 {
            return None;
        }
        let g = &self.geometry;
        FACES
            .iter()
            .filter(|f| self.facing(corners(g, **f).1) > 1e-3)
            .filter_map(|f| {
                let (c, _) = corners(g, *f);
                let [a, b, _, d] = c.map(|q| self.screen(q));
                let (u, v) = unmix(a, b, d, p)?;
                ((0.0..=1.0).contains(&u) && (0.0..=1.0).contains(&v)).then(|| {
                    let local = c[0] + (c[1] - c[0]) * u + (c[3] - c[0]) * v;
                    (self.view.depth(g.place(self.pose, local)), local)
                })
            })
            .max_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(_, local)| local)
    }

    /// One frame of a monitor drag with the pointer at `pointer`.
    pub fn drag(&self, grab: &mut Grab, pointer: Pos2) -> Dragged {
        let pose = self.pose;
        let (hinge, anchor) = match (grab.hinge, grab.rest) {
            (None, _) => (Grab::pick(pointer - grab.start), grab.start),
            (Some(h), Some(rest)) => match Grab::pick(pointer - rest) {
                Some(next) if next != h => (Some(next), rest),
                Some(_) => {
                    grab.rest = Some(pointer);
                    (Some(h), rest)
                }
                None => (Some(h), rest),
            },
            (Some(h), None) => (Some(h), pointer),
        };
        let Some(hinge) = hinge else {
            return Dragged::idle(pose);
        };
        if grab.hinge != Some(hinge) {
            grab.hinge = Some(hinge);
            grab.offset = anchor - self.screen(self.lever(grab.point, hinge));
            grab.branch = self.branch(grab.point, hinge);
        }
        if hinge == Hinge::Turn && pose.swing() < Monitor::CLEARANCE {
            grab.rest.get_or_insert(pointer);
            return Dragged {
                pose,
                moved: true,
                refused: true,
            };
        }
        let want = hinge.snap(self.follow(grab, hinge, pointer - grab.offset));
        let next = hinge.moved(pose, want);
        let stuck = hinge.angle(next) != want;
        if stuck || hinge.resting(next) {
            grab.rest.get_or_insert(pointer);
        } else {
            grab.rest = None;
        }
        Dragged {
            pose: next,
            moved: true,
            refused: false,
        }
    }

    /// The grabbed point, moved out from the hinge's axis when it's too close
    /// to give the pointer any grip.
    fn lever(&self, p: V3, hinge: Hinge) -> V3 {
        let g = &self.geometry;
        match hinge {
            Hinge::Swing => {
                let dx = p.x - g.hinge.0;
                v3(g.hinge.0 + dx.max(MIN_LEVER), p.y, p.z)
            }
            Hinge::Turn => {
                let (dy, dz) = (p.y - g.axis.0, p.z - g.axis.1);
                let len = dy.hypot(dz);
                if len >= MIN_LEVER {
                    return p;
                }
                let (uy, uz) = if len < 1e-3 {
                    (1.0, 0.0)
                } else {
                    (dy / len, dz / len)
                };
                v3(p.x, g.axis.0 + uy * MIN_LEVER, g.axis.1 + uz * MIN_LEVER)
            }
        }
    }

    fn place_hinge(&self, p: V3, hinge: Hinge, angle: f32) -> V3 {
        match hinge {
            Hinge::Swing => self.geometry.place_at(angle, self.pose.turn(), p),
            Hinge::Turn => self.geometry.place_at(self.pose.swing(), angle, p),
        }
    }

    /// The lever point goes round a circle, so on screen its coordinate
    /// along the hinge's direction is `c + r·cos(angle − phase)`. Returns
    /// (c, r, phase in degrees).
    fn wave(&self, p: V3, hinge: Hinge) -> (f32, f32, f32) {
        let at = |a: f32| {
            let q = self.view.project(self.place_hinge(p, hinge, a));
            hinge.along(q.to_vec2())
        };
        let (q0, q90, q180) = (at(0.0), at(90.0), at(180.0));
        let c = (q0 + q180) / 2.0;
        let (ca, sa) = ((q0 - q180) / 2.0, q90 - c);
        (c, ca.hypot(sa), sa.atan2(ca).to_degrees())
    }

    /// Which way round a stroke goes. Starting where the grabbed point is
    /// furthest out on screen, both ways move it the same, so the point
    /// comes toward the viewer, as a finger pulls it.
    fn branch(&self, grabbed: V3, hinge: Hinge) -> f32 {
        let p = self.lever(grabbed, hinge);
        let (_, _, phase) = self.wave(p, hinge);
        let now = hinge.angle(self.pose);
        let rel = (now - phase + 180.0).rem_euclid(360.0) - 180.0;
        if rel.abs() > CLICK && rel.abs() < 180.0 - CLICK {
            return rel.signum();
        }
        let (lo, hi) = hinge.range();
        let depth = |a: f32| self.view.depth(self.place_hinge(p, hinge, a));
        let mut dir = if depth(now + 1.0) >= depth(now - 1.0) {
            1.0
        } else {
            -1.0
        };
        if (dir > 0.0 && now >= hi) || (dir < 0.0 && now <= lo) {
            dir = -dir;
        }
        // Past the far extreme the branches swap sides.
        if rel.abs() <= CLICK { dir } else { -dir }
    }

    /// The angle for the grab's hinge that puts the grabbed point at
    /// `target` along the hinge's direction on screen, on the stroke's
    /// branch and within the hinge's range.
    fn follow(&self, grab: &Grab, hinge: Hinge, target: Pos2) -> f32 {
        let now = hinge.angle(self.pose);
        let p = self.lever(grab.point, hinge);
        let (c, r, phase) = self.wave(p, hinge);
        if r < 1e-3 {
            return now;
        }
        let k = ((hinge.along(target.to_vec2()) - c) / r).clamp(-1.0, 1.0);
        let a = phase + grab.branch * k.acos().to_degrees();
        let a = a + 360.0 * ((now - a) / 360.0).round();
        let (lo, hi) = hinge.range();
        a.clamp(lo, hi)
    }
}

/// Closest a grab may be to a hinge's axis, in millimetres. Nearer than
/// that, a pixel of travel would swing the panel through many degrees.
const MIN_LEVER: f32 = 10.0;

/// What a frame of monitor dragging did.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Dragged {
    pub pose: Monitor,
    /// A hinge is engaged, so `pose` is what the drag asks for.
    pub moved: bool,
    /// The turn was asked for while the monitor is still over the body.
    pub refused: bool,
}

impl Dragged {
    fn idle(pose: Monitor) -> Self {
        Self {
            pose,
            moved: false,
            refused: false,
        }
    }
}

/// Convex hull, counter-clockwise (monotone chain).
fn hull(pts: &mut [Pos2]) -> Vec<Pos2> {
    pts.sort_by(|a, b| a.x.total_cmp(&b.x).then(a.y.total_cmp(&b.y)));
    let cross = |o: Pos2, a: Pos2, b: Pos2| (a - o).x * (b - o).y - (a - o).y * (b - o).x;
    let mut out: Vec<Pos2> = Vec::with_capacity(pts.len() * 2);
    for pass in 0..2 {
        let start = out.len();
        let ordered: Vec<Pos2> = if pass == 0 {
            pts.to_vec()
        } else {
            pts.iter().rev().copied().collect()
        };
        for p in ordered {
            while out.len() >= start + 2 && cross(out[out.len() - 2], out[out.len() - 1], p) <= 0.0
            {
                out.pop();
            }
            out.push(p);
        }
        out.pop();
    }
    out
}

/// Solves p = a + u·(b − a) + v·(d − a).
fn unmix(a: Pos2, b: Pos2, d: Pos2, p: Pos2) -> Option<(f32, f32)> {
    let (e1, e2, q) = (b - a, d - a, p - a);
    let det = e1.x * e2.y - e1.y * e2.x;
    if det.abs() < 1e-6 {
        return None;
    }
    let u = (q.x * e2.y - q.y * e2.x) / det;
    let v = (e1.x * q.y - e1.y * q.x) / det;
    Some((u, v))
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::vec2;

    pub(crate) const TEST: Geometry = Geometry {
        x: (10.0, 90.0),
        y: (10.0, 65.0),
        z: (1.0, 7.0),
        lcd_x: (18.0, 84.0),
        lcd_y: (14.0, 61.0),
        hinge: (4.0, 4.0),
        axis: (37.5, 4.0),
    };

    fn view(side: Side) -> View {
        View {
            side,
            origin: pos2(200.0, 300.0),
            scale: 2.0,
        }
    }

    fn projected(pose: Monitor, side: Side) -> Projected {
        Projected {
            view: view(side),
            pose,
            geometry: TEST,
            arm: ((2.0, 10.0), (30.0, 45.0)),
            opacity: 1.0,
        }
    }

    #[test]
    fn swung_out_flat_mirrors_across_the_hinge() {
        let p = TEST.place(Monitor::SIDE, v3(TEST.x.1, TEST.y.1, TEST.z.1));
        assert!(
            (p.x - (2.0 * TEST.hinge.0 - TEST.x.1)).abs() < 1e-3,
            "{p:?}"
        );
        assert!((p.y - (2.0 * TEST.axis.0 - TEST.y.1)).abs() < 1e-3, "{p:?}");
    }

    #[test]
    fn touch_maps_the_glass_in_both_flat_poses() {
        let closed = projected(Monitor::OUT, Side::Rear);
        let (x, y) = closed.touch(closed.lcd_centre()).expect("faces the user");
        assert!(x.abs_diff(480) <= 1 && y.abs_diff(320) <= 1);
        let top_left = closed
            .view
            .project(v3(TEST.lcd_x.0 + 0.2, TEST.lcd_y.1 - 0.2, 7.0));
        let (x, y) = closed.touch(top_left).unwrap();
        assert!(x < 10 && y < 10, "{x},{y}");
        // Swung out the panel is upside down; the firmware rotates the image.
        let side = projected(Monitor::SIDE, Side::Rear);
        let at = side.view.project(TEST.place(
            Monitor::SIDE,
            v3(TEST.lcd_x.0 + 0.2, TEST.lcd_y.1 - 0.2, 7.0),
        ));
        let (x, y) = side.touch(at).unwrap();
        assert!(x < 10 && y < 10, "{x},{y}");
        assert!(
            projected(Monitor::STOWED, Side::Rear)
                .touch(closed.lcd_centre())
                .is_none()
        );
    }

    /// Presses at `path[0]` and moves through the rest, feeding each pose
    /// back like the GUI does.
    fn drag(pose: Monitor, path: &[Pos2]) -> (Monitor, Grab, Dragged) {
        let start = projected(pose, Side::Rear);
        let mut grab = Grab::new(start.grab(path[0]).expect("on the panel"), path[0]);
        let mut last = Dragged::idle(pose);
        for &p in &path[1..] {
            let m = Projected {
                pose: last.pose,
                ..start
            };
            last = m.drag(&mut grab, p);
        }
        (last.pose, grab, last)
    }

    /// `n` points from `a` to `b`, `a` excluded.
    fn line(a: Pos2, b: Pos2, n: u32) -> impl Iterator<Item = Pos2> {
        (1..=n).map(move |k| a + (b - a) * (k as f32 / n as f32))
    }

    fn path(points: &[Pos2], n: u32) -> Vec<Pos2> {
        let mut out = vec![points[0]];
        for w in points.windows(2) {
            out.extend(line(w[0], w[1], n));
        }
        out
    }

    #[test]
    fn a_swing_keeps_the_grabbed_point_under_the_pointer() {
        let view = view(Side::Rear);
        let from = view.project(v3(85.0, 40.0, 7.0));
        let to = view.project(v3(30.0, 46.0, 7.0));
        let (pose, grab, _) = drag(Monitor::OUT, &path(&[from, to], 20));
        assert_eq!(grab.hinge, Some(Hinge::Swing));
        assert_eq!(pose.turn(), 180.0, "{pose:?}");
        let now = projected(pose, Side::Rear).screen(grab.point);
        assert!((now.x - to.x).abs() < 0.5, "{now:?} vs {to:?}");
        assert!((now.y - from.y).abs() < 1e-3, "a swing can't lift it");
    }

    #[test]
    fn the_swing_snaps_into_its_click() {
        let view = view(Side::Rear);
        let from = view.project(v3(85.0, 40.0, 7.0));
        // Where the grabbed point is with the monitor 170° out, inside the
        // click's pull: 81 mm from the hinge, 3 mm behind it.
        let at = |deg: f32| {
            let (s, c) = deg.to_radians().sin_cos();
            view.project(v3(4.0 + 81.0 * c - 3.0 * s, 40.0, 7.0))
        };
        let to = at(170.0);
        let (pose, ..) = drag(Monitor::OUT, &path(&[from, to], 30));
        assert_eq!(pose.swing(), Monitor::SWING_CLICK, "{pose:?}");
        let back = at(8.0);
        let (pose, ..) = drag(Monitor::OUT, &path(&[from, to, back], 30));
        assert_eq!(pose, Monitor::OUT, "it clicks shut too");
    }

    #[test]
    fn a_stroke_moves_one_hinge_only() {
        let side = projected(Monitor::SIDE, Side::Rear);
        let at = side.lcd_centre() + vec2(-20.0, -25.0);
        let (pose, ..) = drag(Monitor::SIDE, &path(&[at, at + vec2(-14.0, 40.0)], 20));
        assert_eq!(pose.swing(), 180.0, "{pose:?}");
        assert!(pose.turn().abs() > 20.0, "{pose:?}");
        let (pose, ..) = drag(Monitor::SIDE, &path(&[at, at + vec2(60.0, 25.0)], 20));
        assert_eq!(pose.turn(), 0.0, "{pose:?}");
        assert!(pose.swing() < 160.0, "{pose:?}");
    }

    #[test]
    fn a_turn_follows_the_pointer_and_pulls_the_grabbed_edge_closer() {
        let side = projected(Monitor::SIDE, Side::Rear);
        let near_top = TEST.place(Monitor::SIDE, v3(50.0, 12.0, 7.0));
        let from = side.view.project(near_top);
        let to = from + vec2(0.0, 30.0);
        let (pose, grab, _) = drag(Monitor::SIDE, &path(&[from, to], 20));
        assert_eq!(grab.hinge, Some(Hinge::Turn));
        assert_eq!(pose.swing(), 180.0);
        let m = projected(pose, Side::Rear);
        let now = m.screen(grab.point);
        assert!((now.y - to.y).abs() < 0.5, "{now:?} vs {to:?}");
        let depth = |p: Monitor| side.view.depth(TEST.place(p, grab.point));
        assert!(depth(pose) > depth(Monitor::SIDE), "{pose:?}");
    }

    #[test]
    fn turning_needs_the_monitor_swung_clear() {
        let start = projected(Monitor::OUT, Side::Rear);
        let from = start.view.project(v3(50.0, 64.0, 7.0));
        let (pose, _, last) = drag(Monitor::OUT, &path(&[from, from + vec2(0.0, 60.0)], 10));
        assert_eq!(pose, Monitor::OUT);
        assert!(last.refused);
        // Going sideways afterwards swings it as usual.
        let (pose, _, last) = drag(
            Monitor::OUT,
            &path(
                &[from, from + vec2(0.0, 60.0), from + vec2(-80.0, 60.0)],
                10,
            ),
        );
        assert!(!last.refused && pose.swing() > 30.0, "{pose:?}");
    }

    #[test]
    fn the_turn_takes_over_once_the_swing_clicks_in() {
        let view = view(Side::Rear);
        let from = view.project(v3(60.0, 50.0, 7.0));
        let out = view.project(v3(-80.0, 50.0, 7.0));
        // The grabbed point sits above the turn axis, as far up as it goes,
        // so only a pull down can move it.
        let down = out + vec2(0.0, 30.0);
        let (pose, grab, _) = drag(Monitor::OUT, &path(&[from, out, down], 20));
        assert_eq!(grab.hinge, Some(Hinge::Turn));
        assert_eq!(pose.swing(), Monitor::SWING_CLICK);
        assert!((pose.turn() - 180.0).abs() > 20.0, "{pose:?}");
        // Mid-swing a vertical wobble doesn't start a turn.
        let mid = view.project(v3(20.0, 50.0, 7.0));
        let (pose, ..) = drag(Monitor::OUT, &path(&[from, mid, mid + vec2(0.0, 30.0)], 20));
        assert_eq!(pose.turn(), 180.0, "{pose:?}");
    }
}
