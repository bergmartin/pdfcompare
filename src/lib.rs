pub mod page_align;
pub mod pdf_backend;
pub mod pixel_diff;
pub mod report;
pub mod rules;
pub mod text_diff;

use std::fs;
use std::path::PathBuf;

use rayon::prelude::*;

use crate::page_align::{align_pages, compute_thumb_8x8, AlignedPair, PageFingerprint};
use crate::pdf_backend::{AppError, BackendKind, DocSide, PdfEngine, WorkerSession};
use crate::pixel_diff::{
    diff_images_with_exclusions, render_pixel_diff_image, render_unmatched_page_image,
    PixelDiffConfig,
};
use crate::report::{
    round_f64, write_html_report, write_report, AppliedExcludedZone, BoundingBox, ComparisonReport,
    DiffMode, PageDiffMode, PageReport, PageStatus,
};
use crate::rules::{
    build_rules_from_report, excluded_text_differs, filter_page_text, load_rules_file,
    mask_image_zones_white, write_rules_file, ResolvedZonePt, ResolvedZonePx, RulesConfig,
};
use crate::text_diff::{
    diff_words_anchored_with_config, evaluate_text_accessibility, render_text_diff_image,
    select_page_mode, FontDiffConfig, RoutingConfig,
};

/// Full configuration for a `pdf-diff-ci` run.
#[derive(Debug, Clone)]
pub struct Config {
    pub baseline: PathBuf,
    pub generated: PathBuf,
    pub out_dir: PathBuf,
    pub mode: DiffMode,
    pub max_diff_ratio: f64,
    pub dpi: u32,
    pub jobs: usize,
    pub pixel_threshold: u8,
    pub routing: RoutingConfig,
    pub font_diff: FontDiffConfig,
    pub backend: BackendKind,
    pub pdfium_lib: Option<PathBuf>,
    pub html_report: bool,
    pub rules_path: Option<PathBuf>,
    pub generate_rules: Option<PathBuf>,
    pub rules_padding: f64,
}

impl Config {
    pub fn validate(&self) -> Result<(), AppError> {
        if !self.max_diff_ratio.is_finite()
            || self.max_diff_ratio < 0.0
            || self.max_diff_ratio > 1.0
        {
            return Err(AppError::InvalidArgs(format!(
                "--max-diff-ratio must be a finite number in [0.0, 1.0], got {}",
                self.max_diff_ratio
            )));
        }
        if self.dpi < 36 || self.dpi > 600 {
            return Err(AppError::InvalidArgs(format!(
                "--dpi must be between 36 and 600, got {}",
                self.dpi
            )));
        }
        if self.jobs == 0 {
            return Err(AppError::InvalidArgs(
                "--jobs must be at least 1".to_string(),
            ));
        }
        if !self.routing.min_text_coverage.is_finite()
            || self.routing.min_text_coverage < 0.0
            || self.routing.min_text_coverage > 1.0
        {
            return Err(AppError::InvalidArgs(format!(
                "--min-text-coverage must be in [0.0, 1.0], got {}",
                self.routing.min_text_coverage
            )));
        }
        if !self.routing.max_noise_ratio.is_finite()
            || self.routing.max_noise_ratio < 0.0
            || self.routing.max_noise_ratio > 1.0
        {
            return Err(AppError::InvalidArgs(format!(
                "--max-noise-ratio must be in [0.0, 1.0], got {}",
                self.routing.max_noise_ratio
            )));
        }
        if !self.rules_padding.is_finite() || self.rules_padding < 0.0 {
            return Err(AppError::InvalidArgs(format!(
                "--rules-padding must be a finite number >= 0.0, got {}",
                self.rules_padding
            )));
        }
        if !self.font_diff.size_tolerance_pt.is_finite() || self.font_diff.size_tolerance_pt < 0.0 {
            return Err(AppError::InvalidArgs(format!(
                "--font-size-tolerance must be a finite number >= 0.0, got {}",
                self.font_diff.size_tolerance_pt
            )));
        }
        Ok(())
    }
}

