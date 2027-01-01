//! Windows scRGB HDR child-window viewport plus preview decoder.
//!
//! The viewport is a borderless child HWND of the GPUI window. It is configured
//! as `Rgba16Float` + `ExtendedSrgbLinear` (DXGI scRGB) when the monitor has
//! Windows HDR enabled, falling back to `Bgra8UnormSrgb` + `Srgb` otherwise.

use std::fs;
use std::io::BufWriter;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context as _, Result, bail, ensure};
use rayon::prelude::*;
use zune_jpeg::JpegDecoder;
use zune_jpeg::zune_core::bytestream::ZCursor;
use zune_jpeg::zune_core::colorspace::ColorSpace;
use zune_jpeg::zune_core::options::DecoderOptions;

use crate::baker::{compute_gain_scalar, gamut_matrix, srgb_to_linear_lut};
use crate::gpu::GpuContext;
use crate::jpeg::{
    ColorGamut, GAIN_OFFSET, GainMapMetadata, SDR_WHITE_NITS, detect_icc_color_gamut,
    parse_jpeg_image, parse_ultra_hdr_jpeg,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewMode {
    Hdr,
    Sdr,
    Split,
    GainMap,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DisplayHdrInfo {
    pub hdr_supported: bool,
    pub hdr_enabled: bool,
    pub bits_per_channel: u32,
    pub sdr_white_nits: f32,
    /// Apple EDR headroom relative to SDR white (0 on non-EDR platforms).
    pub edr_headroom: f32,
}

fn fallback_display_info() -> DisplayHdrInfo {
    DisplayHdrInfo {
        hdr_supported: false,
        hdr_enabled: false,
        bits_per_channel: 8,
        sdr_white_nits: 80.0,
        edr_headroom: 0.0,
    }
}

/// HDR texture payload prepared for the preview viewport.
#[derive(Debug)]
pub enum PreviewHdrBuffer {
    /// Traditional UltraHDR JPEG primary image (`width * height * 4` sRGB RGBA8),
    /// reconstructed in the fragment shader using `gain_map` + `metadata`.
    GainMapBaseRgba8(Vec<u8>),
    /// Direct linear-light HDR image (`width * height * 4` IEEE-754 half-float `RGBA16F`,
    /// where `1.0 == SDR_WHITE_NITS` in `hdr_gamut`), uploaded as `Rgba16Float`.
    DirectLinearRgba16F(Vec<u16>),
}

/// Decoded, downsized preview frames ready for GPU upload.
#[derive(Debug)]
pub struct DecodedPreview {
    pub width: u32,
    pub height: u32,
    pub gm_width: u32,
    pub gm_height: u32,
    /// SDR base image, tightly packed RGBA8 (`width * height * 4`).
    pub sdr_base: Vec<u8>,
    /// HDR texture payload (either GainMap base RGBA8 or direct linear RGBA16F).
    pub hdr_buffer: PreviewHdrBuffer,
    /// Gain map image, tightly packed RGBA8 (`gm_width * gm_height * 4`).
    pub gain_map: Vec<u8>,
    pub sdr_gamut: ColorGamut,
    pub hdr_gamut: ColorGamut,
    pub metadata: GainMapMetadata,
}

const PREVIEW_MAX_DIM: usize = 3840;

fn decode_jpeg_rgb(bytes: &[u8]) -> Result<(Vec<u8>, usize, usize)> {
    let opts = DecoderOptions::default()
        .jpeg_set_out_colorspace(ColorSpace::RGB)
        .set_max_width(65_535)
        .set_max_height(65_535);
    let mut dec = JpegDecoder::new_with_options(ZCursor::new(bytes), opts);
    let pixels = dec
        .decode()
        .context("Failed to decode preview JPEG with zune-jpeg")?;
    let info = dec.info().context("Missing decoded JPEG info")?;
    Ok((pixels, usize::from(info.width), usize::from(info.height)))
}

fn to_rgba8_box(rgb: &[u8], src_w: usize, src_h: usize, dst_w: usize, dst_h: usize) -> Vec<u8> {
    let mut out = vec![0u8; dst_w * dst_h * 4];
    if src_w == dst_w && src_h == dst_h {
        out.par_chunks_mut(dst_w * 4)
            .enumerate()
            .for_each(|(y, row_out)| {
                let src_row = &rgb[y * src_w * 3..(y + 1) * src_w * 3];
                for x in 0..src_w {
                    let s = x * 3;
                    let d = x * 4;
                    row_out[d] = src_row[s];
                    row_out[d + 1] = src_row[s + 1];
                    row_out[d + 2] = src_row[s + 2];
                    row_out[d + 3] = 255;
                }
            });
        return out;
    }

    out.par_chunks_mut(dst_w * 4)
        .enumerate()
        .for_each(|(dy, row_out)| {
            let y0 = dy * src_h / dst_h;
            let y1 = (((dy + 1) * src_h).div_ceil(dst_h)).max(y0 + 1).min(src_h);
            for dx in 0..dst_w {
                let x0 = dx * src_w / dst_w;
                let x1 = (((dx + 1) * src_w).div_ceil(dst_w)).max(x0 + 1).min(src_w);
                let mut r = 0u32;
                let mut g = 0u32;
                let mut b = 0u32;
                let mut count = 0u32;
                for py in y0..y1 {
                    let row = py * src_w;
                    for px in x0..x1 {
                        let idx = (row + px) * 3;
                        r += u32::from(rgb[idx]);
                        g += u32::from(rgb[idx + 1]);
                        b += u32::from(rgb[idx + 2]);
                        count += 1;
                    }
                }
                let c = count.max(1) as f32;
                let d = dx * 4;
                row_out[d] = (r as f32 / c).round() as u8;
                row_out[d + 1] = (g as f32 / c).round() as u8;
                row_out[d + 2] = (b as f32 / c).round() as u8;
                row_out[d + 3] = 255;
            }
        });
    out
}

fn scaled_dim(src: usize, factor: f32) -> usize {
    if factor >= 1.0 {
        src
    } else {
        ((src as f32 * factor).round() as usize).max(1)
    }
}

fn downscale_linear_rgb_box(
    rgb: &[f32],
    src_w: usize,
    src_h: usize,
    dst_w: usize,
    dst_h: usize,
) -> Vec<f32> {
    let mut out = vec![0.0f32; dst_w * dst_h * 3];
    out.par_chunks_mut(dst_w * 3)
        .enumerate()
        .for_each(|(dy, row_out)| {
            let y0 = dy * src_h / dst_h;
            let y1 = (((dy + 1) * src_h).div_ceil(dst_h)).max(y0 + 1).min(src_h);
            for dx in 0..dst_w {
                let x0 = dx * src_w / dst_w;
                let x1 = (((dx + 1) * src_w).div_ceil(dst_w)).max(x0 + 1).min(src_w);
                let mut r = 0.0f32;
                let mut g = 0.0f32;
                let mut b = 0.0f32;
                let mut count = 0u32;
                for py in y0..y1 {
                    let row = py * src_w;
                    for px in x0..x1 {
                        let idx = (row + px) * 3;
                        r += rgb[idx];
                        g += rgb[idx + 1];
                        b += rgb[idx + 2];
                        count += 1;
                    }
                }
                let inv = 1.0 / count.max(1) as f32;
                let d = dx * 3;
                row_out[d] = r * inv;
                row_out[d + 1] = g * inv;
                row_out[d + 2] = b * inv;
            }
        });
    out
}

fn pack_linear_rgb_to_rgba16f(linear_rgb: &[f32], width: usize, height: usize) -> Vec<u16> {
    let one_f16 = ultrahdr_hdr_io::f32_to_f16_bits(1.0);
    let mut out = vec![0u16; width * height * 4];
    out.par_chunks_mut(width * 4)
        .enumerate()
        .for_each(|(y, row_out)| {
            let src_row = &linear_rgb[y * width * 3..(y + 1) * width * 3];
            for x in 0..width {
                let s = x * 3;
                let d = x * 4;
                row_out[d] = ultrahdr_hdr_io::f32_to_f16_bits(src_row[s].max(0.0));
                row_out[d + 1] = ultrahdr_hdr_io::f32_to_f16_bits(src_row[s + 1].max(0.0));
                row_out[d + 2] = ultrahdr_hdr_io::f32_to_f16_bits(src_row[s + 2].max(0.0));
                row_out[d + 3] = one_f16;
            }
        });
    out
}

fn synthesize_preview_gainmap(
    sdr_rgba8: &[u8],
    hdr_linear_rgb: &[f32],
    width: usize,
    height: usize,
    sdr_gamut: ColorGamut,
    hdr_gamut: ColorGamut,
    measured_peak_nits: f32,
) -> (Vec<u8>, GainMapMetadata) {
    let lut = srgb_to_linear_lut();
    let mat = gamut_matrix(hdr_gamut, sdr_gamut);
    let is_identity = hdr_gamut == sdr_gamut;

    let mut gain_f32 = vec![0.0f32; width * height * 3];
    let (raw_min, raw_max) = gain_f32
        .par_chunks_mut(width * 3)
        .enumerate()
        .fold(
            || ([1e9f32; 3], [-1e9f32; 3]),
            |(mut mn, mut mx), (y, row)| {
                let sdr_row = &sdr_rgba8[y * width * 4..(y + 1) * width * 4];
                let hdr_row = &hdr_linear_rgb[y * width * 3..(y + 1) * width * 3];
                for x in 0..width {
                    let s_off = x * 4;
                    let h_off = x * 3;
                    let sdr_lin = [
                        lut[sdr_row[s_off] as usize],
                        lut[sdr_row[s_off + 1] as usize],
                        lut[sdr_row[s_off + 2] as usize],
                    ];
                    let hr0 = hdr_row[h_off];
                    let hg0 = hdr_row[h_off + 1];
                    let hb0 = hdr_row[h_off + 2];
                    let hdr_lin = if is_identity {
                        [hr0.max(0.0), hg0.max(0.0), hb0.max(0.0)]
                    } else {
                        [
                            (mat[0] * hr0 + mat[1] * hg0 + mat[2] * hb0).max(0.0),
                            (mat[3] * hr0 + mat[4] * hg0 + mat[5] * hb0).max(0.0),
                            (mat[6] * hr0 + mat[7] * hg0 + mat[8] * hb0).max(0.0),
                        ]
                    };
                    for c in 0..3 {
                        let g = compute_gain_scalar(
                            sdr_lin[c] * SDR_WHITE_NITS,
                            hdr_lin[c] * SDR_WHITE_NITS,
                        );
                        row[h_off + c] = g;
                        mn[c] = mn[c].min(g);
                        mx[c] = mx[c].max(g);
                    }
                }
                (mn, mx)
            },
        )
        .reduce(
            || ([1e9f32; 3], [-1e9f32; 3]),
            |(mn1, mx1), (mn2, mx2)| {
                (
                    [mn1[0].min(mn2[0]), mn1[1].min(mn2[1]), mn1[2].min(mn2[2])],
                    [mx1[0].max(mx2[0]), mx1[1].max(mx2[1]), mx1[2].max(mx2[2])],
                )
            },
        );

    let mut min_log2 = raw_min[0]
        .min(raw_min[1])
        .min(raw_min[2])
        .clamp(-14.3, 15.6);
    let mut max_log2 = raw_max[0]
        .max(raw_max[1])
        .max(raw_max[2])
        .clamp(-14.3, 15.6);
    if (max_log2 - min_log2).abs() < 1e-6 {
        max_log2 += 0.1;
    }
    if !min_log2.is_finite() || !max_log2.is_finite() {
        min_log2 = 0.0;
        max_log2 = 1.0;
    }

    let inv_range = 255.0 / (max_log2 - min_log2);
    let mut gm_rgba8 = vec![0u8; width * height * 4];
    gm_rgba8
        .par_chunks_mut(width * 4)
        .enumerate()
        .for_each(|(y, row_out)| {
            let src_row = &gain_f32[y * width * 3..(y + 1) * width * 3];
            for x in 0..width {
                let s = x * 3;
                let d = x * 4;
                row_out[d] = ((src_row[s] - min_log2) * inv_range + 0.5).clamp(0.0, 255.0) as u8;
                row_out[d + 1] =
                    ((src_row[s + 1] - min_log2) * inv_range + 0.5).clamp(0.0, 255.0) as u8;
                row_out[d + 2] =
                    ((src_row[s + 2] - min_log2) * inv_range + 0.5).clamp(0.0, 255.0) as u8;
                row_out[d + 3] = 255;
            }
        });

    let peak = measured_peak_nits.max(SDR_WHITE_NITS);
    let metadata = GainMapMetadata {
        gain_map_min: [min_log2; 3],
        gain_map_max: [max_log2; 3],
        gamma: [1.0; 3],
        offset_sdr: [GAIN_OFFSET; 3],
        offset_hdr: [GAIN_OFFSET; 3],
        hdr_capacity_min: 0.0,
        hdr_capacity_max: (peak / SDR_WHITE_NITS).log2().max(0.0),
        use_base_color_space: true,
        backward_direction: false,
    };

    (gm_rgba8, metadata)
}

/// Decode the SDR + UltraHDR (or PNG/JXL HDR) pair in parallel for preview.
///
/// Images larger than 3840 px on their long edge are box-downsampled in the
/// same aspect ratio. UltraHDR JPEGs upload as RGBA8 + GainMap; PNG/JXL HDR
/// sources upload directly as linear-light `Rgba16Float` with a synthesized
/// GainMap preview buffer.
pub fn decode_preview_pair(sdr_path: &Path, uhdr_path: &Path) -> Result<DecodedPreview> {
    let (sdr_bytes, uhdr_bytes) = rayon::join(
        || fs::read(sdr_path).with_context(|| format!("Failed to read {}", sdr_path.display())),
        || fs::read(uhdr_path).with_context(|| format!("Failed to read {}", uhdr_path.display())),
    );
    let sdr_bytes = sdr_bytes?;
    let uhdr_bytes = uhdr_bytes?;

    let sdr_parsed = parse_jpeg_image(&sdr_bytes, 0)
        .with_context(|| format!("Invalid SDR JPEG: {}", sdr_path.display()))?;
    let sdr_gamut = sdr_parsed
        .icc_profile
        .as_deref()
        .and_then(detect_icc_color_gamut)
        .unwrap_or(ColorGamut::DisplayP3);

    if let Some(container) = ultrahdr_hdr_io::detect_container(&uhdr_bytes) {
        let (sdr_res, hdr_res) = rayon::join(
            || decode_jpeg_rgb(&sdr_bytes),
            || ultrahdr_hdr_io::decode_hdr_linear(&uhdr_bytes),
        );
        let (sdr_rgb, sdr_w, sdr_h) = sdr_res?;
        let decoded_hdr = hdr_res.with_context(|| {
            format!(
                "Failed to decode {} HDR preview: {}",
                container.short_label(),
                uhdr_path.display()
            )
        })?;
        let hdr_w = decoded_hdr.width as usize;
        let hdr_h = decoded_hdr.height as usize;
        ensure!(
            sdr_w == hdr_w && sdr_h == hdr_h,
            "Preview resolution mismatch: SDR is {}x{}, HDR {} is {}x{}",
            sdr_w,
            sdr_h,
            container.short_label(),
            hdr_w,
            hdr_h
        );

        let hdr_gamut = ColorGamut::from(decoded_hdr.gamut);
        let max_dim = sdr_w.max(sdr_h);
        let factor = if max_dim > PREVIEW_MAX_DIM {
            PREVIEW_MAX_DIM as f32 / max_dim as f32
        } else {
            1.0
        };
        let dst_w = scaled_dim(sdr_w, factor);
        let dst_h = scaled_dim(sdr_h, factor);

        let (sdr_base, downscaled_hdr_opt) = rayon::join(
            || to_rgba8_box(&sdr_rgb, sdr_w, sdr_h, dst_w, dst_h),
            || {
                if dst_w == hdr_w && dst_h == hdr_h {
                    None
                } else {
                    Some(downscale_linear_rgb_box(
                        &decoded_hdr.linear_rgb,
                        hdr_w,
                        hdr_h,
                        dst_w,
                        dst_h,
                    ))
                }
            },
        );
        let hdr_linear_slice: &[f32] = downscaled_hdr_opt
            .as_deref()
            .unwrap_or(&decoded_hdr.linear_rgb);

        let (hdr_f16, (gain_map, metadata)) = rayon::join(
            || pack_linear_rgb_to_rgba16f(hdr_linear_slice, dst_w, dst_h),
            || {
                synthesize_preview_gainmap(
                    &sdr_base,
                    hdr_linear_slice,
                    dst_w,
                    dst_h,
                    sdr_gamut,
                    hdr_gamut,
                    decoded_hdr.measured_peak_nits,
                )
            },
        );

        return Ok(DecodedPreview {
            width: dst_w as u32,
            height: dst_h as u32,
            gm_width: dst_w as u32,
            gm_height: dst_h as u32,
            sdr_base,
            hdr_buffer: PreviewHdrBuffer::DirectLinearRgba16F(hdr_f16),
            gain_map,
            sdr_gamut,
            hdr_gamut,
            metadata,
        });
    }

    let uhdr_parsed = parse_ultra_hdr_jpeg(&uhdr_bytes)
        .with_context(|| format!("Missing UltraHDR gain map in {}", uhdr_path.display()))?;

    let hdr_gamut = uhdr_parsed.gamut.unwrap_or(ColorGamut::DisplayP3);
    let metadata = uhdr_parsed.metadata;

    let ((sdr_res, hdr_res), gm_res) = rayon::join(
        || {
            rayon::join(
                || decode_jpeg_rgb(&sdr_bytes),
                || decode_jpeg_rgb(uhdr_parsed.primary_bytes),
            )
        },
        || decode_jpeg_rgb(uhdr_parsed.gain_map_bytes),
    );
    let (sdr_rgb, sdr_w, sdr_h) = sdr_res?;
    let (hdr_rgb, hdr_w, hdr_h) = hdr_res?;
    let (gm_rgb, gm_w, gm_h) = gm_res?;
    ensure!(
        sdr_w == hdr_w && sdr_h == hdr_h,
        "Preview resolution mismatch: SDR is {}x{}, HDR primary is {}x{}",
        sdr_w,
        sdr_h,
        hdr_w,
        hdr_h
    );

    let max_dim = sdr_w.max(sdr_h);
    let factor = if max_dim > PREVIEW_MAX_DIM {
        PREVIEW_MAX_DIM as f32 / max_dim as f32
    } else {
        1.0
    };
    let dst_w = scaled_dim(sdr_w, factor);
    let dst_h = scaled_dim(sdr_h, factor);
    let gm_dst_w = scaled_dim(gm_w, factor);
    let gm_dst_h = scaled_dim(gm_h, factor);

    let (sdr_base, (hdr_base, gain_map)) = rayon::join(
        || to_rgba8_box(&sdr_rgb, sdr_w, sdr_h, dst_w, dst_h),
        || {
            rayon::join(
                || to_rgba8_box(&hdr_rgb, sdr_w, sdr_h, dst_w, dst_h),
                || to_rgba8_box(&gm_rgb, gm_w, gm_h, gm_dst_w, gm_dst_h),
            )
        },
    );

    Ok(DecodedPreview {
        width: dst_w as u32,
        height: dst_h as u32,
        gm_width: gm_dst_w as u32,
        gm_height: gm_dst_h as u32,
        sdr_base,
        hdr_buffer: PreviewHdrBuffer::GainMapBaseRgba8(hdr_base),
        gain_map,
        sdr_gamut,
        hdr_gamut,
        metadata,
    })
}

/// Temporary PNG files used by the GPUI fallback preview when no native HDR
/// child viewport is available (notably on macOS).
#[derive(Debug, Clone)]
pub struct FallbackPreviewFiles {
    pub sdr_path: std::path::PathBuf,
    pub hdr_path: std::path::PathBuf,
    pub gainmap_path: std::path::PathBuf,
    pub width: u32,
    pub height: u32,
}

static FALLBACK_PREVIEW_GEN: AtomicU64 = AtomicU64::new(0);

fn fallback_preview_path(tag: &str) -> std::path::PathBuf {
    let serial = FALLBACK_PREVIEW_GEN.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "ultrahdr-fallback-preview-{}-{serial}-{tag}.png",
        std::process::id()
    ))
}

