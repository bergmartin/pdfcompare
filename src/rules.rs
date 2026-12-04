use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use image::{Rgba, RgbaImage};
use serde::de::{self, Deserializer, SeqAccess, Visitor};
use serde::{Deserialize, Serialize, Serializer};

use crate::pdf_backend::{is_garbled_char, AppError, PageTextData, PageWord};
use crate::report::{round_f64, BoundingBox, ComparisonReport, PageStatus};
use crate::text_diff::{fonts_match, FontDiffConfig};

/// Units for exclusion zone coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CoordUnits {
    #[default]
    #[serde(alias = "pt")]
    Points,
    #[serde(alias = "px")]
    Pixels,
    #[serde(alias = "pct")]
    Percent,
    #[serde(alias = "ratio")]
    Normalized,
}

/// Origin convention for exclusion zone coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
pub enum CoordOrigin {
    #[default]
    #[serde(rename = "top_left", alias = "top-left")]
    TopLeft,
    #[serde(rename = "bottom_left", alias = "bottom-left")]
    BottomLeft,
}

/// Page selector controlling which 0-based page indices a rule applies to.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum PageSelector {
    #[default]
    All,
    First,
    Last,
    Odd,
    Even,
    /// 1-based page number (`>= 1`).
    Page(usize),
    /// 1-based inclusive range (`1 <= start <= end`).
    Range(usize, usize),
    List(Vec<PageSelector>),
}

impl PageSelector {
    /// Check if this selector matches a 0-based `page_index` in a document with `page_count` pages.
    pub fn matches(&self, page_index: usize, page_count: usize) -> bool {
        if page_count == 0 || page_index >= page_count {
            return false;
        }
        let one_based = page_index + 1;
        match self {
            PageSelector::All => true,
            PageSelector::First => one_based == 1,
            PageSelector::Last => one_based == page_count,
            PageSelector::Odd => !one_based.is_multiple_of(2),
            PageSelector::Even => one_based.is_multiple_of(2),
            PageSelector::Page(p) => one_based == *p,
            PageSelector::Range(start, end) => one_based >= *start && one_based <= *end,
            PageSelector::List(items) => items
                .iter()
                .any(|item| item.matches(page_index, page_count)),
        }
    }

    fn parse_token(token: &str) -> Result<Self, String> {
        let trimmed = token.trim();
        if trimmed.is_empty() {
            return Err("page selector token cannot be empty".to_string());
        }
        let lower = trimmed.to_ascii_lowercase();
        match lower.as_str() {
            "all" | "*" => return Ok(PageSelector::All),
            "first" => return Ok(PageSelector::First),
            "last" => return Ok(PageSelector::Last),
            "odd" => return Ok(PageSelector::Odd),
            "even" => return Ok(PageSelector::Even),
            _ => {}
        }

        if let Some((start_s, end_s)) = trimmed.split_once('-') {
            let start = start_s
                .trim()
                .parse::<usize>()
                .map_err(|_| format!("invalid page range '{trimmed}'"))?;
            let end = end_s
                .trim()
                .parse::<usize>()
                .map_err(|_| format!("invalid page range '{trimmed}'"))?;
            if start == 0 || end == 0 {
                return Err(format!(
                    "page numbers are 1-based and must be >= 1 in '{trimmed}'"
                ));
            }
            if start > end {
                return Err(format!(
                    "invalid page range '{trimmed}': start ({start}) exceeds end ({end})"
                ));
            }
            return Ok(PageSelector::Range(start, end));
        }

        let page = trimmed
            .parse::<usize>()
            .map_err(|_| format!("invalid page selector '{trimmed}'"))?;
        if page == 0 {
            return Err("page numbers are 1-based and must be >= 1 (got 0)".to_string());
        }
        Ok(PageSelector::Page(page))
    }

    fn parse_str(s: &str) -> Result<Self, String> {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            return Err("page selector string cannot be empty".to_string());
        }
        if trimmed.contains(',') {
            let mut items = Vec::new();
            for part in trimmed.split(',') {
                items.push(Self::parse_token(part)?);
            }
            Ok(PageSelector::List(items))
        } else {
            Self::parse_token(trimmed)
        }
    }

    fn to_compact_string(&self) -> String {
        match self {
            PageSelector::All => "all".to_string(),
            PageSelector::First => "first".to_string(),
            PageSelector::Last => "last".to_string(),
            PageSelector::Odd => "odd".to_string(),
            PageSelector::Even => "even".to_string(),
            PageSelector::Page(p) => p.to_string(),
            PageSelector::Range(a, b) => format!("{a}-{b}"),
            PageSelector::List(items) => items
                .iter()
                .map(PageSelector::to_compact_string)
                .collect::<Vec<_>>()
                .join(", "),
        }
    }
}

impl Serialize for PageSelector {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match self {
            PageSelector::Page(p) => serializer.serialize_u64(*p as u64),
            _ => serializer.serialize_str(&self.to_compact_string()),
        }
    }
}

impl<'de> Deserialize<'de> for PageSelector {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct PageSelectorVisitor;

        impl<'de> Visitor<'de> for PageSelectorVisitor {
            type Value = PageSelector;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str(
                    "null, a 1-based page integer, a selector string (e.g. 'all', '1', '1-3', 'last'), or a list of selectors",
                )
            }

            fn visit_unit<E>(self) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                Ok(PageSelector::All)
            }

            fn visit_none<E>(self) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                Ok(PageSelector::All)
            }

            fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                let page =
                    usize::try_from(v).map_err(|_| de::Error::custom("page index overflow"))?;
                if page == 0 {
                    return Err(de::Error::custom(
                        "page numbers are 1-based and must be >= 1 (got 0)",
                    ));
                }
                Ok(PageSelector::Page(page))
            }

            fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                if v <= 0 {
                    return Err(de::Error::custom(format!(
                        "page numbers are 1-based and must be >= 1 (got {v})"
                    )));
                }
                Ok(PageSelector::Page(v as usize))
            }

            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                PageSelector::parse_str(v).map_err(de::Error::custom)
            }

            fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
            where
                A: SeqAccess<'de>,
            {
                #[derive(Deserialize)]
                #[serde(untagged)]
                enum SeqItem {
                    Int(i64),
                    Str(String),
                }

                let mut items = Vec::new();
                while let Some(elem) = seq.next_element::<SeqItem>()? {
                    match elem {
                        SeqItem::Int(v) => {
                            if v <= 0 {
                                return Err(de::Error::custom(format!(
                                    "page numbers are 1-based and must be >= 1 (got {v})"
                                )));
                            }
                            items.push(PageSelector::Page(v as usize));
                        }
                        SeqItem::Str(s) => {
                            items.push(PageSelector::parse_str(&s).map_err(de::Error::custom)?);
                        }
                    }
                }
                if items.is_empty() {
                    return Err(de::Error::custom("page selector array cannot be empty"));
                }
                Ok(PageSelector::List(items))
            }
        }

        deserializer.deserialize_any(PageSelectorVisitor)
    }
}

