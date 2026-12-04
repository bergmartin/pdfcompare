use std::collections::VecDeque;
use std::path::Path;

use image::{Rgba, RgbaImage};

use crate::pdf_backend::AppError;
use crate::report::{round_f64, BoundingBox, PixelAlignment, PixelDiffSummary};
use crate::rules::{build_pixel_exclusion_mask, ResolvedZonePx};
use crate::text_diff::{fill_rect_alpha, stroke_rect, write_deterministic_png};

/// Configuration for pixel-to-pixel comparison.
#[derive(Debug, Clone, Copy)]
pub struct PixelDiffConfig {
    pub dpi: u32,
    pub threshold: u8,
}

impl Default for PixelDiffConfig {
    fn default() -> Self {
        Self {
            dpi: 150,
            threshold: 24,
        }
    }
}

/// Output of pixel-to-pixel diffing (including aligned generated image for optional diff PNG).
pub struct PixelDiffOutcome {
    pub summary: PixelDiffSummary,
    pub aligned_generated: RgbaImage,
    pub changed_mask: Vec<u8>,
    pub excluded_changed_pixels: u64,
}

#[derive(Clone, Copy)]
struct LumaPlane<'a> {
    data: &'a [u8],
    width: u32,
    height: u32,
}

/// Convert an RGBA image deterministically to an 8-bit grayscale buffer.
fn rgba_to_luma(img: &RgbaImage) -> Vec<u8> {
    let raw = img.as_raw();
    let mut luma = Vec::with_capacity((img.width() as usize) * (img.height() as usize));
    for px in raw.as_chunks::<4>().0 {
        let y =
            (77u32 * u32::from(px[0]) + 150u32 * u32::from(px[1]) + 29u32 * u32::from(px[2])) >> 8;
        luma.push(y as u8);
    }
    luma
}

/// Deterministic box-average downscaler to bound alignment search cost.
fn downsample_luma(src: &[u8], w: u32, h: u32, max_dim: u32) -> (Vec<u8>, u32, u32, f64) {
    let cur_max = w.max(h);
    if cur_max <= max_dim {
        return (src.to_vec(), w, h, 1.0);
    }
    let scale = (cur_max as f64) / (max_dim as f64);
    let dw = ((w as f64 / scale).round() as u32).max(1);
    let dh = ((h as f64 / scale).round() as u32).max(1);
    let mut dst = vec![255u8; (dw as usize) * (dh as usize)];

    let w_us = w as usize;
    let h_us = h as usize;
    let dw_us = dw as usize;
    let dh_us = dh as usize;

    for ty in 0..dh_us {
        let y0 = (ty * h_us) / dh_us;
        let y1 = (((ty + 1) * h_us) / dh_us).max(y0 + 1).min(h_us);
        for tx in 0..dw_us {
            let x0 = (tx * w_us) / dw_us;
            let x1 = (((tx + 1) * w_us) / dw_us).max(x0 + 1).min(w_us);
            let mut sum = 0u64;
            let mut cnt = 0u64;
            for y in y0..y1 {
                let row = y * w_us;
                for x in x0..x1 {
                    sum += u64::from(src[row + x]);
                    cnt += 1;
                }
            }
            dst[ty * dw_us + tx] = sum.checked_div(cnt).unwrap_or(255) as u8;
        }
    }
    (dst, dw, dh, scale)
}

#[inline]
fn sample_luma_bilinear(buf: &[u8], w: u32, h: u32, x: f64, y: f64) -> f64 {
    if x < 0.0 || y < 0.0 || x >= (w as f64) - 1.0 || y >= (h as f64) - 1.0 {
        return 255.0;
    }
    let x0 = x.floor() as usize;
    let y0 = y.floor() as usize;
    let fx = x - (x0 as f64);
    let fy = y - (y0 as f64);
    let w_us = w as usize;
    let p00 = f64::from(buf[y0 * w_us + x0]);
    let p10 = f64::from(buf[y0 * w_us + x0 + 1]);
    let p01 = f64::from(buf[(y0 + 1) * w_us + x0]);
    let p11 = f64::from(buf[(y0 + 1) * w_us + x0 + 1]);
    let top = p00 + fx * (p10 - p00);
    let bot = p01 + fx * (p11 - p01);
    top + fy * (bot - top)
}

