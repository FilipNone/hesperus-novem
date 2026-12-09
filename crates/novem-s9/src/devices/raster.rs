// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! Path flattening and scanline coverage for the VG core model.
//!
//! Coordinates are surface pixels with y down. Coverage is computed on
//! `SUB` sub-scanlines per pixel row with exact horizontal span edges, which
//! is close to the 4x4 multisampling the core offers.

/// An affine transform: x' = a*x + c*y + e, y' = b*x + d*y + f.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Affine {
    pub a: f32,
    pub b: f32,
    pub c: f32,
    pub d: f32,
    pub e: f32,
    pub f: f32,
}

impl Affine {
    pub const IDENTITY: Affine = Affine {
        a: 1.0,
        b: 0.0,
        c: 0.0,
        d: 1.0,
        e: 0.0,
        f: 0.0,
    };

    pub fn apply(&self, x: f32, y: f32) -> (f32, f32) {
        (
            self.a * x + self.c * y + self.e,
            self.b * x + self.d * y + self.f,
        )
    }
}

/// Fill rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FillRule {
    EvenOdd,
    NonZero,
}

/// Path segment opcodes (the low five bits of a command word).
pub mod op {
    pub const END: u32 = 0;
    pub const CLOSE: u32 = 1;
    pub const MOVE: u32 = 2;
    pub const MOVE_REL: u32 = 3;
    pub const LINE: u32 = 4;
    pub const LINE_REL: u32 = 5;
    pub const QUAD: u32 = 6;
    pub const QUAD_REL: u32 = 7;
    pub const CUBIC: u32 = 8;
    pub const CUBIC_REL: u32 = 9;
}

/// A flattened path: closed polygons in surface space.
#[derive(Debug, Default, Clone)]
pub struct Polygons {
    pub contours: Vec<Vec<(f32, f32)>>,
}

impl Polygons {
    pub fn bounds(&self) -> Option<(f32, f32, f32, f32)> {
        let mut it = self.contours.iter().flatten();
        let &(x, y) = it.next()?;
        let mut b = (x, y, x, y);
        for &(x, y) in it {
            b.0 = b.0.min(x);
            b.1 = b.1.min(y);
            b.2 = b.2.max(x);
            b.3 = b.3.max(y);
        }
        Some(b)
    }
}

/// One path segment: the opcode (low five bits of the command byte) and
/// up to six user-space coordinates.
pub type Segment = (u32, [f32; 6]);

/// Number of coordinates an opcode carries.
pub fn coordinates(cmd: u32) -> usize {
    match cmd {
        op::MOVE | op::MOVE_REL | op::LINE | op::LINE_REL => 2,
        op::QUAD | op::QUAD_REL => 4,
        op::CUBIC | op::CUBIC_REL => 6,
        _ => 0,
    }
}

