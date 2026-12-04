use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::BufWriter;
use std::path::Path;

use image::codecs::png::PngEncoder;
use image::{ColorType, ImageEncoder, Rgba, RgbaImage};
use similar::{capture_diff_slices, Algorithm, DiffOp};

use crate::pdf_backend::{AppError, PageTextData, PageWord};
use crate::report::{
    round_f64, BoundingBox, DiffMode, FontStyle, PageDiffMode, RoutingMetrics, TextDiffSummary,
    WordDiffEntry, WordDiffOp,
};
use crate::rules::ResolvedZonePt;

/// Thresholds controlling automatic per-page routing between Text and Pixel diff modes.
#[derive(Debug, Clone, Copy)]
pub struct RoutingConfig {
    pub min_words: usize,
    pub min_text_coverage: f64,
    pub max_noise_ratio: f64,
}

impl Default for RoutingConfig {
    fn default() -> Self {
        Self {
            min_words: 15,
            min_text_coverage: 0.05,
            max_noise_ratio: 0.20,
        }
    }
}

/// Measured text-layer quality for a single page.
#[derive(Debug, Clone, Copy)]
pub struct TextAccessibility {
    pub word_count: usize,
    pub coverage: f64,
    pub noise_ratio: f64,
    pub accessible: bool,
}

/// Evaluate whether a page's text layer is sufficiently dense and clean for Word-by-Word diffing.
pub fn evaluate_text_accessibility(data: &PageTextData, cfg: &RoutingConfig) -> TextAccessibility {
    let word_count = data.words.len();
    let page_area = (f64::from(data.width_pt) * f64::from(data.height_pt)).max(1.0);
    let text_area: f64 = data.words.iter().map(|w| w.bbox.area()).sum();
    let coverage = (text_area / page_area).clamp(0.0, 1.0);

    let char_garble = if data.raw_char_count == 0 {
        if word_count == 0 {
            0.0
        } else {
            1.0
        }
    } else {
        (data.garbled_char_count as f64) / (data.raw_char_count as f64)
    };

    let mut noisy_tokens = 0usize;
    let mut single_sym_tokens = 0usize;
    for w in &data.words {
        let chars: Vec<char> = w.text.chars().collect();
        let len = chars.len();
        let non_alnum = chars
            .iter()
            .filter(|c| {
                !c.is_alphanumeric() && !matches!(c, '.' | ',' | '-' | ':' | '/' | '(' | ')')
            })
            .count();
        if len >= 4 && (non_alnum as f64) / (len as f64) > 0.50 {
            noisy_tokens += 1;
        }
        if len == 1 && !chars[0].is_alphanumeric() {
            single_sym_tokens += 1;
        }
    }

    let token_garble = if word_count == 0 {
        0.0
    } else {
        let ratio_noisy = (noisy_tokens as f64) / (word_count as f64);
        let ratio_single_sym = if word_count >= 15 {
            (single_sym_tokens as f64) / (word_count as f64)
        } else {
            0.0
        };
        if ratio_single_sym > 0.65 {
            ratio_noisy.max(ratio_single_sym)
        } else {
            ratio_noisy
        }
    };

    let noise_ratio = char_garble.max(token_garble).clamp(0.0, 1.0);
    let has_sufficient_text = word_count >= cfg.min_words || coverage >= cfg.min_text_coverage;
    let accessible = has_sufficient_text && noise_ratio <= cfg.max_noise_ratio;

    TextAccessibility {
        word_count,
        coverage: round_f64(coverage, 6),
        noise_ratio: round_f64(noise_ratio, 6),
        accessible,
    }
}

/// Decide the per-page mode (`Text` or `Pixel`) and return deterministic routing diagnostics.
pub fn select_page_mode(
    requested: DiffMode,
    base_data: &PageTextData,
    gen_data: &PageTextData,
    cfg: &RoutingConfig,
) -> (PageDiffMode, RoutingMetrics) {
    let base_eval = evaluate_text_accessibility(base_data, cfg);
    let gen_eval = evaluate_text_accessibility(gen_data, cfg);

    let (mode, reason) = match requested {
        DiffMode::Text => (PageDiffMode::Text, "forced_text_mode".to_string()),
        DiffMode::Pixel => (PageDiffMode::Pixel, "forced_pixel_mode".to_string()),
        DiffMode::Auto => {
            if base_eval.accessible && gen_eval.accessible {
                (
                    PageDiffMode::Text,
                    "both_pages_accessible_low_noise".to_string(),
                )
            } else if !base_eval.accessible && !gen_eval.accessible {
                (
                    PageDiffMode::Pixel,
                    "both_pages_sparse_or_noisy_fallback_to_pixel".to_string(),
                )
            } else if !base_eval.accessible {
                (
                    PageDiffMode::Pixel,
                    "baseline_page_sparse_or_noisy_fallback_to_pixel".to_string(),
                )
            } else {
                (
                    PageDiffMode::Pixel,
                    "generated_page_sparse_or_noisy_fallback_to_pixel".to_string(),
                )
            }
        }
    };

    let metrics = RoutingMetrics {
        baseline_words: base_eval.word_count,
        generated_words: gen_eval.word_count,
        baseline_text_coverage: base_eval.coverage,
        generated_text_coverage: gen_eval.coverage,
        baseline_noise_ratio: base_eval.noise_ratio,
        generated_noise_ratio: gen_eval.noise_ratio,
        reason,
    };
    (mode, metrics)
}

