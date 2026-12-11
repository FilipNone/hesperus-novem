// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! CPU renderer for egui output, so tests can compare frames with images.
//! Blends premultiplied colour in gamma space like egui-wgpu does.

use std::collections::HashMap;

use eframe::egui::{
    ClippedPrimitive, Color32, Pos2, TextureFilter, TextureId, TextureWrapMode, TexturesDelta,
    epaint::{ImageData, Primitive, Vertex},
};

#[derive(Debug)]
struct Texture {
    size: [usize; 2],
    pixels: Vec<Color32>,
    nearest: bool,
    repeat: bool,
}

impl Texture {
    fn sample(&self, uv: Pos2) -> [f32; 4] {
        let [w, h] = self.size;
        let x = uv.x * w as f32 - 0.5;
        let y = uv.y * h as f32 - 0.5;
        let at = |x: i64, y: i64| -> [f32; 4] {
            let (x, y) = if self.repeat {
                (
                    x.rem_euclid(w as i64) as usize,
                    y.rem_euclid(h as i64) as usize,
                )
            } else {
                (
                    x.clamp(0, w as i64 - 1) as usize,
                    y.clamp(0, h as i64 - 1) as usize,
                )
            };
            let c = self.pixels[y * w + x];
            [c.r(), c.g(), c.b(), c.a()].map(|v| f32::from(v) / 255.0)
        };
        if self.nearest {
            return at(x.round() as i64, y.round() as i64);
        }
        let (x0, y0) = (x.floor(), y.floor());
        let (fx, fy) = (x - x0, y - y0);
        let (x0, y0) = (x0 as i64, y0 as i64);
        let (a, b, c, d) = (
            at(x0, y0),
            at(x0 + 1, y0),
            at(x0, y0 + 1),
            at(x0 + 1, y0 + 1),
        );
        std::array::from_fn(|i| {
            let top = a[i] + (b[i] - a[i]) * fx;
            let bottom = c[i] + (d[i] - c[i]) * fx;
            top + (bottom - top) * fy
        })
    }
}

/// An RGBA canvas in premultiplied gamma space.
#[derive(Debug)]
pub struct Canvas {
    pub width: usize,
    pub height: usize,
    pixels: Vec<[f32; 4]>,
    textures: HashMap<TextureId, Texture>,
}

impl Canvas {
    pub fn new(width: usize, height: usize, background: Color32) -> Self {
        let bg = [
            background.r(),
            background.g(),
            background.b(),
            background.a(),
        ]
        .map(|v| f32::from(v) / 255.0);
        Self {
            width,
            height,
            pixels: vec![bg; width * height],
            textures: HashMap::new(),
        }
    }

    /// New pixel size, keeping the textures.
    pub fn resize(&mut self, width: usize, height: usize) {
        self.width = width;
        self.height = height;
        self.pixels = vec![[0.0; 4]; width * height];
    }

    pub fn clear(&mut self, background: Color32) {
        let bg = [
            background.r(),
            background.g(),
            background.b(),
            background.a(),
        ]
        .map(|v| f32::from(v) / 255.0);
        self.pixels.fill(bg);
    }

    pub fn update(&mut self, delta: &TexturesDelta) {
        for (id, deltas) in &delta.set {
            for d in deltas {
                let ImageData::Color(image) = &d.image;
                let nearest = d.options.magnification == TextureFilter::Nearest;
                let repeat = d.options.wrap_mode == TextureWrapMode::Repeat;
                match d.pos {
                    None => {
                        self.textures.insert(
                            *id,
                            Texture {
                                size: image.resolution(),
                                pixels: image.pixels().to_vec(),
                                nearest,
                                repeat,
                            },
                        );
                    }
                    Some([x0, y0]) => {
                        let Some(t) = self.textures.get_mut(id) else {
                            continue;
                        };
                        let [w, h] = image.resolution();
                        for y in 0..h {
                            for x in 0..w {
                                let (tx, ty) = (x0 + x, y0 + y);
                                if tx < t.size[0] && ty < t.size[1] {
                                    t.pixels[ty * t.size[0] + tx] = image.pixels()[y * w + x];
                                }
                            }
                        }
                    }
                }
            }
        }
        for id in &delta.free {
            self.textures.remove(id);
        }
    }

