// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! Textures for the plain drawing, generated at start-up: the body's crinkle
//! paint, the leather on the thumb rest, and both faces of the monitor.
//! Paint and leather tile and are grey, so a vertex colour sets their tone.

use std::sync::LazyLock;

use eframe::egui::{
    Color32, ColorImage, Context, Pos2, Rect, TextureFilter, TextureHandle, TextureId,
    TextureOptions, TextureWrapMode, vec2,
};

use super::geom;

/// Millimetres of body one paint tile covers.
pub const PAINT_MM: f32 = 32.0;
const PAINT_PX: usize = 512;
pub const LEATHER_MM: f32 = 16.0;
const LEATHER_PX: usize = 128;

/// Monitor face texels per rear photo pixel.
const FACE_K: f32 = 1.25;

/// The textures on the GPU.
#[derive(Clone)]
pub struct Finish {
    pub paint: TextureHandle,
    pub leather: TextureHandle,
    /// The monitor's display side: frame, bezel and dark glass.
    pub display: TextureHandle,
    /// The monitor's back, painted like the body.
    pub back: TextureHandle,
}

impl std::fmt::Debug for Finish {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Finish")
    }
}

struct Images {
    paint: ColorImage,
    leather: ColorImage,
    display: ColorImage,
    back: ColorImage,
}

/// Generated once per process; every context uploads its own copy.
static IMAGES: LazyLock<Images> = LazyLock::new(|| {
    let paint = paint();
    let (display, back) = monitor(&paint);
    Images {
        leather: leather(),
        paint,
        display,
        back,
    }
});

impl Finish {
    pub fn load(ctx: &Context) -> Self {
        let tiled = TextureOptions {
            magnification: TextureFilter::Linear,
            minification: TextureFilter::Linear,
            wrap_mode: TextureWrapMode::Repeat,
            mipmap_mode: Some(TextureFilter::Linear),
        };
        let single = TextureOptions {
            wrap_mode: TextureWrapMode::ClampToEdge,
            ..tiled
        };
        let i = &*IMAGES;
        Self {
            paint: ctx.load_texture("novem-paint", i.paint.clone(), tiled),
            leather: ctx.load_texture("novem-leather", i.leather.clone(), tiled),
            display: ctx.load_texture("novem-plain-display", i.display.clone(), single),
            back: ctx.load_texture("novem-plain-back", i.back.clone(), single),
        }
    }

    /// Texture and millimetres per repeat for a surface.
    pub fn grain(&self, leather: bool) -> (TextureId, f32) {
        if leather {
            (self.leather.id(), LEATHER_MM)
        } else {
            (self.paint.id(), PAINT_MM)
        }
    }
}

fn hash(x: i32, y: i32, seed: u32) -> u32 {
    let mut h = (x as u32).wrapping_mul(0x8da6_b343)
        ^ (y as u32).wrapping_mul(0xd816_3841)
        ^ seed.wrapping_mul(0xcb1a_b31f);
    h ^= h >> 15;
    h = h.wrapping_mul(0x2c1b_3c6d);
    h ^= h >> 12;
    h = h.wrapping_mul(0x297a_2d39);
    h ^ (h >> 15)
}

fn unit(x: i32, y: i32, seed: u32) -> f32 {
    (hash(x, y, seed) >> 8) as f32 / (1 << 24) as f32
}

fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Value noise on a lattice that wraps every `period` cells.
fn value(x: f32, y: f32, period: i32, seed: u32) -> f32 {
    let (x0, y0) = (x.floor(), y.floor());
    let ease = |t: f32| t * t * t * (t * (t * 6.0 - 15.0) + 10.0);
    let (u, v) = (ease(x - x0), ease(y - y0));
    let (ix, iy) = (x0 as i32, y0 as i32);
    let at = |dx: i32, dy: i32| {
        unit(
            (ix + dx).rem_euclid(period),
            (iy + dy).rem_euclid(period),
            seed,
        )
    };
    let top = at(0, 0) + (at(1, 0) - at(0, 0)) * u;
    let bottom = at(0, 1) + (at(1, 1) - at(0, 1)) * u;
    top + (bottom - top) * v
}

/// Octaves of [`value`] at `cells` per tile, so the sum tiles too.
fn fbm(u: f32, v: f32, cells: i32, octaves: u32, seed: u32) -> f32 {
    let (mut sum, mut amp, mut norm) = (0.0, 1.0, 0.0);
    for o in 0..octaves {
        let k = cells << o;
        sum += amp * value(u * k as f32, v * k as f32, k, seed + o);
        norm += amp;
        amp *= 0.5;
    }
    sum / norm
}