/// A validated rectangular exclusion rule from a JSON or YAML rules file.
#[derive(Debug, Clone, PartialEq)]
pub struct ExcludeZone {
    pub name: Option<String>,
    pub pages: PageSelector,
    pub units: CoordUnits,
    pub origin: CoordOrigin,
    pub x0: f64,
    pub y0: f64,
    pub x1: f64,
    pub y1: f64,
}

/// Parsed comparison exclusion rules configuration.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RulesConfig {
    pub exclude_zones: Vec<ExcludeZone>,
}

/// Exclusion zone resolved into top-left PDF point coordinates (`1/72` inch).
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedZonePt {
    pub name: Option<String>,
    pub bbox: BoundingBox,
}

/// Exclusion zone resolved into top-left rasterized pixel coordinates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedZonePx {
    pub name: Option<String>,
    pub x0: u32,
    pub y0: u32,
    pub x1: u32,
    pub y1: u32,
}

/// Input format for parsing a rules file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RulesFormat {
    Json,
    Yaml,
    Auto,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawDefaults {
    units: Option<CoordUnits>,
    origin: Option<CoordOrigin>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawExcludeZone {
    name: Option<String>,
    pages: Option<PageSelector>,
    units: Option<CoordUnits>,
    origin: Option<CoordOrigin>,
    x0: Option<f64>,
    y0: Option<f64>,
    x1: Option<f64>,
    y1: Option<f64>,
    x: Option<f64>,
    y: Option<f64>,
    width: Option<f64>,
    height: Option<f64>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRulesFile {
    version: Option<u32>,
    #[serde(default)]
    defaults: RawDefaults,
    #[serde(default)]
    exclude_zones: Vec<RawExcludeZone>,
}

/// Load and validate a JSON or YAML exclusion rules file from `path`.
pub fn load_rules_file(path: &Path) -> Result<RulesConfig, AppError> {
    let contents = fs::read_to_string(path).map_err(|source| AppError::Io {
        path: path.to_path_buf(),
        source,
    })?;

    let format = match path
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("json") => RulesFormat::Json,
        Some("yaml" | "yml") => RulesFormat::Yaml,
        _ => RulesFormat::Auto,
    };

    parse_rules_str(&contents, format).map_err(|message| AppError::InvalidRules {
        path: path.to_path_buf(),
        message,
    })
}

/// Parse and validate rules from an in-memory JSON or YAML string.
pub fn parse_rules_str(input: &str, format: RulesFormat) -> Result<RulesConfig, String> {
    if input.trim().is_empty() {
        return Err("rules file is empty".to_string());
    }

    let raw: RawRulesFile = match format {
        RulesFormat::Json => {
            serde_json::from_str(input).map_err(|e| format!("JSON parse error: {e}"))?
        }
        RulesFormat::Yaml => {
            serde_saphyr::from_str(input).map_err(|e| format!("YAML parse error: {e}"))?
        }
        RulesFormat::Auto => match serde_json::from_str(input) {
            Ok(parsed) => parsed,
            Err(json_err) => serde_saphyr::from_str(input).map_err(|yaml_err| {
                format!("failed to parse as JSON ({json_err}) or YAML ({yaml_err})")
            })?,
        },
    };

    if let Some(version) = raw.version {
        if version != 1 {
            return Err(format!(
                "unsupported rules schema version {version} (expected 1)"
            ));
        }
    }

    let default_units = raw.defaults.units.unwrap_or_default();
    let default_origin = raw.defaults.origin.unwrap_or_default();

    let mut zones = Vec::with_capacity(raw.exclude_zones.len());
    for (idx, z) in raw.exclude_zones.into_iter().enumerate() {
        let label = z
            .name
            .as_deref()
            .map(|n| format!("exclude_zones[{idx}] ('{n}')"))
            .unwrap_or_else(|| format!("exclude_zones[{idx}]"));

        let units = z.units.unwrap_or(default_units);
        let origin = z.origin.unwrap_or(default_origin);
        let pages = z.pages.unwrap_or_default();

        let has_bounds = z.x0.is_some() || z.y0.is_some() || z.x1.is_some() || z.y1.is_some();
        let has_rect = z.x.is_some() || z.y.is_some() || z.width.is_some() || z.height.is_some();

        if has_bounds && has_rect {
            return Err(format!(
                "{label}: cannot mix (x0, y0, x1, y1) with (x, y, width, height)"
            ));
        }
        if !has_bounds && !has_rect {
            return Err(format!(
                "{label}: must specify either (x0, y0, x1, y1) or (x, y, width, height)"
            ));
        }

        let (x0, y0, x1, y1) = if has_bounds {
            let (Some(x0), Some(y0), Some(x1), Some(y1)) = (z.x0, z.y0, z.x1, z.y1) else {
                return Err(format!("{label}: must specify all four of x0, y0, x1, y1"));
            };
            validate_finite_nonneg(x0, &label, "x0")?;
            validate_finite_nonneg(y0, &label, "y0")?;
            validate_finite_nonneg(x1, &label, "x1")?;
            validate_finite_nonneg(y1, &label, "y1")?;
            if x1 <= x0 || y1 <= y0 {
                return Err(format!(
                    "{label}: requires x1 > x0 and y1 > y0 (got x0={x0}, y0={y0}, x1={x1}, y1={y1})"
                ));
            }
            (x0, y0, x1, y1)
        } else {
            let (Some(x), Some(y), Some(w), Some(h)) = (z.x, z.y, z.width, z.height) else {
                return Err(format!(
                    "{label}: must specify all four of x, y, width, height"
                ));
            };
            validate_finite_nonneg(x, &label, "x")?;
            validate_finite_nonneg(y, &label, "y")?;
            validate_finite_nonneg(w, &label, "width")?;
            validate_finite_nonneg(h, &label, "height")?;
            if w <= 0.0 || h <= 0.0 {
                return Err(format!(
                    "{label}: width and height must be > 0 (got width={w}, height={h})"
                ));
            }
            let x1 = x + w;
            let y1 = y + h;
            if !x1.is_finite() || !y1.is_finite() {
                return Err(format!("{label}: coordinates overflow finite f64 range"));
            }
            (x, y, x1, y1)
        };

        match units {
            CoordUnits::Percent => {
                if x1 > 100.0 || y1 > 100.0 {
                    return Err(format!(
                        "{label}: percent coordinates must be <= 100.0 (got x1={x1}, y1={y1})"
                    ));
                }
            }
            CoordUnits::Normalized => {
                if x1 > 1.0 || y1 > 1.0 {
                    return Err(format!(
                        "{label}: normalized coordinates must be <= 1.0 (got x1={x1}, y1={y1})"
                    ));
                }
            }
            CoordUnits::Points | CoordUnits::Pixels => {}
        }

        zones.push(ExcludeZone {
            name: z.name,
            pages,
            units,
            origin,
            x0,
            y0,
            x1,
            y1,
        });
    }

    Ok(RulesConfig {
        exclude_zones: zones,
    })
}

fn validate_finite_nonneg(val: f64, label: &str, field: &str) -> Result<(), String> {
    if !val.is_finite() || val < 0.0 {
        return Err(format!(
            "{label}: '{field}' must be a finite number >= 0 (got {val})"
        ));
    }
    Ok(())
}

impl RulesConfig {
    /// Resolve matching exclusion zones into top-left PDF point bounding boxes.
    pub fn resolve_for_page_pt(
        &self,
        page_index: usize,
        page_count: usize,
        width_pt: f32,
        height_pt: f32,
        dpi: u32,
    ) -> Vec<ResolvedZonePt> {
        let w = f64::from(width_pt.max(0.0));
        let h = f64::from(height_pt.max(0.0));
        let px_to_pt = 72.0 / f64::from(dpi.max(1));

        let mut out = Vec::new();
        for zone in &self.exclude_zones {
            if !zone.pages.matches(page_index, page_count) {
                continue;
            }
            let (sx0, sy0, sx1, sy1) = match zone.units {
                CoordUnits::Points => (zone.x0, zone.y0, zone.x1, zone.y1),
                CoordUnits::Pixels => (
                    zone.x0 * px_to_pt,
                    zone.y0 * px_to_pt,
                    zone.x1 * px_to_pt,
                    zone.y1 * px_to_pt,
                ),
                CoordUnits::Percent => (
                    zone.x0 * (w / 100.0),
                    zone.y0 * (h / 100.0),
                    zone.x1 * (w / 100.0),
                    zone.y1 * (h / 100.0),
                ),
                CoordUnits::Normalized => (zone.x0 * w, zone.y0 * h, zone.x1 * w, zone.y1 * h),
            };

            let (top_y0, top_y1) = match zone.origin {
                CoordOrigin::TopLeft => (sy0, sy1),
                CoordOrigin::BottomLeft => (h - sy1, h - sy0),
            };

            let cx0 = sx0.clamp(0.0, w) as f32;
            let cx1 = sx1.clamp(0.0, w) as f32;
            let cy0 = top_y0.clamp(0.0, h) as f32;
            let cy1 = top_y1.clamp(0.0, h) as f32;

            if cx1 > cx0 && cy1 > cy0 {
                out.push(ResolvedZonePt {
                    name: zone.name.clone(),
                    bbox: BoundingBox::new(cx0, cy0, cx1, cy1),
                });
            }
        }
        out
    }

    /// Resolve matching exclusion zones into top-left pixel rectangles (`[x0..x1, y0..y1)`).
    pub fn resolve_for_page_px(
        &self,
        page_index: usize,
        page_count: usize,
        width_px: u32,
        height_px: u32,
        dpi: u32,
    ) -> Vec<ResolvedZonePx> {
        let w = f64::from(width_px);
        let h = f64::from(height_px);
        let pt_to_px = f64::from(dpi) / 72.0;

        let mut out = Vec::new();
        for zone in &self.exclude_zones {
            if !zone.pages.matches(page_index, page_count) {
                continue;
            }
            let (sx0, sy0, sx1, sy1) = match zone.units {
                CoordUnits::Points => (
                    zone.x0 * pt_to_px,
                    zone.y0 * pt_to_px,
                    zone.x1 * pt_to_px,
                    zone.y1 * pt_to_px,
                ),
                CoordUnits::Pixels => (zone.x0, zone.y0, zone.x1, zone.y1),
                CoordUnits::Percent => (
                    zone.x0 * (w / 100.0),
                    zone.y0 * (h / 100.0),
                    zone.x1 * (w / 100.0),
                    zone.y1 * (h / 100.0),
                ),
                CoordUnits::Normalized => (zone.x0 * w, zone.y0 * h, zone.x1 * w, zone.y1 * h),
            };

            let (top_y0, top_y1) = match zone.origin {
                CoordOrigin::TopLeft => (sy0, sy1),
                CoordOrigin::BottomLeft => (h - sy1, h - sy0),
            };

            let x0 = (sx0.floor().clamp(0.0, w)) as u32;
            let y0 = (top_y0.floor().clamp(0.0, h)) as u32;
            let x1 = (sx1.ceil().clamp(0.0, w)) as u32;
            let y1 = (top_y1.ceil().clamp(0.0, h)) as u32;

            if x1 > x0 && y1 > y0 {
                out.push(ResolvedZonePx {
                    name: zone.name.clone(),
                    x0,
                    y0,
                    x1,
                    y1,
                });
            }
        }
        out
    }
}

/// Return `true` if `word_bbox` falls inside any excluded zone (by center point or >= 50% area overlap).
pub fn word_is_excluded(word_bbox: &BoundingBox, zones: &[ResolvedZonePt]) -> bool {
    if zones.is_empty() {
        return false;
    }
    let cx = 0.5 * (word_bbox.x0 + word_bbox.x1);
    let cy = 0.5 * (word_bbox.y0 + word_bbox.y1);
    let word_area = word_bbox.area();

    for z in zones {
        let zb = &z.bbox;
        if cx >= zb.x0 && cx <= zb.x1 && cy >= zb.y0 && cy <= zb.y1 {
            return true;
        }
        if word_area > 0.0 {
            let ix0 = word_bbox.x0.max(zb.x0);
            let iy0 = word_bbox.y0.max(zb.y0);
            let ix1 = word_bbox.x1.min(zb.x1);
            let iy1 = word_bbox.y1.min(zb.y1);
            if ix1 > ix0 && iy1 > iy0 {
                let inter_area = f64::from(ix1 - ix0) * f64::from(iy1 - iy0);
                if inter_area >= 0.5 * word_area {
                    return true;
                }
            }
        }
    }
    false
}

/// Return `true` if words falling inside the excluded zones differ in text or font between baseline and generated pages.
pub fn excluded_text_differs(
    raw_base: &PageTextData,
    base_zones: &[ResolvedZonePt],
    raw_gen: &PageTextData,
    gen_zones: &[ResolvedZonePt],
    font_cfg: &FontDiffConfig,
) -> bool {
    if base_zones.is_empty() && gen_zones.is_empty() {
        return false;
    }
    let base_excl: Vec<&PageWord> = raw_base
        .words
        .iter()
        .filter(|w| word_is_excluded(&w.bbox, base_zones))
        .collect();
    let gen_excl: Vec<&PageWord> = raw_gen
        .words
        .iter()
        .filter(|w| word_is_excluded(&w.bbox, gen_zones))
        .collect();
    if base_excl.len() != gen_excl.len() {
        return true;
    }
    for (bw, gw) in base_excl.iter().zip(gen_excl.iter()) {
        if bw.text != gw.text {
            return true;
        }
        if font_cfg.enabled && !fonts_match(bw.font.as_ref(), gw.font.as_ref(), font_cfg) {
            return true;
        }
    }
    false
}

/// Return a filtered copy of `data` excluding words inside `zones` and recomputing char noise stats.
pub fn filter_page_text(data: &PageTextData, zones: &[ResolvedZonePt]) -> PageTextData {
    if zones.is_empty() {
        return data.clone();
    }

    let mut words = Vec::with_capacity(data.words.len());
    let mut raw_char_count = 0usize;
    let mut garbled_char_count = 0usize;

    for w in &data.words {
        if word_is_excluded(&w.bbox, zones) {
            continue;
        }
        for c in w.text.chars() {
            if !c.is_whitespace() {
                raw_char_count += 1;
                if is_garbled_char(c) {
                    garbled_char_count += 1;
                }
            }
        }
        words.push(w.clone());
    }

    PageTextData {
        page_index: data.page_index,
        width_pt: data.width_pt,
        height_pt: data.height_pt,
        words,
        raw_char_count,
        garbled_char_count,
    }
}

/// Build a flat row-major exclusion mask (`1` inside excluded rects, `0` outside), or `None` if empty.
pub fn build_pixel_exclusion_mask(
    width: u32,
    height: u32,
    zones: &[ResolvedZonePx],
) -> Option<Vec<u8>> {
    if zones.is_empty() || width == 0 || height == 0 {
        return None;
    }
    let w_us = width as usize;
    let mut mask = vec![0u8; w_us * (height as usize)];
    for z in zones {
        let x0 = z.x0.min(width);
        let x1 = z.x1.min(width);
        let y0 = z.y0.min(height);
        let y1 = z.y1.min(height);
        for y in y0..y1 {
            let row = (y as usize) * w_us;
            mask[row + (x0 as usize)..row + (x1 as usize)].fill(1);
        }
    }
    Some(mask)
}

/// Paint excluded pixel zones solid white on `img` (e.g. before thumbnail fingerprinting).
pub fn mask_image_zones_white(img: &mut RgbaImage, zones: &[ResolvedZonePx]) {
    if zones.is_empty() {
        return;
    }
    let w = img.width();
    let h = img.height();
    let white = Rgba([255, 255, 255, 255]);
    for z in zones {
        let x0 = z.x0.min(w);
        let x1 = z.x1.min(w);
        let y0 = z.y0.min(h);
        let y1 = z.y1.min(h);
        for y in y0..y1 {
            for x in x0..x1 {
                img.put_pixel(x, y, white);
            }
        }
    }
}

#[derive(Debug, Serialize)]
struct SerializableDefaults {
    units: CoordUnits,
    origin: CoordOrigin,
}

#[derive(Debug, Serialize)]
struct SerializableExcludeZone<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<&'a str>,
    pages: &'a PageSelector,
    #[serde(skip_serializing_if = "Option::is_none")]
    units: Option<CoordUnits>,
    #[serde(skip_serializing_if = "Option::is_none")]
    origin: Option<CoordOrigin>,
    x0: f64,
    y0: f64,
    x1: f64,
    y1: f64,
}

