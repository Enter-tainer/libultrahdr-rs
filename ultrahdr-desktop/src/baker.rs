//! Pure-Rust multi-core Rayon UltraHDR GainMap baker.
//! Decodes all 3 JPEGs in parallel with `zune-jpeg`, computes log2 gain in FP32 with
//! exact `libultrahdr` color matrices, encodes the GainMap JPEG with `jpeg-encoder`
//! (true 4:4:4 RGB or 4:0:0 grayscale), and losslessly muxes onto the original SDR bitstream.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use anyhow::{Context, Result, bail, ensure};
use jpeg_encoder::{ColorType as EncColorType, Encoder as JpegEnc, SamplingFactor};
use rayon::prelude::*;
use ultrahdr_hdr_io::{HdrContainer, decode_hdr_linear, detect_container};
use zune_jpeg::JpegDecoder;
use zune_jpeg::zune_core::bytestream::ZCursor;
use zune_jpeg::zune_core::colorspace::ColorSpace;
use zune_jpeg::zune_core::options::DecoderOptions;

use crate::gpu::GpuContext;
use crate::jpeg::{
    ColorGamut, GAIN_OFFSET, GainMapMetadata, SDR_WHITE_NITS, detect_icc_color_gamut,
    mux_ultra_hdr_jpeg, parse_jpeg_image, parse_ultra_hdr_jpeg,
};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BakeConfig {
    /// GainMap JPEG quality (1..=100)
    pub gainmap_quality: u8,
    /// GainMap downscale factor (1 = full, 2 = half, 4 = quarter)
    pub scale: u32,
    /// True = 3-channel RGB 4:4:4 GainMap; false = single-channel 4:0:0 grayscale GainMap
    pub multichannel: bool,
    /// Optional target peak brightness in nits (inherits from source HDR metadata if None)
    pub target_peak_nits: Option<f32>,
}

impl Default for BakeConfig {
    fn default() -> Self {
        Self {
            gainmap_quality: 90,
            scale: 2,
            multichannel: true,
            target_peak_nits: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct BakeOutcome {
    pub out_path: PathBuf,
    pub total_bytes: usize,
    pub base_bytes: usize,
    pub gainmap_bytes: usize,
    pub gm_width: u32,
    pub gm_height: u32,
    pub gm_subsampling: &'static str,
    pub target_peak_nits: f32,
    pub backend_label: String,
    pub elapsed_ms: f64,
    pub decode_ms: f64,
    pub compute_ms: f64,
    pub encode_ms: f64,
}

pub(crate) fn srgb_to_linear_lut() -> &'static [f32; 256] {
    static LUT: OnceLock<[f32; 256]> = OnceLock::new();
    LUT.get_or_init(|| {
        let mut t = [0.0f32; 256];
        for (i, slot) in t.iter_mut().enumerate() {
            let c = i as f32 / 255.0;
            *slot = if c <= 0.04045 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            };
        }
        t
    })
}

#[inline]
fn srgb_to_linear(c: f32) -> f32 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

// Row-major 3x3 gamut conversion matrices matching libultrahdr/lib/src/gainmapmath.cpp
const MAT_IDENTITY: [f32; 9] = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0];
const MAT_BT709_TO_P3: [f32; 9] = [
    0.822462, 0.177537, 0.000001, 0.033194, 0.966807, -0.000001, 0.017083, 0.072398, 0.91052,
];
const MAT_BT709_TO_BT2020: [f32; 9] = [
    0.627404, 0.329282, 0.043314, 0.069097, 0.919541, 0.011362, 0.016392, 0.088013, 0.895595,
];
const MAT_P3_TO_BT709: [f32; 9] = [
    1.22494, -0.22494, 0.0, -0.042057, 1.042057, 0.0, -0.019638, -0.078636, 1.098274,
];
const MAT_P3_TO_BT2020: [f32; 9] = [
    0.753833, 0.198597, 0.04757, 0.045744, 0.941777, 0.012479, -0.00121, 0.017601, 0.983608,
];
const MAT_BT2020_TO_BT709: [f32; 9] = [
    1.660491, -0.587641, -0.07285, -0.124551, 1.1329, -0.008349, -0.018151, -0.100579, 1.11873,
];
const MAT_BT2020_TO_P3: [f32; 9] = [
    1.343578, -0.282179, -0.061399, -0.065298, 1.075788, -0.01049, 0.002822, -0.019598, 1.016777,
];

pub(crate) fn gamut_matrix(from: ColorGamut, to: ColorGamut) -> [f32; 9] {
    match (from, to) {
        (ColorGamut::Srgb, ColorGamut::DisplayP3) => MAT_BT709_TO_P3,
        (ColorGamut::Srgb, ColorGamut::Bt2020) => MAT_BT709_TO_BT2020,
        (ColorGamut::DisplayP3, ColorGamut::Srgb) => MAT_P3_TO_BT709,
        (ColorGamut::DisplayP3, ColorGamut::Bt2020) => MAT_P3_TO_BT2020,
        (ColorGamut::Bt2020, ColorGamut::Srgb) => MAT_BT2020_TO_BT709,
        (ColorGamut::Bt2020, ColorGamut::DisplayP3) => MAT_BT2020_TO_P3,
        _ => MAT_IDENTITY,
    }
}