/// Configuration for detecting font differences on textually identical words.
#[derive(Debug, Clone, Copy)]
pub struct FontDiffConfig {
    pub enabled: bool,
    pub size_tolerance_pt: f64,
}

impl Default for FontDiffConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            size_tolerance_pt: 0.25,
        }
    }
}

/// Return `true` if two optional word fonts are equivalent within `cfg.size_tolerance_pt`.
pub fn fonts_match(a: Option<&FontStyle>, b: Option<&FontStyle>, cfg: &FontDiffConfig) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(_), None) | (None, Some(_)) => false,
        (Some(fa), Some(fb)) => {
            let size_diff = round_f64((f64::from(fa.size_pt) - f64::from(fb.size_pt)).abs(), 4);
            let tol = round_f64(cfg.size_tolerance_pt.max(0.0), 4);
            fa.name == fb.name && fa.bold == fb.bold && fa.italic == fb.italic && size_diff <= tol
        }
    }
}

/// Output of word-by-word page diffing.
pub struct TextDiffOutcome {
    pub summary: TextDiffSummary,
    pub diff_ratio: f64,
}

const MAX_SEGMENT_LEN: usize = 512;
const CHUNK_WINDOW: usize = 256;

#[derive(Default)]
struct TextDiffBuilder {
    diffs: Vec<WordDiffEntry>,
    inserted_words: usize,
    deleted_words: usize,
    replaced_words: usize,
    font_changed_words: usize,
    changed_units: usize,
    last_font_change_indices: Option<(usize, usize)>,
}

impl TextDiffBuilder {
    fn push_delete(&mut self, slice: &[PageWord]) {
        self.last_font_change_indices = None;
        self.deleted_words += slice.len();
        self.changed_units += slice.len();
        self.diffs.push(WordDiffEntry {
            op: WordDiffOp::Delete,
            baseline_words: slice.iter().map(|w| w.text.clone()).collect(),
            generated_words: Vec::new(),
            baseline_bboxes: slice.iter().map(|w| w.bbox).collect(),
            generated_bboxes: Vec::new(),
            baseline_font: None,
            generated_font: None,
        });
    }

    fn push_insert(&mut self, slice: &[PageWord]) {
        self.last_font_change_indices = None;
        self.inserted_words += slice.len();
        self.changed_units += slice.len();
        self.diffs.push(WordDiffEntry {
            op: WordDiffOp::Insert,
            baseline_words: Vec::new(),
            generated_words: slice.iter().map(|w| w.text.clone()).collect(),
            baseline_bboxes: Vec::new(),
            generated_bboxes: slice.iter().map(|w| w.bbox).collect(),
            baseline_font: None,
            generated_font: None,
        });
    }

    fn push_replace(&mut self, old_slice: &[PageWord], new_slice: &[PageWord]) {
        self.last_font_change_indices = None;
        let units = old_slice.len().max(new_slice.len());
        self.replaced_words += units;
        self.changed_units += units;
        self.diffs.push(WordDiffEntry {
            op: WordDiffOp::Replace,
            baseline_words: old_slice.iter().map(|w| w.text.clone()).collect(),
            generated_words: new_slice.iter().map(|w| w.text.clone()).collect(),
            baseline_bboxes: old_slice.iter().map(|w| w.bbox).collect(),
            generated_bboxes: new_slice.iter().map(|w| w.bbox).collect(),
            baseline_font: None,
            generated_font: None,
        });
    }

