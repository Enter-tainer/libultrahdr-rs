//! Parallel folder/file scanner that auto-pairs HDR (UltraHDR GainMap JPEG,
//! 16-bit PNG PQ/HLG/Linear, or JPEG XL) + SDR JPEGs while ignoring existing
//! `-merge` / `-motion` outputs and flagging already-exported pairs.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use rayon::prelude::*;
use ultrahdr_hdr_io::{
    HdrContainer, HdrTransfer, detect_container, inspect_hdr_bytes, is_hdr_image_extension,
};

use crate::jpeg::{ColorGamut, JpegSummary, extract_original_document_id, inspect_jpeg_bytes};

#[derive(Debug, Clone)]
pub struct HdrSourceMeta {
    pub container: HdrContainer,
    pub width: u32,
    pub height: u32,
    pub bit_depth: u8,
    pub gamut: ColorGamut,
    pub transfer: HdrTransfer,
    pub nominal_peak_nits: f32,
    pub file_size: usize,
}

#[derive(Debug, Clone)]
pub enum ScannedMedia {
    Jpeg(JpegSummary),
    HdrImage(HdrSourceMeta),
}

#[derive(Debug, Clone)]
pub struct ScannedImage {
    pub path: PathBuf,
    pub media: ScannedMedia,
    pub original_doc_id: Option<String>,
}

impl ScannedImage {
    pub fn width(&self) -> u32 {
        match &self.media {
            ScannedMedia::Jpeg(s) => s.width,
            ScannedMedia::HdrImage(m) => m.width,
        }
    }

    pub fn height(&self) -> u32 {
        match &self.media {
            ScannedMedia::Jpeg(s) => s.height,
            ScannedMedia::HdrImage(m) => m.height,
        }
    }

    pub fn file_size(&self) -> usize {
        match &self.media {
            ScannedMedia::Jpeg(s) => s.file_size,
            ScannedMedia::HdrImage(m) => m.file_size,
        }
    }

    pub fn gamut(&self) -> Option<ColorGamut> {
        match &self.media {
            ScannedMedia::Jpeg(s) => s.gamut,
            ScannedMedia::HdrImage(m) => Some(m.gamut),
        }
    }

    pub fn jpeg_summary(&self) -> Option<&JpegSummary> {
        match &self.media {
            ScannedMedia::Jpeg(s) => Some(s),
            ScannedMedia::HdrImage(_) => None,
        }
    }

    pub fn hdr_source_meta(&self) -> Option<&HdrSourceMeta> {
        match &self.media {
            ScannedMedia::HdrImage(m) => Some(m),
            ScannedMedia::Jpeg(_) => None,
        }
    }

    pub fn is_sdr_candidate(&self) -> bool {
        matches!(&self.media, ScannedMedia::Jpeg(s) if s.gain_map.is_none())
    }

    pub fn is_hdr_candidate(&self) -> bool {
        matches!(&self.media, ScannedMedia::Jpeg(s) if s.gain_map.is_some())
            || matches!(&self.media, ScannedMedia::HdrImage(_))
    }

    pub fn target_peak_nits(&self) -> f32 {
        match &self.media {
            ScannedMedia::Jpeg(s) => s
                .gain_map
                .as_ref()
                .map(|gm| gm.target_peak_nits)
                .unwrap_or(0.0),
            ScannedMedia::HdrImage(m) => m.nominal_peak_nits,
        }
    }

    pub fn hdr_format_label(&self) -> String {
        match &self.media {
            ScannedMedia::Jpeg(_) => "GainMap".to_string(),
            ScannedMedia::HdrImage(m) => {
                format!("{} {}", m.container.short_label(), m.transfer.short_label())
            }
        }
    }

    pub fn hdr_detail_label(&self) -> String {
        match &self.media {
            ScannedMedia::Jpeg(s) => {
                let gamut = s.gamut.map(|g| g.short_label()).unwrap_or("Unknown");
                format!("GainMap JPEG · {gamut}")
            }
            ScannedMedia::HdrImage(m) => format!(
                "{} {} · {}-bit · {}",
                m.container.short_label(),
                m.transfer.short_label(),
                m.bit_depth,
                m.gamut.short_label()
            ),
        }
    }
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

fn is_supported_ext(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| {
            e.eq_ignore_ascii_case("jpg")
                || e.eq_ignore_ascii_case("jpeg")
                || is_hdr_image_extension(e)
        })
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
    for suffix in [
        "-hdr-2", "_hdr", "-hdr", "-pq", "_pq", "-hlg", "_hlg", "-sdr", "_sdr", "-2",
    ] {
        if let Some(stripped) = stem.strip_suffix(suffix)
            && !stripped.is_empty()
        {
            return stripped.to_string();
        }
    }
    stem
}

