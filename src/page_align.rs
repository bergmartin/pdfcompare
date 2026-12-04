use image::RgbaImage;

use crate::pdf_backend::PageTextData;
use crate::report::round_f64;

/// Deterministic 64-bit FNV-1a hash (never uses randomly-seeded `DefaultHasher`).
pub fn fnv1a64(bytes: &[u8]) -> u64 {
    const OFFSET_BASIS: u64 = 0xcbf29ce484222325;
    const PRIME: u64 = 0x00000100000001b3;
    let mut hash = OFFSET_BASIS;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(PRIME);
    }
    hash
}

/// Compact per-page fingerprint (~1-2 KB) used to align 100+ page documents
/// across page insertions and deletions without holding full bitmaps in RAM.
#[derive(Debug, Clone)]
pub struct PageFingerprint {
    pub page_index: usize,
    pub width_pt: f32,
    pub height_pt: f32,
    pub has_accessible_text: bool,
    pub word_count: usize,
    pub text_hash: u64,
    /// Sorted deduplicated smallest up to 64 deterministic shingle hashes (MinHash sketch).
    pub shingles: Vec<u64>,
    /// Optional 8x8 grayscale thumbnail (64 bytes) for image/scanned pages.
    pub thumb_8x8: Option<[u8; 64]>,
}

const MAX_SHINGLES: usize = 64;

impl PageFingerprint {
    pub fn from_text_data(
        data: &PageTextData,
        has_accessible_text: bool,
        thumb_8x8: Option<[u8; 64]>,
    ) -> Self {
        let normalized_words: Vec<String> = data
            .words
            .iter()
            .map(|w| w.text.to_lowercase())
            .filter(|w| !w.is_empty())
            .collect();

        let mut text_hash = 0xcbf29ce484222325u64;
        for (i, w) in normalized_words.iter().enumerate() {
            if i > 0 {
                text_hash ^= u64::from(b' ');
                text_hash = text_hash.wrapping_mul(0x00000100000001b3);
            }
            for &b in w.as_bytes() {
                text_hash ^= u64::from(b);
                text_hash = text_hash.wrapping_mul(0x00000100000001b3);
            }
        }

        let mut shingles: Vec<u64> = if normalized_words.len() >= 3 {
            normalized_words
                .windows(3)
                .map(|w| {
                    let s = format!("{} {} {}", w[0], w[1], w[2]);
                    fnv1a64(s.as_bytes())
                })
                .collect()
        } else {
            normalized_words
                .iter()
                .map(|w| fnv1a64(w.as_bytes()))
                .collect()
        };
        shingles.sort_unstable();
        shingles.dedup();
        shingles.truncate(MAX_SHINGLES);

        Self {
            page_index: data.page_index,
            width_pt: data.width_pt,
            height_pt: data.height_pt,
            has_accessible_text,
            word_count: normalized_words.len(),
            text_hash,
            shingles,
            thumb_8x8,
        }
    }
}

/// Compute a deterministic 8x8 grayscale box-averaged thumbnail from an RGBA image.
pub fn compute_thumb_8x8(img: &RgbaImage) -> [u8; 64] {
    let w = img.width().max(1) as usize;
    let h = img.height().max(1) as usize;
    let raw = img.as_raw();
    let mut out = [255u8; 64];

    for ty in 0..8usize {
        let y0 = (ty * h) / 8;
        let y1 = (((ty + 1) * h) / 8).max(y0 + 1).min(h);
        for tx in 0..8usize {
            let x0 = (tx * w) / 8;
            let x1 = (((tx + 1) * w) / 8).max(x0 + 1).min(w);
            let mut sum = 0u64;
            let mut count = 0u64;
            for y in y0..y1 {
                let row = y * w * 4;
                for x in x0..x1 {
                    let idx = row + x * 4;
                    let luma = (77u32 * u32::from(raw[idx])
                        + 150u32 * u32::from(raw[idx + 1])
                        + 29u32 * u32::from(raw[idx + 2]))
                        >> 8;
                    sum += u64::from(luma);
                    count += 1;
                }
            }
            out[ty * 8 + tx] = sum.checked_div(count).unwrap_or(255) as u8;
        }
    }
    out
}

