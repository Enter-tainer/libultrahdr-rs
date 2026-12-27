//! Pure-Rust JPEG / UltraHDR (ISO 21496-1 + XMP + MPF) parser and lossless muxer.
//! Mirrors `ultrahdr-browser/src/native/jpeg.ts` and Google `libultrahdr`'s container layout
//! so outputs are interoperable with libultrahdr, Chrome, Android, iOS/macOS, and Lightroom.

use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use anyhow::{Result, bail};
use memchr::memmem;

pub const SDR_WHITE_NITS: f32 = 203.0;
pub const GAIN_OFFSET: f32 = 1e-7;

const XMP_NAMESPACE: &[u8] = b"http://ns.adobe.com/xap/1.0/\0";
const ISO_NAMESPACE: &[u8] = b"urn:iso:std:iso:ts:21496:-1\0";
const ICC_SIGNATURE: &[u8] = b"ICC_PROFILE\0";
const MPF_SIGNATURE: &[u8] = b"MPF\0";
const EXIF_SIGNATURE: &[u8] = b"Exif\0\0";

const XMP_SCAN_LIMIT_BYTES: usize = 256 * 1024;
const XMP_CHUNK_SIZE: usize = 8192;
const XMP_EXTRA_TAIL_BYTES: usize = 16 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorGamut {
    Srgb,
    DisplayP3,
    Bt2020,
}

impl ColorGamut {
    pub fn label(self) -> &'static str {
        match self {
            ColorGamut::Srgb => "BT.709 / sRGB",
            ColorGamut::DisplayP3 => "Display P3",
            ColorGamut::Bt2020 => "BT.2100 / Rec.2020",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            ColorGamut::Srgb => "sRGB",
            ColorGamut::DisplayP3 => "P3",
            ColorGamut::Bt2020 => "BT.2020",
        }
    }
}

impl From<ultrahdr_hdr_io::HdrGamut> for ColorGamut {
    fn from(g: ultrahdr_hdr_io::HdrGamut) -> Self {
        match g {
            ultrahdr_hdr_io::HdrGamut::Bt709 => ColorGamut::Srgb,
            ultrahdr_hdr_io::HdrGamut::DisplayP3 => ColorGamut::DisplayP3,
            ultrahdr_hdr_io::HdrGamut::Bt2020 => ColorGamut::Bt2020,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GainMapMetadata {
    /// Log2 min boost per channel [R, G, B]
    pub gain_map_min: [f32; 3],
    /// Log2 max boost per channel [R, G, B]
    pub gain_map_max: [f32; 3],
    /// Encoding gamma per channel [R, G, B]
    pub gamma: [f32; 3],
    /// Linear SDR offset per channel [R, G, B]
    pub offset_sdr: [f32; 3],
    /// Linear HDR offset per channel [R, G, B]
    pub offset_hdr: [f32; 3],
    /// Log2 base headroom (typically 0.0)
    pub hdr_capacity_min: f32,
    /// Log2 alternate HDR headroom (e.g. log2(peak_nits / 203.0))
    pub hdr_capacity_max: f32,
    /// Whether gain map applies in base color space
    pub use_base_color_space: bool,
    /// True when base image is HDR (unsupported for 8-bit SDR base bake)
    pub backward_direction: bool,
}

impl GainMapMetadata {
    pub fn target_peak_nits(&self) -> f32 {
        self.hdr_capacity_max.exp2() * SDR_WHITE_NITS
    }
}

#[derive(Debug, Clone)]
pub struct JpegSegment<'a> {
    pub marker: u8,
    pub offset: usize,
    pub total_length: usize,
    pub payload: &'a [u8],
}

#[derive(Debug, Clone)]
pub struct ParsedJpegImage<'a> {
    pub start: usize,
    pub end: usize,
    pub sos_offset: Option<usize>,
    pub width: u32,
    pub height: u32,
    pub subsampling: String,
    pub segments: Vec<JpegSegment<'a>>,
    pub exif_payload: Option<&'a [u8]>,
    pub icc_chunks: Vec<&'a [u8]>,
    pub icc_profile: Option<Vec<u8>>,
    pub xmp_strings: Vec<String>,
    pub iso21496_payload: Option<&'a [u8]>,
    pub mpf_payload: Option<&'a [u8]>,
    pub mpf_marker_offset: Option<usize>,
}

#[derive(Debug, Clone)]
pub struct ParsedUltraHdr<'a> {
    pub primary: ParsedJpegImage<'a>,
    pub gain_map: ParsedJpegImage<'a>,
    pub metadata: GainMapMetadata,
    pub primary_bytes: &'a [u8],
    pub gain_map_bytes: &'a [u8],
    pub gamut: Option<ColorGamut>,
}

#[derive(Debug, Clone)]
pub struct GainMapSummary {
    pub width: u32,
    pub height: u32,
    pub size: usize,
    pub subsampling: String,
    pub target_peak_nits: f32,
}

#[derive(Debug, Clone)]
pub struct JpegSummary {
    pub width: u32,
    pub height: u32,
    pub file_size: usize,
    pub primary_size: usize,
    pub subsampling: String,
    pub gamut: Option<ColorGamut>,
    pub gain_map: Option<GainMapSummary>,
}

#[inline]
fn read_u16_be(buf: &[u8], off: usize) -> Option<u16> {
    let b = buf.get(off..off + 2)?;
    Some(u16::from_be_bytes([b[0], b[1]]))
}

