mod common;

use std::fs;
use std::process::Command;

use common::{fill_rgb_rect, white_rgb, write_fixture_pdf, FixturePage, StyledSpan};
use pdf_diff_ci::report::{
    ComparisonReport, ComparisonResult, PageDiffMode, PageStatus, WordDiffOp,
};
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
        serde_json::from_str(&fs::read_to_string(out_strict.join("report.json")).unwrap()).unwrap();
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
        .args([valid_pdf.to_str().unwrap(), corrupt_pdf.to_str().unwrap()])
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
            dir.path()
                .join("nonexistent_libpdfium.so")
                .to_str()
                .unwrap(),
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
    gen_lines
        .push("Special token <tag>&\"quote\" appears safely in generated document.".to_string());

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

#[test]
fn test_rules_yaml_excludes_text_zone() {
    let dir = tempdir().unwrap();
    let base_pdf = dir.path().join("base.pdf");
    let gen_pdf = dir.path().join("gen.pdf");
    let gen_outside_pdf = dir.path().join("gen_outside.pdf");
    let rules_path = dir.path().join("rules.yaml");
    let out_pass = dir.path().join("out_pass");
    let out_fail = dir.path().join("out_fail");

    // Line 0 is rendered near top-left y ~ 60..72 pt on a 612x792 Letter page.
    let mut base_lines = vec!["Generated Timestamp 2026-12-01 Build 1001".to_string()];
    base_lines.extend(rich_text_lines("Stable"));

    let mut gen_lines = vec!["Generated Timestamp 2026-12-03 Build 2045".to_string()];
    gen_lines.extend(rich_text_lines("Stable"));

    let mut gen_outside_lines = gen_lines.clone();
    gen_outside_lines[3] =
        "Stable Quarterly revenue reached 9999999 dollars with steady operational margin."
            .to_string();

    write_fixture_pdf(&base_pdf, &[FixturePage::Text { lines: base_lines }]);
    write_fixture_pdf(&gen_pdf, &[FixturePage::Text { lines: gen_lines }]);
    write_fixture_pdf(
        &gen_outside_pdf,
        &[FixturePage::Text {
            lines: gen_outside_lines,
        }],
    );

    fs::write(
        &rules_path,
        r#"
version: 1
defaults:
  units: points
  origin: top_left
exclude_zones:
  - name: header_timestamp
    pages: all
    x0: 60
    y0: 50
    x1: 580
    y1: 78
"#,
    )
    .unwrap();

    // Change strictly inside excluded zone -> exit 0
    let pass_out = Command::new(bin_path())
        .args([
            base_pdf.to_str().unwrap(),
            gen_pdf.to_str().unwrap(),
            "--out-dir",
            out_pass.to_str().unwrap(),
            "--rules",
            rules_path.to_str().unwrap(),
            "--max-diff-ratio",
            "0.0",
            "--jobs",
            "2",
        ])
        .output()
        .unwrap();
    assert_eq!(
        pass_out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&pass_out.stderr)
    );
    let pass_report: ComparisonReport =
        serde_json::from_str(&fs::read_to_string(out_pass.join("report.json")).unwrap()).unwrap();
    assert!(pass_report.passed);
    assert_eq!(pass_report.result, ComparisonResult::Rule);
    assert_eq!(pass_report.summary.pages_with_rule_diffs, 1);
    assert_eq!(pass_report.rules_file.as_deref(), Some("rules.yaml"));
    assert_eq!(pass_report.excluded_zone_rules_count, 1);
    assert_eq!(pass_report.pages[0].mode, PageDiffMode::Text);
    assert_eq!(pass_report.pages[0].diff_ratio, 0.0);
    assert_eq!(pass_report.pages[0].result, ComparisonResult::Rule);
    assert!(pass_report.pages[0].excluded_diff_detected);
    assert_eq!(pass_report.pages[0].excluded_zones.len(), 1);
    assert_eq!(
        pass_report.pages[0].excluded_zones[0].name.as_deref(),
        Some("header_timestamp")
    );
    assert!(pass_report.pages[0].diff_image.is_none());

    // Change outside excluded zone -> exit 1 (FAIL overrides RULE, while excluded_diff_detected stays true)
    let fail_out = Command::new(bin_path())
        .args([
            base_pdf.to_str().unwrap(),
            gen_outside_pdf.to_str().unwrap(),
            "--out-dir",
            out_fail.to_str().unwrap(),
            "--rules",
            rules_path.to_str().unwrap(),
            "--max-diff-ratio",
            "0.0",
            "--jobs",
            "2",
        ])
        .output()
        .unwrap();
    assert_eq!(fail_out.status.code(), Some(1));
    let fail_report: ComparisonReport =
        serde_json::from_str(&fs::read_to_string(out_fail.join("report.json")).unwrap()).unwrap();
    assert!(!fail_report.passed);
    assert_eq!(fail_report.result, ComparisonResult::Fail);
    assert_eq!(fail_report.pages[0].result, ComparisonResult::Fail);
    assert!(fail_report.pages[0].excluded_diff_detected);
    assert_eq!(
        fail_report.pages[0]
            .text_diff
            .as_ref()
            .unwrap()
            .replaced_words,
        1
    );
    let img_rel = fail_report.pages[0].diff_image.as_ref().unwrap();
    assert!(out_fail.join(img_rel).is_file());
}