    fn check_equal_run(
        &mut self,
        base_words: &[PageWord],
        gen_words: &[PageWord],
        base_offset: usize,
        gen_offset: usize,
        font_cfg: &FontDiffConfig,
    ) {
        if !font_cfg.enabled {
            self.last_font_change_indices = None;
            return;
        }
        for (i, (bw, gw)) in base_words.iter().zip(gen_words.iter()).enumerate() {
            let abs_b = base_offset + i;
            let abs_g = gen_offset + i;
            if !fonts_match(bw.font.as_ref(), gw.font.as_ref(), font_cfg) {
                self.font_changed_words += 1;
                self.changed_units += 1;
                let can_coalesce = abs_b > 0
                    && abs_g > 0
                    && self.last_font_change_indices == Some((abs_b - 1, abs_g - 1))
                    && self.diffs.last().is_some_and(|last| {
                        last.op == WordDiffOp::FontChange
                            && last.baseline_font == bw.font
                            && last.generated_font == gw.font
                    });
                if can_coalesce {
                    if let Some(last) = self.diffs.last_mut() {
                        last.baseline_words.push(bw.text.clone());
                        last.generated_words.push(gw.text.clone());
                        last.baseline_bboxes.push(bw.bbox);
                        last.generated_bboxes.push(gw.bbox);
                    }
                } else {
                    self.diffs.push(WordDiffEntry {
                        op: WordDiffOp::FontChange,
                        baseline_words: vec![bw.text.clone()],
                        generated_words: vec![gw.text.clone()],
                        baseline_bboxes: vec![bw.bbox],
                        generated_bboxes: vec![gw.bbox],
                        baseline_font: bw.font.clone(),
                        generated_font: gw.font.clone(),
                    });
                }
                self.last_font_change_indices = Some((abs_b, abs_g));
            } else {
                self.last_font_change_indices = None;
            }
        }
    }
}

/// Perform fast anchored & chunked word-by-word diffing with default font checking enabled.
pub fn diff_words_anchored(
    baseline_words: &[PageWord],
    generated_words: &[PageWord],
) -> TextDiffOutcome {
    diff_words_anchored_with_config(baseline_words, generated_words, &FontDiffConfig::default())
}

/// Perform fast anchored & chunked word-by-word diffing with exact word bounding boxes
/// and configurable font-difference detection on textually identical words.
///
/// Uses unique 2-word anchors + Patience LIS to split large word streams into
/// bounded chunks before invoking `similar::Algorithm::Patience`, avoiding $O(N \times M)$
/// blowups across huge or 100+ page documents.
pub fn diff_words_anchored_with_config(
    baseline_words: &[PageWord],
    generated_words: &[PageWord],
    font_cfg: &FontDiffConfig,
) -> TextDiffOutcome {
    let base_tokens: Vec<&str> = baseline_words.iter().map(|w| w.text.as_str()).collect();
    let gen_tokens: Vec<&str> = generated_words.iter().map(|w| w.text.as_str()).collect();

    let anchors = find_monotonic_anchors(&base_tokens, &gen_tokens);
    let mut builder = TextDiffBuilder::default();

    let mut prev_a = 0usize;
    let mut prev_b = 0usize;

    for (anchor_a, anchor_b, anchor_len) in
        anchors
            .into_iter()
            .chain(std::iter::once((base_tokens.len(), gen_tokens.len(), 0)))
    {
        if prev_a < anchor_a || prev_b < anchor_b {
            diff_segment(
                &baseline_words[prev_a..anchor_a],
                &generated_words[prev_b..anchor_b],
                &base_tokens[prev_a..anchor_a],
                &gen_tokens[prev_b..anchor_b],
                prev_a,
                prev_b,
                &mut builder,
                font_cfg,
            );
        }
        if anchor_len > 0 {
            builder.check_equal_run(
                &baseline_words[anchor_a..anchor_a + anchor_len],
                &generated_words[anchor_b..anchor_b + anchor_len],
                anchor_a,
                anchor_b,
                font_cfg,
            );
        }
        prev_a = anchor_a + anchor_len;
        prev_b = anchor_b + anchor_len;
    }

    let mut raw_base_boxes = Vec::new();
    let mut raw_gen_boxes = Vec::new();
    for d in &builder.diffs {
        raw_base_boxes.extend(d.baseline_bboxes.iter().copied());
        raw_gen_boxes.extend(d.generated_bboxes.iter().copied());
    }

    let highlight_boxes_baseline = merge_adjacent_boxes(raw_base_boxes);
    let highlight_boxes_generated = merge_adjacent_boxes(raw_gen_boxes);

    let denom = baseline_words.len().max(generated_words.len()).max(1) as f64;
    let diff_ratio = round_f64((builder.changed_units as f64) / denom, 6);

    let summary = TextDiffSummary {
        coordinate_space: "top_left_pdf_points".to_string(),
        baseline_word_count: baseline_words.len(),
        generated_word_count: generated_words.len(),
        inserted_words: builder.inserted_words,
        deleted_words: builder.deleted_words,
        replaced_words: builder.replaced_words,
        font_changed_words: builder.font_changed_words,
        diffs: builder.diffs,
        highlight_boxes_baseline,
        highlight_boxes_generated,
    };

    TextDiffOutcome {
        summary,
        diff_ratio,
    }
}

