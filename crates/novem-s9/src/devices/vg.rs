// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! The GC355's OpenVG pixel pipe: what a DATA command draws with the
//! states loaded before it.
//!
//! The state layout comes from the application's own VG HAL
//! (gcoVGHARDWARE, 0x11CE88510 to 0x11CE92A90) and the enums in Vivante's
//! MIT/GPL galcore headers; see docs/hardware.md. Raster space has y up,
//! with pixel (x, y) the unit square above and right of (x, y). The pipe
//! works on premultiplied colour in 0..1.

use super::gpu::{GpuMemory, VgPipe};
use super::raster::{self, Affine, FillRule, Segment};

const CONTROL: usize = 0xA00;
const SOLID: usize = 0xA02;
const TARGET: usize = 0xA10;
const TARGET_ADDRESS: usize = 0xA11;
const TARGET_STRIDE: usize = 0xA12;
const TARGET_SIZE: usize = 0xA13;
const SCISSOR_ADDRESS: usize = 0xA16;
const SCISSOR_STRIDE: usize = 0xA17;
const IMAGE_MATRIX: [usize; 3] = [0xA18, 0xA1C, 0xA20];
const UNIT_CONFIG: usize = 0xA24;
const UNIT_FILL: usize = 0xA26;
const UNIT_ADDRESS: usize = 0xA28;
const UNIT_STRIDE: usize = 0xA2A;
const UNIT_ORIGIN: usize = 0xA2C;
const UNIT_SIZE: usize = 0xA2E;
const RASTER: usize = 0xA34;
const PATH_SCALE: usize = 0xA3B;
const PATH_BIAS: usize = 0xA3C;
const USER_TO_SURFACE: usize = 0xA40;

/// Fields of the masked raster control word: (field mask, its write-enable bit).
const RASTER_FIELDS: [(u32, u32); 7] = [
    (0x3, 3),
    (0x10, 7),
    (0x1F000, 11),
    (0x70_0000, 23),
    (0x100_0000, 27),
    (0x1000_0000, 29),
    (0x4000_0000, 31),
];

type Rgba = [f32; 4];

#[derive(Debug, Default)]
pub struct VgRenderer {
    /// 0xA34 with its masked fields merged.
    raster: u32,
    /// Segments of a path split by BREAK across DATA commands.
    path: Vec<Segment>,
    /// Draws done, for diagnostics.
    pub draws: u64,
}

impl VgRenderer {
    pub fn new() -> Self {
        Self::default()
    }
}

impl VgPipe for VgRenderer {
    fn save_state(&self) -> novem_core::StateResult<Vec<u8>> {
        novem_core::save_fields!(self: raster, path, draws)
    }

    fn load_state(&mut self, state: &[u8]) -> novem_core::StateResult<()> {
        novem_core::load_fields!(self, state => raster, path, draws)
    }

    fn state(&mut self, index: usize, value: u32, _: &[u32], _: &mut GpuMemory<'_>) {
        if index == RASTER {
            for (field, enable) in RASTER_FIELDS {
                if value & (1 << enable) == 0 {
                    self.raster = (self.raster & !field) | (value & field);
                }
            }
        }
    }