#[test]
fn test_rules_json_excludes_pixel_zone() {
    let dir = tempdir().unwrap();
    let base_pdf = dir.path().join("px_base.pdf");
    let gen_inside_pdf = dir.path().join("px_gen_inside.pdf");
    let gen_outside_pdf = dir.path().join("px_gen_outside.pdf");
    let rules_path = dir.path().join("rules.json");
    let out_pass = dir.path().join("out_pass");
    let out_fail = dir.path().join("out_fail");

    let (w, h) = (200u32, 250u32);
    let mut base_rgb = white_rgb(w, h);
    // Static anchor outside excluded region
    fill_rgb_rect(&mut base_rgb, w, h, 30, 100, 120, 150, [25, 25, 25]);
    // Dynamic header box inside top 20%
    fill_rgb_rect(&mut base_rgb, w, h, 20, 10, 160, 40, [40, 40, 40]);

    let mut gen_inside_rgb = base_rgb.clone();
    fill_rgb_rect(&mut gen_inside_rgb, w, h, 20, 10, 160, 40, [255, 255, 255]);
    fill_rgb_rect(&mut gen_inside_rgb, w, h, 30, 12, 175, 42, [10, 10, 10]);

    let mut gen_outside_rgb = gen_inside_rgb.clone();
    fill_rgb_rect(&mut gen_outside_rgb, w, h, 120, 170, 170, 210, [0, 0, 0]);

    write_fixture_pdf(
        &base_pdf,
        &[FixturePage::RgbImage {
            width: w,
            height: h,
            rgb: base_rgb,
        }],
    );
    write_fixture_pdf(
        &gen_inside_pdf,
        &[FixturePage::RgbImage {
            width: w,
            height: h,
            rgb: gen_inside_rgb,
        }],
    );
    write_fixture_pdf(
        &gen_outside_pdf,
        &[FixturePage::RgbImage {
            width: w,
            height: h,
            rgb: gen_outside_rgb,
        }],
    );

    fs::write(
        &rules_path,
        r#"{
  "version": 1,
  "exclude_zones": [
    {
      "name": "top_banner",
      "pages": "all",
      "units": "percent",
      "origin": "top_left",
      "x": 5,
      "y": 2,
      "width": 90,
      "height": 18
    }
  ]
}"#,
    )
    .unwrap();

    // Changes inside top_banner only -> exit 0
    let pass_out = Command::new(bin_path())
        .args([
            base_pdf.to_str().unwrap(),
            gen_inside_pdf.to_str().unwrap(),
            "--out-dir",
            out_pass.to_str().unwrap(),
            "--rules",
            rules_path.to_str().unwrap(),
            "--mode",
            "pixel",
            "--max-diff-ratio",
            "0.0",
            "--jobs",
            "2",
        ])
        .output()
        .unwrap();
    assert_eq!(
        pass_out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&pass_out.stderr)
    );
    let pass_report: ComparisonReport =
        serde_json::from_str(&fs::read_to_string(out_pass.join("report.json")).unwrap()).unwrap();
    assert!(pass_report.passed);
    assert_eq!(pass_report.result, ComparisonResult::Rule);
    assert_eq!(pass_report.pages[0].result, ComparisonResult::Rule);
    assert!(pass_report.pages[0].excluded_diff_detected);
    assert_eq!(pass_report.rules_file.as_deref(), Some("rules.json"));
    assert_eq!(pass_report.pages[0].mode, PageDiffMode::Pixel);
    assert_eq!(
        pass_report.pages[0]
            .pixel_diff
            .as_ref()
            .unwrap()
            .changed_pixels,
        0
    );
    assert_eq!(pass_report.pages[0].excluded_zones.len(), 1);

    // Additional change outside excluded zone -> exit 1
    let fail_out = Command::new(bin_path())
        .args([
            base_pdf.to_str().unwrap(),
            gen_outside_pdf.to_str().unwrap(),
            "--out-dir",
            out_fail.to_str().unwrap(),
            "--rules",
            rules_path.to_str().unwrap(),
            "--mode",
            "pixel",
            "--max-diff-ratio",
            "0.0",
            "--jobs",
            "2",
        ])
        .output()
        .unwrap();
    assert_eq!(fail_out.status.code(), Some(1));
    let fail_report: ComparisonReport =
        serde_json::from_str(&fs::read_to_string(out_fail.join("report.json")).unwrap()).unwrap();
    assert!(!fail_report.passed);
    assert!(
        fail_report.pages[0]
            .pixel_diff
            .as_ref()
            .unwrap()
            .changed_pixels
            > 0
    );
    let img_rel = fail_report.pages[0].diff_image.as_ref().unwrap();
    assert!(out_fail.join(img_rel).is_file());
}

