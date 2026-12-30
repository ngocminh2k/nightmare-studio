//! Pure-Rust replacements for OpenCV, NumPy, and Pillow image processing routines.

use crate::error::MediaError;
use ab_glyph::{Font, FontRef, PxScale, ScaleFont};
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::PngEncoder;
use image::imageops::FilterType;
use image::{ColorType, DynamicImage, ImageEncoder, ImageFormat, Rgba, RgbaImage};
use std::collections::VecDeque;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use tempfile::NamedTempFile;

const THUMB_WIDTH: u32 = 1280;
const THUMB_HEIGHT: u32 = 720;
const THUMB_MAX_BYTES: usize = 1_950_000;

/// Convert RGB `(0..=255)` to OpenCV-scaled HSV `(H: 0..=180, S: 0..=255, V: 0..=255)`.
#[inline]
pub fn rgb_to_hsv_opencv(r: u8, g: u8, b: u8) -> (u8, u8, u8) {
    let rf = r as f32;
    let gf = g as f32;
    let bf = b as f32;
    let max_c = rf.max(gf).max(bf);
    let min_c = rf.min(gf).min(bf);
    let diff = max_c - min_c;

    let v = max_c.round().clamp(0.0, 255.0) as u8;
    let s = if max_c <= 0.0 {
        0u8
    } else {
        (255.0 * diff / max_c).round().clamp(0.0, 255.0) as u8
    };

    let h = if diff <= 0.0 {
        0.0
    } else if (max_c - rf).abs() < f32::EPSILON {
        60.0 * (gf - bf) / diff
    } else if (max_c - gf).abs() < f32::EPSILON {
        120.0 + 60.0 * (bf - rf) / diff
    } else {
        240.0 + 60.0 * (rf - gf) / diff
    };
    let h_deg = if h < 0.0 { h + 360.0 } else { h };
    let h_cv = (h_deg * 0.5).round();
    let h_u8 = if h_cv >= 180.0 {
        0u8
    } else {
        h_cv.max(0.0) as u8
    };
    (h_u8, s, v)
}

fn encode_png_rgba(img: &RgbaImage) -> Result<Vec<u8>, MediaError> {
    let mut out = Vec::new();
    let encoder = PngEncoder::new(&mut out);
    encoder.write_image(
        img.as_raw(),
        img.width(),
        img.height(),
        ColorType::Rgba8.into(),
    )?;
    Ok(out)
}

fn ellipse_3x3_offsets() -> &'static [(isize, isize)] {
    // OpenCV getStructuringElement(MORPH_ELLIPSE, (3, 3))
    &[(0, -1), (-1, 0), (0, 0), (1, 0), (0, 1)]
}

fn ellipse_5x5_offsets() -> &'static [(isize, isize)] {
    // OpenCV getStructuringElement(MORPH_ELLIPSE, (5, 5)):
    // row -2: col 0; rows -1..=1: cols -2..=2; row 2: col 0
    &[
        (0, -2),
        (-2, -1),
        (-1, -1),
        (0, -1),
        (1, -1),
        (2, -1),
        (-2, 0),
        (-1, 0),
        (0, 0),
        (1, 0),
        (2, 0),
        (-2, 1),
        (-1, 1),
        (0, 1),
        (1, 1),
        (2, 1),
        (0, 2),
    ]
}

fn dilate_mask(
    mask: &[bool],
    w: usize,
    h: usize,
    offsets: &[(isize, isize)],
    iterations: usize,
) -> Vec<bool> {
    let mut current = mask.to_vec();
    let mut next = vec![false; w * h];
    for _ in 0..iterations {
        next.fill(false);
        for y in 0..h {
            for x in 0..w {
                let mut hit = false;
                for &(dx, dy) in offsets {
                    let nx = x as isize + dx;
                    let ny = y as isize + dy;
                    if nx >= 0 && ny >= 0 && (nx as usize) < w && (ny as usize) < h {
                        if current[ny as usize * w + nx as usize] {
                            hit = true;
                            break;
                        }
                    }
                }
                next[y * w + x] = hit;
            }
        }
        std::mem::swap(&mut current, &mut next);
    }
    current
}

#[inline]
fn reflect_index(idx: isize, len: usize) -> usize {
    if len <= 1 {
        return 0;
    }
    let last = len as isize - 1;
    let mut i = idx;
    while i < 0 || i > last {
        if i < 0 {
            i = -i;
        }
        if i > last {
            i = 2 * last - i;
        }
    }
    i as usize
}

