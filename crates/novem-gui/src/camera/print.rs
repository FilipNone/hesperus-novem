// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! What's printed on the body, drawn as strokes: lettering in a small
//! built-in face, and the icons by the buttons, copied from the photos.

use eframe::egui::{Color32, Painter, Pos2, Shape, Stroke, Vec2, emath::Rot2, pos2, vec2};

/// How a line of lettering is set.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Type {
    /// Cap height on screen.
    pub size: f32,
    /// Stroke width over cap height.
    pub weight: f32,
    /// Clockwise turn, radians.
    pub angle: f32,
    /// Letter width over the keys' narrow face: about 1.35 for the round
    /// face on the top plate.
    pub stretch: f32,
}

/// The cine camera on the mode dial, set before an M.
pub const MOVIE: char = '\u{e000}';

#[derive(Debug, Default)]
struct Glyph {
    width: f32,
    strokes: Vec<Vec<(f32, f32)>>,
    dots: Vec<(f32, f32)>,
}

/// Points round an ellipse from `from` to `to` degrees, clockwise on
/// screen when `to` is larger.
fn arc(c: (f32, f32), r: (f32, f32), from: f32, to: f32) -> impl Iterator<Item = (f32, f32)> {
    let n = ((to - from).abs() / 12.0).ceil().max(2.0) as usize;
    (0..=n).map(move |k| {
        let a = (from + (to - from) * k as f32 / n as f32).to_radians();
        (c.0 + r.0 * a.cos(), c.1 + r.1 * a.sin())
    })
}

impl Glyph {
    fn new(width: f32) -> Self {
        Self {
            width,
            ..Self::default()
        }
    }

    /// Starts a stroke.
    fn line(mut self, pts: &[(f32, f32)]) -> Self {
        self.strokes.push(pts.to_vec());
        self
    }

    /// Continues the last stroke.
    fn to(mut self, pts: &[(f32, f32)]) -> Self {
        if let Some(s) = self.strokes.last_mut() {
            s.extend_from_slice(pts);
        }
        self
    }

    /// Continues the last stroke round an ellipse.
    fn arc(mut self, c: (f32, f32), r: (f32, f32), from: f32, to: f32) -> Self {
        if self.strokes.is_empty() {
            self.strokes.push(Vec::new());
        }
        if let Some(s) = self.strokes.last_mut() {
            s.extend(arc(c, r, from, to));
        }
        self
    }

    fn dot(mut self, at: (f32, f32)) -> Self {
        self.dots.push(at);
        self
    }

    fn ring(self, c: (f32, f32), r: f32) -> Self {
        self.line(&[]).arc(c, (r, r), 0.0, 360.0)
    }

    /// Squeezes the glyph to `width`, as measured on the photos.
    fn fit(mut self, width: f32) -> Self {
        let k = if self.width > 0.0 {
            width / self.width
        } else {
            1.0
        };
        for s in &mut self.strokes {
            for q in s {
                q.0 *= k;
            }
        }
        for d in &mut self.dots {
            d.0 *= k;
        }
        self.width = width;
        self
    }
}

/// Width of each letter between stroke centres in cap heights, measured
/// on the rear photo's key labels.
fn width(c: char) -> Option<f32> {
    Some(match c {
        'A' => 0.62,
        'B' => 0.36,
        'C' => 0.46,
        'D' => 0.46,
        'E' => 0.36,
        'F' => 0.32,
        'L' => 0.32,
        'M' => 0.62,
        'N' => 0.48,
        'O' => 0.58,
        'P' => 0.40,
        'Q' => 0.62,
        'S' => 0.36,
        'T' => 0.46,
        'U' => 0.52,
        'W' => 0.76,
        '&' => 0.56,
        '1' => 0.24,
        '2' | '3' => 0.40,
        _ => return None,
    })
}

/// Glyphs in cap-height units, y down from the cap line. Only what the
/// body carries.
fn glyph(c: char) -> Glyph {
    let g = shape(c);
    match width(c) {
        Some(w) => g.fit(w),
        None => g,
    }
}

