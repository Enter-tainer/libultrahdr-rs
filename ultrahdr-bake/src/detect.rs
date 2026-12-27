use std::{
    fs,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail, ensure};
use memchr::memmem;
use ultrahdr::{CompressedImage, Decoder, Error, GainMapMetadata};
use ultrahdr_hdr_io::{HdrContainer, HdrGamut, HdrTransfer};

// Tunable knobs for XMP scanning. Bump these if your XMP lives deeper in the file.
const XMP_SCAN_LIMIT_BYTES: usize = 256 * 1024;
const XMP_CHUNK_SIZE: usize = 8192;
const XMP_EXTRA_TAIL_CHUNK: usize = 4096;
const XMP_EXTRA_TAIL_READS: usize = 4;

#[derive(Debug, Clone, Copy)]
pub enum HdrDetection {
    ProbeGainMapMetadata,
    HdrImage {
        container: HdrContainer,
        gamut: HdrGamut,
        transfer: HdrTransfer,
    },
}

impl HdrDetection {
    pub fn describe(&self) -> String {
        match *self {
            Self::ProbeGainMapMetadata => "libuhdr probe found gain map metadata".to_string(),
            Self::HdrImage {
                container,
                gamut,
                transfer,
            } => format!(
                "{} HDR image ({}, {})",
                container.short_label(),
                gamut.short_label(),
                transfer.short_label()
            ),
        }
    }
}

#[derive(Debug)]
pub struct InputPair {
    pub hdr: PathBuf,
    pub sdr: PathBuf,
}

pub fn resolve_inputs(args: &crate::cli::BakeArgs) -> Result<InputPair> {
    if args.hdr.is_some() || args.sdr.is_some() {
        ensure!(
            args.hdr.is_some() && args.sdr.is_some(),
            "Provide both --hdr and --sdr together (or omit both to auto-detect)"
        );
        return Ok(InputPair {
            hdr: args.hdr.clone().expect("hdr is_some checked"),
            sdr: args.sdr.clone().expect("sdr is_some checked"),
        });
    }

    if args.inputs.len() == 1 {
        return resolve_by_original_id(&args.inputs[0]);
    }

    ensure!(
        args.inputs.len() == 2,
        "Provide --hdr and --sdr, or 1-2 positional inputs (HDR JPEG / PNG / JXL + SDR JPEG) for auto-detection"
    );
    auto_detect_pair(&args.inputs[0], &args.inputs[1])
}

fn is_jpeg_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| e.eq_ignore_ascii_case("jpg") || e.eq_ignore_ascii_case("jpeg"))
        .unwrap_or(false)
}

fn is_hdr_image_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(ultrahdr_hdr_io::is_hdr_image_extension)
        .unwrap_or(false)
}

fn is_supported_bake_extension(path: &Path) -> bool {
    is_jpeg_extension(path) || is_hdr_image_path(path)
}

fn normalize_stem(path: &Path) -> Option<String> {
    let stem = path.file_stem()?.to_str()?;
    let mut s = stem.to_ascii_lowercase();
    const SUFFIXES: &[&str] = &["-hdr", "_hdr", "-pq", "_pq", "-hlg", "_hlg", "-2"];
    loop {
        let mut stripped = false;
        for suffix in SUFFIXES {
            if let Some(prefix) = s.strip_suffix(suffix)
                && !prefix.is_empty()
            {
                s = prefix.to_string();
                stripped = true;
                break;
            }
        }
        if !stripped {
            break;
        }
    }
    Some(s)
}