#[test]
fn test_rules_page_scoped_exclusion() {
    let dir = tempdir().unwrap();
    let base_pdf = dir.path().join("p_base.pdf");
    let gen_pdf = dir.path().join("p_gen.pdf");
    let rules_path = dir.path().join("page1_only.yaml");
    let out_dir = dir.path().join("out");

    let mut p1_base = vec!["Build ID 100 on cover page".to_string()];
    p1_base.extend(rich_text_lines("CoverPage"));
    let mut p1_gen = vec!["Build ID 999 on cover page".to_string()];
    p1_gen.extend(rich_text_lines("CoverPage"));

    let mut p2_base = vec!["Build ID 100 on second page".to_string()];
    p2_base.extend(rich_text_lines("SecondPage"));
    let mut p2_gen = vec!["Build ID 999 on second page".to_string()];
    p2_gen.extend(rich_text_lines("SecondPage"));

    write_fixture_pdf(
        &base_pdf,
        &[
            FixturePage::Text { lines: p1_base },
            FixturePage::Text { lines: p2_base },
        ],
    );
    write_fixture_pdf(
        &gen_pdf,
        &[
            FixturePage::Text { lines: p1_gen },
            FixturePage::Text { lines: p2_gen },
        ],
    );

    fs::write(
        &rules_path,
        r#"
version: 1
exclude_zones:
  - name: cover_build_id
    pages: [1]
    units: points
    x0: 60
    y0: 50
    x1: 580
    y1: 78
"#,
    )
    .unwrap();

    let out = Command::new(bin_path())
        .args([
            base_pdf.to_str().unwrap(),
            gen_pdf.to_str().unwrap(),
            "--out-dir",
            out_dir.to_str().unwrap(),
            "--rules",
            rules_path.to_str().unwrap(),
            "--max-diff-ratio",
            "0.0",
            "--jobs",
            "2",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));

    let report: ComparisonReport =
        serde_json::from_str(&fs::read_to_string(out_dir.join("report.json")).unwrap()).unwrap();
    assert!(!report.passed);
    assert_eq!(report.result, ComparisonResult::Fail);
    assert_eq!(report.pages.len(), 2);
    // Page 1 excluded with diff inside excluded zone -> RULE (yellow)
    assert_eq!(report.pages[0].diff_ratio, 0.0);
    assert!(!report.pages[0].exceeds_tolerance);
    assert_eq!(report.pages[0].result, ComparisonResult::Rule);
    assert!(report.pages[0].excluded_diff_detected);
    assert_eq!(report.pages[0].excluded_zones.len(), 1);
    // Page 2 not excluded -> fails (FAIL red)
    assert!(report.pages[1].diff_ratio > 0.0);
    assert!(report.pages[1].exceeds_tolerance);
    assert_eq!(report.pages[1].result, ComparisonResult::Fail);
    assert!(!report.pages[1].excluded_diff_detected);
    assert!(report.pages[1].excluded_zones.is_empty());
}

