// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

/// RGBA8 frame, row-major, top-left origin.
#[derive(Clone, PartialEq, Eq)]
pub struct Framebuffer {
    width: usize,
    height: usize,
    pixels: Vec<[u8; 4]>,
}

impl std::fmt::Debug for Framebuffer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Framebuffer")
            .field("width", &self.width)
            .field("height", &self.height)
            .finish_non_exhaustive()
    }
}

impl Framebuffer {
    pub fn new(width: usize, height: usize) -> Self {
        Self {
            width,
            height,
            pixels: vec![[0, 0, 0, 255]; width * height],
        }
    }

    pub fn width(&self) -> usize {
        self.width
    }

    pub fn height(&self) -> usize {
        self.height
    }

    pub fn pixels(&self) -> &[[u8; 4]] {
        &self.pixels
    }

    pub fn as_bytes(&self) -> &[u8] {
        self.pixels.as_flattened()
    }

    pub fn fill(&mut self, rgba: [u8; 4]) {
        self.pixels.fill(rgba);
    }

    pub fn set(&mut self, x: usize, y: usize, rgba: [u8; 4]) {
        if x < self.width && y < self.height {
            self.pixels[y * self.width + x] = rgba;
        }
    }

    pub fn get(&self, x: usize, y: usize) -> Option<[u8; 4]> {
        (x < self.width && y < self.height).then(|| self.pixels[y * self.width + x])
    }

    /// Turns the frame upside down.
    pub fn rotate_180(&mut self) {
        self.pixels.reverse();
    }

    pub fn fill_rect(&mut self, x: usize, y: usize, w: usize, h: usize, rgba: [u8; 4]) {
        let x_end = x.saturating_add(w).min(self.width);
        let y_end = y.saturating_add(h).min(self.height);
        for row in y.min(y_end)..y_end {
            let base = row * self.width;
            self.pixels[base + x.min(x_end)..base + x_end].fill(rgba);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fill_rect_clips_to_bounds() {
        let mut fb = Framebuffer::new(4, 3);
        fb.fill_rect(2, 1, 10, 10, [1, 2, 3, 4]);
        assert_eq!(fb.get(1, 1), Some([0, 0, 0, 255]));
        assert_eq!(fb.get(3, 2), Some([1, 2, 3, 4]));
        assert_eq!(fb.get(4, 0), None);
        assert_eq!(fb.as_bytes().len(), 4 * 3 * 4);
    }

    #[test]
    fn rotate_180_swaps_opposite_corners() {
        let mut fb = Framebuffer::new(3, 2);
        fb.set(0, 0, [9, 9, 9, 9]);
        fb.rotate_180();
        assert_eq!(fb.get(2, 1), Some([9, 9, 9, 9]));
        assert_eq!(fb.get(0, 0), Some([0, 0, 0, 255]));
    }
}