    fn data(&mut self, data: &[u8], states: &[u32], memory: &mut GpuMemory<'_>) {
        let primitive = states[CONTROL] & 3;
        if primitive == 1 || self.raster & (1 << 24) == 0 {
            self.path.clear();
            if data.len() >= 8 {
                let word =
                    |i: usize| u32::from_le_bytes([data[i], data[i + 1], data[i + 2], data[i + 3]]);
                let (xy, wh) = (word(0), word(4));
                let x = f32::from(xy as i16);
                let y = f32::from((xy >> 16) as i16);
                let w = f32::from(wh as i16);
                let h = f32::from((wh >> 16) as i16);
                let polys = raster::Polygons {
                    contours: vec![vec![(x, y), (x + w, y), (x + w, y + h), (x, y + h)]],
                };
                self.draw(&polys, FillRule::NonZero, (1, 1), states, memory);
            }
            return;
        }
        let kind = (self.raster >> 20) & 7;
        let finished = parse_path(data, states, kind, &mut self.path);
        if !finished {
            return;
        }
        let path = std::mem::take(&mut self.path);
        let transform = Affine {
            a: f(states[USER_TO_SURFACE]),
            c: f(states[USER_TO_SURFACE + 1]),
            e: f(states[USER_TO_SURFACE + 2]),
            b: f(states[USER_TO_SURFACE + 3]),
            d: f(states[USER_TO_SURFACE + 4]),
            f: f(states[USER_TO_SURFACE + 5]),
        };
        let polys = raster::flatten(&path, &transform);
        let rule = if self.raster & 0x10 != 0 {
            FillRule::EvenOdd
        } else {
            FillRule::NonZero
        };
        let samples = match self.raster & 3 {
            0 => (1, 1),
            1 => (2, 2),
            2 => (2, 4),
            _ => (4, 4),
        };
        self.draw(&polys, rule, samples, states, memory);
    }
}

fn f(word: u32) -> f32 {
    f32::from_bits(word)
}

/// Appends the segments in one DATA payload. True once the path ends.
fn parse_path(data: &[u8], states: &[u32], kind: u32, path: &mut Vec<Segment>) -> bool {
    let scale = f(states[PATH_SCALE]);
    let bias = f(states[PATH_BIAS]);
    let size = match kind {
        0 => 1,
        1 => 2,
        _ => 4,
    };
    let mut at = 0usize;
    while at < data.len() {
        let cmd = u32::from(data[at]) & 0x1F;
        at += 1;
        match cmd {
            raster::op::END => return true,
            10 => return false,
            _ => {}
        }
        let n = raster::coordinates(cmd);
        let mut c = [0.0f32; 6];
        if n > 0 {
            at = at.next_multiple_of(size);
            if at + n * size > data.len() {
                return true;
            }
            for (k, slot) in c.iter_mut().enumerate().take(n) {
                let p = at + k * size;
                let raw = match kind {
                    0 => f32::from(data[p] as i8),
                    1 => f32::from(i16::from_le_bytes([data[p], data[p + 1]])),
                    2 => {
                        i32::from_le_bytes([data[p], data[p + 1], data[p + 2], data[p + 3]]) as f32
                    }
                    _ => f32::from_le_bytes([data[p], data[p + 1], data[p + 2], data[p + 3]]),
                };
                *slot = raw * scale + bias;
            }
            at += n * size;
        }
        path.push((cmd, c));
    }
    true
}

/// A sampled image unit (0 = paint, 1 = draw-image source).
struct Unit {
    config: u32,
    fill: u32,
    address: u32,
    stride: u32,
    origin: (i32, i32),
    size: (i32, i32),
}

impl Unit {
    fn read(states: &[u32], unit: usize) -> Unit {
        let origin = states[UNIT_ORIGIN + unit];
        let size = states[UNIT_SIZE + unit];
        Unit {
            config: states[UNIT_CONFIG + unit],
            fill: states[UNIT_FILL + unit],
            address: states[UNIT_ADDRESS + unit],
            stride: states[UNIT_STRIDE + unit],
            origin: ((origin & 0x3FFF) as i32, ((origin >> 16) & 0x3FFF) as i32),
            size: ((size & 0x7FFF) as i32, ((size >> 16) & 0x7FFF) as i32),
        }
    }

    fn bytes_per_pixel(&self) -> u32 {
        match self.config & 0xF {
            0 | 2 => 1,
            1 => 0,
            3..=5 => 2,
            _ => 4,
        }
    }

