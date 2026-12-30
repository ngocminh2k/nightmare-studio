//! Exact Google Flow / Imagen visible 4-point Gemini sparkle logo remover.
//!
//! Only touches pixels where the canonical 4-point star alpha mask is non-zero (~0.10% of a
//! 1344x756 image), leaving invisible SynthID AI watermarks and all surrounding pixels untouched.

use crate::error::MediaError;
use image::codecs::jpeg::JpegEncoder;
use image::{DynamicImage, ImageFormat, RgbImage, RgbaImage};
use std::io::Cursor;
use std::path::Path;
use tempfile::NamedTempFile;

pub const GOOGLE_FLOW_MASK_SIZE: usize = 51;
pub const GOOGLE_FLOW_MASK_PEAK: f32 = 77.0;

/// Canonical 51x51 alpha mask extracted directly from native Google Flow RGBA output
/// at bottom-right offset `(w - 151, h - 151)` on 1344x756 images (max=77, 1,060 non-zero px).
pub const GOOGLE_FLOW_STAR_MASK_51: [u8; 51 * 51] = [
     0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0, 58, 67, 15,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,
     0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0, 16, 68, 76, 32,  5,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,
     0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0, 37, 72, 77, 49, 11,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,
     0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0, 57, 75, 77, 69, 18,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,
     0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0, 14, 69, 77, 77, 76, 32,  5,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,
     0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0, 39, 74, 77, 77, 77, 56, 15,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,
     0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  7, 66, 76, 77, 77, 77, 73, 28,  3,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,
     0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  2, 35, 75, 77, 77, 77, 77, 77, 48, 13,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,
     0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  1,  9, 65, 76, 77, 77, 77, 77, 77, 69, 32,  5,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,
     0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  4, 44, 77, 77, 77, 77, 77, 77, 77, 77, 54, 17,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,
     0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  3, 24, 72, 77, 77, 77, 77, 77, 77, 77, 77, 71, 38,  8,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,
     0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  1, 12, 58, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 62, 27,  3,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,
     0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  1, 10, 40, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 75, 54, 19,  1,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,
     0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  7, 37, 72, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 74, 48, 14,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,
     0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  4, 28, 69, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 70, 42,  9,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,
     0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  4, 25, 61, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 68, 39,  9,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,
     0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  6, 27, 61, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 68, 40, 11,  2,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,
     0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  1,  8, 33, 67, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 73, 51, 16,  1,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,
     0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  2, 13, 42, 71, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 74, 55, 16,  5,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,
     0,  0,  0,  0,  0,  0,  0,  0,  1,  4, 22, 54, 74, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 69, 36,  6,  1,  0,  0,  0,  0,  0,  0,  0,  0,  0,
     0,  0,  0,  0,  0,  0,  0,  2, 15, 43, 68, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 75, 61, 12,  2,  1,  0,  0,  0,  0,  0,  0,  0,
     0,  0,  0,  0,  0,  0,  7, 35, 66, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 75, 47, 11,  1,  0,  0,  0,  0,  0,  0,
     0,  0,  0,  0, 15, 46, 68, 75, 76, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 76, 74, 48, 22,  3,  0,  0,  0,  0,
     0, 17, 37, 61, 70, 74, 76, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 74, 72, 63, 44, 23,  5,  0,
    58, 68, 72, 76, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 76, 73, 70, 61, 20,
    68, 76, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 70, 23,
    16, 31, 49, 67, 75, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 74, 55, 37, 20,  5,
     0,  5, 11, 18, 31, 50, 70, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 64, 38, 22, 13,  7,  2,  0,
     0,  0,  0,  0,  5, 13, 26, 48, 69, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 75, 56, 32, 19,  7,  1,  0,  0,  0,  0,
     0,  0,  0,  0,  0,  0,  3, 13, 28, 55, 74, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 75, 62, 38, 17,  4,  0,  0,  0,  0,  0,  0,  0,
     0,  0,  0,  0,  0,  0,  0,  0,  3, 18, 41, 65, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 76, 69, 47, 22,  7,  0,  0,  0,  0,  0,  0,  0,  0,  0,
     0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  9, 28, 54, 74, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 75, 64, 36, 13,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,
     0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  2, 19, 51, 72, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 74, 58, 29,  6,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,
     0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  2, 16, 44, 68, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 72, 53, 23,  2,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,
     0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  9, 39, 68, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 72, 51, 19,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,
     0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  9, 40, 71, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 74, 54, 19,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,
     0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0, 10, 48, 75, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 75, 60, 26,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,
     0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  1, 13, 57, 76, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 64, 30,  4,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,
     0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  2, 19, 66, 77, 77, 77, 77, 77, 77, 77, 77, 77, 77, 72, 36,  4,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,
     0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  4, 32, 74, 77, 77, 77, 77, 77, 77, 77, 77, 76, 50, 15,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,
     0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  5, 54, 77, 77, 77, 77, 77, 77, 77, 77, 67, 25,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,
     0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  2, 20, 75, 77, 77, 77, 77, 77, 77, 75, 33,  4,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,
     0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  2, 47, 75, 77, 77, 77, 77, 77, 56, 17,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,
     0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0, 11, 74, 77, 77, 77, 77, 77, 32,  4,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,
     0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  1, 57, 75, 77, 77, 77, 57, 16,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,
     0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0, 22, 72, 77, 77, 77, 38,  7,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,
     0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  3, 67, 76, 77, 71, 21,  1,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,
     0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0, 45, 73, 77, 55, 13,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,
     0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0, 23, 70, 77, 37,  7,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,
     0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  5, 62, 70, 20,  2,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,
     0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0, 20, 23,  5,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,
];

