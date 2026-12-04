use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use image::{Rgba, RgbaImage};
use pdf_oxide::rendering::{PageRenderer, RenderOptions};
use pdf_oxide::PdfDocument;
use pdfium_render::prelude::*;
use thiserror::Error;

use crate::report::{normalize_font_name, BoundingBox, FontStyle};

/// Structured errors that map deterministically to CLI exit code `2`.
#[derive(Debug, Error)]
pub enum AppError {
    #[error("Invalid arguments: {0}")]
    InvalidArgs(String),

    #[error("I/O error on '{path}': {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("Invalid or unreadable PDF '{path}': {message}")]
    InvalidPdf { path: PathBuf, message: String },

    #[error("Failed to load native PDFium library: {message}")]
    PdfiumLoadError { message: String },

    #[error("Rendering error on page {page}: {message}")]
    RenderError { page: usize, message: String },

    #[error("Failed to initialize worker thread pool: {0}")]
    ThreadPoolError(String),

    #[error("Report serialization error: {0}")]
    SerializationError(String),

    #[error("Invalid rules file '{path}': {message}")]
    InvalidRules { path: PathBuf, message: String },
}

/// PDF backend selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackendKind {
    PdfOxide,
    Pdfium,
}

impl BackendKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            BackendKind::PdfOxide => "pdf-oxide",
            BackendKind::Pdfium => "pdfium",
        }
    }
}

/// Extracted word token with top-left PDF point coordinates (`1/72` inch) and optional font style.
#[derive(Debug, Clone)]
pub struct PageWord {
    pub text: String,
    pub page_index: usize,
    pub bbox: BoundingBox,
    pub font: Option<FontStyle>,
}

/// Extracted text tokens and character-level noise stats for a single page.
#[derive(Debug, Clone)]
pub struct PageTextData {
    pub page_index: usize,
    pub width_pt: f32,
    pub height_pt: f32,
    pub words: Vec<PageWord>,
    pub raw_char_count: usize,
    pub garbled_char_count: usize,
}

/// Handle to either the baseline or generated document within the active engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DocSide {
    Baseline,
    Generated,
}

/// Unified, thread-safe PDF backend abstraction supporting pure-Rust `pdf_oxide`
/// (default, zero external native binaries, true multi-core parallelism) and
/// optional dynamically-bound native `pdfium-render` (`--backend pdfium`).
pub struct PdfEngine {
    inner: PdfEngineInner,
    baseline_pages: usize,
    generated_pages: usize,
}

enum PdfEngineInner {
    PdfOxide {
        baseline_bytes: Arc<Vec<u8>>,
        generated_bytes: Arc<Vec<u8>>,
        baseline_path: PathBuf,
        generated_path: PathBuf,
    },
    Pdfium {
        pdfium: Arc<Pdfium>,
        baseline_path: PathBuf,
        generated_path: PathBuf,
    },
}

/// Check if a Unicode character is indicative of OCR garble / broken ToUnicode mapping.
pub fn is_garbled_char(c: char) -> bool {
    let code = c as u32;
    c == '\u{FFFD}'
        || (c.is_control() && !c.is_whitespace())
        || (0xE000..=0xF8FF).contains(&code)
        || (0xF0000..=0xFFFFD).contains(&code)
        || (0x100000..=0x10FFFD).contains(&code)
}

impl PdfEngine {
    /// Open and validate both PDF documents using the selected backend.
    pub fn open(
        backend: BackendKind,
        pdfium_lib: Option<&Path>,
        baseline_path: &Path,
        generated_path: &Path,
    ) -> Result<Self, AppError> {
        ensure_file_readable(baseline_path)?;
        ensure_file_readable(generated_path)?;

        match backend {
            BackendKind::PdfOxide => Self::open_pdf_oxide(baseline_path, generated_path),
            BackendKind::Pdfium => Self::open_pdfium(pdfium_lib, baseline_path, generated_path),
        }
    }