    /// One texel as premultiplied RGBA, with the tile mode applied.
    fn texel(&self, memory: &mut GpuMemory<'_>, x: i32, y: i32) -> Rgba {
        let (w, h) = (self.size.0.max(1), self.size.1.max(1));
        let wrap = |v: i32, n: i32| -> Option<i32> {
            match (self.config >> 12) & 3 {
                0 => (0..n).contains(&v).then_some(v),
                1 => Some(v.clamp(0, n - 1)),
                2 => Some(v.rem_euclid(n)),
                _ => {
                    let m = v.rem_euclid(2 * n);
                    Some(if m < n { m } else { 2 * n - 1 - m })
                }
            }
        };
        let (Some(x), Some(y)) = (wrap(x, w), wrap(y, h)) else {
            let c = self.fill;
            return premultiply(unpack(c.to_le_bytes(), [2, 1, 0, 3]));
        };
        let (x, y) = (x + self.origin.0, y + self.origin.1);
        let code = self.config & 0xF;
        let swizzle = (self.config >> 4) & 3;
        let row = self.address.wrapping_add(y as u32 * self.stride);
        let raw = if code == 1 {
            let mut b = [0u8; 1];
            memory.read(row.wrapping_add(x as u32 / 2), &mut b);
            let n = if x % 2 == 0 { b[0] & 0xF } else { b[0] >> 4 };
            u32::from(n * 17)
        } else {
            let bpp = self.bytes_per_pixel();
            let mut b = [0u8; 4];
            memory.read(row.wrapping_add(x as u32 * bpp), &mut b[..bpp as usize]);
            u32::from_le_bytes(b)
        };
        let colour = match code {
            0 => {
                let l = raw as u8 as f32 / 255.0;
                [l, l, l, 1.0]
            }
            1 | 2 => [1.0, 1.0, 1.0, raw as u8 as f32 / 255.0],
            3 => channels16(raw, [4, 4, 4, 4], swizzle),
            4 => channels16(raw, [1, 5, 5, 5], swizzle),
            5 => channels16(raw, [0, 5, 6, 5], swizzle),
            _ => {
                let mut c = unpack(raw.to_le_bytes(), order(swizzle));
                if code == 6 {
                    c[3] = 1.0;
                }
                c
            }
        };
        // Bit 8 says the data is already premultiplied.
        if self.config & 0x100 != 0 || matches!(code, 0..=2) {
            colour
        } else {
            premultiply(colour)
        }
    }

    /// Samples at normalised (u, v) with the unit's filter.
    fn sample(&self, memory: &mut GpuMemory<'_>, u: f32, v: f32) -> Rgba {
        let x = u * self.size.0 as f32;
        let y = v * self.size.1 as f32;
        if (self.config >> 16) & 3 == 0 {
            return self.texel(memory, x.floor() as i32, y.floor() as i32);
        }
        let (fx, fy) = (x - 0.5, y - 0.5);
        let (x0, y0) = (fx.floor(), fy.floor());
        let (tx, ty) = (fx - x0, fy - y0);
        let (x0, y0) = (x0 as i32, y0 as i32);
        let c00 = self.texel(memory, x0, y0);
        let c10 = self.texel(memory, x0 + 1, y0);
        let c01 = self.texel(memory, x0, y0 + 1);
        let c11 = self.texel(memory, x0 + 1, y0 + 1);
        let mut out = [0.0; 4];
        for k in 0..4 {
            let top = c00[k] + (c10[k] - c00[k]) * tx;
            let bottom = c01[k] + (c11[k] - c01[k]) * tx;
            out[k] = top + (bottom - top) * ty;
        }
        out
    }
}

/// Byte index of R, G, B and A in a 32-bit pixel for each swizzle.
fn order(swizzle: u32) -> [usize; 4] {
    match swizzle {
        0 => [2, 1, 0, 3],
        1 => [3, 2, 1, 0],
        2 => [0, 1, 2, 3],
        _ => [1, 2, 3, 0],
    }
}

fn unpack(bytes: [u8; 4], order: [usize; 4]) -> Rgba {
    [
        bytes[order[0]] as f32 / 255.0,
        bytes[order[1]] as f32 / 255.0,
        bytes[order[2]] as f32 / 255.0,
        bytes[order[3]] as f32 / 255.0,
    ]
}

