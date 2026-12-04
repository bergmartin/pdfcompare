use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, ValueEnum};

use pdf_diff_ci::pdf_backend::BackendKind;
use pdf_diff_ci::report::{format_ci_summary, DiffMode};
use pdf_diff_ci::text_diff::{FontDiffConfig, RoutingConfig};
use pdf_diff_ci::{run, Config};

#[derive(Debug, Clone, Copy, ValueEnum)]
enum CliMode {
    Auto,
    Text,
    Pixel,
}

impl From<CliMode> for DiffMode {
    fn from(value: CliMode) -> Self {
        match value {
            CliMode::Auto => DiffMode::Auto,
            CliMode::Text => DiffMode::Text,
            CliMode::Pixel => DiffMode::Pixel,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum CliBackend {
    #[value(name = "pdf-oxide")]
    PdfOxide,
    #[value(name = "pdfium")]
    Pdfium,
}

impl From<CliBackend> for BackendKind {
    fn from(value: CliBackend) -> Self {
        match value {
            CliBackend::PdfOxide => BackendKind::PdfOxide,
            CliBackend::Pdfium => BackendKind::Pdfium,
        }
    }
}

fn default_jobs() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get().clamp(1, 8))
        .unwrap_or(4)
}

#[derive(Debug, Parser)]
#[command(
    name = "pdf-diff-ci",
    version,
    about = "Fast, deterministic, CI/CD-ready dual-mode PDF comparison CLI (permissive MIT/Apache-2.0 stack)"
)]
struct Cli {
    /// Path to baseline sample PDF
    baseline: PathBuf,

    /// Path to newly generated PDF
    generated: PathBuf,

    /// Output directory for report.json and visual diff PNGs
    #[arg(long, default_value = "pdf-diff-out")]
    out_dir: PathBuf,

    /// Per-page comparison mode
    #[arg(long, value_enum, default_value_t = CliMode::Auto)]
    mode: CliMode,

    /// Maximum allowed per-page diff ratio in [0.0, 1.0] before failing with exit code 1
    #[arg(long, default_value_t = 0.001)]
    max_diff_ratio: f64,

    /// Rasterization DPI for pixel diffing and visual diff PNG rendering (36..=600)
    #[arg(long, default_value_t = 150)]
    dpi: u32,

    /// Bounded worker thread count for parallel page processing
    #[arg(long, default_value_t = default_jobs())]
    jobs: usize,

    /// Per-channel pixel intensity diff threshold (0..=255)
    #[arg(long, default_value_t = 24)]
    pixel_threshold: u8,

    /// Minimum word count to route a page to word-by-word text diff mode
    #[arg(long, default_value_t = 15)]
    min_words: usize,

    /// Minimum text bounding-box page coverage [0.0, 1.0] for text diff mode
    #[arg(long, default_value_t = 0.05)]
    min_text_coverage: f64,

    /// Maximum tolerated OCR/garble noise ratio [0.0, 1.0] before falling back to pixel mode
    #[arg(long, default_value_t = 0.20)]
    max_noise_ratio: f64,

    /// Ignore font differences (name, size, bold, italic) when comparing pages in text diff mode
    #[arg(long, default_value_t = false)]
    ignore_fonts: bool,

    /// Maximum allowed font-size difference in PDF points before flagging a font diff
    #[arg(long, default_value_t = 0.25)]
    font_size_tolerance: f64,

    /// PDF parsing & rasterization backend
    #[arg(long, value_enum, default_value_t = CliBackend::PdfOxide)]
    backend: CliBackend,

    /// Explicit path to native PDFium shared library or directory containing it (used with --backend pdfium)
    #[arg(long)]
    pdfium_lib: Option<PathBuf>,

    /// Also generate a standalone HTML report table at <out-dir>/report.html
    #[arg(long, default_value_t = false)]
    html_report: bool,

    /// Path to a JSON or YAML rules file defining zones to exclude from comparison
    #[arg(long)]
    rules: Option<PathBuf>,

    /// Generate a starter JSON or YAML exclusion rules file from detected diffs (.json or .yaml/.yml)
    #[arg(long)]
    generate_rules: Option<PathBuf>,

    /// Padding in PDF points added around auto-generated exclusion zones (used with --generate-rules)
    #[arg(long, default_value_t = 4.0)]
    rules_padding: f64,
}

fn main() -> ExitCode {
    let cli = match Cli::try_parse() {
        Ok(c) => c,
        Err(e) => {
            // Preserve `--help` / `--version` clean exit 0, map parse errors to exit code 2.
            use clap::error::ErrorKind;
            match e.kind() {
                ErrorKind::DisplayHelp | ErrorKind::DisplayVersion => {
                    let _ = e.print();
                    return ExitCode::from(0);
                }
                _ => {
                    eprintln!("{e}");
                    return ExitCode::from(2);
                }
            }
        }
    };

    let config = Config {
        baseline: cli.baseline,
        generated: cli.generated,
        out_dir: cli.out_dir,
        mode: cli.mode.into(),
        max_diff_ratio: cli.max_diff_ratio,
        dpi: cli.dpi,
        jobs: cli.jobs,
        pixel_threshold: cli.pixel_threshold,
        routing: RoutingConfig {
            min_words: cli.min_words,
            min_text_coverage: cli.min_text_coverage,
            max_noise_ratio: cli.max_noise_ratio,
        },
        font_diff: FontDiffConfig {
            enabled: !cli.ignore_fonts,
            size_tolerance_pt: cli.font_size_tolerance,
        },
        backend: cli.backend.into(),
        pdfium_lib: cli.pdfium_lib,
        html_report: cli.html_report,
        rules_path: cli.rules,
        generate_rules: cli.generate_rules,
        rules_padding: cli.rules_padding,
    };

    match run(&config) {
        Ok(report) => {
            print!("{}", format_ci_summary(&report));
            println!(
                "Report written to: {}",
                config.out_dir.join("report.json").display()
            );
            if config.html_report {
                println!(
                    "HTML report written to: {}",
                    config.out_dir.join("report.html").display()
                );
            }
            if let Some(rules_out) = &config.generate_rules {
                println!("Rules file written to: {}", rules_out.display());
            }
            if report.passed {
                ExitCode::from(0)
            } else {
                ExitCode::from(1)
            }
        }
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::from(2)
        }
    }
}