fn shape(c: char) -> Glyph {
    let o = |g: Glyph| g.line(&[]).arc((0.32, 0.5), (0.32, 0.5), 0.0, 360.0);
    match c {
        'A' => Glyph::new(0.64)
            .line(&[(0.0, 1.0), (0.32, 0.0), (0.64, 1.0)])
            .line(&[(0.12, 0.68), (0.52, 0.68)]),
        'B' => Glyph::new(0.52)
            .line(&[(0.0, 1.0), (0.0, 0.0), (0.27, 0.0)])
            .arc((0.27, 0.24), (0.22, 0.24), -90.0, 90.0)
            .to(&[(0.0, 0.48)])
            .line(&[(0.27, 0.48)])
            .arc((0.27, 0.74), (0.25, 0.26), -90.0, 90.0)
            .to(&[(0.0, 1.0)]),
        'C' => Glyph::new(0.56)
            .line(&[])
            .arc((0.31, 0.5), (0.31, 0.5), -48.0, -312.0),
        'D' => Glyph::new(0.56)
            .line(&[(0.18, 0.0), (0.0, 0.0), (0.0, 1.0), (0.18, 1.0)])
            .arc((0.18, 0.5), (0.38, 0.5), 90.0, -90.0),
        'E' => Glyph::new(0.46)
            .line(&[(0.46, 0.0), (0.0, 0.0), (0.0, 1.0), (0.46, 1.0)])
            .line(&[(0.0, 0.5), (0.40, 0.5)]),
        'F' => Glyph::new(0.44)
            .line(&[(0.44, 0.0), (0.0, 0.0), (0.0, 1.0)])
            .line(&[(0.0, 0.5), (0.38, 0.5)]),
        'I' => Glyph::new(0.0).line(&[(0.0, 0.0), (0.0, 1.0)]),
        'L' => Glyph::new(0.42).line(&[(0.0, 0.0), (0.0, 1.0), (0.42, 1.0)]),
        'M' => Glyph::new(0.72).line(&[
            (0.0, 1.0),
            (0.0, 0.0),
            (0.36, 0.62),
            (0.72, 0.0),
            (0.72, 1.0),
        ]),
        'N' => Glyph::new(0.58).line(&[(0.0, 1.0), (0.0, 0.0), (0.58, 1.0), (0.58, 0.0)]),
        'O' => o(Glyph::new(0.64)),
        'P' => Glyph::new(0.5)
            .line(&[(0.0, 1.0), (0.0, 0.0), (0.24, 0.0)])
            .arc((0.24, 0.26), (0.26, 0.26), -90.0, 90.0)
            .to(&[(0.0, 0.52)]),
        'Q' => o(Glyph::new(0.64)).line(&[(0.38, 0.68), (0.68, 1.04)]),
        'S' => Glyph::new(0.52)
            .line(&[])
            .arc((0.26, 0.25), (0.25, 0.25), -25.0, -270.0)
            .arc((0.26, 0.75), (0.26, 0.25), -90.0, 155.0),
        'T' => Glyph::new(0.5)
            .line(&[(0.0, 0.0), (0.5, 0.0)])
            .line(&[(0.25, 0.0), (0.25, 1.0)]),
        'U' => Glyph::new(0.56)
            .line(&[(0.0, 0.0), (0.0, 0.72)])
            .arc((0.28, 0.72), (0.28, 0.28), 180.0, 0.0)
            .to(&[(0.56, 0.0)]),
        'W' => Glyph::new(0.86).line(&[
            (0.0, 0.0),
            (0.2, 1.0),
            (0.43, 0.22),
            (0.66, 1.0),
            (0.86, 0.0),
        ]),
        '&' => Glyph::new(0.66).line(&[
            (0.66, 1.0),
            (0.25, 0.45),
            (0.15, 0.28),
            (0.16, 0.12),
            (0.26, 0.02),
            (0.38, 0.01),
            (0.47, 0.08),
            (0.49, 0.20),
            (0.42, 0.32),
            (0.14, 0.52),
            (0.04, 0.66),
            (0.03, 0.80),
            (0.10, 0.93),
            (0.23, 1.0),
            (0.38, 0.99),
            (0.50, 0.91),
            (0.59, 0.77),
            (0.63, 0.60),
        ]),
        '/' => Glyph::new(0.36).line(&[(0.36, 0.0), (0.0, 1.0)]),
        '.' => Glyph::new(0.0).dot((0.0, 0.93)),
        '1' => Glyph::new(0.28).line(&[(0.0, 0.2), (0.28, 0.0), (0.28, 1.0)]),
        '2' => Glyph::new(0.5)
            .line(&[])
            .arc((0.25, 0.26), (0.25, 0.26), -165.0, 30.0)
            .to(&[(0.0, 1.0), (0.52, 1.0)]),
        '3' => Glyph::new(0.5)
            .line(&[])
            .arc((0.25, 0.25), (0.24, 0.25), -160.0, 90.0)
            .line(&[(0.12, 0.49), (0.25, 0.49)])
            .arc((0.25, 0.745), (0.26, 0.255), -90.0, 160.0),
        'i' => Glyph::new(0.0)
            .dot((0.0, 0.08))
            .line(&[(0.0, 0.34), (0.0, 1.0)]),
        MOVIE => Glyph::new(1.06)
            .ring((0.46, 0.16), 0.15)
            .ring((0.80, 0.16), 0.15)
            .line(&[
                (0.31, 0.38),
                (1.06, 0.38),
                (1.06, 0.96),
                (0.31, 0.96),
                (0.31, 0.38),
            ])
            .line(&[(0.31, 0.58), (0.02, 0.44), (0.02, 0.90), (0.31, 0.76)]),
        _ => Glyph::new(0.35),
    }
}

