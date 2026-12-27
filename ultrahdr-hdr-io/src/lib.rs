//! Pure-Rust HDR image probing and linear-light decoding for UltraHDR workflows.
//!
//! Supports 16-bit/8-bit PNG (PQ / HLG / Linear via `cICP` or `iCCP`) and JPEG XL
//! (`.jxl`, PQ / HLG / Linear via JXL `ColourEncoding` or embedded ICC), as well as
//! XMP `OriginalDocumentID` extraction for automatic SDR+HDR pairing across CLI,
//! desktop GUI, and WebAssembly.

use std::borrow::Cow;
use std::io::{Cursor, Read};

use anyhow::{Context, Result, bail, ensure};
use flate2::read::ZlibDecoder;
use jxl_oxide::color::{ColourEncoding, Primaries, TransferFunction};
use jxl_oxide::{JxlImage, PixelFormat as JxlPixelFormat};

/// Reference SDR diffuse white luminance in nits (ITU-R BT.2408 / libultrahdr).
pub const SDR_WHITE_NITS: f32 = 203.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HdrContainer {
    Png,
    Jxl,
}

impl HdrContainer {
    pub fn short_label(self) -> &'static str {
        match self {
            Self::Png => "PNG",
            Self::Jxl => "JXL",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HdrGamut {
    Bt709,
    DisplayP3,
    Bt2020,
}

impl HdrGamut {
    pub fn short_label(self) -> &'static str {
        match self {
            Self::Bt709 => "sRGB",
            Self::DisplayP3 => "P3",
            Self::Bt2020 => "Rec.2020",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HdrTransfer {
    Pq,
    Hlg,
    Linear,
    Srgb,
}

impl HdrTransfer {
    pub fn short_label(self) -> &'static str {
        match self {
            Self::Pq => "PQ",
            Self::Hlg => "HLG",
            Self::Linear => "Linear",
            Self::Srgb => "sRGB",
        }
    }

    pub fn is_hdr(self) -> bool {
        matches!(self, Self::Pq | Self::Hlg | Self::Linear)
    }
}

/// Fast header-only summary of a PNG or JXL image.
#[derive(Debug, Clone)]
pub struct HdrImageSummary {
    pub container: HdrContainer,
    pub width: u32,
    pub height: u32,
    pub bit_depth: u8,
    pub gamut: HdrGamut,
    pub transfer: HdrTransfer,
    pub is_hdr: bool,
    /// Nominal or signaled target peak brightness in nits.
    pub nominal_peak_nits: f32,
    pub original_doc_id: Option<String>,
    pub file_size: usize,
}

/// Fully decoded linear-light RGB image normalized so `1.0 == SDR_WHITE_NITS` (203 nits).
#[derive(Debug, Clone)]
pub struct DecodedHdrImage {
    pub container: HdrContainer,
    pub width: u32,
    pub height: u32,
    pub gamut: HdrGamut,
    pub transfer: HdrTransfer,
    /// Tightly packed interleaved linear RGB (`width * height * 3`), relative to 203 nits.
    pub linear_rgb: Vec<f32>,
    /// Actual peak brightness in nits observed in the decoded frame (clamped >= 203.0).
    pub measured_peak_nits: f32,
}

/// Detect whether `bytes` starts with a PNG or JPEG XL signature (naked codestream or ISOBMFF container).
pub fn detect_container(bytes: &[u8]) -> Option<HdrContainer> {
    if bytes.len() >= 8 && &bytes[..8] == b"\x89PNG\r\n\x1a\n" {
        return Some(HdrContainer::Png);
    }
    if bytes.len() >= 2 && bytes[0] == 0xFF && bytes[1] == 0x0A {
        return Some(HdrContainer::Jxl);
    }
    if bytes.len() >= 12 && &bytes[..12] == b"\x00\x00\x00\x0CJXL \x0D\x0A\x87\x0A" {
        return Some(HdrContainer::Jxl);
    }
    None
}

/// Returns true if a file path has a `.png` or `.jxl` extension (case-insensitive).
pub fn is_hdr_image_extension(ext: &str) -> bool {
    ext.eq_ignore_ascii_case("png") || ext.eq_ignore_ascii_case("jxl")
}

/// Inspect a PNG or JXL byte slice without decoding full pixel data.
pub fn inspect_hdr_bytes(bytes: &[u8]) -> Result<HdrImageSummary> {
    match detect_container(bytes) {
        Some(HdrContainer::Png) => inspect_png_bytes(bytes),
        Some(HdrContainer::Jxl) => inspect_jxl_bytes(bytes),
        None => bail!("Not a recognized PNG or JPEG XL image"),
    }
}

/// Decode a PNG or JXL HDR image into linear-light RGB (`1.0 == 203 nits`).
pub fn decode_hdr_linear(bytes: &[u8]) -> Result<DecodedHdrImage> {
    match detect_container(bytes) {
        Some(HdrContainer::Png) => decode_png_linear(bytes),
        Some(HdrContainer::Jxl) => decode_jxl_linear(bytes),
        None => bail!("Not a recognized PNG or JPEG XL image"),
    }
}

// ---------------------------------------------------------------------------
// Transfer functions (matching ITU-R BT.2100 & libultrahdr/lib/src/gainmapmath.cpp)
// ---------------------------------------------------------------------------

const PQ_M1: f32 = 2610.0 / 16384.0;
const PQ_M2: f32 = 2523.0 / 4096.0 * 128.0;
const PQ_C1: f32 = 3424.0 / 4096.0;
const PQ_C2: f32 = 2413.0 / 4096.0 * 32.0;
const PQ_C3: f32 = 2392.0 / 4096.0 * 32.0;

/// SMPTE ST 2084 PQ EOTF: maps `[0, 1]` PQ signal to linear light relative to `SDR_WHITE_NITS` (203 nits).
#[inline]
pub fn pq_to_linear_rel(v: f32) -> f32 {
    let n = v.clamp(0.0, 1.0);
    if n == 0.0 {
        return 0.0;
    }
    let np = n.powf(1.0 / PQ_M2);
    let num = (np - PQ_C1).max(0.0);
    let den = (PQ_C2 - PQ_C3 * np).max(1e-7);
    let l_norm = (num / den).powf(1.0 / PQ_M1);
    l_norm * (10_000.0 / SDR_WHITE_NITS)
}

/// Inverse SMPTE ST 2084 PQ OETF: maps linear light relative to `SDR_WHITE_NITS` (203 nits) to `[0, 1]`.
#[inline]
pub fn linear_rel_to_pq(rel: f32) -> f32 {
    let l_norm = (rel.max(0.0) * (SDR_WHITE_NITS / 10_000.0)).clamp(0.0, 1.0);
    if l_norm == 0.0 {
        return 0.0;
    }
    let y = l_norm.powf(PQ_M1);
    ((PQ_C1 + PQ_C2 * y) / (1.0 + PQ_C3 * y)).powf(PQ_M2)
}

const HLG_A: f32 = 0.17883277;
const HLG_B: f32 = 1.0 - 4.0 * HLG_A;
const HLG_C: f32 = 0.559_910_7;

#[inline]
fn hlg_inv_oetf(v: f32) -> f32 {
    let e = v.clamp(0.0, 1.0);
    if e <= 0.5 {
        (e * e) / 3.0
    } else {
        (((e - HLG_C) / HLG_A).exp() + HLG_B) / 12.0
    }
}

#[inline]
fn gamut_luma_weights(gamut: HdrGamut) -> [f32; 3] {
    match gamut {
        HdrGamut::Bt709 => [0.212639, 0.715169, 0.072192],
        HdrGamut::DisplayP3 => [0.2289746, 0.6917385, 0.0792869],
        HdrGamut::Bt2020 => [0.2627, 0.677998, 0.059302],
    }
}

/// ITU-R BT.2100 HLG EOTF (1000 nit reference display, gamma = 1.2) -> linear light relative to 203 nits.
#[inline]
pub fn hlg_rgb_to_linear_rel(r: f32, g: f32, b: f32, gamut: HdrGamut) -> [f32; 3] {
    let er = hlg_inv_oetf(r);
    let eg = hlg_inv_oetf(g);
    let eb = hlg_inv_oetf(b);
    let [wr, wg, wb] = gamut_luma_weights(gamut);
    let ys = (wr * er + wg * eg + wb * eb).max(0.0);
    let ootf_gain = if ys > 0.0 { ys.powf(0.2) } else { 0.0 };
    let scale = (1000.0 / SDR_WHITE_NITS) * ootf_gain;
    [er * scale, eg * scale, eb * scale]
}

#[inline]
pub fn srgb_to_linear(v: f32) -> f32 {
    let c = v.clamp(0.0, 1.0);
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

// ---------------------------------------------------------------------------
// XMP & ICC helpers
// ---------------------------------------------------------------------------

/// Extract `xmpMM:OriginalDocumentID` (attribute or element form) from an XMP XML string.
pub fn extract_original_document_id_from_xmp(xmp: &str) -> Option<String> {
    for needle in [
        "xmpMM:OriginalDocumentID=\"",
        "xmpMM:OriginalDocumentID='",
        "OriginalDocumentID=\"",
        "OriginalDocumentID='",
    ] {
        if let Some(pos) = xmp.find(needle) {
            let quote = needle.as_bytes()[needle.len() - 1] as char;
            let rest = &xmp[pos + needle.len()..];
            if let Some(end) = rest.find(quote) {
                let val = rest[..end].trim();
                if !val.is_empty() {
                    return Some(val.to_string());
                }
            }
        }
    }
    for (open, close) in [
        ("<xmpMM:OriginalDocumentID>", "</xmpMM:OriginalDocumentID>"),
        ("<OriginalDocumentID>", "</OriginalDocumentID>"),
    ] {
        if let Some(pos) = xmp.find(open) {
            let rest = &xmp[pos + open.len()..];
            if let Some(end) = rest.find(close) {
                let val = rest[..end].trim();
                if !val.is_empty() {
                    return Some(val.to_string());
                }
            }
        }
    }
    None
}

fn infer_color_from_icc(icc: &[u8]) -> (Option<HdrGamut>, Option<HdrTransfer>) {
    // Check ASCII/UTF-16BE tokens embedded in ICC description tags (darktable, LittleCMS, Apple, Adobe).
    let lower_ascii: String = icc
        .iter()
        .filter(|&&b| (0x20..=0x7E).contains(&b))
        .map(|&b| (b as char).to_ascii_lowercase())
        .collect();

    let gamut = if lower_ascii.contains("2020") || lower_ascii.contains("2100") {
        Some(HdrGamut::Bt2020)
    } else if lower_ascii.contains("display p3")
        || lower_ascii.contains("displayp3")
        || lower_ascii.contains("dci-p3")
        || lower_ascii.contains("p3d65")
        || lower_ascii.contains("p3-d65")
        || lower_ascii.contains("apple p3")
    {
        Some(HdrGamut::DisplayP3)
    } else if lower_ascii.contains("srgb")
        || lower_ascii.contains("rec709")
        || lower_ascii.contains("rec.709")
        || lower_ascii.contains("bt709")
        || lower_ascii.contains("bt.709")
    {
        Some(HdrGamut::Bt709)
    } else {
        None
    };

    let transfer = if lower_ascii.contains("2084")
        || lower_ascii.contains("st2084")
        || lower_ascii.contains("pq")
    {
        Some(HdrTransfer::Pq)
    } else if lower_ascii.contains("hlg") || lower_ascii.contains("std-b67") {
        Some(HdrTransfer::Hlg)
    } else if lower_ascii.contains("linear") {
        Some(HdrTransfer::Linear)
    } else if lower_ascii.contains("srgb") {
        Some(HdrTransfer::Srgb)
    } else {
        None
    };

    (gamut, transfer)
}

fn cicp_to_gamut_transfer(primaries: u8, transfer: u8) -> (Option<HdrGamut>, Option<HdrTransfer>) {
    let g = match primaries {
        1 => Some(HdrGamut::Bt709),
        9 => Some(HdrGamut::Bt2020),
        11 | 12 => Some(HdrGamut::DisplayP3),
        _ => None,
    };
    let t = match transfer {
        16 => Some(HdrTransfer::Pq),
        18 => Some(HdrTransfer::Hlg),
        8 => Some(HdrTransfer::Linear),
        1 | 13 => Some(HdrTransfer::Srgb),
        _ => None,
    };
    (g, t)
}

// ---------------------------------------------------------------------------
// PNG probing & decoding
// ---------------------------------------------------------------------------

fn extract_png_xmp_doc_id(info: &png::Info<'_>, raw_bytes: &[u8]) -> Option<String> {
    for chunk in &info.utf8_text {
        if chunk.keyword.eq_ignore_ascii_case("XML:com.adobe.xmp")
            || chunk.keyword.to_ascii_lowercase().contains("xmp")
        {
            let text = chunk.get_text().ok();
            if let Some(s) = text
                && let Some(id) = extract_original_document_id_from_xmp(&s)
            {
                return Some(id);
            }
        }
    }
    // Fallback: scan uncompressed iTXt/tEXt chunks directly in case of non-standard keyword.
    scan_raw_bytes_for_xmp_doc_id(raw_bytes)
}

fn scan_raw_bytes_for_xmp_doc_id(bytes: &[u8]) -> Option<String> {
    // Only scan header/metadata regions (first 512 KB and last 256 KB) to stay fast on huge files.
    let head = &bytes[..bytes.len().min(512 * 1024)];
    if let Some(id) = find_xmp_doc_id_in_slice(head) {
        return Some(id);
    }
    if bytes.len() > 512 * 1024 {
        let tail_start = bytes.len().saturating_sub(256 * 1024);
        if let Some(id) = find_xmp_doc_id_in_slice(&bytes[tail_start..]) {
            return Some(id);
        }
    }
    None
}

fn find_xmp_doc_id_in_slice(slice: &[u8]) -> Option<String> {
    let needle = b"OriginalDocumentID";
    let pos = slice.windows(needle.len()).position(|w| w == needle)?;
    let start = pos.saturating_sub(32);
    let end = (pos + 256).min(slice.len());
    let text = String::from_utf8_lossy(&slice[start..end]);
    extract_original_document_id_from_xmp(&text)
}

fn png_color_and_peak(info: &png::Info<'_>) -> (HdrGamut, HdrTransfer, f32) {
    let mut gamut = None;
    let mut transfer = None;

    if let Some(cicp) = info.coding_independent_code_points {
        let (g, t) = cicp_to_gamut_transfer(cicp.color_primaries, cicp.transfer_function);
        gamut = gamut.or(g);
        transfer = transfer.or(t);
    }

    if (gamut.is_none() || transfer.is_none())
        && let Some(icc) = info.icc_profile.as_deref()
    {
        let (g, t) = infer_color_from_icc(icc);
        gamut = gamut.or(g);
        transfer = transfer.or(t);
    }

    // Also inspect raw iCCP chunk name if embedded ICC profile was compressed/minimal.
    let gamut = gamut.unwrap_or(
        if matches!(transfer, Some(HdrTransfer::Pq | HdrTransfer::Hlg)) {
            HdrGamut::Bt2020
        } else {
            HdrGamut::Bt709
        },
    );
    let transfer = transfer.unwrap_or(HdrTransfer::Srgb);

    // cLLI max_content_light_level is stored in 0.0001 cd/m^2 units per PNG 3rd edition.
    let clli_nits = info
        .content_light_level
        .map(|c| c.max_content_light_level as f32 / 10_000.0)
        .filter(|&v| v > SDR_WHITE_NITS);

    let nominal_peak = clli_nits.unwrap_or(match transfer {
        HdrTransfer::Pq => 1600.0,
        HdrTransfer::Hlg => 1000.0,
        HdrTransfer::Linear => 1600.0,
        HdrTransfer::Srgb => SDR_WHITE_NITS,
    });

    (gamut, transfer, nominal_peak)
}

fn inspect_png_bytes(bytes: &[u8]) -> Result<HdrImageSummary> {
    let mut dec = png::Decoder::new(Cursor::new(bytes));
    dec.set_limits(png::Limits {
        bytes: 1024 * 1024 * 1024,
    });
    let reader = dec
        .read_info()
        .context("Failed to read PNG header metadata")?;
    let info = reader.info();
    let (gamut, transfer, nominal_peak_nits) = png_color_and_peak(info);
    let bit_depth = info.bit_depth as u8;
    let original_doc_id = extract_png_xmp_doc_id(info, bytes);

    Ok(HdrImageSummary {
        container: HdrContainer::Png,
        width: info.width,
        height: info.height,
        bit_depth,
        gamut,
        transfer,
        is_hdr: transfer.is_hdr(),
        nominal_peak_nits,
        original_doc_id,
        file_size: bytes.len(),
    })
}

fn decode_png_linear(bytes: &[u8]) -> Result<DecodedHdrImage> {
    let mut dec = png::Decoder::new(Cursor::new(bytes));
    dec.set_limits(png::Limits {
        bytes: 1024 * 1024 * 1024,
    });
    // Preserve 16-bit depth! Only expand indexed/sub-byte formats.
    dec.set_transformations(png::Transformations::EXPAND);
    let mut reader = dec.read_info().context("Failed to read PNG info")?;
    let info = reader.info();
    let (gamut, transfer, _) = png_color_and_peak(info);

    let buf_size = reader
        .output_buffer_size()
        .context("PNG output buffer size overflow")?;
    let mut raw = vec![0u8; buf_size];
    let out_info = reader
        .next_frame(&mut raw)
        .context("Failed to decode PNG frame")?;
    let data = &raw[..out_info.buffer_size()];
    let w = out_info.width;
    let h = out_info.height;
    let pixel_count = (w as usize) * (h as usize);

    let channels: usize = match out_info.color_type {
        png::ColorType::Rgb => 3,
        png::ColorType::Rgba => 4,
        png::ColorType::Grayscale => 1,
        png::ColorType::GrayscaleAlpha => 2,
        other => bail!("Unsupported PNG color type after EXPAND: {other:?}"),
    };

    let mut linear_rgb = vec![0.0f32; pixel_count * 3];
    let mut max_lin = 1.0f32;

    match out_info.bit_depth {
        png::BitDepth::Sixteen => {
            ensure!(
                data.len() >= pixel_count * channels * 2,
                "Truncated 16-bit PNG pixel buffer"
            );
            let inv = 1.0 / 65535.0;
            for i in 0..pixel_count {
                let base = i * channels * 2;
                let (r_n, g_n, b_n) = if channels >= 3 {
                    let r = u16::from_be_bytes([data[base], data[base + 1]]) as f32 * inv;
                    let g = u16::from_be_bytes([data[base + 2], data[base + 3]]) as f32 * inv;
                    let b = u16::from_be_bytes([data[base + 4], data[base + 5]]) as f32 * inv;
                    (r, g, b)
                } else {
                    let y = u16::from_be_bytes([data[base], data[base + 1]]) as f32 * inv;
                    (y, y, y)
                };
                let [lr, lg, lb] = signal_to_linear_rel(r_n, g_n, b_n, transfer, gamut);
                let dst = i * 3;
                linear_rgb[dst] = lr;
                linear_rgb[dst + 1] = lg;
                linear_rgb[dst + 2] = lb;
                max_lin = max_lin.max(lr).max(lg).max(lb);
            }
        }
        png::BitDepth::Eight => {
            ensure!(
                data.len() >= pixel_count * channels,
                "Truncated 8-bit PNG pixel buffer"
            );
            let inv = 1.0 / 255.0;
            for i in 0..pixel_count {
                let base = i * channels;
                let (r_n, g_n, b_n) = if channels >= 3 {
                    (
                        data[base] as f32 * inv,
                        data[base + 1] as f32 * inv,
                        data[base + 2] as f32 * inv,
                    )
                } else {
                    let y = data[base] as f32 * inv;
                    (y, y, y)
                };
                let [lr, lg, lb] = signal_to_linear_rel(r_n, g_n, b_n, transfer, gamut);
                let dst = i * 3;
                linear_rgb[dst] = lr;
                linear_rgb[dst + 1] = lg;
                linear_rgb[dst + 2] = lb;
                max_lin = max_lin.max(lr).max(lg).max(lb);
            }
        }
        other => bail!("Unsupported PNG bit depth after EXPAND: {other:?}"),
    }

    Ok(DecodedHdrImage {
        container: HdrContainer::Png,
        width: w,
        height: h,
        gamut,
        transfer,
        linear_rgb,
        measured_peak_nits: (max_lin * SDR_WHITE_NITS).clamp(SDR_WHITE_NITS, 10_000.0),
    })
}

#[inline]
fn signal_to_linear_rel(
    r: f32,
    g: f32,
    b: f32,
    transfer: HdrTransfer,
    gamut: HdrGamut,
) -> [f32; 3] {
    match transfer {
        HdrTransfer::Pq => [
            pq_to_linear_rel(r),
            pq_to_linear_rel(g),
            pq_to_linear_rel(b),
        ],
        HdrTransfer::Hlg => hlg_rgb_to_linear_rel(r, g, b, gamut),
        HdrTransfer::Linear => [r.max(0.0), g.max(0.0), b.max(0.0)],
        HdrTransfer::Srgb => [srgb_to_linear(r), srgb_to_linear(g), srgb_to_linear(b)],
    }
}

// ---------------------------------------------------------------------------
// JPEG XL probing & decoding
// ---------------------------------------------------------------------------

fn jxl_color_and_peak(image: &JxlImage) -> (HdrGamut, HdrTransfer, f32) {
    let meta = &image.image_header().metadata;
    let (mut gamut, mut transfer) = match &meta.colour_encoding {
        ColourEncoding::Enum(enc) => {
            let g = match enc.primaries {
                Primaries::Bt2100 => Some(HdrGamut::Bt2020),
                Primaries::P3 => Some(HdrGamut::DisplayP3),
                Primaries::Srgb => Some(HdrGamut::Bt709),
                Primaries::Custom { .. } => None,
            };
            let t = match enc.tf {
                TransferFunction::Pq => Some(HdrTransfer::Pq),
                TransferFunction::Hlg => Some(HdrTransfer::Hlg),
                TransferFunction::Linear => Some(HdrTransfer::Linear),
                TransferFunction::Srgb | TransferFunction::Bt709 => Some(HdrTransfer::Srgb),
                _ => None,
            };
            (g, t)
        }
        ColourEncoding::IccProfile(_) => (None, None),
    };

    if (gamut.is_none() || transfer.is_none())
        && let Some(icc) = image.original_icc()
    {
        let (g, t) = infer_color_from_icc(icc);
        gamut = gamut.or(g);
        transfer = transfer.or(t);
    }

    let transfer = transfer.unwrap_or(HdrTransfer::Srgb);
    let gamut = gamut.unwrap_or_else(|| {
        if transfer.is_hdr() {
            HdrGamut::Bt2020
        } else {
            HdrGamut::Bt709
        }
    });

    let target = meta.tone_mapping.intensity_target;
    let nominal_peak = if target > SDR_WHITE_NITS && target <= 10_000.0 && target != 255.0 {
        target
    } else {
        match transfer {
            HdrTransfer::Pq => 1600.0,
            HdrTransfer::Hlg => 1000.0,
            HdrTransfer::Linear => 1600.0,
            HdrTransfer::Srgb => SDR_WHITE_NITS,
        }
    };

    (gamut, transfer, nominal_peak)
}

fn extract_jxl_xmp_doc_id(bytes: &[u8]) -> Option<String> {
    // Walk ISOBMFF top-level boxes looking for uncompressed `xml ` or brotli-compressed `brob` (`xml `).
    if bytes.len() >= 12 && &bytes[..12] == b"\x00\x00\x00\x0CJXL \x0D\x0A\x87\x0A" {
        let mut pos = 0usize;
        while pos + 8 <= bytes.len() {
            let size32 =
                u32::from_be_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]])
                    as u64;
            let box_type = &bytes[pos + 4..pos + 8];
            let (header_len, total_len) = if size32 == 1 {
                if pos + 16 > bytes.len() {
                    break;
                }
                let size64 = u64::from_be_bytes([
                    bytes[pos + 8],
                    bytes[pos + 9],
                    bytes[pos + 10],
                    bytes[pos + 11],
                    bytes[pos + 12],
                    bytes[pos + 13],
                    bytes[pos + 14],
                    bytes[pos + 15],
                ]);
                (16usize, size64 as usize)
            } else if size32 == 0 {
                (8usize, bytes.len() - pos)
            } else {
                (8usize, size32 as usize)
            };
            if total_len < header_len || pos + total_len > bytes.len() {
                break;
            }
            let payload = &bytes[pos + header_len..pos + total_len];
            if box_type == b"xml " {
                let text = String::from_utf8_lossy(payload);
                if let Some(id) = extract_original_document_id_from_xmp(&text) {
                    return Some(id);
                }
            }
            pos += total_len;
        }
    }
    scan_raw_bytes_for_xmp_doc_id(bytes)
}

fn inspect_jxl_bytes(bytes: &[u8]) -> Result<HdrImageSummary> {
    let image = JxlImage::builder()
        .read(Cursor::new(bytes))
        .map_err(|e| anyhow::anyhow!("Failed to parse JPEG XL header: {e}"))?;
    let (gamut, transfer, nominal_peak_nits) = jxl_color_and_peak(&image);
    let bit_depth = image.image_header().metadata.bit_depth.bits_per_sample() as u8;
    let original_doc_id = extract_jxl_xmp_doc_id(bytes);

    Ok(HdrImageSummary {
        container: HdrContainer::Jxl,
        width: image.width(),
        height: image.height(),
        bit_depth,
        gamut,
        transfer,
        is_hdr: transfer.is_hdr(),
        nominal_peak_nits,
        original_doc_id,
        file_size: bytes.len(),
    })
}

fn decode_jxl_linear(bytes: &[u8]) -> Result<DecodedHdrImage> {
    let image = JxlImage::builder()
        .read(Cursor::new(bytes))
        .map_err(|e| anyhow::anyhow!("Failed to parse JPEG XL image: {e}"))?;
    let (gamut, transfer, _) = jxl_color_and_peak(&image);
    let target_nits = image.image_header().metadata.tone_mapping.intensity_target;

    let render = image
        .render_frame(0)
        .map_err(|e| anyhow::anyhow!("Failed to render JPEG XL frame 0: {e}"))?;
    let fb = render.image_all_channels();
    let w = fb.width() as u32;
    let h = fb.height() as u32;
    let channels = fb.channels();
    let buf = fb.buf();
    let pixel_count = (w as usize) * (h as usize);
    ensure!(
        buf.len() >= pixel_count * channels,
        "Truncated JXL frame buffer"
    );

    let is_gray = matches!(
        image.pixel_format(),
        JxlPixelFormat::Gray | JxlPixelFormat::Graya
    ) || channels < 3;

    let mut linear_rgb = vec![0.0f32; pixel_count * 3];
    let mut max_lin = 1.0f32;

    // For linear-encoded JXL files, detect whether values are normalized to intensity_target
    // (0..=1 with intensity_target > 255) vs scene-referred where 1.0 == SDR white.
    let linear_scale = if transfer == HdrTransfer::Linear {
        let mut raw_max = 0.0f32;
        for &v in buf.iter().step_by(channels.max(1)) {
            if v.is_finite() {
                raw_max = raw_max.max(v);
            }
        }
        if raw_max <= 1.001 && target_nits > 256.0 {
            target_nits / SDR_WHITE_NITS
        } else {
            1.0
        }
    } else {
        1.0
    };

    for i in 0..pixel_count {
        let base = i * channels;
        let (r_n, g_n, b_n) = if is_gray {
            let y = buf[base];
            (y, y, y)
        } else {
            (buf[base], buf[base + 1], buf[base + 2])
        };
        let [mut lr, mut lg, mut lb] = signal_to_linear_rel(r_n, g_n, b_n, transfer, gamut);
        if linear_scale != 1.0 {
            lr *= linear_scale;
            lg *= linear_scale;
            lb *= linear_scale;
        }
        let dst = i * 3;
        linear_rgb[dst] = lr;
        linear_rgb[dst + 1] = lg;
        linear_rgb[dst + 2] = lb;
        max_lin = max_lin.max(lr).max(lg).max(lb);
    }

    Ok(DecodedHdrImage {
        container: HdrContainer::Jxl,
        width: w,
        height: h,
        gamut,
        transfer,
        linear_rgb,
        measured_peak_nits: (max_lin * SDR_WHITE_NITS).clamp(SDR_WHITE_NITS, 10_000.0),
    })
}

// ---------------------------------------------------------------------------
// Pixel packers for libultrahdr (RGBA1010102 PQ) and WebGL2 (RGBA16F linear)
// ---------------------------------------------------------------------------

/// Pack linear-light RGB (`1.0 == 203 nits`) into PQ-encoded `RGBA1010102` bytes
/// (little-endian `u32` words: `R[0..10] | G[10..20] | B[20..30] | A[30..32]`),
/// matching `UHDR_IMG_FMT_32bppRGBA1010102`.
pub fn encode_pq_rgba1010102(decoded: &DecodedHdrImage) -> Vec<u8> {
    let pixel_count = (decoded.width as usize) * (decoded.height as usize);
    let mut out = Vec::with_capacity(pixel_count * 4);
    for px in decoded.linear_rgb.as_chunks::<3>().0 {
        let r = (linear_rel_to_pq(px[0]) * 1023.0)
            .round()
            .clamp(0.0, 1023.0) as u32;
        let g = (linear_rel_to_pq(px[1]) * 1023.0)
            .round()
            .clamp(0.0, 1023.0) as u32;
        let b = (linear_rel_to_pq(px[2]) * 1023.0)
            .round()
            .clamp(0.0, 1023.0) as u32;
        let word = r | (g << 10) | (b << 20) | (3u32 << 30);
        out.extend_from_slice(&word.to_le_bytes());
    }
    out
}

/// Convert IEEE-754 f32 to IEEE-754 binary16 (half-float) bit pattern.
#[inline]
pub fn f32_to_f16_bits(value: f32) -> u16 {
    let bits = value.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xFF) as i32;
    let mant = bits & 0x007F_FFFF;

