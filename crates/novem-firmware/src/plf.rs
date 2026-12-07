// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! L-mount lens firmware (`.plf`). Shared by Panasonic, Sigma, Leica and
//! Samyang. Only the markers are certain; header fields are still unmapped.

use crate::Error;

pub const SOF_MARKER: &[u8] = b"LENS-UPDATE-FILE-SOF:";
pub const EOH_MARKER: &[u8] = b"LENS-UPDATE-FILE-EOH:";
const SEARCH_LIMIT: usize = 64 * 1024;

#[derive(Debug, Clone, serde::Serialize)]
pub struct Image<'a> {
    pub len: usize,
    /// Offset of the end-of-header marker.
    pub eoh_offset: usize,
    /// First byte after the end-of-header marker.
    pub body_offset: usize,
    #[serde(skip)]
    data: &'a [u8],
}

impl<'a> Image<'a> {
    pub fn parse(data: &'a [u8]) -> Result<Self, Error> {
        if !data.starts_with(SOF_MARKER) {
            return Err(Error::BadMagic {
                expected: "LENS-UPDATE-FILE-SOF:",
            });
        }
        let window = &data[..data.len().min(SEARCH_LIMIT)];
        let eoh_offset = window
            .windows(EOH_MARKER.len())
            .position(|w| w == EOH_MARKER)
            .ok_or(Error::TooShort {
                len: data.len(),
                need: SOF_MARKER.len() + EOH_MARKER.len(),
            })?;
        Ok(Self {
            len: data.len(),
            eoh_offset,
            body_offset: eoh_offset + EOH_MARKER.len(),
            data,
        })
    }

    pub fn header(&self) -> &'a [u8] {
        &self.data[..self.body_offset]
    }

    pub fn body(&self) -> &'a [u8] {
        &self.data[self.body_offset..]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_header_markers() {
        let mut data = SOF_MARKER.to_vec();
        data.extend([0u8; 40]);
        data.extend(EOH_MARKER);
        data.extend([1, 2, 3]);
        let image = Image::parse(&data).unwrap();
        assert_eq!(image.eoh_offset, SOF_MARKER.len() + 40);
        assert_eq!(image.body(), [1, 2, 3]);
        assert!(image.header().ends_with(EOH_MARKER));
    }

    #[test]
    fn missing_end_marker_is_an_error() {
        let mut data = SOF_MARKER.to_vec();
        data.extend([0u8; 100]);
        assert!(Image::parse(&data).is_err());
        assert!(Image::parse(b"garbage").is_err());
    }
}
