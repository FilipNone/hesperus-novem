// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! Body millimetres and how the two views project them onto the screen.
//!
//! x runs to the right seen from behind, y up from the bottom plate, z out
//! of the back toward the user. The origin is the body's bottom-left edge on
//! the rear surface.

use std::ops::{Add, Mul, Sub};

use eframe::egui::{Pos2, Rect, Vec2, pos2, vec2};

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct V3 {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

pub const fn v3(x: f32, y: f32, z: f32) -> V3 {
    V3 { x, y, z }
}

impl V3 {
    pub fn dot(self, o: Self) -> f32 {
        self.x * o.x + self.y * o.y + self.z * o.z
    }

    /// Rotates about the line through `c` parallel to x. Positive angles
    /// turn +z toward −y.
    pub fn about_x(self, c: Self, degrees: f32) -> Self {
        let (s, k) = degrees.to_radians().sin_cos();
        let (dy, dz) = (self.y - c.y, self.z - c.z);
        v3(self.x, c.y + dy * k - dz * s, c.z + dy * s + dz * k)
    }

    /// Rotates about the line through `c` parallel to y. Positive angles
    /// turn +x toward +z.
    pub fn about_y(self, c: Self, degrees: f32) -> Self {
        let (s, k) = degrees.to_radians().sin_cos();
        let (dx, dz) = (self.x - c.x, self.z - c.z);
        v3(c.x + dx * k - dz * s, self.y, c.z + dx * s + dz * k)
    }
}

impl Add for V3 {
    type Output = Self;
    fn add(self, o: Self) -> Self {
        v3(self.x + o.x, self.y + o.y, self.z + o.z)
    }
}

impl Sub for V3 {
    type Output = Self;
    fn sub(self, o: Self) -> Self {
        v3(self.x - o.x, self.y - o.y, self.z - o.z)
    }
}

impl Mul<f32> for V3 {
    type Output = Self;
    fn mul(self, k: f32) -> Self {
        v3(self.x * k, self.y * k, self.z * k)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Side {
    /// Looking at the back, top of the camera up.
    Rear,
    /// Looking down on the top plate, lens mount up.
    Top,
}

/// Orthographic projection of body millimetres for one view.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct View {
    pub side: Side,
    /// Screen position of the body origin.
    pub origin: Pos2,
    /// Screen points per millimetre.
    pub scale: f32,
}

impl View {
    pub fn project(&self, p: V3) -> Pos2 {
        self.origin + self.plane(p) * self.scale
    }

    fn plane(&self, p: V3) -> Vec2 {
        match self.side {
            Side::Rear => vec2(p.x, -p.y),
            Side::Top => vec2(p.x, p.z),
        }
    }

    /// Unit vector pointing from the camera toward the viewer.
    pub fn toward_viewer(&self) -> V3 {
        match self.side {
            Side::Rear => v3(0.0, 0.0, 1.0),
            Side::Top => v3(0.0, 1.0, 0.0),
        }
    }

    pub fn depth(&self, p: V3) -> f32 {
        p.dot(self.toward_viewer())
    }

    /// Screen point of a 2D position in this view's plane, in millimetres:
    /// (x, y) for the rear view and (x, z) for the top view.
    pub fn at(&self, a: f32, b: f32) -> Pos2 {
        match self.side {
            Side::Rear => self.project(v3(a, b, 0.0)),
            Side::Top => self.project(v3(a, 0.0, b)),
        }
    }

    pub fn len(&self, mm: f32) -> f32 {
        mm * self.scale
    }

    /// Plane millimetres under a screen point, the inverse of [`Self::at`].
    #[cfg(test)]
    pub fn plane_mm(&self, p: Pos2) -> (f32, f32) {
        let d = (p - self.origin) / self.scale;
        match self.side {
            Side::Rear => (d.x, -d.y),
            Side::Top => (d.x, d.y),
        }
    }

    /// Screen rectangle of a plane box given as min/max millimetres.
    pub fn rect(&self, a0: f32, b0: f32, a1: f32, b1: f32) -> Rect {
        Rect::from_two_pos(self.at(a0, b0), self.at(a1, b1))
    }
}

/// Plane extents a view must show, in millimetres.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Extent {
    pub a: (f32, f32),
    pub b: (f32, f32),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Layout {
    pub rear: View,
    pub top: View,
}

impl Layout {
    /// Rear view above the top view, sharing one scale and the x axis.
    pub fn fit(area: Rect, rear: Extent, top: Extent, gap: f32) -> Self {
        let width = rear.a.1.max(top.a.1) - rear.a.0.min(top.a.0);
        let rear_h = rear.b.1 - rear.b.0;
        let top_h = top.b.1 - top.b.0;
        let scale = (area.width() / width)
            .min(area.height() / (rear_h + gap + top_h))
            .max(0.05);
        let left = area.center().x - width * scale / 2.0;
        let top_edge = area.center().y - (rear_h + gap + top_h) * scale / 2.0;
        let x0 = left - rear.a.0.min(top.a.0) * scale;
        let rear_view = View {
            side: Side::Rear,
            origin: pos2(x0, top_edge + rear.b.1 * scale),
            scale,
        };
        let top_view = View {
            side: Side::Top,
            origin: pos2(x0, top_edge + (rear_h + gap - top.b.0) * scale),
            scale,
        };
        Self {
            rear: rear_view,
            top: top_view,
        }
    }

    pub fn view(&self, side: Side) -> &View {
        match side {
            Side::Rear => &self.rear,
            Side::Top => &self.top,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn near(a: V3, b: V3) -> bool {
        (a - b).dot(a - b) < 1e-8
    }

    #[test]
    fn rotations_follow_the_documented_directions() {
        let o = V3::default();
        assert!(near(v3(0.0, 0.0, 1.0).about_x(o, 90.0), v3(0.0, -1.0, 0.0)));
        assert!(near(v3(1.0, 0.0, 0.0).about_y(o, 90.0), v3(0.0, 0.0, 1.0)));
        assert!(near(
            v3(3.0, 1.0, 0.0).about_y(v3(1.0, 0.0, 0.0), 180.0),
            v3(-1.0, 1.0, 0.0)
        ));
    }

    #[test]
    fn layout_stacks_rear_over_top_on_one_x_axis() {
        let area = Rect::from_min_size(Pos2::ZERO, vec2(1000.0, 800.0));
        let rear = Extent {
            a: (-90.0, 130.0),
            b: (0.0, 80.0),
        };
        let top = Extent {
            a: (-90.0, 130.0),
            b: (-60.0, 30.0),
        };
        let l = Layout::fit(area, rear, top, 10.0);
        assert_eq!(l.rear.scale, l.top.scale);
        assert_eq!(l.rear.at(50.0, 0.0).x, l.top.at(50.0, 0.0).x);
        let rear_bottom = l.rear.at(0.0, 0.0).y;
        let top_front = l.top.at(0.0, -60.0).y;
        assert!((top_front - rear_bottom - 10.0 * l.rear.scale).abs() < 1e-3);
        assert!(l.rear.at(0.0, 80.0).y >= -1e-3 && l.top.at(0.0, 30.0).y <= 800.0 + 1e-3);
        let (a, b) = l.rear.plane_mm(l.rear.at(12.0, 34.0));
        assert!((a - 12.0).abs() < 1e-3 && (b - 34.0).abs() < 1e-3);
    }
}
