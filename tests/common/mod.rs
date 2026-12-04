use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::path::Path;

/// A styled text run used in `FixturePage::StyledText`.
#[derive(Debug, Clone)]
pub struct StyledSpan {
    pub text: String,
    pub base_font: String,
    pub font_size: f32,
}

impl StyledSpan {
    pub fn new(text: impl Into<String>, base_font: impl Into<String>, font_size: f32) -> Self {
        Self {
            text: text.into(),
            base_font: base_font.into(),
            font_size,
        }
    }
}

/// A single page specification for generating deterministic PDF 1.4 test fixtures.
pub enum FixturePage {
    /// Text page rendered with standard Type1 Helvetica at explicit lines.
    Text { lines: Vec<String> },
    /// Text page rendered with explicit per-span Type1 fonts and font sizes.
    StyledText { lines: Vec<Vec<StyledSpan>> },
    /// Image-only page with an embedded raw RGB XObject (zero text operators).
    RgbImage {
        width: u32,
        height: u32,
        rgb: Vec<u8>,
    },
}

fn escape_pdf_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '(' => out.push_str("\\("),
            ')' => out.push_str("\\)"),
            _ => out.push(ch),
        }
    }
    out
}

/// Write a deterministic multi-page PDF 1.4 file (Letter 612x792 pt) using pure Rust.
pub fn write_fixture_pdf(path: &Path, pages: &[FixturePage]) {
    let bytes = build_fixture_pdf_bytes(pages);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, bytes).unwrap();
}

