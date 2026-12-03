# `pdf-diff-ci`

Fast, deterministic, CI/CD-ready dual-mode PDF comparison CLI written in Rust using **strictly permissively licensed open-source crates** (`MIT`, `Apache-2.0`, `BSD-2-Clause`, `BSD-3-Clause`, `ISC`, `Zlib`, `Unlicense`, `0BSD`, `CC0-1.0` — **zero** AGPL/GPL/LGPL-only dependencies and zero commercial SDKs).

## Key Features

- **Per-Page Dual-Mode Routing (`--mode auto`)**:
  - **Word-by-Word Text Diff Mode**: Routed automatically when both aligned pages have sufficient accessible text (`>= 15` words or `>= 5%` text bounding-box coverage) and low OCR/encoding garble (`<= 20%`). Uses unique shingle anchors + Patience LIS + bounded chunked `similar::Algorithm::Patience` diffing so 100+ page documents stay fast without $O(N \times M)$ blowups. Emits word diffs with top-left PDF point bounding boxes and side-by-side highlighted PNGs.
  - **Pixel-to-Pixel Diff Mode**: Routed automatically when text is missing, sparse, or noisy (scanned/image pages), or when forced via `--mode pixel`. Estimates and corrects minor scan shifts `(dx, dy)` and slight rotations before computing max-channel absolute pixel diffs (`> 24` by default), grouping nearby changes into bounding boxes, and writing visual diff PNGs.
- **Page Alignment Across Insertions & Deletions**: Computes compact per-page fingerprints (FNV-1a text shingles + 8×8 thumbnails for image pages) and aligns pages via banded Needleman-Wunsch dynamic programming before diffing so early page insertions/deletions do not cascade into false diffs across 100+ pages.
- **Bounded Memory & Parallelism**: Processes pages in bounded Rayon batches (`jobs * 2`) with explicit `--jobs` worker limits and drops per-page bitmaps immediately after writing diff artifacts.
- **Deterministic CI Outputs**: Fixed DPI, deterministic integer math, FNV-1a hashing (no randomized `DefaultHasher`), sorted diff entries/boxes, normalized `-0.0` floats, and zero timestamps or host paths in `report.json`.

## Permissive Dependency Stack

| Component | Crate | License |
|---|---|---|
| CLI parser | `clap` | `MIT OR Apache-2.0` |
| Serialization | `serde`, `serde_json` | `MIT OR Apache-2.0` |
| Bounded parallelism | `rayon` | `MIT OR Apache-2.0` |
| Image / PNG output | `image` | `MIT OR Apache-2.0` |
| Sequence diffing | `similar` | `Apache-2.0` |
| Pure-Rust PDF engine (default) | `pdf_oxide` (`rendering`) | `MIT OR Apache-2.0` |
| Optional PDFium binding | `pdfium-render` (`thread_safe`) | `MIT OR Apache-2.0` |

## CLI Usage

```bash
pdf-diff-ci <baseline.pdf> <generated.pdf> [OPTIONS]
```

Common options:
- `--out-dir <DIR>`: Output directory for `report.json`, optional `report.html`, and `diffs/*.png` (default: `pdf-diff-out`)
- `--html-report`: Also generate a standalone XSS-safe HTML summary & table report at `<out-dir>/report.html`
- `--mode <auto|text|pixel>`: Comparison mode (default: `auto`)
- `--max-diff-ratio <FLOAT>`: Max allowed per-page diff ratio `[0.0, 1.0]` before exit `1` (default: `0.001`)
- `--dpi <INT>`: Rasterization DPI in `36..=600` (default: `150`, use `300` for high-resolution pixel inspection)
- `--jobs <INT>`: Bounded parallel worker count (default: CPU count clamped to `1..=8`)
- `--pixel-threshold <U8>`: Per-channel RGB diff threshold `0..=255` (default: `24`)
- `--min-words <USIZE>`: Minimum word count for text mode routing (default: `15`)
- `--min-text-coverage <FLOAT>`: Minimum text bbox coverage `[0.0, 1.0]` for text mode (default: `0.05`)
- `--max-noise-ratio <FLOAT>`: Maximum garble/noise ratio `[0.0, 1.0]` before pixel fallback (default: `0.20`)
- `--backend <pdf-oxide|pdfium>`: PDF engine backend (default: `pdf-oxide`)
- `--pdfium-lib <PATH>`: Explicit path to `libpdfium.so` / `pdfium.dll` / `libpdfium.dylib` (or directory containing it)

### Exit Codes

- `0`: Comparison succeeded and all pages are within `--max-diff-ratio`.
- `1`: Comparison succeeded, but one or more pages exceed `--max-diff-ratio` (or pages were inserted/deleted beyond tolerance).
- `2`: Invalid CLI arguments, missing/unreadable/corrupt PDF, missing/mismatched native PDFium library, or runtime failure.

## Prebuilt Releases (`arm64` & `x64`)

Tagging a version (e.g. `v0.1.0`) triggers [`.github/workflows/release.yml`](.github/workflows/release.yml), which builds, tests, packages, and publishes release archives plus `SHA256SUMS.txt` for both `x64` and `arm64` architectures:

