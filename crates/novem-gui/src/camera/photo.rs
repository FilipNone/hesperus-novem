// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! Pixel work on the body photos: cutting the camera out of its white
//! background, cloning texture over details, and resampling one photo into
//! another.

use std::collections::VecDeque;
use std::path::Path;

use eframe::egui::{ColorImage, Pos2, Rect, Vec2, pos2};

/// Straight-alpha RGBA image.
#[derive(Clone)]
pub struct Photo {
    pub width: usize,
    pub height: usize,
    pixels: Vec<[u8; 4]>,
}

impl std::fmt::Debug for Photo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Photo({}x{})", self.width, self.height)
    }
}

/// Minimum channel value that counts as studio background.
const WHITE: u8 = 246;
/// Width in pixels of the soft edge around the cut-out.
const BAND: u16 = 2;

impl Photo {
    pub fn load(path: &Path) -> Result<Self, String> {
        let image = image::open(path)
            .map_err(|e| format!("{}: {e}", path.display()))?
            .into_rgba8();
        let (width, height) = (image.width() as usize, image.height() as usize);
        let pixels = image.pixels().map(|p| p.0).collect();
        Ok(Self {
            width,
            height,
            pixels,
        })
    }

    #[cfg(test)]
    pub fn filled(width: usize, height: usize, rgba: [u8; 4]) -> Self {
        Self {
            width,
            height,
            pixels: vec![rgba; width * height],
        }
    }

    pub fn size(&self) -> [usize; 2] {
        [self.width, self.height]
    }

    pub fn get(&self, x: usize, y: usize) -> [u8; 4] {
        self.pixels[y * self.width + x]
    }

    pub fn set(&mut self, x: usize, y: usize, rgba: [u8; 4]) {
        self.pixels[y * self.width + x] = rgba;
    }

    /// Bilinear sample at a pixel-space position, premultiplied.
    pub fn sample(&self, p: Pos2) -> [f32; 4] {
        let x = p.x - 0.5;
        let y = p.y - 0.5;
        let (x0, y0) = (x.floor(), y.floor());
        let (fx, fy) = (x - x0, y - y0);
        let at = |dx: i64, dy: i64| -> [f32; 4] {
            let xi = (x0 as i64 + dx).clamp(0, self.width as i64 - 1) as usize;
            let yi = (y0 as i64 + dy).clamp(0, self.height as i64 - 1) as usize;
            let [r, g, b, a] = self.get(xi, yi).map(f32::from);
            let k = a / 255.0;
            [r * k, g * k, b * k, a]
        };
        let (a, b, c, d) = (at(0, 0), at(1, 0), at(0, 1), at(1, 1));
        std::array::from_fn(|i| {
            let top = a[i] + (b[i] - a[i]) * fx;
            let bottom = c[i] + (d[i] - c[i]) * fx;
            top + (bottom - top) * fy
        })
    }

    /// Writes a premultiplied sample over the pixel, weighted by `cover`.
    fn blend(&mut self, x: usize, y: usize, src: [f32; 4], cover: f32) {
        let [r, g, b, a] = self.get(x, y).map(f32::from);
        let k = a / 255.0;
        let dst = [r * k, g * k, b * k, a];
        let mix: [f32; 4] = std::array::from_fn(|i| dst[i] + (src[i] - dst[i]) * cover);
        let alpha = mix[3];
        let out = if alpha <= 0.5 {
            [0, 0, 0, 0]
        } else {
            let k = 255.0 / alpha;
            [
                (mix[0] * k).round().clamp(0.0, 255.0) as u8,
                (mix[1] * k).round().clamp(0.0, 255.0) as u8,
                (mix[2] * k).round().clamp(0.0, 255.0) as u8,
                alpha.round().clamp(0.0, 255.0) as u8,
            ]
        };
        self.set(x, y, out);
    }

