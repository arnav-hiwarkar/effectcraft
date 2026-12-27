//! Only an immutable movie produced by our independent AVC encoders can
//! supply packets. A demuxer's sync flag cannot establish a closed group.
use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::Arc;

use craft_media::isobmff::{self, CodecConfig, SampleEntry, TrackKind, WriteSample};
use effectcraft_project::{FootageKind, ItemId, ItemKind, LayerSource};
use effectcraft_time::Tick;

use super::{Movie, stopped};
use crate::cuts::Cuts;
use crate::pipeline::Stage;
use crate::render_queue::{Channels, H264Preset, OutputFormat, OutputModule};
use crate::{Cx, ExportError, HardwareCodec, Job, Progress, Report, Result, State, io};

/// Video-only, closed-GOP AVC source. Retain this handle when registering
/// its bytes as footage. There is deliberately no constructor from raw bytes.
#[derive(Clone)]
pub struct AvcIntermediate {
    source: Arc<Movie>,
    index: Arc<Index>,
}

struct Sample {
    bytes: Range<usize>,
    offset: i32,
    sync: bool,
}

struct Index {
    entry: SampleEntry,
    edit: i64,
    samples: Vec<Sample>,
    ends: Vec<usize>,
}

impl Index {
    fn read(source: &Movie) -> Option<Self> {
        let movie = isobmff::open(source.movie.as_ref()).ok()?;
        let [track] = movie.tracks.as_slice() else { return None };
        let [entry] = track.entries.as_slice() else { return None };
        let CodecConfig::Avc(avc) = &entry.codec else { return None };
        let step = source.rate.den;
        if track.kind != TrackKind::Video
            || avc.length_size != 4
            || avc.sps.is_empty()
            || avc.pps.is_empty()
            || i64::from(track.timescale) != source.rate.num
            || track.samples.len() as u64 != source.frames
            || step <= 0
        {
            return None;
        }
        let mut samples = Vec::with_capacity(track.samples.len());
        let mut ends = Vec::new();
        let mut seen = vec![false; track.samples.len()];
        let mut start = 0;
        let mut high = 0;
        for (i, s) in track.samples.iter().enumerate() {
            let from = usize::try_from(s.offset).ok()?;
            let bytes = from..from.checked_add(s.size as usize)?;
            let sync = crate::hardware::picture(HardwareCodec::H264, source.movie.get(bytes.clone())?).ok()?;
            if sync != s.is_sync
                || (i == 0 && !sync)
                || s.description_index != 1
                || i64::from(s.duration) != step
                || i64::try_from(i).ok()?.checked_mul(step)? != s.dts
            {
                return None;
            }
            if sync && i != 0 {
                if high >= i {
                    return None;
                }
                ends.push(i);
                start = i;
            }
            // Display order must be a permutation inside this very group.
            // In particular no delayed picture can escape a copied interval.
            let pts = s.pts.checked_add(track.edit_offset)?;
            let display = usize::try_from(pts / step).ok()?;
            if pts % step != 0 || display < start || (sync && display != i) || std::mem::replace(seen.get_mut(display)?, true) {
                return None;
            }
            high = high.max(display);
            samples.push(Sample { bytes, offset: i32::try_from(s.pts.checked_sub(s.dts)?).ok()?, sync });
        }
        ends.push(samples.len());
        Some(Self { entry: entry.clone(), edit: track.edit_offset, samples, ends })
    }
}

impl AvcIntermediate {
    /// Capture the output of the cut encoder with a bounded in-memory sink.
    /// Use an explicit preset so the rate policy cannot change at a join.
    pub async fn render(job: Job<'_>, cuts: &[Tick], limit: u64, progress: &mut dyn FnMut(&Progress) -> bool) -> Result<Self> {
        if job.output.format != OutputFormat::H264
            || job.output.channels != Channels::Rgb
            || job.output.h264_preset == H264Preset::Auto
            || crate::wants_audio(&job)
            || job.sink.is_some()
            || job.options.fragmented_mp4.is_some()
        {
            return Err(ExportError::Unsupported("An AVC intermediate requires video-only RGB, an explicit preset and a private MP4 sink".into()));
        }
        let source = Arc::new(Movie::capture(job, limit, Some(cuts), progress).await?);
        let index = Index::read(&source).ok_or_else(|| io("AVC intermediate failed closed-group validation"))?;
        Ok(Self { source, index: Arc::new(index) })
    }

    /// Register these immutable bytes as footage at their native interpretation.
    pub fn bytes(&self) -> Arc<[u8]> {
        self.source.movie.clone()
    }