fn gaussian_blur_u8(src: &[u8], w: usize, h: usize, sigma: f32, radius: usize) -> Vec<u8> {
    if w == 0 || h == 0 || sigma <= 0.0 || radius == 0 {
        return src.to_vec();
    }
    let inv_2s2 = 1.0 / (2.0 * sigma * sigma);
    let mut kernel = Vec::with_capacity(radius * 2 + 1);
    let mut sum = 0.0f32;
    for k in -(radius as isize)..=(radius as isize) {
        let val = (-(k * k) as f32 * inv_2s2).exp();
        kernel.push(val);
        sum += val;
    }
    for v in &mut kernel {
        *v /= sum;
    }

    let mut horiz = vec![0.0f32; w * h];
    for y in 0..h {
        let row = y * w;
        for x in 0..w {
            let mut acc = 0.0f32;
            for (ki, &kv) in kernel.iter().enumerate() {
                let offset = ki as isize - radius as isize;
                let sx = reflect_index(x as isize + offset, w);
                acc += src[row + sx] as f32 * kv;
            }
            horiz[row + x] = acc;
        }
    }

    let mut out = vec![0u8; w * h];
    for y in 0..h {
        for x in 0..w {
            let mut acc = 0.0f32;
            for (ki, &kv) in kernel.iter().enumerate() {
                let offset = ki as isize - radius as isize;
                let sy = reflect_index(y as isize + offset, h);
                acc += horiz[sy * w + x] * kv;
            }
            out[y * w + x] = acc.round().clamp(0.0, 255.0) as u8;
        }
    }
    out
}

/// Remove chroma-green (`#00FF00`) background and enclosed pockets, de-spill edges,
/// apply alpha feathering, and zero RGB on all fully transparent pixels.
///
/// Matches `app/platform/adapters/gemini.py::clean_chroma_green_rgba`.
pub fn clean_chroma_green_rgba(raw_bytes: &[u8]) -> Result<Vec<u8>, MediaError> {
    let mut rgba = image::load_from_memory(raw_bytes)?.to_rgba8();
    let w = rgba.width() as usize;
    let h = rgba.height() as usize;
    if w == 0 || h == 0 {
        return Err(MediaError::InvalidInput(
            "Image has zero dimension".to_string(),
        ));
    }
    let total = w * h;
    let mut orig_alpha = Vec::with_capacity(total);
    let mut initial_bg = vec![false; total];
    let mut fringe_green = vec![false; total];

    let raw = rgba.as_raw();
    for i in 0..total {
        let base = i * 4;
        let r = raw[base];
        let g = raw[base + 1];
        let b = raw[base + 2];
        let a = raw[base + 3];
        orig_alpha.push(a);

        let (hue, sat, val) = rgb_to_hsv_opencv(r, g, b);
        let max_rb = r.max(b) as f32;
        let green_excess = g as f32 - max_rb;

        let strong = (42..=85).contains(&hue) && sat >= 100 && val >= 55 && green_excess >= 42.0;
        let fringe = (40..=88).contains(&hue) && sat >= 85 && val >= 35 && green_excess >= 24.0;
        initial_bg[i] = (a < 20) || strong;
        fringe_green[i] = fringe;
    }

    let k3 = ellipse_3x3_offsets();
    let bg_dilated_2 = dilate_mask(&initial_bg, w, h, k3, 2);
    let mut bg_mask = vec![false; total];
    for i in 0..total {
        bg_mask[i] = initial_bg[i] || (fringe_green[i] && bg_dilated_2[i]);
    }

    let mut new_alpha: Vec<u8> = (0..total)
        .map(|i| if bg_mask[i] { 0 } else { orig_alpha[i] })
        .collect();

    // Strong green-spill suppression on halo around transparent regions (matches Python iterations=3).
    let halo_dilated = dilate_mask(&bg_mask, w, h, k3, 3);
    let raw_mut = rgba.as_mut();
    for i in 0..total {
        if new_alpha[i] > 0 && halo_dilated[i] {
            let base = i * 4;
            let cap = raw_mut[base].max(raw_mut[base + 2]);
            if raw_mut[base + 1] > cap {
                raw_mut[base + 1] = cap;
            }
        }
    }

    // Soft 1px anti-aliased edge feather without re-introducing alpha into keyed regions.
    let blurred = gaussian_blur_u8(&new_alpha, w, h, 0.55, 1);
    for i in 0..total {
        new_alpha[i] = if bg_mask[i] { 0 } else { blurred[i] };
        let base = i * 4;
        if new_alpha[i] == 0 {
            raw_mut[base] = 0;
            raw_mut[base + 1] = 0;
            raw_mut[base + 2] = 0;
        }
        raw_mut[base + 3] = new_alpha[i];
    }

    encode_png_rgba(&rgba)
}

fn channel_median(values: &mut [f32]) -> f32 {
    if values.is_empty() {
        return 0.0;
    }
    values.sort_by(|a, b| a.total_cmp(b));
    let mid = values.len() / 2;
    if values.len() % 2 == 1 {
        values[mid]
    } else {
        (values[mid - 1] + values[mid]) * 0.5
    }
}