fn luma_weights(gamut: ColorGamut) -> [f32; 3] {
    match gamut {
        ColorGamut::Srgb => [0.212639, 0.715169, 0.072192],
        ColorGamut::DisplayP3 => [0.2289746, 0.6917385, 0.0792869],
        ColorGamut::Bt2020 => [0.2627, 0.677998, 0.059302],
    }
}

#[inline]
pub(crate) fn compute_gain_scalar(sdr_nits: f32, hdr_nits: f32) -> f32 {
    let g = ((hdr_nits + GAIN_OFFSET) / (sdr_nits + GAIN_OFFSET)).log2();
    if sdr_nits < (2.0 / 255.0) {
        g.min(2.3)
    } else {
        g
    }
}

fn decode_jpeg_rgb(bytes: &[u8]) -> Result<(Vec<u8>, u32, u32)> {
    let opts = DecoderOptions::default()
        .jpeg_set_out_colorspace(ColorSpace::RGB)
        .set_max_width(65_535)
        .set_max_height(65_535);
    let mut dec = JpegDecoder::new_with_options(ZCursor::new(bytes), opts);
    let pixels = dec
        .decode()
        .context("Failed to decode JPEG with zune-jpeg")?;
    let info = dec.info().context("Missing decoded JPEG info")?;
    Ok((pixels, u32::from(info.width), u32::from(info.height)))
}

#[inline]
fn sample_box_rgb(
    pixels: &[u8],
    full_w: usize,
    full_h: usize,
    gx: usize,
    gy: usize,
    scale: usize,
) -> [f32; 3] {
    if scale == 1 {
        let idx = (gy * full_w + gx) * 3;
        return [
            pixels[idx] as f32 / 255.0,
            pixels[idx + 1] as f32 / 255.0,
            pixels[idx + 2] as f32 / 255.0,
        ];
    }
    let x0 = gx * scale;
    let y0 = gy * scale;
    let x1 = (x0 + scale).min(full_w);
    let y1 = (y0 + scale).min(full_h);
    let mut r = 0u32;
    let mut g = 0u32;
    let mut b = 0u32;
    let mut count = 0u32;
    for py in y0..y1 {
        let row = py * full_w;
        for px in x0..x1 {
            let idx = (row + px) * 3;
            r += u32::from(pixels[idx]);
            g += u32::from(pixels[idx + 1]);
            b += u32::from(pixels[idx + 2]);
            count += 1;
        }
    }
    let inv = 1.0 / (count as f32 * 255.0);
    [r as f32 * inv, g as f32 * inv, b as f32 * inv]
}

#[inline]
fn sample_bilinear_rgb(pixels: &[u8], w: usize, h: usize, u: f32, v: f32) -> [f32; 3] {
    let fx = (u * w as f32 - 0.5).clamp(0.0, (w - 1) as f32);
    let fy = (v * h as f32 - 0.5).clamp(0.0, (h - 1) as f32);
    let x0 = fx.floor() as usize;
    let y0 = fy.floor() as usize;
    let x1 = (x0 + 1).min(w - 1);
    let y1 = (y0 + 1).min(h - 1);
    let tx = fx - x0 as f32;
    let ty = fy - y0 as f32;

    let i00 = (y0 * w + x0) * 3;
    let i10 = (y0 * w + x1) * 3;
    let i01 = (y1 * w + x0) * 3;
    let i11 = (y1 * w + x1) * 3;

    let w00 = (1.0 - tx) * (1.0 - ty);
    let w10 = tx * (1.0 - ty);
    let w01 = (1.0 - tx) * ty;
    let w11 = tx * ty;
    let inv255 = 1.0 / 255.0;

    [
        (pixels[i00] as f32 * w00
            + pixels[i10] as f32 * w10
            + pixels[i01] as f32 * w01
            + pixels[i11] as f32 * w11)
            * inv255,
        (pixels[i00 + 1] as f32 * w00
            + pixels[i10 + 1] as f32 * w10
            + pixels[i01 + 1] as f32 * w01
            + pixels[i11 + 1] as f32 * w11)
            * inv255,
        (pixels[i00 + 2] as f32 * w00
            + pixels[i10 + 2] as f32 * w10
            + pixels[i01 + 2] as f32 * w01
            + pixels[i11 + 2] as f32 * w11)
            * inv255,
    ]
}