fn resize_mask_bilinear(size: usize) -> Vec<f32> {
    if size == GOOGLE_FLOW_MASK_SIZE {
        return GOOGLE_FLOW_STAR_MASK_51
            .iter()
            .map(|&v| v as f32)
            .collect();
    }
    let src_n = GOOGLE_FLOW_MASK_SIZE as f32;
    let dst_n = size as f32;
    let mut out = vec![0.0f32; size * size];
    for y in 0..size {
        let sy = ((y as f32 + 0.5) * src_n / dst_n - 0.5).clamp(0.0, src_n - 1.0);
        let y0 = sy.floor() as usize;
        let y1 = (y0 + 1).min(GOOGLE_FLOW_MASK_SIZE - 1);
        let fy = sy - y0 as f32;
        for x in 0..size {
            let sx = ((x as f32 + 0.5) * src_n / dst_n - 0.5).clamp(0.0, src_n - 1.0);
            let x0 = sx.floor() as usize;
            let x1 = (x0 + 1).min(GOOGLE_FLOW_MASK_SIZE - 1);
            let fx = sx - x0 as f32;
            let v00 = GOOGLE_FLOW_STAR_MASK_51[y0 * GOOGLE_FLOW_MASK_SIZE + x0] as f32;
            let v10 = GOOGLE_FLOW_STAR_MASK_51[y0 * GOOGLE_FLOW_MASK_SIZE + x1] as f32;
            let v01 = GOOGLE_FLOW_STAR_MASK_51[y1 * GOOGLE_FLOW_MASK_SIZE + x0] as f32;
            let v11 = GOOGLE_FLOW_STAR_MASK_51[y1 * GOOGLE_FLOW_MASK_SIZE + x1] as f32;
            let top = v00 * (1.0 - fx) + v10 * fx;
            let bot = v01 * (1.0 - fx) + v11 * fx;
            out[y * size + x] = top * (1.0 - fy) + bot * fy;
        }
    }
    out
}

fn candidate_sizes(w: usize, h: usize) -> Vec<usize> {
    let mut sizes = Vec::new();
    let scaled = (((w.min(h) as f32) / 756.0) * 51.0).round() as usize;
    let mut push_unique = |s: usize| {
        let c = s.clamp(24, 140);
        if c <= w.min(h) / 3 && !sizes.contains(&c) {
            sizes.push(c);
        }
    };
    push_unique(51);
    push_unique(48);
    push_unique(scaled);
    if w > 1024 && h > 1024 {
        push_unique(96);
    }
    sizes
}