    fn open_pdf_oxide(baseline_path: &Path, generated_path: &Path) -> Result<Self, AppError> {
        let baseline_bytes = fs::read(baseline_path).map_err(|source| AppError::Io {
            path: baseline_path.to_path_buf(),
            source,
        })?;
        let generated_bytes = fs::read(generated_path).map_err(|source| AppError::Io {
            path: generated_path.to_path_buf(),
            source,
        })?;

        let base_doc =
            PdfDocument::from_bytes(baseline_bytes.clone()).map_err(|e| AppError::InvalidPdf {
                path: baseline_path.to_path_buf(),
                message: e.to_string(),
            })?;
        let baseline_pages = base_doc.page_count().map_err(|e| AppError::InvalidPdf {
            path: baseline_path.to_path_buf(),
            message: e.to_string(),
        })?;
        if baseline_pages == 0 {
            return Err(AppError::InvalidPdf {
                path: baseline_path.to_path_buf(),
                message: "PDF contains 0 pages".to_string(),
            });
        }

        let gen_doc =
            PdfDocument::from_bytes(generated_bytes.clone()).map_err(|e| AppError::InvalidPdf {
                path: generated_path.to_path_buf(),
                message: e.to_string(),
            })?;
        let generated_pages = gen_doc.page_count().map_err(|e| AppError::InvalidPdf {
            path: generated_path.to_path_buf(),
            message: e.to_string(),
        })?;
        if generated_pages == 0 {
            return Err(AppError::InvalidPdf {
                path: generated_path.to_path_buf(),
                message: "PDF contains 0 pages".to_string(),
            });
        }

        Ok(Self {
            inner: PdfEngineInner::PdfOxide {
                baseline_bytes: Arc::new(baseline_bytes),
                generated_bytes: Arc::new(generated_bytes),
                baseline_path: baseline_path.to_path_buf(),
                generated_path: generated_path.to_path_buf(),
            },
            baseline_pages,
            generated_pages,
        })
    }

    fn open_pdfium(
        pdfium_lib: Option<&Path>,
        baseline_path: &Path,
        generated_path: &Path,
    ) -> Result<Self, AppError> {
        let bindings = bind_pdfium_library(pdfium_lib)?;
        let pdfium = Arc::new(Pdfium::new(bindings));

        let base_doc = pdfium
            .load_pdf_from_file(baseline_path, None)
            .map_err(|e| AppError::InvalidPdf {
                path: baseline_path.to_path_buf(),
                message: e.to_string(),
            })?;
        let baseline_pages = base_doc.pages().len() as usize;
        if baseline_pages == 0 {
            return Err(AppError::InvalidPdf {
                path: baseline_path.to_path_buf(),
                message: "PDF contains 0 pages".to_string(),
            });
        }
        drop(base_doc);

        let gen_doc = pdfium
            .load_pdf_from_file(generated_path, None)
            .map_err(|e| AppError::InvalidPdf {
                path: generated_path.to_path_buf(),
                message: e.to_string(),
            })?;
        let generated_pages = gen_doc.pages().len() as usize;
        if generated_pages == 0 {
            return Err(AppError::InvalidPdf {
                path: generated_path.to_path_buf(),
                message: "PDF contains 0 pages".to_string(),
            });
        }
        drop(gen_doc);

        Ok(Self {
            inner: PdfEngineInner::Pdfium {
                pdfium,
                baseline_path: baseline_path.to_path_buf(),
                generated_path: generated_path.to_path_buf(),
            },
            baseline_pages,
            generated_pages,
        })
    }

    pub fn backend_kind(&self) -> BackendKind {
        match &self.inner {
            PdfEngineInner::PdfOxide { .. } => BackendKind::PdfOxide,
            PdfEngineInner::Pdfium { .. } => BackendKind::Pdfium,
        }
    }

    pub fn page_count(&self, side: DocSide) -> usize {
        match side {
            DocSide::Baseline => self.baseline_pages,
            DocSide::Generated => self.generated_pages,
        }
    }