/// Convert a solid or chroma-green backdrop image into a transparent RGBA PNG.
///
/// Matches `app/platform/adapters/gemini.py::_extract_transparent_rgba`.
pub fn extract_transparent_rgba(raw_bytes: &[u8]) -> Result<Vec<u8>, MediaError> {
    let mut rgba = image::load_from_memory(raw_bytes)?.to_rgba8();
    let w = rgba.width() as usize;
    let h = rgba.height() as usize;
    if w == 0 || h == 0 {
        return Err(MediaError::InvalidInput(
            "Image has zero dimension".to_string(),
        ));
    }
    let total = w * h;
    let raw = rgba.as_raw();
    let transparent_count = (0..total).filter(|&i| raw[i * 4 + 3] < 20).count();
    let already_transparent = (transparent_count as f64 / total as f64) > 0.05;

    // Sample 8x8 corner patches (clamped to image dimensions).
    let cw = w.min(8);
    let ch = h.min(8);
    let mut rs = Vec::with_capacity(cw * ch * 4);
    let mut gs = Vec::with_capacity(cw * ch * 4);
    let mut bs = Vec::with_capacity(cw * ch * 4);

    let patches = [
        (0..cw, 0..ch),
        ((w - cw)..w, 0..ch),
        (0..cw, (h - ch)..h),
        ((w - cw)..w, (h - ch)..h),
    ];
    for (xr, yr) in patches {
        for y in yr {
            for x in xr.clone() {
                let base = (y * w + x) * 4;
                rs.push(raw[base] as f32);
                gs.push(raw[base + 1] as f32);
                bs.push(raw[base + 2] as f32);
            }
        }
    }
    let med_r = channel_median(&mut rs);
    let med_g = channel_median(&mut gs);
    let med_b = channel_median(&mut bs);

    let is_green_screen = med_g > 140.0 && (med_g - med_r.max(med_b)) > 50.0;
    if is_green_screen {
        return clean_chroma_green_rgba(raw_bytes);
    }
    if already_transparent {
        return Ok(raw_bytes.to_vec());
    }

    // Non-green uniform solid backdrop fallback: 4-connected BFS flood-fill from borders.
    let mut bg_candidate = vec![false; total];
    for i in 0..total {
        let base = i * 4;
        let dr = raw[base] as f32 - med_r;
        let dg = raw[base + 1] as f32 - med_g;
        let db = raw[base + 2] as f32 - med_b;
        let dist = (dr * dr + dg * dg + db * db).sqrt();
        bg_candidate[i] = dist < 42.0;
    }

    let mut bg_mask = vec![false; total];
    let mut queue = VecDeque::new();
    for x in 0..w {
        for &y in &[0usize, h - 1] {
            let idx = y * w + x;
            if bg_candidate[idx] && !bg_mask[idx] {
                bg_mask[idx] = true;
                queue.push_back((x, y));
            }
        }
    }
    for y in 0..h {
        for &x in &[0usize, w - 1] {
            let idx = y * w + x;
            if bg_candidate[idx] && !bg_mask[idx] {
                bg_mask[idx] = true;
                queue.push_back((x, y));
            }
        }
    }

    while let Some((x, y)) = queue.pop_front() {
        let neighbors = [
            (x.checked_sub(1), Some(y)),
            (if x + 1 < w { Some(x + 1) } else { None }, Some(y)),
            (Some(x), y.checked_sub(1)),
            (Some(x), if y + 1 < h { Some(y + 1) } else { None }),
        ];
        for (nx_opt, ny_opt) in neighbors {
            if let (Some(nx), Some(ny)) = (nx_opt, ny_opt) {
                let nidx = ny * w + nx;
                if bg_candidate[nidx] && !bg_mask[nidx] {
                    bg_mask[nidx] = true;
                    queue.push_back((nx, ny));
                }
            }
        }
    }

    let raw_alpha: Vec<u8> = bg_mask.iter().map(|&bg| if bg { 0 } else { 255 }).collect();
    let blurred = gaussian_blur_u8(&raw_alpha, w, h, 0.6, 1);
    let raw_mut = rgba.as_mut();
    for i in 0..total {
        let a = if bg_mask[i] { 0 } else { blurred[i] };
        let base = i * 4;
        if a == 0 {
            raw_mut[base] = 0;
            raw_mut[base + 1] = 0;
            raw_mut[base + 2] = 0;
        }
        raw_mut[base + 3] = a;
    }

    encode_png_rgba(&rgba)
}