/// Deterministic similarity in `[0.0, 1.0]` between two page fingerprints.
pub fn page_similarity(a: &PageFingerprint, b: &PageFingerprint) -> f64 {
    if a.has_accessible_text && b.has_accessible_text {
        if a.text_hash == b.text_hash && a.word_count == b.word_count {
            return 1.0;
        }
        return jaccard_sorted(&a.shingles, &b.shingles);
    }

    if let (Some(ta), Some(tb)) = (&a.thumb_8x8, &b.thumb_8x8) {
        let mut diff_sum = 0u64;
        for i in 0..64 {
            diff_sum += u64::from(ta[i].abs_diff(tb[i]));
        }
        let sim = 1.0 - (diff_sum as f64) / (64.0 * 255.0);
        return sim.clamp(0.0, 1.0);
    }

    let ar_a = f64::from(a.width_pt) / f64::from(a.height_pt.max(1.0));
    let ar_b = f64::from(b.width_pt) / f64::from(b.height_pt.max(1.0));
    let ar_sim = (ar_a.min(ar_b) / ar_a.max(ar_b).max(1e-6)).clamp(0.0, 1.0);
    0.25 * ar_sim
}

fn jaccard_sorted(a: &[u64], b: &[u64]) -> f64 {
    if a.is_empty() && b.is_empty() {
        return 1.0;
    }
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let mut i = 0usize;
    let mut j = 0usize;
    let mut inter = 0usize;
    let mut union = 0usize;
    while i < a.len() && j < b.len() {
        match a[i].cmp(&b[j]) {
            std::cmp::Ordering::Equal => {
                inter += 1;
                union += 1;
                i += 1;
                j += 1;
            }
            std::cmp::Ordering::Less => {
                union += 1;
                i += 1;
            }
            std::cmp::Ordering::Greater => {
                union += 1;
                j += 1;
            }
        }
    }
    union += (a.len() - i) + (b.len() - j);
    if union == 0 {
        0.0
    } else {
        (inter as f64) / (union as f64)
    }
}

/// Result of aligning baseline and generated pages across insertions/deletions.
#[derive(Debug, Clone, PartialEq)]
pub struct AlignedPair {
    pub baseline: Option<usize>,
    pub generated: Option<usize>,
    pub similarity: Option<f64>,
}

