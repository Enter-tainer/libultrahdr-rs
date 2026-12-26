//! Parallel folder/file scanner that auto-pairs HDR + SDR JPEGs while
//! ignoring existing `-merge` / `-motion` outputs and flagging already-exported pairs.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use rayon::prelude::*;

use crate::jpeg::{JpegSummary, extract_original_document_id, inspect_jpeg_bytes};

#[derive(Debug, Clone)]
pub struct ScannedImage {
    pub path: PathBuf,
    pub summary: JpegSummary,
    pub original_doc_id: Option<String>,
}

#[derive(Debug, Clone)]
pub struct DetectedPair {
    pub sdr: ScannedImage,
    pub hdr: ScannedImage,
    pub output_path: PathBuf,
    pub already_exported: bool,
    pub matched_by_doc_id: bool,
}

#[derive(Debug, Clone)]
pub struct ScanReport {
    pub pairs: Vec<DetectedPair>,
    pub ignored_outputs_count: usize,
    pub skipped_existing_count: usize,
    pub unpaired_files: Vec<PathBuf>,
    pub invalid_files: Vec<PathBuf>,
}

/// Returns true if the filename stem ends with `-merge` or `-motion` (case-insensitive).
pub fn is_exported_output_name(path: &Path) -> bool {
    let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
        return false;
    };
    let lower = stem.to_ascii_lowercase();
    lower.ends_with("-merge") || lower.ends_with("-motion")
}

fn is_jpeg_ext(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| e.eq_ignore_ascii_case("jpg") || e.eq_ignore_ascii_case("jpeg"))
        .unwrap_or(false)
}

/// Default output path for a given SDR image path.
pub fn compute_output_path(sdr_path: &Path, output_dir: Option<&Path>) -> PathBuf {
    let dir = output_dir
        .or_else(|| sdr_path.parent())
        .unwrap_or_else(|| Path::new("."));
    let stem = sdr_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("sdr");
    dir.join(format!("{stem}-merge.jpg"))
}

fn normalize_stem_fallback(path: &Path) -> String {
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    for suffix in ["-hdr-2", "-hdr", "-sdr", "-2"] {
        if let Some(stripped) = stem.strip_suffix(suffix)
            && !stripped.is_empty()
        {
            return stripped.to_string();
        }
    }
    stem
}

/// Expand input files and directories (1-level non-recursive) into deduplicated JPEG paths,
/// separating out already-exported `-merge` / `-motion` files.
fn expand_candidates(inputs: &[PathBuf]) -> (Vec<PathBuf>, usize) {
    let mut seen = HashSet::new();
    let mut candidates = Vec::new();
    let mut ignored_outputs = 0usize;

    let mut push_file = |p: PathBuf| {
        if !p.is_file() || !is_jpeg_ext(&p) {
            return;
        }
        let key = p
            .canonicalize()
            .unwrap_or_else(|_| p.clone())
            .to_string_lossy()
            .to_ascii_lowercase();
        if !seen.insert(key) {
            return;
        }
        if is_exported_output_name(&p) {
            ignored_outputs += 1;
        } else {
            candidates.push(p);
        }
    };

    for input in inputs {
        if input.is_dir() {
            if let Ok(entries) = fs::read_dir(input) {
                for entry in entries.flatten() {
                    push_file(entry.path());
                }
            }
        } else {
            push_file(input.clone());
        }
    }

    candidates.sort();
    (candidates, ignored_outputs)
}