#[inline]
fn read_u32_be(buf: &[u8], off: usize) -> Option<u32> {
    let b = buf.get(off..off + 4)?;
    Some(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}

#[inline]
fn read_s32_be(buf: &[u8], off: usize) -> Option<i32> {
    let b = buf.get(off..off + 4)?;
    Some(i32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}

#[inline]
fn read_u16_le(buf: &[u8], off: usize) -> Option<u16> {
    let b = buf.get(off..off + 2)?;
    Some(u16::from_le_bytes([b[0], b[1]]))
}

#[inline]
fn read_u32_le(buf: &[u8], off: usize) -> Option<u32> {
    let b = buf.get(off..off + 4)?;
    Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

/// Parse one JPEG image starting at `start_offset` (must point to `FF D8`).
pub fn parse_jpeg_image(buf: &[u8], start_offset: usize) -> Option<ParsedJpegImage<'_>> {
    if buf.get(start_offset..start_offset + 2)? != [0xFF, 0xD8] {
        return None;
    }

    let mut pos = start_offset + 2;
    let mut sos_offset = None;
    let mut end = buf.len();
    let mut width = 0u32;
    let mut height = 0u32;
    let mut subsampling = String::new();
    let mut segments = Vec::new();
    let mut exif_payload = None;
    let mut icc_chunk_map: Vec<(u8, &[u8])> = Vec::new();
    let mut icc_chunks = Vec::new();
    let mut xmp_strings = Vec::new();
    let mut iso21496_payload = None;
    let mut mpf_payload = None;
    let mut mpf_marker_offset = None;

    while pos + 1 < buf.len() {
        if buf[pos] != 0xFF {
            pos += 1;
            continue;
        }
        let marker_start = pos;
        while pos < buf.len() && buf[pos] == 0xFF {
            pos += 1;
        }
        if pos >= buf.len() {
            break;
        }
        let marker = buf[pos];
        pos += 1;

        if marker == 0xD9 {
            // EOI
            end = pos;
            break;
        }
        if marker == 0x00 || (0xD0..=0xD7).contains(&marker) || marker == 0x01 {
            continue;
        }
        if marker == 0xDA {
            // SOS: record first SOS offset, then scan entropy data up to next marker
            if sos_offset.is_none() {
                sos_offset = Some(marker_start - start_offset);
            }
            let Some(len) = read_u16_be(buf, pos) else {
                break;
            };
            pos = pos.saturating_add(len as usize);
            while pos + 1 < buf.len() {
                if buf[pos] == 0xFF {
                    let next = buf[pos + 1];
                    if next == 0x00 || (0xD0..=0xD7).contains(&next) {
                        pos += 2;
                        continue;
                    }
                    if next == 0xFF {
                        pos += 1;
                        continue;
                    }
                    break;
                }
                pos += 1;
            }
            continue;
        }

        let Some(seg_len) = read_u16_be(buf, pos).map(|v| v as usize) else {
            break;
        };
        if seg_len < 2 || pos + seg_len > buf.len() {
            break;
        }
        let payload = &buf[pos + 2..pos + seg_len];
        let total_length = pos + seg_len - marker_start;

        if sos_offset.is_none() {
            segments.push(JpegSegment {
                marker,
                offset: marker_start - start_offset,
                total_length,
                payload,
            });
        }

        // SOF0..SOF3, SOF5..SOF7, SOF9..SOF11, SOF13..SOF15
        if matches!(
            marker,
            0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF
        ) && payload.len() >= 6
        {
            height = u32::from(u16::from_be_bytes([payload[1], payload[2]]));
            width = u32::from(u16::from_be_bytes([payload[3], payload[4]]));
            let ncomp = payload[5];
            subsampling = if ncomp == 1 {
                "4:0:0".to_string()
            } else if ncomp == 3 && payload.len() >= 15 {
                let h0 = payload[7] >> 4;
                let v0 = payload[7] & 0x0F;
                let h1 = payload[10] >> 4;
                let v1 = payload[10] & 0x0F;
                let h2 = payload[13] >> 4;
                let v2 = payload[13] & 0x0F;
                if h1 == 1 && v1 == 1 && h2 == 1 && v2 == 1 {
                    match (h0, v0) {
                        (1, 1) => "4:4:4".to_string(),
                        (2, 2) => "4:2:0".to_string(),
                        (2, 1) => "4:2:2".to_string(),
                        (1, 2) => "4:4:0".to_string(),
                        _ => format!("{h0}x{v0}"),
                    }
                } else {
                    format!("{h0}x{v0}/{h1}x{v1}/{h2}x{v2}")
                }
            } else {
                format!("{ncomp}ch")
            };
        } else if marker == 0xE1 {
            if payload.starts_with(EXIF_SIGNATURE) && exif_payload.is_none() {
                exif_payload = Some(payload);
            } else if let Some(xmp_bytes) = payload.strip_prefix(XMP_NAMESPACE) {
                xmp_strings.push(String::from_utf8_lossy(xmp_bytes).into_owned());
            }
        } else if marker == 0xE2 {
            if payload.starts_with(ICC_SIGNATURE) && payload.len() > 14 {
                icc_chunks.push(payload);
                icc_chunk_map.push((payload[12], &payload[14..]));
            } else if let Some(iso_bytes) = payload.strip_prefix(ISO_NAMESPACE) {
                iso21496_payload = Some(iso_bytes);
            } else if payload.starts_with(MPF_SIGNATURE) && mpf_payload.is_none() {
                mpf_payload = Some(payload);
                mpf_marker_offset = Some(marker_start - start_offset);
            }
        }

        pos += seg_len;
    }

    let icc_profile = if !icc_chunk_map.is_empty() {
        icc_chunk_map.sort_by_key(|(seq, _)| *seq);
        let mut combined = Vec::new();
        for (_, chunk) in icc_chunk_map {
            combined.extend_from_slice(chunk);
        }
        Some(combined)
    } else {
        None
    };

    Some(ParsedJpegImage {
        start: start_offset,
        end,
        sos_offset,
        width,
        height,
        subsampling,
        segments,
        exif_payload,
        icc_chunks,
        icc_profile,
        xmp_strings,
        iso21496_payload,
        mpf_payload,
        mpf_marker_offset,
    })
}

fn parse_mpf_secondary_offsets(mpf_payload: &[u8], mpf_marker_offset: usize) -> Vec<usize> {
    if !mpf_payload.starts_with(MPF_SIGNATURE) || mpf_payload.len() < 16 {
        return Vec::new();
    }
    let tiff_start = 4usize;
    let tiff_file_base = mpf_marker_offset + 8; // marker(2) + len(2) + "MPF\0"(4)
    let big_endian = mpf_payload[tiff_start..tiff_start + 2] == [0x4D, 0x4D];
    let little_endian = mpf_payload[tiff_start..tiff_start + 2] == [0x49, 0x49];
    if !big_endian && !little_endian {
        return Vec::new();
    }

    let u16_at = |off: usize| -> Option<u16> {
        if big_endian {
            read_u16_be(mpf_payload, off)
        } else {
            read_u16_le(mpf_payload, off)
        }
    };
    let u32_at = |off: usize| -> Option<u32> {
        if big_endian {
            read_u32_be(mpf_payload, off)
        } else {
            read_u32_le(mpf_payload, off)
        }
    };

    let Some(ifd_rel) = u32_at(tiff_start + 4).map(|v| v as usize) else {
        return Vec::new();
    };
    let ifd_pos = tiff_start + ifd_rel;
    let Some(tag_count) = u16_at(ifd_pos).map(|v| v as usize) else {
        return Vec::new();
    };

    let mut mp_entry_offset = None;
    let mut mp_entry_bytes = 0usize;
    for i in 0..tag_count {
        let entry_pos = ifd_pos + 2 + i * 12;
        if entry_pos + 12 > mpf_payload.len() {
            break;
        }
        let Some(tag) = u16_at(entry_pos) else {
            break;
        };
        if tag == 0xB002 {
            let count = u32_at(entry_pos + 4).unwrap_or(0) as usize;
            let val_or_off = u32_at(entry_pos + 8).unwrap_or(0) as usize;
            mp_entry_offset = Some(tiff_start + val_or_off);
            mp_entry_bytes = count;
            break;
        }
    }

    let Some(entry_off) = mp_entry_offset else {
        return Vec::new();
    };
    if mp_entry_bytes < 32 {
        return Vec::new();
    }

    let mut out = Vec::new();
    let num_images = mp_entry_bytes / 16;
    for i in 1..num_images {
        let p = entry_off + i * 16;
        if p + 16 > mpf_payload.len() {
            break;
        }
        let size = u32_at(p + 4).unwrap_or(0);
        let rel_off = u32_at(p + 8).unwrap_or(0) as usize;
        if size > 0 && rel_off > 0 {
            out.push(tiff_file_base + rel_off);
        }
    }
    out
}

/// Decode ISO/TS 21496-1 binary gain map metadata (version 0).
pub fn parse_iso21496_metadata(data: &[u8]) -> Option<GainMapMetadata> {
    if data.len() < 5 {
        return None;
    }
    let min_version = read_u16_be(data, 0)?;
    if min_version != 0 {
        return None;
    }
    let mut pos = 4usize; // skip min_version + writer_version
    let flags = *data.get(pos)?;
    pos += 1;

    let is_multi_channel = (flags & 0x80) != 0;
    let use_base_color_space = (flags & 0x40) != 0;
    let backward_direction = (flags & 0x04) != 0;
    let use_common_denom = (flags & 0x08) != 0;
    let channel_count = if is_multi_channel { 3 } else { 1 };

    let read_u32 = |pos: &mut usize| -> Option<u32> {
        let v = read_u32_be(data, *pos)?;
        *pos += 4;
        Some(v)
    };
    let read_s32 = |pos: &mut usize| -> Option<i32> {
        let v = read_s32_be(data, *pos)?;
        *pos += 4;
        Some(v)
    };

    let mut gain_map_min = [0.0f32; 3];
    let mut gain_map_max = [0.0f32; 3];
    let mut gamma = [1.0f32; 3];
    let mut offset_sdr = [0.0f32; 3];
    let mut offset_hdr = [0.0f32; 3];

    let (hdr_capacity_min, hdr_capacity_max) = if use_common_denom {
        let denom = read_u32(&mut pos)?;
        if denom == 0 {
            return None;
        }
        let d = denom as f64;
        let base_hr = (read_u32(&mut pos)? as f64 / d) as f32;
        let alt_hr = (read_u32(&mut pos)? as f64 / d) as f32;
        for c in 0..channel_count {
            gain_map_min[c] = (read_s32(&mut pos)? as f64 / d) as f32;
            gain_map_max[c] = (read_s32(&mut pos)? as f64 / d) as f32;
            gamma[c] = (read_u32(&mut pos)? as f64 / d) as f32;
            offset_sdr[c] = (read_s32(&mut pos)? as f64 / d) as f32;
            offset_hdr[c] = (read_s32(&mut pos)? as f64 / d) as f32;
        }
        (base_hr, alt_hr)
    } else {
        let base_n = read_u32(&mut pos)?;
        let base_d = read_u32(&mut pos)?;
        let alt_n = read_u32(&mut pos)?;
        let alt_d = read_u32(&mut pos)?;
        if base_d == 0 || alt_d == 0 {
            return None;
        }
        let base_hr = (base_n as f64 / base_d as f64) as f32;
        let alt_hr = (alt_n as f64 / alt_d as f64) as f32;
        for c in 0..channel_count {
            let min_n = read_s32(&mut pos)?;
            let min_d = read_u32(&mut pos)?;
            let max_n = read_s32(&mut pos)?;
            let max_d = read_u32(&mut pos)?;
            let gam_n = read_u32(&mut pos)?;
            let gam_d = read_u32(&mut pos)?;
            let sdr_n = read_s32(&mut pos)?;
            let sdr_d = read_u32(&mut pos)?;
            let hdr_n = read_s32(&mut pos)?;
            let hdr_d = read_u32(&mut pos)?;
            if min_d == 0 || max_d == 0 || gam_d == 0 || sdr_d == 0 || hdr_d == 0 {
                return None;
            }
            gain_map_min[c] = (min_n as f64 / min_d as f64) as f32;
            gain_map_max[c] = (max_n as f64 / max_d as f64) as f32;
            gamma[c] = (gam_n as f64 / gam_d as f64) as f32;
            offset_sdr[c] = (sdr_n as f64 / sdr_d as f64) as f32;
            offset_hdr[c] = (hdr_n as f64 / hdr_d as f64) as f32;
        }
        (base_hr, alt_hr)
    };

    if channel_count == 1 {
        gain_map_min[1] = gain_map_min[0];
        gain_map_min[2] = gain_map_min[0];
        gain_map_max[1] = gain_map_max[0];
        gain_map_max[2] = gain_map_max[0];
        gamma[1] = gamma[0];
        gamma[2] = gamma[0];
        offset_sdr[1] = offset_sdr[0];
        offset_sdr[2] = offset_sdr[0];
        offset_hdr[1] = offset_hdr[0];
        offset_hdr[2] = offset_hdr[0];
    }

    Some(GainMapMetadata {
        gain_map_min,
        gain_map_max,
        gamma,
        offset_sdr,
        offset_hdr,
        hdr_capacity_min,
        hdr_capacity_max,
        use_base_color_space,
        backward_direction,
    })
}

/// Encode ISO/TS 21496-1 binary payload with common denominator `10_000_000`.
pub fn encode_iso21496_metadata(meta: &GainMapMetadata) -> Vec<u8> {
    let all_same = meta.gain_map_min[0] == meta.gain_map_min[1]
        && meta.gain_map_min[0] == meta.gain_map_min[2]
        && meta.gain_map_max[0] == meta.gain_map_max[1]
        && meta.gain_map_max[0] == meta.gain_map_max[2]
        && meta.gamma[0] == meta.gamma[1]
        && meta.gamma[0] == meta.gamma[2]
        && meta.offset_sdr[0] == meta.offset_sdr[1]
        && meta.offset_sdr[0] == meta.offset_sdr[2]
        && meta.offset_hdr[0] == meta.offset_hdr[1]
        && meta.offset_hdr[0] == meta.offset_hdr[2];

    let channel_count = if all_same { 1usize } else { 3usize };
    const DENOM: f64 = 10_000_000.0;
    const DENOM_U32: u32 = 10_000_000;

    let mut flags = 0x08u8; // useCommonDenominator
    if channel_count == 3 {
        flags |= 0x80;
    }
    if meta.use_base_color_space {
        flags |= 0x40;
    }
    if meta.backward_direction {
        flags |= 0x04;
    }

    let mut out = Vec::with_capacity(17 + channel_count * 20);
    out.extend_from_slice(&0u16.to_be_bytes()); // min_version
    out.extend_from_slice(&0u16.to_be_bytes()); // writer_version
    out.push(flags);
    out.extend_from_slice(&DENOM_U32.to_be_bytes());
    out.extend_from_slice(
        &((meta.hdr_capacity_min as f64 * DENOM).round().max(0.0) as u32).to_be_bytes(),
    );
    out.extend_from_slice(
        &((meta.hdr_capacity_max as f64 * DENOM).round().max(0.0) as u32).to_be_bytes(),
    );

    for c in 0..channel_count {
        out.extend_from_slice(
            &((meta.gain_map_min[c] as f64 * DENOM).round() as i32).to_be_bytes(),
        );
        out.extend_from_slice(
            &((meta.gain_map_max[c] as f64 * DENOM).round() as i32).to_be_bytes(),
        );
        out.extend_from_slice(
            &((meta.gamma[c] as f64 * DENOM).round().max(1.0) as u32).to_be_bytes(),
        );
        out.extend_from_slice(&((meta.offset_sdr[c] as f64 * DENOM).round() as i32).to_be_bytes());
        out.extend_from_slice(&((meta.offset_hdr[c] as f64 * DENOM).round() as i32).to_be_bytes());
    }
    out
}

fn find_xmp_attr(xmp: &str, name: &str) -> Option<String> {
    let needle = format!("hdrgm:{name}");
    let mut search = xmp;
    while let Some(pos) = search.find(&needle) {
        let after = &search[pos + needle.len()..];
        let trimmed = after.trim_start();
        if let Some(rest) = trimmed.strip_prefix('=') {
            let rest = rest.trim_start();
            if let Some(val_rest) = rest.strip_prefix('"')
                && let Some(end_q) = val_rest.find('"')
            {
                return Some(val_rest[..end_q].to_string());
            }
        }
        search = after;
    }
    None
}

fn find_xmp_seq_triple(xmp: &str, name: &str) -> Option<[f32; 3]> {
    let open = format!("<hdrgm:{name}");
    let close = format!("</hdrgm:{name}>");
    let start = xmp.find(&open)?;
    let rest = &xmp[start + open.len()..];
    let gt = rest.find('>')?;
    let body_start = &rest[gt + 1..];
    let end = body_start.find(&close)?;
    let body = &body_start[..end];

    let mut vals = Vec::new();
    let mut cursor = body;
    while let Some(li_pos) = cursor.find("<rdf:li") {
        let after_li = &cursor[li_pos + 7..];
        let Some(li_gt) = after_li.find('>') else {
            break;
        };
        let val_start = &after_li[li_gt + 1..];
        let Some(li_end) = val_start.find("</rdf:li>") else {
            break;
        };
        let parsed = val_start[..li_end].trim().parse::<f32>().ok()?;
        if !parsed.is_finite() {
            return None;
        }
        vals.push(parsed);
        cursor = &val_start[li_end + 9..];
    }

    match vals.len() {
        1 => Some([vals[0], vals[0], vals[0]]),
        n if n >= 3 => Some([vals[0], vals[1], vals[2]]),
        _ => None,
    }
}

fn parse_xmp_triple(xmp: &str, name: &str, fallback: f32) -> [f32; 3] {
    if let Some(attr) = find_xmp_attr(xmp, name)
        && let Ok(v) = attr.trim().parse::<f32>()
        && v.is_finite()
    {
        return [v, v, v];
    }
    if let Some(triple) = find_xmp_seq_triple(xmp, name) {
        return triple;
    }
    [fallback, fallback, fallback]
}

/// Parse XMP `hdrgm:` metadata (supports scalar attributes and Lightroom `rdf:Seq` triples).
pub fn parse_xmp_gainmap_metadata(xmp_strings: &[String]) -> Option<GainMapMetadata> {
    for xmp in xmp_strings {
        if !xmp.contains("hdrgm:") && !xmp.contains("hdr-gain-map") {
            continue;
        }
        if !xmp.contains("hdrgm:GainMapMax") || !xmp.contains("hdrgm:HDRCapacityMax") {
            continue;
        }
        let gain_map_max = parse_xmp_triple(xmp, "GainMapMax", f32::NAN);
        if !gain_map_max[0].is_finite() {
            continue;
        }
        let hdr_capacity_max = find_xmp_attr(xmp, "HDRCapacityMax")
            .and_then(|s| s.trim().parse::<f32>().ok())
            .filter(|v| v.is_finite())?;

        let gain_map_min = parse_xmp_triple(xmp, "GainMapMin", 0.0);
        let gamma = parse_xmp_triple(xmp, "Gamma", 1.0);
        let offset_sdr = parse_xmp_triple(xmp, "OffsetSDR", 1.0 / 64.0);
        let offset_hdr = parse_xmp_triple(xmp, "OffsetHDR", 1.0 / 64.0);
        let hdr_capacity_min = find_xmp_attr(xmp, "HDRCapacityMin")
            .and_then(|s| s.trim().parse::<f32>().ok())
            .filter(|v| v.is_finite())
            .unwrap_or(0.0);
        let backward_direction = find_xmp_attr(xmp, "BaseRenditionIsHDR")
            .map(|s| s.trim().eq_ignore_ascii_case("true"))
            .unwrap_or(false);

        return Some(GainMapMetadata {
            gain_map_min,
            gain_map_max,
            gamma,
            offset_sdr,
            offset_hdr,
            hdr_capacity_min,
            hdr_capacity_max,
            use_base_color_space: true,
            backward_direction,
        });
    }
    None
}

/// Probe a JPEG buffer to check if it is an UltraHDR JPEG with a GainMap.
pub fn parse_ultra_hdr_jpeg(bytes: &[u8]) -> Option<ParsedUltraHdr<'_>> {
    let primary = parse_jpeg_image(bytes, 0)?;
    if primary.width == 0 || primary.height == 0 {
        return None;
    }

    let mut candidates = Vec::new();
    if let (Some(mpf), Some(mpf_off)) = (primary.mpf_payload, primary.mpf_marker_offset) {
        for off in parse_mpf_secondary_offsets(mpf, mpf_off) {
            if off > 0 && off + 2 < bytes.len() {
                candidates.push(off);
            }
        }
    }

    if primary.end + 2 < bytes.len() {
        let mut scan = primary.end;
        while scan + 1 < bytes.len() {
            if bytes[scan] == 0xFF && bytes[scan + 1] == 0xD8 {
                if !candidates.contains(&scan) {
                    candidates.push(scan);
                }
                if let Some(parsed) = parse_jpeg_image(bytes, scan)
                    && parsed.end > scan
                {
                    scan = parsed.end;
                    continue;
                }
            }
            scan += 1;
        }
    }

    for off in candidates {
        let Some(sec) = parse_jpeg_image(bytes, off) else {
            continue;
        };
        if sec.width == 0 || sec.height == 0 {
            continue;
        }
        let meta = sec
            .iso21496_payload
            .and_then(parse_iso21496_metadata)
            .or_else(|| parse_xmp_gainmap_metadata(&sec.xmp_strings));
        if let Some(metadata) = meta {
            let gamut = primary
                .icc_profile
                .as_deref()
                .and_then(detect_icc_color_gamut);
            let primary_bytes = &bytes[primary.start..primary.end];
            let gain_map_bytes = &bytes[sec.start..sec.end];
            return Some(ParsedUltraHdr {
                primary,
                gain_map: sec,
                metadata,
                primary_bytes,
                gain_map_bytes,
                gamut,
            });
        }
    }

    None
}

/// Inspect a JPEG buffer for quick UI metadata display.
pub fn inspect_jpeg_bytes(bytes: &[u8]) -> Option<JpegSummary> {
    if let Some(uhdr) = parse_ultra_hdr_jpeg(bytes) {
        return Some(JpegSummary {
            width: uhdr.primary.width,
            height: uhdr.primary.height,
            file_size: bytes.len(),
            primary_size: uhdr.primary.end - uhdr.primary.start,
            subsampling: if uhdr.primary.subsampling.is_empty() {
                "?".to_string()
            } else {
                uhdr.primary.subsampling
            },
            gamut: uhdr.gamut,
            gain_map: Some(GainMapSummary {
                width: uhdr.gain_map.width,
                height: uhdr.gain_map.height,
                size: uhdr.gain_map.end - uhdr.gain_map.start,
                subsampling: if uhdr.gain_map.subsampling.is_empty() {
                    "?".to_string()
                } else {
                    uhdr.gain_map.subsampling
                },
                target_peak_nits: uhdr.metadata.target_peak_nits(),
            }),
        });
    }

    let primary = parse_jpeg_image(bytes, 0)?;
    if primary.width == 0 || primary.height == 0 {
        return None;
    }
    let gamut = primary
        .icc_profile
        .as_deref()
        .and_then(detect_icc_color_gamut);
    Some(JpegSummary {
        width: primary.width,
        height: primary.height,
        file_size: bytes.len(),
        primary_size: primary.end - primary.start,
        subsampling: if primary.subsampling.is_empty() {
            "?".to_string()
        } else {
            primary.subsampling
        },
        gamut,
        gain_map: None,
    })
}

// ---- ICC gamut detection (matches ultrahdr-bake/src/color.rs) ----

const MATCH_TOLERANCE: f32 = 0.005;
const PRIMARIES_BT709: [[f32; 2]; 3] = [[0.6400, 0.3300], [0.3000, 0.6000], [0.1500, 0.0600]];
const PRIMARIES_P3: [[f32; 2]; 3] = [[0.6800, 0.3200], [0.2650, 0.6900], [0.1500, 0.0600]];
const PRIMARIES_BT2020: [[f32; 2]; 3] = [[0.7080, 0.2920], [0.1700, 0.7970], [0.1310, 0.0460]];

fn find_icc_tag<'a>(icc: &'a [u8], sig: &[u8; 4]) -> Option<&'a [u8]> {
    if icc.len() < 132 {
        return None;
    }
    let tag_count = read_u32_be(icc, 128)? as usize;
    let table_end = 132usize.checked_add(tag_count.checked_mul(12)?)?;
    if table_end > icc.len() {
        return None;
    }
    for i in 0..tag_count {
        let off = 132 + i * 12;
        if &icc[off..off + 4] == sig {
            let data_off = read_u32_be(icc, off + 4)? as usize;
            let data_size = read_u32_be(icc, off + 8)? as usize;
            let end = data_off.checked_add(data_size)?;
            if end <= icc.len() {
                return Some(&icc[data_off..end]);
            }
            return None;
        }
    }
    None
}