/// Find unique monotonic anchor spans `(a_start, b_start, len)` via $O(K \log K)$ Patience LIS.
fn find_monotonic_anchors(a: &[&str], b: &[&str]) -> Vec<(usize, usize, usize)> {
    if a.len() < 4 || b.len() < 4 {
        return Vec::new();
    }

    // Use 2-word shingles as high-specificity anchors when possible.
    let mut map_a: BTreeMap<(&str, &str), (usize, usize)> = BTreeMap::new();
    for i in 0..a.len().saturating_sub(1) {
        let key = (a[i], a[i + 1]);
        map_a.entry(key).and_modify(|e| e.0 += 1).or_insert((1, i));
    }

    let mut map_b: BTreeMap<(&str, &str), (usize, usize)> = BTreeMap::new();
    for j in 0..b.len().saturating_sub(1) {
        let key = (b[j], b[j + 1]);
        map_b.entry(key).and_modify(|e| e.0 += 1).or_insert((1, j));
    }

    // Collect unique pairs sorted by `a_idx`.
    let mut pairs: Vec<(usize, usize)> = Vec::new();
    for (key, (cnt_a, idx_a)) in &map_a {
        if *cnt_a == 1 {
            if let Some((cnt_b, idx_b)) = map_b.get(key) {
                if *cnt_b == 1 {
                    pairs.push((*idx_a, *idx_b));
                }
            }
        }
    }
    pairs.sort_unstable_by_key(|p| p.0);

    if pairs.is_empty() {
        return Vec::new();
    }

    // Patience LIS on `idx_b`
    let mut tails: Vec<usize> = Vec::with_capacity(pairs.len());
    let mut tail_pair_idx: Vec<usize> = Vec::with_capacity(pairs.len());
    let mut prev_link: Vec<Option<usize>> = vec![None; pairs.len()];

    for (p_idx, &(_, b_idx)) in pairs.iter().enumerate() {
        let pos = tails.partition_point(|&val| val < b_idx);
        if pos > 0 {
            prev_link[p_idx] = Some(tail_pair_idx[pos - 1]);
        }
        if pos == tails.len() {
            tails.push(b_idx);
            tail_pair_idx.push(p_idx);
        } else {
            tails[pos] = b_idx;
            tail_pair_idx[pos] = p_idx;
        }
    }

    let mut lis_indices = Vec::new();
    let mut cur = tail_pair_idx.last().copied();
    while let Some(idx) = cur {
        lis_indices.push(pairs[idx]);
        cur = prev_link[idx];
    }
    lis_indices.reverse();

    // Filter out overlapping 2-word anchors so segments remain strictly disjoint.
    let mut anchors = Vec::with_capacity(lis_indices.len());
    let mut min_next_a = 0usize;
    let mut min_next_b = 0usize;
    for (ia, ib) in lis_indices {
        if ia >= min_next_a && ib >= min_next_b {
            anchors.push((ia, ib, 2));
            min_next_a = ia + 2;
            min_next_b = ib + 2;
        }
    }
    anchors
}