| Platform | Target Triple | Archive |
|---|---|---|
| Linux `x64` | `x86_64-unknown-linux-gnu` | `pdf-diff-ci-<tag>-linux-x64.tar.gz` |
| Linux `arm64` | `aarch64-unknown-linux-gnu` | `pdf-diff-ci-<tag>-linux-arm64.tar.gz` |
| macOS `x64` | `x86_64-apple-darwin` | `pdf-diff-ci-<tag>-macos-x64.tar.gz` |
| macOS `arm64` | `aarch64-apple-darwin` | `pdf-diff-ci-<tag>-macos-arm64.tar.gz` |
| Windows `x64` | `x86_64-pc-windows-msvc` | `pdf-diff-ci-<tag>-windows-x64.zip` |
| Windows `arm64` | `aarch64-pc-windows-msvc` | `pdf-diff-ci-<tag>-windows-arm64.zip` |

- **Publish a release**:
  ```bash
  git tag v0.1.0
  git push origin v0.1.0
  ```
- **Dry-run build verification**: Trigger the **Release** workflow via `workflow_dispatch` in GitHub Actions to compile, test, and upload all 6 platform archives as workflow artifacts without creating a GitHub Release.

## Building & Running on Linux / Windows CI Runners

### 1. Default Pure-Rust Build (`pdf_oxide`, Recommended for CI)

Requires **no** external native shared libraries or system packages:

```bash
cargo build --release
./target/release/pdf-diff-ci baseline.pdf generated.pdf --out-dir pdf-diff-out --mode auto --max-diff-ratio 0.001 --dpi 150 --jobs 4
```

### 2. Optional Native PDFium Backend (`--backend pdfium`)

`pdfium-render` uses late runtime dynamic binding (`libloading`) rather than static linking, so the Rust binary compiles cleanly without PDFium installed. When running with `--backend pdfium`, supply a native PDFium binary matching your runner's **OS and CPU architecture**:

- **Linux x86_64**: `libpdfium.so` (`linux-x64`)
- **Linux arm64 / aarch64**: `libpdfium.so` (`linux-arm64`)
- **Windows x86_64**: `pdfium.dll` (`win-x64`)
- **Windows arm64**: `pdfium.dll` (`win-arm64`)

#### PDFium Licensing & Build Flag Verification
Google's upstream PDFium is permissively licensed (**BSD-3-Clause** / **Apache-2.0** for core components). When downloading prebuilt CI binaries (e.g., from [`bblanchon/pdfium-binaries`](https://github.com/bblanchon/pdfium-binaries)) or building PDFium from source:
1. Prefer standard/minimal builds (`pdf_enable_v8 = false`, `pdf_enable_xfa = false`) — smaller binaries, faster startup, no V8 JIT overhead.
2. Verify the accompanying `LICENSE` file in the binary archive contains permissive BSD/Apache/MIT terms and does **not** enable any copyleft third-party codec or font library overrides.
3. Place `libpdfium.so` (Linux) or `pdfium.dll` (Windows) next to `pdf-diff-ci`, in system library paths, set `PDFIUM_LIB_PATH`, or pass `--pdfium-lib /path/to/libpdfium.so`.

#### Example GitHub Actions Workflow (Linux / Windows)

```yaml
jobs:
  pdf-regression:
    runs-on: ubuntu-latest # or windows-latest
    steps:
      - uses: actions/checkout@v4
      - uses: dtolnay/rust-toolchain@stable
      - name: Build pdf-diff-ci
        run: cargo build --release
      - name: Compare generated PDF against baseline
        id: pdf_diff
        shell: bash
        run: |
          set +e
          ./target/release/pdf-diff-ci baseline.pdf generated.pdf \
            --out-dir pdf-diff-out \
            --html-report \
            --mode auto \
            --max-diff-ratio 0.001 \
            --dpi 150 \
            --jobs 4
          rc=$?
          echo "exit_code=$rc" >> "$GITHUB_OUTPUT"
          exit $rc
      - name: Upload PDF diff artifacts
        if: always()
        uses: actions/upload-artifact@v4
        with:
          name: pdf-diff-report
          path: pdf-diff-out/
```

## `report.json` Structure

`report.json` includes:
- Top-level metadata: `schema_version`, `backend`, `mode_requested`, `dpi`, `max_diff_ratio`, `pixel_threshold`, `baseline_file`, `generated_file`, `baseline_page_count`, `generated_page_count`, `passed`.
- `summary`: `total_slots`, `matched_pages`, `inserted_pages`, `deleted_pages`, `text_mode_pages`, `pixel_mode_pages`, `pages_with_diffs`, `pages_exceeding_tolerance`, `max_page_diff_ratio`, `mean_page_diff_ratio`.
- `pages[]`: Per-slot `slot_index`, `status` (`matched|inserted|deleted`), `mode` (`text|pixel|unmatched`), `baseline_page`, `generated_page`, `alignment_similarity`, `diff_ratio`, `exceeds_tolerance`, `routing`, `text_diff` (with `diffs[]` word ops & bounding boxes in `top_left_pdf_points`), `pixel_diff` (with `alignment`, `changed_pixels`, `changed_pixel_ratio`, and grouped `diff_boxes` in `top_left_pixels`), and relative `diff_image` path.
