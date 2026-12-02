mod common;

use std::fs;
use std::process::Command;

use common::{fill_rgb_rect, white_rgb, write_fixture_pdf, FixturePage};
use pdf_diff_ci::report::{ComparisonReport, PageDiffMode, PageStatus};
use tempfile::tempdir;

fn bin_path() -> &'static str {
    env!("CARGO_BIN_EXE_pdf-diff-ci")
}

fn rich_text_lines(prefix: &str) -> Vec<String> {
    vec![
        format!("{prefix} Document Title and Verification Header Section"),
        format!("{prefix} This paragraph contains more than fifteen clear English words for deterministic testing."),
        format!("{prefix} Quarterly revenue reached 1250000 dollars with steady operational margin."),
        format!("{prefix} All compliance checks passed across staging and production pipelines."),
    ]
}

#[test]
fn test_identical_text_pdfs_exit_0() {
    let dir = tempdir().unwrap();
    let base_pdf = dir.path().join("base.pdf");
    let gen_pdf = dir.path().join("gen.pdf");
    let out_dir = dir.path().join("out");

    let pages = vec![FixturePage::Text {
        lines: rich_text_lines("Alpha"),
    }];
    write_fixture_pdf(&base_pdf, &pages);
    write_fixture_pdf(&gen_pdf, &pages);

    let output = Command::new(bin_path())
        .args([
            base_pdf.to_str().unwrap(),
            gen_pdf.to_str().unwrap(),
            "--out-dir",
            out_dir.to_str().unwrap(),
            "--mode",
            "auto",
            "--jobs",
            "2",
        ])
        .output()
        .unwrap();

    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let report: ComparisonReport =
        serde_json::from_str(&fs::read_to_string(out_dir.join("report.json")).unwrap()).unwrap();
    assert!(report.passed);
    assert_eq!(report.pages.len(), 1);
    assert_eq!(report.pages[0].mode, PageDiffMode::Text);
    assert_eq!(report.pages[0].diff_ratio, 0.0);
    assert!(report.pages[0].diff_image.is_none());
}

#[test]
fn test_modified_text_pdf_exit_1_and_tolerance_exit_0() {
    let dir = tempdir().unwrap();
    let base_pdf = dir.path().join("base.pdf");
    let gen_pdf = dir.path().join("gen.pdf");
    let out_strict = dir.path().join("out_strict");
    let out_tol = dir.path().join("out_tol");

    write_fixture_pdf(
        &base_pdf,
        &[FixturePage::Text {
            lines: rich_text_lines("Report"),
        }],
    );

    let mut mod_lines = rich_text_lines("Report");
    mod_lines[2] =
        "Report Quarterly revenue reached 9999999 dollars with steady operational margin."
            .to_string();
    write_fixture_pdf(&gen_pdf, &[FixturePage::Text { lines: mod_lines }]);

    // Strict tolerance -> exit 1
    let strict = Command::new(bin_path())
        .args([
            base_pdf.to_str().unwrap(),
            gen_pdf.to_str().unwrap(),
            "--out-dir",
            out_strict.to_str().unwrap(),
            "--mode",
            "auto",
            "--max-diff-ratio",
            "0.0",
            "--dpi",
            "150",
            "--jobs",
            "2",
        ])
        .output()
        .unwrap();
    assert_eq!(strict.status.code(), Some(1));

    let report: ComparisonReport =
        serde_json::from_str(&fs::read_to_string(out_strict.join("report.json")).unwrap())
            .unwrap();
    assert!(!report.passed);
    assert_eq!(report.pages[0].mode, PageDiffMode::Text);
    let td = report.pages[0].text_diff.as_ref().unwrap();
    assert_eq!(td.replaced_words, 1);
    assert!(!td.diffs.is_empty());
    assert!(!td.diffs[0].baseline_bboxes.is_empty());
    assert!(!td.diffs[0].generated_bboxes.is_empty());
    let diff_img_rel = report.pages[0].diff_image.as_ref().unwrap();
    assert!(out_strict.join(diff_img_rel).is_file());

    // Higher tolerance -> exit 0
    let tol = Command::new(bin_path())
        .args([
            base_pdf.to_str().unwrap(),
            gen_pdf.to_str().unwrap(),
            "--out-dir",
            out_tol.to_str().unwrap(),
            "--max-diff-ratio",
            "0.10",
        ])
        .output()
        .unwrap();
    assert_eq!(tol.status.code(), Some(0));
}