    /// Makes the white studio background transparent. The background is
    /// what near-white flood-fills from the border, plus enclosed white
    /// areas reached from `holes`. Edge pixels get partial alpha from how
    /// far they are from white toward the nearest solid colour.
    pub fn cut_out(&mut self, holes: &[Pos2]) {
        let (w, h) = (self.width, self.height);
        let white = |p: [u8; 4]| p[0].min(p[1]).min(p[2]) >= WHITE;
        let mut bg = vec![false; w * h];
        let mut queue = VecDeque::new();
        let seed = |x: usize, y: usize, bg: &mut Vec<bool>, q: &mut VecDeque<usize>| {
            let i = y * w + x;
            if !bg[i] && white(self.pixels[i]) {
                bg[i] = true;
                q.push_back(i);
            }
        };
        for x in 0..w {
            seed(x, 0, &mut bg, &mut queue);
            seed(x, h - 1, &mut bg, &mut queue);
        }
        for y in 0..h {
            seed(0, y, &mut bg, &mut queue);
            seed(w - 1, y, &mut bg, &mut queue);
        }
        for p in holes {
            let (x, y) = (p.x as usize, p.y as usize);
            if x < w && y < h {
                seed(x, y, &mut bg, &mut queue);
            }
        }
        while let Some(i) = queue.pop_front() {
            let (x, y) = (i % w, i / w);
            for (nx, ny) in neighbours4(x, y, w, h) {
                let j = ny * w + nx;
                if !bg[j] && white(self.pixels[j]) {
                    bg[j] = true;
                    queue.push_back(j);
                }
            }
        }

        // Distance from the other side, up to BAND, and the colour of the
        // nearest pixel that is solidly camera.
        let far = BAND + 1;
        let mut dist = vec![far; w * h];
        for i in 0..w * h {
            let (x, y) = (i % w, i / w);
            if neighbours8(x, y, w, h).any(|(nx, ny)| bg[ny * w + nx] != bg[i]) {
                dist[i] = 1;
                queue.push_back(i);
            }
        }
        while let Some(i) = queue.pop_front() {
            let (x, y) = (i % w, i / w);
            let d = dist[i];
            if d >= BAND {
                continue;
            }
            for (nx, ny) in neighbours8(x, y, w, h) {
                let j = ny * w + nx;
                if bg[j] == bg[i] && dist[j] > d + 1 {
                    dist[j] = d + 1;
                    queue.push_back(j);
                }
            }
        }
        let mut solid: Vec<Option<[u8; 4]>> = (0..w * h)
            .map(|i| (!bg[i] && dist[i] == far).then_some(self.pixels[i]))
            .collect();
        for i in 0..w * h {
            if solid[i].is_some() {
                let (x, y) = (i % w, i / w);
                if neighbours8(x, y, w, h).any(|(nx, ny)| solid[ny * w + nx].is_none()) {
                    queue.push_back(i);
                }
            }
        }
        while let Some(i) = queue.pop_front() {
            let (x, y) = (i % w, i / w);
            let colour = solid[i];
            for (nx, ny) in neighbours8(x, y, w, h) {
                let j = ny * w + nx;
                if solid[j].is_none() && (dist[j] <= BAND) {
                    solid[j] = colour;
                    queue.push_back(j);
                }
            }
        }

        for i in 0..w * h {
            let edge = dist[i] <= BAND && !(bg[i] && dist[i] > 1);
            if bg[i] && !edge {
                self.pixels[i] = [0, 0, 0, 0];
                continue;
            }
            if !edge {
                continue;
            }
            let p = self.pixels[i];
            let fg = solid[i].unwrap_or([28, 28, 30, 255]);
            let l = luma(p);
            let lf = luma(fg).min(240.0);
            let alpha = ((255.0 - l) / (255.0 - lf)).clamp(0.0, 1.0);
            self.pixels[i] = if alpha < 0.03 {
                [0, 0, 0, 0]
            } else {
                [fg[0], fg[1], fg[2], (alpha * 255.0).round() as u8]
            };
        }
    }

    /// Covers `dst` (pixel rect) with the pixels found at `offset` from each
    /// point, fading in over `feather` pixels at the rect's edge.
    pub fn clone_patch(&mut self, dst: Rect, offset: Vec2, feather: f32) {
        let source = self.clone();
        self.paste(&source, dst, feather, |p| p + offset);
    }

    /// Resamples `source` into the pixels of this image inside `dst`, where
    /// `map` turns a position here into a position in `source`.
    pub fn paste(&mut self, source: &Photo, dst: Rect, feather: f32, map: impl Fn(Pos2) -> Pos2) {
        let x0 = dst.min.x.floor().max(0.0) as usize;
        let y0 = dst.min.y.floor().max(0.0) as usize;
        let x1 = (dst.max.x.ceil() as usize).min(self.width);
        let y1 = (dst.max.y.ceil() as usize).min(self.height);
        for y in y0..y1 {
            for x in x0..x1 {
                let c = pos2(x as f32 + 0.5, y as f32 + 0.5);
                let inset = (c.x - dst.min.x)
                    .min(dst.max.x - c.x)
                    .min(c.y - dst.min.y)
                    .min(dst.max.y - c.y);
                let cover = if feather > 0.0 {
                    (inset / feather).clamp(0.0, 1.0)
                } else {
                    f32::from(u8::from(inset >= 0.0))
                };
                if cover > 0.0 {
                    let s = source.sample(map(c));
                    self.blend(x, y, s, cover);
                }
            }
        }
    }