/// Unpacks a 16-bit pixel with channel widths A, R, G, B from the top.
fn channels16(raw: u32, widths: [u32; 4], swizzle: u32) -> Rgba {
    let mut shift = 16;
    let mut v = [1.0f32; 4];
    for (k, &w) in widths.iter().enumerate() {
        if w == 0 {
            continue;
        }
        shift -= w;
        v[k] = ((raw >> shift) & ((1 << w) - 1)) as f32 / ((1 << w) - 1) as f32;
    }
    let [a, r, g, b] = v;
    if swizzle & 2 != 0 {
        [b, g, r, a]
    } else {
        [r, g, b, a]
    }
}

fn premultiply(c: Rgba) -> Rgba {
    [c[0] * c[3], c[1] * c[3], c[2] * c[3], c[3]]
}

fn unpremultiply(c: Rgba) -> Rgba {
    if c[3] <= 0.0 {
        return [0.0; 4];
    }
    [c[0] / c[3], c[1] / c[3], c[2] / c[3], c[3]]
}

fn blend(mode: u32, s: Rgba, d: Rgba) -> Rgba {
    let mut out = [0.0f32; 4];
    for k in 0..4 {
        let (cs, cd, as_, ad) = (s[k], d[k], s[3], d[3]);
        out[k] = match mode {
            0 => cs,
            1 => cs + cd * (1.0 - as_),
            2 => cs * (1.0 - ad) + cd,
            3 => cs * ad,
            4 => cd * as_,
            5 => cs * (1.0 - ad) + cd * (1.0 - as_) + cs * cd,
            6 => cs + cd - cs * cd,
            7 => (cs + cd * (1.0 - as_)).min(cd + cs * (1.0 - ad)),
            8 => (cs + cd * (1.0 - as_)).max(cd + cs * (1.0 - ad)),
            9 => (cs + cd).min(1.0),
            10 => (cd - cs).max(0.0),
            _ => cs + cd * (1.0 - as_),
        };
        if k == 3 && (5..=8).contains(&mode) {
            out[3] = as_ + ad * (1.0 - as_);
        }
    }
    out
}