#[derive(Debug, Serialize)]
struct SerializableRulesFile<'a> {
    version: u32,
    defaults: SerializableDefaults,
    exclude_zones: Vec<SerializableExcludeZone<'a>>,
}

#[derive(Debug, Clone, Copy)]
struct RectF64 {
    x0: f64,
    y0: f64,
    x1: f64,
    y1: f64,
}

impl RectF64 {
    fn union(self, other: Self) -> Self {
        Self {
            x0: self.x0.min(other.x0),
            y0: self.y0.min(other.y0),
            x1: self.x1.max(other.x1),
            y1: self.y1.max(other.y1),
        }
    }

    fn overlaps_or_close(self, other: Self, gap: f64) -> bool {
        self.x0 <= other.x1 + gap
            && other.x0 <= self.x1 + gap
            && self.y0 <= other.y1 + gap
            && other.y0 <= self.y1 + gap
    }

    fn matches_within(self, other: Self, tol: f64) -> bool {
        (self.x0 - other.x0).abs() <= tol
            && (self.y0 - other.y0).abs() <= tol
            && (self.x1 - other.x1).abs() <= tol
            && (self.y1 - other.y1).abs() <= tol
    }
}

fn merge_page_rects(mut rects: Vec<RectF64>, merge_gap: f64) -> Vec<RectF64> {
    if rects.is_empty() {
        return rects;
    }
    loop {
        rects.sort_by(|a, b| {
            a.y0.total_cmp(&b.y0)
                .then_with(|| a.x0.total_cmp(&b.x0))
                .then_with(|| a.y1.total_cmp(&b.y1))
                .then_with(|| a.x1.total_cmp(&b.x1))
        });

        let mut next: Vec<RectF64> = Vec::with_capacity(rects.len());
        let mut merged_any = false;
        for r in rects {
            if let Some(target) = next
                .iter_mut()
                .find(|existing| existing.overlaps_or_close(r, merge_gap))
            {
                *target = target.union(r);
                merged_any = true;
            } else {
                next.push(r);
            }
        }
        rects = next;
        if !merged_any {
            break;
        }
    }
    rects.sort_by(|a, b| {
        a.y0.total_cmp(&b.y0)
            .then_with(|| a.x0.total_cmp(&b.x0))
            .then_with(|| a.y1.total_cmp(&b.y1))
            .then_with(|| a.x1.total_cmp(&b.x1))
    });
    rects
}