fn find_stem_siblings(seed: &Path, dir: &Path) -> Result<Vec<PathBuf>> {
    let seed_is_jpeg = is_jpeg_extension(seed);
    let seed_is_hdr_img = is_hdr_image_path(seed);
    if !seed_is_jpeg && !seed_is_hdr_img {
        return Ok(Vec::new());
    }
    let Some(seed_stem) = normalize_stem(seed) else {
        return Ok(Vec::new());
    };

    let mut matches = Vec::new();
    for entry in
        fs::read_dir(dir).with_context(|| format!("Failed to list directory {}", dir.display()))?
    {
        let entry = entry?;
        let path = entry.path();
        let same_file =
            path == seed || (seed.file_name().is_some() && path.file_name() == seed.file_name());
        if same_file || !path.is_file() {
            continue;
        }

        // Cross-format stem matching: pair a single .jpg/.jpeg with a single .png/.jxl.
        let compatible = if seed_is_jpeg {
            is_hdr_image_path(&path)
        } else {
            is_jpeg_extension(&path)
        };
        if !compatible {
            continue;
        }

        if normalize_stem(&path).as_deref() == Some(seed_stem.as_str()) {
            matches.push(path);
        }
    }
    Ok(matches)
}

fn resolve_by_original_id(seed: &Path) -> Result<InputPair> {
    ensure!(
        seed.extension().and_then(|e| e.to_str()).is_some(),
        "Input {} has no extension",
        seed.display()
    );
    let dir = seed
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));

    if let Some(seed_doc_id) = original_document_id(seed)? {
        let mut matches = Vec::new();
        for entry in fs::read_dir(&dir)
            .with_context(|| format!("Failed to list directory {}", dir.display()))?
        {
            let entry = entry?;
            let path = entry.path();
            let same_file = path == seed
                || (seed.file_name().is_some() && path.file_name() == seed.file_name());
            if same_file || !path.is_file() || !is_supported_bake_extension(&path) {
                continue;
            }
            if let Some(doc_id) = original_document_id(&path)?
                && doc_id == seed_doc_id
            {
                matches.push(path);
            }
        }

        match matches.len() {
            0 => {
                // Fall back to stem-based cross-format matching (e.g., darktable PNG/JXL export
                // stripped XMP while the paired SDR JPEG retained OriginalDocumentID).
                let mut stem_matches = find_stem_siblings(seed, &dir)?;
                if stem_matches.len() == 1 {
                    let mate = stem_matches.pop().expect("len==1");
                    println!(
                        "Found matching sibling by filename stem between {} and {}",
                        seed.display(),
                        mate.display()
                    );
                    return auto_detect_pair(seed, &mate);
                }
                if stem_matches.len() > 1 {
                    let mut siblings: Vec<String> = stem_matches
                        .into_iter()
                        .map(|p| p.display().to_string())
                        .collect();
                    siblings.sort();
                    siblings.dedup();
                    bail!(
                        "Multiple siblings match filename stem with {}:\n{}\nPlease specify --hdr/--sdr explicitly.",
                        seed.display(),
                        siblings.join("\n")
                    );
                }
                bail!(
                    "No sibling with matching OriginalDocumentID ({}) found for {}",
                    seed_doc_id,
                    seed.display()
                );
            }
            1 => {
                let mate = matches.pop().expect("len==1");
                println!(
                    "Found matching OriginalDocumentID ({}) between {} and {}",
                    seed_doc_id,
                    seed.display(),
                    mate.display()
                );
                return auto_detect_pair(seed, &mate);
            }
            _ => {
                let mut siblings: Vec<String> = matches
                    .into_iter()
                    .map(|p| p.display().to_string())
                    .collect();
                siblings.sort();
                siblings.dedup();
                bail!(
                    "Multiple siblings share OriginalDocumentID ({}) with {}:\n{}\nPlease specify --hdr/--sdr explicitly.",
                    seed_doc_id,
                    seed.display(),
                    siblings.join("\n")
                )
            }
        }
    }

    // Seed has no OriginalDocumentID: try clean stem-based sibling matching (.jpg <-> .png/.jxl).
    let mut stem_matches = find_stem_siblings(seed, &dir)?;
    match stem_matches.len() {
        0 => bail!(
            "Input {} missing XMP OriginalDocumentID and no matching JPEG/PNG/JXL sibling found; cannot find pair",
            seed.display()
        ),
        1 => {
            let mate = stem_matches.pop().expect("len==1");
            println!(
                "Found matching sibling by filename stem between {} and {}",
                seed.display(),
                mate.display()
            );
            auto_detect_pair(seed, &mate)
        }
        _ => {
            let mut siblings: Vec<String> = stem_matches
                .into_iter()
                .map(|p| p.display().to_string())
                .collect();
            siblings.sort();
            siblings.dedup();
            bail!(
                "Multiple siblings match filename stem with {}:\n{}\nPlease specify --hdr/--sdr explicitly.",
                seed.display(),
                siblings.join("\n")
            )
        }
    }
}