fn is_closed(s: &[(f32, f32)]) -> bool {
    match (s.first(), s.last()) {
        (Some(a), Some(b)) if s.len() > 2 => (a.0 - b.0).hypot(a.1 - b.1) < 1e-3,
        _ => false,
    }
}

fn stroke(p: &Painter, mut pts: Vec<Pos2>, closed: bool, stroke: Stroke) {
    if closed {
        pts.pop();
        p.add(Shape::closed_line(pts, stroke));
    } else {
        p.add(Shape::line(pts, stroke));
    }
}

/// Sets `text` centred on `at`; `\n` breaks lines.
pub fn text(p: &Painter, at: Pos2, t: Type, text: &str, color: Color32) {
    const LEAD: f32 = 1.32;
    let lines: Vec<&str> = text.split('\n').collect();
    let block = (lines.len() as f32 - 1.0) * LEAD + 1.0;
    let rot = Rot2::from_angle(t.angle);
    let pen = Stroke::new(t.weight * t.size, color);
    let gap = 0.16 + t.weight;
    for (k, line) in lines.iter().enumerate() {
        let glyphs: Vec<Glyph> = line
            .chars()
            .map(|c| {
                let g = glyph(c);
                let w = g.width * t.stretch;
                g.fit(w)
            })
            .collect();
        let width = glyphs.iter().map(|g| g.width).sum::<f32>()
            + gap * glyphs.len().saturating_sub(1) as f32;
        let mut x = -width / 2.0;
        let y = k as f32 * LEAD - block / 2.0;
        for g in &glyphs {
            let place = |(gx, gy): (f32, f32)| at + rot * (vec2(x + gx, y + gy) * t.size);
            for s in &g.strokes {
                stroke(p, s.iter().map(|&q| place(q)).collect(), is_closed(s), pen);
            }
            for &d in &g.dots {
                p.circle_filled(place(d), t.size * t.weight * 0.62, color);
            }
            x += g.width + gap;
        }
    }
}