pub fn build_fixture_pdf_bytes(pages: &[FixturePage]) -> Vec<u8> {
    // Object layout:
    // 1: Catalog
    // 2: Pages
    // 3..: Deterministic sorted Type1 font objects
    // Remaining objects: pages, content streams, and image XObjects.
    let mut objects: Vec<(usize, Vec<u8>)> = Vec::new();
    let catalog_id = 1usize;
    let pages_id = 2usize;

    let mut font_names: BTreeSet<String> = BTreeSet::new();
    for page in pages {
        match page {
            FixturePage::Text { .. } => {
                font_names.insert("Helvetica".to_string());
            }
            FixturePage::StyledText { lines } => {
                for line in lines {
                    for span in line {
                        font_names.insert(span.base_font.clone());
                    }
                }
            }
            FixturePage::RgbImage { .. } => {}
        }
    }
    if font_names.is_empty() {
        font_names.insert("Helvetica".to_string());
    }

    let mut next_id = 3usize;
    let mut font_map: BTreeMap<String, (String, usize)> = BTreeMap::new();
    for (idx, name) in font_names.into_iter().enumerate() {
        let res_name = format!("F{}", idx + 1);
        let obj_id = next_id;
        next_id += 1;
        let font_obj = format!("<< /Type /Font /Subtype /Type1 /BaseFont /{name} >>").into_bytes();
        objects.push((obj_id, font_obj));
        font_map.insert(name, (res_name, obj_id));
    }

    let mut page_ids = Vec::with_capacity(pages.len());

    for page in pages {
        let page_id = next_id;
        next_id += 1;
        let content_id = next_id;
        next_id += 1;
        page_ids.push(page_id);

        match page {
            FixturePage::Text { lines } => {
                let (res_name, font_id) = &font_map["Helvetica"];
                let mut stream = String::new();
                let _ = writeln!(stream, "BT\n/{res_name} 12 Tf\n72 720 Td\n16 TL");
                for (idx, line) in lines.iter().enumerate() {
                    if idx > 0 {
                        stream.push_str("T*\n");
                    }
                    let _ = writeln!(stream, "({}) Tj", escape_pdf_string(line));
                }
                stream.push_str("ET\n");

                let content_bytes = stream.into_bytes();
                let mut content_obj =
                    format!("<< /Length {} >>\nstream\n", content_bytes.len()).into_bytes();
                content_obj.extend_from_slice(&content_bytes);
                content_obj.extend_from_slice(b"\nendstream");

                let page_obj = format!(
                    "<< /Type /Page /Parent {pages_id} 0 R /MediaBox [0 0 612 792] \
                     /Resources << /Font << /{res_name} {font_id} 0 R >> >> /Contents {content_id} 0 R >>"
                )
                .into_bytes();

                objects.push((page_id, page_obj));
                objects.push((content_id, content_obj));
            }
            FixturePage::StyledText { lines } => {
                let mut page_fonts: BTreeSet<&str> = BTreeSet::new();
                let mut stream = String::from("BT\n72 720 Td\n16 TL\n");
                for (idx, line) in lines.iter().enumerate() {
                    if idx > 0 {
                        stream.push_str("T*\n");
                    }
                    for span in line {
                        page_fonts.insert(span.base_font.as_str());
                        let (res_name, _) = &font_map[&span.base_font];
                        let _ = writeln!(
                            stream,
                            "/{res_name} {} Tf ({}) Tj",
                            span.font_size,
                            escape_pdf_string(&span.text)
                        );
                    }
                }
                stream.push_str("ET\n");

                let font_dict_entries: String = page_fonts
                    .iter()
                    .map(|name| {
                        let (res_name, obj_id) = &font_map[*name];
                        format!("/{res_name} {obj_id} 0 R")
                    })
                    .collect::<Vec<_>>()
                    .join(" ");

                let content_bytes = stream.into_bytes();
                let mut content_obj =
                    format!("<< /Length {} >>\nstream\n", content_bytes.len()).into_bytes();
                content_obj.extend_from_slice(&content_bytes);
                content_obj.extend_from_slice(b"\nendstream");

                let page_obj = format!(
                    "<< /Type /Page /Parent {pages_id} 0 R /MediaBox [0 0 612 792] \
                     /Resources << /Font << {font_dict_entries} >> >> /Contents {content_id} 0 R >>"
                )
                .into_bytes();

                objects.push((page_id, page_obj));
                objects.push((content_id, content_obj));
            }
            FixturePage::RgbImage { width, height, rgb } => {
                assert_eq!(rgb.len(), (*width as usize) * (*height as usize) * 3);
                let img_id = next_id;
                next_id += 1;

                let mut img_obj = format!(
                    "<< /Type /XObject /Subtype /Image /Width {width} /Height {height} \
                     /ColorSpace /DeviceRGB /BitsPerComponent 8 /Length {} >>\nstream\n",
                    rgb.len()
                )
                .into_bytes();
                img_obj.extend_from_slice(rgb);
                img_obj.extend_from_slice(b"\nendstream");

                // Draw image across full 612x792 page
                let stream = b"q\n612 0 0 792 0 0 cm\n/Im0 Do\nQ\n";
                let mut content_obj =
                    format!("<< /Length {} >>\nstream\n", stream.len()).into_bytes();
                content_obj.extend_from_slice(stream);
                content_obj.extend_from_slice(b"\nendstream");

                let page_obj = format!(
                    "<< /Type /Page /Parent {pages_id} 0 R /MediaBox [0 0 612 792] \
                     /Resources << /XObject << /Im0 {img_id} 0 R >> >> /Contents {content_id} 0 R >>"
                )
                .into_bytes();

                objects.push((page_id, page_obj));
                objects.push((content_id, content_obj));
                objects.push((img_id, img_obj));
            }
        }
    }

    let kids: String = page_ids
        .iter()
        .map(|id| format!("{id} 0 R"))
        .collect::<Vec<_>>()
        .join(" ");

    let catalog_obj = format!("<< /Type /Catalog /Pages {pages_id} 0 R >>").into_bytes();
    let pages_obj = format!(
        "<< /Type /Pages /Kids [{kids}] /Count {} >>",
        page_ids.len()
    )
    .into_bytes();

    objects.push((catalog_id, catalog_obj));
    objects.push((pages_id, pages_obj));
    objects.sort_by_key(|(id, _)| *id);

    let mut pdf = Vec::new();
    pdf.extend_from_slice(b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n");

    let max_id = objects.last().map(|(id, _)| *id).unwrap_or(0);
    let mut offsets = vec![0usize; max_id + 1];

    for (id, body) in &objects {
        offsets[*id] = pdf.len();
        pdf.extend_from_slice(format!("{id} 0 obj\n").as_bytes());
        pdf.extend_from_slice(body);
        pdf.extend_from_slice(b"\nendobj\n");
    }

    let xref_offset = pdf.len();
    pdf.extend_from_slice(format!("xref\n0 {}\n", max_id + 1).as_bytes());
    pdf.extend_from_slice(b"0000000000 65535 f \n");
    for offset in offsets.iter().skip(1) {
        pdf.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root {catalog_id} 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n",
            max_id + 1
        )
        .as_bytes(),
    );

    pdf
}

/// Create a clean white RGB image buffer (`width x height`) with helper drawing primitives.
pub fn white_rgb(width: u32, height: u32) -> Vec<u8> {
    vec![255u8; (width as usize) * (height as usize) * 3]
}

#[allow(clippy::too_many_arguments)]
pub fn fill_rgb_rect(
    buf: &mut [u8],
    img_w: u32,
    img_h: u32,
    x0: u32,
    y0: u32,
    x1: u32,
    y1: u32,
    rgb: [u8; 3],
) {
    for y in y0..y1.min(img_h) {
        for x in x0..x1.min(img_w) {
            let idx = ((y as usize) * (img_w as usize) + (x as usize)) * 3;
            buf[idx] = rgb[0];
            buf[idx + 1] = rgb[1];
            buf[idx + 2] = rgb[2];
        }
    }
}