/// Apply HSV chroma-green cutout when an opaque PNG uses a green backdrop (>= 2 green corners).
///
/// Returns `(output_bytes, applied)`.
pub fn maybe_apply_chroma_cutout_with_flag(png_data: &[u8]) -> Result<(Vec<u8>, bool), MediaError> {
    let rgba = image::load_from_memory(png_data)?.to_rgba8();
    let w = rgba.width();
    let h = rgba.height();
    if w == 0 || h == 0 {
        return Err(MediaError::InvalidInput(
            "Image has zero dimension".to_string(),
        ));
    }
    let alpha_min = rgba.pixels().map(|p| p[3]).min().unwrap_or(255);
    if alpha_min < 250 {
        return Ok((png_data.to_vec(), false));
    }

    let corners = [
        rgba.get_pixel(0, 0),
        rgba.get_pixel(w.saturating_sub(1), 0),
        rgba.get_pixel(0, h.saturating_sub(1)),
        rgba.get_pixel(w.saturating_sub(1), h.saturating_sub(1)),
    ];
    let green_corners = corners
        .iter()
        .filter(|p| {
            let r = p[0] as i32;
            let g = p[1] as i32;
            let b = p[2] as i32;
            g >= 140 && g >= r + 40 && g >= b + 40
        })
        .count();
    if green_corners < 2 {
        return Ok((png_data.to_vec(), false));
    }
    Ok((extract_transparent_rgba(png_data)?, true))
}

/// Apply HSV chroma-green cutout when an opaque PNG uses a green backdrop (>= 2 green corners).
///
/// Matches `app/mcp_mode_b_tools.py::_maybe_apply_chroma_cutout`.
pub fn maybe_apply_chroma_cutout(png_data: &[u8]) -> Result<Vec<u8>, MediaError> {
    Ok(maybe_apply_chroma_cutout_with_flag(png_data)?.0)
}

/// Inpaint masked RGB pixels using inward BFS boundary diffusion (Telea-style inverse-distance
/// radius-5 weighting followed by 3 harmonic Gauss-Seidel smoothing passes).
fn inpaint_rgb_telea(rgb: &mut [u8], mask: &[bool], w: usize, h: usize) {
    let total = w * h;
    let mut known: Vec<bool> = mask.iter().map(|&m| !m).collect();
    let mut buf: Vec<[f32; 3]> = (0..total)
        .map(|i| {
            let base = i * 3;
            [rgb[base] as f32, rgb[base + 1] as f32, rgb[base + 2] as f32]
        })
        .collect();

    // Seed BFS with masked pixels adjacent (4-connected) to any unmasked pixel.
    let mut queued = vec![false; total];
    let mut queue = VecDeque::new();
    for y in 0..h {
        for x in 0..w {
            let idx = y * w + x;
            if known[idx] {
                continue;
            }
            let touches_known = (x > 0 && known[idx - 1])
                || (x + 1 < w && known[idx + 1])
                || (y > 0 && known[idx - w])
                || (y + 1 < h && known[idx + w]);
            if touches_known {
                queued[idx] = true;
                queue.push_back((x, y));
            }
        }
    }

    const RADIUS: isize = 5;
    const RADIUS_SQ: isize = RADIUS * RADIUS;
    while !queue.is_empty() {
        let wave_len = queue.len();
        let mut updates: Vec<(usize, [f32; 3])> = Vec::with_capacity(wave_len);
        for _ in 0..wave_len {
            let Some((x, y)) = queue.pop_front() else {
                break;
            };
            let idx = y * w + x;
            let mut sum_rgb = [0.0f32; 3];
            let mut sum_w = 0.0f32;

            let y0 = (y as isize - RADIUS).max(0) as usize;
            let y1 = (y as isize + RADIUS).min(h as isize - 1) as usize;
            let x0 = (x as isize - RADIUS).max(0) as usize;
            let x1 = (x as isize + RADIUS).min(w as isize - 1) as usize;

            for ny in y0..=y1 {
                let dy = ny as isize - y as isize;
                for nx in x0..=x1 {
                    let dx = nx as isize - x as isize;
                    let d2 = dx * dx + dy * dy;
                    if d2 == 0 || d2 > RADIUS_SQ {
                        continue;
                    }
                    let nidx = ny * w + nx;
                    if !known[nidx] {
                        continue;
                    }
                    let weight = 1.0 / (d2 as f32 + 0.5);
                    sum_rgb[0] += buf[nidx][0] * weight;
                    sum_rgb[1] += buf[nidx][1] * weight;
                    sum_rgb[2] += buf[nidx][2] * weight;
                    sum_w += weight;
                }
            }
            if sum_w > 0.0 {
                updates.push((
                    idx,
                    [sum_rgb[0] / sum_w, sum_rgb[1] / sum_w, sum_rgb[2] / sum_w],
                ));
            } else {
                // Keep pixel queued if no known pixel within radius yet.
                queue.push_back((x, y));
                continue;
            }

            for (nx, ny) in [
                (x.wrapping_sub(1), y),
                (x + 1, y),
                (x, y.wrapping_sub(1)),
                (x, y + 1),
            ] {
                if nx < w && ny < h {
                    let nidx = ny * w + nx;
                    if !known[nidx] && !queued[nidx] {
                        queued[nidx] = true;
                        queue.push_back((nx, ny));
                    }
                }
            }
        }
        if updates.is_empty() {
            break;
        }
        for (idx, val) in updates {
            buf[idx] = val;
            known[idx] = true;
        }
    }

    // Smooth seams over masked pixels with 3 harmonic relaxation passes.
    let masked_indices: Vec<usize> = (0..total).filter(|&i| mask[i]).collect();
    for _ in 0..3 {
        for &idx in &masked_indices {
            let x = idx % w;
            let y = idx / w;
            let mut sum = [0.0f32; 3];
            let mut count = 0.0f32;
            for dy in -1isize..=1 {
                let ny = y as isize + dy;
                if ny < 0 || ny >= h as isize {
                    continue;
                }
                for dx in -1isize..=1 {
                    if dx == 0 && dy == 0 {
                        continue;
                    }
                    let nx = x as isize + dx;
                    if nx < 0 || nx >= w as isize {
                        continue;
                    }
                    let nidx = ny as usize * w + nx as usize;
                    sum[0] += buf[nidx][0];
                    sum[1] += buf[nidx][1];
                    sum[2] += buf[nidx][2];
                    count += 1.0;
                }
            }
            if count > 0.0 {
                buf[idx] = [sum[0] / count, sum[1] / count, sum[2] / count];
            }
        }
    }

    for &idx in &masked_indices {
        let base = idx * 3;
        rgb[base] = buf[idx][0].round().clamp(0.0, 255.0) as u8;
        rgb[base + 1] = buf[idx][1].round().clamp(0.0, 255.0) as u8;
        rgb[base + 2] = buf[idx][2].round().clamp(0.0, 255.0) as u8;
    }
}

