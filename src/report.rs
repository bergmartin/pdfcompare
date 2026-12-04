use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::pdf_backend::AppError;

/// Round a floating-point value to `decimals` places and normalize `-0.0` to `0.0`
/// for byte-identical deterministic JSON serialization across runs and platforms.
pub fn round_f64(val: f64, decimals: u32) -> f64 {
    if !val.is_finite() {
        return 0.0;
    }
    let factor = 10f64.powi(decimals as i32);
    let rounded = (val * factor).round() / factor;
    if rounded == 0.0 {
        0.0
    } else {
        rounded
    }
}

/// Round an `f32` value to `decimals` places and normalize `-0.0` to `0.0`.
pub fn round_f32(val: f32, decimals: u32) -> f32 {
    if !val.is_finite() {
        return 0.0;
    }
    let factor = 10f32.powi(decimals as i32);
    let rounded = (val * factor).round() / factor;
    if rounded == 0.0 {
        0.0
    } else {
        rounded
    }
}

/// Axis-aligned bounding box in top-left origin coordinates (`x0 <= x1`, `y0 <= y1`).
///
/// - In text diff sections, units are PDF points (`1/72` inch) from the top-left of the page.
/// - In pixel diff sections, units are rasterized image pixels from the top-left of the image.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct BoundingBox {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
}

impl BoundingBox {
    pub fn new(x0: f32, y0: f32, x1: f32, y1: f32) -> Self {
        let min_x = x0.min(x1);
        let max_x = x0.max(x1);
        let min_y = y0.min(y1);
        let max_y = y0.max(y1);
        Self {
            x0: round_f32(min_x, 2),
            y0: round_f32(min_y, 2),
            x1: round_f32(max_x, 2),
            y1: round_f32(max_y, 2),
        }
    }

    pub fn width(&self) -> f32 {
        (self.x1 - self.x0).max(0.0)
    }

    pub fn height(&self) -> f32 {
        (self.y1 - self.y0).max(0.0)
    }

    pub fn area(&self) -> f64 {
        f64::from(self.width()) * f64::from(self.height())
    }

    pub fn union(&self, other: &Self) -> Self {
        Self::new(
            self.x0.min(other.x0),
            self.y0.min(other.y0),
            self.x1.max(other.x1),
            self.y1.max(other.y1),
        )
    }
}

/// Requested comparison mode from the CLI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DiffMode {
    Auto,
    Text,
    Pixel,
}

/// Actual comparison mode executed for a given alignment slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PageDiffMode {
    Text,
    Pixel,
    Unmatched,
}

/// Page alignment status for a slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PageStatus {
    Matched,
    Inserted,
    Deleted,
}

/// Per-page metrics collected to decide between Text and Pixel diff modes.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoutingMetrics {
    pub baseline_words: usize,
    pub generated_words: usize,
    pub baseline_text_coverage: f64,
    pub generated_text_coverage: f64,
    pub baseline_noise_ratio: f64,
    pub generated_noise_ratio: f64,
    pub reason: String,
}

/// Normalize a PDF font name by trimming, stripping any leading `/`, and stripping
/// ISO 32000-1 §9.6.4 6-uppercase-letter subset tags (`ABCDEF+FontName` -> `FontName`).
pub fn normalize_font_name(raw: &str) -> String {
    let trimmed = raw.trim().trim_start_matches('/');
    let bytes = trimmed.as_bytes();
    if bytes.len() > 7 && bytes[6] == b'+' && bytes[..6].iter().all(|b| b.is_ascii_uppercase()) {
        trimmed[7..].to_string()
    } else {
        trimmed.to_string()
    }
}

/// Return `true` if a normalized font name implies a bold weight.
pub fn font_name_implies_bold(normalized_name: &str) -> bool {
    let lower = normalized_name.to_ascii_lowercase();
    lower.contains("bold")
        || lower.contains("demi")
        || lower.contains("heavy")
        || lower.ends_with("black")
        || lower.contains("-black")
        || lower.contains("_black")
}

/// Return `true` if a normalized font name implies an italic or oblique style.
pub fn font_name_implies_italic(normalized_name: &str) -> bool {
    let lower = normalized_name.to_ascii_lowercase();
    lower.contains("italic")
        || lower.contains("oblique")
        || lower.contains("slanted")
        || lower.ends_with("-it")
        || lower.ends_with("ital")
}

fn format_pt_compact(val: f32) -> String {
    let rounded = round_f32(val.max(0.0), 2);
    let s = format!("{rounded:.2}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s.is_empty() {
        "0".to_string()
    } else {
        s.to_string()
    }
}

/// Normalized font attributes extracted for a word or span of words.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FontStyle {
    pub name: String,
    pub size_pt: f32,
    pub bold: bool,
    pub italic: bool,
}

impl FontStyle {
    pub fn new(name: impl AsRef<str>, size_pt: f32, bold: bool, italic: bool) -> Self {
        let norm = normalize_font_name(name.as_ref());
        let implied_bold = font_name_implies_bold(&norm);
        let implied_italic = font_name_implies_italic(&norm);
        Self {
            name: norm,
            size_pt: round_f32(size_pt.max(0.0), 2),
            bold: bold || implied_bold,
            italic: italic || implied_italic,
        }
    }

