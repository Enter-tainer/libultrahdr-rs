//! Shared wgpu 31 context and 2-pass WGSL compute GainMap baker.
//!
//! Pass 1 mirrors `baker.rs` / `libultrahdr` exactly: box-downsample the SDR/HDR
//! base images in sRGB space, linearize, sample the gain map, reconstruct the
//! HDR gain in log2 domain, apply the gamut matrix and reduce the global
//! min/max log2 gain. Pass 2 affine-quantizes the gain buffer to u8 bytes.

use std::sync::Arc;

use anyhow::{Context as _, Result, anyhow, bail, ensure};
use rayon::prelude::*;

use crate::jpeg::GainMapMetadata;

const PASS1_WGSL: &str = r#"
const SDR_WHITE_NITS: f32 = 203.0;
const GAIN_OFFSET: f32 = 1e-7;

struct Pass1Params {
    dims_full: vec4<f32>,
    dims_gm: vec4<f32>,
    flags: vec4<u32>,
    gmin: vec4<f32>,
    gmax: vec4<f32>,
    inv_gamma: vec4<f32>,
    off_sdr: vec4<f32>,
    off_hdr: vec4<f32>,
    mat0: vec4<f32>,
    mat1: vec4<f32>,
    mat2: vec4<f32>,
    luma: vec4<f32>,
};

@group(0) @binding(0) var<uniform> p: Pass1Params;
@group(0) @binding(1) var hdr_base_tex: texture_2d<f32>;
@group(0) @binding(2) var sdr_base_tex: texture_2d<f32>;
@group(0) @binding(3) var hdr_gm_tex: texture_2d<f32>;
@group(0) @binding(4) var linear_sampler: sampler;
@group(0) @binding(5) var<storage, read_write> gain_buf: array<vec4<f32>>;
@group(0) @binding(6) var<storage, read_write> wg_minmax: array<f32>;

var<workgroup> s_min: array<vec3<f32>, 256>;
var<workgroup> s_max: array<vec3<f32>, 256>;

fn srgb_to_linear_channel(c: f32) -> f32 {
    if (c <= 0.04045) {
        return c / 12.92;
    }
    return pow((c + 0.055) / 1.055, 2.4);
}

fn srgb_to_linear_rgb(c: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(
        srgb_to_linear_channel(c.x),
        srgb_to_linear_channel(c.y),
        srgb_to_linear_channel(c.z),
    );
}

fn compute_gain_scalar(sdr_nits: f32, hdr_nits: f32) -> f32 {
    var g = log2((hdr_nits + GAIN_OFFSET) / (sdr_nits + GAIN_OFFSET));
    if (sdr_nits < 2.0 / 255.0) {
        g = min(g, 2.3);
    }
    return g;
}

fn compute_gain_rgb(sdr_nits: vec3<f32>, hdr_nits: vec3<f32>) -> vec3<f32> {
    let ratio = (hdr_nits + vec3<f32>(GAIN_OFFSET)) / (sdr_nits + vec3<f32>(GAIN_OFFSET));
    let g = log2(ratio);
    let dark = sdr_nits < vec3<f32>(2.0 / 255.0);
    return select(g, min(g, vec3<f32>(2.3)), dark);
}