#[inline]
fn f16_bits_to_f32(bits: u16) -> f32 {
    let sign = u32::from(bits & 0x8000) << 16;
    let exp = i32::from((bits >> 10) & 0x1f);
    let mant = u32::from(bits & 0x03ff);
    let out = match exp {
        0 => {
            if mant == 0 {
                sign
            } else {
                let mut m = mant;
                let mut e = -14i32;
                while m & 0x0400 == 0 {
                    m <<= 1;
                    e -= 1;
                }
                m &= 0x03ff;
                sign | (((e + 127) as u32) << 23) | (m << 13)
            }
        }
        0x1f => sign | 0x7f80_0000 | (mant << 13),
        _ => sign | (((exp - 15 + 127) as u32) << 23) | (mant << 13),
    };
    f32::from_bits(out)
}

#[inline]
fn linear_to_srgb_channel(c: f32) -> f32 {
    let c = c.max(0.0);
    if c <= 0.003_130_8 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

#[inline]
fn srgb_u8(c: f32) -> u8 {
    (linear_to_srgb_channel(c.clamp(0.0, 1.0)) * 255.0)
        .round()
        .clamp(0.0, 255.0) as u8
}

#[inline]
fn transform_rgb(mat: &[f32; 9], rgb: [f32; 3]) -> [f32; 3] {
    [
        mat[0] * rgb[0] + mat[1] * rgb[1] + mat[2] * rgb[2],
        mat[3] * rgb[0] + mat[4] * rgb[1] + mat[5] * rgb[2],
        mat[6] * rgb[0] + mat[7] * rgb[1] + mat[8] * rgb[2],
    ]
}

/// SDR-surface tone mapping matching `hdr_preview.wgsl`'s `shoulder()`.
#[inline]
fn shoulder(c: f32) -> f32 {
    const KNEE: f32 = 0.8;
    let x = c.max(0.0);
    if x <= KNEE {
        x
    } else {
        KNEE + (1.0 - KNEE) * (1.0 - (-(x - KNEE) / (1.0 - KNEE)).exp())
    }
}

fn sample_gain_map_rgb(gm: &[u8], gw: usize, gh: usize, u: f32, v: f32) -> [f32; 3] {
    if gw == 0 || gh == 0 || gm.len() < gw * gh * 4 {
        return [0.0; 3];
    }
    let fx = (u * gw as f32 - 0.5).clamp(0.0, (gw - 1) as f32);
    let fy = (v * gh as f32 - 0.5).clamp(0.0, (gh - 1) as f32);
    let x0 = fx.floor() as usize;
    let y0 = fy.floor() as usize;
    let x1 = (x0 + 1).min(gw - 1);
    let y1 = (y0 + 1).min(gh - 1);
    let tx = fx - x0 as f32;
    let ty = fy - y0 as f32;
    let i00 = (y0 * gw + x0) * 4;
    let i10 = (y0 * gw + x1) * 4;
    let i01 = (y1 * gw + x0) * 4;
    let i11 = (y1 * gw + x1) * 4;
    let w00 = (1.0 - tx) * (1.0 - ty);
    let w10 = tx * (1.0 - ty);
    let w01 = (1.0 - tx) * ty;
    let w11 = tx * ty;
    let inv255 = 1.0 / 255.0;
    let mut out = [0.0f32; 3];
    for c in 0..3 {
        out[c] = (gm[i00 + c] as f32 * w00
            + gm[i10 + c] as f32 * w10
            + gm[i01 + c] as f32 * w01
            + gm[i11 + c] as f32 * w11)
            * inv255;
    }
    out
}

/// Build an sRGB output buffer for the SDR preview.
fn render_fallback_sdr(decoded: &DecodedPreview) -> Vec<u8> {
    let w = decoded.width as usize;
    let h = decoded.height as usize;
    let lut = srgb_to_linear_lut();
    let mat = gamut_matrix(decoded.sdr_gamut, ColorGamut::Srgb);
    let mut out = vec![0u8; w * h * 4];
    out.par_chunks_mut(w * 4)
        .enumerate()
        .for_each(|(y, row_out)| {
            let src = &decoded.sdr_base[y * w * 4..(y + 1) * w * 4];
            for x in 0..w {
                let s = x * 4;
                let lin = [
                    lut[src[s] as usize],
                    lut[src[s + 1] as usize],
                    lut[src[s + 2] as usize],
                ];
                let mapped = transform_rgb(&mat, lin);
                row_out[s] = srgb_u8(mapped[0]);
                row_out[s + 1] = srgb_u8(mapped[1]);
                row_out[s + 2] = srgb_u8(mapped[2]);
                row_out[s + 3] = 255;
            }
        });
    out
}

/// Reconstruct HDR linear RGB, convert it to the sRGB gamut and apply the same
/// SDR-display shoulder curve as the native preview shader.
fn render_fallback_hdr(decoded: &DecodedPreview) -> Vec<u8> {
    let w = decoded.width as usize;
    let h = decoded.height as usize;
    let mat = gamut_matrix(decoded.hdr_gamut, ColorGamut::Srgb);
    let mut out = vec![0u8; w * h * 4];
    match &decoded.hdr_buffer {
        PreviewHdrBuffer::DirectLinearRgba16F(pixels) => {
            out.par_chunks_mut(w * 4)
                .enumerate()
                .for_each(|(y, row_out)| {
                    let src = &pixels[y * w * 4..(y + 1) * w * 4];
                    for x in 0..w {
                        let s = x * 4;
                        let lin = [
                            f16_bits_to_f32(src[s]).max(0.0),
                            f16_bits_to_f32(src[s + 1]).max(0.0),
                            f16_bits_to_f32(src[s + 2]).max(0.0),
                        ];
                        let mapped = transform_rgb(&mat, lin);
                        row_out[s] = srgb_u8(shoulder(mapped[0]));
                        row_out[s + 1] = srgb_u8(shoulder(mapped[1]));
                        row_out[s + 2] = srgb_u8(shoulder(mapped[2]));
                        row_out[s + 3] = 255;
                    }
                });
        }
        PreviewHdrBuffer::GainMapBaseRgba8(base) => {
            let gm = &decoded.gain_map;
            let gw = decoded.gm_width as usize;
            let gh = decoded.gm_height as usize;
            let meta = decoded.metadata;
            let inv_gamma = meta
                .gamma
                .map(|g| if g.abs() > 1e-12 { 1.0 / g } else { 1.0 });
            let lut = srgb_to_linear_lut();
            out.par_chunks_mut(w * 4)
                .enumerate()
                .for_each(|(y, row_out)| {
                    let src = &base[y * w * 4..(y + 1) * w * 4];
                    let v = (y as f32 + 0.5) / h as f32;
                    for x in 0..w {
                        let s = x * 4;
                        let u = (x as f32 + 0.5) / w as f32;
                        let base_lin = [
                            lut[src[s] as usize],
                            lut[src[s + 1] as usize],
                            lut[src[s + 2] as usize],
                        ];
                        let gm_encoded = sample_gain_map_rgb(gm, gw, gh, u, v);
                        let mut hdr_lin = [0.0f32; 3];
                        for c in 0..3 {
                            let g = gm_encoded[c].clamp(0.0, 1.0);
                            let gm_lin = if (inv_gamma[c] - 1.0).abs() < 1e-6 {
                                g
                            } else {
                                g.max(1e-7).powf(inv_gamma[c])
                            };
                            let log_boost = meta.gain_map_min[c] * (1.0 - gm_lin)
                                + meta.gain_map_max[c] * gm_lin;
                            hdr_lin[c] = ((base_lin[c] + meta.offset_sdr[c])
                                * 2.0f32.powf(log_boost)
                                - meta.offset_hdr[c])
                                .max(0.0);
                        }
                        let mapped = transform_rgb(&mat, hdr_lin);
                        row_out[s] = srgb_u8(shoulder(mapped[0]));
                        row_out[s + 1] = srgb_u8(shoulder(mapped[1]));
                        row_out[s + 2] = srgb_u8(shoulder(mapped[2]));
                        row_out[s + 3] = 255;
                    }
                });
        }
    }
    out
}

fn write_rgba_png(path: &Path, width: u32, height: u32, pixels: &[u8]) -> Result<()> {
    ensure!(
        pixels.len() == width as usize * height as usize * 4,
        "fallback preview buffer size mismatch"
    );
    let file = fs::File::create(path)
        .with_context(|| format!("Failed to create fallback preview {}", path.display()))?;
    let mut enc = png::Encoder::new(BufWriter::new(file), width, height);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.set_compression(png::Compression::Fast);
    let mut writer = enc
        .write_header()
        .context("Failed to write fallback preview PNG header")?;
    writer
        .write_image_data(pixels)
        .context("Failed to write fallback preview PNG pixels")?;
    writer
        .finish()
        .context("Failed to finish fallback preview PNG")?;
    Ok(())
}

/// Decode a preview pair for the non-viewport (GPUI image) fallback and write
/// SDR, tone-mapped HDR and gain-map PNGs consumed by the UI.
pub fn write_fallback_preview(decoded: &DecodedPreview) -> Result<FallbackPreviewFiles> {
    let sdr = render_fallback_sdr(decoded);
    let hdr = render_fallback_hdr(decoded);
    ensure!(
        decoded.gain_map.len() == decoded.gm_width as usize * decoded.gm_height as usize * 4,
        "fallback gain map buffer size mismatch"
    );
    let gainmap = decoded.gain_map.clone();
    let sdr_path = fallback_preview_path("sdr");
    let hdr_path = fallback_preview_path("hdr");
    let gainmap_path = fallback_preview_path("gainmap");
    let result = (|| -> Result<()> {
        write_rgba_png(&sdr_path, decoded.width, decoded.height, &sdr)?;
        write_rgba_png(&hdr_path, decoded.width, decoded.height, &hdr)?;
        write_rgba_png(&gainmap_path, decoded.gm_width, decoded.gm_height, &gainmap)?;
        Ok(())
    })();
    if let Err(err) = result {
        for path in [&sdr_path, &hdr_path, &gainmap_path] {
            let _ = fs::remove_file(path);
        }
        return Err(err);
    }
    Ok(FallbackPreviewFiles {
        sdr_path,
        hdr_path,
        gainmap_path,
        width: decoded.width,
        height: decoded.height,
    })
}

#[cfg(windows)]
pub fn query_window_display_hdr(hwnd_raw: isize) -> DisplayHdrInfo {
    use std::ffi::c_void;
    use std::mem::size_of;

    use windows::Win32::Devices::Display::{
        DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO,
        DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL, DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
        DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO, DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO,
        DISPLAYCONFIG_SDR_WHITE_LEVEL, DISPLAYCONFIG_SOURCE_DEVICE_NAME,
        DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QDC_ONLY_ACTIVE_PATHS,
        QueryDisplayConfig,
    };
    use windows::Win32::Foundation::{HWND, NO_ERROR};
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFOEXW, MonitorFromWindow,
    };

    if hwnd_raw == 0 {
        return fallback_display_info();
    }
    unsafe {
        let hwnd = HWND(hwnd_raw as *mut c_void);
        let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        if monitor.is_invalid() {
            return fallback_display_info();
        }
        let mut monitor_info = MONITORINFOEXW::default();
        monitor_info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        if !GetMonitorInfoW(monitor, &mut monitor_info.monitorInfo).as_bool() {
            return fallback_display_info();
        }
        let gdi_name = monitor_info.szDevice;

        let mut path_count = 0u32;
        let mut mode_count = 0u32;
        if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut path_count, &mut mode_count)
            != NO_ERROR
        {
            return fallback_display_info();
        }
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); path_count as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); mode_count as usize];
        if QueryDisplayConfig(
            QDC_ONLY_ACTIVE_PATHS,
            &mut path_count,
            paths.as_mut_ptr(),
            &mut mode_count,
            modes.as_mut_ptr(),
            None,
        ) != NO_ERROR
        {
            return fallback_display_info();
        }
        paths.truncate(path_count as usize);

        for path in &paths {
            let mut source_name = DISPLAYCONFIG_SOURCE_DEVICE_NAME::default();
            source_name.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME;
            source_name.header.size = size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32;
            source_name.header.adapterId = path.sourceInfo.adapterId;
            source_name.header.id = path.sourceInfo.id;
            if DisplayConfigGetDeviceInfo(&mut source_name.header) != 0 {
                continue;
            }
            if !wide_eq_until_nul(&source_name.viewGdiDeviceName, &gdi_name) {
                continue;
            }

            let mut adv = DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO::default();
            adv.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO;
            adv.header.size = size_of::<DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO>() as u32;
            adv.header.adapterId = path.targetInfo.adapterId;
            adv.header.id = path.targetInfo.id;
            let adv_ok = DisplayConfigGetDeviceInfo(&mut adv.header) == 0;

            let mut white = DISPLAYCONFIG_SDR_WHITE_LEVEL::default();
            white.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL;
            white.header.size = size_of::<DISPLAYCONFIG_SDR_WHITE_LEVEL>() as u32;
            white.header.adapterId = path.targetInfo.adapterId;
            white.header.id = path.targetInfo.id;
            let white_ok = DisplayConfigGetDeviceInfo(&mut white.header) == 0;

            let bitfield = if adv_ok {
                adv.Anonymous.Anonymous._bitfield
            } else {
                0
            };
            let hdr_supported = (bitfield & 1) != 0;
            let hdr_enabled = (bitfield & 2) != 0;
            let bits_per_channel = if adv_ok && adv.bitsPerColorChannel > 0 {
                adv.bitsPerColorChannel
            } else {
                8
            };
            let sdr_white_nits = if white_ok && white.SDRWhiteLevel > 0 {
                ((white.SDRWhiteLevel as f32 / 1000.0) * 80.0).clamp(80.0, 480.0)
            } else {
                80.0
            };
            return DisplayHdrInfo {
                hdr_supported,
                hdr_enabled,
                bits_per_channel,
                sdr_white_nits,
                edr_headroom: 0.0,
            };
        }
    }
    fallback_display_info()
}