#[test]
fn test_pixel_mode_image_pdfs_exit_0_and_1() {
    let dir = tempdir().unwrap();
    let base_pdf = dir.path().join("scan_base.pdf");
    let sub_pdf = dir.path().join("scan_subthreshold.pdf");
    let chg_pdf = dir.path().join("scan_changed.pdf");
    let out_sub = dir.path().join("out_sub");
    let out_chg = dir.path().join("out_chg");

    let (w, h) = (256u32, 330u32);
    let mut base_rgb = white_rgb(w, h);
    fill_rgb_rect(&mut base_rgb, w, h, 30, 40, 120, 90, [20, 20, 20]);
    fill_rgb_rect(&mut base_rgb, w, h, 40, 140, 200, 180, [40, 40, 40]);

    // Sub-threshold delta (14 <= 24)
    let mut sub_rgb = base_rgb.clone();
    fill_rgb_rect(&mut sub_rgb, w, h, 150, 220, 190, 260, [241, 241, 241]);

    // Significant change (delta 200 > 24)
    let mut chg_rgb = base_rgb.clone();
    fill_rgb_rect(&mut chg_rgb, w, h, 150, 220, 195, 265, [25, 25, 25]);

    write_fixture_pdf(
        &base_pdf,
        &[FixturePage::RgbImage {
            width: w,
            height: h,
            rgb: base_rgb,
        }],
    );
    write_fixture_pdf(
        &sub_pdf,
        &[FixturePage::RgbImage {
            width: w,
            height: h,
            rgb: sub_rgb,
        }],
    );
    write_fixture_pdf(
        &chg_pdf,
        &[FixturePage::RgbImage {
            width: w,
            height: h,
            rgb: chg_rgb,
        }],
    );

    // Sub-threshold -> exit 0, auto-routed to pixel
    let sub_out = Command::new(bin_path())
        .args([
            base_pdf.to_str().unwrap(),
            sub_pdf.to_str().unwrap(),
            "--out-dir",
            out_sub.to_str().unwrap(),
            "--mode",
            "auto",
            "--max-diff-ratio",
            "0.0",
        ])
        .output()
        .unwrap();
    assert_eq!(sub_out.status.code(), Some(0));
    let sub_report: ComparisonReport =
        serde_json::from_str(&fs::read_to_string(out_sub.join("report.json")).unwrap()).unwrap();
    assert_eq!(sub_report.pages[0].mode, PageDiffMode::Pixel);
    assert_eq!(
        sub_report.pages[0]
            .pixel_diff
            .as_ref()
            .unwrap()
            .changed_pixels,
        0
    );

    // Significant change -> exit 1, diff boxes & diff PNG present
    let chg_out = Command::new(bin_path())
        .args([
            base_pdf.to_str().unwrap(),
            chg_pdf.to_str().unwrap(),
            "--out-dir",
            out_chg.to_str().unwrap(),
            "--mode",
            "auto",
            "--max-diff-ratio",
            "0.001",
            "--dpi",
            "150",
        ])
        .output()
        .unwrap();
    assert_eq!(chg_out.status.code(), Some(1));
    let chg_report: ComparisonReport =
        serde_json::from_str(&fs::read_to_string(out_chg.join("report.json")).unwrap()).unwrap();
    assert_eq!(chg_report.pages[0].mode, PageDiffMode::Pixel);
    let pd = chg_report.pages[0].pixel_diff.as_ref().unwrap();
    assert!(pd.changed_pixels > 0);
    assert!(!pd.diff_boxes.is_empty());
    let img_rel = chg_report.pages[0].diff_image.as_ref().unwrap();
    assert!(out_chg.join(img_rel).is_file());
}

