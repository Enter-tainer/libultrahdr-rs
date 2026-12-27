use std::{fs, path::Path};

use anyhow::{Context, Result, ensure};
use ultrahdr::{
    ColorAspects, ColorGamut, ColorRange, ColorTransfer, CompressedImage, DecodedOutput, Decoder,
    Encoder, ImageLabel, PixelFormat, Preset, RawImage,
};
use ultrahdr_hdr_io::{HdrContainer, HdrGamut};

use crate::color::{detect_icc_color_gamut, gamut_label};
use crate::detect::probe_gainmap_metadata;

fn map_hdr_gamut(gamut: HdrGamut) -> ColorGamut {
    match gamut {
        HdrGamut::Bt709 => ColorGamut::Bt709,
        HdrGamut::DisplayP3 => ColorGamut::DisplayP3,
        HdrGamut::Bt2020 => ColorGamut::Bt2100,
    }
}

pub fn run_encoding(
    args: &crate::cli::BakeArgs,
    inputs: &crate::detect::InputPair,
    out_path: &Path,
) -> Result<()> {
    if let Some(target_peak) = args.target_peak_nits.as_ref() {
        ensure!(
            *target_peak > 0.0,
            "Target peak brightness must be greater than zero nits"
        );
    }

    let hdr_bytes = fs::read(&inputs.hdr)
        .with_context(|| format!("Failed to read HDR file {}", inputs.hdr.display()))?;
    let sdr_bytes = fs::read(&inputs.sdr)
        .with_context(|| format!("Failed to read SDR JPEG file {}", inputs.sdr.display()))?;
    let sdr_icc_gamut = detect_icc_color_gamut(&sdr_bytes);

    let mut enc = Encoder::new()?;

    let target_peak = match ultrahdr_hdr_io::detect_container(&hdr_bytes) {
        Some(HdrContainer::Png | HdrContainer::Jxl) => {
            let decoded = ultrahdr_hdr_io::decode_hdr_linear(&hdr_bytes)
                .with_context(|| format!("Failed to decode HDR image {}", inputs.hdr.display()))?;
            let pq_bytes = ultrahdr_hdr_io::encode_pq_rgba1010102(&decoded);
            let gamut = map_hdr_gamut(decoded.gamut);
            let aspects = ColorAspects::new(gamut, ColorTransfer::Pq, ColorRange::Full);
            let raw = RawImage::from_packed(
                PixelFormat::Rgba1010102,
                decoded.width,
                decoded.height,
                pq_bytes,
                aspects,
            )?;

            println!(
                "HDR source: {} ({}x{}, {}, {}, measured peak {:.1} nits)",
                decoded.container.short_label(),
                decoded.width,
                decoded.height,
                decoded.gamut.short_label(),
                decoded.transfer.short_label(),
                decoded.measured_peak_nits
            );
            if let Some(sdr_gamut) = sdr_icc_gamut {
                println!("SDR ICC gamut: {}", gamut_label(sdr_gamut));
            }

            enc.set_raw_image(ImageLabel::Hdr, &raw)?;
            args.target_peak_nits
                .unwrap_or_else(|| decoded.measured_peak_nits.max(250.0))
        }
        None => {
            let hdr_icc_gamut = detect_icc_color_gamut(&hdr_bytes);
            let gainmap_meta = probe_gainmap_metadata(&hdr_bytes)?;

            if let Some(gamut) = hdr_icc_gamut {
                println!("HDR ICC gamut: {}", gamut_label(gamut));
            }
            if let Some(gamut) = sdr_icc_gamut {
                println!("SDR ICC gamut: {}", gamut_label(gamut));
            }

            // Decode the HDR intent from the UltraHDR JPEG into PQ RGBA1010102 pixels.
            let mut dec = Decoder::new()?;
            dec.set_image(&CompressedImage::with_aspects(
                hdr_bytes.as_slice(),
                ColorAspects::UNSPECIFIED
                    .with_gamut(hdr_icc_gamut.unwrap_or(ColorGamut::DisplayP3)),
            ))?;
            let mut dec = dec.probe_as(DecodedOutput::Pq1010102)?;
            let mut hdr_view = dec.decode()?;

            // Fill in anything the stream did not signal; the encoder needs complete aspects for raw input.
            let mut aspects = hdr_view.aspects();
            aspects.gamut = Some(
                hdr_icc_gamut
                    .or(aspects.gamut)
                    .unwrap_or(ColorGamut::DisplayP3),
            );
            aspects.transfer = Some(aspects.transfer.unwrap_or(ColorTransfer::Pq));
            aspects.range = Some(ColorRange::Full);
            hdr_view.set_aspects(aspects);

            enc.set_decoded_image(ImageLabel::Hdr, &hdr_view)?;

            if let Some(meta) = &gainmap_meta {
                println!(
                    "Source gain map target peak: {:.1} nits (hdr_capacity_max={:.3})",
                    meta.target_display_peak_nits(),
                    meta.hdr_capacity_max
                );
            }
            args.target_peak_nits
                .or_else(|| gainmap_meta.as_ref().map(|m| m.target_display_peak_nits()))
                .unwrap_or(1600.0)
        }
    };

    // Encode with the provided SDR base JPEG.
    let sdr_aspects = ColorAspects::new(
        sdr_icc_gamut.unwrap_or(ColorGamut::DisplayP3),
        ColorTransfer::Srgb,
        ColorRange::Full,
    );
    enc.set_compressed_image(
        ImageLabel::Sdr,
        &CompressedImage::with_aspects(sdr_bytes.as_slice(), sdr_aspects),
    )?;

    enc.set_quality(ImageLabel::GainMap, args.gainmap_quality)?;
    enc.set_gainmap_scale_factor(args.gainmap_scale)?;
    enc.set_multi_channel_gainmap(args.multichannel_gainmap)?;
    enc.set_gainmap_gamma(1.0)?;
    println!("Using target peak brightness: {:.1} nits", target_peak);
    enc.set_target_display_peak_brightness(target_peak)?;
    enc.set_preset(Preset::BestQuality)?;
    enc.encode()?;

    let out_view = enc
        .encoded_stream()
        .context("Encode returned null output")?;
    fs::write(out_path, out_view.bytes())
        .with_context(|| format!("Failed to write output {}", out_path.display()))?;

    println!("Wrote {}", out_path.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    use bytes::Bytes;
    use clap::Parser;
    use img_parts::jpeg::{Jpeg, markers};
    use ultrahdr::Codec;

    use crate::cli::{Cli, Command};
    use crate::detect::InputPair;

    fn make_temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "ultrahdr-bake-encode-{label}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    fn make_plain_sdr_jpeg(width: u32, height: u32) -> Vec<u8> {
        let aspects = ColorAspects::new(ColorGamut::DisplayP3, ColorTransfer::Pq, ColorRange::Full);
        let mut hdr = RawImage::new(PixelFormat::Rgba1010102, width, height, aspects).unwrap();
        hdr.data_mut().unwrap().fill(0x40);

        let mut enc = Encoder::new().unwrap();
        enc.set_raw_image(ImageLabel::Hdr, &hdr).unwrap();
        enc.set_quality(ImageLabel::Hdr, 90).unwrap();
        enc.set_output_format(Codec::Jpeg).unwrap();
        enc.encode().unwrap();
        let uhdr_bytes = enc.encoded_stream().unwrap().bytes().to_vec();

        let mut dec = Decoder::new().unwrap();
        dec.set_image(&CompressedImage::new(uhdr_bytes.as_slice()))
            .unwrap();
        let probed = dec.probe().unwrap();
        let base_bytes = probed
            .base_image()
            .unwrap()
            .expect("base_image")
            .bytes()
            .to_vec();

        let mut jpeg = Jpeg::from_bytes(Bytes::from(base_bytes)).unwrap();
        jpeg.segments_mut()
            .retain(|s| s.marker() != markers::APP1 && s.marker() != markers::APP2);
        jpeg.encoder().bytes().to_vec()
    }

    #[test]
    fn encodes_16bit_pq_png_with_sdr_jpeg_into_valid_ultrahdr() {
        let dir = make_temp_dir("png-pq");
        let hdr_path = dir.join("scene-hdr.png");
        let sdr_path = dir.join("scene.jpg");
        let out_path = dir.join("scene-merge.jpg");

        let (w, h) = (16u32, 16u32);
        let mut linear = Vec::with_capacity((w * h * 3) as usize);
        for y in 0..h {
            for x in 0..w {
                let v = if x < w / 2 && y < h / 2 { 5.0 } else { 0.8 };
                linear.extend_from_slice(&[v, v * 0.9, v * 0.8]);
            }
        }
        let png_bytes =
            ultrahdr_hdr_io::encode_hdr_png_pq(w, h, HdrGamut::Bt2020, &linear, None).unwrap();
        fs::write(&hdr_path, png_bytes).unwrap();
        fs::write(&sdr_path, make_plain_sdr_jpeg(w, h)).unwrap();

        let args = match Cli::parse_from([
            "ultrahdr-bake",
            "--hdr",
            hdr_path.to_str().unwrap(),
            "--sdr",
            sdr_path.to_str().unwrap(),
            "--out",
            out_path.to_str().unwrap(),
        ])
        .into_command()
        {
            Command::Bake(args) => args,
            other => panic!("expected bake args, got {other:?}"),
        };

        let pair = InputPair {
            hdr: hdr_path.clone(),
            sdr: sdr_path.clone(),
        };
        run_encoding(&args, &pair, &out_path).unwrap();

        let out_bytes = fs::read(&out_path).unwrap();
        assert!(
            ultrahdr::is_uhdr_image(&out_bytes),
            "output must be a valid UltraHDR JPEG"
        );
        let meta = probe_gainmap_metadata(&out_bytes)
            .unwrap()
            .expect("output should carry gain map metadata");
        assert!(
            meta.hdr_capacity_max > 1.0,
            "expected HDR headroom > 1.0, got {}",
            meta.hdr_capacity_max
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
