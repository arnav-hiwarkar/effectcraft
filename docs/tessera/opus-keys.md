# What can change a picture without changing its key?

Status: read from the code at `b3ea0f47c`. Nothing here was compiled, run or measured.

The starting idea was that missing key inputs explained the 7 of 15 edited scenes that
differed from a new export. The archived runs do not support it: see `opus-repeat.md`.
The keys were still worth checking, since a missing input would show a wrong frame.

| Input | Covered by |
|---|---|
| Layers, properties, effects, project and render settings | Hashed whole, a field added later too. What is left out is named in `cache/across.rs`. |
| Expressions, other plug-ins, installed models | No key, so nothing is kept |
| Footage, lookup tables, fonts | Listed as read, with size and time, and checked before use |
| Graphics device and driver | The adapter's full description |
| A frame that fell back from the GPU | The export stops storing |
| Deep GPU conversion | Not used with a persistent cache |
| This program | Version, and the file's size and time |
| Encoder settings, cores, groups | The stream key |
| **Hardware movie decode** | **Was missing. Its pictures now stay in memory only.** |

## Known limits

* File checks use size and time, not content. A file replaced with both unchanged is not
  noticed. Hashing every source would cost a full read of each.
* An 8-bit GPU export with a cache can convert a frame on the GPU or, if that is
  declined, on the CPU. The two may differ by one level under the same key. That is within the
  documented tolerance, but such a file need not match a new export byte for byte.