    /// Create a worker-local session so each Rayon thread owns its own lightweight
    /// `PdfDocument` handles (zero lock contention in `pdf_oxide` mode).
    pub fn open_worker_session(&self) -> Result<WorkerSession, AppError> {
        match &self.inner {
            PdfEngineInner::PdfOxide {
                baseline_bytes,
                generated_bytes,
                baseline_path,
                generated_path,
            } => {
                let baseline =
                    PdfDocument::from_bytes((**baseline_bytes).clone()).map_err(|e| {
                        AppError::InvalidPdf {
                            path: baseline_path.clone(),
                            message: e.to_string(),
                        }
                    })?;
                let generated =
                    PdfDocument::from_bytes((**generated_bytes).clone()).map_err(|e| {
                        AppError::InvalidPdf {
                            path: generated_path.clone(),
                            message: e.to_string(),
                        }
                    })?;
                Ok(WorkerSession::PdfOxide {
                    baseline: Box::new(baseline),
                    generated: Box::new(generated),
                    baseline_path: baseline_path.clone(),
                    generated_path: generated_path.clone(),
                })
            }
            PdfEngineInner::Pdfium {
                pdfium,
                baseline_path,
                generated_path,
            } => Ok(WorkerSession::Pdfium {
                pdfium: Arc::clone(pdfium),
                baseline_path: baseline_path.clone(),
                generated_path: generated_path.clone(),
            }),
        }
    }
}

/// Per-worker document access handle; never shared across threads simultaneously.
pub enum WorkerSession {
    PdfOxide {
        baseline: Box<PdfDocument>,
        generated: Box<PdfDocument>,
        baseline_path: PathBuf,
        generated_path: PathBuf,
    },
    Pdfium {
        pdfium: Arc<Pdfium>,
        baseline_path: PathBuf,
        generated_path: PathBuf,
    },
}

impl WorkerSession {
    /// Extract words and bounding boxes normalized to top-left origin in PDF points.
    pub fn extract_page_text(
        &self,
        side: DocSide,
        page_index: usize,
    ) -> Result<PageTextData, AppError> {
        match self {
            WorkerSession::PdfOxide {
                baseline,
                generated,
                baseline_path,
                generated_path,
            } => {
                let (doc, path) = match side {
                    DocSide::Baseline => (baseline, baseline_path),
                    DocSide::Generated => (generated, generated_path),
                };
                extract_text_pdf_oxide(doc, path, page_index)
            }
            WorkerSession::Pdfium {
                pdfium,
                baseline_path,
                generated_path,
            } => {
                let path = match side {
                    DocSide::Baseline => baseline_path,
                    DocSide::Generated => generated_path,
                };
                extract_text_pdfium(pdfium, path, page_index)
            }
        }
    }

    /// Rasterize a single page to an opaque RGBA8 image at the requested DPI.
    pub fn render_page(
        &self,
        side: DocSide,
        page_index: usize,
        dpi: u32,
    ) -> Result<RgbaImage, AppError> {
        match self {
            WorkerSession::PdfOxide {
                baseline,
                generated,
                ..
            } => {
                let doc = match side {
                    DocSide::Baseline => baseline,
                    DocSide::Generated => generated,
                };
                render_page_pdf_oxide(doc, page_index, dpi)
            }
            WorkerSession::Pdfium {
                pdfium,
                baseline_path,
                generated_path,
            } => {
                let path = match side {
                    DocSide::Baseline => baseline_path,
                    DocSide::Generated => generated_path,
                };
                render_page_pdfium(pdfium, path, page_index, dpi)
            }
        }
    }
}

fn ensure_file_readable(path: &Path) -> Result<(), AppError> {
    let meta = fs::metadata(path).map_err(|source| AppError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    if !meta.is_file() {
        return Err(AppError::InvalidArgs(format!(
            "Path '{}' is not a regular file",
            path.display()
        )));
    }
    Ok(())
}

fn expected_pdfium_lib_name() -> &'static str {
    match std::env::consts::OS {
        "windows" => "pdfium.dll",
        "macos" => "libpdfium.dylib",
        _ => "libpdfium.so",
    }
}