#[allow(clippy::too_many_arguments)]
fn diff_segment(
    base_words: &[PageWord],
    gen_words: &[PageWord],
    base_tokens: &[&str],
    gen_tokens: &[&str],
    base_offset: usize,
    gen_offset: usize,
    builder: &mut TextDiffBuilder,
    font_cfg: &FontDiffConfig,
) {
    if base_tokens.is_empty() && gen_tokens.is_empty() {
        return;
    }

    if base_tokens.len() <= MAX_SEGMENT_LEN && gen_tokens.len() <= MAX_SEGMENT_LEN {
        let ops = capture_diff_slices(Algorithm::Patience, base_tokens, gen_tokens);
        for op in ops {
            match op {
                DiffOp::Equal {
                    old_index,
                    new_index,
                    len,
                } => {
                    builder.check_equal_run(
                        &base_words[old_index..old_index + len],
                        &gen_words[new_index..new_index + len],
                        base_offset + old_index,
                        gen_offset + new_index,
                        font_cfg,
                    );
                }
                DiffOp::Delete {
                    old_index, old_len, ..
                } => {
                    builder.push_delete(&base_words[old_index..old_index + old_len]);
                }
                DiffOp::Insert {
                    new_index, new_len, ..
                } => {
                    builder.push_insert(&gen_words[new_index..new_index + new_len]);
                }
                DiffOp::Replace {
                    old_index,
                    old_len,
                    new_index,
                    new_len,
                } => {
                    builder.push_replace(
                        &base_words[old_index..old_index + old_len],
                        &gen_words[new_index..new_index + new_len],
                    );
                }
            }
        }
        return;
    }

    // Fallback for huge unanchored segments: process in proportional bounded windows.
    let num_chunks = base_tokens
        .len()
        .max(gen_tokens.len())
        .div_ceil(CHUNK_WINDOW);
    for c in 0..num_chunks {
        let a0 = (c * base_tokens.len()) / num_chunks;
        let a1 = ((c + 1) * base_tokens.len()) / num_chunks;
        let b0 = (c * gen_tokens.len()) / num_chunks;
        let b1 = ((c + 1) * gen_tokens.len()) / num_chunks;
        diff_segment(
            &base_words[a0..a1],
            &gen_words[b0..b1],
            &base_tokens[a0..a1],
            &gen_tokens[b0..b1],
            base_offset + a0,
            gen_offset + b0,
            builder,
            font_cfg,
        );
    }
}

/// Merge adjacent same-line bounding boxes deterministically for clean visual highlighting.
pub fn merge_adjacent_boxes(mut boxes: Vec<BoundingBox>) -> Vec<BoundingBox> {
    if boxes.is_empty() {
        return boxes;
    }
    boxes.sort_by(|a, b| {
        a.y0.total_cmp(&b.y0)
            .then_with(|| a.x0.total_cmp(&b.x0))
            .then_with(|| a.y1.total_cmp(&b.y1))
            .then_with(|| a.x1.total_cmp(&b.x1))
    });

    let mut merged: Vec<BoundingBox> = Vec::with_capacity(boxes.len());
    for b in boxes {
        if let Some(last) = merged.last_mut() {
            let y_overlap = last.y1.min(b.y1) - last.y0.max(b.y0);
            let min_h = last.height().min(b.height()).max(1.0);
            let same_line = y_overlap >= 0.4 * min_h;
            let close_x = b.x0 <= last.x1 + 8.0 && b.x1 + 8.0 >= last.x0;
            if same_line && close_x {
                *last = last.union(&b);
                continue;
            }
        }
        merged.push(b);
    }
    merged
}