/// Evaluate mean absolute luma difference under integer translation `(dx, dy)` on the overlap interior.
fn eval_shift_sad(
    base: LumaPlane<'_>,
    gen_plane: LumaPlane<'_>,
    dx: i32,
    dy: i32,
    stride: usize,
) -> f64 {
    let bx0 = 0i32.max(-dx);
    let by0 = 0i32.max(-dy);
    let bx1 = (base.width as i32).min((gen_plane.width as i32) - dx);
    let by1 = (base.height as i32).min((gen_plane.height as i32) - dy);
    if bx1 <= bx0 || by1 <= by0 {
        return 255.0;
    }

    let mut sum = 0u64;
    let mut cnt = 0u64;
    let bw_us = base.width as usize;
    let gw_us = gen_plane.width as usize;

    let mut y = by0;
    while y < by1 {
        let gy = (y + dy) as usize;
        let row_b = (y as usize) * bw_us;
        let row_g = gy * gw_us;
        let mut x = bx0;
        while x < bx1 {
            let gx = (x + dx) as usize;
            sum += u64::from(base.data[row_b + (x as usize)].abs_diff(gen_plane.data[row_g + gx]));
            cnt += 1;
            x += stride as i32;
        }
        y += stride as i32;
    }
    if cnt == 0 {
        255.0
    } else {
        (sum as f64) / (cnt as f64)
    }
}

/// Evaluate normalized SAD when rotating `gen_plane` around its center by `angle_deg` and shifting `(dx, dy)`.
fn eval_rot_shift_sad(
    base: LumaPlane<'_>,
    gen_plane: LumaPlane<'_>,
    dx: f64,
    dy: f64,
    angle_deg: f64,
    stride: usize,
) -> f64 {
    let rad = angle_deg.to_radians();
    let cos_a = rad.cos();
    let sin_a = rad.sin();
    let cx = (gen_plane.width as f64) * 0.5;
    let cy = (gen_plane.height as f64) * 0.5;

    let margin_x = (base.width as i32 / 10).max(2);
    let margin_y = (base.height as i32 / 10).max(2);
    let x0 = margin_x;
    let y0 = margin_y;
    let x1 = (base.width as i32 - margin_x).max(x0 + 1);
    let y1 = (base.height as i32 - margin_y).max(y0 + 1);

    let mut sum = 0.0f64;
    let mut cnt = 0u64;
    let bw_us = base.width as usize;

    let mut y = y0;
    while y < y1 {
        let row_b = (y as usize) * bw_us;
        let gy_base = f64::from(y) + dy - cy;
        let mut x = x0;
        while x < x1 {
            let gx_base = f64::from(x) + dx - cx;
            // Inverse rotation to look up source pixel in generated image
            let sx = cx + gx_base * cos_a + gy_base * sin_a;
            let sy = cy - gx_base * sin_a + gy_base * cos_a;
            let gv =
                sample_luma_bilinear(gen_plane.data, gen_plane.width, gen_plane.height, sx, sy);
            let bv = f64::from(base.data[row_b + (x as usize)]);
            sum += (bv - gv).abs();
            cnt += 1;
            x += stride as i32;
        }
        y += stride as i32;
    }

    if cnt == 0 {
        255.0
    } else {
        sum / (cnt as f64)
    }
}

fn mask_luma_zones_white(luma: &mut [u8], w: u32, h: u32, zones: &[ResolvedZonePx]) {
    if zones.is_empty() || w == 0 || h == 0 {
        return;
    }
    let w_us = w as usize;
    for z in zones {
        let x0 = z.x0.min(w);
        let x1 = z.x1.min(w);
        let y0 = z.y0.min(h);
        let y1 = z.y1.min(h);
        for y in y0..y1 {
            let row = (y as usize) * w_us;
            luma[row + (x0 as usize)..row + (x1 as usize)].fill(255);
        }
    }
}

/// Estimate sub-page scan alignment `(dx, dy, rotation_deg)` between baseline and generated images.
///
/// Only accepts non-zero rotation or shift when it improves SAD by at least 5% over `(0, 0, 0.0)`
/// so genuine content differences do not cause spurious misalignment.
pub fn estimate_alignment(base_img: &RgbaImage, gen_img: &RgbaImage, dpi: u32) -> PixelAlignment {
    estimate_alignment_with_exclusions(base_img, gen_img, dpi, &[])
}