    if exp == 0xFF {
        // Inf or NaN
        return sign | 0x7C00 | if mant != 0 { 0x0200 } else { 0 };
    }
    let half_exp = exp - 127 + 15;
    if half_exp >= 0x1F {
        return sign | 0x7C00; // Overflow to Inf
    }
    if half_exp <= 0 {
        if half_exp < -10 {
            return sign;
        }
        let m = (mant | 0x0080_0000) >> (1 - half_exp + 13);
        return sign | (m as u16);
    }
    let rounded = mant + 0x0000_1000;
    if rounded >= 0x0080_0000 {
        let next_exp = half_exp + 1;
        if next_exp >= 0x1F {
            return sign | 0x7C00;
        }
        return sign | ((next_exp as u16) << 10);
    }
    sign | ((half_exp as u16) << 10) | ((rounded >> 13) as u16)
}

/// Pack linear-light RGB (`1.0 == 203 nits`) into tightly packed IEEE-754 `RGBA16F` (`u16` quads),
/// ready for zero-conversion upload to WebGL2 `RGBA16F / HALF_FLOAT` or wgpu `Rgba16Float`.
pub fn encode_linear_rgba_f16(decoded: &DecodedHdrImage) -> Vec<u16> {
    let pixel_count = (decoded.width as usize) * (decoded.height as usize);
    let mut out = Vec::with_capacity(pixel_count * 4);
    let one_f16 = f32_to_f16_bits(1.0);
    for px in decoded.linear_rgb.as_chunks::<3>().0 {
        out.push(f32_to_f16_bits(px[0]));
        out.push(f32_to_f16_bits(px[1]));
        out.push(f32_to_f16_bits(px[2]));
        out.push(one_f16);
    }
    out
}