/// Execute the full deterministic PDF comparison pipeline and write `report.json` + diff PNGs.
pub fn run(config: &Config) -> Result<ComparisonReport, AppError> {
    config.validate()?;

    let rules = match &config.rules_path {
        Some(path) => load_rules_file(path)?,
        None => RulesConfig::default(),
    };

    fs::create_dir_all(&config.out_dir).map_err(|source| AppError::Io {
        path: config.out_dir.clone(),
        source,
    })?;
    let diffs_dir = config.out_dir.join("diffs");
    fs::create_dir_all(&diffs_dir).map_err(|source| AppError::Io {
        path: diffs_dir.clone(),
        source,
    })?;

    let engine = PdfEngine::open(
        config.backend,
        config.pdfium_lib.as_deref(),
        &config.baseline,
        &config.generated,
    )?;

    let base_count = engine.page_count(DocSide::Baseline);
    let gen_count = engine.page_count(DocSide::Generated);

    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(config.jobs)
        .build()
        .map_err(|e| AppError::ThreadPoolError(e.to_string()))?;

    let batch_size = (config.jobs * 2).max(2);

    // Pass 1: Extract compact per-page fingerprints in bounded parallel batches.
    // Bitmaps/text buffers are dropped immediately so peak memory stays bounded by `jobs`.
    let mut base_fps = fingerprint_document(
        &pool,
        &engine,
        DocSide::Baseline,
        base_count,
        batch_size,
        config.dpi,
        &config.routing,
        &rules,
    )?;
    let mut gen_fps = fingerprint_document(
        &pool,
        &engine,
        DocSide::Generated,
        gen_count,
        batch_size,
        config.dpi,
        &config.routing,
        &rules,
    )?;

    // If either document has non-text/scanned pages, attach lightweight 36 DPI 8x8 thumbnails
    // for pages missing text (or across all pages if needed for cross-mode alignment).
    let any_non_text = base_fps.iter().any(|f| !f.has_accessible_text)
        || gen_fps.iter().any(|f| !f.has_accessible_text);
    if any_non_text {
        populate_thumbnails(
            &pool,
            &engine,
            DocSide::Baseline,
            &mut base_fps,
            batch_size,
            &rules,
        )?;
        populate_thumbnails(
            &pool,
            &engine,
            DocSide::Generated,
            &mut gen_fps,
            batch_size,
            &rules,
        )?;
    }

    // Align pages across insertions/deletions before per-page diffing.
    let aligned_pairs = align_pages(&base_fps, &gen_fps);
    drop(base_fps);
    drop(gen_fps);

    // Pass 2: Process aligned slots in bounded parallel batches, dropping bitmaps per page.
    let indexed_pairs: Vec<(usize, AlignedPair)> = aligned_pairs.into_iter().enumerate().collect();
    let mut page_reports = Vec::with_capacity(indexed_pairs.len());

    let pixel_cfg = PixelDiffConfig {
        dpi: config.dpi,
        threshold: config.pixel_threshold,
    };

    for chunk in indexed_pairs.chunks(batch_size) {
        let batch_results: Result<Vec<PageReport>, AppError> = pool.install(|| {
            chunk
                .par_iter()
                .map_init(
                    || engine.open_worker_session(),
                    |session_res, (slot_index, pair)| {
                        let session = match session_res {
                            Ok(s) => s,
                            Err(e) => {
                                return Err(AppError::RenderError {
                                    page: *slot_index,
                                    message: e.to_string(),
                                });
                            }
                        };
                        process_aligned_slot(
                            session,
                            *slot_index,
                            pair,
                            config,
                            &pixel_cfg,
                            &rules,
                            base_count,
                            gen_count,
                        )
                    },
                )
                .collect()
        });
        page_reports.extend(batch_results?);
    }

    page_reports.sort_by_key(|p| p.slot_index);

    let summary = ComparisonReport::build_summary(&page_reports);
    let passed = summary.pages_exceeding_tolerance == 0;
    let result = ComparisonReport::compute_result(passed, summary.pages_with_rule_diffs);

    let report = ComparisonReport {
        schema_version: 1,
        backend: engine.backend_kind().as_str().to_string(),
        mode_requested: config.mode,
        dpi: config.dpi,
        max_diff_ratio: round_f64(config.max_diff_ratio, 6),
        pixel_threshold: config.pixel_threshold,
        check_fonts: config.font_diff.enabled,
        font_size_tolerance: round_f64(config.font_diff.size_tolerance_pt, 4),
        baseline_file: file_basename(&config.baseline),
        generated_file: file_basename(&config.generated),
        baseline_page_count: base_count,
        generated_page_count: gen_count,
        rules_file: config.rules_path.as_deref().map(file_basename),
        excluded_zone_rules_count: rules.exclude_zones.len(),
        passed,
        result,
        summary,
        pages: page_reports,
    };

    write_report(&config.out_dir, &report)?;
    if config.html_report {
        write_html_report(&config.out_dir, &report)?;
    }
    if let Some(out_rules_path) = &config.generate_rules {
        let generated = build_rules_from_report(&report, &rules, config.rules_padding);
        write_rules_file(out_rules_path, &generated)?;
    }
    Ok(report)
}