/// Detect and remove Google Flow/Imagen bottom-right bright star watermark in-place.
///
/// Runs exact reverse alpha unblending for the visible 4-point Gemini sparkle first (preserving
/// invisible SynthID watermarks and native RGBA transparency). Only falls back to the legacy
/// dark-corner Telea inpaint when the image is opaque and the bottom-right corner is dark.
pub fn remove_image_watermark(image_path: &Path) -> Result<PathBuf, MediaError> {
    if !image_path.is_file() {
        return Ok(image_path.to_path_buf());
    }
    if crate::google_flow_logo::remove_google_flow_logo_file(image_path)? {
        return Ok(image_path.to_path_buf());
    }
    let decoded = image::open(image_path)?;
    if decoded.color().has_alpha() {
        let rgba = decoded.to_rgba8();
        let total = (rgba.width() * rgba.height()) as usize;
        if total > 0 {
            let trans = rgba.pixels().filter(|p| p[3] < 20).count();
            if (trans as f64 / total as f64) > 0.05 {
                return Ok(image_path.to_path_buf());
            }
        }
    }
    let mut rgb_img = decoded.to_rgb8();
    let w = rgb_img.width() as usize;
    let h = rgb_img.height() as usize;
    if w == 0 || h == 0 {
        return Ok(image_path.to_path_buf());
    }

    let delta_h = 30usize.max((h as f64 * 0.16) as usize).min(h);
    let delta_w = 30usize.max((w as f64 * 0.16) as usize).min(w);
    let y_start = h - delta_h;
    let x_start = w - delta_w;

    let mut lumas = Vec::with_capacity(delta_w * delta_h);
    let mut corner_mask = vec![false; delta_w * delta_h];
    let mut num_bright = 0usize;
    let raw = rgb_img.as_raw();
    for cy in 0..delta_h {
        for cx in 0..delta_w {
            let base = ((y_start + cy) * w + (x_start + cx)) * 3;
            let luma = 0.299 * raw[base] as f32
                + 0.587 * raw[base + 1] as f32
                + 0.114 * raw[base + 2] as f32;
            lumas.push(luma);
            if luma.round() as u8 > 70 {
                corner_mask[cy * delta_w + cx] = true;
                num_bright += 1;
            }
        }
    }

    // Never smear bright/snowy corners that lack a detected Google Flow star.
    if channel_median(&mut lumas) >= 55.0 {
        return Ok(image_path.to_path_buf());
    }

    let max_bright = ((delta_h * delta_w) as f64 * 0.4) as usize;
    if !(50..=max_bright).contains(&num_bright) {
        return Ok(image_path.to_path_buf());
    }

    let dilated_corner = dilate_mask(&corner_mask, delta_w, delta_h, ellipse_5x5_offsets(), 2);
    let mut full_mask = vec![false; w * h];
    for cy in 0..delta_h {
        for cx in 0..delta_w {
            if dilated_corner[cy * delta_w + cx] {
                full_mask[(y_start + cy) * w + (x_start + cx)] = true;
            }
        }
    }

    inpaint_rgb_telea(rgb_img.as_mut(), &full_mask, w, h);

    let format = ImageFormat::from_path(image_path).unwrap_or(ImageFormat::Png);
    let parent = image_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut tmp = NamedTempFile::new_in(parent)?;
    DynamicImage::ImageRgb8(rgb_img).write_to(&mut tmp, format)?;
    tmp.persist(image_path)
        .map_err(|e| MediaError::Io(e.error))?;
    Ok(image_path.to_path_buf())
}