// ---------------------------------------------------------------------------
// Helper to encode a standards-compliant 16-bit PQ PNG (with cICP + optional XMP)
// ---------------------------------------------------------------------------

/// Encode linear-light RGB (`1.0 == 203 nits`) into a 16-bit PNG with standard `cICP`
/// (PQ transfer, selected gamut) and optional XMP `OriginalDocumentID` `iTXt` chunk.
/// Useful for tests and fixture generation.
pub fn encode_hdr_png_pq(
    width: u32,
    height: u32,
    gamut: HdrGamut,
    linear_rgb: &[f32],
    original_doc_id: Option<&str>,
) -> Result<Vec<u8>> {
    ensure!(
        linear_rgb.len() == (width as usize) * (height as usize) * 3,
        "linear_rgb length mismatch"
    );
    let mut bytes = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut bytes, width, height);
        enc.set_color(png::ColorType::Rgb);
        enc.set_depth(png::BitDepth::Sixteen);
        let primaries = match gamut {
            HdrGamut::Bt709 => 1,
            HdrGamut::DisplayP3 => 12,
            HdrGamut::Bt2020 => 9,
        };
        let mut writer = enc.write_header().context("Failed to write PNG header")?;
        // Write standard cICP chunk (ITU-T H.273: primaries, transfer=16 PQ, matrix=0 RGB, full_range=1)
        writer
            .write_chunk(png::chunk::ChunkType(*b"cICP"), &[primaries, 16, 0, 1])
            .context("Failed to write PNG cICP chunk")?;
        if let Some(doc_id) = original_doc_id {
            let xmp = format!(
                "<?xpacket begin=\"\u{feff}\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?>\
                 <x:xmpmeta xmlns:x=\"adobe:ns:meta/\">\
                 <rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\
                 <rdf:Description xmlns:xmpMM=\"http://ns.adobe.com/xap/1.0/mm/\" \
                 xmpMM:OriginalDocumentID=\"{doc_id}\"/>\
                 </rdf:RDF></x:xmpmeta><?xpacket end=\"w\"?>"
            );
            let mut itxt = Vec::new();
            itxt.extend_from_slice(b"XML:com.adobe.xmp\0");
            itxt.push(0); // compression flag = 0 (uncompressed)
            itxt.push(0); // compression method
            itxt.push(0); // language tag terminator
            itxt.push(0); // translated keyword terminator
            itxt.extend_from_slice(xmp.as_bytes());
            writer
                .write_chunk(png::chunk::iTXt, &itxt)
                .context("Failed to write PNG XMP iTXt chunk")?;
        }

        let mut buf16 = Vec::with_capacity(linear_rgb.len() * 2);
        for &v in linear_rgb {
            let q = (linear_rel_to_pq(v) * 65535.0).round().clamp(0.0, 65535.0) as u16;
            buf16.extend_from_slice(&q.to_be_bytes());
        }
        writer
            .write_image_data(&buf16)
            .context("Failed to write 16-bit PNG image data")?;
    }
    Ok(bytes)
}