#[cfg(not(windows))]
pub fn query_window_display_hdr(_hwnd_raw: isize) -> DisplayHdrInfo {
    fallback_display_info()
}

#[cfg(windows)]
fn wide_eq_until_nul(a: &[u16], b: &[u16]) -> bool {
    let end_a = a.iter().position(|&c| c == 0).unwrap_or(a.len());
    let end_b = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    a[..end_a]
        .iter()
        .zip(b[..end_b].iter())
        .all(|(&x, &y)| x == y)
        && end_a == end_b
}

#[cfg(windows)]
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(windows)]
pub struct HdrViewport {
    gpu: Arc<GpuContext>,
    hwnd: windows::Win32::Foundation::HWND,
    /// Kept in an Option so Drop can release the swap chain before DestroyWindow.
    surface: Option<wgpu::Surface<'static>>,
    config: wgpu::SurfaceConfiguration,
    is_hdr_surface: bool,
    display_info: DisplayHdrInfo,
    pipeline_bgl: wgpu::BindGroupLayout,
    pipeline_layout: wgpu::PipelineLayout,
    pipeline: wgpu::RenderPipeline,
    shader: wgpu::ShaderModule,
    sampler: wgpu::Sampler,
    uniform_buffer: wgpu::Buffer,
    bind_group: Option<wgpu::BindGroup>,
    textures: Option<PreviewTextures>,
    metadata: GainMapMetadata,
    sdr_mat: [f32; 9],
    hdr_mat: [f32; 9],
    use_direct_hdr: bool,
    image_aspect: f32,
    visible: bool,
    bounds: (i32, i32, u32, u32),
    last_hdr_check: std::time::Instant,
}