fn compress_pages_to_selector(pages: &[usize], total_pages: usize) -> (PageSelector, String) {
    if total_pages >= 2 && pages.len() == total_pages {
        return (PageSelector::All, "all_pages".to_string());
    }

    let mut runs: Vec<(usize, usize)> = Vec::new();
    for &p in pages {
        if let Some(last) = runs.last_mut() {
            if p == last.1 + 1 {
                last.1 = p;
                continue;
            } else if p == last.1 {
                continue;
            }
        }
        runs.push((p, p));
    }

    if runs.len() == 1 {
        let (a, b) = runs[0];
        if a == b {
            return (PageSelector::Page(a), format!("page_{a}"));
        }
        return (PageSelector::Range(a, b), format!("pages_{a}_{b}"));
    }

    let items: Vec<PageSelector> = runs
        .iter()
        .map(|&(a, b)| {
            if a == b {
                PageSelector::Page(a)
            } else {
                PageSelector::Range(a, b)
            }
        })
        .collect();
    let prefix = format!("pages_{}_{}", pages[0], pages[pages.len() - 1]);
    (PageSelector::List(items), prefix)
}

/// Build a starter `RulesConfig` from diffs observed in `report`, preserving `existing` rules.
pub fn build_rules_from_report(
    report: &ComparisonReport,
    existing: &RulesConfig,
    padding_pt: f64,
) -> RulesConfig {
    const MERGE_GAP_PT: f64 = 2.0;
    const CLUSTER_TOL_PT: f64 = 6.0;

    let pad = padding_pt.max(0.0);
    let mut per_page: BTreeMap<usize, Vec<RectF64>> = BTreeMap::new();

    for page in &report.pages {
        if page.status != PageStatus::Matched {
            continue;
        }
        let page_num = page
            .baseline_page
            .or(page.generated_page)
            .unwrap_or(page.slot_index)
            + 1;

        let mut raw_rects = Vec::new();
        if let Some(td) = &page.text_diff {
            for bb in td
                .highlight_boxes_baseline
                .iter()
                .chain(td.highlight_boxes_generated.iter())
            {
                let x0 = (f64::from(bb.x0) - pad).max(0.0);
                let y0 = (f64::from(bb.y0) - pad).max(0.0);
                let x1 = f64::from(bb.x1) + pad;
                let y1 = f64::from(bb.y1) + pad;
                if x1 > x0 && y1 > y0 {
                    raw_rects.push(RectF64 { x0, y0, x1, y1 });
                }
            }
        } else if let Some(pd) = &page.pixel_diff {
            let scale = 72.0 / f64::from(pd.dpi.max(1));
            let max_w = f64::from(pd.width) * scale;
            let max_h = f64::from(pd.height) * scale;
            for bb in &pd.diff_boxes {
                let x0 = (f64::from(bb.x0) * scale - pad).max(0.0);
                let y0 = (f64::from(bb.y0) * scale - pad).max(0.0);
                let x1 = (f64::from(bb.x1) * scale + pad).min(max_w);
                let y1 = (f64::from(bb.y1) * scale + pad).min(max_h);
                if x1 > x0 && y1 > y0 {
                    raw_rects.push(RectF64 { x0, y0, x1, y1 });
                }
            }
        }

        if !raw_rects.is_empty() {
            let merged = merge_page_rects(raw_rects, MERGE_GAP_PT);
            per_page.entry(page_num).or_default().extend(merged);
        }
    }

    struct Cluster {
        rect: RectF64,
        pages: Vec<usize>,
    }

    let mut clusters: Vec<Cluster> = Vec::new();
    for (page_num, rects) in per_page {
        for r in rects {
            if let Some(c) = clusters
                .iter_mut()
                .find(|c| c.rect.matches_within(r, CLUSTER_TOL_PT))
            {
                c.rect = c.rect.union(r);
                if c.pages.last().copied() != Some(page_num) {
                    c.pages.push(page_num);
                }
            } else {
                clusters.push(Cluster {
                    rect: r,
                    pages: vec![page_num],
                });
            }
        }
    }

    let total_pages = report.baseline_page_count.max(report.generated_page_count);
    let mut zones = existing.exclude_zones.clone();
    let mut prefix_counts: BTreeMap<String, usize> = BTreeMap::new();

    for mut c in clusters {
        c.pages.sort_unstable();
        c.pages.dedup();
        let (pages, prefix) = compress_pages_to_selector(&c.pages, total_pages);
        let idx = prefix_counts
            .entry(prefix.clone())
            .and_modify(|n| *n += 1)
            .or_insert(1);
        let name = format!("{prefix}_zone_{idx}");

        let x0 = round_f64(c.rect.x0, 2);
        let y0 = round_f64(c.rect.y0, 2);
        let x1 = round_f64(c.rect.x1, 2);
        let y1 = round_f64(c.rect.y1, 2);
        if x1 > x0 && y1 > y0 {
            zones.push(ExcludeZone {
                name: Some(name),
                pages,
                units: CoordUnits::Points,
                origin: CoordOrigin::TopLeft,
                x0,
                y0,
                x1,
                y1,
            });
        }
    }

    RulesConfig {
        exclude_zones: zones,
    }
}