/// Align pages between baseline and generated documents using fast O(N) check
/// followed by banded Needleman-Wunsch dynamic programming (`O(N * band)`).
pub fn align_pages(
    baseline: &[PageFingerprint],
    generated: &[PageFingerprint],
) -> Vec<AlignedPair> {
    let n = baseline.len();
    let m = generated.len();

    if n == 0 && m == 0 {
        return Vec::new();
    }
    if n == 0 {
        return generated
            .iter()
            .map(|g| AlignedPair {
                baseline: None,
                generated: Some(g.page_index),
                similarity: None,
            })
            .collect();
    }
    if m == 0 {
        return baseline
            .iter()
            .map(|b| AlignedPair {
                baseline: Some(b.page_index),
                generated: None,
                similarity: None,
            })
            .collect();
    }

    // Fast O(N) path when document lengths match and all 1:1 pairs are near-identical.
    if n == m {
        let mut sims = Vec::with_capacity(n);
        let mut all_high = true;
        for i in 0..n {
            let s = page_similarity(&baseline[i], &generated[i]);
            if s < 0.98 {
                all_high = false;
                break;
            }
            sims.push(s);
        }
        if all_high {
            return (0..n)
                .map(|i| AlignedPair {
                    baseline: Some(baseline[i].page_index),
                    generated: Some(generated[i].page_index),
                    similarity: Some(round_f64(sims[i], 6)),
                })
                .collect();
        }
    }

    // Banded Needleman-Wunsch DP
    const GAP_PENALTY: f64 = -0.35;
    const NEG_INF: f64 = -1.0e18;
    const EPS: f64 = 1.0e-9;

    let band = (n.abs_diff(m) + 32).min(n.max(m)) as isize;
    let width = (2 * band + 1) as usize;

    let mut dp = vec![NEG_INF; (n + 1) * width];
    let mut trace = vec![0u8; (n + 1) * width];

    let cell_idx = |i: usize, j: usize| -> Option<usize> {
        let diff = (j as isize) - (i as isize);
        if diff.abs() <= band {
            Some(i * width + (diff + band) as usize)
        } else {
            None
        }
    };

    if let Some(idx) = cell_idx(0, 0) {
        dp[idx] = 0.0;
    }
    for i in 1..=n {
        if let Some(idx) = cell_idx(i, 0) {
            dp[idx] = (i as f64) * GAP_PENALTY;
            trace[idx] = 2;
        }
    }
    for j in 1..=m {
        if let Some(idx) = cell_idx(0, j) {
            dp[idx] = (j as f64) * GAP_PENALTY;
            trace[idx] = 3;
        }
    }

    for i in 1..=n {
        let j_start = ((i as isize) - band).max(1) as usize;
        let j_end = ((i as isize) + band).min(m as isize) as usize;
        for j in j_start..=j_end {
            let sim = page_similarity(&baseline[i - 1], &generated[j - 1]);
            let m_score = 2.0 * sim - 0.5;

            let diag = cell_idx(i - 1, j - 1)
                .map(|k| dp[k] + m_score)
                .unwrap_or(NEG_INF);
            let up = cell_idx(i - 1, j)
                .map(|k| dp[k] + GAP_PENALTY)
                .unwrap_or(NEG_INF);
            let left = cell_idx(i, j - 1)
                .map(|k| dp[k] + GAP_PENALTY)
                .unwrap_or(NEG_INF);

            let (best, dir) = if diag + EPS >= up && diag + EPS >= left {
                (diag, 1u8)
            } else if up + EPS >= left {
                (up, 2u8)
            } else {
                (left, 3u8)
            };

            if let Some(idx) = cell_idx(i, j) {
                dp[idx] = best;
                trace[idx] = dir;
            }
        }
    }

    let mut aligned = Vec::with_capacity(n.max(m) + 8);
    let mut i = n;
    let mut j = m;
    while i > 0 || j > 0 {
        let dir = cell_idx(i, j).map(|k| trace[k]).unwrap_or(0);
        match dir {
            1 if i > 0 && j > 0 => {
                let sim = page_similarity(&baseline[i - 1], &generated[j - 1]);
                aligned.push(AlignedPair {
                    baseline: Some(baseline[i - 1].page_index),
                    generated: Some(generated[j - 1].page_index),
                    similarity: Some(round_f64(sim, 6)),
                });
                i -= 1;
                j -= 1;
            }
            2 if i > 0 => {
                aligned.push(AlignedPair {
                    baseline: Some(baseline[i - 1].page_index),
                    generated: None,
                    similarity: None,
                });
                i -= 1;
            }
            3 if j > 0 => {
                aligned.push(AlignedPair {
                    baseline: None,
                    generated: Some(generated[j - 1].page_index),
                    similarity: None,
                });
                j -= 1;
            }
            _ => {
                if i > 0 && j > 0 {
                    let sim = page_similarity(&baseline[i - 1], &generated[j - 1]);
                    aligned.push(AlignedPair {
                        baseline: Some(baseline[i - 1].page_index),
                        generated: Some(generated[j - 1].page_index),
                        similarity: Some(round_f64(sim, 6)),
                    });
                    i -= 1;
                    j -= 1;
                } else if i > 0 {
                    aligned.push(AlignedPair {
                        baseline: Some(baseline[i - 1].page_index),
                        generated: None,
                        similarity: None,
                    });
                    i -= 1;
                } else {
                    aligned.push(AlignedPair {
                        baseline: None,
                        generated: Some(generated[j - 1].page_index),
                        similarity: None,
                    });
                    j -= 1;
                }
            }
        }
    }

    aligned.reverse();
    aligned
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pdf_backend::PageWord;
    use crate::report::BoundingBox;

    fn make_text_fp(page_index: usize, text: &str) -> PageFingerprint {
        let words = text
            .split_whitespace()
            .enumerate()
            .map(|(i, w)| PageWord {
                text: w.to_string(),
                page_index,
                bbox: BoundingBox::new(i as f32 * 20.0, 20.0, i as f32 * 20.0 + 18.0, 32.0),
                font: None,
            })
            .collect();
        let data = PageTextData {
            page_index,
            width_pt: 612.0,
            height_pt: 792.0,
            words,
            raw_char_count: text.len(),
            garbled_char_count: 0,
        };
        PageFingerprint::from_text_data(&data, true, None)
    }

    #[test]
    fn test_align_handles_early_insertion_without_cascade() {
        let base: Vec<PageFingerprint> = (0..10)
            .map(|i| {
                make_text_fp(
                    i,
                    &format!("Section {i} unique content alpha beta gamma delta epsilon page {i}"),
                )
            })
            .collect();
        let mut gen = Vec::new();
        for i in 0..10 {
            if i == 2 {
                gen.push(make_text_fp(
                    gen.len(),
                    "Completely brand new inserted cover page notice extra wording here",
                ));
            }
            gen.push(make_text_fp(
                gen.len(),
                &format!("Section {i} unique content alpha beta gamma delta epsilon page {i}"),
            ));
        }

        let aligned = align_pages(&base, &gen);
        assert_eq!(aligned.len(), 11);
        assert_eq!(aligned[0].baseline, Some(0));
        assert_eq!(aligned[0].generated, Some(0));
        assert_eq!(aligned[1].baseline, Some(1));
        assert_eq!(aligned[1].generated, Some(1));
        assert_eq!(aligned[2].baseline, None);
        assert_eq!(aligned[2].generated, Some(2));
        for k in 2..10 {
            assert_eq!(aligned[k + 1].baseline, Some(k));
            assert_eq!(aligned[k + 1].generated, Some(k + 1));
            assert_eq!(aligned[k + 1].similarity, Some(1.0));
        }
    }

    #[test]
    fn test_align_handles_deletion_without_cascade() {
        let base: Vec<PageFingerprint> = (0..6)
            .map(|i| make_text_fp(i, &format!("Chapter {i} unique invoice item number {i}")))
            .collect();
        let gen: Vec<PageFingerprint> = [0usize, 1, 3, 4, 5]
            .iter()
            .enumerate()
            .map(|(gi, &bi)| {
                make_text_fp(gi, &format!("Chapter {bi} unique invoice item number {bi}"))
            })
            .collect();

        let aligned = align_pages(&base, &gen);
        assert_eq!(aligned.len(), 6);
        assert_eq!(aligned[2].baseline, Some(2));
        assert_eq!(aligned[2].generated, None);
        assert_eq!(aligned[3].baseline, Some(3));
        assert_eq!(aligned[3].generated, Some(2));
    }

    #[test]
    fn test_equal_length_single_fully_changed_page_still_pairs() {
        let base = vec![make_text_fp(0, "old contract terms alpha beta gamma")];
        let gen = vec![make_text_fp(0, "completely different text one two three")];
        let aligned = align_pages(&base, &gen);
        assert_eq!(aligned.len(), 1);
        assert_eq!(aligned[0].baseline, Some(0));
        assert_eq!(aligned[0].generated, Some(0));
    }
}