@compute @workgroup_size(16, 16)
fn pass1(
    @builtin(global_invocation_id) gid: vec3<u32>,
    @builtin(local_invocation_index) lid: u32,
    @builtin(workgroup_id) wid: vec3<u32>,
) {
    let gm_w = u32(p.dims_gm.x);
    let gm_h = u32(p.dims_gm.y);
    let scale = i32(p.dims_gm.z);
    var vmin = vec3<f32>(1e9, 1e9, 1e9);
    var vmax = vec3<f32>(-1e9, -1e9, -1e9);

    if (gid.x < gm_w && gid.y < gm_h) {
        let gx = gid.x;
        let gy = gid.y;
        let full_w = i32(p.dims_full.x);
        let full_h = i32(p.dims_full.y);
        let x0 = i32(gx) * scale;
        let y0 = i32(gy) * scale;
        let x1 = min(x0 + scale, full_w);
        let y1 = min(y0 + scale, full_h);
        var hb_sum = vec3<f32>(0.0, 0.0, 0.0);
        var sb_sum = vec3<f32>(0.0, 0.0, 0.0);
        var count = 0.0;
        for (var py = y0; py < y1; py = py + 1) {
            for (var px = x0; px < x1; px = px + 1) {
                let coord = vec2<i32>(px, py);
                hb_sum = hb_sum + textureLoad(hdr_base_tex, coord, 0).rgb;
                sb_sum = sb_sum + textureLoad(sdr_base_tex, coord, 0).rgb;
                count = count + 1.0;
            }
        }
        let inv_count = 1.0 / count;
        let hdr_base_lin = srgb_to_linear_rgb(hb_sum * inv_count);
        let sdr_base_lin = srgb_to_linear_rgb(sb_sum * inv_count);

        var gm_enc = vec3<f32>(0.0, 0.0, 0.0);
        if (p.flags.y != 0u) {
            gm_enc = textureLoad(hdr_gm_tex, vec2<i32>(i32(gx), i32(gy)), 0).rgb;
        } else {
            let u = clamp((f32(gx) + 0.5) * f32(scale) / p.dims_full.x, 0.0, 1.0);
            let v = clamp((f32(gy) + 0.5) * f32(scale) / p.dims_full.y, 0.0, 1.0);
            gm_enc = textureSampleLevel(hdr_gm_tex, linear_sampler, vec2<f32>(u, v), 0.0).rgb;
        }

        let gm_clamped = clamp(gm_enc, vec3<f32>(0.0), vec3<f32>(1.0));
        let inv_g = p.inv_gamma.xyz;
        let gm_pow = pow(max(gm_clamped, vec3<f32>(1e-7)), inv_g);
        let is_linear = abs(inv_g - vec3<f32>(1.0)) < vec3<f32>(1e-6);
        let gm_lin = select(gm_pow, gm_clamped, is_linear);
        let log_boost = p.gmin.xyz * (vec3<f32>(1.0) - gm_lin) + p.gmax.xyz * gm_lin;
        let hdr_lin_raw = max(
            (hdr_base_lin + p.off_sdr.xyz) * exp2(log_boost) - p.off_hdr.xyz,
            vec3<f32>(0.0),
        );
        var hdr_lin = hdr_lin_raw;
        if (p.flags.z == 0u) {
            hdr_lin = vec3<f32>(
                max(dot(p.mat0.xyz, hdr_lin_raw), 0.0),
                max(dot(p.mat1.xyz, hdr_lin_raw), 0.0),
                max(dot(p.mat2.xyz, hdr_lin_raw), 0.0),
            );
        }

        let out_index = gy * gm_w + gx;
        if (p.flags.x != 0u) {
            let gains = compute_gain_rgb(sdr_base_lin * SDR_WHITE_NITS, hdr_lin * SDR_WHITE_NITS);
            gain_buf[out_index] = vec4<f32>(gains, 0.0);
            vmin = gains;
            vmax = gains;
        } else {
            let sdr_y = dot(sdr_base_lin, p.luma.xyz) * SDR_WHITE_NITS;
            let hdr_y = dot(hdr_lin, p.luma.xyz) * SDR_WHITE_NITS;
            let g = compute_gain_scalar(sdr_y, hdr_y);
            gain_buf[out_index] = vec4<f32>(g, g, g, 0.0);
            vmin = vec3<f32>(g, g, g);
            vmax = vec3<f32>(g, g, g);
        }
    }

    s_min[lid] = vmin;
    s_max[lid] = vmax;
    workgroupBarrier();
    var stride: u32 = 128u;
    loop {
        if (lid < stride) {
            s_min[lid] = min(s_min[lid], s_min[lid + stride]);
            s_max[lid] = max(s_max[lid], s_max[lid + stride]);
        }
        workgroupBarrier();
        if (stride == 1u) {
            break;
        }
        stride = stride >> 1u;
    }
    if (lid == 0u) {
        let lo = min(min(s_min[0].x, s_min[0].y), s_min[0].z);
        let hi = max(max(s_max[0].x, s_max[0].y), s_max[0].z);
        let wg_idx = wid.y * u32(p.dims_gm.w) + wid.x;
        wg_minmax[wg_idx * 2u] = lo;
        wg_minmax[wg_idx * 2u + 1u] = hi;
    }
}
"#;

const PASS2_WGSL: &str = r#"
struct Pass2Params {
    q0: vec4<f32>,
    q1: vec4<u32>,
};

@group(0) @binding(0) var<uniform> p2: Pass2Params;
@group(0) @binding(1) var<storage, read> gain_buf: array<vec4<f32>>;
@group(0) @binding(2) var<storage, read_write> out_u32: array<u32>;