#[cfg(any(windows, target_os = "macos"))]
struct PreviewTextures {
    _sdr: wgpu::Texture,
    _hdr: wgpu::Texture,
    _gm: wgpu::Texture,
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct PreviewParams {
    dims: [f32; 4],
    mode: [f32; 4],
    gain_min: [f32; 4],
    gain_max: [f32; 4],
    inv_gamma: [f32; 4],
    off_sdr: [f32; 4],
    off_hdr: [f32; 4],
    mat_sdr0: [f32; 4],
    mat_sdr1: [f32; 4],
    mat_sdr2: [f32; 4],
    mat_hdr0: [f32; 4],
    mat_hdr1: [f32; 4],
    mat_hdr2: [f32; 4],
    flags: [u32; 4],
    edr: [f32; 4],
}

#[cfg(windows)]
fn choose_surface_config(
    caps: &wgpu::SurfaceCapabilities,
    display: DisplayHdrInfo,
    width: u32,
    height: u32,
) -> (wgpu::SurfaceConfiguration, bool) {
    let hdr_fmt = caps
        .format_capabilities
        .iter()
        .find(|fc| fc.format == wgpu::TextureFormat::Rgba16Float)
        .copied();
    let has_extended_linear = hdr_fmt
        .map(|fc| {
            fc.color_spaces
                .contains(wgpu::SurfaceColorSpaces::EXTENDED_SRGB_LINEAR)
        })
        .unwrap_or(false);
    let auto_hdr = caps.formats.contains(&wgpu::TextureFormat::Rgba16Float);
    let use_hdr = display.hdr_enabled && hdr_fmt.is_some() && (has_extended_linear || auto_hdr);
    let (format, color_space) = if use_hdr {
        let cs = if has_extended_linear {
            wgpu::SurfaceColorSpace::ExtendedSrgbLinear
        } else {
            wgpu::SurfaceColorSpace::Auto
        };
        (wgpu::TextureFormat::Rgba16Float, cs)
    } else {
        let format = if caps.formats.contains(&wgpu::TextureFormat::Bgra8UnormSrgb) {
            wgpu::TextureFormat::Bgra8UnormSrgb
        } else {
            caps.formats
                .iter()
                .copied()
                .find(|f| {
                    matches!(
                        f,
                        wgpu::TextureFormat::Bgra8UnormSrgb | wgpu::TextureFormat::Rgba8UnormSrgb
                    )
                })
                .or_else(|| caps.formats.first().copied())
                .unwrap_or(wgpu::TextureFormat::Bgra8UnormSrgb)
        };
        (format, wgpu::SurfaceColorSpace::Srgb)
    };
    let present_mode = if caps.present_modes.contains(&wgpu::PresentMode::Fifo) {
        wgpu::PresentMode::Fifo
    } else {
        caps.present_modes
            .first()
            .copied()
            .unwrap_or(wgpu::PresentMode::Fifo)
    };
    let alpha_mode = caps
        .alpha_modes
        .first()
        .copied()
        .unwrap_or(wgpu::CompositeAlphaMode::Opaque);
    (
        wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            color_space,
            width: width.max(1),
            height: height.max(1),
            present_mode,
            desired_maximum_frame_latency: 2,
            alpha_mode,
            view_formats: vec![],
        },
        use_hdr,
    )
}

#[cfg(any(windows, target_os = "macos"))]
fn create_preview_pipeline(
    device: &wgpu::Device,
    shader: &wgpu::ShaderModule,
    layout: &wgpu::PipelineLayout,
    format: wgpu::TextureFormat,
) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("hdr-preview-pipeline"),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module: shader,
            entry_point: Some("vs_main"),
            compilation_options: Default::default(),
            buffers: &[],
        },
        fragment: Some(wgpu::FragmentState {
            module: shader,
            entry_point: Some("fs_main"),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format,
                blend: Some(wgpu::BlendState::REPLACE),
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        multiview_mask: None,
        cache: None,
    })
}