    /// Preserve complete source groups through straight cuts. Trimmed
    /// fragments render anew. A failed identity proof uses ordinary Export.
    /// The current composition supplies one continuous audio mix.
    /// Requires strict footage, identical video settings and a single source.
    /// An interior one-frame fragment renders with a neighbor when possible
    /// to avoid adjacent IDRs from encoders with the same identifier.
    pub async fn export(&self, job: &Job<'_>, progress: &mut dyn FnMut(&Progress) -> bool) -> Result<Report> {
        Self::deliver(job, Self::plan(job, |_| Some(self)), progress).await
    }

    /// Assemble straight cuts across multiple captures. Key the handles by
    /// project footage item, independent of layer order or source filename.
    /// Unregistered shots render normally. A registered source whose
    /// bytes, frame clock or recipe changed invalidates the whole plan.
    pub async fn export_assembly(job: &Job<'_>, sources: &BTreeMap<ItemId, Self>, progress: &mut dyn FnMut(&Progress) -> bool) -> Result<Report> {
        Self::deliver(job, Self::plan(job, |item| sources.get(&item)), progress).await
    }

    async fn deliver(job: &Job<'_>, plan: Option<(Cuts, Link)>, progress: &mut dyn FnMut(&Progress) -> bool) -> Result<Report> {
        let Some((cuts, link)) = plan else { return crate::export_async(job, progress).await };
        crate::export_with_setup(
            job,
            progress,
            crate::kept::RateReuse::Whole,
            true,
            Default::default(),
            |cx| {
                cx.cut_groups = Some(cuts);
                cx.source_link = Some(Box::new(link));
            },
            |_| {},
        )
        .await
    }

    fn plan<'a>(job: &Job<'_>, resolve: impl Fn(ItemId) -> Option<&'a Self>) -> Option<(Cuts, Link)> {
        if job.options.fragmented_mp4.is_some() || !job.options.strict_footage || job.output.format != OutputFormat::H264 {
            return None;
        }
        let comp = job.project.comp(job.comp)?;
        let mut picture = comp.clone();
        // Keep separate sound layers in the original job for the mixer. A
        // solo switch or a proxy can change the picture, so neither is exempt.
        picture.layers.retain(|layer| {
            let LayerSource::Footage { item } = layer.source else { return true };
            layer.switches.video
                || layer.switches.solo
                || !job
                    .project
                    .item(item)
                    .is_some_and(|i| i.proxy.is_none() && matches!(&i.kind, ItemKind::Footage(f) if f.kind == FootageKind::Audio && !f.has_video))
        });
        let span = job.settings.span(comp);
        // Layer structure is checked even outside the span. A solo layer
        // there can still hide the visible layers inside the export.
        let source = picture.layers.iter().find_map(|layer| {
            let LayerSource::Footage { item } = layer.source else { return None };
            if layer.in_point >= span.1 || layer.out_point <= span.0 {
                return None;
            }
            Some(&resolve(item)?.source)
        })?;
        if !source.plain_footage(job, &picture) {
            return None;
        }
        let total = job.settings.frame_count(comp);
        let mut clips = BTreeMap::new();
        let mut ranges: Vec<(Option<ItemId>, Range<usize>)> = Vec::new();
        source.visit_cuts(&picture, span, total, |layer, start, stop| {
            let LayerSource::Footage { item } = layer.source else { return None };
            // A long edit can reference the same on-disk source thousands
            // of times. Prove each registration only once per pass.
            let clip = match clips.entry(item) {
                std::collections::btree_map::Entry::Occupied(e) => e.into_mut(),
                std::collections::btree_map::Entry::Vacant(e) => {
                    let Some(clip) = resolve(item) else {
                        // Use the output clock only. This item supplies no
                        // packets and follows ordinary strict rendering.
                        ranges.push((None, source.frame(start)?..source.frame(stop)?));
                        return Some(());
                    };
                    let movie = &clip.source;
                    let video = OutputModule {
                        audio: movie.output.audio,
                        audio_sample_rate: movie.output.audio_sample_rate,
                        audio_channels: movie.output.audio_channels,
                        audio_format: movie.output.audio_format,
                        ..job.output.clone()
                    };
                    if movie.rate != source.rate || movie.size != source.size || !movie.matches_video_recipe(job, &video) || !movie.matches_item(job, item) {
                        return None;
                    }
                    e.insert(clip.clone())
                }
            };
            let range = clip.source.source_range(layer, start, stop)?;
            if let Some((Some(previous), last)) = ranges.last_mut()
                && *previous == item
                && last.end == range.start
            {
                last.end = range.end;
            } else {
                ranges.push((Some(item), range));
            }
            Some(())
        })?;
        let limit = job.output.keyint(source.rate.as_f64());
        if limit < 2 {
            return None;
        }
        let mut groups = Vec::new();
        let mut at = 0u64;
        for (item, range) in ranges {
            if groups.len() >= 65_536 || range.is_empty() {
                return None;
            }
            let Some(item) = item else {
                // Only fresh pictures can acquire new internal IDRs. Balance
                // the pieces so a gap of limit + 1 does not strand a lone
                // picture against the next closed source group. At limit 2
                // an odd tail still needs stitch's normal singleton rules.
                let len = range.len();
                let count = len.div_ceil(limit as usize);
                if count > 65_536 - groups.len() {
                    return None;
                }
                for i in 0..count {
                    let frames = len / count + usize::from(i < len % count);
                    at = at.checked_add(frames as u64)?;
                    groups.push(Group { end: at, copy: None });
                }
                continue;
            };
            let index = &clips.get(&item)?.index;
            let mut pos = range.start;
            let mut group = index.ends.partition_point(|&end| end <= pos);
            while pos < range.end {
                // A short source can be repeated across a very long timeline.
                if groups.len() >= 65_536 {
                    return None;
                }
                let end = *index.ends.get(group)?;
                let stop = end.min(range.end);
                let copy = (index.samples.get(pos)?.sync && stop == end).then_some(CopyRun { at, item, source: pos..end });
                at = at.checked_add((stop - pos) as u64)?;
                groups.push(Group { end: at, copy });
                pos = stop;
                group += 1;
            }
        }
        let (cuts, copies) = stitch(groups, total, limit)?;
        Some((cuts, Link { clips, copies }))
    }
}