fn load_bold_font_bytes() -> Result<Vec<u8>, MediaError> {
    let candidates = [
        r"C:\Windows\Fonts\segoeuib.ttf",
        r"C:\Windows\Fonts\bahnschrift.ttf",
        r"C:\Windows\Fonts\arialbd.ttf",
        r"C:\Windows\Fonts\calibrib.ttf",
        "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
        "/usr/share/fonts/truetype/liberation/LiberationSans-Bold.ttf",
    ];
    for candidate in candidates {
        let p = Path::new(candidate);
        if p.is_file() {
            return Ok(std::fs::read(p)?);
        }
    }
    Err(MediaError::Font(
        "No bold sans-serif TTF font found (checked segoeuib/bahnschrift/arialbd/calibrib)"
            .to_string(),
    ))
}

struct LineMask {
    mask: Vec<u8>,
    width: usize,
    height: usize,
    min_x: i32,
}

fn rasterize_line_mask(font: &FontRef<'_>, text: &str, size_px: f32) -> LineMask {
    let scale = PxScale::from(size_px);
    let scaled = font.as_scaled(scale);
    let mut caret_x = 0.0f32;
    let baseline_y = scaled.ascent();
    let mut prev_id = None;
    let mut placed = Vec::new();

    let mut min_x = i32::MAX;
    let mut min_y = i32::MAX;
    let mut max_x = i32::MIN;
    let mut max_y = i32::MIN;

    for ch in text.chars() {
        let id = scaled.glyph_id(ch);
        if let Some(prev) = prev_id {
            caret_x += scaled.kern(prev, id);
        }
        let glyph = id.with_scale_and_position(scale, ab_glyph::point(caret_x, baseline_y));
        caret_x += scaled.h_advance(id);
        prev_id = Some(id);

        if let Some(outlined) = scaled.outline_glyph(glyph) {
            let bounds = outlined.px_bounds();
            min_x = min_x.min(bounds.min.x.floor() as i32);
            min_y = min_y.min(bounds.min.y.floor() as i32);
            max_x = max_x.max(bounds.max.x.ceil() as i32);
            max_y = max_y.max(bounds.max.y.ceil() as i32);
            placed.push(outlined);
        }
    }

    if placed.is_empty() || max_x <= min_x || max_y <= min_y {
        return LineMask {
            mask: Vec::new(),
            width: 0,
            height: 0,
            min_x: 0,
        };
    }

    let w = (max_x - min_x) as usize;
    let h = (max_y - min_y) as usize;
    let mut mask = vec![0u8; w * h];
    for outlined in placed {
        let b = outlined.px_bounds();
        let ox = b.min.x.floor() as i32 - min_x;
        let oy = b.min.y.floor() as i32 - min_y;
        outlined.draw(|gx, gy, cov| {
            let px = ox + gx as i32;
            let py = oy + gy as i32;
            if px >= 0 && py >= 0 && (px as usize) < w && (py as usize) < h {
                let idx = py as usize * w + px as usize;
                let v = (cov.clamp(0.0, 1.0) * 255.0).round() as u8;
                if v > mask[idx] {
                    mask[idx] = v;
                }
            }
        });
    }

    LineMask {
        mask,
        width: w,
        height: h,
        min_x,
    }
}

fn measure_line_width(font: &FontRef<'_>, text: &str, size_px: f32, stroke_width: i32) -> i32 {
    let lm = rasterize_line_mask(font, text, size_px);
    if lm.width == 0 {
        0
    } else {
        lm.width as i32 + stroke_width * 2
    }
}