    /// Clears every pixel inside the rect.
    pub fn erase(&mut self, dst: Rect) {
        let x0 = dst.min.x.round().max(0.0) as usize;
        let y0 = dst.min.y.round().max(0.0) as usize;
        let x1 = (dst.max.x.round() as usize).min(self.width);
        let y1 = (dst.max.y.round() as usize).min(self.height);
        for y in y0..y1 {
            for x in x0..x1 {
                self.set(x, y, [0, 0, 0, 0]);
            }
        }
    }

    /// Copy of the pixels inside a rect, resampled to whole pixels.
    pub fn crop(&self, rect: Rect) -> Photo {
        let width = rect.width().round().max(1.0) as usize;
        let height = rect.height().round().max(1.0) as usize;
        let sx = rect.width() / width as f32;
        let sy = rect.height() / height as f32;
        let mut out = Photo {
            width,
            height,
            pixels: vec![[0, 0, 0, 0]; width * height],
        };
        for y in 0..height {
            for x in 0..width {
                let p = rect.min + Vec2::new((x as f32 + 0.5) * sx, (y as f32 + 0.5) * sy);
                out.blend(x, y, self.sample(p), 1.0);
            }
        }
        out
    }

    /// A `width` x `height` image tiled from `src` with mirrored repeats, so
    /// a small patch of surface covers a larger area without visible seams.
    pub fn mirror_tile(&self, src: Rect, width: usize, height: usize) -> Photo {
        let mut out = Photo {
            width,
            height,
            pixels: vec![[0, 0, 0, 0]; width * height],
        };
        let (w, h) = (src.width(), src.height());
        let fold = |v: f32, span: f32| {
            let t = v.rem_euclid(2.0 * span);
            if t < span { t } else { 2.0 * span - t }
        };
        for y in 0..height {
            for x in 0..width {
                let sx = src.min.x + fold(x as f32 + 0.5, w);
                let sy = src.min.y + fold(y as f32 + 0.5, h);
                out.blend(x, y, self.sample(pos2(sx, sy)), 1.0);
            }
        }
        out
    }

    /// Multiplies alpha by a coverage function of the pixel centre.
    pub fn mask(&mut self, cover: impl Fn(Pos2) -> f32) {
        for y in 0..self.height {
            for x in 0..self.width {
                let k = cover(pos2(x as f32 + 0.5, y as f32 + 0.5)).clamp(0.0, 1.0);
                let i = y * self.width + x;
                self.pixels[i][3] = (f32::from(self.pixels[i][3]) * k).round() as u8;
            }
        }
    }

    pub fn to_image(&self) -> ColorImage {
        let bytes: Vec<u8> = self.pixels.iter().flatten().copied().collect();
        ColorImage::from_rgba_unmultiplied([self.width, self.height], &bytes)
    }
}

fn luma(p: [u8; 4]) -> f32 {
    0.299 * f32::from(p[0]) + 0.587 * f32::from(p[1]) + 0.114 * f32::from(p[2])
}

fn neighbours4(x: usize, y: usize, w: usize, h: usize) -> impl Iterator<Item = (usize, usize)> {
    [(0, -1), (-1, 0), (1, 0), (0, 1)]
        .into_iter()
        .filter_map(move |(dx, dy)| step(x, y, dx, dy, w, h))
}

fn neighbours8(x: usize, y: usize, w: usize, h: usize) -> impl Iterator<Item = (usize, usize)> {
    [
        (-1, -1),
        (0, -1),
        (1, -1),
        (-1, 0),
        (1, 0),
        (-1, 1),
        (0, 1),
        (1, 1),
    ]
    .into_iter()
    .filter_map(move |(dx, dy)| step(x, y, dx, dy, w, h))
}

fn step(x: usize, y: usize, dx: i64, dy: i64, w: usize, h: usize) -> Option<(usize, usize)> {
    let nx = x as i64 + dx;
    let ny = y as i64 + dy;
    (nx >= 0 && ny >= 0 && (nx as usize) < w && (ny as usize) < h)
        .then_some((nx as usize, ny as usize))
}