fn auto_detect_pair(a: &Path, b: &Path) -> Result<InputPair> {
    let (a_det, a_container) = detect_hdr_candidate(a)?;
    let (b_det, b_container) = detect_hdr_candidate(b)?;

    match (a_det, b_det) {
        (Some(reason), None) => {
            if let Some(container) = b_container {
                bail!(
                    "SDR base input {} must be a JPEG (got SDR {} image)",
                    b.display(),
                    container.short_label()
                );
            }
            println!(
                "Auto-detected HDR input: {} ({})",
                a.display(),
                reason.describe()
            );
            Ok(InputPair {
                hdr: a.to_path_buf(),
                sdr: b.to_path_buf(),
            })
        }
        (None, Some(reason)) => {
            if let Some(container) = a_container {
                bail!(
                    "SDR base input {} must be a JPEG (got SDR {} image)",
                    a.display(),
                    container.short_label()
                );
            }
            println!(
                "Auto-detected HDR input: {} ({})",
                b.display(),
                reason.describe()
            );
            Ok(InputPair {
                hdr: b.to_path_buf(),
                sdr: a.to_path_buf(),
            })
        }
        (Some(_), Some(_)) => bail!(
            "Both inputs look like HDR sources (ISO 21496 gain map JPEG or HDR PNG/JXL). Please specify --hdr and --sdr explicitly."
        ),
        (None, None) => bail!(
            "Could not find HDR intent (ISO 21496 gain map metadata or HDR PNG/JXL) in either input. Specify --hdr and --sdr explicitly."
        ),
    }
}

fn detect_hdr_candidate(path: &Path) -> Result<(Option<HdrDetection>, Option<HdrContainer>)> {
    let bytes =
        fs::read(path).with_context(|| format!("Failed to read input {}", path.display()))?;
    if let Some(container) = ultrahdr_hdr_io::detect_container(&bytes) {
        let summary = ultrahdr_hdr_io::inspect_hdr_bytes(&bytes)
            .with_context(|| format!("Failed to inspect HDR image {}", path.display()))?;
        if summary.is_hdr {
            return Ok((
                Some(HdrDetection::HdrImage {
                    container: summary.container,
                    gamut: summary.gamut,
                    transfer: summary.transfer,
                }),
                Some(container),
            ));
        }
        return Ok((None, Some(container)));
    }
    let meta = probe_gainmap_metadata(&bytes)?;
    Ok((meta.map(|_| HdrDetection::ProbeGainMapMetadata), None))
}