fn fast_positions(w: usize, h: usize, sz: usize) -> Vec<(usize, usize)> {
    let mut pts = Vec::new();
    let mut push = |x: isize, y: isize| {
        if x >= 0 && y >= 0 {
            let ux = x as usize;
            let uy = y as usize;
            if ux + sz <= w && uy + sz <= h && !pts.contains(&(ux, uy)) {
                pts.push((ux, uy));
            }
        }
    };
    if sz == 51 {
        push(w as isize - 151, h as isize - 151);
    }
    push(w as isize - sz as isize - 64, h as isize - sz as isize - 64);
    push(w as isize - sz as isize - 32, h as isize - sz as isize - 32);
    pts
}

fn mask_stats(mask: &[f32]) -> (f32, f32) {
    let n = mask.len() as f32;
    let mean = mask.iter().sum::<f32>() / n.max(1.0);
    let norm = mask
        .iter()
        .map(|&v| {
            let d = v - mean;
            d * d
        })
        .sum::<f32>()
        .sqrt();
    (mean, norm)
}

fn ncc_score_u8<F>(sz: usize, mask: &[f32], mask_mean: f32, mask_norm: f32, sample: F) -> f32
where
    F: Fn(usize, usize) -> f32,
{
    if mask_norm < 1e-4 {
        return -1.0;
    }
    let n = (sz * sz) as f32;
    let mut sum = 0.0f32;
    for ly in 0..sz {
        for lx in 0..sz {
            sum += sample(lx, ly);
        }
    }
    let mean = sum / n.max(1.0);
    let mut dot = 0.0f32;
    let mut norm_sq = 0.0f32;
    for ly in 0..sz {
        for lx in 0..sz {
            let pv = sample(lx, ly) - mean;
            let mv = mask[ly * sz + lx] - mask_mean;
            dot += pv * mv;
            norm_sq += pv * pv;
        }
    }
    let norm = norm_sq.sqrt();
    if norm < 1e-4 {
        -1.0
    } else {
        dot / (norm * mask_norm)
    }
}

fn channel_median(vals: &mut [f32]) -> f32 {
    if vals.is_empty() {
        return 0.0;
    }
    vals.sort_by(|a, b| a.total_cmp(b));
    let mid = vals.len() / 2;
    if vals.len() % 2 == 1 {
        vals[mid]
    } else {
        0.5 * (vals[mid - 1] + vals[mid])
    }
}

fn estimate_rgba_star_peak(
    rgba: &RgbaImage,
    bx: usize,
    by: usize,
    sz: usize,
    mask: &[f32],
) -> Option<f32> {
    let mut core_alphas = Vec::new();
    let mut ring_total = 0usize;
    let mut ring_clear = 0usize;
    for ly in 0..sz {
        for lx in 0..sz {
            let m = mask[ly * sz + lx];
            let a = rgba.get_pixel((bx + lx) as u32, (by + ly) as u32)[3];
            if m > 60.0 {
                core_alphas.push(a as f32);
            } else if m <= 0.5 {
                ring_total += 1;
                if a < 25 {
                    ring_clear += 1;
                }
            }
        }
    }
    if core_alphas.is_empty() || ring_total == 0 {
        return None;
    }
    let ring_clear_ratio = ring_clear as f32 / ring_total as f32;
    if ring_clear_ratio < 0.70 {
        return None;
    }
    let peak = channel_median(&mut core_alphas);
    if (20.0..=160.0).contains(&peak) {
        Some(peak)
    } else {
        None
    }
}