/// Coverage of a rounded rectangle, antialiased over one pixel.
pub fn rounded(rect: Rect, radius: f32) -> impl Fn(Pos2) -> f32 {
    move |p| {
        let inner = rect.shrink(radius);
        let d = (p - inner.clamp(p)).length() - radius;
        (0.5 - d).clamp(0.0, 1.0)
    }
}

/// Coverage of a polygon by the even-odd rule, with a soft edge.
pub fn polygon(points: &'static [Pos2]) -> impl Fn(Pos2) -> f32 {
    move |p| {
        let mut inside = false;
        let mut nearest = f32::MAX;
        for (i, a) in points.iter().enumerate() {
            let b = points[(i + 1) % points.len()];
            if (a.y > p.y) != (b.y > p.y) && p.x < a.x + (p.y - a.y) / (b.y - a.y) * (b.x - a.x) {
                inside = !inside;
            }
            let ab = b - *a;
            let t = ((p - *a).dot(ab) / ab.length_sq().max(1e-6)).clamp(0.0, 1.0);
            nearest = nearest.min((*a + ab * t).distance(p));
        }
        let d = if inside { -nearest } else { nearest };
        (0.5 - d).clamp(0.0, 1.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::vec2;

    fn camera_on_white() -> Photo {
        let mut p = Photo::filled(20, 20, [255, 255, 255, 255]);
        for y in 5..15 {
            for x in 5..15 {
                p.set(x, y, [30, 30, 30, 255]);
            }
        }
        // A white label inside the body and a soft edge pixel.
        p.set(9, 9, [250, 250, 250, 255]);
        p.set(4, 10, [142, 142, 142, 255]);
        p
    }

    #[test]
    fn cut_out_clears_background_and_keeps_enclosed_white() {
        let mut p = camera_on_white();
        p.cut_out(&[]);
        assert_eq!(p.get(0, 0)[3], 0);
        assert_eq!(p.get(10, 10), [30, 30, 30, 255]);
        assert_eq!(p.get(9, 9), [250, 250, 250, 255], "label stays");
        let edge = p.get(4, 10);
        assert_eq!(&edge[..3], &[30, 30, 30]);
        assert!((120..=135).contains(&edge[3]), "{edge:?}");
    }

    #[test]
    fn holes_clear_enclosed_background() {
        let mut p = camera_on_white();
        p.cut_out(&[pos2(9.5, 9.5)]);
        assert_eq!(p.get(9, 9)[3], 0);
    }

    #[test]
    fn clone_patch_copies_from_the_offset() {
        let mut p = Photo::filled(10, 4, [0, 0, 0, 255]);
        for y in 0..4 {
            p.set(8, y, [200, 100, 50, 255]);
        }
        p.clone_patch(
            Rect::from_min_max(pos2(2.0, 0.0), pos2(3.0, 4.0)),
            vec2(6.0, 0.0),
            0.0,
        );
        assert_eq!(p.get(2, 1), [200, 100, 50, 255]);
        assert_eq!(p.get(3, 1), [0, 0, 0, 255]);
    }

    #[test]
    fn mirror_tile_folds_back_at_the_edges() {
        let mut p = Photo::filled(4, 1, [0, 0, 0, 255]);
        p.set(3, 0, [200, 0, 0, 255]);
        let t = p.mirror_tile(Rect::from_min_max(pos2(0.0, 0.0), pos2(4.0, 1.0)), 9, 1);
        assert_eq!(t.get(3, 0), [200, 0, 0, 255]);
        assert_eq!(t.get(4, 0), [200, 0, 0, 255], "mirrored");
        assert_eq!(t.get(5, 0), [0, 0, 0, 255]);
    }

    #[test]
    fn crop_and_rounded_mask() {
        let p = Photo::filled(10, 10, [90, 90, 90, 255]);
        let c = p.crop(Rect::from_min_max(pos2(2.0, 2.0), pos2(8.0, 6.0)));
        assert_eq!(c.size(), [6, 4]);
        assert_eq!(c.get(5, 3), [90, 90, 90, 255]);
        let mut c = p.crop(Rect::from_min_max(pos2(0.0, 0.0), pos2(10.0, 10.0)));
        c.mask(rounded(
            Rect::from_min_max(pos2(0.0, 0.0), pos2(10.0, 10.0)),
            3.0,
        ));
        assert_eq!(c.get(0, 0)[3], 0, "corner cut");
        assert_eq!(c.get(5, 5), [90, 90, 90, 255]);
    }
}