fn parse_xyz_primary(icc: &[u8], tag: &[u8; 4]) -> Option<[f32; 2]> {
    let data = find_icc_tag(icc, tag)?;
    if data.len() < 20 || &data[..4] != b"XYZ " {
        return None;
    }
    let x = read_s32_be(data, 8)? as f32 / 65536.0;
    let y = read_s32_be(data, 12)? as f32 / 65536.0;
    let z = read_s32_be(data, 16)? as f32 / 65536.0;
    let sum = x + y + z;
    if sum <= f32::EPSILON {
        return None;
    }
    Some([x / sum, y / sum])
}

fn primaries_close(a: &[[f32; 2]; 3], b: &[[f32; 2]; 3]) -> bool {
    a.iter().zip(b.iter()).all(|(ap, bp)| {
        (ap[0] - bp[0]).abs() <= MATCH_TOLERANCE && (ap[1] - bp[1]).abs() <= MATCH_TOLERANCE
    })
}

pub fn detect_icc_color_gamut(icc: &[u8]) -> Option<ColorGamut> {
    if let (Some(r), Some(g), Some(b)) = (
        parse_xyz_primary(icc, b"rXYZ"),
        parse_xyz_primary(icc, b"gXYZ"),
        parse_xyz_primary(icc, b"bXYZ"),
    ) {
        let p = [r, g, b];
        if primaries_close(&p, &PRIMARIES_P3) {
            return Some(ColorGamut::DisplayP3);
        }
        if primaries_close(&p, &PRIMARIES_BT2020) {
            return Some(ColorGamut::Bt2020);
        }
        if primaries_close(&p, &PRIMARIES_BT709) {
            return Some(ColorGamut::Srgb);
        }
    }

    let desc = find_icc_tag(icc, b"desc")?;
    let text = if desc.len() >= 12 && &desc[..4] == b"desc" {
        let len = read_u32_be(desc, 8)? as usize;
        let end = 12usize.checked_add(len)?;
        (end <= desc.len()).then(|| String::from_utf8_lossy(&desc[12..end]).into_owned())
    } else if desc.len() >= 28 && &desc[..4] == b"mluc" {
        let len = read_u32_be(desc, 20)? as usize;
        let off = read_u32_be(desc, 24)? as usize;
        let end = off.checked_add(len)?;
        if end <= desc.len() {
            let units: Vec<u16> = desc[off..end]
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| u16::from_be_bytes(*c))
                .collect();
            Some(String::from_utf16_lossy(&units))
        } else {
            None
        }
    } else {
        None
    }?;

    let lower = text.to_ascii_lowercase();
    if lower.contains("p3") {
        Some(ColorGamut::DisplayP3)
    } else if lower.contains("2020") || lower.contains("2100") {
        Some(ColorGamut::Bt2020)
    } else if lower.contains("srgb") || lower.contains("709") {
        Some(ColorGamut::Srgb)
    } else {
        None
    }
}