fn gray(size: usize, f: impl Fn(f32, f32, i32, i32) -> f32) -> ColorImage {
    let pixels = (0..size * size).map(|k| {
        let (i, j) = ((k % size) as i32, (k / size) as i32);
        let u = (i as f32 + 0.5) / size as f32;
        let v = (j as f32 + 0.5) / size as f32;
        (f(u, v, i, j).clamp(0.0, 1.0) * 255.0).round() as u8
    });
    ColorImage::from_gray_iter([size, size], pixels)
}

/// Crinkle paint: fine pits, each lit on its far wall from the upper left
/// like the photos.
fn paint() -> ColorImage {
    const N: i32 = PAINT_PX as i32;
    let pits: Vec<f32> = (0..N * N)
        .map(|k| {
            let u = ((k % N) as f32 + 0.5) / N as f32;
            let v = ((k / N) as f32 + 0.5) / N as f32;
            let wx = fbm(u, v, 8, 2, 11) - 0.5;
            let wy = fbm(u, v, 8, 2, 23) - 0.5;
            smoothstep(0.46, 0.34, fbm(u + 0.03 * wx, v + 0.03 * wy, 256, 2, 37))
        })
        .collect();
    let pit = |i: i32, j: i32| pits[(j.rem_euclid(N) * N + i.rem_euclid(N)) as usize];
    gray(PAINT_PX, |u, v, i, j| {
        let slope = pit(i - 1, j - 1) - pit(i + 1, j + 1);
        let cloud = fbm(u, v, 4, 2, 71);
        let grain = unit(i, j, 91) - 0.5;
        0.62 + 0.10 * (cloud - 0.5) - 0.30 * pit(i, j) + 0.40 * slope + 0.07 * grain
    })
}

/// Leather: cells a little wider than tall, with creases between them.
fn leather() -> ColorImage {
    const CELLS: i32 = 28;
    const STRETCH: f32 = 1.8;
    gray(LEATHER_PX, |u, v, i, j| {
        let (x, y) = (u * CELLS as f32, v * CELLS as f32);
        let (cx, cy) = (x.floor() as i32, y.floor() as i32);
        let (mut f1, mut f2) = (f32::MAX, f32::MAX);
        let mut tone = 0.0;
        for dy in -1..=1 {
            for dx in -1..=1 {
                let (gx, gy) = (cx + dx, cy + dy);
                let (wx, wy) = (gx.rem_euclid(CELLS), gy.rem_euclid(CELLS));
                let px = gx as f32 + unit(wx, wy, 5);
                let py = gy as f32 + unit(wx, wy, 6);
                let d = ((px - x) / STRETCH).hypot(py - y);
                if d < f1 {
                    f2 = f1;
                    f1 = d;
                    tone = unit(wx, wy, 7);
                } else if d < f2 {
                    f2 = d;
                }
            }
        }
        let crease = smoothstep(0.0, 0.18, f2 - f1);
        let dome = 1.0 - smoothstep(0.0, 0.7, f1);
        let grain = unit(i, j, 8) - 0.5;
        0.30 + 0.45 * crease + 0.14 * dome + 0.08 * tone + 0.06 * grain
    })
}

/// Signed distance from `p` to a rounded rectangle, negative inside.
fn rounded(p: Pos2, r: Rect, radius: f32) -> f32 {
    let q = (p - r.center()).abs() - (r.size() / 2.0 - vec2(radius, radius));
    q.max(vec2(0.0, 0.0)).length() + q.x.max(q.y).min(0.0) - radius
}

/// Coverage of a pixel `d` from an edge, for smooth outlines.
fn cover(d: f32) -> f32 {
    (0.5 - d).clamp(0.0, 1.0)
}

fn mix(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    std::array::from_fn(|i| a[i] + (b[i] - a[i]) * t)
}

fn rgb(c: Color32) -> [f32; 3] {
    [c.r(), c.g(), c.b()].map(f32::from)
}