#[test]
fn test_invalid_or_missing_rules_exits_2() {
    let dir = tempdir().unwrap();
    let pdf = dir.path().join("valid.pdf");
    write_fixture_pdf(
        &pdf,
        &[FixturePage::Text {
            lines: rich_text_lines("Valid"),
        }],
    );

    // Missing rules file
    let missing = Command::new(bin_path())
        .args([
            pdf.to_str().unwrap(),
            pdf.to_str().unwrap(),
            "--rules",
            dir.path().join("does_not_exist.yaml").to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(missing.status.code(), Some(2));

    // Malformed / invalid schema rules file
    let bad_rules = dir.path().join("bad_rules.json");
    fs::write(&bad_rules, r#"{"version": 99, "exclude_zones": []}"#).unwrap();
    let invalid = Command::new(bin_path())
        .args([
            pdf.to_str().unwrap(),
            pdf.to_str().unwrap(),
            "--rules",
            bad_rules.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(invalid.status.code(), Some(2));
    let stderr_str = String::from_utf8_lossy(&invalid.stderr);
    assert!(
        stderr_str.contains("Invalid rules"),
        "expected 'Invalid rules' error, got: {stderr_str}"
    );
}

#[test]
fn test_html_report_with_rules_and_determinism() {
    let dir = tempdir().unwrap();
    let base_pdf = dir.path().join("base.pdf");
    let gen_pdf = dir.path().join("gen.pdf");
    let rules_path = dir.path().join("zone_rules.yaml");
    let out_j1 = dir.path().join("out_j1");
    let out_j4 = dir.path().join("out_j4");

    let mut base_lines = vec!["Timestamp 2026-01-01".to_string()];
    base_lines.extend(rich_text_lines("HtmlRules"));
    let mut gen_lines = vec!["Timestamp 2026-12-03".to_string()];
    gen_lines.extend(rich_text_lines("HtmlRules"));
    gen_lines[2] = "HtmlRules Document Title and Altered Header Section".to_string();

    write_fixture_pdf(&base_pdf, &[FixturePage::Text { lines: base_lines }]);
    write_fixture_pdf(&gen_pdf, &[FixturePage::Text { lines: gen_lines }]);

    fs::write(
        &rules_path,
        r#"
version: 1
exclude_zones:
  - name: "header<tag>"
    pages: all
    units: points
    x0: 60
    y0: 50
    x1: 580
    y1: 78
"#,
    )
    .unwrap();

    for (jobs, out) in [("1", &out_j1), ("4", &out_j4)] {
        let res = Command::new(bin_path())
            .args([
                base_pdf.to_str().unwrap(),
                gen_pdf.to_str().unwrap(),
                "--out-dir",
                out.to_str().unwrap(),
                "--rules",
                rules_path.to_str().unwrap(),
                "--html-report",
                "--max-diff-ratio",
                "0.0",
                "--jobs",
                jobs,
            ])
            .output()
            .unwrap();
        assert_eq!(res.status.code(), Some(1));
    }

    let html_1 = fs::read(out_j1.join("report.html")).unwrap();
    let html_4 = fs::read(out_j4.join("report.html")).unwrap();
    assert_eq!(html_1, html_4);

    let html_str = String::from_utf8(html_1).unwrap();
    assert!(html_str.contains("Exclusion Rules"));
    assert!(html_str.contains("zone_rules.yaml"));
    assert!(html_str.contains("header&lt;tag&gt;"));
    assert!(!html_str.contains("header<tag>"));
}

#[test]
fn test_generate_rules_yaml_and_json_roundtrip_text_and_pixel() {
    let dir = tempdir().unwrap();

    // 1. Text mode (multi-page YAML): repeating header change on p1+p2 AND body change on p2 only
    let t_base = dir.path().join("t_base.pdf");
    let t_gen = dir.path().join("t_gen.pdf");
    let starter_yaml = dir.path().join("starter.yaml");
    let out_t1 = dir.path().join("out_t1");
    let out_t2 = dir.path().join("out_t2");

    let mut p1_base = vec!["Build Timestamp 2026-01-01".to_string()];
    p1_base.extend(rich_text_lines("PageOne"));
    let mut p1_gen = vec!["Build Timestamp 2026-12-03".to_string()];
    p1_gen.extend(rich_text_lines("PageOne"));

    let mut p2_base = vec!["Build Timestamp 2026-01-01".to_string()];
    p2_base.extend(rich_text_lines("PageTwo"));
    let mut p2_gen = vec!["Build Timestamp 2026-12-03".to_string()];
    let mut p2_gen_body = rich_text_lines("PageTwo");
    p2_gen_body[2] =
        "PageTwo Quarterly revenue reached 8888888 dollars with steady operational margin."
            .to_string();
    p2_gen.extend(p2_gen_body);

    write_fixture_pdf(
        &t_base,
        &[
            FixturePage::Text { lines: p1_base },
            FixturePage::Text { lines: p2_base },
        ],
    );
    write_fixture_pdf(
        &t_gen,
        &[
            FixturePage::Text { lines: p1_gen },
            FixturePage::Text { lines: p2_gen },
        ],
    );

    let first_text = Command::new(bin_path())
        .args([
            t_base.to_str().unwrap(),
            t_gen.to_str().unwrap(),
            "--out-dir",
            out_t1.to_str().unwrap(),
            "--generate-rules",
            starter_yaml.to_str().unwrap(),
            "--max-diff-ratio",
            "0.0",
            "--jobs",
            "2",
        ])
        .output()
        .unwrap();
    assert_eq!(first_text.status.code(), Some(1));
    assert!(starter_yaml.is_file());
    let yaml_text = fs::read_to_string(&starter_yaml).unwrap();
    assert!(
        yaml_text.contains("pages: all"),
        "expected repeating header clustered as pages: all, got:\n{yaml_text}"
    );
    assert!(
        yaml_text.contains("pages: 2"),
        "expected page 2 body diff scoped to pages: 2, got:\n{yaml_text}"
    );

    // Re-run using the generated YAML rules -> passes with 0 diffs
    let second_text = Command::new(bin_path())
        .args([
            t_base.to_str().unwrap(),
            t_gen.to_str().unwrap(),
            "--out-dir",
            out_t2.to_str().unwrap(),
            "--rules",
            starter_yaml.to_str().unwrap(),
            "--max-diff-ratio",
            "0.0",
            "--jobs",
            "2",
        ])
        .output()
        .unwrap();
    assert_eq!(
        second_text.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&second_text.stderr)
    );
    let t2_report: ComparisonReport =
        serde_json::from_str(&fs::read_to_string(out_t2.join("report.json")).unwrap()).unwrap();
    assert!(t2_report.passed);
    assert_eq!(t2_report.summary.pages_with_diffs, 0);

    // 2. Pixel mode (JSON) + iterative merge (--rules + --generate-rules)
    let p_base = dir.path().join("p_base.pdf");
    let p_gen1 = dir.path().join("p_gen1.pdf");
    let p_gen2 = dir.path().join("p_gen2.pdf");
    let starter_json = dir.path().join("starter.json");
    let updated_json = dir.path().join("updated.json");
    let out_p1 = dir.path().join("out_p1");
    let out_p2 = dir.path().join("out_p2");
    let out_p3 = dir.path().join("out_p3");
    let out_p4 = dir.path().join("out_p4");

    let (w, h) = (200u32, 250u32);
    let mut rgb_base = white_rgb(w, h);
    fill_rgb_rect(&mut rgb_base, w, h, 20, 120, 100, 170, [25, 25, 25]);
    let mut rgb_gen1 = rgb_base.clone();
    fill_rgb_rect(&mut rgb_gen1, w, h, 30, 20, 140, 45, [15, 15, 15]);
    let mut rgb_gen2 = rgb_gen1.clone();
    fill_rgb_rect(&mut rgb_gen2, w, h, 120, 190, 175, 225, [30, 30, 30]);

    write_fixture_pdf(
        &p_base,
        &[FixturePage::RgbImage {
            width: w,
            height: h,
            rgb: rgb_base,
        }],
    );
    write_fixture_pdf(
        &p_gen1,
        &[FixturePage::RgbImage {
            width: w,
            height: h,
            rgb: rgb_gen1,
        }],
    );
    write_fixture_pdf(
        &p_gen2,
        &[FixturePage::RgbImage {
            width: w,
            height: h,
            rgb: rgb_gen2,
        }],
    );

    let px_first = Command::new(bin_path())
        .args([
            p_base.to_str().unwrap(),
            p_gen1.to_str().unwrap(),
            "--out-dir",
            out_p1.to_str().unwrap(),
            "--mode",
            "pixel",
            "--generate-rules",
            starter_json.to_str().unwrap(),
            "--max-diff-ratio",
            "0.0",
            "--jobs",
            "2",
        ])
        .output()
        .unwrap();
    assert_eq!(px_first.status.code(), Some(1));
    assert!(starter_json.is_file());
    let json_val: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&starter_json).unwrap()).unwrap();
    assert_eq!(json_val["exclude_zones"].as_array().unwrap().len(), 1);

    let px_second = Command::new(bin_path())
        .args([
            p_base.to_str().unwrap(),
            p_gen1.to_str().unwrap(),
            "--out-dir",
            out_p2.to_str().unwrap(),
            "--mode",
            "pixel",
            "--rules",
            starter_json.to_str().unwrap(),
            "--max-diff-ratio",
            "0.0",
            "--jobs",
            "2",
        ])
        .output()
        .unwrap();
    assert_eq!(px_second.status.code(), Some(0));
    let p2_report: ComparisonReport =
        serde_json::from_str(&fs::read_to_string(out_p2.join("report.json")).unwrap()).unwrap();
    assert_eq!(
        p2_report.pages[0]
            .pixel_diff
            .as_ref()
            .unwrap()
            .changed_pixels,
        0
    );

    // Iterative merge: keep starter.json rule and add the newly introduced diff
    let px_merge = Command::new(bin_path())
        .args([
            p_base.to_str().unwrap(),
            p_gen2.to_str().unwrap(),
            "--out-dir",
            out_p3.to_str().unwrap(),
            "--mode",
            "pixel",
            "--rules",
            starter_json.to_str().unwrap(),
            "--generate-rules",
            updated_json.to_str().unwrap(),
            "--max-diff-ratio",
            "0.0",
            "--jobs",
            "2",
        ])
        .output()
        .unwrap();
    assert_eq!(px_merge.status.code(), Some(1));
    let updated_val: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&updated_json).unwrap()).unwrap();
    assert_eq!(updated_val["exclude_zones"].as_array().unwrap().len(), 2);

    let px_final = Command::new(bin_path())
        .args([
            p_base.to_str().unwrap(),
            p_gen2.to_str().unwrap(),
            "--out-dir",
            out_p4.to_str().unwrap(),
            "--mode",
            "pixel",
            "--rules",
            updated_json.to_str().unwrap(),
            "--max-diff-ratio",
            "0.0",
            "--jobs",
            "2",
        ])
        .output()
        .unwrap();
    assert_eq!(px_final.status.code(), Some(0));

    // 3. Negative --rules-padding -> exit 2
    let bad_pad = Command::new(bin_path())
        .args([
            p_base.to_str().unwrap(),
            p_gen1.to_str().unwrap(),
            "--rules-padding=-1.0",
        ])
        .output()
        .unwrap();
    assert_eq!(bad_pad.status.code(), Some(2));
}