    pub fn display_summary(&self) -> String {
        let name = if self.name.is_empty() {
            "<unknown>"
        } else {
            self.name.as_str()
        };
        let mut out = format!("{name} {}pt", format_pt_compact(self.size_pt));
        if self.bold {
            out.push_str(" bold");
        }
        if self.italic {
            out.push_str(" italic");
        }
        out
    }
}

/// Word diff operation type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WordDiffOp {
    Insert,
    Delete,
    Replace,
    FontChange,
}

/// Exact word-level diff entry with bounding boxes in top-left PDF points.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WordDiffEntry {
    pub op: WordDiffOp,
    pub baseline_words: Vec<String>,
    pub generated_words: Vec<String>,
    pub baseline_bboxes: Vec<BoundingBox>,
    pub generated_bboxes: Vec<BoundingBox>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_font: Option<FontStyle>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generated_font: Option<FontStyle>,
}

/// Summary of word-by-word text diffing on a page pair.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TextDiffSummary {
    pub coordinate_space: String,
    pub baseline_word_count: usize,
    pub generated_word_count: usize,
    pub inserted_words: usize,
    pub deleted_words: usize,
    pub replaced_words: usize,
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub font_changed_words: usize,
    pub diffs: Vec<WordDiffEntry>,
    pub highlight_boxes_baseline: Vec<BoundingBox>,
    pub highlight_boxes_generated: Vec<BoundingBox>,
}

/// Estimated scan shift and rotation correction applied before pixel diffing.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PixelAlignment {
    pub dx: i32,
    pub dy: i32,
    pub rotation_deg: f64,
}

/// Summary of pixel-to-pixel diffing on a page pair.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PixelDiffSummary {
    pub coordinate_space: String,
    pub dpi: u32,
    pub threshold: u8,
    pub width: u32,
    pub height: u32,
    pub alignment: PixelAlignment,
    pub changed_pixels: u64,
    pub total_pixels: u64,
    pub changed_pixel_ratio: f64,
    pub diff_boxes: Vec<BoundingBox>,
}

/// Exclusion zone applied to a page during comparison (in top-left coordinates for that page's mode).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AppliedExcludedZone {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub bbox: BoundingBox,
}

/// Final comparison outcome for a page or the overall document.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ComparisonResult {
    #[default]
    Pass,
    Rule,
    Fail,
}

impl ComparisonResult {
    pub fn as_upper_str(&self) -> &'static str {
        match self {
            ComparisonResult::Pass => "PASS",
            ComparisonResult::Rule => "RULE",
            ComparisonResult::Fail => "FAIL",
        }
    }
}

fn is_zero_usize(v: &usize) -> bool {
    *v == 0
}

fn is_false(v: &bool) -> bool {
    !*v
}

fn default_true() -> bool {
    true
}

fn default_font_size_tolerance() -> f64 {
    0.25
}

/// Complete report for one aligned slot (matched page pair, inserted page, or deleted page).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PageReport {
    pub slot_index: usize,
    pub status: PageStatus,
    pub mode: PageDiffMode,
    pub baseline_page: Option<usize>,
    pub generated_page: Option<usize>,
    pub alignment_similarity: Option<f64>,
    pub diff_ratio: f64,
    pub exceeds_tolerance: bool,
    #[serde(default)]
    pub result: ComparisonResult,
    #[serde(default, skip_serializing_if = "is_false")]
    pub excluded_diff_detected: bool,
    pub routing: Option<RoutingMetrics>,
    pub text_diff: Option<TextDiffSummary>,
    pub pixel_diff: Option<PixelDiffSummary>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub excluded_zones: Vec<AppliedExcludedZone>,
    pub diff_image: Option<String>,
}

impl PageReport {
    pub fn compute_result(
        exceeds_tolerance: bool,
        excluded_diff_detected: bool,
    ) -> ComparisonResult {
        if exceeds_tolerance {
            ComparisonResult::Fail
        } else if excluded_diff_detected {
            ComparisonResult::Rule
        } else {
            ComparisonResult::Pass
        }
    }
}

/// Document-wide aggregate summary.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReportSummary {
    pub total_slots: usize,
    pub matched_pages: usize,
    pub inserted_pages: usize,
    pub deleted_pages: usize,
    pub text_mode_pages: usize,
    pub pixel_mode_pages: usize,
    pub pages_with_diffs: usize,
    pub pages_exceeding_tolerance: usize,
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub pages_with_rule_diffs: usize,
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub pages_with_font_diffs: usize,
    pub max_page_diff_ratio: f64,
    pub mean_page_diff_ratio: f64,
}

/// Top-level deterministic report written to `report.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComparisonReport {
    pub schema_version: u32,
    pub backend: String,
    pub mode_requested: DiffMode,
    pub dpi: u32,
    pub max_diff_ratio: f64,
    pub pixel_threshold: u8,
    #[serde(default = "default_true")]
    pub check_fonts: bool,
    #[serde(default = "default_font_size_tolerance")]
    pub font_size_tolerance: f64,
    pub baseline_file: String,
    pub generated_file: String,
    pub baseline_page_count: usize,
    pub generated_page_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rules_file: Option<String>,
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub excluded_zone_rules_count: usize,
    pub passed: bool,
    #[serde(default)]
    pub result: ComparisonResult,
    pub summary: ReportSummary,
    pub pages: Vec<PageReport>,
}