impl VgRenderer {
    fn draw(
        &mut self,
        polys: &raster::Polygons,
        rule: FillRule,
        samples: (usize, usize),
        states: &[u32],
        memory: &mut GpuMemory<'_>,
    ) {
        self.draws += 1;
        let control = states[CONTROL];
        let target = states[TARGET];
        let address = states[TARGET_ADDRESS];
        let stride = states[TARGET_STRIDE];
        let size = states[TARGET_SIZE];
        let (width, height) = ((size & 0x3FFF) as i32, ((size >> 16) & 0x3FFF) as i32);
        if width == 0 || height == 0 {
            return;
        }
        let code = target & 0xF;
        let bpp: u32 = match code {
            0 => 1,
            1 | 4 | 5 => 2,
            _ => 4,
        };
        let swizzle = (target >> 4) & 3;
        let flip = target & (1 << 16) == 0;
        let blend_mode = (control >> 8) & 0xF;
        let image_mode = (control >> 12) & 7;
        let paint_type = (control >> 24) & 3;
        let raw_source = control & (1 << 28) != 0;
        let raw_target = target & (1 << 8) != 0;
        let scissor = control & (1 << 4) != 0;
        let solid = {
            let c = unpack(states[SOLID].to_le_bytes(), [0, 1, 2, 3]);
            if raw_source { c } else { premultiply(c) }
        };
        let paint_unit = Unit::read(states, 0);
        let image_unit = Unit::read(states, 1);
        let m = |i: usize| f(states[i]);
        let mut pixels = Vec::new();
        raster::rasterize(polys, rule, samples, (0, 0, width, height), |x, y, c| {
            pixels.push((x, y, c))
        });
        for (x, y, coverage) in pixels {
            if scissor {
                let byte_at = states[SCISSOR_ADDRESS]
                    .wrapping_add(y as u32 * states[SCISSOR_STRIDE])
                    .wrapping_add(x as u32 / 8);
                let mut b = [0u8; 1];
                if !memory.read(byte_at, &mut b) || b[0] & (1 << (x & 7)) == 0 {
                    continue;
                }
            }
            let (fx, fy) = (x as f32, y as f32);
            let paint = match paint_type {
                0 => solid,
                1 => {
                    let t = m(0xA04) + m(0xA06) * fx + m(0xA08) * fy;
                    ramp(&paint_unit, memory, t)
                }
                2 => {
                    let lin = m(0xA04) + m(0xA06) * fx + m(0xA08) * fy;
                    let rad = m(0xA05)
                        + m(0xA07) * fx
                        + m(0xA09) * fy
                        + m(0xA03) * fx * fx
                        + m(0xA0A) * fy * fy
                        + m(0xA0B) * fx * fy;
                    ramp(&paint_unit, memory, lin + rad.max(0.0).sqrt())
                }
                _ => {
                    let u = m(0xA04) + m(0xA06) * fx + m(0xA08) * fy;
                    let v = m(0xA05) + m(0xA07) * fx + m(0xA09) * fy;
                    paint_unit.sample(memory, u, v)
                }
            };
            let source = if image_mode == 0 {
                paint
            } else {
                let [c, sx, sy] = IMAGE_MATRIX;
                let uu = m(c) + m(sx) * fx + m(sy) * fy;
                let vv = m(c + 1) + m(sx + 1) * fx + m(sy + 1) * fy;
                let ww = m(c + 2) + m(sx + 2) * fx + m(sy + 2) * fy;
                let w = if ww.abs() > 1e-12 { ww } else { 1.0 };
                let image = image_unit.sample(memory, uu / w, vv / w);
                match image_mode {
                    2 => [
                        image[0] * paint[0],
                        image[1] * paint[1],
                        image[2] * paint[2],
                        image[3] * paint[3],
                    ],
                    3 => {
                        // Stencil: paint colour, alpha per channel from the image.
                        let pa = paint[3];
                        let un = unpremultiply(paint);
                        let ia = image[3];
                        [un[0] * pa * ia, un[1] * pa * ia, un[2] * pa * ia, pa * ia]
                    }
                    _ => image,
                }
            };
            let row = if flip { height - 1 - y } else { y };
            let at = address
                .wrapping_add(row as u32 * stride)
                .wrapping_add(x as u32 * bpp);
            let mut b = [0u8; 4];
            if !memory.read(at, &mut b[..bpp as usize]) {
                continue;
            }
            let stored = decode_target(code, swizzle, b);
            let dest = if raw_target {
                stored
            } else {
                premultiply(stored)
            };
            let k = coverage as f32 / 255.0;
            let blended = blend(blend_mode, source, dest);
            let mut out = [0.0; 4];
            for i in 0..4 {
                out[i] = dest[i] + (blended[i] - dest[i]) * k;
            }
            let out = if raw_target { out } else { unpremultiply(out) };
            let bytes = encode_target(code, swizzle, out);
            memory.write(at, &bytes[..bpp as usize]);
        }
    }
}

/// Looks up a colour ramp held in unit 0 at gradient position `t`.
fn ramp(unit: &Unit, memory: &mut GpuMemory<'_>, t: f32) -> Rgba {
    let n = (unit.size.0 - 1).max(1) as f32;
    let t = match (unit.config >> 12) & 3 {
        2 => t.rem_euclid(1.0),
        3 => {
            let m = t.rem_euclid(2.0);
            if m > 1.0 { 2.0 - m } else { m }
        }
        _ => t.clamp(0.0, 1.0),
    };
    let x = t * n;
    let x0 = x.floor() as i32;
    let tx = x - x0 as f32;
    let a = unit.texel(memory, x0, 0);
    let b = unit.texel(memory, (x0 + 1).min(unit.size.0 - 1), 0);
    let mut out = [0.0; 4];
    for k in 0..4 {
        out[k] = a[k] + (b[k] - a[k]) * tx;
    }
    out
}