/// Estimate sub-page scan alignment while ignoring pixels inside `excluded_zones`.
pub fn estimate_alignment_with_exclusions(
    base_img: &RgbaImage,
    gen_img: &RgbaImage,
    dpi: u32,
    excluded_zones: &[ResolvedZonePx],
) -> PixelAlignment {
    let bw = base_img.width();
    let bh = base_img.height();
    let gw = gen_img.width();
    let gh = gen_img.height();

    let mut base_luma = rgba_to_luma(base_img);
    let mut gen_luma = rgba_to_luma(gen_img);
    mask_luma_zones_white(&mut base_luma, bw, bh, excluded_zones);
    mask_luma_zones_white(&mut gen_luma, gw, gh, excluded_zones);
    let base_full = LumaPlane {
        data: &base_luma,
        width: bw,
        height: bh,
    };
    let gen_full = LumaPlane {
        data: &gen_luma,
        width: gw,
        height: gh,
    };

    // Fast early exit on identical or near-identical digital renders
    let zero_sad_full = eval_shift_sad(base_full, gen_full, 0, 0, 4);
    if zero_sad_full < 0.5 {
        return PixelAlignment {
            dx: 0,
            dy: 0,
            rotation_deg: 0.0,
        };
    }

    let (b_small, bsw, bsh, scale) = downsample_luma(&base_luma, bw, bh, 256);
    let (g_small, gsw, gsh, _) = downsample_luma(&gen_luma, gw, gh, 256);
    let base_sm = LumaPlane {
        data: &b_small,
        width: bsw,
        height: bsh,
    };
    let gen_sm = LumaPlane {
        data: &g_small,
        width: gsw,
        height: gsh,
    };

    let max_shift_full = (((dpi as f64) / 150.0) * 20.0).round().clamp(12.0, 40.0);
    let max_shift_small = (max_shift_full / scale).ceil().clamp(3.0, 14.0) as i32;

    // 1. Coarse translation search at angle = 0.0 on downscaled images
    let mut best_sx = 0i32;
    let mut best_sy = 0i32;
    let mut best_shift_sad = eval_shift_sad(base_sm, gen_sm, 0, 0, 1);

    for dy in -max_shift_small..=max_shift_small {
        for dx in -max_shift_small..=max_shift_small {
            if dx == 0 && dy == 0 {
                continue;
            }
            let sad = eval_shift_sad(base_sm, gen_sm, dx, dy, 1);
            if sad < best_shift_sad {
                best_shift_sad = sad;
                best_sx = dx;
                best_sy = dy;
            }
        }
    }

    // 2. Rotation search centered at the best coarse translation `(best_sx, best_sy)`
    let zero_rot_sad_small = eval_rot_shift_sad(
        base_sm,
        gen_sm,
        f64::from(best_sx),
        f64::from(best_sy),
        0.0,
        1,
    );

    let mut best_angle = 0.0f64;
    let mut best_angle_sad = zero_rot_sad_small;

    for step in -4..=4 {
        if step == 0 {
            continue;
        }
        let angle = (step as f64) * 0.5;
        let sad = eval_rot_shift_sad(
            base_sm,
            gen_sm,
            f64::from(best_sx),
            f64::from(best_sy),
            angle,
            1,
        );
        if sad < best_angle_sad {
            best_angle_sad = sad;
            best_angle = angle;
        }
    }

    // Refine angle in 0.1 degree steps around best coarse angle
    if best_angle != 0.0 {
        let center = best_angle;
        for d in -4..=4 {
            let angle = center + (d as f64) * 0.1;
            let sad = eval_rot_shift_sad(
                base_sm,
                gen_sm,
                f64::from(best_sx),
                f64::from(best_sy),
                angle,
                1,
            );
            if sad < best_angle_sad {
                best_angle_sad = sad;
                best_angle = angle;
            }
        }
    }

    // Require >= 5% improvement over zero-rotation at `(best_sx, best_sy)` to accept rotation
    let accepted_angle = if best_angle_sad < zero_rot_sad_small * 0.95 {
        round_f64(best_angle, 2)
    } else {
        0.0
    };

    // 3. Full-resolution refinement around coarse optimum
    let est_dx = ((best_sx as f64) * scale).round() as i32;
    let est_dy = ((best_sy as f64) * scale).round() as i32;
    let refine_r = (scale.ceil() as i32 + 2).clamp(3, 6);
    let refine_stride = if (bw as u64) * (bh as u64) <= 250_000 {
        1
    } else {
        2
    };

    let mut best_dx = 0i32;
    let mut best_dy = 0i32;
    let mut best_full_sad = if accepted_angle == 0.0 {
        eval_shift_sad(base_full, gen_full, 0, 0, refine_stride)
    } else {
        eval_rot_shift_sad(base_full, gen_full, 0.0, 0.0, accepted_angle, refine_stride)
    };

    for dy in (est_dy - refine_r)..=(est_dy + refine_r) {
        for dx in (est_dx - refine_r)..=(est_dx + refine_r) {
            let sad = if accepted_angle == 0.0 {
                eval_shift_sad(base_full, gen_full, dx, dy, refine_stride)
            } else {
                eval_rot_shift_sad(
                    base_full,
                    gen_full,
                    f64::from(dx),
                    f64::from(dy),
                    accepted_angle,
                    refine_stride,
                )
            };
            if sad < best_full_sad {
                best_full_sad = sad;
                best_dx = dx;
                best_dy = dy;
            }
        }
    }

    // Final exact stride=1 verification so sub-sampling aliasing can never cause false shifts
    let exact_zero_sad = eval_shift_sad(base_full, gen_full, 0, 0, 1);
    let exact_best_sad = if accepted_angle == 0.0 {
        eval_shift_sad(base_full, gen_full, best_dx, best_dy, 1)
    } else {
        eval_rot_shift_sad(
            base_full,
            gen_full,
            f64::from(best_dx),
            f64::from(best_dy),
            accepted_angle,
            1,
        )
    };

    if exact_best_sad >= exact_zero_sad * 0.95 {
        PixelAlignment {
            dx: 0,
            dy: 0,
            rotation_deg: 0.0,
        }
    } else {
        PixelAlignment {
            dx: best_dx,
            dy: best_dy,
            rotation_deg: accepted_angle,
        }
    }
}

