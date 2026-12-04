# AGENTS.md — `pdf-diff-ci` Engineering & PDF Internals Guide

This repository implements `pdf-diff-ci`, a fast, deterministic, CI/CD-ready dual-mode PDF comparison CLI and library (`pdf_diff_ci`) written in Rust. All contributors and coding agents must follow the standards below.

---

## 1. Non-Negotiable Project Invariants

### 1.1 Strict Permissive Licensing
- Every crate and optional native binary **must** use a permissive license (`MIT`, `Apache-2.0`, `BSD-2-Clause`, `BSD-3-Clause`, `ISC`, `Zlib`, `Unlicense`, `0BSD`, `CC0-1.0`).
- **Never** introduce AGPL, GPL, LGPL-only, or commercial/proprietary dependencies (e.g., MuPDF, Poppler, Ghostscript, iText).
- If adding a crate to `Cargo.toml`, verify its license and transitive dependencies first.

### 1.2 Byte-Identical Determinism (CI/CD Contract)
Outputs (`report.json`, `report.html`, `diffs/*.png`) must be deterministic across runs, thread counts (`--jobs`), and platforms (`linux-x64`, `linux-arm64`, `windows-x64`, `windows-arm64`):
- **No randomized hashing**: Never use `std::collections::HashMap`, `HashSet`, or `DefaultHasher` where iteration order, hash values, or output depends on it. Use `BTreeMap` / `BTreeSet` and `crate::page_align::fnv1a64`.
- **Float normalization**: Always sanitize floats before serialization using `report::round_f64` / `report::round_f32` (handles `NaN`/`Inf` and normalizes `-0.0` to `0.0`).
- **No ambient metadata**: Never emit wall-clock timestamps, hostnames, PIDs, or absolute host paths in `report.json` or `report.html`.
- **Canonical ordering**: Sort page reports by `slot_index`, word diffs deterministically, and pixel diff bounding boxes in top-to-bottom, left-to-right order.
- **Deterministic PNGs**: Use `text_diff::write_deterministic_png` with fixed encoder settings; avoid non-deterministic metadata chunks.

### 1.3 Bounded Memory & Parallelism
- Process pages in bounded Rayon batches (`jobs * 2`) with explicit `--jobs` worker limits (`1..=8` default).
- Drop per-page `RgbaImage` bitmaps immediately after computing pixel diffs and writing diff PNGs.
- Use compact `PageFingerprint` (~1–2 KB: FNV-1a MinHash shingles + 8×8 grayscale thumbnail) for cross-document page alignment so 100+ page documents never hold all bitmaps in RAM simultaneously.

---

## 2. PDF Specification & Internals Standards (ISO 32000-1 / 32000-2)

### 2.1 Coordinate Systems, Units, and Page Boxes
- **PDF User Space** uses `1/72` inch points (`pt`) with a **bottom-left** origin `(0, 0)` and Y increasing upward.
- **Internal & Report `BoundingBox`** (`src/report.rs`) always uses a **top-left** origin (`x0 <= x1`, `y0 <= y1`, Y increasing downward):
  - Text diff boxes are in `top_left_pdf_points`.
  - Pixel diff boxes are in `top_left_pixels` at the configured `--dpi`.
- When converting PDF coordinates from any backend:
  - Always transform `y_top_left = page_height_pt - y_bottom_left`.
  - Account for `/CropBox` vs `/MediaBox` (visible page bounds), non-zero box origins `(llx, lly)`, and `/Rotate` (`0`, `90`, `180`, `270` degrees).
  - Never assume a page starts at `(0, 0)` or is US Letter/A4.
- In `src/rules.rs`, preserve strict separation between `CoordUnits` (`points`, `pixels`, `percent`, `normalized`) and `CoordOrigin` (`top_left`, `bottom_left`), validating all bounds before resolution.

### 2.2 Text Extraction, Encoding & Garble Detection
- PDF content stream operators (`Tj`, `TJ`, `'`, `"`) emit **glyph codes**, not Unicode strings. Reliable text extraction depends on `/ToUnicode` CMaps, `/Encoding` (`/WinAnsiEncoding`, `/MacRomanEncoding`, `/Differences`), or predefined CID CMaps.
- Missing or corrupt `/ToUnicode` mappings manifest as replacement characters (`\u{FFFD}`), non-whitespace control chars, or Private Use Area (PUA) codepoints (`U+E000..=U+F8FF`, `U+F0000..=U+FFFFD`, `U+100000..=U+10FFFD`).
- Maintain `pdf_backend::is_garbled_char` and `--max-noise-ratio` routing so pages with broken encodings or OCR artifacts automatically fall back to pixel diffing instead of producing false text diffs.
- Word tokenization across backends (`pdf_oxide` and `pdfium-render`) must normalize whitespace and bounding boxes consistently without dropping geometric accuracy.