fn bind_pdfium_library(
    explicit_path: Option<&Path>,
) -> Result<Box<dyn PdfiumLibraryBindings>, AppError> {
    let os = std::env::consts::OS;
    let arch = std::env::consts::ARCH;
    let expected = expected_pdfium_lib_name();

    // 1. Explicit --pdfium-lib path (file or directory)
    if let Some(path) = explicit_path {
        let candidate = if path.is_dir() {
            Pdfium::pdfium_platform_library_name_at_path(path)
        } else {
            path.to_path_buf()
        };
        return Pdfium::bind_to_library(&candidate).map_err(|e| AppError::PdfiumLoadError {
            message: format!(
                "Could not load PDFium library from '{}' for {os}/{arch} (expected '{expected}'): {e}. \
                 Ensure the library exists and matches your host OS and CPU architecture.",
                candidate.display()
            ),
        });
    }

    // 2. PDFIUM_LIB_PATH environment variable
    if let Ok(env_path) = std::env::var("PDFIUM_LIB_PATH") {
        if !env_path.trim().is_empty() {
            let path = PathBuf::from(&env_path);
            let candidate = if path.is_dir() {
                Pdfium::pdfium_platform_library_name_at_path(&path)
            } else {
                path
            };
            return Pdfium::bind_to_library(&candidate).map_err(|e| AppError::PdfiumLoadError {
                message: format!(
                    "Could not load PDFium library from PDFIUM_LIB_PATH='{}' for {os}/{arch} (expected '{expected}'): {e}.",
                    candidate.display()
                ),
            });
        }
    }

    // 3. Executable directory or current directory, then system library path
    let mut tried = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let local = Pdfium::pdfium_platform_library_name_at_path(dir);
            tried.push(local.display().to_string());
            if let Ok(b) = Pdfium::bind_to_library(&local) {
                return Ok(b);
            }
        }
    }
    let cwd_lib = Pdfium::pdfium_platform_library_name_at_path("./");
    tried.push(cwd_lib.display().to_string());
    if let Ok(b) = Pdfium::bind_to_library(&cwd_lib) {
        return Ok(b);
    }

    Pdfium::bind_to_system_library().map_err(|e| AppError::PdfiumLoadError {
        message: format!(
            "Could not locate or load '{expected}' for {os}/{arch} (checked {:?} and system library paths): {e}. \
             Pass --pdfium-lib <path> or set PDFIUM_LIB_PATH, or use the default --backend pdf-oxide.",
            tried
        ),
    })
}

fn font_from_pdf_oxide_word(w: &pdf_oxide::layout::Word) -> Option<FontStyle> {
    if w.dominant_font.trim().is_empty() && w.avg_font_size <= 0.0 {
        return None;
    }
    Some(FontStyle::new(
        &w.dominant_font,
        w.avg_font_size,
        w.is_bold,
        w.is_italic,
    ))
}

fn font_from_pdf_oxide_chars(chars: &[&pdf_oxide::layout::TextChar]) -> Option<FontStyle> {
    if chars.is_empty() {
        return None;
    }
    let mut font_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut size_sum = 0.0f64;
    let mut is_bold = false;
    let mut is_italic = false;
    for c in chars {
        let norm = normalize_font_name(&c.font_name);
        *font_counts.entry(norm).or_insert(0) += 1;
        size_sum += f64::from(c.font_size.max(0.0));
        is_bold |= c.font_weight.is_bold();
        is_italic |= c.is_italic;
    }
    let dominant = font_counts
        .iter()
        .max_by(|(a_font, a_cnt), (b_font, b_cnt)| {
            a_cnt.cmp(b_cnt).then_with(|| b_font.cmp(a_font))
        })
        .map(|(font, _)| font.clone())
        .unwrap_or_default();
    let avg_size = (size_sum / (chars.len() as f64)) as f32;
    if dominant.is_empty() && avg_size <= 0.0 {
        None
    } else {
        Some(FontStyle::new(dominant, avg_size, is_bold, is_italic))
    }
}