/// Flattens path segments through `transform` into closed contours.
/// Open subpaths are closed, as filling does.
pub fn flatten(path: &[Segment], transform: &Affine) -> Polygons {
    let mut out = Polygons::default();
    let mut contour: Vec<(f32, f32)> = Vec::new();
    let (mut sx, mut sy) = (0.0f32, 0.0f32);
    let (mut px, mut py) = (0.0f32, 0.0f32);
    let close = |contour: &mut Vec<(f32, f32)>, out: &mut Polygons| {
        if contour.len() > 2 {
            out.contours.push(std::mem::take(contour));
        } else {
            contour.clear();
        }
    };
    for &(cmd, c) in path {
        let rel = matches!(
            cmd,
            op::MOVE_REL | op::LINE_REL | op::QUAD_REL | op::CUBIC_REL
        );
        let (ox, oy) = if rel { (px, py) } else { (0.0, 0.0) };
        if matches!(cmd, op::LINE..=op::CUBIC_REL) && contour.is_empty() {
            contour.push(transform.apply(px, py));
        }
        match cmd {
            op::END => break,
            op::CLOSE => {
                close(&mut contour, &mut out);
                px = sx;
                py = sy;
            }
            op::MOVE | op::MOVE_REL => {
                close(&mut contour, &mut out);
                px = ox + c[0];
                py = oy + c[1];
                sx = px;
                sy = py;
                contour.push(transform.apply(px, py));
            }
            op::LINE | op::LINE_REL => {
                px = ox + c[0];
                py = oy + c[1];
                contour.push(transform.apply(px, py));
            }
            op::QUAD | op::QUAD_REL => {
                let (x1, y1) = (ox + c[0], oy + c[1]);
                let (x2, y2) = (ox + c[2], oy + c[3]);
                let n = segments(transform, &[(px, py), (x1, y1), (x2, y2)]);
                for k in 1..=n {
                    let t = k as f32 / n as f32;
                    let u = 1.0 - t;
                    let x = u * u * px + 2.0 * u * t * x1 + t * t * x2;
                    let y = u * u * py + 2.0 * u * t * y1 + t * t * y2;
                    contour.push(transform.apply(x, y));
                }
                px = x2;
                py = y2;
            }
            op::CUBIC | op::CUBIC_REL => {
                let (x1, y1) = (ox + c[0], oy + c[1]);
                let (x2, y2) = (ox + c[2], oy + c[3]);
                let (x3, y3) = (ox + c[4], oy + c[5]);
                let n = segments(transform, &[(px, py), (x1, y1), (x2, y2), (x3, y3)]);
                for k in 1..=n {
                    let t = k as f32 / n as f32;
                    let u = 1.0 - t;
                    let x = u * u * u * px
                        + 3.0 * u * u * t * x1
                        + 3.0 * u * t * t * x2
                        + t * t * t * x3;
                    let y = u * u * u * py
                        + 3.0 * u * u * t * y1
                        + 3.0 * u * t * t * y2
                        + t * t * t * y3;
                    contour.push(transform.apply(x, y));
                }
                px = x3;
                py = y3;
            }
            _ => {}
        }
    }
    close(&mut contour, &mut out);
    out
}

/// Enough line segments that a curve's control polygon, in surface
/// pixels, is followed to about a quarter pixel.
fn segments(transform: &Affine, points: &[(f32, f32)]) -> usize {
    let mut len = 0.0f32;
    for pair in points.windows(2) {
        let (ax, ay) = transform.apply(pair[0].0, pair[0].1);
        let (bx, by) = transform.apply(pair[1].0, pair[1].1);
        len += ((bx - ax).powi(2) + (by - ay).powi(2)).sqrt();
    }
    ((len / 2.0).sqrt().ceil() as usize * 2).clamp(1, 256)
}

/// Calls `pixel(x, y, coverage)` for every pixel the polygons touch inside
/// `clip` (x0, y0, x1, y1, exclusive). Each pixel is point sampled on a
/// `xs` by `ys` grid at sample centres, as multisampling does, and coverage
/// is the fraction of samples inside, scaled to 0..=255.
pub fn rasterize(
    polys: &Polygons,
    rule: FillRule,
    (xs, ys): (usize, usize),
    clip: (i32, i32, i32, i32),
    mut pixel: impl FnMut(i32, i32, u8),
) {
    let Some((bx0, by0, bx1, by1)) = polys.bounds() else {
        return;
    };
    let x0 = (bx0.floor() as i32).max(clip.0);
    let x1 = (bx1.ceil() as i32).min(clip.2);
    let y0 = (by0.floor() as i32).max(clip.1);
    let y1 = (by1.ceil() as i32).min(clip.3);
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let width = (x1 - x0) as usize;
    let total = (xs * ys) as u32;
    let mut row = vec![0u32; width];
    let mut crossings: Vec<(f32, i32)> = Vec::new();
    for y in y0..y1 {
        row.iter_mut().for_each(|c| *c = 0);
        for s in 0..ys {
            let sy = y as f32 + (s as f32 + 0.5) / ys as f32;
            crossings.clear();
            for contour in &polys.contours {
                let n = contour.len();
                for k in 0..n {
                    let (ax, ay) = contour[k];
                    let (bx, by) = contour[(k + 1) % n];
                    if (ay <= sy && by > sy) || (by <= sy && ay > sy) {
                        let t = (sy - ay) / (by - ay);
                        crossings.push((ax + t * (bx - ax), if by > ay { 1 } else { -1 }));
                    }
                }
            }
            crossings.sort_by(|a, b| a.0.total_cmp(&b.0));
            let mut winding = 0;
            for k in 0..crossings.len().saturating_sub(1) {
                winding += crossings[k].1;
                let inside = match rule {
                    FillRule::EvenOdd => winding % 2 != 0,
                    FillRule::NonZero => winding != 0,
                };
                if inside {
                    add_samples(&mut row, x0, xs, crossings[k].0, crossings[k + 1].0);
                }
            }
        }
        for (i, &c) in row.iter().enumerate() {
            if c > 0 {
                pixel(x0 + i as i32, y, ((c * 255 + total / 2) / total) as u8);
            }
        }
    }
}