    pub fn paint(&mut self, primitives: &[ClippedPrimitive], pixels_per_point: f32) {
        for p in primitives {
            let Primitive::Mesh(mesh) = &p.primitive else {
                continue;
            };
            let clip = p.clip_rect * pixels_per_point;
            for tri in mesh.indices.as_chunks::<3>().0 {
                let v = tri.map(|i| mesh.vertices[i as usize]);
                self.triangle(&v, mesh.texture_id, clip, pixels_per_point);
            }
        }
    }

    fn triangle(
        &mut self,
        v: &[Vertex; 3],
        texture: TextureId,
        clip: eframe::egui::Rect,
        ppp: f32,
    ) {
        let p = v.map(|v| v.pos * ppp);
        let area = edge(p[0], p[1], p[2]);
        if area.abs() < 1e-9 {
            return;
        }
        let min_x = p
            .iter()
            .map(|p| p.x)
            .fold(f32::MAX, f32::min)
            .max(clip.min.x);
        let max_x = p
            .iter()
            .map(|p| p.x)
            .fold(f32::MIN, f32::max)
            .min(clip.max.x);
        let min_y = p
            .iter()
            .map(|p| p.y)
            .fold(f32::MAX, f32::min)
            .max(clip.min.y);
        let max_y = p
            .iter()
            .map(|p| p.y)
            .fold(f32::MIN, f32::max)
            .min(clip.max.y);
        if min_x >= max_x || min_y >= max_y {
            return;
        }
        let x0 = (min_x.floor().max(0.0)) as usize;
        let y0 = (min_y.floor().max(0.0)) as usize;
        let x1 = (max_x.ceil() as usize).min(self.width);
        let y1 = (max_y.ceil() as usize).min(self.height);
        let tex = self.textures.get(&texture);
        for y in y0..y1 {
            for x in x0..x1 {
                let c = Pos2::new(x as f32 + 0.5, y as f32 + 0.5);
                if !clip.contains(c) {
                    continue;
                }
                let w0 = edge(p[1], p[2], c) / area;
                let w1 = edge(p[2], p[0], c) / area;
                let w2 = edge(p[0], p[1], c) / area;
                if w0 < -1e-6 || w1 < -1e-6 || w2 < -1e-6 {
                    continue;
                }
                let uv = Pos2::new(
                    v[0].uv.x * w0 + v[1].uv.x * w1 + v[2].uv.x * w2,
                    v[0].uv.y * w0 + v[1].uv.y * w1 + v[2].uv.y * w2,
                );
                let col: [f32; 4] = std::array::from_fn(|i| {
                    let ch = |c: Color32| f32::from(c.to_array()[i]) / 255.0;
                    ch(v[0].color) * w0 + ch(v[1].color) * w1 + ch(v[2].color) * w2
                });
                let t = tex.map_or([1.0; 4], |t| t.sample(uv));
                let src: [f32; 4] = std::array::from_fn(|i| col[i] * t[i]);
                let dst = &mut self.pixels[y * self.width + x];
                for i in 0..4 {
                    dst[i] = src[i] + dst[i] * (1.0 - src[3]);
                }
            }
        }
    }

    /// Straight-alpha RGBA bytes.
    pub fn rgba(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.pixels.len() * 4);
        for p in &self.pixels {
            let a = p[3];
            for c in &p[..3] {
                let v = if a > 0.0 { c / a } else { 0.0 };
                out.push((v.clamp(0.0, 1.0) * 255.0).round() as u8);
            }
            out.push((a.clamp(0.0, 1.0) * 255.0).round() as u8);
        }
        out
    }
}

fn edge(a: Pos2, b: Pos2, c: Pos2) -> f32 {
    (b.x - a.x) * (c.y - a.y) - (b.y - a.y) * (c.x - a.x)
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{Mesh, Rect, pos2, vec2};

    #[test]
    fn fills_a_mesh_and_blends_over_the_background() {
        let mut canvas = Canvas::new(4, 4, Color32::BLACK);
        let mut mesh = Mesh::default();
        mesh.add_colored_rect(
            Rect::from_min_size(pos2(0.0, 0.0), vec2(2.0, 4.0)),
            Color32::from_white_alpha(128),
        );
        let clip = Rect::from_min_size(Pos2::ZERO, vec2(4.0, 4.0));
        canvas.paint(
            &[ClippedPrimitive {
                clip_rect: clip,
                primitive: Primitive::Mesh(mesh),
            }],
            1.0,
        );
        let rgba = canvas.rgba();
        assert_eq!(&rgba[0..4], &[128, 128, 128, 255]);
        assert_eq!(&rgba[8..12], &[0, 0, 0, 255]);
    }
}