/// Render a deterministic side-by-side PNG highlighting excluded zones and changed/inserted/deleted word regions.
pub fn render_text_diff_image(
    baseline_img: &RgbaImage,
    generated_img: &RgbaImage,
    summary: &TextDiffSummary,
    baseline_excluded: &[ResolvedZonePt],
    generated_excluded: &[ResolvedZonePt],
    dpi: u32,
    out_path: &Path,
) -> Result<(), AppError> {
    let left_w = baseline_img.width();
    let left_h = baseline_img.height();
    let right_w = generated_img.width();
    let right_h = generated_img.height();
    let divider_w = 4u32;
    let total_w = left_w + divider_w + right_w;
    let total_h = left_h.max(right_h);

    let mut canvas = RgbaImage::from_pixel(total_w, total_h, Rgba([255, 255, 255, 255]));

    // Copy baseline onto left panel
    for y in 0..left_h {
        for x in 0..left_w {
            canvas.put_pixel(x, y, *baseline_img.get_pixel(x, y));
        }
    }
    // Draw divider
    for y in 0..total_h {
        for x in left_w..left_w + divider_w {
            canvas.put_pixel(x, y, Rgba([180, 180, 180, 255]));
        }
    }
    // Copy generated onto right panel
    let right_x_off = left_w + divider_w;
    for y in 0..right_h {
        for x in 0..right_w {
            canvas.put_pixel(right_x_off + x, y, *generated_img.get_pixel(x, y));
        }
    }

    let scale = (dpi as f32) / 72.0;

    let excl_fill = Rgba([120, 130, 145, 55]);
    let excl_border = Rgba([100, 110, 125, 200]);
    for z in baseline_excluded {
        let bb = &z.bbox;
        let px0 = ((bb.x0 * scale).floor() as i32).max(0) as u32;
        let py0 = ((bb.y0 * scale).floor() as i32).max(0) as u32;
        let px1 = ((bb.x1 * scale).ceil() as u32).min(left_w);
        let py1 = ((bb.y1 * scale).ceil() as u32).min(left_h);
        fill_rect_alpha(&mut canvas, px0, py0, px1, py1, excl_fill);
        stroke_rect(&mut canvas, px0, py0, px1, py1, 1, excl_border);
    }
    for z in generated_excluded {
        let bb = &z.bbox;
        let px0 = right_x_off + ((bb.x0 * scale).floor() as i32).max(0) as u32;
        let py0 = ((bb.y0 * scale).floor() as i32).max(0) as u32;
        let px1 = (right_x_off + (bb.x1 * scale).ceil() as u32).min(total_w);
        let py1 = ((bb.y1 * scale).ceil() as u32).min(right_h);
        fill_rect_alpha(&mut canvas, px0, py0, px1, py1, excl_fill);
        stroke_rect(&mut canvas, px0, py0, px1, py1, 1, excl_border);
    }

    for entry in &summary.diffs {
        let (left_fill, left_stroke, right_fill, right_stroke) = match entry.op {
            WordDiffOp::Delete => (
                Rgba([235, 64, 52, 85]),
                Rgba([200, 30, 20, 255]),
                Rgba([0, 0, 0, 0]),
                Rgba([0, 0, 0, 0]),
            ),
            WordDiffOp::Insert => (
                Rgba([0, 0, 0, 0]),
                Rgba([0, 0, 0, 0]),
                Rgba([46, 184, 92, 85]),
                Rgba([20, 140, 60, 255]),
            ),
            WordDiffOp::Replace => (
                Rgba([235, 64, 52, 85]),
                Rgba([225, 130, 20, 255]),
                Rgba([46, 184, 92, 85]),
                Rgba([225, 130, 20, 255]),
            ),
            WordDiffOp::FontChange => (
                Rgba([130, 80, 223, 75]),
                Rgba([110, 50, 200, 255]),
                Rgba([130, 80, 223, 75]),
                Rgba([110, 50, 200, 255]),
            ),
        };

        for bb in &entry.baseline_bboxes {
            let px0 = ((bb.x0 * scale).floor() as i32 - 2).max(0) as u32;
            let py0 = ((bb.y0 * scale).floor() as i32 - 2).max(0) as u32;
            let px1 = ((bb.x1 * scale).ceil() as u32 + 2).min(left_w);
            let py1 = ((bb.y1 * scale).ceil() as u32 + 2).min(left_h);
            fill_rect_alpha(&mut canvas, px0, py0, px1, py1, left_fill);
            stroke_rect(&mut canvas, px0, py0, px1, py1, 2, left_stroke);
        }

        for bb in &entry.generated_bboxes {
            let px0 = right_x_off + ((bb.x0 * scale).floor() as i32 - 2).max(0) as u32;
            let py0 = ((bb.y0 * scale).floor() as i32 - 2).max(0) as u32;
            let px1 = (right_x_off + (bb.x1 * scale).ceil() as u32 + 2).min(total_w);
            let py1 = ((bb.y1 * scale).ceil() as u32 + 2).min(right_h);
            fill_rect_alpha(&mut canvas, px0, py0, px1, py1, right_fill);
            stroke_rect(&mut canvas, px0, py0, px1, py1, 2, right_stroke);
        }
    }

    write_deterministic_png(&canvas, out_path)
}

/// Alpha-blend a solid color over `[x0..x1, y0..y1)` on `canvas`.
pub fn fill_rect_alpha(
    canvas: &mut RgbaImage,
    x0: u32,
    y0: u32,
    x1: u32,
    y1: u32,
    color: Rgba<u8>,
) {
    let a = u16::from(color[3]);
    if a == 0 || x0 >= x1 || y0 >= y1 {
        return;
    }
    let inv_a = 255u16 - a;
    let max_x = x1.min(canvas.width());
    let max_y = y1.min(canvas.height());
    for y in y0..max_y {
        for x in x0..max_x {
            let dst = canvas.get_pixel_mut(x, y);
            dst[0] = ((u16::from(dst[0]) * inv_a + u16::from(color[0]) * a) / 255) as u8;
            dst[1] = ((u16::from(dst[1]) * inv_a + u16::from(color[1]) * a) / 255) as u8;
            dst[2] = ((u16::from(dst[2]) * inv_a + u16::from(color[2]) * a) / 255) as u8;
            dst[3] = 255;
        }
    }
}