pub fn probe_gainmap_metadata(buf: &[u8]) -> Result<Option<GainMapMetadata>> {
    let mut dec = Decoder::new()?;
    dec.set_image(&CompressedImage::new(buf))?;
    let dec = match dec.probe() {
        Ok(dec) => dec,
        // Not an UltraHDR/gain map JPEG.
        Err(Error::InvalidParameter(_)) => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    dec.gainmap_metadata().map_err(Into::into)
}

fn original_document_id(path: &Path) -> Result<Option<String>> {
    let mut file = fs::File::open(path).with_context(|| {
        format!(
            "Failed to read {} for OriginalDocumentID scan",
            path.display()
        )
    })?;
    let mut head = [0u8; 12];
    let head_len = read_exact_allow_short(&mut file, &mut head)?;
    if ultrahdr_hdr_io::detect_container(&head[..head_len]).is_some() {
        let bytes = fs::read(path).with_context(|| {
            format!(
                "Failed to read {} for OriginalDocumentID scan",
                path.display()
            )
        })?;
        return Ok(ultrahdr_hdr_io::inspect_hdr_bytes(&bytes)
            .ok()
            .and_then(|summary| summary.original_doc_id));
    }

    let marker = b"OriginalDocumentID";
    let step = XMP_CHUNK_SIZE;
    let mut offset: usize = 0;
    let mut buf = vec![0u8; step + marker.len()];

    while offset < XMP_SCAN_LIMIT_BYTES {
        let mut f = file.try_clone()?;
        f.seek(SeekFrom::Start(offset as u64))?;
        let to_read = buf.len().min(XMP_SCAN_LIMIT_BYTES.saturating_sub(offset));
        let n = read_exact_allow_short(&mut f, &mut buf[..to_read])?;
        if n == 0 {
            break;
        }
        let slice = &buf[..n];
        if let Some(pos) = memmem::find(slice, marker) {
            let tail_start = offset + pos + marker.len();
            let mut tail = vec![0u8; XMP_EXTRA_TAIL_CHUNK * XMP_EXTRA_TAIL_READS];
            let mut tail_file = file.try_clone()?;
            tail_file.seek(SeekFrom::Start(tail_start as u64))?;
            let m = read_exact_allow_short(&mut tail_file, &mut tail)?;
            return Ok(extract_original_document_id(&tail[..m]));
        }
        offset = offset.saturating_add(step);
    }

    Ok(None)
}

fn extract_original_document_id(after_marker: &[u8]) -> Option<String> {
    // Try element form: <xmpMM:OriginalDocumentID>VALUE</xmpMM:OriginalDocumentID>
    if let Some(gt_pos) = after_marker.iter().position(|&b| b == b'>') {
        let value_start = gt_pos + 1;
        if let Some(end_pos) = after_marker[value_start..].iter().position(|&b| b == b'<') {
            let raw = &after_marker[value_start..value_start + end_pos];
            if let Ok(s) = String::from_utf8(raw.to_vec()) {
                let trimmed = s.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_string());
                }
            }
        }
    }

    // Fallback: attribute form OriginalDocumentID="VALUE"
    if let Some(eq_pos) = after_marker.iter().position(|&b| b == b'=') {
        let rest = &after_marker[eq_pos + 1..];
        if let Some(first_quote) = rest.iter().position(|&b| b == b'"') {
            let rest_after_quote = &rest[first_quote + 1..];
            if let Some(second_quote) = rest_after_quote.iter().position(|&b| b == b'"') {
                let raw = &rest_after_quote[..second_quote];
                if let Ok(s) = String::from_utf8(raw.to_vec()) {
                    let trimmed = s.trim();
                    if !trimmed.is_empty() {
                        return Some(trimmed.to_string());
                    }
                }
            }
        }
    }

    None
}

