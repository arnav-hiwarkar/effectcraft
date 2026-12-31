# CPU output conversion experiment

Audit of fork base `10wh/all` at `56aeed757`. Paths below are relative to `crates/`.

* `project/src/item.rs` serializes projects via `Project::to_json` and `from_json`. `render/src/color.rs` builds `Pipe::of` from `ProjectSettings` in `project/src/settings.rs`. Integer projects round to 255 or 32768 levels per unit. Float projects preserve extended range. The switch is build-only and changes no saved settings.
* `raster/src/lib.rs` stores row-major premultiplied RGBA in `Image.data: Vec<Px>` (four f32 lanes). `render/src/frames.rs::field_with` interpolates rows before nonlinear conversion. `map_image` and `Pipe::native_footage` already exploit unique Arc ownership. `render/src/cache.rs::LayerCache` reuses processed layers by evaluated content. Final output operates on the composited canvas.
* `color/src/space.rs::Conversion::new` elides identity. `convert_px` in render color divides positive-alpha RGB by alpha, applies the transform and multiplies back. `effects/src/ocio/lut.rs` handles file LUTs via `load_file` and `FileXform::apply`. The compositor's separate `Pipe::convert_8bit` table handles eligible opaque codes with scalar fallback.
* `render/src/pipeline.rs::comp_frame_cpu` calls `Pipe::convert_and_quantize` after linear blending and for managed output. Each fallback runs two full-frame passes. The separate HDR output step and downstream 10-bit encoder planes in `export/src/encode.rs` remain unchanged.

With #418 merged, the blocked path reads `EFFECTCRAFT_SMART_IDENTITY` once per image after the table declines. On native builds, setting it to `1` enables the same identity checks and bitwise run reuse as `convert`. Runs stop at each 512-pixel boundary (1024 in the ordinary smart pass). Otherwise each nonzero block converts pixel by pixel. Both modes quantize after conversion.

Enable with `--features effectcraft-render/blocked-color-output` (default off).
After the existing table declines, integer projects run both stages on each 512-pixel block, retaining the vectorized `raster/src/over.rs::quantize_row`. All-positive-zero blocks require only a scan. No neighboring samples, new buffers, cache keys or changes to rounding order are needed.

## Traffic model and promotion gate

At 3840 × 2160, one float canvas is 132,710,400 bytes. Assuming dense data, cold streaming passes and writeback, two reads and two writes cost 530.84 MB per conversion. If each 8 KiB block stays resident through rounding, external traffic falls to 265.42 MB. This models cache traffic only. Transfer math, the extra zero check and parallel scheduling can dominate. No end-to-end speedup is established.

Before enabling, compare release builds at fixed thread count on dense and 90% transparent 4K canvases, 8-bit P3 to sRGB and 16-bit linear to sRGB, with five warmups and 30 timed frames per case. Reject for any differing channel bits, any median regression above 3%, or less than 10% median stage improvement on the sparse 16-bit case. Measure whole-render time separately against the 5× goal.