fn file_basename(path: &std::path::Path) -> String {
    path.file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned())
}

#[allow(clippy::too_many_arguments)]
fn fingerprint_document(
    pool: &rayon::ThreadPool,
    engine: &PdfEngine,
    side: DocSide,
    page_count: usize,
    batch_size: usize,
    dpi: u32,
    routing: &RoutingConfig,
    rules: &RulesConfig,
) -> Result<Vec<PageFingerprint>, AppError> {
    let indices: Vec<usize> = (0..page_count).collect();
    let mut fps = Vec::with_capacity(page_count);

    for chunk in indices.chunks(batch_size) {
        let batch: Result<Vec<PageFingerprint>, AppError> = pool.install(|| {
            chunk
                .par_iter()
                .map_init(
                    || engine.open_worker_session(),
                    |session_res, &page_idx| {
                        let session = match session_res {
                            Ok(s) => s,
                            Err(e) => {
                                return Err(AppError::RenderError {
                                    page: page_idx,
                                    message: e.to_string(),
                                });
                            }
                        };
                        let raw_text_data = session.extract_page_text(side, page_idx)?;
                        let zones_pt = rules.resolve_for_page_pt(
                            page_idx,
                            page_count,
                            raw_text_data.width_pt,
                            raw_text_data.height_pt,
                            dpi,
                        );
                        let text_data = filter_page_text(&raw_text_data, &zones_pt);
                        let acc = evaluate_text_accessibility(&text_data, routing);
                        Ok(PageFingerprint::from_text_data(
                            &text_data,
                            acc.accessible,
                            None,
                        ))
                    },
                )
                .collect()
        });
        fps.extend(batch?);
    }

    fps.sort_by_key(|f| f.page_index);
    Ok(fps)
}

fn populate_thumbnails(
    pool: &rayon::ThreadPool,
    engine: &PdfEngine,
    side: DocSide,
    fps: &mut [PageFingerprint],
    batch_size: usize,
    rules: &RulesConfig,
) -> Result<(), AppError> {
    let page_count = fps.len();
    for chunk in fps.chunks_mut(batch_size) {
        let res: Result<(), AppError> = pool.install(|| {
            chunk
                .par_iter_mut()
                .map_init(
                    || engine.open_worker_session(),
                    |session_res, fp| {
                        let session = match session_res {
                            Ok(s) => s,
                            Err(e) => {
                                return Err(AppError::RenderError {
                                    page: fp.page_index,
                                    message: e.to_string(),
                                });
                            }
                        };
                        let mut img = session.render_page(side, fp.page_index, 36)?;
                        if !rules.exclude_zones.is_empty() {
                            let zones_px = rules.resolve_for_page_px(
                                fp.page_index,
                                page_count,
                                img.width(),
                                img.height(),
                                36,
                            );
                            mask_image_zones_white(&mut img, &zones_px);
                        }
                        fp.thumb_8x8 = Some(compute_thumb_8x8(&img));
                        drop(img);
                        Ok(())
                    },
                )
                .collect()
        });
        res?;
    }
    Ok(())
}

fn dedup_applied_pt_zones(
    base_zones: &[ResolvedZonePt],
    gen_zones: &[ResolvedZonePt],
) -> Vec<AppliedExcludedZone> {
    let mut out: Vec<AppliedExcludedZone> = Vec::new();
    for z in base_zones.iter().chain(gen_zones.iter()) {
        let item = AppliedExcludedZone {
            name: z.name.clone(),
            bbox: z.bbox,
        };
        if !out.contains(&item) {
            out.push(item);
        }
    }
    out
}