fn alpha_over(dst: &mut [u8], src_r: u8, src_g: u8, src_b: u8, src_a: u8) {
    if src_a == 0 {
        return;
    }
    let sa = src_a as f32 / 255.0;
    let da = dst[3] as f32 / 255.0;
    let out_a = sa + da * (1.0 - sa);
    if out_a <= 0.0 {
        dst[0] = 0;
        dst[1] = 0;
        dst[2] = 0;
        dst[3] = 0;
        return;
    }
    let inv = 1.0 / out_a;
    dst[0] = ((src_r as f32 * sa + dst[0] as f32 * da * (1.0 - sa)) * inv)
        .round()
        .clamp(0.0, 255.0) as u8;
    dst[1] = ((src_g as f32 * sa + dst[1] as f32 * da * (1.0 - sa)) * inv)
        .round()
        .clamp(0.0, 255.0) as u8;
    dst[2] = ((src_b as f32 * sa + dst[2] as f32 * da * (1.0 - sa)) * inv)
        .round()
        .clamp(0.0, 255.0) as u8;
    dst[3] = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
}

fn stamp_stroked_text(
    layer: &mut RgbaImage,
    lm: &LineMask,
    origin_x: i32,
    origin_y: i32,
    fill: [u8; 4],
    stroke: [u8; 4],
    stroke_radius: i32,
) {
    if lm.width == 0 || lm.height == 0 {
        return;
    }
    let lw = layer.width() as i32;
    let lh = layer.height() as i32;
    let r2 = stroke_radius * stroke_radius;

    // Collect circular brush offsets for smooth rounded stroke.
    let mut brush = Vec::new();
    for dy in -stroke_radius..=stroke_radius {
        for dx in -stroke_radius..=stroke_radius {
            if dx * dx + dy * dy <= r2 {
                brush.push((dx, dy));
            }
        }
    }

    // 1. Draw stroke mask into a small padded buffer so pixels blend once (no double-darkening).
    let pad = stroke_radius.max(0) as usize;
    let bw = lm.width + pad * 2;
    let bh = lm.height + pad * 2;
    let mut stroke_alpha = vec![0u8; bw * bh];
    for sy in 0..lm.height {
        for sx in 0..lm.width {
            let cov = lm.mask[sy * lm.width + sx];
            if cov == 0 {
                continue;
            }
            for &(dx, dy) in &brush {
                let bx = (sx as i32 + pad as i32 + dx) as usize;
                let by = (sy as i32 + pad as i32 + dy) as usize;
                let bi = by * bw + bx;
                if cov > stroke_alpha[bi] {
                    stroke_alpha[bi] = cov;
                }
            }
        }
    }

    let raw = layer.as_mut();
    for by in 0..bh {
        let py = origin_y + by as i32 - pad as i32;
        if py < 0 || py >= lh {
            continue;
        }
        for bx in 0..bw {
            let cov = stroke_alpha[by * bw + bx];
            if cov == 0 {
                continue;
            }
            let px = origin_x + bx as i32 - pad as i32;
            if px < 0 || px >= lw {
                continue;
            }
            let a = ((stroke[3] as u32 * cov as u32) / 255) as u8;
            let idx = (py as usize * lw as usize + px as usize) * 4;
            alpha_over(&mut raw[idx..idx + 4], stroke[0], stroke[1], stroke[2], a);
        }
    }

    // 2. Draw crisp text fill on top.
    for sy in 0..lm.height {
        let py = origin_y + sy as i32;
        if py < 0 || py >= lh {
            continue;
        }
        for sx in 0..lm.width {
            let cov = lm.mask[sy * lm.width + sx];
            if cov == 0 {
                continue;
            }
            let px = origin_x + sx as i32;
            if px < 0 || px >= lw {
                continue;
            }
            let a = ((fill[3] as u32 * cov as u32) / 255) as u8;
            let idx = (py as usize * lw as usize + px as usize) * 4;
            alpha_over(&mut raw[idx..idx + 4], fill[0], fill[1], fill[2], a);
        }
    }
}

fn gaussian_blur_rgba_alpha_layer(layer: &mut RgbaImage, sigma: f32) {
    let w = layer.width() as usize;
    let h = layer.height() as usize;
    let radius = (sigma * 2.0).ceil() as usize;
    let alpha_plane: Vec<u8> = layer.pixels().map(|p| p[3]).collect();
    let blurred = gaussian_blur_u8(&alpha_plane, w, h, sigma, radius);
    let raw = layer.as_mut();
    for (i, &a) in blurred.iter().enumerate() {
        raw[i * 4 + 3] = a;
    }
}

fn composite_rgba_onto(dst: &mut RgbaImage, src: &RgbaImage) {
    let dst_raw = dst.as_mut();
    let src_raw = src.as_raw();
    for i in (0..dst_raw.len()).step_by(4) {
        alpha_over(
            &mut dst_raw[i..i + 4],
            src_raw[i],
            src_raw[i + 1],
            src_raw[i + 2],
            src_raw[i + 3],
        );
    }
}