/// Draw a deterministic rectangular border of `thickness` pixels inside `[x0..x1, y0..y1)`.
pub fn stroke_rect(
    canvas: &mut RgbaImage,
    x0: u32,
    y0: u32,
    x1: u32,
    y1: u32,
    thickness: u32,
    color: Rgba<u8>,
) {
    if color[3] == 0 || x0 >= x1 || y0 >= y1 || thickness == 0 {
        return;
    }
    let max_x = x1.min(canvas.width());
    let max_y = y1.min(canvas.height());
    for t in 0..thickness {
        let top = y0 + t;
        let bot = max_y.saturating_sub(1 + t);
        if top < max_y {
            for x in x0..max_x {
                canvas.put_pixel(x, top, color);
            }
        }
        if bot >= y0 && bot < max_y {
            for x in x0..max_x {
                canvas.put_pixel(x, bot, color);
            }
        }
        let left = x0 + t;
        let right = max_x.saturating_sub(1 + t);
        if left < max_x {
            for y in y0..max_y {
                canvas.put_pixel(left, y, color);
            }
        }
        if right >= x0 && right < max_x {
            for y in y0..max_y {
                canvas.put_pixel(right, y, color);
            }
        }
    }
}

/// Write an RGBA8 image deterministically as a PNG without variable metadata chunks.
pub fn write_deterministic_png(img: &RgbaImage, out_path: &Path) -> Result<(), AppError> {
    if let Some(parent) = out_path.parent() {
        fs::create_dir_all(parent).map_err(|source| AppError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }
    let file = File::create(out_path).map_err(|source| AppError::Io {
        path: out_path.to_path_buf(),
        source,
    })?;
    let writer = BufWriter::new(file);
    let encoder = PngEncoder::new(writer);
    encoder
        .write_image(
            img.as_raw(),
            img.width(),
            img.height(),
            ColorType::Rgba8.into(),
        )
        .map_err(|e| AppError::RenderError {
            page: 0,
            message: format!("Failed to encode PNG '{}': {e}", out_path.display()),
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_words(words: &[&str]) -> Vec<PageWord> {
        make_words_with_font(words, None)
    }

    fn make_words_with_font(words: &[&str], font: Option<FontStyle>) -> Vec<PageWord> {
        words
            .iter()
            .enumerate()
            .map(|(i, w)| PageWord {
                text: (*w).to_string(),
                page_index: 0,
                bbox: BoundingBox::new(
                    72.0 + (i % 10) as f32 * 45.0,
                    72.0 + (i / 10) as f32 * 16.0,
                    72.0 + (i % 10) as f32 * 45.0 + 38.0,
                    72.0 + (i / 10) as f32 * 16.0 + 12.0,
                ),
                font: font.clone(),
            })
            .collect()
    }

    #[test]
    fn test_routing_clean_vs_sparse_vs_garbled() {
        let cfg = RoutingConfig::default();

        let clean_words = make_words(&vec!["invoice"; 20]);
        let clean = PageTextData {
            page_index: 0,
            width_pt: 612.0,
            height_pt: 792.0,
            words: clean_words,
            raw_char_count: 140,
            garbled_char_count: 0,
        };
        assert!(evaluate_text_accessibility(&clean, &cfg).accessible);

        let sparse = PageTextData {
            page_index: 1,
            width_pt: 612.0,
            height_pt: 792.0,
            words: make_words(&["scan", "1"]),
            raw_char_count: 5,
            garbled_char_count: 0,
        };
        assert!(!evaluate_text_accessibility(&sparse, &cfg).accessible);

        let garbled = PageTextData {
            page_index: 2,
            width_pt: 612.0,
            height_pt: 792.0,
            words: make_words(&vec!["\u{FFFD}\u{FFFD}#$%@"; 20]),
            raw_char_count: 120,
            garbled_char_count: 40,
        };
        assert!(!evaluate_text_accessibility(&garbled, &cfg).accessible);
    }

    #[test]
    fn test_anchored_word_diff_large_stream() {
        let mut base_list: Vec<String> = (0..1200).map(|i| format!("token_{i}")).collect();
        let mut gen_list = base_list.clone();
        gen_list[450] = "modified_token_450".to_string();
        gen_list.insert(900, "newly_inserted_token".to_string());
        base_list.remove(150);

        let base_refs: Vec<&str> = base_list.iter().map(String::as_str).collect();
        let gen_refs: Vec<&str> = gen_list.iter().map(String::as_str).collect();
        let base_words = make_words(&base_refs);
        let gen_words = make_words(&gen_refs);

        let outcome = diff_words_anchored(&base_words, &gen_words);
        assert_eq!(outcome.summary.replaced_words, 1);
        assert_eq!(outcome.summary.inserted_words, 2);
        assert!(outcome.diff_ratio > 0.0 && outcome.diff_ratio < 0.01);
    }

    #[test]
    fn test_font_diff_coalesces_across_anchors_and_detects_identical_text() {
        let tokens = ["Alpha", "beta", "gamma", "delta", "epsilon", "zeta"];
        let base_words = make_words_with_font(
            &tokens,
            Some(FontStyle::new("Helvetica", 12.0, false, false)),
        );
        let gen_words = make_words_with_font(
            &tokens,
            Some(FontStyle::new("Times-Roman", 12.0, false, false)),
        );

        let outcome = diff_words_anchored(&base_words, &gen_words);
        assert_eq!(outcome.summary.inserted_words, 0);
        assert_eq!(outcome.summary.deleted_words, 0);
        assert_eq!(outcome.summary.replaced_words, 0);
        assert_eq!(outcome.summary.font_changed_words, 6);
        assert_eq!(outcome.diff_ratio, 1.0);
        assert_eq!(outcome.summary.diffs.len(), 1);
        assert_eq!(outcome.summary.diffs[0].op, WordDiffOp::FontChange);
        assert_eq!(outcome.summary.diffs[0].baseline_words.len(), 6);
        assert_eq!(
            outcome.summary.diffs[0]
                .baseline_font
                .as_ref()
                .unwrap()
                .name,
            "Helvetica"
        );
        assert_eq!(
            outcome.summary.diffs[0]
                .generated_font
                .as_ref()
                .unwrap()
                .name,
            "Times-Roman"
        );
    }

    #[test]
    fn test_font_size_tolerance_boundary() {
        let tokens = ["Invoice", "Total", "Amount", "Due", "Now"];
        let base_words = make_words_with_font(
            &tokens,
            Some(FontStyle::new("Helvetica", 12.0, false, false)),
        );
        let gen_within = make_words_with_font(
            &tokens,
            Some(FontStyle::new("Helvetica", 12.1, false, false)),
        );
        let gen_outside = make_words_with_font(
            &tokens,
            Some(FontStyle::new("Helvetica", 12.11, false, false)),
        );

        let cfg = FontDiffConfig {
            enabled: true,
            size_tolerance_pt: 0.1,
        };

        let ok = diff_words_anchored_with_config(&base_words, &gen_within, &cfg);
        assert_eq!(ok.summary.font_changed_words, 0);
        assert_eq!(ok.diff_ratio, 0.0);

        let fail = diff_words_anchored_with_config(&base_words, &gen_outside, &cfg);
        assert_eq!(fail.summary.font_changed_words, 5);
        assert_eq!(fail.diff_ratio, 1.0);
    }

    #[test]
    fn test_font_style_bold_italic_mixed_with_replace_and_ignore_flag() {
        let tokens = ["One", "Two", "Three", "Four", "Five", "Six"];
        let base_words = make_words_with_font(
            &tokens,
            Some(FontStyle::new("Helvetica", 12.0, false, false)),
        );
        let mut gen_words = base_words.clone();
        gen_words[1].font = Some(FontStyle::new("Helvetica-Bold", 12.0, true, false));
        gen_words[3].text = "FOUR_MODIFIED".to_string();
        gen_words[4].font = Some(FontStyle::new("Helvetica-Oblique", 12.0, false, true));

        let outcome = diff_words_anchored(&base_words, &gen_words);
        assert_eq!(outcome.summary.replaced_words, 1);
        assert_eq!(outcome.summary.font_changed_words, 2);
        assert_eq!(outcome.summary.diffs.len(), 3);
        assert_eq!(outcome.summary.diffs[0].op, WordDiffOp::FontChange);
        assert_eq!(outcome.summary.diffs[0].baseline_words, vec!["Two"]);
        assert_eq!(outcome.summary.diffs[1].op, WordDiffOp::Replace);
        assert_eq!(outcome.summary.diffs[2].op, WordDiffOp::FontChange);
        assert_eq!(outcome.summary.diffs[2].baseline_words, vec!["Five"]);

        let ignored = diff_words_anchored_with_config(
            &base_words,
            &gen_words,
            &FontDiffConfig {
                enabled: false,
                size_tolerance_pt: 0.25,
            },
        );
        assert_eq!(ignored.summary.replaced_words, 1);
        assert_eq!(ignored.summary.font_changed_words, 0);
        assert_eq!(ignored.summary.diffs.len(), 1);
        assert_eq!(ignored.summary.diffs[0].op, WordDiffOp::Replace);
    }
}