#[test]
fn test_rule_status_yellow_html_vs_pass_when_excluded_zone_unchanged() {
    let dir = tempdir().unwrap();
    let base_pdf = dir.path().join("base.pdf");
    let gen_diff_in_zone = dir.path().join("gen_diff_in_zone.pdf");
    let rules_path = dir.path().join("rules.yaml");
    let out_rule = dir.path().join("out_rule");
    let out_pass = dir.path().join("out_pass");

    let mut base_lines = vec!["Generated Timestamp 2026-01-01".to_string()];
    base_lines.extend(rich_text_lines("StatusCheck"));
    let mut gen_lines = vec!["Generated Timestamp 2026-12-03".to_string()];
    gen_lines.extend(rich_text_lines("StatusCheck"));

    write_fixture_pdf(&base_pdf, &[FixturePage::Text { lines: base_lines }]);
    write_fixture_pdf(&gen_diff_in_zone, &[FixturePage::Text { lines: gen_lines }]);

    fs::write(
        &rules_path,
        r#"
version: 1
exclude_zones:
  - name: timestamp
    pages: all
    units: points
    x0: 60
    y0: 50
    x1: 580
    y1: 78
"#,
    )
    .unwrap();

    // 1. Difference inside excluded zone -> exit 0, status RULE (yellow)
    let rule_run = Command::new(bin_path())
        .args([
            base_pdf.to_str().unwrap(),
            gen_diff_in_zone.to_str().unwrap(),
            "--out-dir",
            out_rule.to_str().unwrap(),
            "--rules",
            rules_path.to_str().unwrap(),
            "--html-report",
            "--max-diff-ratio",
            "0.0",
            "--jobs",
            "2",
        ])
        .output()
        .unwrap();
    assert_eq!(rule_run.status.code(), Some(0));
    let rule_stdout = String::from_utf8_lossy(&rule_run.stdout);
    assert!(
        rule_stdout.contains("[RULE]"),
        "expected [RULE] in stdout, got:\n{rule_stdout}"
    );
    let rule_report: ComparisonReport =
        serde_json::from_str(&fs::read_to_string(out_rule.join("report.json")).unwrap()).unwrap();
    assert!(rule_report.passed);
    assert_eq!(rule_report.result, ComparisonResult::Rule);
    assert_eq!(rule_report.pages[0].result, ComparisonResult::Rule);
    assert!(rule_report.pages[0].excluded_diff_detected);

    let rule_html = fs::read_to_string(out_rule.join("report.html")).unwrap();
    assert!(rule_html.contains("badge-rule"));
    assert!(rule_html.contains(">RULE<"));
    assert!(rule_html.contains(r#"class="row-rule""#));
    assert!(!rule_html.contains(r#"<span class="badge badge-fail">FAIL</span>"#));

    // 2. Identical PDFs with the same rules file -> exit 0, status PASS (green), NOT RULE
    let pass_run = Command::new(bin_path())
        .args([
            base_pdf.to_str().unwrap(),
            base_pdf.to_str().unwrap(),
            "--out-dir",
            out_pass.to_str().unwrap(),
            "--rules",
            rules_path.to_str().unwrap(),
            "--html-report",
            "--max-diff-ratio",
            "0.0",
            "--jobs",
            "2",
        ])
        .output()
        .unwrap();
    assert_eq!(pass_run.status.code(), Some(0));
    let pass_stdout = String::from_utf8_lossy(&pass_run.stdout);
    assert!(
        pass_stdout.contains("[PASS]"),
        "expected [PASS] in stdout, got:\n{pass_stdout}"
    );
    let pass_report: ComparisonReport =
        serde_json::from_str(&fs::read_to_string(out_pass.join("report.json")).unwrap()).unwrap();
    assert!(pass_report.passed);
    assert_eq!(pass_report.result, ComparisonResult::Pass);
    assert_eq!(pass_report.pages[0].result, ComparisonResult::Pass);
    assert!(!pass_report.pages[0].excluded_diff_detected);

    let pass_html = fs::read_to_string(out_pass.join("report.html")).unwrap();
    assert!(pass_html.contains(r#"<span class="badge badge-pass">PASS</span>"#));
    assert!(!pass_html.contains(r#"<span class="badge badge-rule">RULE</span>"#));
}

fn styled_lines_uniform(lines: &[String], base_font: &str, font_size: f32) -> Vec<Vec<StyledSpan>> {
    lines
        .iter()
        .map(|l| vec![StyledSpan::new(l.clone(), base_font, font_size)])
        .collect()
}

#[test]
fn test_font_family_diff_identical_text_fails_and_ignore_fonts_passes() {
    let dir = tempdir().unwrap();
    let base_pdf = dir.path().join("base_helvetica.pdf");
    let gen_pdf = dir.path().join("gen_times.pdf");
    let out_default = dir.path().join("out_default");
    let out_ignored = dir.path().join("out_ignored");

    let lines = rich_text_lines("Alpha");
    write_fixture_pdf(
        &base_pdf,
        &[FixturePage::StyledText {
            lines: styled_lines_uniform(&lines, "Helvetica", 12.0),
        }],
    );
    write_fixture_pdf(
        &gen_pdf,
        &[FixturePage::StyledText {
            lines: styled_lines_uniform(&lines, "Times-Roman", 12.0),
        }],
    );

    // Default run: identical text but different font family -> exit 1
    let default_run = Command::new(bin_path())
        .args([
            base_pdf.to_str().unwrap(),
            gen_pdf.to_str().unwrap(),
            "--out-dir",
            out_default.to_str().unwrap(),
            "--html-report",
            "--max-diff-ratio",
            "0.0",
            "--jobs",
            "2",
        ])
        .output()
        .unwrap();
    assert_eq!(
        default_run.status.code(),
        Some(1),
        "stderr: {}",
        String::from_utf8_lossy(&default_run.stderr)
    );

    let report: ComparisonReport =
        serde_json::from_str(&fs::read_to_string(out_default.join("report.json")).unwrap())
            .unwrap();
    assert!(!report.passed);
    assert!(report.check_fonts);
    assert_eq!(report.summary.pages_with_font_diffs, 1);
    assert_eq!(report.pages[0].mode, PageDiffMode::Text);

    let td = report.pages[0].text_diff.as_ref().unwrap();
    assert_eq!(td.inserted_words, 0);
    assert_eq!(td.deleted_words, 0);
    assert_eq!(td.replaced_words, 0);
    assert!(td.font_changed_words > 0);
    assert_eq!(td.font_changed_words, td.baseline_word_count);
    assert!(td.diffs.iter().all(|d| d.op == WordDiffOp::FontChange));
    assert_eq!(
        td.diffs[0].baseline_font.as_ref().unwrap().name,
        "Helvetica"
    );
    assert_eq!(
        td.diffs[0].generated_font.as_ref().unwrap().name,
        "Times-Roman"
    );

    let diff_img_rel = report.pages[0].diff_image.as_ref().unwrap();
    assert!(out_default.join(diff_img_rel).is_file());

    let html = fs::read_to_string(out_default.join("report.html")).unwrap();
    assert!(html.contains("font_change"));
    assert!(html.contains("Helvetica"));
    assert!(html.contains("Times-Roman"));

    // With --ignore-fonts -> exit 0, zero diffs
    let ignored_run = Command::new(bin_path())
        .args([
            base_pdf.to_str().unwrap(),
            gen_pdf.to_str().unwrap(),
            "--out-dir",
            out_ignored.to_str().unwrap(),
            "--ignore-fonts",
            "--max-diff-ratio",
            "0.0",
            "--jobs",
            "2",
        ])
        .output()
        .unwrap();
    assert_eq!(ignored_run.status.code(), Some(0));

    let ignored_report: ComparisonReport =
        serde_json::from_str(&fs::read_to_string(out_ignored.join("report.json")).unwrap())
            .unwrap();
    assert!(ignored_report.passed);
    assert!(!ignored_report.check_fonts);
    assert_eq!(ignored_report.pages[0].diff_ratio, 0.0);
    assert_eq!(
        ignored_report.pages[0]
            .text_diff
            .as_ref()
            .unwrap()
            .font_changed_words,
        0
    );
    assert!(ignored_report.pages[0].diff_image.is_none());
}

#[test]
fn test_single_word_bold_italic_and_size_tolerance_diffs() {
    let dir = tempdir().unwrap();
    let base_pdf = dir.path().join("base.pdf");
    let styled_pdf = dir.path().join("styled.pdf");
    let slight_size_pdf = dir.path().join("slight_size.pdf");
    let big_size_pdf = dir.path().join("big_size.pdf");

    let base_lines = vec![
        vec![StyledSpan::new(
            "Quarterly Revenue Summary Report Overview Section",
            "Helvetica",
            12.0,
        )],
        vec![StyledSpan::new(
            "Total operational expenses remained steady across all regions",
            "Helvetica",
            12.0,
        )],
        vec![StyledSpan::new(
            "All verification checks completed without any missing records",
            "Helvetica",
            12.0,
        )],
    ];
    let styled_lines = vec![
        vec![StyledSpan::new(
            "Quarterly Revenue Summary Report Overview Section",
            "Helvetica",
            12.0,
        )],
        vec![
            StyledSpan::new("Total operational ", "Helvetica", 12.0),
            StyledSpan::new("expenses", "Helvetica-Bold", 12.0),
            StyledSpan::new(" remained ", "Helvetica", 12.0),
            StyledSpan::new("steady", "Helvetica-Oblique", 12.0),
            StyledSpan::new(" across all regions", "Helvetica", 12.0),
        ],
        vec![StyledSpan::new(
            "All verification checks completed without any missing records",
            "Helvetica",
            12.0,
        )],
    ];

    write_fixture_pdf(
        &base_pdf,
        &[FixturePage::StyledText {
            lines: base_lines.clone(),
        }],
    );
    write_fixture_pdf(
        &styled_pdf,
        &[FixturePage::StyledText {
            lines: styled_lines,
        }],
    );

    let out_styled = dir.path().join("out_styled");
    let styled_run = Command::new(bin_path())
        .args([
            base_pdf.to_str().unwrap(),
            styled_pdf.to_str().unwrap(),
            "--out-dir",
            out_styled.to_str().unwrap(),
            "--max-diff-ratio",
            "0.0",
        ])
        .output()
        .unwrap();
    assert_eq!(styled_run.status.code(), Some(1));
    let styled_report: ComparisonReport =
        serde_json::from_str(&fs::read_to_string(out_styled.join("report.json")).unwrap()).unwrap();
    let td = styled_report.pages[0].text_diff.as_ref().unwrap();
    assert_eq!(td.inserted_words, 0);
    assert_eq!(td.deleted_words, 0);
    assert_eq!(td.replaced_words, 0);
    assert_eq!(td.font_changed_words, 2);
    assert_eq!(td.diffs.len(), 2);
    assert_eq!(td.diffs[0].baseline_words, vec!["expenses"]);
    assert!(td.diffs[0].generated_font.as_ref().unwrap().bold);
    assert!(!td.diffs[0].generated_font.as_ref().unwrap().italic);
    assert_eq!(td.diffs[1].baseline_words, vec!["steady"]);
    assert!(td.diffs[1].generated_font.as_ref().unwrap().italic);
    assert!(!td.diffs[1].generated_font.as_ref().unwrap().bold);

    // Size change 12.0 -> 12.2: passes under default 0.25pt, fails under 0.1pt
    let slight_lines = styled_lines_uniform(&rich_text_lines("Size"), "Helvetica", 12.2);
    let base_size_lines = styled_lines_uniform(&rich_text_lines("Size"), "Helvetica", 12.0);
    let big_lines = styled_lines_uniform(&rich_text_lines("Size"), "Helvetica", 15.0);

    let base_size_pdf = dir.path().join("base_size.pdf");
    write_fixture_pdf(
        &base_size_pdf,
        &[FixturePage::StyledText {
            lines: base_size_lines,
        }],
    );
    write_fixture_pdf(
        &slight_size_pdf,
        &[FixturePage::StyledText {
            lines: slight_lines,
        }],
    );
    write_fixture_pdf(
        &big_size_pdf,
        &[FixturePage::StyledText { lines: big_lines }],
    );

    let out_tol_ok = dir.path().join("out_tol_ok");
    let tol_ok = Command::new(bin_path())
        .args([
            base_size_pdf.to_str().unwrap(),
            slight_size_pdf.to_str().unwrap(),
            "--out-dir",
            out_tol_ok.to_str().unwrap(),
            "--max-diff-ratio",
            "0.0",
        ])
        .output()
        .unwrap();
    assert_eq!(tol_ok.status.code(), Some(0));

    let out_tol_strict = dir.path().join("out_tol_strict");
    let tol_strict = Command::new(bin_path())
        .args([
            base_size_pdf.to_str().unwrap(),
            slight_size_pdf.to_str().unwrap(),
            "--out-dir",
            out_tol_strict.to_str().unwrap(),
            "--font-size-tolerance",
            "0.1",
            "--max-diff-ratio",
            "0.0",
        ])
        .output()
        .unwrap();
    assert_eq!(tol_strict.status.code(), Some(1));

    let out_big = dir.path().join("out_big");
    let big_run = Command::new(bin_path())
        .args([
            base_size_pdf.to_str().unwrap(),
            big_size_pdf.to_str().unwrap(),
            "--out-dir",
            out_big.to_str().unwrap(),
            "--max-diff-ratio",
            "0.0",
        ])
        .output()
        .unwrap();
    assert_eq!(big_run.status.code(), Some(1));
}

#[test]
fn test_subset_font_prefix_normalized_no_false_positive() {
    let dir = tempdir().unwrap();
    let base_pdf = dir.path().join("base_subset.pdf");
    let gen_pdf = dir.path().join("gen_subset.pdf");
    let out_dir = dir.path().join("out");

    let lines = rich_text_lines("Subset");
    write_fixture_pdf(
        &base_pdf,
        &[FixturePage::StyledText {
            lines: styled_lines_uniform(&lines, "ABCDEF+Helvetica", 12.0),
        }],
    );
    write_fixture_pdf(
        &gen_pdf,
        &[FixturePage::StyledText {
            lines: styled_lines_uniform(&lines, "XYZQRS+Helvetica", 12.0),
        }],
    );

    let output = Command::new(bin_path())
        .args([
            base_pdf.to_str().unwrap(),
            gen_pdf.to_str().unwrap(),
            "--out-dir",
            out_dir.to_str().unwrap(),
            "--max-diff-ratio",
            "0.0",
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
    assert_eq!(report.pages[0].diff_ratio, 0.0);
    assert_eq!(
        report.pages[0]
            .text_diff
            .as_ref()
            .unwrap()
            .font_changed_words,
        0
    );
}

#[test]
fn test_font_diff_with_exclude_rules_and_generate_rules() {
    let dir = tempdir().unwrap();
    let base_pdf = dir.path().join("base.pdf");
    let gen_pdf = dir.path().join("gen.pdf");
    let out_gen = dir.path().join("out_gen");
    let out_rule = dir.path().join("out_rule");
    let rules_yaml = dir.path().join("font_rules.yaml");

    let base_lines = rich_text_lines("Doc");
    let mut gen_styled = styled_lines_uniform(&base_lines, "Helvetica", 12.0);
    gen_styled[0][0].base_font = "Courier-Bold".to_string();

    write_fixture_pdf(
        &base_pdf,
        &[FixturePage::StyledText {
            lines: styled_lines_uniform(&base_lines, "Helvetica", 12.0),
        }],
    );
    write_fixture_pdf(&gen_pdf, &[FixturePage::StyledText { lines: gen_styled }]);

    let gen_run = Command::new(bin_path())
        .args([
            base_pdf.to_str().unwrap(),
            gen_pdf.to_str().unwrap(),
            "--out-dir",
            out_gen.to_str().unwrap(),
            "--generate-rules",
            rules_yaml.to_str().unwrap(),
            "--max-diff-ratio",
            "0.0",
        ])
        .output()
        .unwrap();
    assert_eq!(gen_run.status.code(), Some(1));
    assert!(rules_yaml.is_file());

    let rule_run = Command::new(bin_path())
        .args([
            base_pdf.to_str().unwrap(),
            gen_pdf.to_str().unwrap(),
            "--out-dir",
            out_rule.to_str().unwrap(),
            "--rules",
            rules_yaml.to_str().unwrap(),
            "--max-diff-ratio",
            "0.0",
        ])
        .output()
        .unwrap();
    assert_eq!(
        rule_run.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&rule_run.stderr)
    );
    let report: ComparisonReport =
        serde_json::from_str(&fs::read_to_string(out_rule.join("report.json")).unwrap()).unwrap();
    assert!(report.passed);
    assert_eq!(report.result, ComparisonResult::Rule);
    assert!(report.pages[0].excluded_diff_detected);
}

#[test]
fn test_invalid_font_size_tolerance_exits_2() {
    let dir = tempdir().unwrap();
    let pdf = dir.path().join("doc.pdf");
    write_fixture_pdf(
        &pdf,
        &[FixturePage::Text {
            lines: rich_text_lines("Check"),
        }],
    );

    let output = Command::new(bin_path())
        .args([
            pdf.to_str().unwrap(),
            pdf.to_str().unwrap(),
            "--out-dir",
            dir.path().join("out").to_str().unwrap(),
            "--font-size-tolerance",
            "-0.5",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
}

#[test]
fn test_font_diff_determinism_across_job_counts() {
    let dir = tempdir().unwrap();
    let base_pdf = dir.path().join("base.pdf");
    let gen_pdf = dir.path().join("gen.pdf");
    let out_j1 = dir.path().join("out_j1");
    let out_j4 = dir.path().join("out_j4");

    let lines = rich_text_lines("Determinism");
    write_fixture_pdf(
        &base_pdf,
        &[FixturePage::StyledText {
            lines: styled_lines_uniform(&lines, "Helvetica", 12.0),
        }],
    );
    write_fixture_pdf(
        &gen_pdf,
        &[FixturePage::StyledText {
            lines: styled_lines_uniform(&lines, "Times-Bold", 12.0),
        }],
    );

    for (out, jobs) in [(&out_j1, "1"), (&out_j4, "4")] {
        let res = Command::new(bin_path())
            .args([
                base_pdf.to_str().unwrap(),
                gen_pdf.to_str().unwrap(),
                "--out-dir",
                out.to_str().unwrap(),
                "--html-report",
                "--jobs",
                jobs,
            ])
            .output()
            .unwrap();
        assert_eq!(res.status.code(), Some(1));
    }

    assert_eq!(
        fs::read(out_j1.join("report.json")).unwrap(),
        fs::read(out_j4.join("report.json")).unwrap()
    );
    assert_eq!(
        fs::read(out_j1.join("report.html")).unwrap(),
        fs::read(out_j4.join("report.html")).unwrap()
    );
    assert_eq!(
        fs::read(out_j1.join("diffs/page_0001_text_diff.png")).unwrap(),
        fs::read(out_j4.join("diffs/page_0001_text_diff.png")).unwrap()
    );
}