fn extract_text_pdf_oxide(
    doc: &PdfDocument,
    path: &Path,
    page_index: usize,
) -> Result<PageTextData, AppError> {
    let (llx, lly, urx, ury) = doc
        .get_page_visible_box(page_index)
        .or_else(|_| doc.get_page_media_box(page_index))
        .unwrap_or((0.0, 0.0, 612.0, 792.0));
    let width_pt = (urx - llx).abs().max(1.0);
    let height_pt = (ury - lly).abs().max(1.0);

    let raw_words = doc
        .extract_words(page_index)
        .map_err(|e| AppError::InvalidPdf {
            path: path.to_path_buf(),
            message: format!("Failed to extract words on page {page_index}: {e}"),
        })?;

    let mut words = Vec::with_capacity(raw_words.len());
    let mut raw_char_count = 0usize;
    let mut garbled_char_count = 0usize;

    for w in raw_words {
        // pdf_oxide returns Rect { x, y, width, height } in PDF bottom-left user space.
        // Convert to normalized top-left origin in PDF points relative to page visible box.
        let r = w.bbox.normalize();
        let x0 = (r.x - llx).clamp(0.0, width_pt);
        let x1 = (r.x + r.width - llx).clamp(x0, width_pt);
        let y0 = (ury - (r.y + r.height)).clamp(0.0, height_pt);
        let y1 = (ury - r.y).clamp(y0, height_pt);

        // Split on Unicode whitespace if a span/word block contains multiple tokens.
        let trimmed = w.text.trim();
        if trimmed.is_empty() {
            continue;
        }
        for c in trimmed.chars() {
            if !c.is_whitespace() {
                raw_char_count += 1;
                if is_garbled_char(c) {
                    garbled_char_count += 1;
                }
            }
        }

        let parts: Vec<&str> = trimmed.split_whitespace().collect();
        if parts.len() <= 1 {
            let font = font_from_pdf_oxide_word(&w);
            words.push(PageWord {
                text: trimmed.to_string(),
                page_index,
                bbox: BoundingBox::new(x0, y0, x1, y1),
                font,
            });
        } else {
            let total_chars: usize = parts
                .iter()
                .map(|p| p.chars().count())
                .sum::<usize>()
                .max(1);
            let box_w = (x1 - x0).max(0.0);
            let non_ws_chars: Vec<&pdf_oxide::layout::TextChar> =
                w.chars.iter().filter(|c| !c.char.is_whitespace()).collect();
            let fallback_font = font_from_pdf_oxide_word(&w);
            let mut cursor_chars = 0usize;
            for part in parts {
                let plen = part.chars().count().max(1);
                let px0 = x0 + box_w * (cursor_chars as f32 / total_chars as f32);
                let char_start = cursor_chars;
                cursor_chars += plen;
                let px1 = x0 + box_w * (cursor_chars as f32 / total_chars as f32);
                let font = if char_start < non_ws_chars.len() && cursor_chars <= non_ws_chars.len()
                {
                    font_from_pdf_oxide_chars(&non_ws_chars[char_start..cursor_chars])
                        .or_else(|| fallback_font.clone())
                } else {
                    fallback_font.clone()
                };
                words.push(PageWord {
                    text: part.to_string(),
                    page_index,
                    bbox: BoundingBox::new(px0, y0, px1, y1),
                    font,
                });
            }
        }
    }

    Ok(PageTextData {
        page_index,
        width_pt,
        height_pt,
        words,
        raw_char_count,
        garbled_char_count,
    })
}

fn render_page_pdf_oxide(
    doc: &PdfDocument,
    page_index: usize,
    dpi: u32,
) -> Result<RgbaImage, AppError> {
    let options = RenderOptions::with_dpi(dpi).as_raw();
    let mut renderer = PageRenderer::new(options);
    let rendered = renderer
        .render_page(doc, page_index)
        .map_err(|e| AppError::RenderError {
            page: page_index,
            message: e.to_string(),
        })?;

    if rendered.width == 0 || rendered.height == 0 {
        return Err(AppError::RenderError {
            page: page_index,
            message: "Renderer produced a zero-sized image".to_string(),
        });
    }

    let expected_len = (rendered.width as usize) * (rendered.height as usize) * 4;
    if rendered.data.len() != expected_len {
        return Err(AppError::RenderError {
            page: page_index,
            message: format!(
                "Unexpected raw RGBA byte length: got {}, expected {}",
                rendered.data.len(),
                expected_len
            ),
        });
    }

    // RawRgba8 from tiny-skia is premultiplied RGBA; composite deterministically over opaque white.
    let mut rgba = Vec::with_capacity(expected_len);
    for px in rendered.data.as_chunks::<4>().0 {
        let a = px[3];
        if a == 255 {
            rgba.extend_from_slice(&[px[0], px[1], px[2], 255]);
        } else if a == 0 {
            rgba.extend_from_slice(&[255, 255, 255, 255]);
        } else {
            let inv_a = 255u16 - u16::from(a);
            let r = (u16::from(px[0]) + inv_a).min(255) as u8;
            let g = (u16::from(px[1]) + inv_a).min(255) as u8;
            let b = (u16::from(px[2]) + inv_a).min(255) as u8;
            rgba.extend_from_slice(&[r, g, b, 255]);
        }
    }

    RgbaImage::from_raw(rendered.width, rendered.height, rgba).ok_or_else(|| {
        AppError::RenderError {
            page: page_index,
            message: "Failed to construct RgbaImage from rendered buffer".to_string(),
        }
    })
}

