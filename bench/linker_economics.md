# HEVC cut-cache economics

This offline screen compares a continuous cold delivery with a cut-anchored cold delivery and an edited delivery using a populated cache. It does not enable a cache or change export defaults.

Use Python 3.11+, FFmpeg with libx265 and setts, and ffprobe. Supply two short headerless 8-bit I420 sequences with matching even dimensions and progressive 30 fps cadence. Both inputs must fit in memory. Cuts are strictly increasing, zero-based first frame indices inside each version. Omit a cut list for a fixed grid. For a seven-frame insertion at an existing cut, run

```sh
python3 bench/linker_economics.py old.yuv edited.yuv --width 160 --height 96 \
    --before-cuts 70 --after-cuts 70 77 --interval 60 --pairs 5
```

Add `--plan-only` to compare dirty picture counts without an encoder. The model assumes complete retention of ordered raw picture groups. It compares the supplied cuts with a fixed grid and with a fixed prior cache facing newly introduced anchors. A shifted suffix needs matching prior groups. The model cannot establish application cache hits or time savings.

## Measurement contract

* Both cold arms encode the **edited** input with the same single-frame-thread ultrafast QP 27 recipe, without B pictures or scene detection. The continuous control permits open GOPs. The anchored arm closes GOPs and forces IDRs at the supplied edges and interval subdivisions in one process. This measures their combined tax. It does not isolate the open-GOP switch or include a per-shot process restart on cold fill.
* Prime the cache once from the prior anchored stream. Split at observed key packet offsets with the existing splice probe. Within this one recipe, hash all ordered I420 bytes per group on each revision. Encode each miss in its own process, concatenate compressed groups and remux the complete movie. This intentionally charges launch overhead even on adjacent misses. The native exporter can combine misses inside a shot. Prior fill, splitting and cache publication are outside the revision timer.
* Cold order alternates. Revision runs last. Timings include raw staging, helper launches and MP4 writing. Independent checks outside the timers compare every linked frame with fresh anchored decode and isolated group decode, and check sync flags, PTS, DTS, duration and length. A helper or clock failure invalidates the run. Any decoded mismatch vetoes the screen. These checks do not prove player compatibility, rate-distortion parity or audio sync.
* Take medians of paired ratios to continuous cold. Reject over 3% growth in the larger anchored or linked MP4, over 2% anchored cold slowdown, or lookup plus dirty encode plus link over 10% of cold. The zero-link model removes the entire measured join and mux cost. If lookup plus encoding alone exceeds budget, a faster mux alone cannot save this design. A surviving screen authorizes no production change.

Challenge the same insertion with both cut lists omitted. Also try unchanged holds, reordered intact shots, a continuous pan with false cuts every 15 frames, and one changed picture per group. Keep each scene separate. Record helper versions and host load with the JSON. This is a CPU software video test on already rendered frames. Rendering, audio, hardware, PNG, application key construction, sustained storage and player seeks remain unmeasured.

The [x265 command line documentation](https://x265.readthedocs.io/en/master/cli.html#cmdoption-open-gop) describes open GOP prediction. The [FFmpeg formats documentation](https://ffmpeg.org/ffmpeg-formats.html#hls-2) explains segment alignment and closed GOPs.