/// Counts the sample columns at (s + 0.5) / xs that fall in [l, r).
fn add_samples(row: &mut [u32], x0: i32, xs: usize, l: f32, r: f32) {
    let n = xs as f32;
    let first = ((l - x0 as f32) * n - 0.5).ceil().max(0.0) as usize;
    let end = (((r - x0 as f32) * n - 0.5).ceil().max(0.0) as usize).min(row.len() * xs);
    let mut s = first;
    while s < end {
        let px = s / xs;
        if s.is_multiple_of(xs) && s + xs <= end {
            row[px] += xs as u32;
            s += xs;
        } else {
            row[px] += 1;
            s += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn square(x: f32, y: f32, s: f32) -> Vec<Segment> {
        let p = |cmd, x: f32, y: f32| (cmd, [x, y, 0.0, 0.0, 0.0, 0.0]);
        vec![
            p(op::MOVE, x, y),
            p(op::LINE, x + s, y),
            p(op::LINE, x + s, y + s),
            p(op::LINE, x, y + s),
            p(op::CLOSE, 0.0, 0.0),
        ]
    }

    #[test]
    fn a_pixel_aligned_square_covers_its_pixels_fully() {
        let polys = flatten(&square(2.0, 3.0, 4.0), &Affine::IDENTITY);
        let mut hits = Vec::new();
        rasterize(
            &polys,
            FillRule::NonZero,
            (4, 4),
            (0, 0, 20, 20),
            |x, y, c| hits.push((x, y, c)),
        );
        assert_eq!(hits.len(), 16);
        assert!(
            hits.iter()
                .all(|&(x, y, c)| (2..6).contains(&x) && (3..7).contains(&y) && c == 255)
        );
    }

    #[test]
    fn half_pixel_edges_give_half_coverage() {
        let polys = flatten(&square(0.5, 0.0, 2.0), &Affine::IDENTITY);
        let mut row = vec![0u8; 4];
        rasterize(
            &polys,
            FillRule::NonZero,
            (4, 4),
            (0, 0, 4, 1),
            |x, _, c| row[x as usize] = c,
        );
        assert_eq!(row, [128, 255, 128, 0]);
    }

    #[test]
    fn even_odd_leaves_a_hole() {
        let mut path = square(0.0, 0.0, 6.0);
        path.extend(square(2.0, 2.0, 2.0));
        let polys = flatten(&path, &Affine::IDENTITY);
        let mut inner = 0;
        rasterize(
            &polys,
            FillRule::EvenOdd,
            (1, 1),
            (0, 0, 8, 8),
            |x, y, _| {
                if (2..4).contains(&x) && (2..4).contains(&y) {
                    inner += 1;
                }
            },
        );
        assert_eq!(inner, 0);
    }
}