#[derive(Default)]
struct PdfiumWordFontAcc {
    font_counts: BTreeMap<String, usize>,
    size_sum: f64,
    char_count: usize,
    is_bold: bool,
    is_italic: bool,
}

impl PdfiumWordFontAcc {
    fn record(&mut self, name: &str, size_pt: f32, bold: bool, italic: bool) {
        let norm = normalize_font_name(name);
        *self.font_counts.entry(norm).or_insert(0) += 1;
        self.size_sum += f64::from(size_pt.max(0.0));
        self.char_count += 1;
        self.is_bold |= bold;
        self.is_italic |= italic;
    }

    fn take(&mut self) -> Option<FontStyle> {
        if self.char_count == 0 {
            self.font_counts.clear();
            self.size_sum = 0.0;
            self.is_bold = false;
            self.is_italic = false;
            return None;
        }
        let dominant = self
            .font_counts
            .iter()
            .max_by(|(a_font, a_cnt), (b_font, b_cnt)| {
                a_cnt.cmp(b_cnt).then_with(|| b_font.cmp(a_font))
            })
            .map(|(font, _)| font.clone())
            .unwrap_or_default();
        let avg_size = (self.size_sum / (self.char_count as f64)) as f32;
        let is_bold = self.is_bold;
        let is_italic = self.is_italic;

        self.font_counts.clear();
        self.size_sum = 0.0;
        self.char_count = 0;
        self.is_bold = false;
        self.is_italic = false;

        if dominant.is_empty() && avg_size <= 0.0 {
            None
        } else {
            Some(FontStyle::new(dominant, avg_size, is_bold, is_italic))
        }
    }
}