/// Apply `(dx, dy, rotation_deg)` to `gen_img` into the coordinate frame of `base_w x base_h`
/// and return `(aligned_image, [ox0, oy0, ox1, oy1])` valid overlap rectangle.
pub fn apply_alignment(
    base_w: u32,
    base_h: u32,
    gen_img: &RgbaImage,
    align: PixelAlignment,
) -> (RgbaImage, [u32; 4]) {
    let gw = gen_img.width();
    let gh = gen_img.height();

    if align.dx == 0
        && align.dy == 0
        && align.rotation_deg.abs() < 0.05
        && base_w == gw
        && base_h == gh
    {
        return (gen_img.clone(), [0, 0, base_w, base_h]);
    }

    let mut out = RgbaImage::from_pixel(base_w, base_h, Rgba([255, 255, 255, 255]));

    if align.rotation_deg.abs() < 0.05 {
        let ox0 = 0i32.max(-align.dx) as u32;
        let oy0 = 0i32.max(-align.dy) as u32;
        let ox1 = (base_w as i32).min((gw as i32) - align.dx).max(0) as u32;
        let oy1 = (base_h as i32).min((gh as i32) - align.dy).max(0) as u32;

        if ox1 > ox0 && oy1 > oy0 {
            for y in oy0..oy1 {
                let gy = (y as i32 + align.dy) as u32;
                for x in ox0..ox1 {
                    let gx = (x as i32 + align.dx) as u32;
                    out.put_pixel(x, y, *gen_img.get_pixel(gx, gy));
                }
            }
        }
        return (out, [ox0, oy0, ox1, oy1]);
    }

    let rad = align.rotation_deg.to_radians();
    let cos_a = rad.cos();
    let sin_a = rad.sin();
    let cx = (gw as f64) * 0.5;
    let cy = (gh as f64) * 0.5;
    let g_raw = gen_img.as_raw();
    let gw_us = gw as usize;

    let margin_x =
        (align.dx.unsigned_abs() + ((base_h as f64) * rad.sin().abs()).ceil() as u32 + 2)
            .min(base_w / 4);
    let margin_y =
        (align.dy.unsigned_abs() + ((base_w as f64) * rad.sin().abs()).ceil() as u32 + 2)
            .min(base_h / 4);

    let ox0 = margin_x;
    let oy0 = margin_y;
    let ox1 = base_w.saturating_sub(margin_x).max(ox0);
    let oy1 = base_h.saturating_sub(margin_y).max(oy0);

    for y in 0..base_h {
        let gy_base = f64::from(y) + f64::from(align.dy) - cy;
        for x in 0..base_w {
            let gx_base = f64::from(x) + f64::from(align.dx) - cx;
            let sx = cx + gx_base * cos_a + gy_base * sin_a;
            let sy = cy - gx_base * sin_a + gy_base * cos_a;
            if sx >= 0.0 && sy >= 0.0 && sx < (gw as f64) - 1.0 && sy < (gh as f64) - 1.0 {
                let x0 = sx.floor() as usize;
                let y0 = sy.floor() as usize;
                let fx = sx - (x0 as f64);
                let fy = sy - (y0 as f64);
                let mut rgb = [0u8; 3];
                for (c_idx, out_c) in rgb.iter_mut().enumerate() {
                    let i00 = (y0 * gw_us + x0) * 4 + c_idx;
                    let i10 = (y0 * gw_us + x0 + 1) * 4 + c_idx;
                    let i01 = ((y0 + 1) * gw_us + x0) * 4 + c_idx;
                    let i11 = ((y0 + 1) * gw_us + x0 + 1) * 4 + c_idx;
                    let p00 = f64::from(g_raw[i00]);
                    let p10 = f64::from(g_raw[i10]);
                    let p01 = f64::from(g_raw[i01]);
                    let p11 = f64::from(g_raw[i11]);
                    let top = p00 + fx * (p10 - p00);
                    let bot = p01 + fx * (p11 - p01);
                    let v = (top + fy * (bot - top)).round().clamp(0.0, 255.0) as u8;
                    *out_c = v;
                }
                out.put_pixel(x, y, Rgba([rgb[0], rgb[1], rgb[2], 255]));
            }
        }
    }

    (out, [ox0, oy0, ox1, oy1])
}