/// Compose a high-CTR 1280x720 (< 1.95 MB) YouTube thumbnail with Left-Text -> Right-Subject layout.
///
/// Mirrors `scripts/upload_youtube_episode.py::compose_thumbnail_with_hook`.
pub fn compose_thumbnail_with_hook(
    src_image: &Path,
    out_jpg: &Path,
    hook_lines: &[String],
    accent_line_index: usize,
) -> Result<PathBuf, MediaError> {
    if !src_image.is_file() {
        return Err(MediaError::InvalidInput(format!(
            "Source thumbnail image does not exist: {}",
            src_image.display()
        )));
    }
    let decoded = image::open(src_image)?.to_rgba8();
    let mut composed =
        image::imageops::resize(&decoded, THUMB_WIDTH, THUMB_HEIGHT, FilterType::Lanczos3);

    // Smooth left-side dark gradient vignette (x in 0..720).
    let raw_comp = composed.as_mut();
    for x in 0..720usize {
        let ratio = (1.0 - x as f64 / 720.0).max(0.0);
        let alpha = (205.0 * ratio.powf(1.35)) as u8;
        for y in 0..THUMB_HEIGHT as usize {
            let idx = (y * THUMB_WIDTH as usize + x) * 4;
            alpha_over(&mut raw_comp[idx..idx + 4], 4, 6, 10, alpha);
        }
    }

    if !hook_lines.is_empty() {
        let font_bytes = load_bold_font_bytes()?;
        let font = FontRef::try_from_slice(&font_bytes)
            .map_err(|err| MediaError::Font(format!("Failed to parse bold TTF font: {err}")))?;

        let left_margin = 58i32;
        let max_text_width = 585i32;
        let stroke_w = 3i32;

        let mut masks: Vec<LineMask> = Vec::with_capacity(hook_lines.len());
        let mut heights: Vec<i32> = Vec::with_capacity(hook_lines.len());

        for (idx, line) in hook_lines.iter().enumerate() {
            let mut target_size = if idx == accent_line_index {
                94.0f32
            } else {
                82.0f32
            };
            while target_size > 46.0 {
                if measure_line_width(&font, line, target_size, stroke_w) <= max_text_width {
                    break;
                }
                target_size -= 6.0;
            }
            let lm = rasterize_line_mask(&font, line, target_size);
            let h = lm.height as i32 + stroke_w * 2;
            heights.push(h);
            masks.push(lm);
        }

        let line_gap = 22i32;
        let total_h: i32 =
            heights.iter().sum::<i32>() + line_gap * (heights.len().saturating_sub(1) as i32);
        let mut y_cursor = 72i32.max((THUMB_HEIGHT as i32 - total_h) / 2 - 20);

        let mut shadow_layer = RgbaImage::from_pixel(THUMB_WIDTH, THUMB_HEIGHT, Rgba([0, 0, 0, 0]));
        let mut text_layer = RgbaImage::from_pixel(THUMB_WIDTH, THUMB_HEIGHT, Rgba([0, 0, 0, 0]));

        for (idx, (lm, th)) in masks.iter().zip(heights.iter()).enumerate() {
            let ox = left_margin + lm.min_x;
            let oy = y_cursor + stroke_w;
            stamp_stroked_text(
                &mut shadow_layer,
                lm,
                ox + 5,
                oy + 7,
                [0, 0, 0, 240],
                [0, 0, 0, 240],
                8,
            );
            let fill = if idx == accent_line_index {
                [232, 46, 38, 255] // eerie blood-crimson accent
            } else {
                [244, 240, 232, 255] // stark off-white
            };
            stamp_stroked_text(
                &mut text_layer,
                lm,
                ox,
                oy,
                fill,
                [8, 10, 14, 255],
                stroke_w,
            );
            y_cursor += th + line_gap;
        }

        gaussian_blur_rgba_alpha_layer(&mut shadow_layer, 8.0);
        composite_rgba_onto(&mut composed, &shadow_layer);
        composite_rgba_onto(&mut composed, &text_layer);
    }

    let rgb = DynamicImage::ImageRgba8(composed).to_rgb8();
    if let Some(parent) = out_jpg.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }

    let mut last_bytes = Vec::new();
    for quality in [92u8, 86, 80, 72] {
        let mut buf = Cursor::new(Vec::new());
        let mut encoder = JpegEncoder::new_with_quality(&mut buf, quality);
        encoder.encode(
            rgb.as_raw(),
            rgb.width(),
            rgb.height(),
            ColorType::Rgb8.into(),
        )?;
        let bytes = buf.into_inner();
        let fits = bytes.len() < THUMB_MAX_BYTES;
        last_bytes = bytes;
        if fits {
            break;
        }
    }
    std::fs::write(out_jpg, &last_bytes)?;
    Ok(out_jpg.to_path_buf())
}