### 2.3 Rasterization, Color & Graphics State
- Rasterize at fixed `--dpi` (`36..=600`, default `150`) into `RgbaImage` (`sRGB` / 8-bit RGBA).
- Backends must handle PDF graphics state (CTM, clipping paths, alpha/transparency groups, blend modes) and color spaces (`DeviceRGB`, `DeviceCMYK`, `DeviceGray`, `ICCBased`, `Separation`) consistently.
- Keep `pdf_oxide` (pure-Rust default, zero external libs) and `pdfium-render` (optional late-bound dynamic library via `--backend pdfium`) behind the unified `PdfEngine` and `WorkerSession` traits/abstractions in `src/pdf_backend.rs`.

### 2.4 Untrusted & Malformed PDFs
- Treat all input PDFs as untrusted: handle corrupt xref tables, truncated streams, invalid object references, encrypted/password-protected PDFs, zero-page documents, and extreme MediaBox dimensions gracefully.
- Return `AppError::InvalidPdf` or `AppError::RenderError` (mapped to exit code `2`). **Never panic** on malformed PDF input.
- When writing synthetic PDFs in `tests/common/mod.rs`, ensure valid PDF 1.4+ structure with accurate byte-offset `xref` tables and `startxref`.

---

## 3. Rust Development Best Practices

### 3.1 Error Handling & CLI Exit Codes
- Use `thiserror` (`AppError` in `src/pdf_backend.rs`) for all fallible operations with rich context (`path`, `page`, `message`, `#[source]`).
- Preserve the CLI exit code contract (`src/main.rs`):
  - `0`: Comparison succeeded and all unexcluded diffs are within `--max-diff-ratio` (`PASS` or `RULE`).
  - `1`: Comparison succeeded, but one or more pages exceed `--max-diff-ratio` or have unmatched inserted/deleted pages (`FAIL`).
  - `2`: Invalid CLI args, unreadable/corrupt PDF, invalid `--rules` file, missing/mismatched PDFium library, or runtime error.
- **No `.unwrap()` or `.expect()` in `src/`**. Use `?`, explicit error mapping, or safe fallbacks. (`unwrap()` is acceptable only in `tests/` and `#[cfg(test)]` blocks.)

### 3.2 Concurrency & Safety
- Avoid `unsafe` code unless strictly unavoidable and documented with a `// SAFETY:` invariant.
- `pdf_oxide` uses `Arc<Vec<u8>>` per worker for lock-free parallel page processing.
- `pdfium-render` is compiled with `thread_safe`; respect PDFium's concurrency constraints inside `WorkerSession`.

### 3.3 Algorithmic Complexity
- **Page alignment** (`src/page_align.rs`): Keep banded Needleman-Wunsch DP bounded in time and memory.
- **Text diffing** (`src/text_diff.rs`): Preserve unique shingle anchors + Patience LIS + bounded chunked `similar::Algorithm::Patience` to prevent $O(N \times M)$ blowups on dense documents.
- **Pixel diffing** (`src/pixel_diff.rs`): Keep shift/rotation estimation and BFS connected-component bounding-box grouping allocation-lean and deterministic.

### 3.4 Security & Validation
- Escape all dynamic content (filenames, rule names, extracted PDF text) in `report::write_html_report` to keep `report.html` strictly XSS-safe.
- Validate all CLI arguments (`dpi` in `36..=600`, ratios in `0.0..=1.0`, `jobs >= 1`) and all `--rules` fields (schema version `1`, positive dimensions, valid page selectors).

---

## 4. Architecture & Module Map

| Path | Responsibility |
|---|---|
| `src/main.rs` | `clap` CLI definition, arg validation, exit code mapping (`0`/`1`/`2`) |
| `src/lib.rs` | Top-level `Config`, `run()`, bounded Rayon batch orchestration |
| `src/pdf_backend.rs` | `PdfEngine`, `WorkerSession`, `BackendKind`, `AppError`, `PageTextData`, `is_garbled_char` |
| `src/page_align.rs` | `fnv1a64`, `PageFingerprint` (shingles + 8×8 thumb), banded Needleman-Wunsch alignment |
| `src/text_diff.rs` | `RoutingConfig`, text accessibility scoring, anchored Patience word diff, PNG rendering |
| `src/pixel_diff.rs` | `PixelDiffConfig`, scan shift/rotation alignment, max-channel diff, bbox grouping, PNG rendering |
| `src/rules.rs` | JSON/YAML (`serde_json`, `serde-saphyr`) rules parsing, coordinate normalization, `--generate-rules` |
| `src/report.rs` | `ComparisonReport`, float rounding, `report.json` & XSS-safe `report.html`, CI summary |
| `tests/common/mod.rs` | Programmatic valid PDF fixture generator for text and raster image pages |
| `tests/integration_tests.rs` | End-to-end CLI, exit code, rules, alignment, and determinism tests |

---

## 5. Verification Workflow

Run these checks before considering any change complete:

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

For release/CI parity (see `.github/workflows/release.yml`):
```bash
cargo build --release
cargo test --release
```

> **Note**: Keep `AGENTS.md`, `CLAUDE.md`, and `GEMINI.md` synchronized whenever project conventions or architecture invariants change.