fn estimate_opaque_alpha_scale(
    rgba: &RgbaImage,
    bx: usize,
    by: usize,
    sz: usize,
    mask: &[f32],
) -> Option<f32> {
    let mut ring_sum = [0.0f32; 3];
    let mut ring_cnt = 0.0f32;
    let mut core_sum = [0.0f32; 3];
    let mut core_cnt = 0.0f32;
    for ly in 0..sz {
        for lx in 0..sz {
            let m = mask[ly * sz + lx];
            let px = rgba.get_pixel((bx + lx) as u32, (by + ly) as u32);
            if m <= 0.5 {
                for c in 0..3 {
                    ring_sum[c] += px[c] as f32;
                }
                ring_cnt += 1.0;
            } else if m > 50.0 {
                for c in 0..3 {
                    core_sum[c] += px[c] as f32;
                }
                core_cnt += 1.0;
            }
        }
    }
    if ring_cnt < 10.0 || core_cnt < 10.0 {
        return None;
    }
    let mut est_sum = 0.0f32;
    let mut valid_ch = 0.0f32;
    for c in 0..3 {
        let bg = ring_sum[c] / ring_cnt;
        let fg = core_sum[c] / core_cnt;
        let denom = 255.0 - bg;
        if denom > 15.0 {
            est_sum += (fg - bg) / denom;
            valid_ch += 1.0;
        }
    }
    if valid_ch < 1.0 {
        return None;
    }
    let est = est_sum / valid_ch;
    if (0.12..=0.55).contains(&est) {
        Some(est)
    } else {
        None
    }
}

