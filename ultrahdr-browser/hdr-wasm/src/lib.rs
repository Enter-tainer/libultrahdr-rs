use ultrahdr_hdr_io::{
    HdrContainer, HdrGamut, HdrTransfer, decode_hdr_linear, encode_linear_rgba_f16,
    inspect_hdr_bytes,
};
use wasm_bindgen::prelude::*;

fn container_str(c: HdrContainer) -> &'static str {
    match c {
        HdrContainer::Png => "png",
        HdrContainer::Jxl => "jxl",
    }
}

fn gamut_str(g: HdrGamut) -> &'static str {
    match g {
        HdrGamut::Bt709 => "bt709",
        HdrGamut::DisplayP3 => "p3",
        HdrGamut::Bt2020 => "bt2020",
    }
}

fn transfer_str(t: HdrTransfer) -> &'static str {
    match t {
        HdrTransfer::Pq => "pq",
        HdrTransfer::Hlg => "hlg",
        HdrTransfer::Linear => "linear",
        HdrTransfer::Srgb => "srgb",
    }
}

#[wasm_bindgen]
pub struct ProbedHdr {
    container: &'static str,
    width: u32,
    height: u32,
    bit_depth: u8,
    gamut: &'static str,
    transfer: &'static str,
    is_hdr: bool,
    nominal_peak_nits: f32,
    original_doc_id: Option<String>,
}

#[wasm_bindgen]
impl ProbedHdr {
    #[wasm_bindgen(getter)]
    pub fn container(&self) -> String {
        self.container.to_string()
    }

    #[wasm_bindgen(getter)]
    pub fn width(&self) -> u32 {
        self.width
    }

    #[wasm_bindgen(getter)]
    pub fn height(&self) -> u32 {
        self.height
    }

    #[wasm_bindgen(getter)]
    pub fn bit_depth(&self) -> u8 {
        self.bit_depth
    }

    #[wasm_bindgen(getter)]
    pub fn gamut(&self) -> String {
        self.gamut.to_string()
    }

    #[wasm_bindgen(getter)]
    pub fn transfer(&self) -> String {
        self.transfer.to_string()
    }

    #[wasm_bindgen(getter)]
    pub fn is_hdr(&self) -> bool {
        self.is_hdr
    }

    #[wasm_bindgen(getter)]
    pub fn nominal_peak_nits(&self) -> f32 {
        self.nominal_peak_nits
    }

    #[wasm_bindgen(getter)]
    pub fn original_doc_id(&self) -> Option<String> {
        self.original_doc_id.clone()
    }
}

#[wasm_bindgen]
pub fn probe_hdr_image(bytes: &[u8]) -> Result<ProbedHdr, JsValue> {
    let summary = inspect_hdr_bytes(bytes).map_err(|e| JsValue::from_str(&e.to_string()))?;
    Ok(ProbedHdr {
        container: container_str(summary.container),
        width: summary.width,
        height: summary.height,
        bit_depth: summary.bit_depth,
        gamut: gamut_str(summary.gamut),
        transfer: transfer_str(summary.transfer),
        is_hdr: summary.is_hdr,
        nominal_peak_nits: summary.nominal_peak_nits,
        original_doc_id: summary.original_doc_id,
    })
}

#[wasm_bindgen]
pub struct DecodedHdrF16 {
    container: &'static str,
    width: u32,
    height: u32,
    gamut: &'static str,
    transfer: &'static str,
    measured_peak_nits: f32,
    rgba_f16: Vec<u16>,
}

#[wasm_bindgen]
impl DecodedHdrF16 {
    #[wasm_bindgen(getter)]
    pub fn container(&self) -> String {
        self.container.to_string()
    }

    #[wasm_bindgen(getter)]
    pub fn width(&self) -> u32 {
        self.width
    }

    #[wasm_bindgen(getter)]
    pub fn height(&self) -> u32 {
        self.height
    }

    #[wasm_bindgen(getter)]
    pub fn gamut(&self) -> String {
        self.gamut.to_string()
    }

    #[wasm_bindgen(getter)]
    pub fn transfer(&self) -> String {
        self.transfer.to_string()
    }

    #[wasm_bindgen(getter)]
    pub fn measured_peak_nits(&self) -> f32 {
        self.measured_peak_nits
    }

    /// Consume the packed IEEE-754 binary16 RGBA pixels into a JS Uint16Array
    /// ready for WebGL2 `gl.texImage2D(..., gl.RGBA16F, ..., gl.RGBA, gl.HALF_FLOAT, data)`.
    pub fn take_rgba_f16(&mut self) -> js_sys::Uint16Array {
        let data = std::mem::take(&mut self.rgba_f16);
        js_sys::Uint16Array::from(data.as_slice())
    }
}

#[wasm_bindgen]
pub fn decode_hdr_linear_f16(bytes: &[u8]) -> Result<DecodedHdrF16, JsValue> {
    let decoded = decode_hdr_linear(bytes).map_err(|e| JsValue::from_str(&e.to_string()))?;
    let container = container_str(decoded.container);
    let width = decoded.width;
    let height = decoded.height;
    let gamut = gamut_str(decoded.gamut);
    let transfer = transfer_str(decoded.transfer);
    let measured_peak_nits = decoded.measured_peak_nits;
    let rgba_f16 = encode_linear_rgba_f16(&decoded);
    drop(decoded);

    Ok(DecodedHdrF16 {
        container,
        width,
        height,
        gamut,
        transfer,
        measured_peak_nits,
        rgba_f16,
    })
}
