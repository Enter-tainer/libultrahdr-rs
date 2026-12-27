/* tslint:disable */
/* eslint-disable */

export class DecodedHdrF16 {
    private constructor();
    free(): void;
    [Symbol.dispose](): void;
    /**
     * Consume the packed IEEE-754 binary16 RGBA pixels into a JS Uint16Array
     * ready for WebGL2 `gl.texImage2D(..., gl.RGBA16F, ..., gl.RGBA, gl.HALF_FLOAT, data)`.
     */
    take_rgba_f16(): Uint16Array;
    readonly container: string;
    readonly gamut: string;
    readonly height: number;
    readonly measured_peak_nits: number;
    readonly transfer: string;
    readonly width: number;
}

export class ProbedHdr {
    private constructor();
    free(): void;
    [Symbol.dispose](): void;
    readonly bit_depth: number;
    readonly container: string;
    readonly gamut: string;
    readonly height: number;
    readonly is_hdr: boolean;
    readonly nominal_peak_nits: number;
    readonly original_doc_id: string | undefined;
    readonly transfer: string;
    readonly width: number;
}

export function decode_hdr_linear_f16(bytes: Uint8Array | number[]): DecodedHdrF16;

export function probe_hdr_image(bytes: Uint8Array | number[]): ProbedHdr;

export type InitInput = RequestInfo | URL | Response | BufferSource | WebAssembly.Module;

export interface InitOutput {
    readonly memory: WebAssembly.Memory;
    readonly __wbg_decodedhdrf16_free: (a: number, b: number) => void;
    readonly __wbg_probedhdr_free: (a: number, b: number) => void;
    readonly decode_hdr_linear_f16: (a: number, b: number) => [number, number, number];
    readonly decodedhdrf16_container: (a: number) => [number, number];
    readonly decodedhdrf16_gamut: (a: number) => [number, number];
    readonly decodedhdrf16_height: (a: number) => number;
    readonly decodedhdrf16_measured_peak_nits: (a: number) => number;
    readonly decodedhdrf16_take_rgba_f16: (a: number) => any;
    readonly decodedhdrf16_transfer: (a: number) => [number, number];
    readonly decodedhdrf16_width: (a: number) => number;
    readonly probe_hdr_image: (a: number, b: number) => [number, number, number];
    readonly probedhdr_bit_depth: (a: number) => number;
    readonly probedhdr_container: (a: number) => [number, number];
    readonly probedhdr_gamut: (a: number) => [number, number];
    readonly probedhdr_height: (a: number) => number;
    readonly probedhdr_is_hdr: (a: number) => number;
    readonly probedhdr_nominal_peak_nits: (a: number) => number;
    readonly probedhdr_original_doc_id: (a: number) => [number, number];
    readonly probedhdr_transfer: (a: number) => [number, number];
    readonly probedhdr_width: (a: number) => number;
    readonly __wbindgen_externrefs: WebAssembly.Table;
    readonly __wbindgen_malloc: (a: number, b: number) => number;
    readonly __wbindgen_free: (a: number, b: number, c: number) => void;
    readonly __externref_table_dealloc: (a: number) => void;
    readonly __wbindgen_start: () => void;
}

export type SyncInitInput = BufferSource | WebAssembly.Module;

/**
 * Instantiates the given `module`, which can either be bytes or
 * a precompiled `WebAssembly.Module`.
 *
 * @param {{ module: SyncInitInput }} module - Passing `SyncInitInput` directly is deprecated.
 *
 * @returns {InitOutput}
 */
export function initSync(module: { module: SyncInitInput } | SyncInitInput): InitOutput;

/**
 * If `module_or_path` is {RequestInfo} or {URL}, makes a request and
 * for everything else, calls `WebAssembly.instantiate` directly.
 *
 * @param {{ module_or_path: InitInput | Promise<InitInput> }} module_or_path - Passing `InitInput` directly is deprecated.
 *
 * @returns {Promise<InitOutput>}
 */
export default function __wbg_init (module_or_path?: { module_or_path: InitInput | Promise<InitInput> } | InitInput | Promise<InitInput>): Promise<InitOutput>;