fn read_exact_allow_short<R: Read>(r: &mut R, buf: &mut [u8]) -> Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match r.read(&mut buf[filled..])? {
            0 => break,
            n => filled += n,
        }
    }
    Ok(filled)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    use bytes::Bytes;
    use img_parts::jpeg::{Jpeg, JpegSegment, markers};
    use ultrahdr::{
        Codec, ColorAspects, ColorGamut, ColorRange, ColorTransfer, Encoder, ImageLabel,
        PixelFormat, RawImage,
    };

    fn make_temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "ultrahdr-bake-detect-{label}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    /// Generate a valid plain SDR JPEG (no gain map) with optional XMP OriginalDocumentID.
    fn make_sdr_jpeg(original_doc_id: Option<&str>) -> Vec<u8> {
        let aspects = ColorAspects::new(ColorGamut::DisplayP3, ColorTransfer::Pq, ColorRange::Full);
        let mut hdr = RawImage::new(PixelFormat::Rgba1010102, 8, 8, aspects).expect("raw hdr");
        hdr.data_mut().expect("packed").fill(0x55);

        let mut enc = Encoder::new().expect("encoder");
        enc.set_raw_image(ImageLabel::Hdr, &hdr).expect("set hdr");
        enc.set_quality(ImageLabel::Hdr, 90).expect("quality");
        enc.set_output_format(Codec::Jpeg).expect("codec");
        enc.encode().expect("encode");
        let uhdr_bytes = enc.encoded_stream().expect("stream").bytes().to_vec();

        let mut dec = Decoder::new().expect("decoder");
        dec.set_image(&CompressedImage::new(uhdr_bytes.as_slice()))
            .expect("set img");
        let probed = dec.probe().expect("probe");
        let base_bytes = probed
            .base_image()
            .expect("base_image")
            .expect("some base")
            .bytes()
            .to_vec();

        let mut jpeg = Jpeg::from_bytes(Bytes::from(base_bytes)).expect("parse jpeg");
        // Strip existing APP1/APP2 segments so this is a clean plain SDR JPEG.
        jpeg.segments_mut()
            .retain(|s| s.marker() != markers::APP1 && s.marker() != markers::APP2);

        if let Some(doc_id) = original_doc_id {
            let mut xmp_payload = b"http://ns.adobe.com/xap/1.0/\0".to_vec();
            let xml = format!(
                "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\">\
                 <rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\
                 <rdf:Description xmlns:xmpMM=\"http://ns.adobe.com/xap/1.0/mm/\" \
                 xmpMM:OriginalDocumentID=\"{doc_id}\"/>\
                 </rdf:RDF></x:xmpmeta>"
            );
            xmp_payload.extend_from_slice(xml.as_bytes());
            jpeg.segments_mut().insert(
                0,
                JpegSegment::new_with_contents(markers::APP1, Bytes::from(xmp_payload)),
            );
        }

        jpeg.encoder().bytes().to_vec()
    }

    fn make_hdr_png(original_doc_id: Option<&str>) -> Vec<u8> {
        let mut linear = Vec::with_capacity(8 * 8 * 3);
        for i in 0..64 {
            let v = if i < 32 { 0.5 } else { 4.0 };
            linear.extend_from_slice(&[v, v, v]);
        }
        ultrahdr_hdr_io::encode_hdr_png_pq(8, 8, HdrGamut::Bt2020, &linear, original_doc_id)
            .expect("encode hdr png")
    }

    fn make_sdr_png() -> Vec<u8> {
        // Minimal 1x1 8-bit RGB sRGB PNG (no cICP HDR transfer).
        // Encode a 16-bit PQ PNG and strip cICP? Simpler: construct valid 1x1 PNG bytes directly.
        let mut hdr = make_hdr_png(None);
        // Strip the cICP chunk so inspect_hdr_bytes treats it as sRGB (is_hdr == false).
        let mut out = Vec::with_capacity(hdr.len());
        out.extend_from_slice(&hdr[..8]);
        let mut pos = 8;
        while pos + 12 <= hdr.len() {
            let len =
                u32::from_be_bytes([hdr[pos], hdr[pos + 1], hdr[pos + 2], hdr[pos + 3]]) as usize;
            let chunk_type = &hdr[pos + 4..pos + 8];
            let total = 12 + len;
            if chunk_type != b"cICP" {
                out.extend_from_slice(&hdr[pos..pos + total]);
            }
            pos += total;
        }
        hdr.clear();
        out
    }

    #[test]
    fn auto_detect_pairs_jpeg_and_pq_png_in_either_order() {
        let dir = make_temp_dir("order");
        let sdr_path = dir.join("photo.jpg");
        let hdr_path = dir.join("photo-hdr.png");
        fs::write(&sdr_path, make_sdr_jpeg(None)).unwrap();
        fs::write(&hdr_path, make_hdr_png(None)).unwrap();

        let pair_a = auto_detect_pair(&sdr_path, &hdr_path).unwrap();
        assert_eq!(pair_a.hdr, hdr_path);
        assert_eq!(pair_a.sdr, sdr_path);

        let pair_b = auto_detect_pair(&hdr_path, &sdr_path).unwrap();
        assert_eq!(pair_b.hdr, hdr_path);
        assert_eq!(pair_b.sdr, sdr_path);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn auto_detect_rejects_sdr_png_as_sdr_base() {
        let dir = make_temp_dir("sdr-png");
        let sdr_png = dir.join("photo.png");
        let hdr_png = dir.join("photo-hdr.png");
        fs::write(&sdr_png, make_sdr_png()).unwrap();
        fs::write(&hdr_png, make_hdr_png(None)).unwrap();

        let err = auto_detect_pair(&sdr_png, &hdr_png).unwrap_err();
        assert!(
            err.to_string().contains("must be a JPEG"),
            "unexpected error: {err}"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_by_original_id_pairs_jpeg_and_png_across_extensions() {
        let dir = make_temp_dir("xmp-cross-ext");
        let sdr_path = dir.join("export_sdr.jpg");
        let hdr_path = dir.join("completely_different_name.png");
        fs::write(&sdr_path, make_sdr_jpeg(Some("UUID-PAIR-42"))).unwrap();
        fs::write(&hdr_path, make_hdr_png(Some("UUID-PAIR-42"))).unwrap();

        // Seed from SDR JPEG.
        let pair_from_jpg = resolve_by_original_id(&sdr_path).unwrap();
        assert_eq!(pair_from_jpg.hdr, hdr_path);
        assert_eq!(pair_from_jpg.sdr, sdr_path);

        // Seed from HDR PNG.
        let pair_from_png = resolve_by_original_id(&hdr_path).unwrap();
        assert_eq!(pair_from_png.hdr, hdr_path);
        assert_eq!(pair_from_png.sdr, sdr_path);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_by_stem_pairs_without_xmp_and_strips_suffixes() {
        for suffix in ["-hdr", "_hdr", "-pq", "-hlg", "-2", ""] {
            let dir = make_temp_dir(&format!("stem-{}", suffix.trim_start_matches(['-', '_'])));
            let sdr_path = dir.join("DSC01234.jpg");
            let hdr_path = dir.join(format!("DSC01234{suffix}.png"));
            fs::write(&sdr_path, make_sdr_jpeg(None)).unwrap();
            fs::write(&hdr_path, make_hdr_png(None)).unwrap();

            // Seed from SDR JPEG.
            let pair_from_jpg = resolve_by_original_id(&sdr_path).unwrap();
            assert_eq!(pair_from_jpg.hdr, hdr_path);
            assert_eq!(pair_from_jpg.sdr, sdr_path);

            // Seed from HDR PNG.
            let pair_from_png = resolve_by_original_id(&hdr_path).unwrap();
            assert_eq!(pair_from_png.hdr, hdr_path);
            assert_eq!(pair_from_png.sdr, sdr_path);

            let _ = fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn resolve_falls_back_to_stem_when_only_jpeg_has_xmp() {
        let dir = make_temp_dir("stem-fallback");
        let sdr_path = dir.join("sunset.jpg");
        let hdr_path = dir.join("sunset-pq.png");
        fs::write(&sdr_path, make_sdr_jpeg(Some("ONLY-ON-JPEG"))).unwrap();
        fs::write(&hdr_path, make_hdr_png(None)).unwrap();

        let pair = resolve_by_original_id(&sdr_path).unwrap();
        assert_eq!(pair.hdr, hdr_path);
        assert_eq!(pair.sdr, sdr_path);

        let _ = fs::remove_dir_all(&dir);
    }
}