/// Scan files/directories in parallel, pair HDR + SDR images, and check whether outputs exist.
pub fn scan_inputs(inputs: &[PathBuf], output_dir: Option<&Path>) -> ScanReport {
    let (candidates, ignored_outputs_count) = expand_candidates(inputs);

    enum ProbeResult {
        Valid(ScannedImage),
        Invalid(PathBuf),
    }

    let probed: Vec<ProbeResult> = candidates
        .into_par_iter()
        .map(|path| {
            let Ok(bytes) = fs::read(&path) else {
                return ProbeResult::Invalid(path);
            };
            let Some(summary) = inspect_jpeg_bytes(&bytes) else {
                return ProbeResult::Invalid(path);
            };
            let original_doc_id = extract_original_document_id(&path).ok().flatten();
            ProbeResult::Valid(ScannedImage {
                path,
                summary,
                original_doc_id,
            })
        })
        .collect();

    let mut valid = Vec::new();
    let mut invalid_files = Vec::new();
    for item in probed {
        match item {
            ProbeResult::Valid(img) => valid.push(img),
            ProbeResult::Invalid(p) => invalid_files.push(p),
        }
    }

    let mut used = vec![false; valid.len()];
    let mut pairs = Vec::new();

    // Pass 1: Pair by identical XMP OriginalDocumentID (exact match, matching ultrahdr-bake)
    let mut by_doc_id: HashMap<String, Vec<usize>> = HashMap::new();
    for (idx, img) in valid.iter().enumerate() {
        if let Some(doc_id) = &img.original_doc_id {
            by_doc_id.entry(doc_id.clone()).or_default().push(idx);
        }
    }

    for indices in by_doc_id.into_values() {
        let sdrs: Vec<usize> = indices
            .iter()
            .copied()
            .filter(|&i| valid[i].summary.gain_map.is_none())
            .collect();
        let hdrs: Vec<usize> = indices
            .iter()
            .copied()
            .filter(|&i| valid[i].summary.gain_map.is_some())
            .collect();
        if sdrs.len() == 1 && hdrs.len() == 1 {
            let si = sdrs[0];
            let hi = hdrs[0];
            if valid[si].summary.width == valid[hi].summary.width
                && valid[si].summary.height == valid[hi].summary.height
            {
                used[si] = true;
                used[hi] = true;
                let output_path = compute_output_path(&valid[si].path, output_dir);
                let already_exported = output_path.exists();
                pairs.push(DetectedPair {
                    sdr: valid[si].clone(),
                    hdr: valid[hi].clone(),
                    output_path,
                    already_exported,
                    matched_by_doc_id: true,
                });
            }
        }
    }

    // Pass 2: Fallback pairing by normalized stem (only within same parent dir, for unmatched files)
    let mut by_stem: HashMap<(PathBuf, String), Vec<usize>> = HashMap::new();
    for (idx, img) in valid.iter().enumerate() {
        if used[idx] {
            continue;
        }
        let parent = img.path.parent().map(Path::to_path_buf).unwrap_or_default();
        let stem_key = normalize_stem_fallback(&img.path);
        by_stem.entry((parent, stem_key)).or_default().push(idx);
    }

    for indices in by_stem.into_values() {
        let sdrs: Vec<usize> = indices
            .iter()
            .copied()
            .filter(|&i| !used[i] && valid[i].summary.gain_map.is_none())
            .collect();
        let hdrs: Vec<usize> = indices
            .iter()
            .copied()
            .filter(|&i| !used[i] && valid[i].summary.gain_map.is_some())
            .collect();
        if sdrs.len() == 1 && hdrs.len() == 1 {
            let si = sdrs[0];
            let hi = hdrs[0];
            if valid[si].summary.width == valid[hi].summary.width
                && valid[si].summary.height == valid[hi].summary.height
            {
                used[si] = true;
                used[hi] = true;
                let output_path = compute_output_path(&valid[si].path, output_dir);
                let already_exported = output_path.exists();
                pairs.push(DetectedPair {
                    sdr: valid[si].clone(),
                    hdr: valid[hi].clone(),
                    output_path,
                    already_exported,
                    matched_by_doc_id: false,
                });
            }
        }
    }

    pairs.sort_by(|a, b| a.sdr.path.cmp(&b.sdr.path));
    let skipped_existing_count = pairs.iter().filter(|p| p.already_exported).count();
    let unpaired_files = valid
        .into_iter()
        .enumerate()
        .filter_map(|(i, img)| (!used[i]).then_some(img.path))
        .collect();

    ScanReport {
        pairs,
        ignored_outputs_count,
        skipped_existing_count,
        unpaired_files,
        invalid_files,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_exported_output_names() {
        assert!(is_exported_output_name(Path::new("dir/IMG_0001-merge.jpg")));
        assert!(is_exported_output_name(Path::new("dir/IMG_0001-MERGE.JPG")));
        assert!(is_exported_output_name(Path::new(
            "dir/IMG_0001-motion.jpeg"
        )));
        assert!(!is_exported_output_name(Path::new("dir/IMG_0001-2.jpg")));
        assert!(!is_exported_output_name(Path::new("dir/IMG_0001.jpg")));
    }

    #[test]
    fn fallback_stem_strips_common_suffixes() {
        assert_eq!(
            normalize_stem_fallback(Path::new("a/20261121-MGT07166-2.jpg")),
            "20261121-mgt07166"
        );
        assert_eq!(
            normalize_stem_fallback(Path::new("a/DSC0001-HDR-2.JPG")),
            "dsc0001"
        );
        assert_eq!(
            normalize_stem_fallback(Path::new("a/DSC0001-sdr.jpg")),
            "dsc0001"
        );
    }

    fn make_synthetic_sdr_jpeg(width: u16, height: u16) -> Vec<u8> {
        let pixels = vec![128u8; usize::from(width) * usize::from(height) * 3];
        let mut out = Vec::new();
        let mut enc = jpeg_encoder::Encoder::new(&mut out, 85);
        enc.set_sampling_factor(jpeg_encoder::SamplingFactor::F_1_1);
        enc.encode(&pixels, width, height, jpeg_encoder::ColorType::Rgb)
            .expect("encode synthetic SDR JPEG");
        out
    }

    fn make_synthetic_uhdr_jpeg(width: u16, height: u16) -> Vec<u8> {
        let sdr_bytes = make_synthetic_sdr_jpeg(width, height);
        let parsed = crate::jpeg::parse_jpeg_image(&sdr_bytes, 0).expect("parse synthetic SDR");
        let gm_bytes = make_synthetic_sdr_jpeg(width, height);
        let meta = crate::jpeg::GainMapMetadata {
            gain_map_min: [0.0; 3],
            gain_map_max: [2.0; 3],
            gamma: [1.0; 3],
            offset_sdr: [crate::jpeg::GAIN_OFFSET; 3],
            offset_hdr: [crate::jpeg::GAIN_OFFSET; 3],
            hdr_capacity_min: 0.0,
            hdr_capacity_max: 2.3,
            use_base_color_space: true,
            backward_direction: false,
        };
        crate::jpeg::mux_ultra_hdr_jpeg(&sdr_bytes, &parsed, &gm_bytes, &meta)
            .expect("mux synthetic UltraHDR")
    }

    #[test]
    fn scanner_ignores_merge_and_motion_and_flags_existing_output() {
        let temp_dir =
            std::env::temp_dir().join(format!("ultrahdr-desktop-scan-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&temp_dir);
        fs::create_dir_all(&temp_dir).unwrap();

        let sdr = make_synthetic_sdr_jpeg(16, 16);
        let uhdr = make_synthetic_uhdr_jpeg(16, 16);

        fs::write(temp_dir.join("IMG_0001.jpg"), &sdr).unwrap();
        fs::write(temp_dir.join("IMG_0001-2.jpg"), &uhdr).unwrap();
        fs::write(temp_dir.join("IMG_0001-merge.jpg"), &uhdr).unwrap();
        fs::write(temp_dir.join("IMG_0001-motion.jpg"), &uhdr).unwrap();

        let report = scan_inputs(std::slice::from_ref(&temp_dir), None);
        assert_eq!(report.ignored_outputs_count, 2);
        assert_eq!(report.pairs.len(), 1);
        assert_eq!(report.skipped_existing_count, 1);
        assert!(report.pairs[0].already_exported);
        assert!(report.unpaired_files.is_empty());
        assert!(report.invalid_files.is_empty());

        let other_out = temp_dir.join("out");
        let report_fresh = scan_inputs(std::slice::from_ref(&temp_dir), Some(&other_out));
        assert_eq!(report_fresh.pairs.len(), 1);
        assert_eq!(report_fresh.skipped_existing_count, 0);
        assert!(!report_fresh.pairs[0].already_exported);

        let _ = fs::remove_dir_all(&temp_dir);
    }
}
