struct PreviewParams {
    dims: vec4<f32>,
    mode: vec4<f32>,
    gain_min: vec4<f32>,
    gain_max: vec4<f32>,
    inv_gamma: vec4<f32>,
    off_sdr: vec4<f32>,
    off_hdr: vec4<f32>,
    mat_sdr0: vec4<f32>,
    mat_sdr1: vec4<f32>,
    mat_sdr2: vec4<f32>,
    mat_hdr0: vec4<f32>,
    mat_hdr1: vec4<f32>,
    mat_hdr2: vec4<f32>,
    flags: vec4<u32>,
    // x = current EDR headroom (>= 1.0 on EDR surfaces)
    // y = 1.0 when the surface uses display-referred EDR mapping (macOS ExtendedSrgbLinear)
    // z = metadata.hdr_capacity_min (log2)
    // w = metadata.hdr_capacity_max (log2)
    edr: vec4<f32>,
};

@group(0) @binding(0) var<uniform> params: PreviewParams;
@group(0) @binding(1) var sdr_tex: texture_2d<f32>;
@group(0) @binding(2) var hdr_base_tex: texture_2d<f32>;
@group(0) @binding(3) var gm_tex: texture_2d<f32>;
@group(0) @binding(4) var linear_sampler: sampler;

struct VsOut {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) vid: u32) -> VsOut {
    var positions = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>(3.0, -1.0),
        vec2<f32>(-1.0, 3.0),
    );
    let p = positions[vid];
    var out: VsOut;
    out.position = vec4<f32>(p, 0.0, 1.0);
    out.uv = vec2<f32>((p.x + 1.0) * 0.5, (1.0 - p.y) * 0.5);
    return out;
}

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

fn transform_rgb(m0: vec4<f32>, m1: vec4<f32>, m2: vec4<f32>, v: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(
        dot(m0.xyz, v),
        dot(m1.xyz, v),
        dot(m2.xyz, v),
    );
}

fn reconstruct_hdr(base_srgb: vec3<f32>, gm_encoded: vec3<f32>, weight: f32) -> vec3<f32> {
    let base_lin = srgb_to_linear_rgb(base_srgb);
    let gm = clamp(gm_encoded, vec3<f32>(0.0), vec3<f32>(1.0));
    let inv_g = params.inv_gamma.xyz;
    let gm_pow = pow(max(gm, vec3<f32>(1e-7)), inv_g);
    let is_linear = abs(inv_g - vec3<f32>(1.0)) < vec3<f32>(1e-6);
    let gm_lin = select(gm_pow, gm, is_linear);
    let log_boost = (params.gain_min.xyz * (vec3<f32>(1.0) - gm_lin)
        + params.gain_max.xyz * gm_lin) * weight;
    return max(
        (base_lin + params.off_sdr.xyz) * exp2(log_boost) - params.off_hdr.xyz,
        vec3<f32>(0.0),
    );
}

fn shoulder_scalar(c: f32) -> f32 {
    let knee = 0.8;
    let x = max(c, 0.0);
    if (x <= knee) {
        return x;
    }
    return knee + (1.0 - knee) * (1.0 - exp(-(x - knee) / (1.0 - knee)));
}

fn shoulder(rgb: vec3<f32>) -> vec3<f32> {
    let knee = 0.8;
    let x = max(rgb, vec3<f32>(0.0));
    let over = max(x - vec3<f32>(knee), vec3<f32>(0.0));
    let compressed = vec3<f32>(knee) + vec3<f32>(1.0 - knee)
        * (vec3<f32>(1.0) - exp(-over / (1.0 - knee)));
    return select(compressed, x, x <= vec3<f32>(knee));
}

// Convert Extended Linear sRGB to linear Display P3 solely to measure
// display-primary peak amplitude without clipping negative sRGB channels.
fn linear_srgb_to_p3(rgb: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(
        0.822462 * rgb.r + 0.177537 * rgb.g + 0.000001 * rgb.b,
        0.033194 * rgb.r + 0.966807 * rgb.g - 0.000001 * rgb.b,
        0.017083 * rgb.r + 0.072398 * rgb.g + 0.910520 * rgb.b,
    );
}