fn merge_resolved_px_zones(
    base_zones: Vec<ResolvedZonePx>,
    gen_zones: Vec<ResolvedZonePx>,
) -> Vec<ResolvedZonePx> {
    let mut out = Vec::new();
    for z in base_zones.into_iter().chain(gen_zones) {
        if !out.contains(&z) {
            out.push(z);
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn process_aligned_slot(
    session: &WorkerSession,
    slot_index: usize,
    pair: &AlignedPair,
    config: &Config,
    pixel_cfg: &PixelDiffConfig,
    rules: &RulesConfig,
    base_count: usize,
    gen_count: usize,
) -> Result<PageReport, AppError> {
    match (pair.baseline, pair.generated) {
        (Some(base_idx), Some(gen_idx)) => {
            let raw_base_text = session.extract_page_text(DocSide::Baseline, base_idx)?;
            let raw_gen_text = session.extract_page_text(DocSide::Generated, gen_idx)?;
            let base_zones_pt = rules.resolve_for_page_pt(
                base_idx,
                base_count,
                raw_base_text.width_pt,
                raw_base_text.height_pt,
                config.dpi,
            );
            let gen_zones_pt = rules.resolve_for_page_pt(
                gen_idx,
                gen_count,
                raw_gen_text.width_pt,
                raw_gen_text.height_pt,
                config.dpi,
            );
            let excluded_text_diff = excluded_text_differs(
                &raw_base_text,
                &base_zones_pt,
                &raw_gen_text,
                &gen_zones_pt,
                &config.font_diff,
            );
            let base_text = filter_page_text(&raw_base_text, &base_zones_pt);
            let gen_text = filter_page_text(&raw_gen_text, &gen_zones_pt);
            drop(raw_base_text);
            drop(raw_gen_text);

            let (mode, routing_metrics) =
                select_page_mode(config.mode, &base_text, &gen_text, &config.routing);

            match mode {
                PageDiffMode::Text => {
                    let outcome = diff_words_anchored_with_config(
                        &base_text.words,
                        &gen_text.words,
                        &config.font_diff,
                    );
                    // Drop word vectors before rendering bitmaps
                    drop(base_text);
                    drop(gen_text);

                    let has_diffs = !outcome.summary.diffs.is_empty();
                    let diff_image = if has_diffs {
                        let rel_path = format!("diffs/page_{:04}_text_diff.png", slot_index + 1);
                        let abs_path = config.out_dir.join(&rel_path);
                        let base_img =
                            session.render_page(DocSide::Baseline, base_idx, config.dpi)?;
                        let gen_img =
                            session.render_page(DocSide::Generated, gen_idx, config.dpi)?;
                        render_text_diff_image(
                            &base_img,
                            &gen_img,
                            &outcome.summary,
                            &base_zones_pt,
                            &gen_zones_pt,
                            config.dpi,
                            &abs_path,
                        )?;
                        drop(base_img);
                        drop(gen_img);
                        Some(rel_path)
                    } else {
                        None
                    };

                    let excluded_zones = dedup_applied_pt_zones(&base_zones_pt, &gen_zones_pt);
                    let exceeds_tolerance = outcome.diff_ratio > config.max_diff_ratio;
                    let excluded_diff_detected = excluded_text_diff;
                    let result =
                        PageReport::compute_result(exceeds_tolerance, excluded_diff_detected);
                    Ok(PageReport {
                        slot_index,
                        status: PageStatus::Matched,
                        mode: PageDiffMode::Text,
                        baseline_page: Some(base_idx),
                        generated_page: Some(gen_idx),
                        alignment_similarity: pair.similarity,
                        diff_ratio: outcome.diff_ratio,
                        exceeds_tolerance,
                        result,
                        excluded_diff_detected,
                        routing: Some(routing_metrics),
                        text_diff: Some(outcome.summary),
                        pixel_diff: None,
                        excluded_zones,
                        diff_image,
                    })
                }
                PageDiffMode::Pixel | PageDiffMode::Unmatched => {
                    drop(base_text);
                    drop(gen_text);
                    drop(base_zones_pt);
                    drop(gen_zones_pt);

                    let base_img = session.render_page(DocSide::Baseline, base_idx, config.dpi)?;
                    let gen_img = session.render_page(DocSide::Generated, gen_idx, config.dpi)?;

                    let base_zones_px = rules.resolve_for_page_px(
                        base_idx,
                        base_count,
                        base_img.width(),
                        base_img.height(),
                        config.dpi,
                    );
                    let gen_zones_px = rules.resolve_for_page_px(
                        gen_idx,
                        gen_count,
                        base_img.width(),
                        base_img.height(),
                        config.dpi,
                    );
                    let px_zones = merge_resolved_px_zones(base_zones_px, gen_zones_px);

                    let outcome =
                        diff_images_with_exclusions(&base_img, &gen_img, pixel_cfg, &px_zones);
                    drop(gen_img);

                    let diff_image = if outcome.summary.changed_pixels > 0 {
                        let rel_path = format!("diffs/page_{:04}_pixel_diff.png", slot_index + 1);
                        let abs_path = config.out_dir.join(&rel_path);
                        render_pixel_diff_image(&base_img, &outcome, &px_zones, &abs_path)?;
                        Some(rel_path)
                    } else {
                        None
                    };

                    drop(base_img);
                    let excluded_zones = px_zones
                        .into_iter()
                        .map(|z| AppliedExcludedZone {
                            name: z.name,
                            bbox: BoundingBox::new(
                                z.x0 as f32,
                                z.y0 as f32,
                                z.x1 as f32,
                                z.y1 as f32,
                            ),
                        })
                        .collect();
                    let diff_ratio = outcome.summary.changed_pixel_ratio;
                    let exceeds_tolerance = diff_ratio > config.max_diff_ratio;
                    let excluded_diff_detected = outcome.excluded_changed_pixels > 0;
                    let result =
                        PageReport::compute_result(exceeds_tolerance, excluded_diff_detected);

                    Ok(PageReport {
                        slot_index,
                        status: PageStatus::Matched,
                        mode: PageDiffMode::Pixel,
                        baseline_page: Some(base_idx),
                        generated_page: Some(gen_idx),
                        alignment_similarity: pair.similarity,
                        diff_ratio,
                        exceeds_tolerance,
                        result,
                        excluded_diff_detected,
                        routing: Some(routing_metrics),
                        text_diff: None,
                        pixel_diff: Some(outcome.summary),
                        excluded_zones,
                        diff_image,
                    })
                }
            }
        }
        (None, Some(gen_idx)) => {
            let rel_path = format!("diffs/page_{:04}_inserted.png", slot_index + 1);
            let abs_path = config.out_dir.join(&rel_path);
            let gen_img = session.render_page(DocSide::Generated, gen_idx, config.dpi)?;
            render_unmatched_page_image(&gen_img, true, &abs_path)?;
            drop(gen_img);

            let diff_ratio = 1.0;
            let exceeds_tolerance = diff_ratio > config.max_diff_ratio;
            let result = PageReport::compute_result(exceeds_tolerance, false);
            Ok(PageReport {
                slot_index,
                status: PageStatus::Inserted,
                mode: PageDiffMode::Unmatched,
                baseline_page: None,
                generated_page: Some(gen_idx),
                alignment_similarity: None,
                diff_ratio,
                exceeds_tolerance,
                result,
                excluded_diff_detected: false,
                routing: None,
                text_diff: None,
                pixel_diff: None,
                excluded_zones: Vec::new(),
                diff_image: Some(rel_path),
            })
        }
        (Some(base_idx), None) => {
            let rel_path = format!("diffs/page_{:04}_deleted.png", slot_index + 1);
            let abs_path = config.out_dir.join(&rel_path);
            let base_img = session.render_page(DocSide::Baseline, base_idx, config.dpi)?;
            render_unmatched_page_image(&base_img, false, &abs_path)?;
            drop(base_img);

            let diff_ratio = 1.0;
            let exceeds_tolerance = diff_ratio > config.max_diff_ratio;
            let result = PageReport::compute_result(exceeds_tolerance, false);
            Ok(PageReport {
                slot_index,
                status: PageStatus::Deleted,
                mode: PageDiffMode::Unmatched,
                baseline_page: Some(base_idx),
                generated_page: None,
                alignment_similarity: None,
                diff_ratio,
                exceeds_tolerance,
                result,
                excluded_diff_detected: false,
                routing: None,
                text_diff: None,
                pixel_diff: None,
                excluded_zones: Vec::new(),
                diff_image: Some(rel_path),
            })
        }
        (None, None) => Err(AppError::RenderError {
            page: slot_index,
            message: "Internal error: empty alignment slot".to_string(),
        }),
    }
}