#[test]
fn test_pixel_alignment_eliminates_scan_shift_false_positives() {
    let dir = tempdir().unwrap();
    let base_pdf = dir.path().join("scan_orig.pdf");
    let shifted_pdf = dir.path().join("scan_shifted.pdf");
    let out_dir = dir.path().join("out_shift");

    // 612x792 image matches 72 DPI; at 150 DPI shift of 2px in source ~ 4px at 150 DPI
    let (w, h) = (306u32, 396u32);
    let mut orig = white_rgb(w, h);
    fill_rgb_rect(&mut orig, w, h, 40, 50, 140, 110, [10, 10, 10]);
    fill_rgb_rect(&mut orig, w, h, 60, 170, 220, 240, [20, 20, 20]);

    let mut shifted = white_rgb(w, h);
    fill_rgb_rect(&mut shifted, w, h, 43, 47, 143, 107, [10, 10, 10]);
    fill_rgb_rect(&mut shifted, w, h, 63, 167, 223, 237, [20, 20, 20]);

    write_fixture_pdf(
        &base_pdf,
        &[FixturePage::RgbImage {
            width: w,
            height: h,
            rgb: orig,
        }],
    );
    write_fixture_pdf(
        &shifted_pdf,
        &[FixturePage::RgbImage {
            width: w,
            height: h,
            rgb: shifted,
        }],
    );

    let out = Command::new(bin_path())
        .args([
            base_pdf.to_str().unwrap(),
            shifted_pdf.to_str().unwrap(),
            "--out-dir",
            out_dir.to_str().unwrap(),
            "--mode",
            "pixel",
            "--max-diff-ratio",
            "0.005",
            "--dpi",
            "150",
        ])
        .output()
        .unwrap();

    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let report: ComparisonReport =
        serde_json::from_str(&fs::read_to_string(out_dir.join("report.json")).unwrap()).unwrap();
    let pd = report.pages[0].pixel_diff.as_ref().unwrap();
    assert!(pd.alignment.dx != 0 || pd.alignment.dy != 0);
    assert!(pd.changed_pixel_ratio <= 0.005);
}

#[test]
fn test_auto_dual_mode_routing_mixed_document() {
    let dir = tempdir().unwrap();
    let base_pdf = dir.path().join("mixed_a.pdf");
    let gen_pdf = dir.path().join("mixed_b.pdf");
    let out_dir = dir.path().join("out_mixed");

    let (w, h) = (128u32, 160u32);
    let mut scan_img = white_rgb(w, h);
    fill_rgb_rect(&mut scan_img, w, h, 20, 20, 80, 70, [15, 15, 15]);

    // Page 2: noisy/garbled symbols simulating bad OCR layer
    let garbled_lines = vec![
        "@@@###$$$ %%%^^^&&& ***((())) ___+++=== ~~~```||| <<<>>>??? :::;;;".to_string(),
        "###@@@$$$ &&&^^^%%% )))(((* &&&%%%$$$ ###@@@!!! ~~~```||| <<<>>>".to_string(),
    ];

    let pages = vec![
        FixturePage::Text {
            lines: rich_text_lines("Mixed"),
        },
        FixturePage::RgbImage {
            width: w,
            height: h,
            rgb: scan_img,
        },
        FixturePage::Text {
            lines: garbled_lines,
        },
    ];
    write_fixture_pdf(&base_pdf, &pages);
    write_fixture_pdf(&gen_pdf, &pages);

    let out = Command::new(bin_path())
        .args([
            base_pdf.to_str().unwrap(),
            gen_pdf.to_str().unwrap(),
            "--out-dir",
            out_dir.to_str().unwrap(),
            "--mode",
            "auto",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));

    let report: ComparisonReport =
        serde_json::from_str(&fs::read_to_string(out_dir.join("report.json")).unwrap()).unwrap();
    assert_eq!(report.pages.len(), 3);
    assert_eq!(report.pages[0].mode, PageDiffMode::Text);
    assert_eq!(report.pages[1].mode, PageDiffMode::Pixel);
    assert_eq!(report.pages[2].mode, PageDiffMode::Pixel);
}