#[derive(Clone, Copy)]
struct CellBounds {
    active: bool,
    min_x: u32,
    min_y: u32,
    max_x: u32,
    max_y: u32,
}

impl Default for CellBounds {
    fn default() -> Self {
        Self {
            active: false,
            min_x: u32::MAX,
            min_y: u32::MAX,
            max_x: 0,
            max_y: 0,
        }
    }
}

/// Align, threshold, and compute pixel differences + grouped bounding boxes.
pub fn diff_images(
    base_img: &RgbaImage,
    gen_img: &RgbaImage,
    cfg: &PixelDiffConfig,
) -> PixelDiffOutcome {
    diff_images_with_exclusions(base_img, gen_img, cfg, &[])
}

/// Align, threshold, and compute pixel differences + grouped bounding boxes while ignoring `excluded_zones`.
pub fn diff_images_with_exclusions(
    base_img: &RgbaImage,
    gen_img: &RgbaImage,
    cfg: &PixelDiffConfig,
    excluded_zones: &[ResolvedZonePx],
) -> PixelDiffOutcome {
    let w = base_img.width();
    let h = base_img.height();

    let alignment = estimate_alignment_with_exclusions(base_img, gen_img, cfg.dpi, excluded_zones);
    let (aligned_generated, [ox0, oy0, ox1, oy1]) = apply_alignment(w, h, gen_img, alignment);

    let cell_size = (cfg.dpi / 18).clamp(8, 16);
    let grid_w = (w.div_ceil(cell_size)).max(1) as usize;
    let grid_h = (h.div_ceil(cell_size)).max(1) as usize;
    let mut cells = vec![CellBounds::default(); grid_w * grid_h];

    let excluded_mask = build_pixel_exclusion_mask(w, h, excluded_zones);
    let mut total_pixels = 0u64;
    let mut changed_pixels = 0u64;
    let mut excluded_changed_pixels = 0u64;
    let mut changed_mask = vec![0u8; (w as usize) * (h as usize)];

    let b_raw = base_img.as_raw();
    let g_raw = aligned_generated.as_raw();
    let w_us = w as usize;
    let threshold = cfg.threshold;

    for y in oy0..oy1 {
        let cy = (y / cell_size) as usize;
        let row = (y as usize) * w_us;
        for x in ox0..ox1 {
            let px_pos = row + (x as usize);
            let idx = px_pos * 4;
            let dr = b_raw[idx].abs_diff(g_raw[idx]);
            let dg = b_raw[idx + 1].abs_diff(g_raw[idx + 1]);
            let db = b_raw[idx + 2].abs_diff(g_raw[idx + 2]);
            let max_diff = dr.max(dg).max(db);
            if excluded_mask.as_ref().is_some_and(|m| m[px_pos] != 0) {
                if max_diff > threshold {
                    excluded_changed_pixels += 1;
                }
                continue;
            }
            total_pixels += 1;
            if max_diff > threshold {
                changed_pixels += 1;
                changed_mask[px_pos] = 1;
                let cx = (x / cell_size) as usize;
                let cell = &mut cells[cy * grid_w + cx];
                cell.active = true;
                if x < cell.min_x {
                    cell.min_x = x;
                }
                if y < cell.min_y {
                    cell.min_y = y;
                }
                if x + 1 > cell.max_x {
                    cell.max_x = x + 1;
                }
                if y + 1 > cell.max_y {
                    cell.max_y = y + 1;
                }
            }
        }
    }

    let diff_boxes = if changed_pixels == 0 {
        Vec::new()
    } else {
        // Dilate active grid cells by 1 in 8-neighborhood to merge nearby diffs cleanly.
        let mut dilated = vec![false; grid_w * grid_h];
        for cy in 0..grid_h {
            for cx in 0..grid_w {
                if cells[cy * grid_w + cx].active {
                    for dy in -1isize..=1 {
                        for dx in -1isize..=1 {
                            let ny = (cy as isize) + dy;
                            let nx = (cx as isize) + dx;
                            if ny >= 0
                                && nx >= 0
                                && (ny as usize) < grid_h
                                && (nx as usize) < grid_w
                            {
                                dilated[(ny as usize) * grid_w + (nx as usize)] = true;
                            }
                        }
                    }
                }
            }
        }

        // Deterministic BFS 8-connected components over dilated grid
        let mut visited = vec![false; grid_w * grid_h];
        let mut boxes = Vec::new();
        let mut queue = VecDeque::new();

        for sy in 0..grid_h {
            for sx in 0..grid_w {
                let start = sy * grid_w + sx;
                if !dilated[start] || visited[start] {
                    continue;
                }
                visited[start] = true;
                queue.push_back((sx, sy));

                let mut min_x = u32::MAX;
                let mut min_y = u32::MAX;
                let mut max_x = 0u32;
                let mut max_y = 0u32;
                let mut any_original = false;

                while let Some((cx, cy)) = queue.pop_front() {
                    let c = cells[cy * grid_w + cx];
                    if c.active {
                        any_original = true;
                        min_x = min_x.min(c.min_x);
                        min_y = min_y.min(c.min_y);
                        max_x = max_x.max(c.max_x);
                        max_y = max_y.max(c.max_y);
                    }
                    for dy in -1isize..=1 {
                        for dx in -1isize..=1 {
                            if dx == 0 && dy == 0 {
                                continue;
                            }
                            let ny = (cy as isize) + dy;
                            let nx = (cx as isize) + dx;
                            if ny >= 0
                                && nx >= 0
                                && (ny as usize) < grid_h
                                && (nx as usize) < grid_w
                            {
                                let nidx = (ny as usize) * grid_w + (nx as usize);
                                if dilated[nidx] && !visited[nidx] {
                                    visited[nidx] = true;
                                    queue.push_back((nx as usize, ny as usize));
                                }
                            }
                        }
                    }
                }

                if any_original && max_x > min_x && max_y > min_y {
                    boxes.push(BoundingBox::new(
                        min_x as f32,
                        min_y as f32,
                        max_x as f32,
                        max_y as f32,
                    ));
                }
            }
        }

        boxes.sort_by(|a, b| {
            a.y0.total_cmp(&b.y0)
                .then_with(|| a.x0.total_cmp(&b.x0))
                .then_with(|| a.y1.total_cmp(&b.y1))
                .then_with(|| a.x1.total_cmp(&b.x1))
        });
        boxes
    };

    let changed_pixel_ratio = if total_pixels == 0 {
        0.0
    } else {
        round_f64((changed_pixels as f64) / (total_pixels as f64), 6)
    };

    let summary = PixelDiffSummary {
        coordinate_space: "top_left_pixels".to_string(),
        dpi: cfg.dpi,
        threshold: cfg.threshold,
        width: w,
        height: h,
        alignment,
        changed_pixels,
        total_pixels,
        changed_pixel_ratio,
        diff_boxes,
    };

    PixelDiffOutcome {
        summary,
        aligned_generated,
        changed_mask,
        excluded_changed_pixels,
    }
}