// ---- XMP OriginalDocumentID scanner (matches ultrahdr-bake/src/detect.rs) ----

pub fn extract_original_document_id(path: &Path) -> Result<Option<String>> {
    let mut file = fs::File::open(path)?;
    let marker = b"OriginalDocumentID";
    let mut offset = 0usize;
    let mut buf = vec![0u8; XMP_CHUNK_SIZE + marker.len()];

    while offset < XMP_SCAN_LIMIT_BYTES {
        file.seek(SeekFrom::Start(offset as u64))?;
        let to_read = buf.len().min(XMP_SCAN_LIMIT_BYTES.saturating_sub(offset));
        let n = read_exact_allow_short(&mut file, &mut buf[..to_read])?;
        if n == 0 {
            break;
        }
        if let Some(pos) = memmem::find(&buf[..n], marker) {
            let tail_start = offset + pos + marker.len();
            let mut tail = vec![0u8; XMP_EXTRA_TAIL_BYTES];
            file.seek(SeekFrom::Start(tail_start as u64))?;
            let m = read_exact_allow_short(&mut file, &mut tail)?;
            return Ok(parse_original_doc_id_value(&tail[..m]));
        }
        offset = offset.saturating_add(XMP_CHUNK_SIZE);
    }

    Ok(None)
}