/// Both faces of the monitor in the closed pose, in rear photo pixels
/// times [`FACE_K`]: a painted frame round a black bezel and the glass,
/// and the painted back. Corners are cut out round.
fn monitor(paint: &ColorImage) -> (ColorImage, ColorImage) {
    let panel = geom::panel_px();
    let g = &geom::MONITOR;
    let glass = Rect::from_two_pos(
        geom::REAR.px(g.lcd_x.0, g.lcd_y.1),
        geom::REAR.px(g.lcd_x.1, g.lcd_y.0),
    );
    let k = geom::REAR.k;
    let radius = geom::PANEL_RADIUS * k;
    let (w, h) = (
        (panel.width() * FACE_K).round() as usize,
        (panel.height() * FACE_K).round() as usize,
    );
    let [pw, ph] = paint.resolution();
    let texel = |p: Pos2| {
        // Paint keeps the body's scale: PAINT_MM per tile.
        let t = (p.to_vec2() / k) / PAINT_MM * pw as f32;
        let (x, y) = (t.x as i64, t.y as i64);
        let c = paint.pixels()
            [(y.rem_euclid(ph as i64) as usize) * pw + x.rem_euclid(pw as i64) as usize];
        f32::from(c.r()) / 255.0
    };
    let body = rgb(Color32::from_rgb(0x44, 0x45, 0x48));
    let face = |bezel: bool| {
        let pixels = (0..w * h)
            .map(|n| {
                let p = panel.min + vec2((n % w) as f32 + 0.5, (n / w) as f32 + 0.5) / FACE_K;
                let edge = rounded(p, panel, radius);
                let alpha = cover(edge * FACE_K);
                // The rim catches the light just inside the edge.
                let rim = 1.0 + 0.35 * (1.0 - (-edge / 3.0).clamp(0.0, 1.0));
                let mut c = body.map(|v| v * texel(p) * 0.92 * rim);
                if bezel {
                    let d = rounded(p, geom::BEZEL_PX, geom::BEZEL_RADIUS);
                    let black = rgb(Color32::from_rgb(0x07, 0x07, 0x08));
                    c = mix(c, black, cover(d * FACE_K));
                    let d = rounded(p, glass, 1.0);
                    let t = ((p.x - glass.min.x) / glass.width()) * 0.7
                        + ((glass.max.y - p.y) / glass.height()) * 0.3;
                    let dark = mix(
                        rgb(Color32::from_rgb(0x15, 0x1a, 0x24)),
                        rgb(Color32::from_rgb(0x22, 0x29, 0x36)),
                        t,
                    );
                    c = mix(c, dark, cover(d * FACE_K));
                }
                let [r, g, b] = c.map(|v| v.round().clamp(0.0, 255.0) as u8);
                Color32::from_rgba_unmultiplied(r, g, b, (alpha * 255.0).round() as u8)
            })
            .collect();
        ColorImage::new([w, h], pixels)
    };
    (face(true), face(false))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Opposite edges of a tile continue each other: the mean step across
    /// the seam is no bigger than between neighbours inside.
    fn tiles(image: &ColorImage) -> bool {
        let [w, h] = image.resolution();
        let at = |x: usize, y: usize| f32::from(image.pixels()[y * w + x].r());
        let step = |pairs: &mut dyn Iterator<Item = (f32, f32)>| {
            let (sum, n) = pairs.fold((0.0, 0.0), |(s, n), (a, b)| (s + (a - b).abs(), n + 1.0));
            sum / n
        };
        let seam = step(&mut (0..h).map(|y| (at(w - 1, y), at(0, y))))
            + step(&mut (0..w).map(|x| (at(x, h - 1), at(x, 0))));
        let inside = step(&mut (0..h).map(|y| (at(w / 2 - 1, y), at(w / 2, y))))
            + step(&mut (0..w).map(|x| (at(x, h / 2 - 1), at(x, h / 2))));
        seam < inside * 1.3
    }

    #[test]
    fn both_textures_tile() {
        assert!(tiles(&IMAGES.paint));
        assert!(tiles(&IMAGES.leather));
    }

    #[test]
    fn paint_is_mostly_mid_grey() {
        let pixels = IMAGES.paint.pixels();
        let mean = pixels.iter().map(|p| f32::from(p.r())).sum::<f32>() / pixels.len() as f32;
        assert!((120.0..190.0).contains(&mean), "{mean}");
    }

    #[test]
    fn the_monitor_face_has_round_corners_and_dark_glass() {
        let d = &IMAGES.display;
        let [w, h] = d.resolution();
        let at = |x: usize, y: usize| d.pixels()[y * w + x];
        assert_eq!(at(0, 0).a(), 0);
        assert_eq!(at(w - 1, h - 1).a(), 0);
        assert_eq!(at(w / 2, 2).a(), 255);
        let glass = at(w / 2, h / 2);
        assert!(glass.b() > glass.r() && glass.r() < 0x30, "{glass:?}");
        assert_eq!(IMAGES.back.resolution(), [w, h]);
    }
}