#[test]
fn test_100_plus_page_alignment_and_throughput() {
    let dir = tempdir().unwrap();
    let base_pdf = dir.path().join("long_base.pdf");
    let gen_pdf = dir.path().join("long_gen.pdf");
    let out_dir = dir.path().join("out_100p");

    let base_pages: Vec<FixturePage> = (0..105)
        .map(|i| FixturePage::Text {
            lines: rich_text_lines(&format!("Page_{i:03}_Anchor_{i}")),
        })
        .collect();

    let mut gen_pages = Vec::with_capacity(106);
    for i in 0..105 {
        if i == 10 {
            gen_pages.push(FixturePage::Text {
                lines: rich_text_lines("Inserted_Special_Cover_Notice_Page_Extra"),
            });
        }
        let mut lines = rich_text_lines(&format!("Page_{i:03}_Anchor_{i}"));
        if i == 85 {
            lines[1] = format!(
                "Page_{i:03}_Anchor_{i} This paragraph contains CHANGED_WORD clear English words for deterministic testing."
            );
        }
        gen_pages.push(FixturePage::Text { lines });
    }

    write_fixture_pdf(&base_pdf, &base_pages);
    write_fixture_pdf(&gen_pdf, &gen_pages);

    let out = Command::new(bin_path())
        .args([
            base_pdf.to_str().unwrap(),
            gen_pdf.to_str().unwrap(),
            "--out-dir",
            out_dir.to_str().unwrap(),
            "--mode",
            "auto",
            "--max-diff-ratio",
            "0.0",
            "--jobs",
            "4",
        ])
        .output()
        .unwrap();

    assert_eq!(out.status.code(), Some(1));

    let report: ComparisonReport =
        serde_json::from_str(&fs::read_to_string(out_dir.join("report.json")).unwrap()).unwrap();
    assert_eq!(report.baseline_page_count, 105);
    assert_eq!(report.generated_page_count, 106);
    assert_eq!(report.summary.total_slots, 106);
    assert_eq!(report.summary.inserted_pages, 1);
    assert_eq!(report.summary.deleted_pages, 0);
    assert_eq!(report.summary.matched_pages, 105);
    // Only the 1 inserted page and 1 modified page should have diffs (no cascade!)
    assert_eq!(report.summary.pages_with_diffs, 2);

    // Check inserted slot is at index 10
    assert_eq!(report.pages[10].status, PageStatus::Inserted);
    assert_eq!(report.pages[10].baseline_page, None);
    assert_eq!(report.pages[10].generated_page, Some(10));

    // Check modified page 85 shifted to slot 86
    assert_eq!(report.pages[86].status, PageStatus::Matched);
    assert_eq!(report.pages[86].baseline_page, Some(85));
    assert_eq!(report.pages[86].generated_page, Some(86));
    assert!(report.pages[86].diff_ratio > 0.0);
}

