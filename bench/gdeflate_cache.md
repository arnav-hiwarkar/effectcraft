# H103 · Disk to GPU cache probe

Run `python3 bench/gdeflate_cache.py /path/on/nvme` with NumPy and Python
lz4 for 18 procedural RGBA8 inputs. Add `--gpu` with CuPy, NVIDIA nvCOMP
and KvikIO on a GDS host. No application cache entries are read or changed.
The temporary files are private to the run. Only decode self-produced data.
The nvCOMP format is internal to this experiment. No DirectStorage
interoperability is assumed.

* CPU rows contain seven decode and warm read + decode timings in ns.
  The size-prefixed LZ4 block mirrors the pixel payload. Python allocation,
  copies and native LZ4 differ from Rust lz4_flex. No file validation,
  dependency lookup, texture conversion or application rendering is timed.
* Models assume serial reads at 6 GB/s, upload at 20 GB/s, GPU decode at
  14 GB/s and equal packed lengths. The first uses the local median decode,
  which includes scheduling delays. fast_cpu_model substitutes 8 GB/s.
  These are sensitivity inputs. A null required rate means I/O alone
  exhausts the 2× budget. Neither model is hardware evidence.
* Hardware rows include open/read/close, decode into device memory and
  device synchronization, plus upload for the CPU arm. Each pair alternates
  order after a discarded warmup. Readback and exact comparison happen
  outside timing. CPU reads may hit page cache. KvikIO requests cuFile
  even for small frames. Confirm direct traffic with driver counters before
  drawing NVMe conclusions. GPU writes include host staging and 4 KiB
  padding. Write timings are single buffered samples without fsync, so
  hits_to_profit is a screening estimate only.
* Kill a scene below 2× median paired speedup overall or in either order.
  A passing load still needs a matched render under VRAM pressure. Include
  decoder scratch, staging, output and competing upload cache allocations.
  Kill a reproducible regression (tracker limit 2%). No application path
  is enabled. No cold, cuts-only or PNG export claim.

References: [nvCOMP Python API Basics](https://docs.nvidia.com/cuda/nvcomp/samples/nvcomp.html)
and [KvikIO runtime settings](https://docs.nvidia.com/kvikio/26.12/runtime_settings/).