fn parse_original_doc_id_value(after_marker: &[u8]) -> Option<String> {
    // Check whichever comes first: '>' (element form) or '=' (attribute form)
    let gt_pos = after_marker.iter().position(|&b| b == b'>');
    let eq_pos = after_marker.iter().position(|&b| b == b'=');

    if let Some(gt) = gt_pos
        && eq_pos.is_none_or(|eq| gt < eq)
    {
        let value_start = gt + 1;
        if let Some(end_pos) = after_marker[value_start..].iter().position(|&b| b == b'<') {
            let trimmed =
                String::from_utf8_lossy(&after_marker[value_start..value_start + end_pos])
                    .trim()
                    .to_string();
            if !trimmed.is_empty() {
                return Some(trimmed);
            }
        }
    }

    if let Some(eq) = eq_pos {
        let rest = &after_marker[eq + 1..];
        if let Some(q1) = rest.iter().position(|&b| b == b'"') {
            let after_q1 = &rest[q1 + 1..];
            if let Some(q2) = after_q1.iter().position(|&b| b == b'"') {
                let trimmed = String::from_utf8_lossy(&after_q1[..q2]).trim().to_string();
                if !trimmed.is_empty() {
                    return Some(trimmed);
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

// ---- UltraHDR container muxer (ISO 21496-1 + XMP + MPF, lossless SDR passthrough) ----

fn push_app_segment(out: &mut Vec<u8>, marker: u8, payload: &[u8]) -> Result<()> {
    let len = payload.len() + 2;
    if len > u16::MAX as usize {
        bail!("JPEG APP segment exceeds 65535 bytes ({len})");
    }
    out.push(0xFF);
    out.push(marker);
    out.extend_from_slice(&(len as u16).to_be_bytes());
    out.extend_from_slice(payload);
    Ok(())
}

fn fmt_float(v: f32) -> String {
    if v.abs() < 1e-12 {
        "0".to_string()
    } else {
        format!("{:.6}", v)
            .trim_end_matches('0')
            .trim_end_matches('.')
            .to_string()
    }
}

fn generate_primary_xmp(secondary_image_len: usize) -> String {
    format!(
        "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\" x:xmptk=\"Adobe XMP Core 5.1.2\">\n\
         \x20 <rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\n\
         \x20   <rdf:Description xmlns:Container=\"http://ns.google.com/photos/1.0/container/\" xmlns:Item=\"http://ns.google.com/photos/1.0/container/item/\" xmlns:hdrgm=\"http://ns.adobe.com/hdr-gain-map/1.0/\" hdrgm:Version=\"1.0\">\n\
         \x20     <Container:Directory>\n\
         \x20       <rdf:Seq>\n\
         \x20         <rdf:li rdf:parseType=\"Resource\">\n\
         \x20           <Container:Item Item:Semantic=\"Primary\" Item:Mime=\"image/jpeg\"/>\n\
         \x20         </rdf:li>\n\
         \x20         <rdf:li rdf:parseType=\"Resource\">\n\
         \x20           <Container:Item Item:Semantic=\"GainMap\" Item:Mime=\"image/jpeg\" Item:Length=\"{secondary_image_len}\"/>\n\
         \x20         </rdf:li>\n\
         \x20       </rdf:Seq>\n\
         \x20     </Container:Directory>\n\
         \x20   </rdf:Description>\n\
         \x20 </rdf:RDF>\n\
         </x:xmpmeta>\n"
    )
}

fn generate_secondary_xmp(meta: &GainMapMetadata) -> String {
    format!(
        "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\" x:xmptk=\"Adobe XMP Core 5.1.2\">\n\
         \x20 <rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\n\
         \x20   <rdf:Description rdf:about=\"\" xmlns:hdrgm=\"http://ns.adobe.com/hdr-gain-map/1.0/\" hdrgm:Version=\"1.0\" hdrgm:GainMapMin=\"{}\" hdrgm:GainMapMax=\"{}\" hdrgm:Gamma=\"{}\" hdrgm:OffsetSDR=\"{}\" hdrgm:OffsetHDR=\"{}\" hdrgm:HDRCapacityMin=\"{}\" hdrgm:HDRCapacityMax=\"{}\" hdrgm:BaseRenditionIsHDR=\"False\"/>\n\
         \x20 </rdf:RDF>\n\
         </x:xmpmeta>\n",
        fmt_float(meta.gain_map_min[0]),
        fmt_float(meta.gain_map_max[0]),
        fmt_float(meta.gamma[0]),
        fmt_float(meta.offset_sdr[0]),
        fmt_float(meta.offset_hdr[0]),
        fmt_float(meta.hdr_capacity_min),
        fmt_float(meta.hdr_capacity_max),
    )
}

fn generate_mpf_payload(
    primary_image_size: u32,
    secondary_image_size: u32,
    secondary_image_offset: u32,
) -> [u8; 86] {
    let mut out = [0u8; 86];
    let mut pos = 0;
    // Signature "MPF\0"
    out[pos..pos + 4].copy_from_slice(MPF_SIGNATURE);
    pos += 4;
    // Big-endian TIFF header "MM\0*"
    out[pos..pos + 4].copy_from_slice(&[0x4D, 0x4D, 0x00, 0x2A]);
    pos += 4;
    // Index IFD offset = 8
    out[pos..pos + 4].copy_from_slice(&8u32.to_be_bytes());
    pos += 4;
    // Tag count = 3
    out[pos..pos + 2].copy_from_slice(&3u16.to_be_bytes());
    pos += 2;
    // Tag 1: Version 0xB000, UNDEFINED(7), count 4, "0100"
    out[pos..pos + 2].copy_from_slice(&0xB000u16.to_be_bytes());
    out[pos + 2..pos + 4].copy_from_slice(&7u16.to_be_bytes());
    out[pos + 4..pos + 8].copy_from_slice(&4u32.to_be_bytes());
    out[pos + 8..pos + 12].copy_from_slice(b"0100");
    pos += 12;
    // Tag 2: Number of images 0xB001, LONG(4), count 1, value 2
    out[pos..pos + 2].copy_from_slice(&0xB001u16.to_be_bytes());
    out[pos + 2..pos + 4].copy_from_slice(&4u16.to_be_bytes());
    out[pos + 4..pos + 8].copy_from_slice(&1u32.to_be_bytes());
    out[pos + 8..pos + 12].copy_from_slice(&2u32.to_be_bytes());
    pos += 12;
    // Tag 3: MP Entry 0xB002, UNDEFINED(7), count 32, offset 50
    out[pos..pos + 2].copy_from_slice(&0xB002u16.to_be_bytes());
    out[pos + 2..pos + 4].copy_from_slice(&7u16.to_be_bytes());
    out[pos + 4..pos + 8].copy_from_slice(&32u32.to_be_bytes());
    out[pos + 8..pos + 12].copy_from_slice(&50u32.to_be_bytes());
    pos += 12;
    // Attribute IFD offset = 0
    pos += 4;
    // Entry 0 (Primary)
    out[pos..pos + 4].copy_from_slice(&0x0003_0000u32.to_be_bytes());
    out[pos + 4..pos + 8].copy_from_slice(&primary_image_size.to_be_bytes());
    pos += 16;
    // Entry 1 (Secondary GainMap)
    out[pos + 4..pos + 8].copy_from_slice(&secondary_image_size.to_be_bytes());
    out[pos + 8..pos + 12].copy_from_slice(&secondary_image_offset.to_be_bytes());
    out
}

/// Losslessly mux the original SDR JPEG scan stream with a freshly encoded GainMap JPEG
/// and ISO 21496-1 + XMP + MPF metadata.
pub fn mux_ultra_hdr_jpeg(
    sdr_bytes: &[u8],
    sdr_parsed: &ParsedJpegImage<'_>,
    gain_map_jpeg: &[u8],
    meta: &GainMapMetadata,
) -> Result<Vec<u8>> {
    let Some(sos_offset) = sdr_parsed.sos_offset else {
        bail!("SDR JPEG is missing SOS marker");
    };
    let Some(gm_parsed) = parse_jpeg_image(gain_map_jpeg, 0) else {
        bail!("Encoded gain map is not a valid JPEG");
    };
    if gm_parsed.sos_offset.is_none() {
        bail!("Encoded gain map is missing SOS marker");
    }

    // 1. Secondary (GainMap) JPEG with APP1 XMP + APP2 ISO 21496-1 right after SOI
    let xmp_sec = generate_secondary_xmp(meta);
    let iso_sec = encode_iso21496_metadata(meta);
    let mut secondary =
        Vec::with_capacity(gain_map_jpeg.len() + xmp_sec.len() + iso_sec.len() + 128);
    secondary.extend_from_slice(&[0xFF, 0xD8]);

    let mut xmp_sec_payload = Vec::with_capacity(XMP_NAMESPACE.len() + xmp_sec.len());
    xmp_sec_payload.extend_from_slice(XMP_NAMESPACE);
    xmp_sec_payload.extend_from_slice(xmp_sec.as_bytes());
    push_app_segment(&mut secondary, 0xE1, &xmp_sec_payload)?;

    let mut iso_sec_payload = Vec::with_capacity(ISO_NAMESPACE.len() + iso_sec.len());
    iso_sec_payload.extend_from_slice(ISO_NAMESPACE);
    iso_sec_payload.extend_from_slice(&iso_sec);
    push_app_segment(&mut secondary, 0xE2, &iso_sec_payload)?;

    secondary.extend_from_slice(&gain_map_jpeg[2..gm_parsed.end]);

    // 2. Primary (SDR) JPEG preserving original scan data, DQT, SOF, DHT, EXIF, ICC, APP14
    let mut primary_prefix = Vec::with_capacity(sos_offset + 2048);
    primary_prefix.extend_from_slice(&[0xFF, 0xD8]);

    if let Some(app0) = sdr_parsed.segments.iter().find(|s| s.marker == 0xE0) {
        primary_prefix.extend_from_slice(&sdr_bytes[app0.offset..app0.offset + app0.total_length]);
    }
    if let Some(exif) = sdr_parsed.exif_payload {
        push_app_segment(&mut primary_prefix, 0xE1, exif)?;
    }

    let xmp_pri = generate_primary_xmp(secondary.len());
    let mut xmp_pri_payload = Vec::with_capacity(XMP_NAMESPACE.len() + xmp_pri.len());
    xmp_pri_payload.extend_from_slice(XMP_NAMESPACE);
    xmp_pri_payload.extend_from_slice(xmp_pri.as_bytes());
    push_app_segment(&mut primary_prefix, 0xE1, &xmp_pri_payload)?;

    for chunk in &sdr_parsed.icc_chunks {
        push_app_segment(&mut primary_prefix, 0xE2, chunk)?;
    }

    let mut iso_pri_payload = Vec::with_capacity(ISO_NAMESPACE.len() + 4);
    iso_pri_payload.extend_from_slice(ISO_NAMESPACE);
    iso_pri_payload.extend_from_slice(&[0, 0, 0, 0]);
    push_app_segment(&mut primary_prefix, 0xE2, &iso_pri_payload)?;

    for seg in &sdr_parsed.segments {
        if (0xE0..=0xEF).contains(&seg.marker) && seg.marker != 0xEE {
            continue;
        }
        primary_prefix.extend_from_slice(&sdr_bytes[seg.offset..seg.offset + seg.total_length]);
    }

    let primary_scan_tail = &sdr_bytes[sos_offset..sdr_parsed.end];
    let mpf_seg_total_len = 90usize; // FF E2 (2) + len (2) + payload (86)
    let primary_image_size = primary_prefix.len() + mpf_seg_total_len + primary_scan_tail.len();
    let secondary_offset = primary_image_size - primary_prefix.len() - 8;

    let mpf_payload = generate_mpf_payload(
        u32::try_from(primary_image_size)?,
        u32::try_from(secondary.len())?,
        u32::try_from(secondary_offset)?,
    );

    let mut output = Vec::with_capacity(primary_image_size + secondary.len());
    output.extend_from_slice(&primary_prefix);
    push_app_segment(&mut output, 0xE2, &mpf_payload)?;
    output.extend_from_slice(primary_scan_tail);
    output.extend_from_slice(&secondary);
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso21496_round_trip_single_and_multi_channel() {
        let meta = GainMapMetadata {
            gain_map_min: [-1.5, -1.5, -1.5],
            gain_map_max: [2.3, 2.3, 2.3],
            gamma: [1.0, 1.0, 1.0],
            offset_sdr: [GAIN_OFFSET; 3],
            offset_hdr: [GAIN_OFFSET; 3],
            hdr_capacity_min: 0.0,
            hdr_capacity_max: 2.300_123,
            use_base_color_space: true,
            backward_direction: false,
        };
        let encoded = encode_iso21496_metadata(&meta);
        let decoded = parse_iso21496_metadata(&encoded).expect("decode failed");
        assert!((decoded.gain_map_min[0] - meta.gain_map_min[0]).abs() < 1e-6);
        assert!((decoded.gain_map_max[0] - meta.gain_map_max[0]).abs() < 1e-6);
        assert!((decoded.offset_sdr[0] - meta.offset_sdr[0]).abs() < 1e-7);
        assert!((decoded.hdr_capacity_max - meta.hdr_capacity_max).abs() < 1e-6);
        assert!(decoded.use_base_color_space);
        assert!(!decoded.backward_direction);

        let mc = GainMapMetadata {
            gain_map_max: [2.1, 2.4, 2.7],
            ..meta
        };
        let enc_mc = encode_iso21496_metadata(&mc);
        let dec_mc = parse_iso21496_metadata(&enc_mc).expect("decode mc failed");
        for c in 0..3 {
            assert!((dec_mc.gain_map_max[c] - mc.gain_map_max[c]).abs() < 1e-6);
        }
    }

    #[test]
    fn parse_original_doc_id_both_forms() {
        let elem = b">xmp.did:abc-123</xmpMM:OriginalDocumentID>";
        assert_eq!(
            parse_original_doc_id_value(elem).as_deref(),
            Some("xmp.did:abc-123")
        );
        let attr = b"=\"xmp.did:xyz-789\" crs:Version=\"18.4\">";
        assert_eq!(
            parse_original_doc_id_value(attr).as_deref(),
            Some("xmp.did:xyz-789")
        );
    }
}