/// Render a deterministic side-by-side PNG showing baseline vs aligned generated page
/// with excluded-zone shading, magenta pixel diff overlay, and grouped red bounding boxes.
pub fn render_pixel_diff_image(
    base_img: &RgbaImage,
    outcome: &PixelDiffOutcome,
    excluded_zones: &[ResolvedZonePx],
    out_path: &Path,
) -> Result<(), AppError> {
    let w = base_img.width();
    let h = base_img.height();
    let divider_w = 4u32;
    let total_w = w * 2 + divider_w;
    let mut canvas = RgbaImage::from_pixel(total_w, h, Rgba([255, 255, 255, 255]));

    for y in 0..h {
        for x in 0..w {
            canvas.put_pixel(x, y, *base_img.get_pixel(x, y));
        }
    }
    for y in 0..h {
        for x in w..w + divider_w {
            canvas.put_pixel(x, y, Rgba([180, 180, 180, 255]));
        }
    }

    let right_off = w + divider_w;
    let w_us = w as usize;
    for y in 0..h {
        let row = (y as usize) * w_us;
        for x in 0..w {
            let mut px = *outcome.aligned_generated.get_pixel(x, y);
            if outcome.changed_mask[row + (x as usize)] != 0 {
                // Blend bright magenta-red tint onto changed pixels
                px[0] = ((u16::from(px[0]) * 110 + 235 * 145) / 255) as u8;
                px[1] = ((u16::from(px[1]) * 110 + 30 * 145) / 255) as u8;
                px[2] = ((u16::from(px[2]) * 110 + 130 * 145) / 255) as u8;
                px[3] = 255;
            }
            canvas.put_pixel(right_off + x, y, px);
        }
    }

    let excl_fill = Rgba([120, 130, 145, 55]);
    let excl_border = Rgba([100, 110, 125, 200]);
    for z in excluded_zones {
        let x0 = z.x0.min(w);
        let y0 = z.y0.min(h);
        let x1 = z.x1.min(w);
        let y1 = z.y1.min(h);
        fill_rect_alpha(&mut canvas, x0, y0, x1, y1, excl_fill);
        stroke_rect(&mut canvas, x0, y0, x1, y1, 1, excl_border);
        fill_rect_alpha(
            &mut canvas,
            right_off + x0,
            y0,
            right_off + x1,
            y1,
            excl_fill,
        );
        stroke_rect(
            &mut canvas,
            right_off + x0,
            y0,
            right_off + x1,
            y1,
            1,
            excl_border,
        );
    }

    let red_border = Rgba([220, 30, 30, 255]);
    for bb in &outcome.summary.diff_boxes {
        let x0 = (bb.x0.floor() as i32 - 2).max(0) as u32;
        let y0 = (bb.y0.floor() as i32 - 2).max(0) as u32;
        let x1 = (bb.x1.ceil() as u32 + 2).min(w);
        let y1 = (bb.y1.ceil() as u32 + 2).min(h);
        stroke_rect(&mut canvas, x0, y0, x1, y1, 2, red_border);
        stroke_rect(
            &mut canvas,
            right_off + x0,
            y0,
            right_off + x1,
            y1,
            2,
            red_border,
        );
    }

    write_deterministic_png(&canvas, out_path)
}