struct Group {
    end: u64,
    copy: Option<CopyRun>,
}

// A nonfinal singleton would produce consecutive independent IDRs. Remove
// only existing boundaries, maximizing copied pictures and then retained
// cuts. No optimal join needs four pieces: split after two and both sides
// already contain at least two pictures. Three pieces cover a singleton on each side of a shot.
fn stitch(mut groups: Vec<Group>, total: u64, limit: u32) -> Option<(Cuts, Vec<CopyRun>)> {
    // Most edits already have legal boundaries. Avoid the planning table
    // and a reverse traversal when no interior singleton needs repair.
    let mut previous = 0;
    let repair = groups.iter().any(|group| {
        let len = group.end.saturating_sub(previous);
        previous = group.end;
        len == 1 && group.end != total
    });
    if !repair {
        let cuts = Cuts::linked(groups.iter().map(|group| group.end).collect(), total, limit)?;
        let copies: Vec<_> = groups.into_iter().filter_map(|group| group.copy).collect();
        return (!copies.is_empty()).then_some((cuts, copies));
    }
    // Best (copied pictures, cuts, previous prefix length) for each prefix.
    let mut best = vec![None; groups.len() + 1];
    best[0] = Some((0u64, 0usize, 0usize));
    for n in 1..=groups.len() {
        let end = groups[n - 1].end;
        for start in n.saturating_sub(3)..n {
            let Some((copied, cuts, _)) = best[start] else { continue };
            let len = end.checked_sub(if start == 0 { 0 } else { groups[start - 1].end })?;
            if len == 0 || len > u64::from(limit) || (len == 1 && end != total) {
                continue;
            }
            let saved = if start + 1 == n && groups[start].copy.is_some() { len } else { 0 };
            best[n] = best[n].max(Some((copied + saved, cuts + 1, start)));
        }
    }
    let mut ends = Vec::new();
    let mut copies = Vec::new();
    let mut n = groups.len();
    while n > 0 {
        let (_, _, start) = best[n]?;
        ends.push(groups[n - 1].end);
        if start + 1 == n
            && let Some(copy) = groups[start].copy.take()
        {
            copies.push(copy);
        }
        n = start;
    }
    if copies.is_empty() {
        return None;
    }
    ends.reverse();
    copies.reverse();
    Some((Cuts::linked(ends, total, limit)?, copies))
}

struct CopyRun {
    item: ItemId,
    at: u64,
    source: Range<usize>,
}

pub(crate) struct Link {
    clips: BTreeMap<ItemId, AvcIntermediate>,
    copies: Vec<CopyRun>,
}