fn decode_target(code: u32, swizzle: u32, b: [u8; 4]) -> Rgba {
    let raw = u32::from_le_bytes(b);
    match code {
        0 => [0.0, 0.0, 0.0, b[0] as f32 / 255.0],
        1 => channels16(raw, [0, 5, 6, 5], swizzle),
        4 => channels16(raw, [4, 4, 4, 4], swizzle),
        5 => channels16(raw, [1, 5, 5, 5], swizzle),
        _ => {
            let mut c = unpack(b, order(swizzle));
            if code == 2 {
                c[3] = 1.0;
            }
            c
        }
    }
}

fn encode_target(code: u32, swizzle: u32, c: Rgba) -> [u8; 4] {
    let q = |v: f32, max: u32| ((v.clamp(0.0, 1.0) * max as f32) + 0.5) as u32;
    let pack16 = |widths: [u32; 4]| -> [u8; 4] {
        let [r, g, b, a] = c;
        let (r, b) = if swizzle & 2 != 0 { (b, r) } else { (r, b) };
        let mut raw = 0u32;
        for (v, w) in [a, r, g, b].into_iter().zip(widths) {
            if w > 0 {
                raw = (raw << w) | q(v, (1 << w) - 1);
            }
        }
        (raw as u16 as u32).to_le_bytes()
    };
    match code {
        0 => [q(c[3], 255) as u8, 0, 0, 0],
        1 => pack16([0, 5, 6, 5]),
        4 => pack16([4, 4, 4, 4]),
        5 => pack16([1, 5, 5, 5]),
        _ => {
            let o = order(swizzle);
            let mut b = [0u8; 4];
            for k in 0..4 {
                b[o[k]] = q(if code == 2 && k == 3 { 1.0 } else { c[k] }, 255) as u8;
            }
            b
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_byte_orders_follow_the_swizzle() {
        let c = [1.0, 0.5, 0.0, 1.0];
        assert_eq!(encode_target(3, 2, c), [255, 128, 0, 255]);
        assert_eq!(encode_target(3, 0, c), [0, 128, 255, 255]);
        assert_eq!(decode_target(3, 2, [255, 128, 0, 255])[0], 1.0);
    }

    #[test]
    fn masked_raster_fields_only_change_when_enabled() {
        let mut vg = VgRenderer::new();
        let mut set = |v| {
            for (field, enable) in RASTER_FIELDS {
                if v & (1 << enable) == 0 {
                    vg.raster = (vg.raster & !field) | (v & field);
                }
            }
        };
        set(0x573e_0767);
        set(0xff3f_ffff);
        assert_eq!(vg.raster & 3, 3);
        assert_eq!((vg.raster >> 20) & 7, 3);
    }

    #[test]
    fn src_over_with_opaque_source_replaces() {
        assert_eq!(
            blend(1, [1.0, 0.0, 0.0, 1.0], [0.0, 1.0, 0.0, 1.0]),
            [1.0, 0.0, 0.0, 1.0]
        );
    }

    #[test]
    fn path_bytes_align_coordinates_and_stop_at_end() {
        let mut data = vec![2u8, 0, 0, 0];
        data.extend(1.0f32.to_le_bytes());
        data.extend(2.0f32.to_le_bytes());
        data.extend([1u8, 0, 0, 0]);
        let mut states = vec![0u32; 0x1000];
        states[PATH_SCALE] = 1.0f32.to_bits();
        let mut path = Vec::new();
        assert!(parse_path(&data, &states, 3, &mut path));
        assert_eq!(path.len(), 2);
        assert_eq!(path[0].1[..2], [1.0, 2.0]);
        assert_eq!(path[1].0, raster::op::CLOSE);
    }
}