impl ComparisonReport {
    pub fn compute_result(passed: bool, pages_with_rule_diffs: usize) -> ComparisonResult {
        if !passed {
            ComparisonResult::Fail
        } else if pages_with_rule_diffs > 0 {
            ComparisonResult::Rule
        } else {
            ComparisonResult::Pass
        }
    }

    pub fn build_summary(pages: &[PageReport]) -> ReportSummary {
        let mut matched_pages = 0usize;
        let mut inserted_pages = 0usize;
        let mut deleted_pages = 0usize;
        let mut text_mode_pages = 0usize;
        let mut pixel_mode_pages = 0usize;
        let mut pages_with_diffs = 0usize;
        let mut pages_exceeding_tolerance = 0usize;
        let mut pages_with_rule_diffs = 0usize;
        let mut pages_with_font_diffs = 0usize;
        let mut max_ratio = 0.0f64;
        let mut sum_ratio = 0.0f64;

        for p in pages {
            match p.status {
                PageStatus::Matched => matched_pages += 1,
                PageStatus::Inserted => inserted_pages += 1,
                PageStatus::Deleted => deleted_pages += 1,
            }
            match p.mode {
                PageDiffMode::Text => text_mode_pages += 1,
                PageDiffMode::Pixel => pixel_mode_pages += 1,
                PageDiffMode::Unmatched => {}
            }
            if p.diff_ratio > 0.0 || p.status != PageStatus::Matched {
                pages_with_diffs += 1;
            }
            if p.exceeds_tolerance {
                pages_exceeding_tolerance += 1;
            }
            if p.excluded_diff_detected {
                pages_with_rule_diffs += 1;
            }
            if p.text_diff
                .as_ref()
                .is_some_and(|td| td.font_changed_words > 0)
            {
                pages_with_font_diffs += 1;
            }
            if p.diff_ratio > max_ratio {
                max_ratio = p.diff_ratio;
            }
            sum_ratio += p.diff_ratio;
        }

        let mean_ratio = if pages.is_empty() {
            0.0
        } else {
            sum_ratio / (pages.len() as f64)
        };

        ReportSummary {
            total_slots: pages.len(),
            matched_pages,
            inserted_pages,
            deleted_pages,
            text_mode_pages,
            pixel_mode_pages,
            pages_with_diffs,
            pages_exceeding_tolerance,
            pages_with_rule_diffs,
            pages_with_font_diffs,
            max_page_diff_ratio: round_f64(max_ratio, 6),
            mean_page_diff_ratio: round_f64(mean_ratio, 6),
        }
    }
}

/// Write `report.json` deterministically inside `out_dir`.
pub fn write_report(out_dir: &Path, report: &ComparisonReport) -> Result<PathBuf, AppError> {
    fs::create_dir_all(out_dir).map_err(|source| AppError::Io {
        path: out_dir.to_path_buf(),
        source,
    })?;
    let report_path = out_dir.join("report.json");
    let mut json = serde_json::to_string_pretty(report)
        .map_err(|e| AppError::SerializationError(e.to_string()))?;
    json.push('\n');
    fs::write(&report_path, json).map_err(|source| AppError::Io {
        path: report_path.clone(),
        source,
    })?;
    Ok(report_path)
}

/// Format a concise deterministic summary suitable for CI stdout logs.
pub fn format_ci_summary(report: &ComparisonReport) -> String {
    let status = report.result.as_upper_str();
    let mut out = String::new();
    out.push_str(&format!(
        "pdf-diff-ci [{status}] baseline={} ({}p) vs generated={} ({}p)\n",
        report.baseline_file,
        report.baseline_page_count,
        report.generated_file,
        report.generated_page_count,
    ));
    out.push_str(&format!(
        "  backend={} mode={:?} dpi={} max_diff_ratio={:.6} pixel_threshold={}\n",
        report.backend,
        report.mode_requested,
        report.dpi,
        report.max_diff_ratio,
        report.pixel_threshold,
    ));
    out.push_str(&format!(
        "  slots={} matched={} inserted={} deleted={} text_pages={} pixel_pages={}\n",
        report.summary.total_slots,
        report.summary.matched_pages,
        report.summary.inserted_pages,
        report.summary.deleted_pages,
        report.summary.text_mode_pages,
        report.summary.pixel_mode_pages,
    ));
    let font_note = if report.summary.pages_with_font_diffs > 0 {
        format!(
            " pages_with_font_diffs={}",
            report.summary.pages_with_font_diffs
        )
    } else {
        String::new()
    };
    out.push_str(&format!(
        "  pages_with_diffs={} pages_exceeding_tolerance={} max_page_diff_ratio={:.6}{font_note}\n",
        report.summary.pages_with_diffs,
        report.summary.pages_exceeding_tolerance,
        report.summary.max_page_diff_ratio,
    ));
    if let Some(rules_file) = &report.rules_file {
        if report.summary.pages_with_rule_diffs > 0 {
            out.push_str(&format!(
                "  rules={} ({} exclude zone(s), pages_with_rule_diffs={})\n",
                rules_file, report.excluded_zone_rules_count, report.summary.pages_with_rule_diffs
            ));
        } else {
            out.push_str(&format!(
                "  rules={} ({} exclude zone(s))\n",
                rules_file, report.excluded_zone_rules_count
            ));
        }
    }
    out
}