#[cfg(any(windows, target_os = "macos"))]
fn upload_rgba8_texture(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    label: &str,
    width: u32,
    height: u32,
    rgba: &[u8],
) -> wgpu::Texture {
    let width_usize = width as usize;
    let height_usize = height as usize;
    let padded_row = (width_usize * 4).div_ceil(256) * 256;
    let mut padded = vec![0u8; padded_row * height_usize];
    padded
        .par_chunks_mut(padded_row)
        .enumerate()
        .for_each(|(y, row_out)| {
            let src = &rgba[y * width_usize * 4..(y + 1) * width_usize * 4];
            row_out[..src.len()].copy_from_slice(src);
        });
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
        texture_binding_view_dimension: None,
    });
    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture: &texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        &padded,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(padded_row as u32),
            rows_per_image: Some(height),
        },
        wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
    );
    texture
}

#[cfg(any(windows, target_os = "macos"))]
fn upload_rgba16f_texture(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    label: &str,
    width: u32,
    height: u32,
    rgba16f: &[u16],
) -> wgpu::Texture {
    let width_usize = width as usize;
    let height_usize = height as usize;
    let src_row_bytes = width_usize * 8;
    let padded_row = src_row_bytes.div_ceil(256) * 256;
    let raw_bytes: &[u8] = bytemuck::cast_slice(rgba16f);
    let mut padded = vec![0u8; padded_row * height_usize];
    padded
        .par_chunks_mut(padded_row)
        .enumerate()
        .for_each(|(y, row_out)| {
            let src = &raw_bytes[y * src_row_bytes..(y + 1) * src_row_bytes];
            row_out[..src.len()].copy_from_slice(src);
        });
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba16Float,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
        texture_binding_view_dimension: None,
    });
    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture: &texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        &padded,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(padded_row as u32),
            rows_per_image: Some(height),
        },
        wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
    );
    texture
}

#[cfg(windows)]
impl HdrViewport {
    pub fn new(gpu: Arc<GpuContext>, parent_hwnd: isize) -> Result<Self> {
        use std::ffi::c_void;
        use std::num::NonZeroIsize;
        use std::sync::Once;

        use raw_window_handle::{
            RawDisplayHandle, RawWindowHandle, Win32WindowHandle, WindowsDisplayHandle,
        };
        use windows::Win32::Foundation::{HINSTANCE, HWND};
        use windows::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows::Win32::UI::WindowsAndMessaging::{
            CS_HREDRAW, CS_VREDRAW, CreateWindowExW, HCURSOR, IDC_ARROW, LoadCursorW,
            RegisterClassExW, WINDOW_EX_STYLE, WNDCLASSEXW, WS_CHILD, WS_CLIPSIBLINGS,
        };
        use windows::core::PCWSTR;

        static REGISTER_ONCE: Once = Once::new();

        if parent_hwnd == 0 {
            bail!("Invalid parent HWND");
        }

        let (hwnd, hinstance) = unsafe {
            let module = GetModuleHandleW(None)
                .map_err(|e| anyhow::anyhow!("GetModuleHandleW failed: {e}"))?;
            let hinstance = HINSTANCE(module.0);
            REGISTER_ONCE.call_once(|| {
                let class_name = wide("UltraHdrViewportChild");
                let wc = WNDCLASSEXW {
                    cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                    style: CS_HREDRAW | CS_VREDRAW,
                    lpfnWndProc: Some(viewport_wnd_proc),
                    hInstance: hinstance,
                    hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or(HCURSOR(std::ptr::null_mut())),
                    lpszClassName: PCWSTR(class_name.as_ptr()),
                    ..Default::default()
                };
                let _ = RegisterClassExW(&wc);
            });

            let class_name = wide("UltraHdrViewportChild");
            let title = wide("");
            let parent = HWND(parent_hwnd as *mut c_void);
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR(class_name.as_ptr()),
                PCWSTR(title.as_ptr()),
                WS_CHILD | WS_CLIPSIBLINGS,
                0,
                0,
                1,
                1,
                Some(parent),
                None,
                Some(hinstance),
                None,
            )
            .map_err(|e| anyhow::anyhow!("CreateWindowExW failed: {e}"))?;
            (hwnd, hinstance)
        };

        let hwnd_nz =
            NonZeroIsize::new(hwnd.0 as isize).context("Child window produced null HWND")?;
        let mut raw_window_handle = Win32WindowHandle::new(hwnd_nz);
        raw_window_handle.hinstance = NonZeroIsize::new(hinstance.0 as isize);
        let target = wgpu::SurfaceTargetUnsafe::RawHandle {
            raw_display_handle: Some(RawDisplayHandle::Windows(WindowsDisplayHandle::new())),
            raw_window_handle: RawWindowHandle::Win32(raw_window_handle),
        };
        let surface: wgpu::Surface<'static> = unsafe {
            gpu.instance
                .create_surface_unsafe(target)
                .map_err(|e| anyhow::anyhow!("create_surface_unsafe failed: {e}"))
        }?;

        let caps = surface.get_capabilities(&gpu.adapter);
        if caps.formats.is_empty() && caps.format_capabilities.is_empty() {
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::DestroyWindow(hwnd);
            }
            bail!("GPU adapter cannot present to the child viewport window");
        }
        let display_info = query_window_display_hdr(hwnd.0 as isize);
        let (config, is_hdr_surface) = choose_surface_config(&caps, display_info, 1, 1);

        let device = &gpu.device;
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("hdr-preview-shader"),
            source: wgpu::ShaderSource::Wgsl(include_str!("hdr_preview.wgsl").into()),
        });
        let pipeline_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("hdr-preview-bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 4,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("hdr-preview-layout"),
            bind_group_layouts: &[Some(&pipeline_bgl)],
            immediate_size: 0,
        });
        let pipeline = create_preview_pipeline(device, &shader, &pipeline_layout, config.format);
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("hdr-preview-sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let uniform_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("hdr-preview-uniform"),
            size: std::mem::size_of::<PreviewParams>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        surface.configure(device, &config);

        Ok(Self {
            gpu,
            hwnd,
            surface: Some(surface),
            config,
            is_hdr_surface,
            display_info,
            pipeline_bgl,
            pipeline_layout,
            pipeline,
            shader,
            sampler,
            uniform_buffer,
            bind_group: None,
            textures: None,
            metadata: GainMapMetadata {
                gain_map_min: [0.0; 3],
                gain_map_max: [0.0; 3],
                gamma: [1.0; 3],
                offset_sdr: [0.0; 3],
                offset_hdr: [0.0; 3],
                hdr_capacity_min: 0.0,
                hdr_capacity_max: 0.0,
                use_base_color_space: true,
                backward_direction: false,
            },
            sdr_mat: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
            hdr_mat: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
            use_direct_hdr: false,
            image_aspect: 1.0,
            visible: false,
            bounds: (0, 0, 0, 0),
            last_hdr_check: std::time::Instant::now(),
        })
    }

    pub fn set_visible(&mut self, visible: bool) {
        if self.visible == visible {
            return;
        }
        self.visible = visible;
        unsafe {
            use windows::Win32::UI::WindowsAndMessaging::{SW_HIDE, SW_SHOWNA, ShowWindow};
            let cmd = if visible { SW_SHOWNA } else { SW_HIDE };
            let _ = ShowWindow(self.hwnd, cmd);
        }
    }

    pub fn sync_bounds(&mut self, x: i32, y: i32, w: u32, h: u32) -> DisplayHdrInfo {
        let w = w.max(1);
        let h = h.max(1);
        let moved = self.bounds != (x, y, w, h);
        if moved {
            self.bounds = (x, y, w, h);
            unsafe {
                use windows::Win32::UI::WindowsAndMessaging::{
                    SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos,
                };
                let _ = SetWindowPos(
                    self.hwnd,
                    None,
                    x,
                    y,
                    w as i32,
                    h as i32,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
        }
        let now = std::time::Instant::now();
        let should_query = moved
            || now.duration_since(self.last_hdr_check) >= std::time::Duration::from_millis(500);
        if should_query {
            self.last_hdr_check = now;
            let new_info = query_window_display_hdr(self.hwnd.0 as isize);
            let info_changed = new_info != self.display_info;
            if info_changed {
                self.display_info = new_info;
            }
            if info_changed || self.config.width != w || self.config.height != h {
                self.configure_surface_for(w, h);
            }
        }
        self.display_info
    }

    fn configure_surface_for(&mut self, width: u32, height: u32) {
        let Some(surface) = self.surface.as_ref() else {
            return;
        };
        let caps = surface.get_capabilities(&self.gpu.adapter);
        if caps.formats.is_empty() && caps.format_capabilities.is_empty() {
            return;
        }
        let (config, is_hdr_surface) =
            choose_surface_config(&caps, self.display_info, width, height);
        let format_changed =
            config.format != self.config.format || config.color_space != self.config.color_space;
        surface.configure(&self.gpu.device, &config);
        self.config = config;
        self.is_hdr_surface = is_hdr_surface;
        if format_changed {
            self.pipeline = create_preview_pipeline(
                &self.gpu.device,
                &self.shader,
                &self.pipeline_layout,
                self.config.format,
            );
        }
    }

    pub fn upload_preview(&mut self, decoded: &DecodedPreview) {
        let device = &self.gpu.device;
        let queue = &self.gpu.queue;
        let sdr_tex = upload_rgba8_texture(
            device,
            queue,
            "preview-sdr-base",
            decoded.width,
            decoded.height,
            &decoded.sdr_base,
        );
        let (hdr_tex, use_direct_hdr) = match &decoded.hdr_buffer {
            PreviewHdrBuffer::GainMapBaseRgba8(rgba8) => (
                upload_rgba8_texture(
                    device,
                    queue,
                    "preview-hdr-base",
                    decoded.width,
                    decoded.height,
                    rgba8,
                ),
                false,
            ),
            PreviewHdrBuffer::DirectLinearRgba16F(rgba16f) => (
                upload_rgba16f_texture(
                    device,
                    queue,
                    "preview-hdr-linear",
                    decoded.width,
                    decoded.height,
                    rgba16f,
                ),
                true,
            ),
        };
        let gm_tex = upload_rgba8_texture(
            device,
            queue,
            "preview-gain-map",
            decoded.gm_width,
            decoded.gm_height,
            &decoded.gain_map,
        );
        let sdr_view = sdr_tex.create_view(&wgpu::TextureViewDescriptor::default());
        let hdr_view = hdr_tex.create_view(&wgpu::TextureViewDescriptor::default());
        let gm_view = gm_tex.create_view(&wgpu::TextureViewDescriptor::default());
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("hdr-preview-bind-group"),
            layout: &self.pipeline_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: self.uniform_buffer.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&sdr_view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(&hdr_view),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::TextureView(&gm_view),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
            ],
        });
        self.textures = Some(PreviewTextures {
            _sdr: sdr_tex,
            _hdr: hdr_tex,
            _gm: gm_tex,
        });
        self.bind_group = Some(bind_group);
        self.metadata = decoded.metadata;
        self.sdr_mat = gamut_matrix(decoded.sdr_gamut, ColorGamut::Srgb);
        self.hdr_mat = gamut_matrix(decoded.hdr_gamut, ColorGamut::Srgb);
        self.use_direct_hdr = use_direct_hdr;
        self.image_aspect = decoded.width as f32 / decoded.height.max(1) as f32;
    }

    pub fn render(&mut self, mode: PreviewMode, split_pos: f32) {
        if !self.visible || self.bind_group.is_none() {
            return;
        }
        let width = self.config.width.max(1);
        let height = self.config.height.max(1);
        let mode_code = match mode {
            PreviewMode::Sdr => 0.0,
            PreviewMode::Hdr => 1.0,
            PreviewMode::Split => 2.0,
            PreviewMode::GainMap => 3.0,
        };
        let sdr_white_scale = (self.display_info.sdr_white_nits / 80.0).clamp(1.0, 6.0);
        let meta = self.metadata;
        let inv_gamma = meta
            .gamma
            .map(|g| if g.abs() > 1e-12 { 1.0 / g } else { 1.0 });
        let params = PreviewParams {
            dims: [
                width as f32,
                height as f32,
                width as f32 / height as f32,
                self.image_aspect.max(0.01),
            ],
            mode: [
                split_pos.clamp(0.0, 1.0),
                if self.is_hdr_surface { 1.0 } else { 0.0 },
                sdr_white_scale,
                mode_code,
            ],
            gain_min: [
                meta.gain_map_min[0],
                meta.gain_map_min[1],
                meta.gain_map_min[2],
                0.0,
            ],
            gain_max: [
                meta.gain_map_max[0],
                meta.gain_map_max[1],
                meta.gain_map_max[2],
                0.0,
            ],
            inv_gamma: [inv_gamma[0], inv_gamma[1], inv_gamma[2], 0.0],
            off_sdr: [
                meta.offset_sdr[0],
                meta.offset_sdr[1],
                meta.offset_sdr[2],
                0.0,
            ],
            off_hdr: [
                meta.offset_hdr[0],
                meta.offset_hdr[1],
                meta.offset_hdr[2],
                0.0,
            ],
            mat_sdr0: [self.sdr_mat[0], self.sdr_mat[1], self.sdr_mat[2], 0.0],
            mat_sdr1: [self.sdr_mat[3], self.sdr_mat[4], self.sdr_mat[5], 0.0],
            mat_sdr2: [self.sdr_mat[6], self.sdr_mat[7], self.sdr_mat[8], 0.0],
            mat_hdr0: [self.hdr_mat[0], self.hdr_mat[1], self.hdr_mat[2], 0.0],
            mat_hdr1: [self.hdr_mat[3], self.hdr_mat[4], self.hdr_mat[5], 0.0],
            mat_hdr2: [self.hdr_mat[6], self.hdr_mat[7], self.hdr_mat[8], 0.0],
            flags: [u32::from(self.use_direct_hdr), 0, 0, 0],
            edr: [0.0; 4],
        };
        self.gpu
            .queue
            .write_buffer(&self.uniform_buffer, 0, bytemuck::bytes_of(&params));

        let mut frame = None;
        for attempt in 0..2 {
            let Some(surface) = self.surface.as_ref() else {
                return;
            };
            match surface.get_current_texture() {
                wgpu::CurrentSurfaceTexture::Success(f)
                | wgpu::CurrentSurfaceTexture::Suboptimal(f) => {
                    frame = Some(f);
                    break;
                }
                wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                    if attempt == 0 {
                        self.configure_surface_for(width, height);
                    } else {
                        return;
                    }
                }
                wgpu::CurrentSurfaceTexture::Timeout
                | wgpu::CurrentSurfaceTexture::Occluded
                | wgpu::CurrentSurfaceTexture::Validation => return,
            }
        }
        let Some(frame) = frame else {
            return;
        };
        let Some(bind_group) = self.bind_group.as_ref() else {
            return;
        };
        let view = frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = self
            .gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("hdr-preview-encoder"),
            });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("hdr-preview-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, bind_group, &[]);
            pass.draw(0..3, 0..1);
        }
        self.gpu.queue.submit(Some(encoder.finish()));
        self.gpu.queue.present(frame);
    }

    pub fn display_info(&self) -> DisplayHdrInfo {
        self.display_info
    }

    pub fn is_hdr_surface(&self) -> bool {
        self.is_hdr_surface
    }
}