#[test]
fn test_determinism_across_runs_and_job_counts() {
    let dir = tempdir().unwrap();
    let base_pdf = dir.path().join("det_base.pdf");
    let gen_pdf = dir.path().join("det_gen.pdf");
    let out_j1 = dir.path().join("out_j1");
    let out_j4 = dir.path().join("out_j4");

    write_fixture_pdf(
        &base_pdf,
        &[
            FixturePage::Text {
                lines: rich_text_lines("DetPage0"),
            },
            FixturePage::Text {
                lines: rich_text_lines("DetPage1"),
            },
        ],
    );
    let mut mod_p1 = rich_text_lines("DetPage1");
    mod_p1[3] = "DetPage1 All compliance checks FAILED across staging and production pipelines."
        .to_string();
    write_fixture_pdf(
        &gen_pdf,
        &[
            FixturePage::Text {
                lines: rich_text_lines("DetPage0"),
            },
            FixturePage::Text { lines: mod_p1 },
        ],
    );

    let r1 = Command::new(bin_path())
        .args([
            base_pdf.to_str().unwrap(),
            gen_pdf.to_str().unwrap(),
            "--out-dir",
            out_j1.to_str().unwrap(),
            "--jobs",
            "1",
            "--max-diff-ratio",
            "0.0",
        ])
        .output()
        .unwrap();
    let r4 = Command::new(bin_path())
        .args([
            base_pdf.to_str().unwrap(),
            gen_pdf.to_str().unwrap(),
            "--out-dir",
            out_j4.to_str().unwrap(),
            "--jobs",
            "4",
            "--max-diff-ratio",
            "0.0",
        ])
        .output()
        .unwrap();

    assert_eq!(r1.status.code(), Some(1));
    assert_eq!(r4.status.code(), Some(1));

    let j1_bytes = fs::read(out_j1.join("report.json")).unwrap();
    let j4_bytes = fs::read(out_j4.join("report.json")).unwrap();
    assert_eq!(j1_bytes, j4_bytes, "report.json must be byte-identical");

    let png1 = fs::read(out_j1.join("diffs/page_0002_text_diff.png")).unwrap();
    let png4 = fs::read(out_j4.join("diffs/page_0002_text_diff.png")).unwrap();
    assert_eq!(png1, png4, "diff PNG must be byte-identical");
}