impl Link {
    /// A video-only identity edit can retain the entire container. Checking
    /// the count alone would also accept a repeat or permutation of groups.
    pub(crate) fn try_copy(&self, cx: &Cx<'_>, st: &mut State<'_>) -> Result<Option<Report>> {
        if self.clips.len() != 1 || crate::wants_audio(cx.job) {
            return Ok(None);
        }
        let Some(clip) = self.clips.values().next() else { return Ok(None) };
        let movie = &clip.source;
        if movie.frames != st.total || self.copies.len() != clip.index.ends.len() || self.copies.iter().any(|run| run.at != run.source.start as u64) {
            return Ok(None);
        }
        let (w, h) = movie.size;
        let path = cx.place_stream(w, h, st.total, movie.rate.as_f64(), false);
        let bytes = cx.timed(Stage::Write, || movie.copy_file(cx, &path))?;
        st.advance(st.total)?;
        if stopped(cx) {
            return Err(ExportError::Cancelled);
        }
        let _ = cx.linked_samples.set(st.total);
        let _ = cx.passed_through.set("original MP4 bytes");
        Ok(Some(Report { path, bytes, ..Default::default() }))
    }

    /// Only a gapless sequence can use the source sample entry directly.
    /// A mixed encode must first compare it with the live encoder's entry.
    pub(crate) fn complete_track(&self, total: u64) -> Option<(SampleEntry, Option<i64>)> {
        let index = &self.clips.values().next()?.index;
        let delay = index.edit.checked_neg()?;
        if delay < 0 || !self.compatible(&index.entry, delay) {
            return None;
        }
        let mut next = 0;
        for run in &self.copies {
            if run.at != next {
                return None;
            }
            next = next.checked_add(run.source.len() as u64)?;
        }
        (next == total).then(|| (index.entry.clone(), (delay > 0).then_some(delay)))
    }

    pub(crate) fn packets(&self) -> impl Iterator<Item = Option<WriteSample<'_>>> {
        self.copies.iter().flat_map(move |run| {
            let clip = self.clips.get(&run.item);
            run.source.clone().map(move |i| {
                let clip = clip?;
                let sample = clip.index.samples.get(i)?;
                Some(WriteSample {
                    data: clip.source.movie.get(sample.bytes.clone())?,
                    duration: clip.source.rate.den as u32,
                    composition_offset: sample.offset,
                    is_sync: sample.sync,
                })
            })
        })
    }

    pub(crate) fn compatible(&self, entry: &SampleEntry, delay: i64) -> bool {
        self.clips.values().all(|clip| {
            let source = &clip.index;
            source.edit == -delay && source.entry.format == entry.format && source.entry.codec == entry.codec && source.entry.video == entry.video
        })
    }

    pub(crate) fn current(&self, job: &Job<'_>) -> bool {
        self.clips.iter().all(|(&item, clip)| clip.source.matches_item(job, item))
    }

    pub(crate) fn first(&self) -> u64 {
        self.copies[0].at
    }

    pub(crate) fn write(&self, at: &mut u64, total: u64, mut emit: impl FnMut(WriteSample<'_>, u64) -> Result<()>) -> Result<u64> {
        let begin = self.copies.partition_point(|run| run.at < *at);
        for run in &self.copies[begin..] {
            if run.at != *at {
                return Ok(run.at);
            }
            let clip = self.clips.get(&run.item).ok_or_else(|| io("Missing AVC source"))?;
            for sample in &clip.index.samples[run.source.clone()] {
                let data = &clip.source.movie[sample.bytes.clone()];
                *at += 1;
                emit(WriteSample { data, duration: clip.source.rate.den as u32, composition_offset: sample.offset, is_sync: sample.sync }, *at)?;
            }
        }
        Ok(total)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn groups(lengths: &[usize]) -> Vec<Group> {
        let mut at = 0;
        lengths
            .iter()
            .map(|&len| {
                let copy = (len > 1).then_some(CopyRun { at, item: ItemId(1), source: 0..len });
                at += len as u64;
                Group { end: at, copy }
            })
            .collect()
    }

    #[test]
    fn joining_one_frame_keeps_the_most_complete_source_pictures() {
        // A greedy forward join would discard the larger group.
        let (_, copies) = stitch(groups(&[2, 1, 5]), 8, 6).unwrap();
        assert_eq!(copies.len(), 1);
        assert_eq!(copies[0].at, 3);
        // Joining the center to both singletons saves both outer groups.
        let (_, copies) = stitch(groups(&[5, 1, 2, 1, 5]), 14, 5).unwrap();
        assert!(copies.iter().map(|run| run.at).eq([0, 9]));
        // Neither neighbor fits. Never introduce a new cut inside a GOP.
        assert!(stitch(groups(&[5, 1, 5, 2]), 13, 5).is_none());
    }
}