#[cfg(windows)]
impl Drop for HdrViewport {
    fn drop(&mut self) {
        self.bind_group = None;
        self.textures = None;
        // Drop the swap chain before destroying the HWND it presents to.
        self.surface = None;
        unsafe {
            use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

#[cfg(windows)]
unsafe extern "system" fn viewport_wnd_proc(
    hwnd: windows::Win32::Foundation::HWND,
    msg: u32,
    wparam: windows::Win32::Foundation::WPARAM,
    lparam: windows::Win32::Foundation::LPARAM,
) -> windows::Win32::Foundation::LRESULT {
    use windows::Win32::Foundation::LRESULT;
    use windows::Win32::UI::WindowsAndMessaging::{
        DefWindowProcW, HTTRANSPARENT, WM_ERASEBKGND, WM_NCHITTEST,
    };
    match msg {
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_ERASEBKGND => LRESULT(1),
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use super::*;
    use gpui_kit::{App, NativeView, Window};
    use objc2::rc::Retained;
    use objc2::{MainThreadOnly, msg_send};
    use objc2_app_kit::NSView;
    use objc2_foundation::{NSPoint, NSRect, NSSize};
    use objc2_quartz_core::CAMetalLayer;
    use std::ffi::c_void;
    use std::ptr::NonNull;
    use std::time::{Duration, Instant};

    fn headroom_from_info(info: &wgpu::DisplayHdrInfo) -> (f32, f32) {
        let current = info
            .headroom
            .and_then(|h| h.current)
            .filter(|v| v.is_finite())
            .unwrap_or(1.0)
            .max(1.0);
        let potential = info
            .headroom
            .and_then(|h| h.potential)
            .filter(|v| v.is_finite())
            .unwrap_or(current)
            .max(current)
            .max(1.0);
        (current, potential)
    }

    fn edr_capable(info: &wgpu::DisplayHdrInfo) -> bool {
        let (current, potential) = headroom_from_info(info);
        potential > 1.001
            || current > 1.001
            || info
                .coarse
                .and_then(|c| c.high_dynamic_range)
                .unwrap_or(false)
    }

    fn choose_macos_surface_config(
        caps: &wgpu::SurfaceCapabilities,
        edr_capable: bool,
        width: u32,
        height: u32,
    ) -> (wgpu::SurfaceConfiguration, bool) {
        let hdr_fmt = caps
            .format_capabilities
            .iter()
            .find(|fc| fc.format == wgpu::TextureFormat::Rgba16Float)
            .copied();
        let has_extended_linear = hdr_fmt
            .map(|fc| {
                fc.color_spaces
                    .contains(wgpu::SurfaceColorSpaces::EXTENDED_SRGB_LINEAR)
            })
            .unwrap_or(false);
        let auto_hdr = caps.formats.contains(&wgpu::TextureFormat::Rgba16Float);
        let use_hdr = edr_capable && hdr_fmt.is_some() && (has_extended_linear || auto_hdr);
        let (format, color_space) = if use_hdr {
            let color_space = if has_extended_linear {
                wgpu::SurfaceColorSpace::ExtendedSrgbLinear
            } else {
                wgpu::SurfaceColorSpace::Auto
            };
            (wgpu::TextureFormat::Rgba16Float, color_space)
        } else {
            let format = if caps.formats.contains(&wgpu::TextureFormat::Bgra8UnormSrgb) {
                wgpu::TextureFormat::Bgra8UnormSrgb
            } else {
                caps.formats
                    .iter()
                    .copied()
                    .find(|f| {
                        matches!(
                            f,
                            wgpu::TextureFormat::Bgra8UnormSrgb
                                | wgpu::TextureFormat::Rgba8UnormSrgb
                        )
                    })
                    .or_else(|| caps.formats.first().copied())
                    .unwrap_or(wgpu::TextureFormat::Bgra8UnormSrgb)
            };
            (format, wgpu::SurfaceColorSpace::Srgb)
        };
        let present_mode = if caps.present_modes.contains(&wgpu::PresentMode::Fifo) {
            wgpu::PresentMode::Fifo
        } else {
            caps.present_modes
                .first()
                .copied()
                .unwrap_or(wgpu::PresentMode::Fifo)
        };
        let alpha_mode = caps
            .alpha_modes
            .first()
            .copied()
            .unwrap_or(wgpu::CompositeAlphaMode::Opaque);
        (
            wgpu::SurfaceConfiguration {
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                format,
                color_space,
                width: width.max(1),
                height: height.max(1),
                present_mode,
                desired_maximum_frame_latency: 2,
                alpha_mode,
                view_formats: vec![],
            },
            use_hdr,
        )
    }

    fn macos_display_info(
        surface: &wgpu::Surface<'static>,
        adapter: &wgpu::Adapter,
        is_hdr_surface: bool,
    ) -> DisplayHdrInfo {
        if !is_hdr_surface {
            return fallback_display_info();
        }
        let raw = surface.display_hdr_info(adapter);
        let (current, _potential) = headroom_from_info(&raw);
        DisplayHdrInfo {
            hdr_supported: true,
            hdr_enabled: true,
            bits_per_channel: 16,
            sdr_white_nits: 80.0,
            edr_headroom: current,
        }
    }

    pub struct HdrViewport {
        gpu: Arc<GpuContext>,
        surface: Option<wgpu::Surface<'static>>,
        _layer: Retained<CAMetalLayer>,
        native_view: NativeView,
        config: wgpu::SurfaceConfiguration,
        is_hdr_surface: bool,
        display_info: DisplayHdrInfo,
        pipeline_bgl: wgpu::BindGroupLayout,
        pipeline_layout: wgpu::PipelineLayout,
        pipeline: wgpu::RenderPipeline,
        shader: wgpu::ShaderModule,
        sampler: wgpu::Sampler,
        uniform_buffer: wgpu::Buffer,
        bind_group: Option<wgpu::BindGroup>,
        textures: Option<PreviewTextures>,
        metadata: GainMapMetadata,
        sdr_mat: [f32; 9],
        hdr_mat: [f32; 9],
        use_direct_hdr: bool,
        image_aspect: f32,
        last_hdr_check: Instant,
    }

    impl HdrViewport {
        pub fn new(gpu: Arc<GpuContext>, window: &mut Window, cx: &mut App) -> Result<Self> {
            let frame = NSRect {
                origin: NSPoint { x: 0.0, y: 0.0 },
                size: NSSize {
                    width: 1.0,
                    height: 1.0,
                },
            };
            let mtm = objc2::MainThreadMarker::new()
                .context("macOS EDR viewport must be created on the main thread")?;
            let view = NSView::initWithFrame(NSView::alloc(mtm), frame);
            let layer = CAMetalLayer::new();
            let _: () = unsafe { msg_send![&*view, setWantsLayer: true] };
            let _: () = unsafe { msg_send![&*view, setLayer: &*layer] };

            let view_ptr = Retained::as_ptr(&view) as *mut c_void;
            let layer_ptr = Retained::as_ptr(&layer) as *mut c_void;
            let native_view = unsafe {
                NativeView::new(
                    NonNull::new(view_ptr).context("macOS HDR view pointer is null")?,
                    window,
                    cx,
                )
                .context("Failed to attach macOS HDR native view")?
            };

            let surface = unsafe {
                gpu.instance
                    .create_surface_unsafe(wgpu::SurfaceTargetUnsafe::CoreAnimationLayer(layer_ptr))
            }
            .map_err(|e| anyhow::anyhow!("Failed to create macOS EDR surface: {e}"))?;
            let caps = surface.get_capabilities(&gpu.adapter);
            if caps.formats.is_empty() && caps.format_capabilities.is_empty() {
                bail!("GPU adapter cannot present to the macOS HDR layer");
            }
            let raw_info = surface.display_hdr_info(&gpu.adapter);
            let (config, is_hdr_surface) =
                choose_macos_surface_config(&caps, edr_capable(&raw_info), 1, 1);

            let device = &gpu.device;
            let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("hdr-preview-shader"),
                source: wgpu::ShaderSource::Wgsl(include_str!("hdr_preview.wgsl").into()),
            });
            let pipeline_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("hdr-preview-bgl"),
                entries: &[
                    wgpu::BindGroupLayoutEntry {
                        binding: 0,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Buffer {
                            ty: wgpu::BufferBindingType::Uniform,
                            has_dynamic_offset: false,
                            min_binding_size: None,
                        },
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 1,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Texture {
                            sample_type: wgpu::TextureSampleType::Float { filterable: true },
                            view_dimension: wgpu::TextureViewDimension::D2,
                            multisampled: false,
                        },
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 2,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Texture {
                            sample_type: wgpu::TextureSampleType::Float { filterable: true },
                            view_dimension: wgpu::TextureViewDimension::D2,
                            multisampled: false,
                        },
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 3,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Texture {
                            sample_type: wgpu::TextureSampleType::Float { filterable: true },
                            view_dimension: wgpu::TextureViewDimension::D2,
                            multisampled: false,
                        },
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 4,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                        count: None,
                    },
                ],
            });
            let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("hdr-preview-layout"),
                bind_group_layouts: &[Some(&pipeline_bgl)],
                immediate_size: 0,
            });
            let pipeline =
                create_preview_pipeline(device, &shader, &pipeline_layout, config.format);
            let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
                label: Some("hdr-preview-sampler"),
                address_mode_u: wgpu::AddressMode::ClampToEdge,
                address_mode_v: wgpu::AddressMode::ClampToEdge,
                address_mode_w: wgpu::AddressMode::ClampToEdge,
                mag_filter: wgpu::FilterMode::Linear,
                min_filter: wgpu::FilterMode::Linear,
                ..Default::default()
            });
            let uniform_buffer = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("hdr-preview-uniform"),
                size: std::mem::size_of::<PreviewParams>() as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });

            surface.configure(device, &config);
            let display_info = macos_display_info(&surface, &gpu.adapter, is_hdr_surface);
            if std::env::var_os("ULTRAHDR_DEBUG_HDR").is_some() {
                eprintln!(
                    "macOS HDR viewport: format={:?} color_space={:?} hdr_surface={} info={:?}",
                    config.format, config.color_space, is_hdr_surface, display_info
                );
            }
            Ok(Self {
                gpu,
                surface: Some(surface),
                _layer: layer,
                native_view,
                config,
                is_hdr_surface,
                display_info,
                pipeline_bgl,
                pipeline_layout,
                pipeline,
                shader,
                sampler,
                uniform_buffer,
                bind_group: None,
                textures: None,
                metadata: GainMapMetadata {
                    gain_map_min: [0.0; 3],
                    gain_map_max: [0.0; 3],
                    gamma: [1.0; 3],
                    offset_sdr: [0.0; 3],
                    offset_hdr: [0.0; 3],
                    hdr_capacity_min: 0.0,
                    hdr_capacity_max: 0.0,
                    use_base_color_space: true,
                    backward_direction: false,
                },
                sdr_mat: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
                hdr_mat: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
                use_direct_hdr: false,
                image_aspect: 1.0,
                last_hdr_check: Instant::now(),
            })
        }

        pub fn native_view(&self) -> NativeView {
            self.native_view.clone()
        }

        pub fn set_visible(&mut self, _visible: bool) {}

        pub fn sync_bounds(&mut self, _x: i32, _y: i32, w: u32, h: u32) -> DisplayHdrInfo {
            let w = w.max(1);
            let h = h.max(1);
            let now = Instant::now();
            let due = now.duration_since(self.last_hdr_check) >= Duration::from_millis(500);
            if self.config.width != w || self.config.height != h || due {
                self.last_hdr_check = now;
                let Some(surface) = self.surface.as_ref() else {
                    return self.display_info;
                };
                let caps = surface.get_capabilities(&self.gpu.adapter);
                if !(caps.formats.is_empty() && caps.format_capabilities.is_empty()) {
                    let raw = surface.display_hdr_info(&self.gpu.adapter);
                    let (config, is_hdr_surface) =
                        choose_macos_surface_config(&caps, edr_capable(&raw), w, h);
                    let changed = config.format != self.config.format
                        || config.color_space != self.config.color_space
                        || config.width != self.config.width
                        || config.height != self.config.height;
                    if changed {
                        let format_changed = config.format != self.config.format
                            || config.color_space != self.config.color_space;
                        surface.configure(&self.gpu.device, &config);
                        self.config = config;
                        self.is_hdr_surface = is_hdr_surface;
                        if format_changed {
                            self.pipeline = create_preview_pipeline(
                                &self.gpu.device,
                                &self.shader,
                                &self.pipeline_layout,
                                self.config.format,
                            );
                        }
                        self.display_info =
                            macos_display_info(surface, &self.gpu.adapter, self.is_hdr_surface);
                        if std::env::var_os("ULTRAHDR_DEBUG_HDR").is_some() {
                            eprintln!(
                                "macOS HDR viewport sync: {}x{} format={:?} color_space={:?} hdr_surface={} info={:?}",
                                w,
                                h,
                                self.config.format,
                                self.config.color_space,
                                self.is_hdr_surface,
                                self.display_info
                            );
                        }
                    }
                }
            }
            self.display_info
        }

        pub fn upload_preview(&mut self, decoded: &DecodedPreview) {
            let device = &self.gpu.device;
            let queue = &self.gpu.queue;
            let sdr_tex = upload_rgba8_texture(
                device,
                queue,
                "preview-sdr-base",
                decoded.width,
                decoded.height,
                &decoded.sdr_base,
            );
            let (hdr_tex, use_direct_hdr) = match &decoded.hdr_buffer {
                PreviewHdrBuffer::GainMapBaseRgba8(rgba8) => (
                    upload_rgba8_texture(
                        device,
                        queue,
                        "preview-hdr-base",
                        decoded.width,
                        decoded.height,
                        rgba8,
                    ),
                    false,
                ),
                PreviewHdrBuffer::DirectLinearRgba16F(rgba16f) => (
                    upload_rgba16f_texture(
                        device,
                        queue,
                        "preview-hdr-linear",
                        decoded.width,
                        decoded.height,
                        rgba16f,
                    ),
                    true,
                ),
            };
            let gm_tex = upload_rgba8_texture(
                device,
                queue,
                "preview-gain-map",
                decoded.gm_width,
                decoded.gm_height,
                &decoded.gain_map,
            );
            let sdr_view = sdr_tex.create_view(&wgpu::TextureViewDescriptor::default());
            let hdr_view = hdr_tex.create_view(&wgpu::TextureViewDescriptor::default());
            let gm_view = gm_tex.create_view(&wgpu::TextureViewDescriptor::default());
            let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("hdr-preview-bind-group"),
                layout: &self.pipeline_bgl,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: self.uniform_buffer.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(&sdr_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: wgpu::BindingResource::TextureView(&hdr_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 3,
                        resource: wgpu::BindingResource::TextureView(&gm_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 4,
                        resource: wgpu::BindingResource::Sampler(&self.sampler),
                    },
                ],
            });
            self.textures = Some(PreviewTextures {
                _sdr: sdr_tex,
                _hdr: hdr_tex,
                _gm: gm_tex,
            });
            self.bind_group = Some(bind_group);
            self.metadata = decoded.metadata;
            self.sdr_mat = gamut_matrix(decoded.sdr_gamut, ColorGamut::Srgb);
            self.hdr_mat = gamut_matrix(decoded.hdr_gamut, ColorGamut::Srgb);
            self.use_direct_hdr = use_direct_hdr;
            self.image_aspect = decoded.width as f32 / decoded.height.max(1) as f32;
        }

        pub fn render(&mut self, mode: PreviewMode, split_pos: f32) {
            if self.bind_group.is_none() {
                return;
            }
            let width = self.config.width.max(1);
            let height = self.config.height.max(1);
            let mode_code = match mode {
                PreviewMode::Sdr => 0.0,
                PreviewMode::Hdr => 1.0,
                PreviewMode::Split => 2.0,
                PreviewMode::GainMap => 3.0,
            };
            // Apple EDR is display-referred: 1.0 is the display's current SDR
            // white. Keep the decoded reference white at 1.0 and compress
            // highlights into the live EDR headroom in the shader.
            let headroom = if self.is_hdr_surface {
                self.display_info.edr_headroom.max(1.0)
            } else {
                1.0
            };
            let meta = self.metadata;
            let inv_gamma = meta
                .gamma
                .map(|g| if g.abs() > 1e-12 { 1.0 / g } else { 1.0 });
            let params = PreviewParams {
                dims: [
                    width as f32,
                    height as f32,
                    width as f32 / height as f32,
                    self.image_aspect.max(0.01),
                ],
                mode: [
                    split_pos.clamp(0.0, 1.0),
                    if self.is_hdr_surface { 1.0 } else { 0.0 },
                    1.0,
                    mode_code,
                ],
                gain_min: [
                    meta.gain_map_min[0],
                    meta.gain_map_min[1],
                    meta.gain_map_min[2],
                    0.0,
                ],
                gain_max: [
                    meta.gain_map_max[0],
                    meta.gain_map_max[1],
                    meta.gain_map_max[2],
                    0.0,
                ],
                inv_gamma: [inv_gamma[0], inv_gamma[1], inv_gamma[2], 0.0],
                off_sdr: [
                    meta.offset_sdr[0],
                    meta.offset_sdr[1],
                    meta.offset_sdr[2],
                    0.0,
                ],
                off_hdr: [
                    meta.offset_hdr[0],
                    meta.offset_hdr[1],
                    meta.offset_hdr[2],
                    0.0,
                ],
                mat_sdr0: [self.sdr_mat[0], self.sdr_mat[1], self.sdr_mat[2], 0.0],
                mat_sdr1: [self.sdr_mat[3], self.sdr_mat[4], self.sdr_mat[5], 0.0],
                mat_sdr2: [self.sdr_mat[6], self.sdr_mat[7], self.sdr_mat[8], 0.0],
                mat_hdr0: [self.hdr_mat[0], self.hdr_mat[1], self.hdr_mat[2], 0.0],
                mat_hdr1: [self.hdr_mat[3], self.hdr_mat[4], self.hdr_mat[5], 0.0],
                mat_hdr2: [self.hdr_mat[6], self.hdr_mat[7], self.hdr_mat[8], 0.0],
                flags: [u32::from(self.use_direct_hdr), 0, 0, 0],
                edr: [headroom, 1.0, 0.0, 0.0],
            };
            self.gpu
                .queue
                .write_buffer(&self.uniform_buffer, 0, bytemuck::bytes_of(&params));

            let mut frame = None;
            for attempt in 0..2 {
                let Some(surface) = self.surface.as_ref() else {
                    return;
                };
                match surface.get_current_texture() {
                    wgpu::CurrentSurfaceTexture::Success(f)
                    | wgpu::CurrentSurfaceTexture::Suboptimal(f) => {
                        frame = Some(f);
                        break;
                    }
                    wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                        if attempt == 0 {
                            surface.configure(&self.gpu.device, &self.config);
                        } else {
                            return;
                        }
                    }
                    wgpu::CurrentSurfaceTexture::Timeout
                    | wgpu::CurrentSurfaceTexture::Occluded
                    | wgpu::CurrentSurfaceTexture::Validation => return,
                }
            }
            let Some(frame) = frame else {
                return;
            };
            let Some(bind_group) = self.bind_group.as_ref() else {
                return;
            };
            let view = frame
                .texture
                .create_view(&wgpu::TextureViewDescriptor::default());
            let mut encoder =
                self.gpu
                    .device
                    .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                        label: Some("hdr-preview-encoder"),
                    });
            {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("hdr-preview-pass"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                pass.set_pipeline(&self.pipeline);
                pass.set_bind_group(0, bind_group, &[]);
                pass.draw(0..3, 0..1);
            }
            self.gpu.queue.submit(Some(encoder.finish()));
            self.gpu.queue.present(frame);
        }

        pub fn display_info(&self) -> DisplayHdrInfo {
            self.display_info
        }

        pub fn is_hdr_surface(&self) -> bool {
            self.is_hdr_surface
        }
    }

    impl Drop for HdrViewport {
        fn drop(&mut self) {
            self.bind_group = None;
            self.textures = None;
            self.surface = None;
        }
    }
}