/// Render a deterministic visual artifact for an unmatched inserted or deleted page.
pub fn render_unmatched_page_image(
    page_img: &RgbaImage,
    is_inserted: bool,
    out_path: &Path,
) -> Result<(), AppError> {
    let mut canvas = page_img.clone();
    let (fill, border) = if is_inserted {
        (Rgba([46, 184, 92, 55]), Rgba([20, 140, 60, 255]))
    } else {
        (Rgba([235, 64, 52, 55]), Rgba([200, 30, 20, 255]))
    };
    let w = canvas.width();
    let h = canvas.height();
    fill_rect_alpha(&mut canvas, 0, 0, w, h, fill);
    stroke_rect(&mut canvas, 0, 0, w, h, 4, border);
    write_deterministic_png(&canvas, out_path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn draw_box(img: &mut RgbaImage, x0: u32, y0: u32, x1: u32, y1: u32, color: Rgba<u8>) {
        for y in y0..y1.min(img.height()) {
            for x in x0..x1.min(img.width()) {
                img.put_pixel(x, y, color);
            }
        }
    }

    #[test]
    fn test_pixel_diff_threshold_and_bbox_grouping() {
        let mut base = RgbaImage::from_pixel(300, 300, Rgba([255, 255, 255, 255]));
        draw_box(&mut base, 40, 40, 120, 90, Rgba([20, 20, 20, 255]));

        // Sub-threshold change (delta 15 <= 24)
        let mut gen_sub = base.clone();
        draw_box(&mut gen_sub, 180, 180, 220, 220, Rgba([240, 240, 240, 255]));
        let cfg = PixelDiffConfig::default();
        let sub_out = diff_images(&base, &gen_sub, &cfg);
        assert_eq!(sub_out.summary.changed_pixels, 0);
        assert!(sub_out.summary.diff_boxes.is_empty());

        // Above-threshold change (delta 200 > 24)
        let mut gen_chg = base.clone();
        draw_box(&mut gen_chg, 180, 180, 210, 210, Rgba([55, 55, 55, 255]));
        let chg_out = diff_images(&base, &gen_chg, &cfg);
        assert_eq!(chg_out.summary.changed_pixels, 900);
        assert_eq!(chg_out.summary.diff_boxes.len(), 1);
        let bb = chg_out.summary.diff_boxes[0];
        assert_eq!(bb, BoundingBox::new(180.0, 180.0, 210.0, 210.0));
    }

    #[test]
    fn test_pixel_alignment_recovers_scan_shift() {
        let mut base = RgbaImage::from_pixel(320, 320, Rgba([255, 255, 255, 255]));
        draw_box(&mut base, 60, 60, 160, 120, Rgba([0, 0, 0, 255]));
        draw_box(&mut base, 90, 170, 230, 230, Rgba([30, 30, 30, 255]));

        // Shift generated content by (+6, -5) relative to base
        let mut shifted = RgbaImage::from_pixel(320, 320, Rgba([255, 255, 255, 255]));
        draw_box(&mut shifted, 66, 55, 166, 115, Rgba([0, 0, 0, 255]));
        draw_box(&mut shifted, 96, 165, 236, 225, Rgba([30, 30, 30, 255]));

        let cfg = PixelDiffConfig::default();
        let out = diff_images(&base, &shifted, &cfg);
        assert_eq!(out.summary.alignment.dx, 6);
        assert_eq!(out.summary.alignment.dy, -5);
        assert_eq!(out.summary.changed_pixels, 0);
        assert_eq!(out.summary.changed_pixel_ratio, 0.0);
    }

    #[test]
    fn test_pixel_diff_excludes_zones_and_prevents_alignment_skew() {
        let mut base = RgbaImage::from_pixel(300, 300, Rgba([255, 255, 255, 255]));
        // Draw static anchor content outside exclusion zone
        draw_box(&mut base, 30, 150, 90, 210, Rgba([20, 20, 20, 255]));
        // Draw dynamic block inside exclusion zone [180..270, 20..70)
        draw_box(&mut base, 190, 25, 250, 60, Rgba([10, 10, 10, 255]));

        let mut gen = base.clone();
        // Shift dynamic block heavily inside the excluded zone
        draw_box(&mut gen, 190, 25, 250, 60, Rgba([255, 255, 255, 255]));
        draw_box(&mut gen, 200, 30, 265, 65, Rgba([0, 0, 0, 255]));

        let zones = vec![ResolvedZonePx {
            name: Some("timestamp".to_string()),
            x0: 180,
            y0: 20,
            x1: 270,
            y1: 70,
        }];

        let cfg = PixelDiffConfig::default();
        let out_excl = diff_images_with_exclusions(&base, &gen, &cfg, &zones);
        assert_eq!(out_excl.summary.alignment.dx, 0);
        assert_eq!(out_excl.summary.alignment.dy, 0);
        assert_eq!(out_excl.summary.changed_pixels, 0);
        assert_eq!(out_excl.summary.changed_pixel_ratio, 0.0);
        assert_eq!(out_excl.summary.total_pixels, 300 * 300 - 90 * 50);
        assert!(out_excl.excluded_changed_pixels > 0);

        // Identical excluded zone -> 0 excluded_changed_pixels
        let out_same = diff_images_with_exclusions(&base, &base, &cfg, &zones);
        assert_eq!(out_same.excluded_changed_pixels, 0);

        // Now add a real change outside the excluded zone
        draw_box(&mut gen, 120, 180, 140, 200, Rgba([0, 0, 0, 255]));
        let out_with_real = diff_images_with_exclusions(&base, &gen, &cfg, &zones);
        assert_eq!(out_with_real.summary.changed_pixels, 400);
        assert_eq!(out_with_real.summary.diff_boxes.len(), 1);
        assert!(out_with_real.excluded_changed_pixels > 0);
    }
}