/// Serialize `rules` to deterministic JSON or YAML text.
pub fn serialize_rules(rules: &RulesConfig, format: RulesFormat) -> Result<String, AppError> {
    let file_repr = SerializableRulesFile {
        version: 1,
        defaults: SerializableDefaults {
            units: CoordUnits::Points,
            origin: CoordOrigin::TopLeft,
        },
        exclude_zones: rules
            .exclude_zones
            .iter()
            .map(|z| SerializableExcludeZone {
                name: z.name.as_deref(),
                pages: &z.pages,
                units: (z.units != CoordUnits::Points).then_some(z.units),
                origin: (z.origin != CoordOrigin::TopLeft).then_some(z.origin),
                x0: round_f64(z.x0, 2),
                y0: round_f64(z.y0, 2),
                x1: round_f64(z.x1, 2),
                y1: round_f64(z.y1, 2),
            })
            .collect(),
    };

    match format {
        RulesFormat::Json => {
            let mut json = serde_json::to_string_pretty(&file_repr)
                .map_err(|e| AppError::SerializationError(e.to_string()))?;
            json.push('\n');
            Ok(json)
        }
        RulesFormat::Yaml | RulesFormat::Auto => {
            let body = serde_saphyr::to_string(&file_repr)
                .map_err(|e| AppError::SerializationError(e.to_string()))?;
            let mut out = String::from(
                "# Auto-generated starter exclusion rules from pdf-diff-ci\n\
                 # Review and edit zones before committing to CI.\n",
            );
            out.push_str(&body);
            if !out.ends_with('\n') {
                out.push('\n');
            }
            Ok(out)
        }
    }
}