fn extract_text_pdfium(
    pdfium: &Pdfium,
    path: &Path,
    page_index: usize,
) -> Result<PageTextData, AppError> {
    let doc = pdfium
        .load_pdf_from_file(path, None)
        .map_err(|e| AppError::InvalidPdf {
            path: path.to_path_buf(),
            message: e.to_string(),
        })?;
    let page = doc
        .pages()
        .get(page_index as PdfPageIndex)
        .map_err(|e| AppError::InvalidPdf {
            path: path.to_path_buf(),
            message: format!("Failed to load page {page_index}: {e}"),
        })?;

    let width_pt = page.width().value.max(1.0);
    let height_pt = page.height().value.max(1.0);

    let text = page.text().map_err(|e| AppError::InvalidPdf {
        path: path.to_path_buf(),
        message: format!("Failed to read page {page_index} text: {e}"),
    })?;

    let mut words = Vec::new();
    let mut raw_char_count = 0usize;
    let mut garbled_char_count = 0usize;

    let mut cur_word = String::new();
    let mut cur_bbox: Option<BoundingBox> = None;
    let mut cur_font = PdfiumWordFontAcc::default();
    let mut prev_right: Option<f32> = None;
    let mut prev_y_mid: Option<f32> = None;
    let mut prev_font_size: f32 = 12.0;

    let flush_word = |words: &mut Vec<PageWord>,
                      cur_word: &mut String,
                      cur_bbox: &mut Option<BoundingBox>,
                      cur_font: &mut PdfiumWordFontAcc| {
        let font = cur_font.take();
        if !cur_word.is_empty() {
            if let Some(bbox) = cur_bbox.take() {
                words.push(PageWord {
                    text: std::mem::take(cur_word),
                    page_index,
                    bbox,
                    font,
                });
            } else {
                cur_word.clear();
            }
        }
    };

    for ch in text.chars().iter() {
        let Some(c) = ch.unicode_char() else {
            flush_word(&mut words, &mut cur_word, &mut cur_bbox, &mut cur_font);
            prev_right = None;
            continue;
        };
        if c.is_whitespace() {
            flush_word(&mut words, &mut cur_word, &mut cur_bbox, &mut cur_font);
            prev_right = None;
            continue;
        }

        raw_char_count += 1;
        if is_garbled_char(c) || ch.has_unicode_map_error().unwrap_or(false) {
            garbled_char_count += 1;
        }

        let rect = ch
            .loose_bounds()
            .or_else(|_| ch.tight_bounds())
            .unwrap_or(PdfRect::ZERO);
        let x0 = rect.left().value.clamp(0.0, width_pt);
        let x1 = rect.right().value.clamp(x0, width_pt);
        let y0 = (height_pt - rect.top().value).clamp(0.0, height_pt);
        let y1 = (height_pt - rect.bottom().value).clamp(y0, height_pt);
        let bbox = BoundingBox::new(x0, y0, x1, y1);
        let raw_font_sz = ch.scaled_font_size().value.max(0.0);
        let font_sz = raw_font_sz.max(4.0);
        let y_mid = 0.5 * (y0 + y1);

        if let (Some(pr), Some(py)) = (prev_right, prev_y_mid) {
            let line_jump = (y_mid - py).abs() > prev_font_size * 0.6;
            let horiz_gap = (x0 - pr) > prev_font_size * 0.25;
            if line_jump || horiz_gap {
                flush_word(&mut words, &mut cur_word, &mut cur_bbox, &mut cur_font);
            }
        }

        let raw_font_name = ch.font_name();
        let char_bold = ch
            .font_weight()
            .map(|w| {
                matches!(
                    w,
                    PdfFontWeight::Weight600
                        | PdfFontWeight::Weight700Bold
                        | PdfFontWeight::Weight800
                        | PdfFontWeight::Weight900
                ) || matches!(w, PdfFontWeight::Custom(v) if v >= 600)
            })
            .unwrap_or(false);
        let char_italic = ch.font_is_italic();

        cur_word.push(c);
        cur_font.record(&raw_font_name, raw_font_sz, char_bold, char_italic);
        cur_bbox = Some(match cur_bbox {
            Some(existing) => existing.union(&bbox),
            None => bbox,
        });
        prev_right = Some(x1);
        prev_y_mid = Some(y_mid);
        prev_font_size = font_sz;
    }
    flush_word(&mut words, &mut cur_word, &mut cur_bbox, &mut cur_font);

    Ok(PageTextData {
        page_index,
        width_pt,
        height_pt,
        words,
        raw_char_count,
        garbled_char_count,
    })
}

fn render_page_pdfium(
    pdfium: &Pdfium,
    path: &Path,
    page_index: usize,
    dpi: u32,
) -> Result<RgbaImage, AppError> {
    let doc = pdfium
        .load_pdf_from_file(path, None)
        .map_err(|e| AppError::InvalidPdf {
            path: path.to_path_buf(),
            message: e.to_string(),
        })?;
    let page = doc
        .pages()
        .get(page_index as PdfPageIndex)
        .map_err(|e| AppError::RenderError {
            page: page_index,
            message: e.to_string(),
        })?;

    let scale = (dpi as f32) / 72.0;
    let target_w = ((page.width().value * scale).round() as i32).max(1);
    let target_h = ((page.height().value * scale).round() as i32).max(1);

    let render_config = PdfRenderConfig::new()
        .set_fixed_size(target_w, target_h)
        .clear_before_rendering(true)
        .set_clear_color(PdfColor::WHITE)
        .render_annotations(true);

    let bitmap = page
        .render_with_config(&render_config)
        .map_err(|e| AppError::RenderError {
            page: page_index,
            message: e.to_string(),
        })?;

    let mut rgba = bitmap
        .as_image()
        .map_err(|e| AppError::RenderError {
            page: page_index,
            message: e.to_string(),
        })?
        .into_rgba8();

    for px in rgba.pixels_mut() {
        *px = Rgba([px[0], px[1], px[2], 255]);
    }
    Ok(rgba)
}