#[inline]
fn sample_box_linear_rgb(
    linear_rgb: &[f32],
    full_w: usize,
    full_h: usize,
    gx: usize,
    gy: usize,
    scale: usize,
) -> [f32; 3] {
    if scale == 1 {
        let idx = (gy * full_w + gx) * 3;
        return [linear_rgb[idx], linear_rgb[idx + 1], linear_rgb[idx + 2]];
    }
    let x0 = gx * scale;
    let y0 = gy * scale;
    let x1 = (x0 + scale).min(full_w);
    let y1 = (y0 + scale).min(full_h);
    let mut r = 0.0f32;
    let mut g = 0.0f32;
    let mut b = 0.0f32;
    let mut count = 0u32;
    for py in y0..y1 {
        let row = py * full_w;
        for px in x0..x1 {
            let idx = (row + px) * 3;
            r += linear_rgb[idx];
            g += linear_rgb[idx + 1];
            b += linear_rgb[idx + 2];
            count += 1;
        }
    }
    let inv = 1.0 / count.max(1) as f32;
    [r * inv, g * inv, b * inv]
}

#[allow(clippy::too_many_arguments)]
fn bake_linear_hdr_pair(
    t0: Instant,
    sdr_bytes: &[u8],
    sdr_parsed: &crate::jpeg::ParsedJpegImage<'_>,
    hdr_bytes: &[u8],
    container: HdrContainer,
    out_path: &Path,
    cfg: &BakeConfig,
    scale: usize,
) -> Result<BakeOutcome> {
    let full_w = sdr_parsed.width as usize;
    let full_h = sdr_parsed.height as usize;

    // 1. Decode HDR PNG/JXL and SDR JPEG in parallel
    let t_dec0 = Instant::now();
    let (hdr_res, sdr_res) = rayon::join(
        || decode_hdr_linear(hdr_bytes),
        || decode_jpeg_rgb(sdr_bytes),
    );
    let decoded = hdr_res
        .with_context(|| format!("Failed to decode {} HDR image", container.short_label()))?;
    let (sdr_base_px, sb_w, sb_h) = sdr_res?;
    if sb_w as usize != full_w || sb_h as usize != full_h {
        bail!("Decoded SDR dimensions mismatch header dimensions");
    }
    if decoded.width as usize != full_w || decoded.height as usize != full_h {
        bail!(
            "Resolution mismatch: HDR {} is {}x{}, SDR is {}x{}",
            container.short_label(),
            decoded.width,
            decoded.height,
            full_w,
            full_h
        );
    }
    let decode_ms = t_dec0.elapsed().as_secs_f64() * 1000.0;

    let hdr_gamut = ColorGamut::from(decoded.gamut);
    let sdr_gamut = sdr_parsed
        .icc_profile
        .as_deref()
        .and_then(detect_icc_color_gamut)
        .unwrap_or(ColorGamut::DisplayP3);
    let mat = gamut_matrix(hdr_gamut, sdr_gamut);
    let luma_w = luma_weights(sdr_gamut);
    let is_identity_mat = hdr_gamut == sdr_gamut;

    // 2. Pass 1: GainMap computation in FP32 log2 domain (CPU Rayon)
    let t_comp0 = Instant::now();
    let gm_w = (full_w / scale).max(1);
    let gm_h = (full_h / scale).max(1);
    let channels = if cfg.multichannel { 3usize } else { 1usize };
    let row_stride = gm_w * channels;
    let lut = srgb_to_linear_lut();

    let mut gain_f32 = vec![0.0f32; gm_w * gm_h * channels];
    let (raw_min, raw_max) = gain_f32
        .par_chunks_mut(row_stride)
        .enumerate()
        .fold(
            || ([1e9f32; 3], [-1e9f32; 3]),
            |(mut mn, mut mx), (gy, row)| {
                for gx in 0..gm_w {
                    let sdr_base_lin = if scale == 1 {
                        let idx = (gy * full_w + gx) * 3;
                        [
                            lut[sdr_base_px[idx] as usize],
                            lut[sdr_base_px[idx + 1] as usize],
                            lut[sdr_base_px[idx + 2] as usize],
                        ]
                    } else {
                        let sb = sample_box_rgb(&sdr_base_px, full_w, full_h, gx, gy, scale);
                        [
                            srgb_to_linear(sb[0]),
                            srgb_to_linear(sb[1]),
                            srgb_to_linear(sb[2]),
                        ]
                    };

                    let mut hdr_lin =
                        sample_box_linear_rgb(&decoded.linear_rgb, full_w, full_h, gx, gy, scale);
                    if !is_identity_mat {
                        let r = (mat[0] * hdr_lin[0] + mat[1] * hdr_lin[1] + mat[2] * hdr_lin[2])
                            .max(0.0);
                        let g = (mat[3] * hdr_lin[0] + mat[4] * hdr_lin[1] + mat[5] * hdr_lin[2])
                            .max(0.0);
                        let b = (mat[6] * hdr_lin[0] + mat[7] * hdr_lin[1] + mat[8] * hdr_lin[2])
                            .max(0.0);
                        hdr_lin = [r, g, b];
                    } else {
                        hdr_lin = [
                            hdr_lin[0].max(0.0),
                            hdr_lin[1].max(0.0),
                            hdr_lin[2].max(0.0),
                        ];
                    }

                    if cfg.multichannel {
                        let base = gx * 3;
                        for c in 0..3 {
                            let val = compute_gain_scalar(
                                sdr_base_lin[c] * SDR_WHITE_NITS,
                                hdr_lin[c] * SDR_WHITE_NITS,
                            );
                            row[base + c] = val;
                            mn[c] = mn[c].min(val);
                            mx[c] = mx[c].max(val);
                        }
                    } else {
                        let sdr_y = (sdr_base_lin[0] * luma_w[0]
                            + sdr_base_lin[1] * luma_w[1]
                            + sdr_base_lin[2] * luma_w[2])
                            * SDR_WHITE_NITS;
                        let hdr_y = (hdr_lin[0] * luma_w[0]
                            + hdr_lin[1] * luma_w[1]
                            + hdr_lin[2] * luma_w[2])
                            * SDR_WHITE_NITS;
                        let val = compute_gain_scalar(sdr_y, hdr_y);
                        row[gx] = val;
                        mn[0] = mn[0].min(val);
                        mx[0] = mx[0].max(val);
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

    let (mut min_log2, mut max_log2) = if cfg.multichannel {
        (
            raw_min[0].min(raw_min[1]).min(raw_min[2]),
            raw_max[0].max(raw_max[1]).max(raw_max[2]),
        )
    } else {
        (raw_min[0], raw_max[0])
    };
    min_log2 = min_log2.clamp(-14.3, 15.6);
    max_log2 = max_log2.clamp(-14.3, 15.6);
    if (max_log2 - min_log2).abs() < 1e-6 {
        max_log2 += 0.1;
    }

    // 3. Pass 2: parallel affine map to u8 [0..=255]
    let inv_range = 255.0 / (max_log2 - min_log2);
    let mut gm_u8 = vec![0u8; gain_f32.len()];
    gm_u8
        .par_iter_mut()
        .zip(gain_f32.par_iter())
        .for_each(|(dst, &g)| {
            let mapped = ((g - min_log2) * inv_range + 0.5).clamp(0.0, 255.0);
            *dst = mapped as u8;
        });
    let compute_ms = t_comp0.elapsed().as_secs_f64() * 1000.0;

    // 4. Encode GainMap JPEG (true 4:4:4 RGB or 4:0:0 grayscale)
    let t_enc0 = Instant::now();
    let mut gm_jpeg = Vec::with_capacity(gm_u8.len() / 4);
    let mut enc = JpegEnc::new(&mut gm_jpeg, cfg.gainmap_quality);
    let (color_type, gm_subsampling) = if cfg.multichannel {
        enc.set_sampling_factor(SamplingFactor::F_1_1);
        (EncColorType::Rgb, "4:4:4")
    } else {
        (EncColorType::Luma, "4:0:0")
    };
    enc.encode(&gm_u8, gm_w as u16, gm_h as u16, color_type)
        .context("Failed to encode GainMap JPEG")?;
    let encode_ms = t_enc0.elapsed().as_secs_f64() * 1000.0;

    // 5. Losslessly mux onto original SDR JPEG bitstream
    let target_peak =
        cfg.target_peak_nits
            .filter(|&v| v > 0.0)
            .unwrap_or(if decoded.measured_peak_nits > 0.0 {
                decoded.measured_peak_nits
            } else {
                1600.0
            });
    let hdr_capacity_max = (target_peak / SDR_WHITE_NITS).log2().max(0.0);

    let out_meta = GainMapMetadata {
        gain_map_min: [min_log2; 3],
        gain_map_max: [max_log2; 3],
        gamma: [1.0; 3],
        offset_sdr: [GAIN_OFFSET; 3],
        offset_hdr: [GAIN_OFFSET; 3],
        hdr_capacity_min: 0.0,
        hdr_capacity_max,
        use_base_color_space: true,
        backward_direction: false,
    };

    let output = mux_ultra_hdr_jpeg(sdr_bytes, sdr_parsed, &gm_jpeg, &out_meta)?;
    if let Some(parent) = out_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    fs::write(out_path, &output)
        .with_context(|| format!("Failed to write {}", out_path.display()))?;

    let total_bytes = output.len();
    let gainmap_bytes = gm_jpeg.len();
    let base_bytes = total_bytes.saturating_sub(gainmap_bytes);
    let backend_label = format!(
        "CPU · Rayon ({} {})",
        container.short_label(),
        decoded.transfer.short_label()
    );

    Ok(BakeOutcome {
        out_path: out_path.to_path_buf(),
        total_bytes,
        base_bytes,
        gainmap_bytes,
        gm_width: gm_w as u32,
        gm_height: gm_h as u32,
        gm_subsampling,
        target_peak_nits: target_peak,
        backend_label,
        elapsed_ms: t0.elapsed().as_secs_f64() * 1000.0,
        decode_ms,
        compute_ms,
        encode_ms,
    })
}

/// Bake a single SDR + HDR UltraHDR pair into `out_path` using all CPU cores via Rayon.
pub fn bake_pair(
    sdr_path: &Path,
    hdr_path: &Path,
    out_path: &Path,
    cfg: &BakeConfig,
) -> Result<BakeOutcome> {
    bake_pair_with_gpu(sdr_path, hdr_path, out_path, cfg, None)
}

/// Bake a single SDR + HDR UltraHDR pair, preferring the wgpu compute pipeline
/// when available and transparently falling back to Rayon CPU if it errors.
pub fn bake_pair_with_gpu(
    sdr_path: &Path,
    hdr_path: &Path,
    out_path: &Path,
    cfg: &BakeConfig,
    gpu: Option<&GpuContext>,
) -> Result<BakeOutcome> {
    let t0 = Instant::now();
    ensure!(
        (1..=100).contains(&cfg.gainmap_quality),
        "GainMap quality must be 1..=100"
    );
    let scale = cfg.scale.max(1) as usize;

    let (sdr_bytes, hdr_bytes) = rayon::join(
        || fs::read(sdr_path).with_context(|| format!("Failed to read {}", sdr_path.display())),
        || fs::read(hdr_path).with_context(|| format!("Failed to read {}", hdr_path.display())),
    );
    let sdr_bytes = sdr_bytes?;
    let hdr_bytes = hdr_bytes?;

    let sdr_parsed = parse_jpeg_image(&sdr_bytes, 0)
        .with_context(|| format!("Invalid SDR JPEG: {}", sdr_path.display()))?;

    if let Some(container) = detect_container(&hdr_bytes) {
        return bake_linear_hdr_pair(
            t0,
            &sdr_bytes,
            &sdr_parsed,
            &hdr_bytes,
            container,
            out_path,
            cfg,
            scale,
        );
    }

    let hdr_parsed = parse_ultra_hdr_jpeg(&hdr_bytes)
        .with_context(|| format!("Missing UltraHDR gain map in {}", hdr_path.display()))?;

    if hdr_parsed.metadata.backward_direction {
        bail!("HDR-as-base gain maps are not supported");
    }
    let full_w = sdr_parsed.width as usize;
    let full_h = sdr_parsed.height as usize;
    if hdr_parsed.primary.width as usize != full_w || hdr_parsed.primary.height as usize != full_h {
        bail!(
            "Resolution mismatch: HDR is {}x{}, SDR is {}x{}",
            hdr_parsed.primary.width,
            hdr_parsed.primary.height,
            full_w,
            full_h
        );
    }

    let hdr_gamut = hdr_parsed.gamut.unwrap_or(ColorGamut::DisplayP3);
    let sdr_gamut = sdr_parsed
        .icc_profile
        .as_deref()
        .and_then(detect_icc_color_gamut)
        .unwrap_or(ColorGamut::DisplayP3);
    let mat = gamut_matrix(hdr_gamut, sdr_gamut);
    let luma_w = luma_weights(sdr_gamut);

    // 1. Decode all 3 JPEGs in parallel with zune-jpeg
    let t_dec0 = Instant::now();
    let ((hdr_base_res, hdr_gm_res), sdr_base_res) = rayon::join(
        || {
            rayon::join(
                || decode_jpeg_rgb(hdr_parsed.primary_bytes),
                || decode_jpeg_rgb(hdr_parsed.gain_map_bytes),
            )
        },
        || decode_jpeg_rgb(&sdr_bytes),
    );
    let (hdr_base_px, hb_w, hb_h) = hdr_base_res?;
    let (hdr_gm_px, hgm_w, hgm_h) = hdr_gm_res?;
    let (sdr_base_px, sb_w, sb_h) = sdr_base_res?;
    if hb_w as usize != full_w
        || hb_h as usize != full_h
        || sb_w as usize != full_w
        || sb_h as usize != full_h
    {
        bail!("Decoded dimensions mismatch header dimensions");
    }
    let decode_ms = t_dec0.elapsed().as_secs_f64() * 1000.0;

    // 2. Pass 1: GainMap computation in FP32 log2 domain (GPU preferred, CPU fallback)
    let t_comp0 = Instant::now();
    let gm_w = (full_w / scale).max(1);
    let gm_h = (full_h / scale).max(1);
    let channels = if cfg.multichannel { 3usize } else { 1usize };
    let gpu_outcome = if let Some(gpu) = gpu {
        match gpu.compute_gainmap_gpu(
            &hdr_base_px,
            &hdr_gm_px,
            &sdr_base_px,
            full_w,
            full_h,
            hgm_w as usize,
            hgm_h as usize,
            gm_w,
            gm_h,
            scale,
            cfg.multichannel,
            &hdr_parsed.metadata,
            mat,
            luma_w,
        ) {
            Ok(out) => Some((out, gpu.short_label())),
            Err(_) => None,
        }
    } else {
        None
    };
    let compute_cpu = || -> (Vec<u8>, f32, f32) {
        let mut gain_f32 = vec![0.0f32; gm_w * gm_h * channels];

        let src_min = hdr_parsed.metadata.gain_map_min;
        let src_max = hdr_parsed.metadata.gain_map_max;
        let src_inv_gamma = [
            1.0 / hdr_parsed.metadata.gamma[0],
            1.0 / hdr_parsed.metadata.gamma[1],
            1.0 / hdr_parsed.metadata.gamma[2],
        ];
        let src_off_sdr = hdr_parsed.metadata.offset_sdr;
        let src_off_hdr = hdr_parsed.metadata.offset_hdr;
        let lut = srgb_to_linear_lut();
        let is_identity_mat = hdr_gamut == sdr_gamut;
        let gm_exact = hgm_w as usize == gm_w && hgm_h as usize == gm_h && scale == 1;
        let row_stride = gm_w * channels;

        let (raw_min, raw_max) = gain_f32
            .par_chunks_mut(row_stride)
            .enumerate()
            .fold(
                || ([1e9f32; 3], [-1e9f32; 3]),
                |(mut mn, mut mx), (gy, row)| {
                    let v = ((gy as f32 + 0.5) * scale as f32 / full_h as f32).clamp(0.0, 1.0);
                    for gx in 0..gm_w {
                        let (hdr_base_lin, sdr_base_lin) = if scale == 1 {
                            let idx = (gy * full_w + gx) * 3;
                            (
                                [
                                    lut[hdr_base_px[idx] as usize],
                                    lut[hdr_base_px[idx + 1] as usize],
                                    lut[hdr_base_px[idx + 2] as usize],
                                ],
                                [
                                    lut[sdr_base_px[idx] as usize],
                                    lut[sdr_base_px[idx + 1] as usize],
                                    lut[sdr_base_px[idx + 2] as usize],
                                ],
                            )
                        } else {
                            let hb = sample_box_rgb(&hdr_base_px, full_w, full_h, gx, gy, scale);
                            let sb = sample_box_rgb(&sdr_base_px, full_w, full_h, gx, gy, scale);
                            (
                                [
                                    srgb_to_linear(hb[0]),
                                    srgb_to_linear(hb[1]),
                                    srgb_to_linear(hb[2]),
                                ],
                                [
                                    srgb_to_linear(sb[0]),
                                    srgb_to_linear(sb[1]),
                                    srgb_to_linear(sb[2]),
                                ],
                            )
                        };

                        let gm_enc = if gm_exact {
                            let idx = (gy * full_w + gx) * 3;
                            [
                                hdr_gm_px[idx] as f32 / 255.0,
                                hdr_gm_px[idx + 1] as f32 / 255.0,
                                hdr_gm_px[idx + 2] as f32 / 255.0,
                            ]
                        } else {
                            let u =
                                ((gx as f32 + 0.5) * scale as f32 / full_w as f32).clamp(0.0, 1.0);
                            sample_bilinear_rgb(&hdr_gm_px, hgm_w as usize, hgm_h as usize, u, v)
                        };

                        let mut hdr_lin = [0.0f32; 3];
                        for c in 0..3 {
                            let gm_lin = if (src_inv_gamma[c] - 1.0).abs() < 1e-6 {
                                gm_enc[c].clamp(0.0, 1.0)
                            } else {
                                gm_enc[c].clamp(0.0, 1.0).powf(src_inv_gamma[c])
                            };
                            let log_boost = src_min[c] * (1.0 - gm_lin) + src_max[c] * gm_lin;
                            hdr_lin[c] = ((hdr_base_lin[c] + src_off_sdr[c]) * log_boost.exp2()
                                - src_off_hdr[c])
                                .max(0.0);
                        }

                        if !is_identity_mat {
                            let r =
                                (mat[0] * hdr_lin[0] + mat[1] * hdr_lin[1] + mat[2] * hdr_lin[2])
                                    .max(0.0);
                            let g =
                                (mat[3] * hdr_lin[0] + mat[4] * hdr_lin[1] + mat[5] * hdr_lin[2])
                                    .max(0.0);
                            let b =
                                (mat[6] * hdr_lin[0] + mat[7] * hdr_lin[1] + mat[8] * hdr_lin[2])
                                    .max(0.0);
                            hdr_lin = [r, g, b];
                        }

                        if cfg.multichannel {
                            let base = gx * 3;
                            for c in 0..3 {
                                let val = compute_gain_scalar(
                                    sdr_base_lin[c] * SDR_WHITE_NITS,
                                    hdr_lin[c] * SDR_WHITE_NITS,
                                );
                                row[base + c] = val;
                                mn[c] = mn[c].min(val);
                                mx[c] = mx[c].max(val);
                            }
                        } else {
                            let sdr_y = (sdr_base_lin[0] * luma_w[0]
                                + sdr_base_lin[1] * luma_w[1]
                                + sdr_base_lin[2] * luma_w[2])
                                * SDR_WHITE_NITS;
                            let hdr_y = (hdr_lin[0] * luma_w[0]
                                + hdr_lin[1] * luma_w[1]
                                + hdr_lin[2] * luma_w[2])
                                * SDR_WHITE_NITS;
                            let val = compute_gain_scalar(sdr_y, hdr_y);
                            row[gx] = val;
                            mn[0] = mn[0].min(val);
                            mx[0] = mx[0].max(val);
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

        let (mut min_log2, mut max_log2) = if cfg.multichannel {
            (
                raw_min[0].min(raw_min[1]).min(raw_min[2]),
                raw_max[0].max(raw_max[1]).max(raw_max[2]),
            )
        } else {
            (raw_min[0], raw_max[0])
        };
        min_log2 = min_log2.clamp(-14.3, 15.6);
        max_log2 = max_log2.clamp(-14.3, 15.6);
        if (max_log2 - min_log2).abs() < 1e-6 {
            max_log2 += 0.1;
        }

        // 3. Pass 2: parallel affine map to u8 [0..=255]
        let inv_range = 255.0 / (max_log2 - min_log2);
        let mut gm_u8 = vec![0u8; gain_f32.len()];
        gm_u8
            .par_iter_mut()
            .zip(gain_f32.par_iter())
            .for_each(|(dst, &g)| {
                let mapped = ((g - min_log2) * inv_range + 0.5).clamp(0.0, 255.0);
                *dst = mapped as u8;
            });
        (gm_u8, min_log2, max_log2)
    };
    let (gm_u8, min_log2, max_log2, backend_label) = match gpu_outcome {
        Some(((bytes, min_log2, max_log2), label)) => (bytes, min_log2, max_log2, label),
        None => {
            let (bytes, min_log2, max_log2) = compute_cpu();
            (bytes, min_log2, max_log2, "CPU · Rayon".to_string())
        }
    };
    let compute_ms = t_comp0.elapsed().as_secs_f64() * 1000.0;

    // 4. Encode GainMap JPEG (true 4:4:4 RGB or 4:0:0 grayscale)
    let t_enc0 = Instant::now();
    let mut gm_jpeg = Vec::with_capacity(gm_u8.len() / 4);
    let mut enc = JpegEnc::new(&mut gm_jpeg, cfg.gainmap_quality);
    let (color_type, gm_subsampling) = if cfg.multichannel {
        enc.set_sampling_factor(SamplingFactor::F_1_1);
        (EncColorType::Rgb, "4:4:4")
    } else {
        (EncColorType::Luma, "4:0:0")
    };
    enc.encode(&gm_u8, gm_w as u16, gm_h as u16, color_type)
        .context("Failed to encode GainMap JPEG")?;
    let encode_ms = t_enc0.elapsed().as_secs_f64() * 1000.0;

    // 5. Losslessly mux onto original SDR JPEG bitstream
    let src_peak = hdr_parsed.metadata.target_peak_nits();
    let target_peak = cfg
        .target_peak_nits
        .filter(|&v| v > 0.0)
        .unwrap_or(if src_peak > 0.0 { src_peak } else { 1600.0 });
    let hdr_capacity_max = (target_peak / SDR_WHITE_NITS).log2().max(0.0);

    let out_meta = GainMapMetadata {
        gain_map_min: [min_log2; 3],
        gain_map_max: [max_log2; 3],
        gamma: [1.0; 3],
        offset_sdr: [GAIN_OFFSET; 3],
        offset_hdr: [GAIN_OFFSET; 3],
        hdr_capacity_min: 0.0,
        hdr_capacity_max,
        use_base_color_space: true,
        backward_direction: false,
    };

    let output = mux_ultra_hdr_jpeg(&sdr_bytes, &sdr_parsed, &gm_jpeg, &out_meta)?;
    if let Some(parent) = out_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    fs::write(out_path, &output)
        .with_context(|| format!("Failed to write {}", out_path.display()))?;

    let total_bytes = output.len();
    let gainmap_bytes = gm_jpeg.len();
    let base_bytes = total_bytes.saturating_sub(gainmap_bytes);

    Ok(BakeOutcome {
        out_path: out_path.to_path_buf(),
        total_bytes,
        base_bytes,
        gainmap_bytes,
        gm_width: gm_w as u32,
        gm_height: gm_h as u32,
        gm_subsampling,
        target_peak_nits: target_peak,
        backend_label,
        elapsed_ms: t0.elapsed().as_secs_f64() * 1000.0,
        decode_ms,
        compute_ms,
        encode_ms,
    })
}

static PREVIEW_GEN: AtomicU64 = AtomicU64::new(1);

fn next_preview_gen() -> u64 {
    PREVIEW_GEN.fetch_add(1, Ordering::Relaxed)
}

/// Extract the embedded GainMap JPEG from an UltraHDR file into a uniquely named temp file
/// so GPUI's path-keyed image cache never serves a stale preview after re-baking.
pub fn extract_gainmap_preview_temp(uhdr_path: &Path) -> Result<PathBuf> {
    let bytes = fs::read(uhdr_path)?;
    if let Some(container) = detect_container(&bytes) {
        bail!(
            "{} 源图不含内嵌 GainMap，请使用 HDR 视口或导出成片后查看",
            container.short_label()
        );
    }
    let parsed = parse_ultra_hdr_jpeg(&bytes)
        .with_context(|| format!("No GainMap found in {}", uhdr_path.display()))?;
    let stem = uhdr_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("preview");
    let gen_id = next_preview_gen();
    let temp_path = std::env::temp_dir().join(format!("ultrahdr-gm-preview-{stem}-{gen_id}.jpg"));
    fs::write(&temp_path, parsed.gain_map_bytes)?;
    Ok(temp_path)
}

/// Copy a baked output JPEG to a uniquely named temp file so GPUI's path-keyed image cache
/// displays the freshly baked image after re-baking an existing output path.
pub fn copy_output_preview_temp(out_path: &Path) -> Result<PathBuf> {
    let stem = out_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("output");
    let gen_id = next_preview_gen();
    let temp_path = std::env::temp_dir().join(format!("ultrahdr-out-preview-{stem}-{gen_id}.jpg"));
    fs::copy(out_path, &temp_path)?;
    Ok(temp_path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bake_sdr_jpeg_with_16bit_pq_png_produces_valid_ultrahdr() {
        let temp_dir = std::env::temp_dir().join(format!(
            "ultrahdr-desktop-bake-png-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&temp_dir);
        fs::create_dir_all(&temp_dir).unwrap();

        let w = 32u32;
        let h = 32u32;

        // Encode SDR JPEG with mid-gray pixels (128 -> ~0.216 linear)
        let sdr_pixels = vec![128u8; (w * h * 3) as usize];
        let mut sdr_jpeg = Vec::new();
        let mut enc = JpegEnc::new(&mut sdr_jpeg, 95);
        enc.set_sampling_factor(SamplingFactor::F_1_1);
        enc.encode(&sdr_pixels, w as u16, h as u16, EncColorType::Rgb)
            .expect("encode SDR JPEG");

        // Build 16-bit PQ PNG: bottom half at SDR white (1.0), top half at 8.0x SDR (~1624 nits)
        let mut linear_rgb = Vec::with_capacity((w * h * 3) as usize);
        for y in 0..h {
            let v = if y < h / 2 { 8.0f32 } else { 0.5f32 };
            for _ in 0..w {
                linear_rgb.extend_from_slice(&[v, v, v]);
            }
        }
        let hdr_png = ultrahdr_hdr_io::encode_hdr_png_pq(
            w,
            h,
            ultrahdr_hdr_io::HdrGamut::DisplayP3,
            &linear_rgb,
            Some("DOC-BAKE-PNG-001"),
        )
        .expect("encode PQ PNG");

        let sdr_path = temp_dir.join("scene.jpg");
        let hdr_path = temp_dir.join("scene-hdr.png");
        let out_path = temp_dir.join("scene-merge.jpg");
        fs::write(&sdr_path, &sdr_jpeg).unwrap();
        fs::write(&hdr_path, &hdr_png).unwrap();

        let cfg = BakeConfig {
            gainmap_quality: 92,
            scale: 2,
            multichannel: true,
            target_peak_nits: None,
        };
        let outcome = bake_pair(&sdr_path, &hdr_path, &out_path, &cfg).expect("bake PQ PNG pair");
        assert_eq!(outcome.gm_width, 16);
        assert_eq!(outcome.gm_height, 16);
        assert_eq!(outcome.gm_subsampling, "4:4:4");
        assert_eq!(outcome.backend_label, "CPU · Rayon (PNG PQ)");
        let expected_peak = 8.0 * SDR_WHITE_NITS;
        assert!(
            (outcome.target_peak_nits - expected_peak).abs() < 5.0,
            "expected peak ~{expected_peak}, got {}",
            outcome.target_peak_nits
        );

        let out_bytes = fs::read(&out_path).unwrap();
        let parsed = parse_ultra_hdr_jpeg(&out_bytes).expect("output parses as UltraHDR JPEG");
        assert_eq!(parsed.primary.width, w);
        assert_eq!(parsed.primary.height, h);
        assert_eq!(parsed.gain_map.width, 16);
        assert_eq!(parsed.gain_map.height, 16);
        assert!(
            (parsed.metadata.target_peak_nits() - expected_peak).abs() < 5.0,
            "parsed peak mismatch: {}",
            parsed.metadata.target_peak_nits()
        );
        assert!(
            parsed.metadata.gain_map_max[0] > 4.0,
            "expected substantial positive log2 gain, got {}",
            parsed.metadata.gain_map_max[0]
        );

        // Non-JPEG extract_gainmap_preview_temp should fail cleanly without crashing
        assert!(extract_gainmap_preview_temp(&hdr_path).is_err());

        let _ = fs::remove_dir_all(&temp_dir);
    }
}