// Apple EDR display-referred highlight rolloff:
// - Preserves negative Extended Linear sRGB channels so Display P3 / Rec.2020
//   wide-gamut colors are never clipped back to sRGB.
// - Measures peak amplitude in linear Display P3 so saturated SDR P3 primaries
//   (whose linear sRGB components exceed 1.0) are left untouched.
// - Keeps a 1:1 linear region whenever the display has headroom: if the image
//   peak fits inside `headroom`, highlights pass through unmodified; when the
//   content exceeds `headroom`, only highlights above `knee >= 1.0` roll off
//   smoothly into `[knee, headroom]`.
fn edr_compress_hdr(
    rgb: vec3<f32>,
    headroom: f32,
    content_peak: f32,
    is_direct_hdr: bool,
) -> vec3<f32> {
    let p3 = linear_srgb_to_p3(rgb);
    let m = max(p3.r, max(p3.g, p3.b));
    if (m <= 1e-6) {
        return rgb;
    }
    if (headroom <= 1.0001) {
        // GainMap images already applied ISO 21496-1 weight == 0 (exact SDR base).
        // Only direct linear HDR (PQ/HLG) needs SDR shoulder compression.
        if (!is_direct_hdr) {
            return rgb;
        }
        let mapped_m = shoulder_scalar(m);
        return rgb * (mapped_m / m);
    }
    let excess = max(content_peak - headroom, 0.0);
    if (excess <= 1e-4) {
        if (m <= headroom) {
            return rgb;
        }
        return rgb * (headroom / m);
    }
    let shoulder_span = min(0.5 * (headroom - 1.0), 0.5 * excess);
    let knee = headroom - shoulder_span;
    if (m <= knee) {
        return rgb;
    }
    let range = max(headroom - knee, 1e-5);
    let u = m - knee;
    let mapped_m = knee + range * u / (u + range);
    return rgb * (mapped_m / m);
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let viewport_aspect = params.dims.z;
    let image_aspect = params.dims.w;
    var scale = vec2<f32>(1.0, 1.0);
    var offset = vec2<f32>(0.0, 0.0);
    if (image_aspect > viewport_aspect) {
        scale.y = viewport_aspect / image_aspect;
        offset.y = (1.0 - scale.y) * 0.5;
    } else {
        scale.x = image_aspect / viewport_aspect;
        offset.x = (1.0 - scale.x) * 0.5;
    }
    let img_uv = (in.uv - offset) / scale;
    let in_image = img_uv.x >= 0.0 && img_uv.x <= 1.0 && img_uv.y >= 0.0 && img_uv.y <= 1.0;

    let preview_mode = params.mode.w;
    let is_hdr_surface = params.mode.y > 0.5;
    let is_edr = is_hdr_surface && params.edr.y > 0.5;
    let is_direct_hdr = params.flags.x != 0u;
    let headroom = max(params.edr.x, 1.0);
    let sdr_white_scale = params.mode.z;
    let split_pos = params.mode.x;

    let bg_srgb = vec3<f32>(11.0 / 255.0, 12.0 / 255.0, 14.0 / 255.0);
    var rgb = srgb_to_linear_rgb(bg_srgb);

    if (in_image) {
        let sdr_sample = textureSampleLevel(sdr_tex, linear_sampler, img_uv, 0.0).rgb;
        let hdr_base = textureSampleLevel(hdr_base_tex, linear_sampler, img_uv, 0.0).rgb;
        let gm_sample = textureSampleLevel(gm_tex, linear_sampler, img_uv, 0.0).rgb;

        let sdr_rgb = transform_rgb(
            params.mat_sdr0,
            params.mat_sdr1,
            params.mat_sdr2,
            srgb_to_linear_rgb(sdr_sample),
        );
        let cap_min = params.edr.z;
        let cap_max = max(params.edr.w, cap_min);
        var gm_weight = 1.0;
        if (is_edr && !is_direct_hdr) {
            if (cap_max > cap_min + 1e-5) {
                gm_weight = clamp((log2(headroom) - cap_min) / (cap_max - cap_min), 0.0, 1.0);
            } else {
                gm_weight = select(0.0, 1.0, headroom > 1.0001);
            }
        }
        let hdr_linear = select(
            reconstruct_hdr(hdr_base, gm_sample, gm_weight),
            max(hdr_base, vec3<f32>(0.0)),
            is_direct_hdr,
        );
        var hdr_rgb = transform_rgb(
            params.mat_hdr0,
            params.mat_hdr1,
            params.mat_hdr2,
            hdr_linear,
        );
        if (is_edr) {
            let content_peak = select(
                max(exp2(cap_min + (cap_max - cap_min) * gm_weight), 1.0),
                max(exp2(cap_max), 1.0),
                is_direct_hdr,
            );
            hdr_rgb = edr_compress_hdr(hdr_rgb, headroom, content_peak, is_direct_hdr);
        }
        let gm_rgb = srgb_to_linear_rgb(clamp(gm_sample, vec3<f32>(0.0), vec3<f32>(1.0)));

        if (preview_mode < 0.5) {
            rgb = sdr_rgb;
        } else if (preview_mode < 1.5) {
            rgb = hdr_rgb;
        } else if (preview_mode < 2.5) {
            if (in.uv.x < split_pos) {
                rgb = sdr_rgb;
            } else {
                rgb = hdr_rgb;
            }
        } else {
            rgb = gm_rgb;
        }
    }

    if (preview_mode > 1.5 && preview_mode < 2.5) {
        let viewport_w = max(params.dims.x, 1.0);
        let dx = abs(in.uv.x - split_pos) * viewport_w;
        if (dx <= 1.0) {
            rgb = srgb_to_linear_rgb(vec3<f32>(243.0 / 255.0, 244.0 / 255.0, 246.0 / 255.0));
        }
    }

    if (is_edr) {
        return vec4<f32>(rgb, 1.0);
    }
    if (is_hdr_surface) {
        return vec4<f32>(rgb * sdr_white_scale, 1.0);
    }
    let mapped = shoulder(rgb);
    return vec4<f32>(clamp(mapped, vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
}