#[test]
fn test_error_exit_code_2() {
    let dir = tempdir().unwrap();
    let valid_pdf = dir.path().join("valid.pdf");
    let corrupt_pdf = dir.path().join("corrupt.pdf");
    write_fixture_pdf(
        &valid_pdf,
        &[FixturePage::Text {
            lines: rich_text_lines("Valid"),
        }],
    );
    fs::write(&corrupt_pdf, b"not a valid pdf header at all").unwrap();

    // 1. Missing input file
    let missing = Command::new(bin_path())
        .args([
            dir.path().join("does_not_exist.pdf").to_str().unwrap(),
            valid_pdf.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(missing.status.code(), Some(2));
    assert!(!missing.stderr.is_empty());

    // 2. Corrupt PDF
    let corrupt = Command::new(bin_path())
        .args([
            valid_pdf.to_str().unwrap(),
            corrupt_pdf.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(corrupt.status.code(), Some(2));
    assert!(!corrupt.stderr.is_empty());

    // 3. Invalid CLI flags
    for bad_args in [
        vec!["--dpi", "10"],
        vec!["--max-diff-ratio", "1.5"],
        vec!["--jobs", "0"],
    ] {
        let mut cmd = Command::new(bin_path());
        cmd.args([valid_pdf.to_str().unwrap(), valid_pdf.to_str().unwrap()]);
        cmd.args(&bad_args);
        let res = cmd.output().unwrap();
        assert_eq!(
            res.status.code(),
            Some(2),
            "expected exit 2 for {:?}",
            bad_args
        );
    }

    // 4. Missing/mismatched native PDFium library
    let pdfium_err = Command::new(bin_path())
        .args([
            valid_pdf.to_str().unwrap(),
            valid_pdf.to_str().unwrap(),
            "--backend",
            "pdfium",
            "--pdfium-lib",
            dir.path().join("nonexistent_libpdfium.so").to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(pdfium_err.status.code(), Some(2));
    let stderr_str = String::from_utf8_lossy(&pdfium_err.stderr);
    assert!(
        stderr_str.contains("PDFium"),
        "expected helpful PDFium error, got: {stderr_str}"
    );
}

#[test]
fn test_html_report_option_table_xss_and_determinism() {
    let dir = tempdir().unwrap();
    let base_pdf = dir.path().join("html_base.pdf");
    let gen_pdf = dir.path().join("html_gen.pdf");
    let out_no_html = dir.path().join("out_no_html");
    let out_j1 = dir.path().join("out_html_j1");
    let out_j4 = dir.path().join("out_html_j4");

    let (w, h) = (160u32, 200u32);
    let mut scan_base = white_rgb(w, h);
    fill_rgb_rect(&mut scan_base, w, h, 20, 20, 90, 80, [20, 20, 20]);
    let mut scan_gen = scan_base.clone();
    fill_rgb_rect(&mut scan_gen, w, h, 100, 100, 140, 140, [30, 30, 30]);

    let mut base_lines = rich_text_lines("HtmlReport");
    base_lines.push("Special token alpha_word appears safely in baseline document.".to_string());
    let mut gen_lines = rich_text_lines("HtmlReport");
    gen_lines.push("Special token <tag>&\"quote\" appears safely in generated document.".to_string());

    write_fixture_pdf(
        &base_pdf,
        &[
            FixturePage::Text { lines: base_lines },
            FixturePage::RgbImage {
                width: w,
                height: h,
                rgb: scan_base,
            },
        ],
    );
    write_fixture_pdf(
        &gen_pdf,
        &[
            FixturePage::Text { lines: gen_lines },
            FixturePage::RgbImage {
                width: w,
                height: h,
                rgb: scan_gen,
            },
        ],
    );

    // Without --html-report, report.html must not be created
    let no_html = Command::new(bin_path())
        .args([
            base_pdf.to_str().unwrap(),
            gen_pdf.to_str().unwrap(),
            "--out-dir",
            out_no_html.to_str().unwrap(),
            "--max-diff-ratio",
            "0.0",
        ])
        .output()
        .unwrap();
    assert_eq!(no_html.status.code(), Some(1));
    assert!(out_no_html.join("report.json").is_file());
    assert!(!out_no_html.join("report.html").exists());

    // With --html-report across --jobs 1 and --jobs 4
    let r1 = Command::new(bin_path())
        .args([
            base_pdf.to_str().unwrap(),
            gen_pdf.to_str().unwrap(),
            "--out-dir",
            out_j1.to_str().unwrap(),
            "--html-report",
            "--max-diff-ratio",
            "0.0",
            "--jobs",
            "1",
        ])
        .output()
        .unwrap();
    let r4 = Command::new(bin_path())
        .args([
            base_pdf.to_str().unwrap(),
            gen_pdf.to_str().unwrap(),
            "--out-dir",
            out_j4.to_str().unwrap(),
            "--html-report",
            "--max-diff-ratio",
            "0.0",
            "--jobs",
            "4",
        ])
        .output()
        .unwrap();
    assert_eq!(r1.status.code(), Some(1));
    assert_eq!(r4.status.code(), Some(1));

    let html_path = out_j1.join("report.html");
    assert!(html_path.is_file());
    let html_bytes_1 = fs::read(&html_path).unwrap();
    let html_bytes_4 = fs::read(out_j4.join("report.html")).unwrap();
    assert_eq!(
        html_bytes_1, html_bytes_4,
        "report.html must be byte-identical across job counts"
    );

    let html = String::from_utf8(html_bytes_1).unwrap();
    assert!(html.contains("<table>"));
    assert!(html.contains("text"));
    assert!(html.contains("pixel"));
    assert!(html.contains("&lt;tag&gt;&amp;&quot;quote&quot;"));
    assert!(!html.contains("<tag>"));
    assert!(html.contains("diffs/page_0001_text_diff.png"));
    assert!(html.contains("diffs/page_0002_pixel_diff.png"));
}
