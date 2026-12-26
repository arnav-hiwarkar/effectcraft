# Can an edited bitrate movie reuse anything safely?

Status: code only. Never compiled, run or measured. Off unless
`EFFECTCRAFT_TESSERA_EVEN_GROUPS=1`, or a caller uses `export_even_groups_async`.

## What the "7 of 15 scenes" result means

An older policy joined groups that separate exports had encoded under different
bitrate histories. In 7 of 15 edited scenes the last group's pictures then differed
from a new export. The archived runs show rate history as the likely cause and
do not show a stale picture. Stricter keys cannot fix that: the pictures' keys were right.

Every product route has asked for one whole history since `cfd465f33`, so the hole
is closed there. The price is that an edited bitrate movie reuses nothing. All
software H.264 is a bitrate movie. The library defaults `export` and `export_async`
now share that policy. Only the explicit `export_spliced` comparison path retains
the old behavior. Its groups cannot populate a continuous history.

## Hypothesis

Give each keyframe interval its own encoder at the movie's nominal bitrate. A
group's packets then depend on its pictures and settings alone. An edited movie
made partly from the cache equals a new export, and unchanged groups are free.
AV1 groups can also be encoded side by side on a first export. H.264 already
spreads each picture's slices over the cores and stays serial.

## Scope

H.264 at every preset with an interval of two or more, and AV1 MP4 in bitrate mode.

* HEVC is left out. Its controller guesses the first quantiser from the bitrate
  alone. Its encoder has no way to be given a better one.
* WebM and hardware encoders keep their present routes. The log says when the
  option does not apply to an MP4 or MOV.
* H.264 scene-cut keyframes are off within a group. Two IDR pictures in a row need
  different ids, which separate encoders cannot agree on.

## Known costs

* A quiet group cannot lend bits to a busy one. Mixed movies can look worse in
  busy parts and come out smaller than asked.
* Every group starts cold. Earlier restarts of bitrate encoders lost 1.78 to 4.14 dB
  in five configurations. H.264 and AV1 look at the picture first, which may help.
  That is not known.
* The rate limit is kept within a group, not across the join of two.
* A one-group edit costs one group. The gain is bounded by the number of groups: with
  the default two-second interval, 50 times needs at least 100 seconds of movie.

## Reject it if

* any edited file differs from a new export of the same project;
* an independent decoder reports an error, or a seek to any group shows a wrong picture;
* size at equal quality grows more than 2% on any scene class, or the worst group
  of any scene is visibly worse;
* the first export is slower on any scene class.

Compare all scene classes, with the geometric mean and the worst regression.