/// Write `rules` to `path` (inferring JSON from `.json`, otherwise YAML).
pub fn write_rules_file(path: &Path, rules: &RulesConfig) -> Result<PathBuf, AppError> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|source| AppError::Io {
                path: parent.to_path_buf(),
                source,
            })?;
        }
    }

    let format = match path
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("json") => RulesFormat::Json,
        _ => RulesFormat::Yaml,
    };

    let content = serialize_rules(rules, format)?;
    fs::write(path, content).map_err(|source| AppError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    Ok(path.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::report::FontStyle;

    #[test]
    fn test_parse_yaml_and_json_rules_both_coord_forms() {
        let yaml = r#"
version: 1
defaults:
  units: points
  origin: top_left
exclude_zones:
  - name: timestamp_header
    pages: "1, 3-5, last"
    x0: 400
    y0: 20
    x1: 580
    y1: 60
  - name: footer_percent
    pages: all
    units: percent
    origin: bottom_left
    x: 0
    y: 0
    width: 100
    height: 8
"#;
        let cfg_yaml = parse_rules_str(yaml, RulesFormat::Yaml).unwrap();
        assert_eq!(cfg_yaml.exclude_zones.len(), 2);
        assert_eq!(
            cfg_yaml.exclude_zones[0].name.as_deref(),
            Some("timestamp_header")
        );
        assert_eq!(cfg_yaml.exclude_zones[1].units, CoordUnits::Percent);
        assert_eq!(cfg_yaml.exclude_zones[1].origin, CoordOrigin::BottomLeft);
        assert_eq!(cfg_yaml.exclude_zones[1].x1, 100.0);
        assert_eq!(cfg_yaml.exclude_zones[1].y1, 8.0);

        let json = r#"{
  "version": 1,
  "defaults": { "units": "pt", "origin": "top-left" },
  "exclude_zones": [
    { "name": "box1", "pages": [1, "3-4"], "x0": 10, "y0": 20, "x1": 100, "y1": 50 },
    { "pages": "even", "units": "normalized", "x": 0.1, "y": 0.2, "width": 0.5, "height": 0.3 }
  ]
}"#;
        let cfg_json = parse_rules_str(json, RulesFormat::Json).unwrap();
        assert_eq!(cfg_json.exclude_zones.len(), 2);
        assert_eq!(cfg_json.exclude_zones[0].units, CoordUnits::Points);
        assert_eq!(cfg_json.exclude_zones[1].units, CoordUnits::Normalized);
        assert!((cfg_json.exclude_zones[1].x1 - 0.6).abs() < 1e-9);
        assert!((cfg_json.exclude_zones[1].y1 - 0.5).abs() < 1e-9);
    }

    #[test]
    fn test_page_selector_variants() {
        let p_first = PageSelector::First;
        assert!(p_first.matches(0, 5));
        assert!(!p_first.matches(1, 5));

        let p_last = PageSelector::Last;
        assert!(!p_last.matches(3, 5));
        assert!(p_last.matches(4, 5));

        let p_odd = PageSelector::Odd;
        assert!(p_odd.matches(0, 5)); // page 1
        assert!(!p_odd.matches(1, 5)); // page 2
        assert!(p_odd.matches(2, 5)); // page 3

        let p_even = PageSelector::Even;
        assert!(!p_even.matches(0, 5));
        assert!(p_even.matches(1, 5));

        let cfg = parse_rules_str(
            r#"exclude_zones: [{ pages: [1, "3-4", "last"], x0: 0, y0: 0, x1: 10, y1: 10 }]"#,
            RulesFormat::Yaml,
        )
        .unwrap();
        let sel = &cfg.exclude_zones[0].pages;
        assert!(sel.matches(0, 6)); // page 1
        assert!(!sel.matches(1, 6)); // page 2
        assert!(sel.matches(2, 6)); // page 3
        assert!(sel.matches(3, 6)); // page 4
        assert!(!sel.matches(4, 6)); // page 5
        assert!(sel.matches(5, 6)); // page 6 (last)
    }

    #[test]
    fn test_invalid_rules_rejected() {
        // Empty input
        assert!(parse_rules_str("   \n ", RulesFormat::Auto).is_err());
        // Unsupported version
        assert!(parse_rules_str(r#"{"version": 2}"#, RulesFormat::Json).is_err());
        // Unknown field
        assert!(parse_rules_str(r#"{"unknown": 1}"#, RulesFormat::Json).is_err());
        // Zero page
        assert!(parse_rules_str(
            r#"{"exclude_zones": [{"pages": 0, "x0": 0, "y0": 0, "x1": 10, "y1": 10}]}"#,
            RulesFormat::Json
        )
        .is_err());
        // Reversed range
        assert!(parse_rules_str(
            r#"{"exclude_zones": [{"pages": "5-2", "x0": 0, "y0": 0, "x1": 10, "y1": 10}]}"#,
            RulesFormat::Json
        )
        .is_err());
        // Mixed coordinate forms
        assert!(parse_rules_str(
            r#"{"exclude_zones": [{"x0": 0, "y0": 0, "x1": 10, "y1": 10, "width": 5}]}"#,
            RulesFormat::Json
        )
        .is_err());
        // Negative / inverted coords
        assert!(parse_rules_str(
            r#"{"exclude_zones": [{"x0": 20, "y0": 0, "x1": 10, "y1": 10}]}"#,
            RulesFormat::Json
        )
        .is_err());
        // Percent > 100
        assert!(parse_rules_str(
            r#"{"exclude_zones": [{"units": "percent", "x0": 0, "y0": 0, "x1": 105, "y1": 10}]}"#,
            RulesFormat::Json
        )
        .is_err());
        // Normalized > 1
        assert!(parse_rules_str(
            r#"{"exclude_zones": [{"units": "normalized", "x": 0.5, "y": 0.0, "width": 0.6, "height": 0.2}]}"#,
            RulesFormat::Json
        )
        .is_err());
    }

    #[test]
    fn test_coordinate_resolution_units_and_origins() {
        let cfg = parse_rules_str(
            r#"
exclude_zones:
  - name: bl_pt
    units: points
    origin: bottom_left
    x0: 72
    y0: 36
    x1: 200
    y1: 72
  - name: tl_pct
    units: percent
    origin: top_left
    x: 10
    y: 20
    width: 50
    height: 10
  - name: tl_px
    units: pixels
    origin: top_left
    x0: 0
    y0: 0
    x1: 150
    y1: 75
"#,
            RulesFormat::Yaml,
        )
        .unwrap();

        let pts = cfg.resolve_for_page_pt(0, 1, 612.0, 792.0, 150);
        assert_eq!(pts.len(), 3);
        // Bottom-left [36..72] on 792pt page => top-left [720..756]
        assert_eq!(pts[0].bbox, BoundingBox::new(72.0, 720.0, 200.0, 756.0));
        // 10%, 20%, +50%, +10% of 612x792
        assert_eq!(pts[1].bbox, BoundingBox::new(61.2, 158.4, 367.2, 237.6));
        // 150px x 75px at 150 DPI => 72pt x 36pt
        assert_eq!(pts[2].bbox, BoundingBox::new(0.0, 0.0, 72.0, 36.0));

        let pxs = cfg.resolve_for_page_px(0, 1, 1275, 1650, 150);
        assert_eq!(pxs.len(), 3);
        // 72pt @ 150 DPI = 150px, 200pt @ 150 DPI = 416.67 -> 417px
        // bottom_left [36..72] pt = [75..150] px from bottom => top [1500..1575]
        assert_eq!(pxs[0].x0, 150);
        assert_eq!(pxs[0].x1, 417);
        assert_eq!(pxs[0].y0, 1500);
        assert_eq!(pxs[0].y1, 1575);
        assert_eq!(pxs[2].x0, 0);
        assert_eq!(pxs[2].y0, 0);
        assert_eq!(pxs[2].x1, 150);
        assert_eq!(pxs[2].y1, 75);
    }

    #[test]
    fn test_word_exclusion_and_text_filtering() {
        let zones = vec![ResolvedZonePt {
            name: Some("header".to_string()),
            bbox: BoundingBox::new(100.0, 20.0, 300.0, 60.0),
        }];

        // Inside by center
        assert!(word_is_excluded(
            &BoundingBox::new(110.0, 30.0, 150.0, 42.0),
            &zones
        ));
        // Mostly inside (>= 50% overlap) even if center is right on edge/slightly outside:
        // box [270..320] width=50, intersection [270..300] width=30 => 60% overlap
        assert!(word_is_excluded(
            &BoundingBox::new(270.0, 30.0, 320.0, 42.0),
            &zones
        ));
        // Mostly outside (< 50% overlap, center outside):
        // box [290..350] width=60, center=320 (outside), intersection [290..300] width=10 => 16.7%
        assert!(!word_is_excluded(
            &BoundingBox::new(290.0, 30.0, 350.0, 42.0),
            &zones
        ));

        let data = PageTextData {
            page_index: 0,
            width_pt: 612.0,
            height_pt: 792.0,
            words: vec![
                PageWord {
                    text: "2026-12-03".to_string(),
                    page_index: 0,
                    bbox: BoundingBox::new(120.0, 30.0, 200.0, 42.0),
                    font: None,
                },
                PageWord {
                    text: "Invoice".to_string(),
                    page_index: 0,
                    bbox: BoundingBox::new(72.0, 100.0, 120.0, 112.0),
                    font: None,
                },
            ],
            raw_char_count: 17,
            garbled_char_count: 0,
        };
        let filtered = filter_page_text(&data, &zones);
        assert_eq!(filtered.words.len(), 1);
        assert_eq!(filtered.words[0].text, "Invoice");
        assert_eq!(filtered.raw_char_count, 7);
        assert_eq!(filtered.garbled_char_count, 0);

        let base_font_excl = PageTextData {
            page_index: 0,
            width_pt: 612.0,
            height_pt: 792.0,
            words: vec![PageWord {
                text: "Header".to_string(),
                page_index: 0,
                bbox: BoundingBox::new(120.0, 30.0, 200.0, 42.0),
                font: Some(FontStyle::new("Helvetica", 12.0, false, false)),
            }],
            raw_char_count: 6,
            garbled_char_count: 0,
        };
        let gen_font_excl = PageTextData {
            page_index: 0,
            width_pt: 612.0,
            height_pt: 792.0,
            words: vec![PageWord {
                text: "Header".to_string(),
                page_index: 0,
                bbox: BoundingBox::new(120.0, 30.0, 200.0, 42.0),
                font: Some(FontStyle::new("Times-Roman", 12.0, false, false)),
            }],
            raw_char_count: 6,
            garbled_char_count: 0,
        };
        assert!(excluded_text_differs(
            &base_font_excl,
            &zones,
            &gen_font_excl,
            &zones,
            &FontDiffConfig::default(),
        ));
        assert!(!excluded_text_differs(
            &base_font_excl,
            &zones,
            &gen_font_excl,
            &zones,
            &FontDiffConfig {
                enabled: false,
                size_tolerance_pt: 0.25,
            },
        ));
    }

    #[test]
    fn test_serialize_and_roundtrip_yaml_and_json() {
        let empty = RulesConfig::default();
        let yaml_empty = serialize_rules(&empty, RulesFormat::Yaml).unwrap();
        let parsed_empty = parse_rules_str(&yaml_empty, RulesFormat::Yaml).unwrap();
        assert!(parsed_empty.exclude_zones.is_empty());

        let rules = RulesConfig {
            exclude_zones: vec![
                ExcludeZone {
                    name: Some("header".to_string()),
                    pages: PageSelector::All,
                    units: CoordUnits::Points,
                    origin: CoordOrigin::TopLeft,
                    x0: 10.0,
                    y0: 20.0,
                    x1: 200.0,
                    y1: 50.0,
                },
                ExcludeZone {
                    name: Some("single_p".to_string()),
                    pages: PageSelector::Page(2),
                    units: CoordUnits::Percent,
                    origin: CoordOrigin::BottomLeft,
                    x0: 5.0,
                    y0: 10.0,
                    x1: 95.0,
                    y1: 20.0,
                },
                ExcludeZone {
                    name: Some("multi_p".to_string()),
                    pages: PageSelector::List(vec![
                        PageSelector::Page(1),
                        PageSelector::Range(3, 5),
                        PageSelector::Last,
                    ]),
                    units: CoordUnits::Points,
                    origin: CoordOrigin::TopLeft,
                    x0: 50.0,
                    y0: 60.0,
                    x1: 150.0,
                    y1: 90.0,
                },
            ],
        };

        for fmt in [RulesFormat::Yaml, RulesFormat::Json] {
            let serialized = serialize_rules(&rules, fmt).unwrap();
            let reparsed = parse_rules_str(&serialized, fmt).unwrap();
            assert_eq!(reparsed.exclude_zones.len(), 3);
            assert_eq!(reparsed.exclude_zones[0], rules.exclude_zones[0]);
            assert_eq!(reparsed.exclude_zones[1], rules.exclude_zones[1]);
            assert_eq!(reparsed.exclude_zones[2].name, rules.exclude_zones[2].name);
            assert!(reparsed.exclude_zones[2].pages.matches(0, 8));
            assert!(!reparsed.exclude_zones[2].pages.matches(1, 8));
            assert!(reparsed.exclude_zones[2].pages.matches(2, 8));
            assert!(reparsed.exclude_zones[2].pages.matches(4, 8));
            assert!(reparsed.exclude_zones[2].pages.matches(7, 8));
        }
    }

    #[test]
    fn test_build_rules_from_report_merges_and_clusters_pages() {
        use crate::report::{
            ComparisonResult, DiffMode, PageDiffMode, PageReport, PixelAlignment, PixelDiffSummary,
            TextDiffSummary,
        };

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
                routing: None,
                text_diff: Some(TextDiffSummary {
                    coordinate_space: "top_left_pdf_points".to_string(),
                    baseline_word_count: 20,
                    generated_word_count: 20,
                    inserted_words: 0,
                    deleted_words: 0,
                    replaced_words: 1,
                    font_changed_words: 0,
                    diffs: Vec::new(),
                    // Two nearby boxes on page 1 header -> merged into one
                    highlight_boxes_baseline: vec![BoundingBox::new(100.0, 20.0, 150.0, 34.0)],
                    highlight_boxes_generated: vec![BoundingBox::new(151.0, 20.0, 210.0, 34.0)],
                }),
                pixel_diff: None,
                excluded_zones: Vec::new(),
                diff_image: None,
            },
            PageReport {
                slot_index: 1,
                status: PageStatus::Matched,
                mode: PageDiffMode::Pixel,
                baseline_page: Some(1),
                generated_page: Some(1),
                alignment_similarity: Some(0.95),
                diff_ratio: 0.02,
                exceeds_tolerance: true,
                result: ComparisonResult::Fail,
                excluded_diff_detected: false,
                routing: None,
                text_diff: None,
                pixel_diff: Some(PixelDiffSummary {
                    coordinate_space: "top_left_pixels".to_string(),
                    dpi: 72, // 1px == 1pt for exact assertion
                    threshold: 24,
                    width: 612,
                    height: 792,
                    alignment: PixelAlignment {
                        dx: 0,
                        dy: 0,
                        rotation_deg: 0.0,
                    },
                    changed_pixels: 100,
                    total_pixels: 10000,
                    changed_pixel_ratio: 0.01,
                    diff_boxes: vec![
                        // Same header location -> clusters with page 1 into PageSelector::All
                        BoundingBox::new(101.0, 21.0, 208.0, 33.0),
                        // Separate page-2-only box
                        BoundingBox::new(72.0, 300.0, 180.0, 340.0),
                    ],
                }),
                excluded_zones: Vec::new(),
                diff_image: None,
            },
        ];

        let summary = ComparisonReport::build_summary(&pages);
        let report = ComparisonReport {
            schema_version: 1,
            backend: "pdf-oxide".to_string(),
            mode_requested: DiffMode::Auto,
            dpi: 72,
            max_diff_ratio: 0.001,
            pixel_threshold: 24,
            check_fonts: true,
            font_size_tolerance: 0.25,
            baseline_file: "base.pdf".to_string(),
            generated_file: "gen.pdf".to_string(),
            baseline_page_count: 2,
            generated_page_count: 2,
            rules_file: None,
            excluded_zone_rules_count: 0,
            passed: false,
            result: ComparisonResult::Fail,
            summary,
            pages,
        };

        let generated = build_rules_from_report(&report, &RulesConfig::default(), 4.0);
        assert_eq!(generated.exclude_zones.len(), 2);

        // Cluster 1: repeating header across pages 1 & 2 -> PageSelector::All
        assert_eq!(generated.exclude_zones[0].pages, PageSelector::All);
        assert_eq!(
            generated.exclude_zones[0].name.as_deref(),
            Some("all_pages_zone_1")
        );
        assert_eq!(generated.exclude_zones[0].x0, 96.0);
        assert_eq!(generated.exclude_zones[0].y0, 16.0);
        assert_eq!(generated.exclude_zones[0].x1, 214.0);
        assert_eq!(generated.exclude_zones[0].y1, 38.0);

        // Cluster 2: page 2 only -> PageSelector::Page(2)
        assert_eq!(generated.exclude_zones[1].pages, PageSelector::Page(2));
        assert_eq!(
            generated.exclude_zones[1].name.as_deref(),
            Some("page_2_zone_1")
        );
        assert_eq!(generated.exclude_zones[1].x0, 68.0);
        assert_eq!(generated.exclude_zones[1].y0, 296.0);
        assert_eq!(generated.exclude_zones[1].x1, 184.0);
        assert_eq!(generated.exclude_zones[1].y1, 344.0);
    }
}