#[cfg(target_os = "macos")]
pub use macos::HdrViewport;

#[cfg(all(not(windows), not(target_os = "macos")))]
pub struct HdrViewport {
    _private: (),
}

#[cfg(all(not(windows), not(target_os = "macos")))]
impl HdrViewport {
    pub fn new(_gpu: Arc<GpuContext>, _parent_hwnd: isize) -> Result<Self> {
        bail!("HDR viewport is not supported on this platform")
    }

    pub fn set_visible(&mut self, _visible: bool) {}

    pub fn sync_bounds(&mut self, _x: i32, _y: i32, _w: u32, _h: u32) -> DisplayHdrInfo {
        fallback_display_info()
    }

    pub fn upload_preview(&mut self, _decoded: &DecodedPreview) {}

    pub fn render(&mut self, _mode: PreviewMode, _split_pos: f32) {}

    pub fn display_info(&self) -> DisplayHdrInfo {
        fallback_display_info()
    }

    pub fn is_hdr_surface(&self) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_preview_pair_supports_16bit_pq_png() {
        let temp_dir = std::env::temp_dir().join(format!(
            "ultrahdr-desktop-preview-png-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&temp_dir);
        fs::create_dir_all(&temp_dir).unwrap();

        let w = 16u32;
        let h = 16u32;
        let sdr_pixels = vec![128u8; (w * h * 3) as usize];
        let mut sdr_jpeg = Vec::new();
        let mut enc = jpeg_encoder::Encoder::new(&mut sdr_jpeg, 90);
        enc.set_sampling_factor(jpeg_encoder::SamplingFactor::F_1_1);
        enc.encode(
            &sdr_pixels,
            w as u16,
            h as u16,
            jpeg_encoder::ColorType::Rgb,
        )
        .expect("encode SDR JPEG");

        let mut linear = Vec::with_capacity((w * h * 3) as usize);
        for y in 0..h {
            let v = if y < h / 2 { 6.0f32 } else { 0.5f32 };
            for _ in 0..w {
                linear.extend_from_slice(&[v, v, v]);
            }
        }
        let hdr_png = ultrahdr_hdr_io::encode_hdr_png_pq(
            w,
            h,
            ultrahdr_hdr_io::HdrGamut::Bt2020,
            &linear,
            None,
        )
        .expect("encode PQ PNG");

        let sdr_path = temp_dir.join("p.jpg");
        let hdr_path = temp_dir.join("p-hdr.png");
        fs::write(&sdr_path, &sdr_jpeg).unwrap();
        fs::write(&hdr_path, &hdr_png).unwrap();

        let preview = decode_preview_pair(&sdr_path, &hdr_path).expect("decode PQ PNG preview");
        assert_eq!(preview.width, w);
        assert_eq!(preview.height, h);
        assert_eq!(preview.gm_width, w);
        assert_eq!(preview.gm_height, h);
        assert_eq!(preview.hdr_gamut, ColorGamut::Bt2020);
        assert_eq!(preview.sdr_base.len(), (w * h * 4) as usize);
        assert_eq!(preview.gain_map.len(), (w * h * 4) as usize);
        match &preview.hdr_buffer {
            PreviewHdrBuffer::DirectLinearRgba16F(buf) => {
                assert_eq!(buf.len(), (w * h * 4) as usize);
                // Top pixel is ~6.0 (> 1.0 half-float 0x3C00)
                assert!(buf[0] > 0x3C00);
            }
            PreviewHdrBuffer::GainMapBaseRgba8(_) => {
                panic!("expected DirectLinearRgba16F for PQ PNG preview");
            }
        }
        assert!(preview.metadata.gain_map_max[0] > 3.0);

        let fallback_sdr = render_fallback_sdr(&preview);
        assert!((fallback_sdr[0] as i32 - 128).abs() <= 4);
        let fallback_hdr = render_fallback_hdr(&preview);
        let top_luma = fallback_hdr[0] as i32;
        let bottom_luma = fallback_hdr[((h / 2) * w * 4) as usize] as i32;
        assert!(
            top_luma > bottom_luma + 20,
            "tone-mapped HDR preview should separate the bright and dark halves ({top_luma} vs {bottom_luma})"
        );

        let fallback = write_fallback_preview(&preview).expect("write fallback preview PNGs");
        assert_eq!(fallback.width, w);
        assert_eq!(fallback.height, h);
        for path in [
            &fallback.sdr_path,
            &fallback.hdr_path,
            &fallback.gainmap_path,
        ] {
            let bytes = fs::read(path).expect("read fallback PNG");
            assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
            assert!(bytes.len() > 64);
            let _ = fs::remove_file(path);
        }

        let _ = fs::remove_dir_all(&temp_dir);
    }
}