const REPORT_CSS: &str = r#"
:root { color-scheme: light; }
body { font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, sans-serif; margin: 24px; color: #1f2328; background: #f6f8fa; }
.container { max-width: 1400px; margin: 0 auto; }
.header { display: flex; flex-wrap: wrap; align-items: center; justify-content: space-between; gap: 12px; margin-bottom: 16px; }
h1 { margin: 0; font-size: 1.5rem; }
.badge { display: inline-block; padding: 3px 10px; border-radius: 999px; font-size: 0.78rem; font-weight: 700; text-transform: uppercase; letter-spacing: 0.03em; }
.badge-pass { background: #dafbe1; color: #116329; border: 1px solid #4ac26b; }
.badge-rule { background: #fff8c5; color: #9a6700; border: 1px solid #d4a72c; }
.badge-fail { background: #ffebe9; color: #cf222e; border: 1px solid #ff8182; }
.badge-inserted { background: #ddf4ff; color: #0969da; border: 1px solid #54aeff; }
.badge-deleted { background: #fff8c5; color: #9a6700; border: 1px solid #d4a72c; }
.badge-neutral { background: #eaeef2; color: #57606a; border: 1px solid #d0d7de; }
.summary-grid { display: grid; grid-template-columns: repeat(auto-fit, minmax(210px, 1fr)); gap: 10px; margin-bottom: 20px; }
.card { background: #ffffff; border: 1px solid #d0d7de; border-radius: 6px; padding: 10px 14px; }
.card-label { font-size: 0.75rem; color: #57606a; text-transform: uppercase; letter-spacing: 0.03em; margin-bottom: 4px; }
.card-value { font-size: 0.95rem; font-weight: 600; word-break: break-word; }
.table-wrap { background: #ffffff; border: 1px solid #d0d7de; border-radius: 6px; overflow-x: auto; }
table { width: 100%; border-collapse: collapse; font-size: 0.875rem; }
th, td { padding: 9px 12px; border-bottom: 1px solid #d0d7de; text-align: left; vertical-align: top; }
thead th { background: #f6f8fa; font-weight: 600; color: #24292f; white-space: nowrap; }
tbody tr:nth-child(even) { background: #fbfcfd; }
tbody tr.row-rule { background: #fffdf0; }
tbody tr.row-fail { background: #fff8f8; }
.mono { font-family: ui-monospace, SFMono-Regular, Menlo, Consolas, monospace; font-size: 0.82rem; white-space: nowrap; }
details { margin-top: 4px; }
summary { cursor: pointer; color: #0969da; font-size: 0.82rem; }
.diff-list { margin: 6px 0 0 0; padding-left: 18px; font-size: 0.8rem; }
.diff-list li { margin-bottom: 3px; }
.diff-del { background: #ffebe9; color: #82071e; padding: 1px 4px; border-radius: 3px; }
.diff-ins { background: #dafbe1; color: #116329; padding: 1px 4px; border-radius: 3px; }
.diff-font { background: #fbefff; color: #6639ba; padding: 1px 4px; border-radius: 3px; }
.diff-thumb { display: block; margin-top: 6px; max-width: 340px; max-height: 220px; border: 1px solid #d0d7de; border-radius: 4px; background: #ffffff; }
.muted { color: #57606a; }
"#;

/// Escape dynamic text for safe insertion into HTML text nodes and double-quoted attributes.
pub fn escape_html(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

/// Allow-list validator for relative diff PNG paths embedded into HTML attributes.
fn is_safe_relative_diff_image(path: &str) -> bool {
    path.starts_with("diffs/")
        && path.ends_with(".png")
        && !path.contains("..")
        && !path.contains('\\')
        && !path.contains(':')
        && path
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'/'))
}

fn sha256_digest(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = data.to_vec();
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for block in padded.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for (i, chunk) in block.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(*chunk);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

fn encode_base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = if chunk.len() > 1 {
            u32::from(chunk[1])
        } else {
            0
        };
        let b2 = if chunk.len() > 2 {
            u32::from(chunk[2])
        } else {
            0
        };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((triple >> 6) & 0x3f) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(triple & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    out
}

fn format_opt_page(page: Option<usize>) -> String {
    match page {
        Some(p) => (p + 1).to_string(),
        None => "—".to_string(),
    }
}

/// Render a deterministic, self-contained, XSS-safe HTML5 report with results in a table.
pub fn render_html_report(report: &ComparisonReport) -> String {
    let css_hash = encode_base64(&sha256_digest(REPORT_CSS.as_bytes()));
    let overall_badge = match report.result {
        ComparisonResult::Pass => r#"<span class="badge badge-pass">PASS</span>"#,
        ComparisonResult::Rule => r#"<span class="badge badge-rule">RULE</span>"#,
        ComparisonResult::Fail => r#"<span class="badge badge-fail">FAIL</span>"#,
    };

    let mode_label = match report.mode_requested {
        DiffMode::Auto => "auto",
        DiffMode::Text => "text",
        DiffMode::Pixel => "pixel",
    };

    let mut html = String::with_capacity(8192);
    let _ = writeln!(html, "<!DOCTYPE html>");
    let _ = writeln!(html, r#"<html lang="en">"#);
    let _ = writeln!(html, "<head>");
    let _ = writeln!(html, r#"  <meta charset="utf-8">"#);
    let _ = writeln!(
        html,
        r#"  <meta name="viewport" content="width=device-width, initial-scale=1">"#
    );
    let _ = writeln!(
        html,
        r#"  <meta http-equiv="Content-Security-Policy" content="default-src 'none'; script-src 'none'; object-src 'none'; base-uri 'none'; form-action 'none'; img-src 'self'; style-src 'sha256-{css_hash}';">"#
    );
    let _ = writeln!(html, "  <title>pdf-diff-ci Report</title>");
    let _ = writeln!(html, "  <style>{REPORT_CSS}</style>");
    let _ = writeln!(html, "</head>");
    let _ = writeln!(html, "<body>");
    let _ = writeln!(html, r#"<div class="container">"#);

    let _ = writeln!(html, r#"  <div class="header">"#);
    let _ = writeln!(html, "    <h1>pdf-diff-ci Comparison Report</h1>");
    let _ = writeln!(html, "    <div>{overall_badge}</div>");
    let _ = writeln!(html, "  </div>");

    // Summary cards
    let _ = writeln!(html, r#"  <div class="summary-grid">"#);
    let mut cards = vec![
        (
            "Baseline PDF",
            format!(
                "{} ({} pages)",
                escape_html(&report.baseline_file),
                report.baseline_page_count
            ),
        ),
        (
            "Generated PDF",
            format!(
                "{} ({} pages)",
                escape_html(&report.generated_file),
                report.generated_page_count
            ),
        ),
        (
            "Settings",
            format!(
                "backend={}, mode={}, dpi={}, tol={:.6}, px_thresh={}, {}",
                escape_html(&report.backend),
                mode_label,
                report.dpi,
                report.max_diff_ratio,
                report.pixel_threshold,
                if report.check_fonts {
                    format!("fonts=check(±{:.2}pt)", report.font_size_tolerance)
                } else {
                    "fonts=ignored".to_string()
                }
            ),
        ),
        (
            "Alignment Slots",
            format!(
                "total={}, matched={}, inserted={}, deleted={}",
                report.summary.total_slots,
                report.summary.matched_pages,
                report.summary.inserted_pages,
                report.summary.deleted_pages
            ),
        ),
        (
            "Routing & Diffs",
            format!(
                "text={}, pixel={}, with_diffs={}, exceeding_tol={}",
                report.summary.text_mode_pages,
                report.summary.pixel_mode_pages,
                report.summary.pages_with_diffs,
                report.summary.pages_exceeding_tolerance
            ),
        ),
        (
            "Diff Ratio Stats",
            format!(
                "max={:.6}, mean={:.6}",
                report.summary.max_page_diff_ratio, report.summary.mean_page_diff_ratio
            ),
        ),
    ];
    if let Some(rules_file) = &report.rules_file {
        let val = if report.summary.pages_with_rule_diffs > 0 {
            format!(
                "{} ({} zone(s), {} page(s) with rule diffs)",
                escape_html(rules_file),
                report.excluded_zone_rules_count,
                report.summary.pages_with_rule_diffs
            )
        } else {
            format!(
                "{} ({} zone(s))",
                escape_html(rules_file),
                report.excluded_zone_rules_count
            )
        };
        cards.push(("Exclusion Rules", val));
    }
    for (label, value) in cards {
        let _ = writeln!(
            html,
            r#"    <div class="card"><div class="card-label">{label}</div><div class="card-value">{value}</div></div>"#
        );
    }
    let _ = writeln!(html, "  </div>");

    // Results table
    let _ = writeln!(html, r#"  <div class="table-wrap">"#);
    let _ = writeln!(html, "    <table>");
    let _ = writeln!(html, "      <thead>");
    let _ = writeln!(html, "        <tr>");
    for col in [
        "Slot",
        "Status",
        "Pages (Base → Gen)",
        "Mode",
        "Alignment Sim",
        "Diff Ratio",
        "Result",
        "Details",
        "Visual Diff",
    ] {
        let _ = writeln!(html, "          <th>{col}</th>");
    }
    let _ = writeln!(html, "        </tr>");
    let _ = writeln!(html, "      </thead>");
    let _ = writeln!(html, "      <tbody>");

    for page in &report.pages {
        let row_class = match page.result {
            ComparisonResult::Fail => r#" class="row-fail""#,
            ComparisonResult::Rule => r#" class="row-rule""#,
            ComparisonResult::Pass => "",
        };
        let status_badge = match page.status {
            PageStatus::Matched => r#"<span class="badge badge-neutral">matched</span>"#,
            PageStatus::Inserted => r#"<span class="badge badge-inserted">inserted</span>"#,
            PageStatus::Deleted => r#"<span class="badge badge-deleted">deleted</span>"#,
        };
        let mode_str = match page.mode {
            PageDiffMode::Text => "text",
            PageDiffMode::Pixel => "pixel",
            PageDiffMode::Unmatched => "unmatched",
        };
        let sim_str = match page.alignment_similarity {
            Some(s) => format!("{s:.4}"),
            None => "—".to_string(),
        };
        let result_badge = match page.result {
            ComparisonResult::Pass => r#"<span class="badge badge-pass">PASS</span>"#,
            ComparisonResult::Rule => r#"<span class="badge badge-rule">RULE</span>"#,
            ComparisonResult::Fail => r#"<span class="badge badge-fail">FAIL</span>"#,
        };
        let pages_cell = format!(
            "{} → {}",
            format_opt_page(page.baseline_page),
            format_opt_page(page.generated_page)
        );

        let mut details = String::new();
        if let Some(td) = &page.text_diff {
            if td.font_changed_words > 0 {
                let _ = write!(
                    details,
                    "+{} / -{} / ~{} words, {} font (base {}, gen {})",
                    td.inserted_words,
                    td.deleted_words,
                    td.replaced_words,
                    td.font_changed_words,
                    td.baseline_word_count,
                    td.generated_word_count
                );
            } else {
                let _ = write!(
                    details,
                    "+{} / -{} / ~{} words (base {}, gen {})",
                    td.inserted_words,
                    td.deleted_words,
                    td.replaced_words,
                    td.baseline_word_count,
                    td.generated_word_count
                );
            }
            if !td.diffs.is_empty() {
                const MAX_DISPLAY_DIFFS: usize = 50;
                let _ = write!(
                    details,
                    "<details><summary>View {} word diff(s)</summary><ul class=\"diff-list\">",
                    td.diffs.len()
                );
                for entry in td.diffs.iter().take(MAX_DISPLAY_DIFFS) {
                    let op_name = match entry.op {
                        WordDiffOp::Insert => "insert",
                        WordDiffOp::Delete => "delete",
                        WordDiffOp::Replace => "replace",
                        WordDiffOp::FontChange => "font_change",
                    };
                    let base_txt = escape_html(&entry.baseline_words.join(" "));
                    let gen_txt = escape_html(&entry.generated_words.join(" "));
                    match entry.op {
                        WordDiffOp::Insert => {
                            let _ = write!(
                                details,
                                "<li><strong>{op_name}:</strong> <span class=\"diff-ins\">{gen_txt}</span></li>"
                            );
                        }
                        WordDiffOp::Delete => {
                            let _ = write!(
                                details,
                                "<li><strong>{op_name}:</strong> <span class=\"diff-del\">{base_txt}</span></li>"
                            );
                        }
                        WordDiffOp::Replace => {
                            let _ = write!(
                                details,
                                "<li><strong>{op_name}:</strong> <span class=\"diff-del\">{base_txt}</span> → <span class=\"diff-ins\">{gen_txt}</span></li>"
                            );
                        }
                        WordDiffOp::FontChange => {
                            let base_font_str = entry
                                .baseline_font
                                .as_ref()
                                .map(FontStyle::display_summary)
                                .unwrap_or_else(|| "unknown".to_string());
                            let gen_font_str = entry
                                .generated_font
                                .as_ref()
                                .map(FontStyle::display_summary)
                                .unwrap_or_else(|| "unknown".to_string());
                            let base_font_esc = escape_html(&base_font_str);
                            let gen_font_esc = escape_html(&gen_font_str);
                            let _ = write!(
                                details,
                                "<li><strong>{op_name}:</strong> <span class=\"diff-font\">{base_txt}</span> <span class=\"muted\">({base_font_esc} → {gen_font_esc})</span></li>"
                            );
                        }
                    }
                }
                if td.diffs.len() > MAX_DISPLAY_DIFFS {
                    let remaining = td.diffs.len() - MAX_DISPLAY_DIFFS;
                    let _ = write!(
                        details,
                        "<li class=\"muted\">... and {remaining} more in report.json</li>"
                    );
                }
                details.push_str("</ul></details>");
            }
        } else if let Some(pd) = &page.pixel_diff {
            let _ = write!(
                details,
                "{}/{} px, align (dx={}, dy={}, rot={:.2}°), {} box(es)",
                pd.changed_pixels,
                pd.total_pixels,
                pd.alignment.dx,
                pd.alignment.dy,
                pd.alignment.rotation_deg,
                pd.diff_boxes.len()
            );
        } else {
            match page.status {
                PageStatus::Inserted => details.push_str("Inserted in generated PDF"),
                PageStatus::Deleted => details.push_str("Deleted from baseline PDF"),
                PageStatus::Matched => details.push('—'),
            }
        }
        if let Some(routing) = &page.routing {
            let _ = write!(
                details,
                " <span class=\"muted\">[{}]</span>",
                escape_html(&routing.reason)
            );
        }
        if !page.excluded_zones.is_empty() {
            let names: Vec<String> = page
                .excluded_zones
                .iter()
                .filter_map(|z| z.name.as_deref())
                .map(escape_html)
                .collect();
            let diff_note = if page.excluded_diff_detected {
                " (diff in excluded zone)"
            } else {
                ""
            };
            if names.is_empty() {
                let _ = write!(
                    details,
                    " <span class=\"muted\">[excluded: {} zone(s){diff_note}]</span>",
                    page.excluded_zones.len()
                );
            } else {
                let _ = write!(
                    details,
                    " <span class=\"muted\">[excluded: {} zone(s): {}{diff_note}]</span>",
                    page.excluded_zones.len(),
                    names.join(", ")
                );
            }
        }

        let visual_cell = match &page.diff_image {
            Some(rel) if is_safe_relative_diff_image(rel) => {
                let esc = escape_html(rel);
                format!(
                    r#"<a href="{esc}" target="_blank" rel="noopener noreferrer">Open PNG</a><details><summary>Preview</summary><img class="diff-thumb" src="{esc}" alt="Visual diff for slot {}" loading="lazy"></details>"#,
                    page.slot_index + 1
                )
            }
            _ => "—".to_string(),
        };

        let _ = writeln!(html, "        <tr{row_class}>");
        let _ = writeln!(
            html,
            "          <td class=\"mono\">{}</td>",
            page.slot_index + 1
        );
        let _ = writeln!(html, "          <td>{status_badge}</td>");
        let _ = writeln!(html, "          <td class=\"mono\">{pages_cell}</td>");
        let _ = writeln!(html, "          <td class=\"mono\">{mode_str}</td>");
        let _ = writeln!(html, "          <td class=\"mono\">{sim_str}</td>");
        let _ = writeln!(
            html,
            "          <td class=\"mono\">{:.6}</td>",
            page.diff_ratio
        );
        let _ = writeln!(html, "          <td>{result_badge}</td>");
        let _ = writeln!(html, "          <td>{details}</td>");
        let _ = writeln!(html, "          <td>{visual_cell}</td>");
        let _ = writeln!(html, "        </tr>");
    }

    let _ = writeln!(html, "      </tbody>");
    let _ = writeln!(html, "    </table>");
    let _ = writeln!(html, "  </div>");
    let _ = writeln!(html, "</div>");
    let _ = writeln!(html, "</body>");
    let _ = writeln!(html, "</html>");
    html
}

/// Write `report.html` deterministically inside `out_dir`.
pub fn write_html_report(out_dir: &Path, report: &ComparisonReport) -> Result<PathBuf, AppError> {
    fs::create_dir_all(out_dir).map_err(|source| AppError::Io {
        path: out_dir.to_path_buf(),
        source,
    })?;
    let report_path = out_dir.join("report.html");
    let html = render_html_report(report);
    fs::write(&report_path, html).map_err(|source| AppError::Io {
        path: report_path.clone(),
        source,
    })?;
    Ok(report_path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_round_normalizes_negative_zero() {
        assert_eq!(round_f64(-0.0, 6).to_bits(), 0.0f64.to_bits());
        assert_eq!(round_f32(-0.0, 2).to_bits(), 0.0f32.to_bits());
        assert_eq!(round_f64(0.1234567, 6), 0.123457);
    }

    #[test]
    fn test_bounding_box_normalization_and_union() {
        let a = BoundingBox::new(50.0, 40.0, 10.0, 20.0);
        assert_eq!(a.x0, 10.0);
        assert_eq!(a.x1, 50.0);
        assert_eq!(a.y0, 20.0);
        assert_eq!(a.y1, 40.0);
        assert_eq!(a.area(), 800.0);

        let b = BoundingBox::new(40.0, 30.0, 70.0, 60.0);
        let u = a.union(&b);
        assert_eq!(u, BoundingBox::new(10.0, 20.0, 70.0, 60.0));
    }

    #[test]
    fn test_sha256_known_vector() {
        let digest = sha256_digest(b"abc");
        let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(
            hex,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn test_html_report_renders_table_and_escapes_xss() {
        let pages = vec![
            PageReport {
                slot_index: 0,
                status: PageStatus::Matched,
                mode: PageDiffMode::Text,
                baseline_page: Some(0),
                generated_page: Some(0),
                alignment_similarity: Some(0.95),
                diff_ratio: 0.05,
                exceeds_tolerance: true,
                result: ComparisonResult::Fail,
                excluded_diff_detected: false,
                routing: Some(RoutingMetrics {
                    baseline_words: 20,
                    generated_words: 20,
                    baseline_text_coverage: 0.25,
                    generated_text_coverage: 0.25,
                    baseline_noise_ratio: 0.0,
                    generated_noise_ratio: 0.0,
                    reason: "both_pages_accessible_low_noise".to_string(),
                }),
                text_diff: Some(TextDiffSummary {
                    coordinate_space: "top_left_pdf_points".to_string(),
                    baseline_word_count: 20,
                    generated_word_count: 20,
                    inserted_words: 0,
                    deleted_words: 0,
                    replaced_words: 1,
                    font_changed_words: 1,
                    diffs: vec![
                        WordDiffEntry {
                            op: WordDiffOp::Replace,
                            baseline_words: vec!["<script>alert(1)</script>".to_string()],
                            generated_words: vec!["\" onmouseover=\"alert(1)".to_string()],
                            baseline_bboxes: vec![BoundingBox::new(10.0, 10.0, 40.0, 22.0)],
                            generated_bboxes: vec![BoundingBox::new(10.0, 10.0, 40.0, 22.0)],
                            baseline_font: None,
                            generated_font: None,
                        },
                        WordDiffEntry {
                            op: WordDiffOp::FontChange,
                            baseline_words: vec!["Total".to_string()],
                            generated_words: vec!["Total".to_string()],
                            baseline_bboxes: vec![BoundingBox::new(50.0, 10.0, 80.0, 22.0)],
                            generated_bboxes: vec![BoundingBox::new(50.0, 10.0, 80.0, 22.0)],
                            baseline_font: Some(FontStyle::new(
                                "<script>font</script>",
                                12.0,
                                false,
                                false,
                            )),
                            generated_font: Some(FontStyle::new("Times-Bold", 14.0, true, false)),
                        },
                    ],
                    highlight_boxes_baseline: vec![BoundingBox::new(10.0, 10.0, 40.0, 22.0)],
                    highlight_boxes_generated: vec![BoundingBox::new(10.0, 10.0, 40.0, 22.0)],
                }),
                pixel_diff: None,
                excluded_zones: vec![AppliedExcludedZone {
                    name: Some("<img src=x onerror=alert(1)>".to_string()),
                    bbox: BoundingBox::new(0.0, 0.0, 50.0, 20.0),
                }],
                diff_image: Some("diffs/page_0001_text_diff.png".to_string()),
            },
            PageReport {
                slot_index: 1,
                status: PageStatus::Matched,
                mode: PageDiffMode::Pixel,
                baseline_page: Some(1),
                generated_page: Some(1),
                alignment_similarity: Some(0.99),
                diff_ratio: 0.0,
                exceeds_tolerance: false,
                result: ComparisonResult::Rule,
                excluded_diff_detected: true,
                routing: None,
                text_diff: None,
                pixel_diff: Some(PixelDiffSummary {
                    coordinate_space: "top_left_pixels".to_string(),
                    dpi: 150,
                    threshold: 24,
                    width: 600,
                    height: 800,
                    alignment: PixelAlignment {
                        dx: 1,
                        dy: -2,
                        rotation_deg: 0.0,
                    },
                    changed_pixels: 0,
                    total_pixels: 480000,
                    changed_pixel_ratio: 0.0,
                    diff_boxes: Vec::new(),
                }),
                excluded_zones: Vec::new(),
                // Attempted path traversal should be rejected by allow-list validator
                diff_image: Some("../etc/passwd".to_string()),
            },
        ];

        let summary = ComparisonReport::build_summary(&pages);
        let report = ComparisonReport {
            schema_version: 1,
            backend: "pdf-oxide".to_string(),
            mode_requested: DiffMode::Auto,
            dpi: 150,
            max_diff_ratio: 0.001,
            pixel_threshold: 24,
            check_fonts: true,
            font_size_tolerance: 0.25,
            baseline_file: "base<script>alert(1)</script>.pdf".to_string(),
            generated_file: "gen\"onmouseover=alert(1).pdf".to_string(),
            baseline_page_count: 2,
            generated_page_count: 2,
            rules_file: Some("rules<script>alert(1)</script>.yaml".to_string()),
            excluded_zone_rules_count: 1,
            passed: false,
            result: ComparisonResult::Fail,
            summary,
            pages,
        };

        let html = render_html_report(&report);
        assert!(html.contains("<table>"));
        assert!(html.contains("<thead>"));
        assert!(html.contains("<tbody>"));
        assert!(html.contains("script-src 'none'"));
        assert!(html.contains("style-src 'sha256-"));
        assert!(!html.contains("'unsafe-inline'"));
        assert!(!html.contains("<script>"));
        assert!(!html.contains("<img src=x onerror=alert(1)>"));
        assert!(!html.contains("onmouseover=\"alert"));
        assert!(html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
        assert!(html.contains("&lt;script&gt;font&lt;/script&gt;"));
        assert!(html.contains("class=\"diff-font\""));
        assert!(html.contains("Times-Bold 14pt bold"));
        assert!(html.contains("&lt;img src=x onerror=alert(1)&gt;"));
        assert!(html.contains("&quot; onmouseover=&quot;alert(1)"));
        assert!(html.contains("Exclusion Rules"));
        assert!(html.contains(r#"href="diffs/page_0001_text_diff.png""#));
        assert!(!html.contains("../etc/passwd"));
        assert!(html.contains("badge-rule"));
        assert!(html.contains(">RULE<"));
        assert!(html.contains(r#"class="row-rule""#));

        // Overall RULE badge when passed=true and pages_with_rule_diffs > 0
        let mut rule_report = report.clone();
        rule_report.passed = true;
        rule_report.result = ComparisonResult::Rule;
        rule_report.pages[0].exceeds_tolerance = false;
        rule_report.pages[0].result = ComparisonResult::Pass;
        let rule_html = render_html_report(&rule_report);
        assert!(rule_html.contains(r#"<span class="badge badge-rule">RULE</span>"#));
        assert!(!rule_html.contains(r#"<span class="badge badge-fail">FAIL</span>"#));
    }

    #[test]
    fn test_normalize_font_name_and_font_style() {
        assert_eq!(
            normalize_font_name("/ABCDEF+Helvetica-Bold"),
            "Helvetica-Bold"
        );
        assert_eq!(
            normalize_font_name("XYZQRS+TimesNewRomanPSMT"),
            "TimesNewRomanPSMT"
        );
        assert_eq!(normalize_font_name("ABCDE+Helvetica"), "ABCDE+Helvetica");
        assert_eq!(normalize_font_name("abcdef+Helvetica"), "abcdef+Helvetica");
        assert_eq!(normalize_font_name("ABCDEF+"), "ABCDEF+");
        assert_eq!(normalize_font_name("  /Arial+Bold  "), "Arial+Bold");

        let bold_italic = FontStyle::new("ABCDEF+Helvetica-BoldOblique", 12.004, false, false);
        assert_eq!(bold_italic.name, "Helvetica-BoldOblique");
        assert_eq!(bold_italic.size_pt, 12.0);
        assert!(bold_italic.bold);
        assert!(bold_italic.italic);
        assert_eq!(
            bold_italic.display_summary(),
            "Helvetica-BoldOblique 12pt bold italic"
        );

        let plain = FontStyle::new("Times-Roman", -0.0, false, false);
        assert_eq!(plain.size_pt.to_bits(), 0.0f32.to_bits());
        assert!(!plain.bold);
        assert!(!plain.italic);
        assert_eq!(plain.display_summary(), "Times-Roman 0pt");
    }
}