/// Corners of a rounded rectangle, clockwise.
pub fn rounded(min: Pos2, max: Pos2, r: f32) -> Vec<Pos2> {
    let r = r.min((max.x - min.x) / 2.0).min((max.y - min.y) / 2.0);
    let corners = [
        (pos2(max.x - r, min.y + r), -90.0),
        (pos2(max.x - r, max.y - r), 0.0),
        (pos2(min.x + r, max.y - r), 90.0),
        (pos2(min.x + r, min.y + r), 180.0),
    ];
    corners
        .into_iter()
        .flat_map(|(c, a0)| {
            (0..=6).map(move |k| c + Vec2::angled((a0 + 15.0 * k as f32).to_radians()) * r)
        })
        .collect()
}

/// An icon drawn in its own units around a centre.
struct Icon<'a> {
    p: &'a Painter,
    c: Pos2,
    u: f32,
    color: Color32,
}

impl Icon<'_> {
    fn at(&self, x: f32, y: f32) -> Pos2 {
        self.c + vec2(x, y) * self.u
    }

    fn pen(&self, w: f32) -> Stroke {
        Stroke::new(w * self.u, self.color)
    }

    fn line(&self, pts: &[(f32, f32)], w: f32) {
        let pts = pts.iter().map(|&(x, y)| self.at(x, y)).collect();
        self.p.add(Shape::line(pts, self.pen(w)));
    }

    fn frame(&self, min: (f32, f32), max: (f32, f32), r: f32, w: f32) {
        let pts = rounded(self.at(min.0, min.1), self.at(max.0, max.1), r * self.u);
        self.p.add(Shape::closed_line(pts, self.pen(w)));
    }

    fn fill(&self, pts: &[(f32, f32)], color: Color32) {
        let pts = pts.iter().map(|&(x, y)| self.at(x, y)).collect();
        self.p.add(Shape::convex_polygon(pts, color, Stroke::NONE));
    }

    fn dot(&self, x: f32, y: f32, r: f32) {
        self.p.circle_filled(self.at(x, y), r * self.u, self.color);
    }
}

/// Playback: a triangle in a rounded frame. `u` is the key radius.
pub fn play(p: &Painter, c: Pos2, u: f32, color: Color32) {
    let i = Icon { p, c, u, color };
    i.frame((-0.51, -0.30), (0.51, 0.42), 0.15, 0.09);
    i.fill(&[(-0.21, -0.14), (0.31, 0.06), (-0.21, 0.27)], color);
}

/// Cancel: a hooked arrow pointing left. `u` is the key radius.
pub fn back(p: &Painter, c: Pos2, u: f32, color: Color32) {
    let i = Icon { p, c, u, color };
    let mut shaft = vec![(-0.14, -0.06), (0.17, -0.06)];
    shaft.extend(arc((0.17, 0.18), (0.24, 0.24), -90.0, 90.0));
    shaft.push((-0.38, 0.42));
    i.line(&shaft, 0.11);
    i.fill(&[(-0.46, -0.06), (-0.10, -0.29), (-0.10, 0.17)], color);
}

/// Exposure compensation: a square split corner to corner, plus on the
/// dark half and minus on the light one. `u` is the key radius.
pub fn exposure(p: &Painter, c: Pos2, u: f32, ink: Color32, cap: Color32) {
    let i = Icon {
        p,
        c,
        u,
        color: ink,
    };
    let s = 0.48;
    i.frame((-s, -s), (s, s), 0.02, 0.08);
    i.fill(&[(s, -s), (s, s), (-s, s)], ink);
    i.line(&[(-0.34, -0.20), (-0.08, -0.20)], 0.08);
    i.line(&[(-0.21, -0.33), (-0.21, -0.07)], 0.08);
    let minus = Icon { color: cap, ..i };
    minus.line(&[(0.08, 0.27), (0.36, 0.27)], 0.08);
}

/// Trash can by the Cancel key, in rear photo pixels.
pub fn trash(p: &Painter, c: Pos2, u: f32, color: Color32) {
    let i = Icon { p, c, u, color };
    i.line(&[(-10.6, -5.4), (3.9, -9.3)], 1.4);
    i.line(
        &[(-5.0, -6.9), (-5.2, -8.6), (-1.6, -9.6), (-1.0, -8.0)],
        1.2,
    );
    i.frame((-6.4, -2.8), (6.4, 10.4), 2.0, 1.4);
    i.line(&[(-2.1, -1.4), (-2.1, 8.9)], 1.2);
    i.line(&[(2.1, -1.4), (2.1, 8.9)], 1.2);
}