@compute @workgroup_size(256)
fn pass2(
    @builtin(global_invocation_id) gid: vec3<u32>,
    @builtin(num_workgroups) nwg: vec3<u32>,
) {
    let linear = gid.x + gid.y * (nwg.x * 256u);
    let total = p2.q1.x;
    let words = (total + 3u) / 4u;
    if (linear >= words) {
        return;
    }
    var word = 0u;
    for (var k: u32 = 0u; k < 4u; k = k + 1u) {
        let byte_idx = linear * 4u + k;
        if (byte_idx < total) {
            var g = 0.0;
            if (p2.q1.y != 0u) {
                let pixel = byte_idx / 3u;
                let ch = byte_idx % 3u;
                let v = gain_buf[pixel];
                g = select(select(v.b, v.g, ch == 1u), v.r, ch == 0u);
            } else {
                g = gain_buf[byte_idx].x;
            }
            let mapped = clamp((g - p2.q0.x) * p2.q0.y + 0.5, 0.0, 255.0);
            let b = u32(mapped);
            word = word | (b << (k * 8u));
        }
    }
    out_u32[linear] = word;
}
"#;

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct Pass1Params {
    dims_full: [f32; 4],
    dims_gm: [f32; 4],
    flags: [u32; 4],
    gmin: [f32; 4],
    gmax: [f32; 4],
    inv_gamma: [f32; 4],
    off_sdr: [f32; 4],
    off_hdr: [f32; 4],
    mat0: [f32; 4],
    mat1: [f32; 4],
    mat2: [f32; 4],
    luma: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct Pass2Params {
    q0: [f32; 4],
    q1: [u32; 4],
}

/// Shared wgpu device + queue and precompiled GainMap compute pipelines.
pub struct GpuContext {
    pub instance: wgpu::Instance,
    pub adapter: wgpu::Adapter,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    adapter_name: String,
    backend_name: String,
    max_tex_dim: u32,
    max_storage_binding: u64,
    pass1_pipeline: wgpu::ComputePipeline,
    pass1_bgl: wgpu::BindGroupLayout,
    pass2_pipeline: wgpu::ComputePipeline,
    pass2_bgl: wgpu::BindGroupLayout,
    linear_sampler: wgpu::Sampler,
}

fn simplify_adapter_name(name: &str) -> String {
    let trimmed = name.trim();
    for prefix in [
        "NVIDIA GeForce ",
        "NVIDIA ",
        "AMD Radeon(TM) ",
        "AMD Radeon ",
        "AMD ",
        "Intel(R) Arc(TM) ",
        "Intel(R) Graphics ",
        "Intel(R) ",
        "Intel ",
    ] {
        if let Some(rest) = trimmed.strip_prefix(prefix) {
            return rest.trim().to_string();
        }
    }
    trimmed.to_string()
}

impl GpuContext {
    /// Initialize the fastest available adapter (DX12 preferred on Windows).
    pub fn new() -> Result<Arc<Self>> {
        let candidates: &[wgpu::Backends] = if cfg!(target_os = "windows") {
            &[wgpu::Backends::DX12, wgpu::Backends::PRIMARY]
        } else {
            &[wgpu::Backends::PRIMARY]
        };

        let mut last_err: Option<String> = None;
        for &backends in candidates {
            let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
                backends,
                ..wgpu::InstanceDescriptor::new_without_display_handle()
            });
            let adapter =
                match pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                    power_preference: wgpu::PowerPreference::HighPerformance,
                    force_fallback_adapter: false,
                    compatible_surface: None,
                    ..Default::default()
                })) {
                    Ok(adapter) => adapter,
                    Err(err) => {
                        last_err = Some(format!("{err:?}"));
                        continue;
                    }
                };

            let (device, queue) =
                pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
                    label: Some("ultrahdr-desktop-gpu"),
                    required_features: wgpu::Features::empty(),
                    required_limits: adapter.limits(),
                    ..Default::default()
                }))
                .context("Failed to create wgpu device")?;

            let pass1_module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("ultrahdr-pass1"),
                source: wgpu::ShaderSource::Wgsl(PASS1_WGSL.into()),
            });
            let pass2_module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("ultrahdr-pass2"),
                source: wgpu::ShaderSource::Wgsl(PASS2_WGSL.into()),
            });

            let pass1_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("ultrahdr-pass1-bgl"),
                entries: &[
                    wgpu::BindGroupLayoutEntry {
                        binding: 0,
                        visibility: wgpu::ShaderStages::COMPUTE,
                        ty: wgpu::BindingType::Buffer {
                            ty: wgpu::BufferBindingType::Uniform,
                            has_dynamic_offset: false,
                            min_binding_size: None,
                        },
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 1,
                        visibility: wgpu::ShaderStages::COMPUTE,
                        ty: wgpu::BindingType::Texture {
                            sample_type: wgpu::TextureSampleType::Float { filterable: true },
                            view_dimension: wgpu::TextureViewDimension::D2,
                            multisampled: false,
                        },
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 2,
                        visibility: wgpu::ShaderStages::COMPUTE,
                        ty: wgpu::BindingType::Texture {
                            sample_type: wgpu::TextureSampleType::Float { filterable: true },
                            view_dimension: wgpu::TextureViewDimension::D2,
                            multisampled: false,
                        },
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 3,
                        visibility: wgpu::ShaderStages::COMPUTE,
                        ty: wgpu::BindingType::Texture {
                            sample_type: wgpu::TextureSampleType::Float { filterable: true },
                            view_dimension: wgpu::TextureViewDimension::D2,
                            multisampled: false,
                        },
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 4,
                        visibility: wgpu::ShaderStages::COMPUTE,
                        ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 5,
                        visibility: wgpu::ShaderStages::COMPUTE,
                        ty: wgpu::BindingType::Buffer {
                            ty: wgpu::BufferBindingType::Storage { read_only: false },
                            has_dynamic_offset: false,
                            min_binding_size: None,
                        },
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 6,
                        visibility: wgpu::ShaderStages::COMPUTE,
                        ty: wgpu::BindingType::Buffer {
                            ty: wgpu::BufferBindingType::Storage { read_only: false },
                            has_dynamic_offset: false,
                            min_binding_size: None,
                        },
                        count: None,
                    },
                ],
            });
            let pass1_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("ultrahdr-pass1-layout"),
                bind_group_layouts: &[Some(&pass1_bgl)],
                immediate_size: 0,
            });
            let pass1_pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some("ultrahdr-pass1-pipeline"),
                layout: Some(&pass1_layout),
                module: &pass1_module,
                entry_point: Some("pass1"),
                compilation_options: Default::default(),
                cache: None,
            });

            let pass2_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("ultrahdr-pass2-bgl"),
                entries: &[
                    wgpu::BindGroupLayoutEntry {
                        binding: 0,
                        visibility: wgpu::ShaderStages::COMPUTE,
                        ty: wgpu::BindingType::Buffer {
                            ty: wgpu::BufferBindingType::Uniform,
                            has_dynamic_offset: false,
                            min_binding_size: None,
                        },
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 1,
                        visibility: wgpu::ShaderStages::COMPUTE,
                        ty: wgpu::BindingType::Buffer {
                            ty: wgpu::BufferBindingType::Storage { read_only: true },
                            has_dynamic_offset: false,
                            min_binding_size: None,
                        },
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 2,
                        visibility: wgpu::ShaderStages::COMPUTE,
                        ty: wgpu::BindingType::Buffer {
                            ty: wgpu::BufferBindingType::Storage { read_only: false },
                            has_dynamic_offset: false,
                            min_binding_size: None,
                        },
                        count: None,
                    },
                ],
            });
            let pass2_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("ultrahdr-pass2-layout"),
                bind_group_layouts: &[Some(&pass2_bgl)],
                immediate_size: 0,
            });
            let pass2_pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some("ultrahdr-pass2-pipeline"),
                layout: Some(&pass2_layout),
                module: &pass2_module,
                entry_point: Some("pass2"),
                compilation_options: Default::default(),
                cache: None,
            });

            let linear_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
                label: Some("ultrahdr-linear-sampler"),
                address_mode_u: wgpu::AddressMode::ClampToEdge,
                address_mode_v: wgpu::AddressMode::ClampToEdge,
                address_mode_w: wgpu::AddressMode::ClampToEdge,
                mag_filter: wgpu::FilterMode::Linear,
                min_filter: wgpu::FilterMode::Linear,
                ..Default::default()
            });

            let info = adapter.get_info();
            let adapter_name = if info.name.trim().is_empty() {
                "GPU".to_string()
            } else {
                info.name.clone()
            };
            let backend_name = format!("{:?}", info.backend);
            let limits = adapter.limits();
            let max_tex_dim = limits.max_texture_dimension_2d;
            let max_storage_binding = limits.max_storage_buffer_binding_size;

            return Ok(Arc::new(Self {
                instance,
                adapter,
                device,
                queue,
                adapter_name,
                backend_name,
                max_tex_dim,
                max_storage_binding,
                pass1_pipeline,
                pass1_bgl,
                pass2_pipeline,
                pass2_bgl,
                linear_sampler,
            }));
        }

        bail!(
            "No suitable wgpu adapter found{}",
            last_err.map(|e| format!(" ({e})")).unwrap_or_default()
        )
    }

    pub fn adapter_name(&self) -> &str {
        &self.adapter_name
    }

    pub fn backend_name(&self) -> &str {
        &self.backend_name
    }

    /// Compact engine badge label, e.g. `wgpu · RTX 4090`.
    pub fn short_label(&self) -> String {
        format!("wgpu · {}", simplify_adapter_name(&self.adapter_name))
    }

    /// Compute the GainMap bytes with the 2-pass GPU pipeline.
    ///
    /// Returns `Err` when the request exceeds the adapter limits so callers can
    /// transparently fall back to the Rayon CPU implementation. The returned
    /// bytes are `gm_w * gm_h * channels` values in `0..=255`.
    #[allow(clippy::too_many_arguments)]
    pub fn compute_gainmap_gpu(
        &self,
        hdr_base_rgb: &[u8],
        hdr_gm_rgb: &[u8],
        sdr_base_rgb: &[u8],
        full_w: usize,
        full_h: usize,
        hgm_w: usize,
        hgm_h: usize,
        gm_w: usize,
        gm_h: usize,
        scale: usize,
        multichannel: bool,
        meta: &GainMapMetadata,
        mat: [f32; 9],
        luma_w: [f32; 3],
    ) -> Result<(Vec<u8>, f32, f32)> {
        ensure!(
            full_w > 0 && full_h > 0 && gm_w > 0 && gm_h > 0 && hgm_w > 0 && hgm_h > 0,
            "Invalid image dimensions"
        );
        ensure!(scale >= 1, "Invalid gain map scale");
        ensure!(
            hdr_base_rgb.len() == full_w * full_h * 3,
            "HDR base buffer size mismatch"
        );
        ensure!(
            sdr_base_rgb.len() == full_w * full_h * 3,
            "SDR base buffer size mismatch"
        );
        ensure!(
            hdr_gm_rgb.len() == hgm_w * hgm_h * 3,
            "GainMap buffer size mismatch"
        );

        let max_dim = full_w.max(full_h).max(hgm_w).max(hgm_h);
        if max_dim > self.max_tex_dim as usize {
            bail!(
                "Image dimension {max_dim} exceeds GPU texture limit {}",
                self.max_tex_dim
            );
        }

        let channels = if multichannel { 3usize } else { 1usize };
        let pixel_count = gm_w
            .checked_mul(gm_h)
            .context("GainMap pixel count overflow")?;
        let total_values = pixel_count
            .checked_mul(channels)
            .context("GainMap value count overflow")?;
        let num_words = total_values.div_ceil(4);

        let gain_buf_bytes = (pixel_count as u64)
            .checked_mul(16)
            .context("Gain buffer size overflow")?;
        let out_buf_bytes = (num_words as u64)
            .checked_mul(4)
            .context("Output buffer size overflow")?;
        if gain_buf_bytes > self.max_storage_binding || out_buf_bytes > self.max_storage_binding {
            bail!(
                "GainMap buffers ({} / {} bytes) exceed GPU storage binding limit {}",
                gain_buf_bytes,
                out_buf_bytes,
                self.max_storage_binding
            );
        }

        let num_wg_x = gm_w.div_ceil(16);
        let num_wg_y = gm_h.div_ceil(16);
        let total_wgs = (num_wg_x as u64) * (num_wg_y as u64);
        let wg_minmax_bytes = total_wgs
            .checked_mul(8)
            .context("Min/max buffer size overflow")?;
        if wg_minmax_bytes > self.max_storage_binding {
            bail!("Min/max buffer exceeds GPU storage binding limit");
        }

        let device = &self.device;
        let queue = &self.queue;

        // Upload the three RGB8 inputs as 256-byte row padded RGBA8 textures.
        let upload = |label: &str, data: &[u8], width: usize, height: usize| -> wgpu::Texture {
            let padded_row = (width * 4).div_ceil(256) * 256;
            let padded = rgb8_to_padded_rgba8(data, width, height, padded_row);
            let texture = device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d {
                    width: width as u32,
                    height: height as u32,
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
                    rows_per_image: Some(height as u32),
                },
                wgpu::Extent3d {
                    width: width as u32,
                    height: height as u32,
                    depth_or_array_layers: 1,
                },
            );
            texture
        };

        let (hdr_base_tex, (sdr_base_tex, hdr_gm_tex)) = rayon::join(
            || upload("hdr-base", hdr_base_rgb, full_w, full_h),
            || {
                rayon::join(
                    || upload("sdr-base", sdr_base_rgb, full_w, full_h),
                    || upload("hdr-gm", hdr_gm_rgb, hgm_w, hgm_h),
                )
            },
        );
        let hdr_base_view = hdr_base_tex.create_view(&wgpu::TextureViewDescriptor::default());
        let sdr_base_view = sdr_base_tex.create_view(&wgpu::TextureViewDescriptor::default());
        let hdr_gm_view = hdr_gm_tex.create_view(&wgpu::TextureViewDescriptor::default());

        let gain_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("gain-vec4"),
            size: gain_buf_bytes,
            usage: wgpu::BufferUsages::STORAGE,
            mapped_at_creation: false,
        });
        let wg_minmax = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("wg-minmax"),
            size: wg_minmax_bytes,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });

        let identity: [f32; 9] = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0];
        let is_identity_mat = mat
            .iter()
            .zip(identity.iter())
            .all(|(a, b)| (a - b).abs() < 1e-6);
        let gm_exact = hgm_w == gm_w && hgm_h == gm_h && scale == 1;
        let inv_gamma = meta
            .gamma
            .map(|g| if g.abs() > 1e-12 { 1.0 / g } else { 1.0 });

        let params1 = Pass1Params {
            dims_full: [full_w as f32, full_h as f32, hgm_w as f32, hgm_h as f32],
            dims_gm: [gm_w as f32, gm_h as f32, scale as f32, num_wg_x as f32],
            flags: [
                u32::from(multichannel),
                u32::from(gm_exact),
                u32::from(is_identity_mat),
                0,
            ],
            gmin: [
                meta.gain_map_min[0],
                meta.gain_map_min[1],
                meta.gain_map_min[2],
                0.0,
            ],
            gmax: [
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
            mat0: [mat[0], mat[1], mat[2], 0.0],
            mat1: [mat[3], mat[4], mat[5], 0.0],
            mat2: [mat[6], mat[7], mat[8], 0.0],
            luma: [luma_w[0], luma_w[1], luma_w[2], 0.0],
        };
        let uniform1 = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("pass1-uniform"),
            size: std::mem::size_of::<Pass1Params>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        queue.write_buffer(&uniform1, 0, bytemuck::bytes_of(&params1));

        let bind1 = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("pass1-bind-group"),
            layout: &self.pass1_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: uniform1.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&hdr_base_view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(&sdr_base_view),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::TextureView(&hdr_gm_view),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: wgpu::BindingResource::Sampler(&self.linear_sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 5,
                    resource: gain_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 6,
                    resource: wg_minmax.as_entire_binding(),
                },
            ],
        });

        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("pass1-encoder"),
        });
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("pass1"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&self.pass1_pipeline);
            pass.set_bind_group(0, &bind1, &[]);
            pass.dispatch_workgroups(num_wg_x as u32, num_wg_y as u32, 1);
        }
        queue.submit(Some(encoder.finish()));

        let minmax_bytes = read_buffer(device, queue, &wg_minmax, wg_minmax_bytes)?;
        if minmax_bytes.len() < wg_minmax_bytes as usize {
            bail!("Short min/max readback");
        }
        let mut min_log2 = 1e9f32;
        let mut max_log2 = -1e9f32;
        for pair in minmax_bytes.as_chunks::<8>().0 {
            let lo = f32::from_le_bytes([pair[0], pair[1], pair[2], pair[3]]);
            let hi = f32::from_le_bytes([pair[4], pair[5], pair[6], pair[7]]);
            if lo < min_log2 {
                min_log2 = lo;
            }
            if hi > max_log2 {
                max_log2 = hi;
            }
        }
        min_log2 = min_log2.clamp(-14.3, 15.6);
        max_log2 = max_log2.clamp(-14.3, 15.6);
        if (max_log2 - min_log2).abs() < 1e-6 {
            max_log2 += 0.1;
        }

        let inv_range = 255.0 / (max_log2 - min_log2);
        let params2 = Pass2Params {
            q0: [min_log2, inv_range, 0.0, 0.0],
            q1: [total_values as u32, u32::from(multichannel), 0, 0],
        };
        let uniform2 = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("pass2-uniform"),
            size: std::mem::size_of::<Pass2Params>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        queue.write_buffer(&uniform2, 0, bytemuck::bytes_of(&params2));

        let out_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("gain-u32"),
            size: out_buf_bytes,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });

        let bind2 = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("pass2-bind-group"),
            layout: &self.pass2_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: uniform2.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: gain_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: out_buf.as_entire_binding(),
                },
            ],
        });

        let words_u32 = num_words as u32;
        let wg_x = words_u32.div_ceil(256).clamp(1, 65_535);
        let wg_y = words_u32.div_ceil(wg_x.saturating_mul(256)).max(1);
        let mut encoder2 = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("pass2-encoder"),
        });
        {
            let mut pass = encoder2.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("pass2"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&self.pass2_pipeline);
            pass.set_bind_group(0, &bind2, &[]);
            pass.dispatch_workgroups(wg_x, wg_y, 1);
        }
        queue.submit(Some(encoder2.finish()));

        let mut bytes = read_buffer(device, queue, &out_buf, out_buf_bytes)?;
        bytes.truncate(total_values);
        Ok((bytes, min_log2, max_log2))
    }
}