fn find_match_transparent(rgba: &RgbaImage) -> Option<(usize, usize, usize, Vec<f32>, f32)> {
    let w = rgba.width() as usize;
    let h = rgba.height() as usize;
    for sz in candidate_sizes(w, h) {
        let mask = resize_mask_bilinear(sz);
        let (mean, norm) = mask_stats(&mask);
        let x_min = ((w as f32 * 0.72) as usize).min(w - sz);
        let y_min = ((h as f32 * 0.70) as usize).min(h - sz);
        let x_max = w - sz;
        let y_max = h - sz;

        // Fast-path exact known coordinates first.
        for (fx, fy) in fast_positions(w, h, sz) {
            if fx < x_min || fy < y_min {
                continue;
            }
            let s = ncc_score_u8(sz, &mask, mean, norm, |lx, ly| {
                rgba.get_pixel((fx + lx) as u32, (fy + ly) as u32)[3] as f32
            });
            if s >= 0.62 {
                if let Some((rx, ry, rs, peak)) =
                    refine_transparent(rgba, fx, fy, 3, x_min, y_min, x_max, y_max, sz, &mask, mean, norm)
                {
                    if rs >= 0.70 {
                        return Some((rx, ry, sz, mask, peak));
                    }
                }
            }
        }

        // Stride-4 fallback scan over bottom-right corner.
        let mut best: Option<(usize, usize, f32)> = None;
        let mut y = y_min;
        while y <= y_max {
            let mut x = x_min;
            while x <= x_max {
                let s = ncc_score_u8(sz, &mask, mean, norm, |lx, ly| {
                    rgba.get_pixel((x + lx) as u32, (y + ly) as u32)[3] as f32
                });
                if best.map(|b| s > b.2).unwrap_or(true) {
                    best = Some((x, y, s));
                }
                x += 4;
            }
            y += 4;
        }
        if let Some((bx, by, _)) = best {
            if let Some((rx, ry, rs, peak)) =
                refine_transparent(rgba, bx, by, 4, x_min, y_min, x_max, y_max, sz, &mask, mean, norm)
            {
                if rs >= 0.70 {
                    return Some((rx, ry, sz, mask, peak));
                }
            }
        }
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn refine_transparent(
    rgba: &RgbaImage,
    cx: usize,
    cy: usize,
    radius: usize,
    x_min: usize,
    y_min: usize,
    x_max: usize,
    y_max: usize,
    sz: usize,
    mask: &[f32],
    mean: f32,
    norm: f32,
) -> Option<(usize, usize, f32, f32)> {
    let mut best: Option<(usize, usize, f32, f32)> = None;
    let y0 = cy.saturating_sub(radius).max(y_min);
    let y1 = (cy + radius).min(y_max);
    let x0 = cx.saturating_sub(radius).max(x_min);
    let x1 = (cx + radius).min(x_max);
    for y in y0..=y1 {
        for x in x0..=x1 {
            let s = ncc_score_u8(sz, mask, mean, norm, |lx, ly| {
                rgba.get_pixel((x + lx) as u32, (y + ly) as u32)[3] as f32
            });
            if s < 0.62 {
                continue;
            }
            if let Some(peak) = estimate_rgba_star_peak(rgba, x, y, sz, mask) {
                if best.map(|b| s > b.2).unwrap_or(true) {
                    best = Some((x, y, s, peak));
                }
            }
        }
    }
    best
}

fn luma_at(rgba: &RgbaImage, x: usize, y: usize) -> f32 {
    let p = rgba.get_pixel(x as u32, y as u32);
    0.299 * p[0] as f32 + 0.587 * p[1] as f32 + 0.114 * p[2] as f32
}

fn find_match_opaque(rgba: &RgbaImage) -> Option<(usize, usize, usize, Vec<f32>, f32)> {
    let w = rgba.width() as usize;
    let h = rgba.height() as usize;
    for sz in candidate_sizes(w, h) {
        let mask = resize_mask_bilinear(sz);
        let (mean, norm) = mask_stats(&mask);
        let x_min = ((w as f32 * 0.72) as usize).min(w - sz);
        let y_min = ((h as f32 * 0.70) as usize).min(h - sz);
        let x_max = w - sz;
        let y_max = h - sz;

        // Fast-path known positions first.
        for (fx, fy) in fast_positions(w, h, sz) {
            if fx < x_min || fy < y_min {
                continue;
            }
            let s = ncc_score_u8(sz, &mask, mean, norm, |lx, ly| {
                luma_at(rgba, fx + lx, fy + ly)
            });
            if s >= 0.62 {
                if let Some((rx, ry, rs, alpha_est)) =
                    refine_opaque(rgba, fx, fy, 3, x_min, y_min, x_max, y_max, sz, &mask, mean, norm)
                {
                    if rs >= 0.55 {
                        return Some((rx, ry, sz, mask, alpha_est));
                    }
                }
            }
        }

        // Stride-4 fallback scan over bottom-right corner.
        let mut best: Option<(usize, usize, f32)> = None;
        let mut y = y_min;
        while y <= y_max {
            let mut x = x_min;
            while x <= x_max {
                let s = ncc_score_u8(sz, &mask, mean, norm, |lx, ly| {
                    luma_at(rgba, x + lx, y + ly)
                });
                if best.map(|b| s > b.2).unwrap_or(true) {
                    best = Some((x, y, s));
                }
                x += 4;
            }
            y += 4;
        }
        if let Some((bx, by, _)) = best {
            if let Some((rx, ry, rs, alpha_est)) =
                refine_opaque(rgba, bx, by, 4, x_min, y_min, x_max, y_max, sz, &mask, mean, norm)
            {
                if rs >= 0.55 {
                    return Some((rx, ry, sz, mask, alpha_est));
                }
            }
        }
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn refine_opaque(
    rgba: &RgbaImage,
    cx: usize,
    cy: usize,
    radius: usize,
    x_min: usize,
    y_min: usize,
    x_max: usize,
    y_max: usize,
    sz: usize,
    mask: &[f32],
    mean: f32,
    norm: f32,
) -> Option<(usize, usize, f32, f32)> {
    let mut best: Option<(usize, usize, f32, f32)> = None;
    let y0 = cy.saturating_sub(radius).max(y_min);
    let y1 = (cy + radius).min(y_max);
    let x0 = cx.saturating_sub(radius).max(x_min);
    let x1 = (cx + radius).min(x_max);
    for y in y0..=y1 {
        for x in x0..=x1 {
            let s = ncc_score_u8(sz, mask, mean, norm, |lx, ly| {
                luma_at(rgba, x + lx, y + ly)
            });
            if s < 0.55 {
                continue;
            }
            if let Some(alpha_est) = estimate_opaque_alpha_scale(rgba, x, y, sz, mask) {
                if best.map(|b| s > b.2).unwrap_or(true) {
                    best = Some((x, y, s, alpha_est));
                }
            }
        }
    }
    best
}

fn unblend_transparent_star(
    rgba: &mut RgbaImage,
    bx: usize,
    by: usize,
    sz: usize,
    mask: &[f32],
    peak_alpha: f32,
) {
    let peak_f = (peak_alpha / 255.0).clamp(0.05, 0.90);
    for ly in 0..sz {
        for lx in 0..sz {
            let m = mask[ly * sz + lx];
            if m <= 0.5 {
                continue;
            }
            let a_star = ((m / GOOGLE_FLOW_MASK_PEAK) * peak_f).clamp(0.0, 0.90);
            let px = rgba.get_pixel_mut((bx + lx) as u32, (by + ly) as u32);
            let a_obs = px[3] as f32 / 255.0;
            let a_orig = ((a_obs - a_star) / (1.0 - a_star)).clamp(0.0, 1.0);
            if a_orig < 0.03 {
                *px = image::Rgba([0, 0, 0, 0]);
            } else {
                let denom = (a_orig * (1.0 - a_star)).max(0.01);
                for c in 0..3 {
                    let v = (px[c] as f32 * a_obs - 255.0 * a_star) / denom;
                    px[c] = v.round().clamp(0.0, 255.0) as u8;
                }
                px[3] = (a_orig * 255.0).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
}

fn unblend_opaque_star(
    rgba: &mut RgbaImage,
    bx: usize,
    by: usize,
    sz: usize,
    mask: &[f32],
    alpha_scale_raw: f32,
    is_exact_flow_51: bool,
) {
    let alpha_scale = if is_exact_flow_51 {
        alpha_scale_raw.clamp(0.295, 0.335)
    } else {
        alpha_scale_raw.clamp(0.18, 0.42)
    };
    for ly in 0..sz {
        for lx in 0..sz {
            let m = mask[ly * sz + lx];
            if m <= 0.5 {
                continue;
            }
            let mut mask_norm = (m / GOOGLE_FLOW_MASK_PEAK).clamp(0.0, 1.0);
            if mask_norm < 0.22 {
                mask_norm *= 0.85;
            }
            let a = (mask_norm * alpha_scale).clamp(0.0, 0.85);
            let inv = (1.0 - a).max(0.05);
            let px = rgba.get_pixel_mut((bx + lx) as u32, (by + ly) as u32);
            for c in 0..3 {
                let v = (px[c] as f32 - a * 255.0) / inv;
                px[c] = v.round().clamp(0.0, 255.0) as u8;
            }
        }
    }

    // Light 4-neighbor rim polish strictly on soft edge pixels (0.02 <= mask_norm <= 0.22).
    let w = rgba.width() as usize;
    let h = rgba.height() as usize;
    let snap = rgba.clone();
    for ly in 0..sz {
        for lx in 0..sz {
            let mask_norm = (mask[ly * sz + lx] / GOOGLE_FLOW_MASK_PEAK).clamp(0.0, 1.0);
            if !(0.02..=0.22).contains(&mask_norm) {
                continue;
            }
            let gx = bx + lx;
            let gy = by + ly;
            let mut sum = [0.0f32; 3];
            let mut cnt = 0.0f32;
            for (nx, ny) in [
                (gx.wrapping_sub(1), gy),
                (gx + 1, gy),
                (gx, gy.wrapping_sub(1)),
                (gx, gy + 1),
            ] {
                if nx < w && ny < h {
                    let np = snap.get_pixel(nx as u32, ny as u32);
                    for c in 0..3 {
                        sum[c] += np[c] as f32;
                    }
                    cnt += 1.0;
                }
            }
            if cnt > 0.0 {
                let cur = snap.get_pixel(gx as u32, gy as u32);
                let dst = rgba.get_pixel_mut(gx as u32, gy as u32);
                for c in 0..3 {
                    let avg = sum[c] / cnt;
                    let blended = cur[c] as f32 * 0.65 + avg * 0.35;
                    dst[c] = blended.round().clamp(0.0, 255.0) as u8;
                }
            }
        }
    }
}

/// Remove only the visible bottom-right Google Flow 4-point sparkle logo.
///
/// Returns `(result_image, removed)`. If no logo is detected, returns the input untouched.
pub fn remove_google_flow_logo_image(img: &DynamicImage) -> (DynamicImage, bool) {
    let w = img.width() as usize;
    let h = img.height() as usize;
    if w < 256 || h < 256 {
        return (img.clone(), false);
    }

    let has_alpha = img.color().has_alpha();
    let mut rgba = img.to_rgba8();
    let is_transparent = if has_alpha {
        let raw = rgba.as_raw();
        let total = w * h;
        let trans = (0..total).filter(|&i| raw[i * 4 + 3] < 20).count();
        (trans as f64 / total as f64) > 0.05
    } else {
        false
    };

    if is_transparent {
        if let Some((bx, by, sz, mask, peak)) = find_match_transparent(&rgba) {
            unblend_transparent_star(&mut rgba, bx, by, sz, &mask, peak);
            return (DynamicImage::ImageRgba8(rgba), true);
        }
        return (img.clone(), false);
    }

    if let Some((bx, by, sz, mask, alpha_est)) = find_match_opaque(&rgba) {
        let is_exact_flow_51 = sz == GOOGLE_FLOW_MASK_SIZE
            && bx == w.saturating_sub(151)
            && by == h.saturating_sub(151);
        unblend_opaque_star(&mut rgba, bx, by, sz, &mask, alpha_est, is_exact_flow_51);
        if has_alpha {
            return (DynamicImage::ImageRgba8(rgba), true);
        }
        let rgb = DynamicImage::ImageRgba8(rgba).into_rgb8();
        return (DynamicImage::ImageRgb8(rgb), true);
    }
    (img.clone(), false)
}

fn encode_with_format(img: &DynamicImage, format: ImageFormat) -> Result<Vec<u8>, MediaError> {
    let mut buf = Vec::new();
    match format {
        ImageFormat::Jpeg => {
            let rgb: RgbImage = img.to_rgb8();
            let mut enc = JpegEncoder::new_with_quality(&mut buf, 92);
            enc.encode(
                rgb.as_raw(),
                rgb.width(),
                rgb.height(),
                image::ExtendedColorType::Rgb8,
            )?;
        }
        other => {
            img.write_to(&mut Cursor::new(&mut buf), other)?;
        }
    }
    Ok(buf)
}

/// Remove the visible Google Flow sparkle from raw encoded image bytes.
///
/// When no logo is found, returns the exact input bytes untouched without re-encoding.
pub fn remove_google_flow_logo_bytes(bytes: &[u8]) -> Result<(Vec<u8>, bool), MediaError> {
    let format = image::guess_format(bytes).unwrap_or(ImageFormat::Png);
    let img = image::load_from_memory(bytes)?;
    let (cleaned, removed) = remove_google_flow_logo_image(&img);
    if !removed {
        return Ok((bytes.to_vec(), false));
    }
    let out = encode_with_format(&cleaned, format)?;
    Ok((out, true))
}

/// Remove the visible Google Flow sparkle in-place on disk, preserving format and RGBA alpha.
///
/// Writes atomically via `NamedTempFile` only when a logo is detected; returns `Ok(false)`
/// leaving the file untouched otherwise.
pub fn remove_google_flow_logo_file(image_path: &Path) -> Result<bool, MediaError> {
    if !image_path.is_file() {
        return Ok(false);
    }
    let bytes = std::fs::read(image_path)?;
    let format = ImageFormat::from_path(image_path)
        .ok()
        .or_else(|| image::guess_format(&bytes).ok())
        .unwrap_or(ImageFormat::Png);
    let img = image::load_from_memory(&bytes)?;
    let (cleaned, removed) = remove_google_flow_logo_image(&img);
    if !removed {
        return Ok(false);
    }
    let encoded = encode_with_format(&cleaned, format)?;
    let parent = image_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut tmp = NamedTempFile::new_in(parent)?;
    std::io::Write::write_all(&mut tmp, &encoded)?;
    tmp.persist(image_path)
        .map_err(|e| MediaError::Io(e.error))?;
    Ok(true)
}