/// AF area on the left of the pad, in rear photo pixels.
pub fn af_area(p: &Painter, c: Pos2, u: f32, color: Color32) {
    let i = Icon { p, c, u, color };
    i.frame((-8.3, -6.4), (8.3, 6.4), 1.5, 1.3);
    for (x, y) in [(-4.4, 0.0), (0.0, 0.0), (4.4, 0.0), (0.0, -3.4), (0.0, 3.4)] {
        i.dot(x, y, 1.05);
    }
}

/// Drive mode: stacked frames, in rear photo pixels.
pub fn drive(p: &Painter, c: Pos2, u: f32, color: Color32) {
    let i = Icon { p, c, u, color };
    i.frame((-8.5, -6.75), (4.5, 2.25), 0.6, 1.3);
    i.line(&[(-6.0, 4.25), (6.0, 4.25), (6.0, -4.25)], 1.2);
    i.line(&[(-3.5, 6.75), (8.5, 6.75), (8.5, -1.75)], 1.2);
}

/// Self-timer: a dial with its hand, in rear photo pixels.
pub fn timer(p: &Painter, c: Pos2, u: f32, color: Color32) {
    let i = Icon { p, c, u, color };
    let ring: Vec<(f32, f32)> = arc((0.0, 0.0), (5.6, 5.6), -70.0, 200.0).collect();
    i.line(&ring, 1.3);
    let hand = Vec2::angled((-125.0_f32).to_radians()) * 4.6;
    i.line(&[(0.0, 0.0), (hand.x, hand.y)], 1.3);
    i.dot(1.0, -7.6, 1.2);
}

/// The focal plane mark on the top plate, in top photo pixels.
pub fn focal_plane(p: &Painter, c: Pos2, u: f32, color: Color32) {
    let i = Icon { p, c, u, color };
    let ring: Vec<(f32, f32)> = arc((0.0, 0.0), (12.0, 12.0), 0.0, 360.0).collect();
    i.line(&ring, 3.0);
    i.line(&[(-28.0, 0.0), (29.0, 0.0)], 3.0);
}

/// Inked width of a line of lettering over its cap height, for tests.
#[cfg(test)]
fn width_of(text: &str, weight: f32) -> f32 {
    let gap = 0.16 + weight;
    let glyphs: Vec<Glyph> = text.chars().map(glyph).collect();
    glyphs.iter().map(|g| g.width).sum::<f32>()
        + gap * glyphs.len().saturating_sub(1) as f32
        + weight
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Widths over cap height of the key labels in the rear photo.
    #[test]
    fn labels_are_as_wide_as_printed() {
        for (text, measured) in [
            ("LUT", 27.0 / 12.5),
            ("AFON", 38.0 / 12.5),
            ("ISO", 21.0 / 12.0),
            ("DISP", 29.0 / 13.0),
        ] {
            let w = width_of(text, 0.16);
            assert!((w - measured).abs() < 0.12, "{text}: {w} vs {measured}");
        }
    }

    #[test]
    fn every_label_on_the_body_has_glyphs() {
        for text in [
            "LUT", "AFON", "Q", "DISP.", "MENU", "/SET", "ISO", "WB", "ON", "OFF", "P", "A", "S",
            "M", "S&Q", "C1", "C2", "C3", "iA",
        ] {
            for c in text.chars() {
                let g = glyph(c);
                assert!(!g.strokes.is_empty() || !g.dots.is_empty(), "{c:?}");
            }
        }
        assert!(glyph(MOVIE).strokes.len() > 2);
    }

    #[test]
    fn rounded_rect_stays_inside_its_box() {
        let pts = rounded(pos2(0.0, 0.0), pos2(10.0, 4.0), 3.0);
        assert!(
            pts.iter()
                .all(|p| (-1e-4..=10.0001).contains(&p.x) && (-1e-4..=4.0001).contains(&p.y))
        );
    }
}