/// Expand input files and directories (1-level non-recursive) into deduplicated candidate paths,
/// separating out already-exported `-merge` / `-motion` files.
fn expand_candidates(inputs: &[PathBuf]) -> (Vec<PathBuf>, usize) {
    let mut seen = HashSet::new();
    let mut candidates = Vec::new();
    let mut ignored_outputs = 0usize;

    let mut push_file = |p: PathBuf| {
        if !p.is_file() || !is_supported_ext(&p) {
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
        Unpaired(PathBuf),
        Invalid(PathBuf),
    }

    let probed: Vec<ProbeResult> = candidates
        .into_par_iter()
        .map(|path| {
            let Ok(bytes) = fs::read(&path) else {
                return ProbeResult::Invalid(path);
            };
            if detect_container(&bytes).is_some() {
                let Ok(hdr) = inspect_hdr_bytes(&bytes) else {
                    return ProbeResult::Invalid(path);
                };
                if !hdr.is_hdr {
                    // Non-HDR PNG/JXL cannot serve as an SDR base (SDR base must be JPEG).
                    return ProbeResult::Unpaired(path);
                }
                return ProbeResult::Valid(ScannedImage {
                    path,
                    media: ScannedMedia::HdrImage(HdrSourceMeta {
                        container: hdr.container,
                        width: hdr.width,
                        height: hdr.height,
                        bit_depth: hdr.bit_depth,
                        gamut: ColorGamut::from(hdr.gamut),
                        transfer: hdr.transfer,
                        nominal_peak_nits: hdr.nominal_peak_nits,
                        file_size: hdr.file_size,
                    }),
                    original_doc_id: hdr.original_doc_id,
                });
            }

            let Some(summary) = inspect_jpeg_bytes(&bytes) else {
                return ProbeResult::Invalid(path);
            };
            let original_doc_id = extract_original_document_id(&path).ok().flatten();
            ProbeResult::Valid(ScannedImage {
                path,
                media: ScannedMedia::Jpeg(summary),
                original_doc_id,
            })
        })
        .collect();

    let mut valid = Vec::new();
    let mut extra_unpaired = Vec::new();
    let mut invalid_files = Vec::new();
    for item in probed {
        match item {
            ProbeResult::Valid(img) => valid.push(img),
            ProbeResult::Unpaired(p) => extra_unpaired.push(p),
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
            .filter(|&i| valid[i].is_sdr_candidate())
            .collect();
        let hdrs: Vec<usize> = indices
            .iter()
            .copied()
            .filter(|&i| valid[i].is_hdr_candidate())
            .collect();
        if sdrs.len() == 1 && hdrs.len() == 1 {
            let si = sdrs[0];
            let hi = hdrs[0];
            if valid[si].width() == valid[hi].width() && valid[si].height() == valid[hi].height() {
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
            .filter(|&i| !used[i] && valid[i].is_sdr_candidate())
            .collect();
        let hdrs: Vec<usize> = indices
            .iter()
            .copied()
            .filter(|&i| !used[i] && valid[i].is_hdr_candidate())
            .collect();
        if sdrs.len() == 1 && hdrs.len() == 1 {
            let si = sdrs[0];
            let hi = hdrs[0];
            if valid[si].width() == valid[hi].width() && valid[si].height() == valid[hi].height() {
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
    let mut unpaired_files: Vec<PathBuf> = valid
        .into_iter()
        .enumerate()
        .filter_map(|(i, img)| (!used[i]).then_some(img.path))
        .collect();
    unpaired_files.extend(extra_unpaired);
    unpaired_files.sort();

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
        assert_eq!(
            normalize_stem_fallback(Path::new("a/photo-hdr.png")),
            "photo"
        );
        assert_eq!(
            normalize_stem_fallback(Path::new("a/photo_pq.jxl")),
            "photo"
        );
        assert_eq!(
            normalize_stem_fallback(Path::new("a/photo-hlg.png")),
            "photo"
        );
        assert_eq!(
            normalize_stem_fallback(Path::new("a/photo_sdr.jpg")),
            "photo"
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

    fn make_synthetic_sdr_jpeg_with_doc_id(width: u16, height: u16, doc_id: &str) -> Vec<u8> {
        let raw = make_synthetic_sdr_jpeg(width, height);
        let xmp = format!(
            "http://ns.adobe.com/xap/1.0/\0<x:xmpmeta xmlns:x=\"adobe:ns:meta/\">\
             <rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\
             <rdf:Description xmlns:xmpMM=\"http://ns.adobe.com/xap/1.0/mm/\" \
             xmpMM:OriginalDocumentID=\"{doc_id}\"/></rdf:RDF></x:xmpmeta>"
        );
        let seg_len = (xmp.len() + 2) as u16;
        let mut out = Vec::with_capacity(raw.len() + xmp.len() + 4);
        out.extend_from_slice(&raw[..2]); // SOI
        out.extend_from_slice(&[0xFF, 0xE1]);
        out.extend_from_slice(&seg_len.to_be_bytes());
        out.extend_from_slice(xmp.as_bytes());
        out.extend_from_slice(&raw[2..]);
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

    #[test]
    fn scanner_pairs_sdr_jpeg_with_16bit_pq_png_by_doc_id_and_stem() {
        let temp_dir = std::env::temp_dir().join(format!(
            "ultrahdr-desktop-png-scan-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&temp_dir);
        fs::create_dir_all(&temp_dir).unwrap();

        let linear = vec![2.0f32; 16 * 16 * 3];

        // Pair 1: mismatched stems paired strictly by XMP OriginalDocumentID
        let sdr_doc = make_synthetic_sdr_jpeg_with_doc_id(16, 16, "DOC-PNG-PAIR-001");
        let hdr_png_doc = ultrahdr_hdr_io::encode_hdr_png_pq(
            16,
            16,
            ultrahdr_hdr_io::HdrGamut::Bt2020,
            &linear,
            Some("DOC-PNG-PAIR-001"),
        )
        .expect("encode PQ PNG with doc id");
        fs::write(temp_dir.join("A_sdr_export.jpg"), &sdr_doc).unwrap();
        fs::write(temp_dir.join("Z_different_name.png"), &hdr_png_doc).unwrap();

        // Pair 2: no XMP, paired by normalized stem fallback
        let sdr_stem = make_synthetic_sdr_jpeg(16, 16);
        let hdr_png_stem = ultrahdr_hdr_io::encode_hdr_png_pq(
            16,
            16,
            ultrahdr_hdr_io::HdrGamut::DisplayP3,
            &linear,
            None,
        )
        .expect("encode PQ PNG without doc id");
        fs::write(temp_dir.join("B_sunset.jpg"), &sdr_stem).unwrap();
        fs::write(temp_dir.join("B_sunset-hdr.png"), &hdr_png_stem).unwrap();

        let report = scan_inputs(std::slice::from_ref(&temp_dir), None);
        assert_eq!(report.pairs.len(), 2);
        assert!(report.unpaired_files.is_empty());
        assert!(report.invalid_files.is_empty());

        let doc_pair = &report.pairs[0];
        assert!(doc_pair.matched_by_doc_id);
        let doc_meta = doc_pair.hdr.hdr_source_meta().expect("HDR PNG meta");
        assert_eq!(doc_meta.container, HdrContainer::Png);
        assert_eq!(doc_meta.transfer, HdrTransfer::Pq);
        assert_eq!(doc_meta.gamut, ColorGamut::Bt2020);
        assert_eq!(doc_meta.bit_depth, 16);

        let stem_pair = &report.pairs[1];
        assert!(!stem_pair.matched_by_doc_id);
        let stem_meta = stem_pair.hdr.hdr_source_meta().expect("HDR PNG meta");
        assert_eq!(stem_meta.container, HdrContainer::Png);
        assert_eq!(stem_meta.transfer, HdrTransfer::Pq);
        assert_eq!(stem_meta.gamut, ColorGamut::DisplayP3);

        let _ = fs::remove_dir_all(&temp_dir);
    }
}
