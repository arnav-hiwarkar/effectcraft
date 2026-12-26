# Deep GPU 4:2:0 export

## Hypothesis

For an eligible progressive RGB export from a deep project, converting the final GPU texture directly to limited-range ten-bit Y, U and V avoids a full float readback and CPU conversion. The expected final payload at 3840 × 2160 is 24,883,200 bytes plus any row padding. Timing, quality and device support are unmeasured.

## Counterexample

Opaque grey values 0.500 and 0.501 both become byte 128. Converting those bytes to ten-bit luma cannot recover the difference. Dithering to bytes adds a spatial pattern that the deep CPU converter does not produce. A separate accelerator entry point must preserve the float values until the final YUV rounding and decline if unavailable. A NaN alpha must act like zero coverage in the deep path, including over a coloured background.

## Limits

The conversion consumes premultiplied RGB in the render's output space. It uses the BT.709 matrix with Y 64–940 and Cb/Cr 64–960 and counts only real pixels at odd edges. The host receives low-aligned u16 planes. This still maps and copies pixels to host memory. No device sharing, helper submission or encoder quality improvement is implied. Crop, resize, field rendering, extra codec padding, deferred readback and unsupported channel policies retain the existing render and CPU pack path. Preserve the previous conversion for persistent encoded cache jobs because the key cannot distinguish driver rounding.

## Later rejection test

Compare all three planes against the CPU float converter on odd edges, partial workgroups, ramps, saturated colours, transparency, out-of-range and nonfinite samples. Require distinct sub-byte grey steps, nominal range, exact software-adapter results and at most one code of hardware rounding error. Alternate byte and deep requests of the same size. Induce device loss, bad maps and malformed planes with later frames queued, then reject any wrong-index fallback, duplicate frame end or silent depth loss. Measure wall time, transfer bytes, peak memory and independently decoded output on the same head before claiming a gain.

## Steady-state delivery

The serial MP4 writer can overlap a Main10 map and the preceding encode
once the first batch chooses a GPU. Keep the original input type through
the one-picture channel. Reconstructing it from the output plane layout
would turn a failed deep map into an eight-bit RGB fallback. Match the map
index before delivery and retain the normal deep packer on every decline.
Reject on any shifted delivery, depth loss, hang on cancellation or excess
readback retention. Persistent cache and replay stay outside the channel.
This optimization still requires host mapping and is unmeasured.