fn rgb8_to_padded_rgba8(rgb: &[u8], width: usize, height: usize, padded_row: usize) -> Vec<u8> {
    let mut out = vec![0u8; padded_row * height];
    out.par_chunks_mut(padded_row)
        .enumerate()
        .for_each(|(y, row_out)| {
            let src_row = &rgb[y * width * 3..(y + 1) * width * 3];
            for x in 0..width {
                let s = x * 3;
                let d = x * 4;
                row_out[d] = src_row[s];
                row_out[d + 1] = src_row[s + 1];
                row_out[d + 2] = src_row[s + 2];
                row_out[d + 3] = 255;
            }
        });
    out
}

fn read_buffer(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    source: &wgpu::Buffer,
    size: u64,
) -> Result<Vec<u8>> {
    let staging = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("readback-staging"),
        size,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("readback-encoder"),
    });
    encoder.copy_buffer_to_buffer(source, 0, &staging, 0, size);
    queue.submit(Some(encoder.finish()));

    let slice = staging.slice(0..size);
    let (tx, rx) = std::sync::mpsc::channel();
    slice.map_async(wgpu::MapMode::Read, move |res| {
        let _ = tx.send(res);
    });
    let _ = device.poll(wgpu::PollType::Wait {
        submission_index: None,
        timeout: None,
    });
    rx.recv()
        .context("Readback callback channel closed")?
        .map_err(|e| anyhow!("Failed to map readback buffer: {e:?}"))?;
    let data = {
        let range = slice
            .get_mapped_range()
            .map_err(|e| anyhow!("Failed to read mapped buffer: {e:?}"))?;
        range.to_vec()
    };
    staging.unmap();
    Ok(data)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jpeg::{ColorGamut, GAIN_OFFSET, SDR_WHITE_NITS};

    fn srgb_to_linear(c: f32) -> f32 {
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    }

    fn compute_gain_scalar(sdr_nits: f32, hdr_nits: f32) -> f32 {
        let g = ((hdr_nits + GAIN_OFFSET) / (sdr_nits + GAIN_OFFSET)).log2();
        if sdr_nits < 2.0 / 255.0 {
            g.min(2.3)
        } else {
            g
        }
    }

    fn sample_box(
        pixels: &[u8],
        full_w: usize,
        full_h: usize,
        gx: usize,
        gy: usize,
        scale: usize,
    ) -> [f32; 3] {
        let x0 = gx * scale;
        let y0 = gy * scale;
        let x1 = (x0 + scale).min(full_w);
        let y1 = (y0 + scale).min(full_h);
        let mut r = 0u32;
        let mut g = 0u32;
        let mut b = 0u32;
        let mut count = 0u32;
        for py in y0..y1 {
            for px in x0..x1 {
                let idx = (py * full_w + px) * 3;
                r += u32::from(pixels[idx]);
                g += u32::from(pixels[idx + 1]);
                b += u32::from(pixels[idx + 2]);
                count += 1;
            }
        }
        let inv = 1.0 / (count as f32 * 255.0);
        [r as f32 * inv, g as f32 * inv, b as f32 * inv]
    }

    fn sample_bilinear(pixels: &[u8], w: usize, h: usize, u: f32, v: f32) -> [f32; 3] {
        let fx = (u * w as f32 - 0.5).clamp(0.0, (w - 1) as f32);
        let fy = (v * h as f32 - 0.5).clamp(0.0, (h - 1) as f32);
        let x0 = fx.floor() as usize;
        let y0 = fy.floor() as usize;
        let x1 = (x0 + 1).min(w - 1);
        let y1 = (y0 + 1).min(h - 1);
        let tx = fx - x0 as f32;
        let ty = fy - y0 as f32;
        let w00 = (1.0 - tx) * (1.0 - ty);
        let w10 = tx * (1.0 - ty);
        let w01 = (1.0 - tx) * ty;
        let w11 = tx * ty;
        let inv255 = 1.0 / 255.0;
        let read = |x: usize, y: usize, c: usize| -> f32 { pixels[(y * w + x) * 3 + c] as f32 };
        [
            (read(x0, y0, 0) * w00
                + read(x1, y0, 0) * w10
                + read(x0, y1, 0) * w01
                + read(x1, y1, 0) * w11)
                * inv255,
            (read(x0, y0, 1) * w00
                + read(x1, y0, 1) * w10
                + read(x0, y1, 1) * w01
                + read(x1, y1, 1) * w11)
                * inv255,
            (read(x0, y0, 2) * w00
                + read(x1, y0, 2) * w10
                + read(x0, y1, 2) * w01
                + read(x1, y1, 2) * w11)
                * inv255,
        ]
    }

    #[allow(clippy::too_many_arguments)]
    fn cpu_reference(
        hdr_base: &[u8],
        hdr_gm: &[u8],
        sdr_base: &[u8],
        full_w: usize,
        full_h: usize,
        hgm_w: usize,
        hgm_h: usize,
        gm_w: usize,
        gm_h: usize,
        scale: usize,
        multichannel: bool,
        meta: &GainMapMetadata,
        mat: [f32; 9],
        luma_w: [f32; 3],
    ) -> (Vec<u8>, f32, f32) {
        let channels = if multichannel { 3usize } else { 1usize };
        let mut gain_f32 = vec![0.0f32; gm_w * gm_h * channels];
        let gm_exact = hgm_w == gm_w && hgm_h == gm_h && scale == 1;
        let identity: [f32; 9] = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0];
        let is_identity_mat = mat
            .iter()
            .zip(identity.iter())
            .all(|(a, b)| (a - b).abs() < 1e-6);
        let inv_gamma = meta.gamma.map(|g| 1.0 / g);
        let mut raw_min = [1e9f32; 3];
        let mut raw_max = [-1e9f32; 3];

        for gy in 0..gm_h {
            let v = ((gy as f32 + 0.5) * scale as f32 / full_h as f32).clamp(0.0, 1.0);
            for gx in 0..gm_w {
                let hb = sample_box(hdr_base, full_w, full_h, gx, gy, scale);
                let sb = sample_box(sdr_base, full_w, full_h, gx, gy, scale);
                let hdr_base_lin = [
                    srgb_to_linear(hb[0]),
                    srgb_to_linear(hb[1]),
                    srgb_to_linear(hb[2]),
                ];
                let sdr_base_lin = [
                    srgb_to_linear(sb[0]),
                    srgb_to_linear(sb[1]),
                    srgb_to_linear(sb[2]),
                ];
                let gm_enc = if gm_exact {
                    let idx = (gy * full_w + gx) * 3;
                    [
                        hdr_gm[idx] as f32 / 255.0,
                        hdr_gm[idx + 1] as f32 / 255.0,
                        hdr_gm[idx + 2] as f32 / 255.0,
                    ]
                } else {
                    let u = ((gx as f32 + 0.5) * scale as f32 / full_w as f32).clamp(0.0, 1.0);
                    sample_bilinear(hdr_gm, hgm_w, hgm_h, u, v)
                };
                let mut hdr_lin = [0.0f32; 3];
                for c in 0..3 {
                    let gm_lin = if (inv_gamma[c] - 1.0).abs() < 1e-6 {
                        gm_enc[c].clamp(0.0, 1.0)
                    } else {
                        gm_enc[c].clamp(0.0, 1.0).powf(inv_gamma[c])
                    };
                    let log_boost =
                        meta.gain_map_min[c] * (1.0 - gm_lin) + meta.gain_map_max[c] * gm_lin;
                    hdr_lin[c] = ((hdr_base_lin[c] + meta.offset_sdr[c]) * log_boost.exp2()
                        - meta.offset_hdr[c])
                        .max(0.0);
                }
                if !is_identity_mat {
                    let r =
                        (mat[0] * hdr_lin[0] + mat[1] * hdr_lin[1] + mat[2] * hdr_lin[2]).max(0.0);
                    let g =
                        (mat[3] * hdr_lin[0] + mat[4] * hdr_lin[1] + mat[5] * hdr_lin[2]).max(0.0);
                    let b =
                        (mat[6] * hdr_lin[0] + mat[7] * hdr_lin[1] + mat[8] * hdr_lin[2]).max(0.0);
                    hdr_lin = [r, g, b];
                }
                let base_idx = (gy * gm_w + gx) * channels;
                if multichannel {
                    for c in 0..3 {
                        let val = compute_gain_scalar(
                            sdr_base_lin[c] * SDR_WHITE_NITS,
                            hdr_lin[c] * SDR_WHITE_NITS,
                        );
                        gain_f32[base_idx + c] = val;
                        raw_min[c] = raw_min[c].min(val);
                        raw_max[c] = raw_max[c].max(val);
                    }
                } else {
                    let sdr_y = (sdr_base_lin[0] * luma_w[0]
                        + sdr_base_lin[1] * luma_w[1]
                        + sdr_base_lin[2] * luma_w[2])
                        * SDR_WHITE_NITS;
                    let hdr_y =
                        (hdr_lin[0] * luma_w[0] + hdr_lin[1] * luma_w[1] + hdr_lin[2] * luma_w[2])
                            * SDR_WHITE_NITS;
                    let val = compute_gain_scalar(sdr_y, hdr_y);
                    gain_f32[base_idx] = val;
                    raw_min[0] = raw_min[0].min(val);
                    raw_max[0] = raw_max[0].max(val);
                }
            }
        }
        let (mut min_log2, mut max_log2) = if multichannel {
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
        let inv_range = 255.0 / (max_log2 - min_log2);
        let gm_u8 = gain_f32
            .iter()
            .map(|&g| (((g - min_log2) * inv_range + 0.5).clamp(0.0, 255.0)) as u8)
            .collect();
        (gm_u8, min_log2, max_log2)
    }

    fn synth_rgb(w: usize, h: usize, seed: u32) -> Vec<u8> {
        let mut out = vec![0u8; w * h * 3];
        for y in 0..h {
            for x in 0..w {
                let idx = (y * w + x) * 3;
                let base = (x as u32 * 17 + y as u32 * 29 + seed * 11) % 250;
                out[idx] = (base + 3) as u8;
                out[idx + 1] = ((base * 3 + x as u32 * 5 + 40) % 250 + 3) as u8;
                out[idx + 2] = ((base * 7 + y as u32 * 3 + 90) % 250 + 3) as u8;
            }
        }
        out
    }

    #[test]
    fn gpu_compute_matches_cpu_within_tolerance() {
        let gpu = GpuContext::new().expect("wgpu GPU context should initialize on this machine");

        let meta = GainMapMetadata {
            gain_map_min: [-1.2, -0.9, -0.6],
            gain_map_max: [2.1, 1.8, 1.5],
            gamma: [1.0, 0.9, 1.25],
            offset_sdr: [1e-4, 2e-4, 3e-4],
            offset_hdr: [1.5e-4, 2.5e-4, 3.5e-4],
            hdr_capacity_min: 0.0,
            hdr_capacity_max: 2.4,
            use_base_color_space: true,
            backward_direction: false,
        };
        let mat = crate::baker::gamut_matrix(ColorGamut::DisplayP3, ColorGamut::Srgb);
        let luma_w = [0.2289746, 0.6917385, 0.0792869];

        let cases = [
            // half-scale, bilinear gainmap, 4:4:4 RGB
            (64usize, 48usize, 48usize, 36usize, 2usize, true),
            // exact path, single-channel gray
            (48usize, 36usize, 48usize, 36usize, 1usize, false),
            // quarter-scale, non-exact gainmap
            (64usize, 48usize, 20usize, 15usize, 4usize, true),
        ];

        for (case_idx, &(full_w, full_h, hgm_w, hgm_h, scale, multichannel)) in
            cases.iter().enumerate()
        {
            let gm_w = (full_w / scale).max(1);
            let gm_h = (full_h / scale).max(1);
            let hdr_base = synth_rgb(full_w, full_h, 1 + case_idx as u32);
            let sdr_base = synth_rgb(full_w, full_h, 7 + case_idx as u32);
            let hdr_gm = synth_rgb(hgm_w, hgm_h, 13 + case_idx as u32);

            let (gpu_u8, gpu_min, gpu_max) = gpu
                .compute_gainmap_gpu(
                    &hdr_base,
                    &hdr_gm,
                    &sdr_base,
                    full_w,
                    full_h,
                    hgm_w,
                    hgm_h,
                    gm_w,
                    gm_h,
                    scale,
                    multichannel,
                    &meta,
                    mat,
                    luma_w,
                )
                .expect("GPU gainmap computation");
            let (cpu_u8, cpu_min, cpu_max) = cpu_reference(
                &hdr_base,
                &hdr_gm,
                &sdr_base,
                full_w,
                full_h,
                hgm_w,
                hgm_h,
                gm_w,
                gm_h,
                scale,
                multichannel,
                &meta,
                mat,
                luma_w,
            );

            assert_eq!(gpu_u8.len(), cpu_u8.len(), "case {case_idx}");
            assert!(
                (gpu_min - cpu_min).abs() < 1e-3,
                "case {case_idx}: min_log2 gpu={gpu_min} cpu={cpu_min}"
            );
            assert!(
                (gpu_max - cpu_max).abs() < 1e-3,
                "case {case_idx}: max_log2 gpu={gpu_max} cpu={cpu_max}"
            );
            let max_diff = gpu_u8
                .iter()
                .zip(cpu_u8.iter())
                .map(|(&a, &b)| i32::from(a.abs_diff(b)))
                .max()
                .unwrap_or(0);
            assert!(
                max_diff <= 1,
                "case {case_idx}: max gainmap pixel diff {max_diff} > 1"
            );
        }
    }
}