/// Helper to decompress zlib data if needed by future ICC/chunk parsers.
#[allow(dead_code)]
fn decompress_zlib(data: &[u8]) -> Option<Cow<'_, [u8]>> {
    let mut dec = ZlibDecoder::new(data);
    let mut out = Vec::new();
    dec.read_to_end(&mut out).ok()?;
    Some(Cow::Owned(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pq_round_trip_matches_203_nit_reference() {
        // 1.0 relative == 203 nits; 4.926 relative == 1000 nits
        for &rel in &[0.0f32, 0.18, 1.0, 4.9261, 10.0, 20.0] {
            let pq = linear_rel_to_pq(rel);
            let back = pq_to_linear_rel(pq);
            assert!(
                (back - rel).abs() <= rel * 1e-4 + 1e-4,
                "PQ round-trip mismatch for {rel}: got {back}"
            );
        }
    }

    #[test]
    fn hlg_peak_reaches_1000_nits_relative() {
        let [r, g, b] = hlg_rgb_to_linear_rel(1.0, 1.0, 1.0, HdrGamut::Bt2020);
        let expected = 1000.0 / SDR_WHITE_NITS;
        assert!((r - expected).abs() < 1e-3);
        assert!((g - expected).abs() < 1e-3);
        assert!((b - expected).abs() < 1e-3);
    }

    #[test]
    fn png_16bit_pq_cicp_and_xmp_round_trip() {
        let linear = vec![
            0.0, 0.0, 0.0, // black
            1.0, 1.0, 1.0, // SDR diffuse white (203 nits)
            5.0, 2.5, 1.0, // ~1015 nits warm highlight
            8.0, 8.0, 8.0, // ~1624 nits specular peak
        ];
        let png_bytes =
            encode_hdr_png_pq(2, 2, HdrGamut::Bt2020, &linear, Some("DOC-TEST-12345")).unwrap();
        assert_eq!(detect_container(&png_bytes), Some(HdrContainer::Png));

        let summary = inspect_hdr_bytes(&png_bytes).unwrap();
        assert_eq!(summary.width, 2);
        assert_eq!(summary.height, 2);
        assert_eq!(summary.bit_depth, 16);
        assert_eq!(summary.gamut, HdrGamut::Bt2020);
        assert_eq!(summary.transfer, HdrTransfer::Pq);
        assert!(summary.is_hdr);
        assert_eq!(summary.original_doc_id.as_deref(), Some("DOC-TEST-12345"));

        let decoded = decode_hdr_linear(&png_bytes).unwrap();
        assert_eq!(decoded.width, 2);
        assert_eq!(decoded.height, 2);
        assert!((decoded.measured_peak_nits - 8.0 * SDR_WHITE_NITS).abs() < 3.0);
        for (a, b) in linear.iter().zip(decoded.linear_rgb.iter()) {
            assert!((a - b).abs() < 0.01, "expected {a}, got {b}");
        }

        let pq10 = encode_pq_rgba1010102(&decoded);
        assert_eq!(pq10.len(), 4 * 4);
        let f16 = encode_linear_rgba_f16(&decoded);
        assert_eq!(f16.len(), 4 * 4);
    }

    #[test]
    fn f32_to_f16_common_values() {
        assert_eq!(f32_to_f16_bits(0.0), 0x0000);
        assert_eq!(f32_to_f16_bits(1.0), 0x3C00);
        assert_eq!(f32_to_f16_bits(2.0), 0x4000);
        assert_eq!(f32_to_f16_bits(0.5), 0x3800);
    }
}
