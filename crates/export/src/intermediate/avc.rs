//! Only an immutable movie produced by our independent AVC encoders can
//! supply packets. A demuxer's sync flag cannot establish a closed group.
use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::Arc;

use craft_media::isobmff::{self, CodecConfig, SampleEntry, TrackKind, WriteSample};
use effectcraft_project::{FootageKind, ItemId, ItemKind, Layer, LayerSource};
use effectcraft_time::Tick;

use super::{Movie, stopped};
use crate::cuts::Cuts;
use crate::pipeline::Stage;
use crate::render_queue::{Channels, H264Preset, OutputFormat, OutputModule};
use crate::{Cx, ExportError, Job, Progress, Report, Result, State, io};

/// Video-only, closed-GOP AVC source. Retain this handle when registering
/// its bytes as footage. There is deliberately no constructor from raw bytes.
#[derive(Clone)]
pub struct AvcIntermediate {
    source: Arc<Movie>,
    index: Arc<Index>,
}

/// Preflight only. Delivery rechecks the source and live encoder header.
/// Counts are in output pictures, so use the output rate to weight duration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AvcEligibility {
    /// Missing registration or failed source, timeline or recipe proof.
    Unverified,
    /// Verified timeline with no untouched group start that can be kept.
    NoWholeGroup,
    /// Preserving a group would require an illegal independent boundary.
    NoLegalJoin,
    /// Potential savings before the final sample-entry and delay checks.
    Eligible { copied: u64, rendered: u64 },
    /// Only available through the opt-in fresh-picture bridge.
    Bridge { copied: u64, rendered: u64 },
}

struct Sample {
    bytes: Range<usize>,
    offset: i32,
    sync: bool,
    /// The group up to and including this sample displays without a gap and
    /// references nothing later, so an edit can end here without an encode.
    closed: bool,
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
        let picture = crate::hardware::assembly_avc(avc, source.size)?;
        let step = source.rate.den;
        if track.kind != TrackKind::Video || i64::from(track.timescale) != source.rate.num || track.samples.len() as u64 != source.frames || step <= 0 {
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
            let sync = picture(source.movie.get(bytes.clone())?)?;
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
            // Every display position so far is distinct. The highest one equals
            // the count exactly when no earlier position is still missing.
            samples.push(Sample { bytes, offset: i32::try_from(s.pts.checked_sub(s.dts)?).ok()?, sync, closed: high == i });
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

    /// Preserve source groups through straight cuts. A group trimmed only at
    /// its end keeps its leading samples if they display without a gap. Other
    /// fragments and groups touched by simple 2D titles, shapes or solids
    /// render anew. A failed identity proof uses ordinary Export.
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

    /// Like export_assembly, but if a singleton blocks every legal join,
    /// allow new independent boundaries inside newly rendered footage.
    /// This can change rate control and encoded bytes at the seam.
    pub async fn export_bridged(job: &Job<'_>, sources: &BTreeMap<ItemId, Self>, progress: &mut dyn FnMut(&Progress) -> bool) -> Result<Report> {
        let plan = Self::prepare(job, |item| sources.get(&item)).and_then(|candidate| candidate.finish(true).map(|(plan, _)| plan));
        Self::deliver(job, plan, progress).await
    }

    /// Let a host keep its own fallback policy. None declines before opening
    /// the destination or reporting progress. Never retry a started export.
    pub async fn try_export_assembly(
        job: &Job<'_>,
        sources: &BTreeMap<ItemId, Self>,
        allow_bridge: bool,
        progress: &mut dyn FnMut(&Progress) -> bool,
    ) -> Option<Result<Report>> {
        let cancelled = || job.options.stop.is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Relaxed));
        if cancelled() {
            return Some(Err(ExportError::Cancelled));
        }
        let candidate = Self::prepare(job, |item| sources.get(&item)).and_then(|candidate| candidate.finish(allow_bridge));
        // The source proof can read a whole movie. A stop during that scan
        // must not turn a declined plan into permission to start FileExporter.
        if cancelled() {
            return Some(Err(ExportError::Cancelled));
        }
        let (plan, _) = candidate?;
        Some(Self::deliver(job, Some(plan), progress).await)
    }

    /// Inspect the same strict assembly plan without rendering or opening a sink.
    pub fn census(job: &Job<'_>, sources: &BTreeMap<ItemId, Self>) -> AvcEligibility {
        let Some(candidate) = Self::prepare(job, |item| sources.get(&item)) else { return AvcEligibility::Unverified };
        if candidate.groups.iter().all(|g| g.copy.is_none()) {
            return AvcEligibility::NoWholeGroup;
        }
        let total = candidate.total;
        let Some(((_, link), bridged)) = candidate.finish(true) else { return AvcEligibility::NoLegalJoin };
        let copied = link.copies.iter().map(|run| run.source.len() as u64).sum();
        let rendered = total - copied;
        if bridged { AvcEligibility::Bridge { copied, rendered } } else { AvcEligibility::Eligible { copied, rendered } }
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
        Some(Self::prepare(job, resolve)?.finish(false)?.0)
    }

    fn prepare<'a>(job: &Job<'_>, resolve: impl Fn(ItemId) -> Option<&'a Self>) -> Option<Candidate> {
        if job.options.fragmented_mp4.is_some() || !job.options.strict_footage || job.output.format != OutputFormat::H264 {
            return None;
        }
        let comp = job.project.comp(job.comp)?;
        let mut picture = comp.clone();
        let mut overlays = Vec::new();
        // Keep separate sound layers in the original job for the mixer. A
        // solo switch or a proxy can change the picture, so neither is exempt.
        picture.layers.retain(|layer| {
            // Only remove these from the source proof. Actual rendering
            // uses the original composition, including the whole stack.
            if local_overlay(job, layer) {
                overlays.push(layer.in_point..layer.out_point);
                return false;
            }
            let LayerSource::Footage { item } = layer.source else { return true };
            // A plain WAV gets the default video switch too. It has no image
            // to cover a cut. Keep the stricter picture proof for this case.
            if layer.switches.video {
                return !crate::cert::soundtrack(job, layer);
            }
            layer.switches.solo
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
                        // The queue resolves the destination separately in Job::path.
                        // A repeat delivery can use a different output template.
                        output: movie.output.output.clone(),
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
                // Dropping the rest of a group is lossless when what remains
                // is both a decode and a display prefix. A cut between a
                // reordered picture and its reference still renders anew.
                let copy = (index.samples.get(pos)?.sync && index.samples.get(stop - 1)?.closed).then_some(CopyRun { at, item, source: pos..stop });
                at = at.checked_add((stop - pos) as u64)?;
                groups.push(Group { end: at, copy });
                pos = stop;
                group += 1;
            }
        }
        if !overlays.is_empty() {
            if at != total {
                return None;
            }
            mark_overlays(&mut groups, overlays, total, |i| job.settings.frame_time(comp, i));
        }
        Some(Candidate { groups, total, limit, clips })
    }
}

struct Candidate {
    groups: Vec<Group>,
    total: u64,
    limit: u32,
    clips: BTreeMap<ItemId, AvcIntermediate>,
}

impl Candidate {
    fn finish(self, allow_bridge: bool) -> Option<((Cuts, Link), bool)> {
        let Self { groups, total, limit, clips } = self;
        let (cuts, copies, bridged) = if let Some((cuts, copies)) = stitch(&groups, total, limit) {
            (cuts, copies, false)
        } else if allow_bridge {
            let (cuts, copies) = partition(&groups, total, limit, true)?;
            (cuts, copies, true)
        } else {
            return None;
        };
        Some(((cuts, Link { clips, copies }), bridged))
    }
}

// Solo can change the picture even outside the layer span. Motion blur
// can sample outside it. Require ordinary switches and no dependencies.
// The remaining footage stack must still pass the exact plain-layer proof.
fn local_overlay(job: &Job<'_>, layer: &Layer) -> bool {
    match layer.source {
        LayerSource::Text | LayerSource::Shape => {}
        LayerSource::Solid { item } if job.project.item(item).is_some_and(|i| i.proxy.is_none() && matches!(i.kind, ItemKind::Solid(_))) => {}
        _ => return false,
    }
    layer.switches == Default::default()
        && !layer.environment
        && !layer.environment_background
        && layer.effects().is_none_or(|fx| fx.children.is_empty())
        && !layer.props.any_prop(&mut |p| p.has_expression())
        && layer.referenced_layers().is_empty()
}

// Map both ends through the actual output clock. A subframe span with no
// sampled picture has no effect. Sweep in display order before stitching
// so even overlapping titles only invalidate each closed group once.
fn mark_overlays(groups: &mut [Group], overlays: Vec<Range<Tick>>, total: u64, time: impl Fn(u64) -> Tick) {
    let lower_bound = |t| {
        let (mut lo, mut hi) = (0, total);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if time(mid) < t {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        lo
    };
    let mut spans: Vec<_> = overlays.into_iter().map(|r| lower_bound(r.start)..lower_bound(r.end)).filter(|r| !r.is_empty()).collect();
    spans.sort_unstable_by_key(|r| r.start);
    let mut spans = spans.into_iter().peekable();
    let mut start = 0;
    for group in groups {
        while spans.next_if(|r| r.end <= start).is_some() {}
        let Some(span) = spans.peek() else { break };
        if span.start < group.end {
            group.copy = None;
        }
        start = group.end;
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
fn stitch(groups: &[Group], total: u64, limit: u32) -> Option<(Cuts, Vec<CopyRun>)> {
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
        let copies: Vec<_> = groups.iter().filter_map(|group| group.copy.clone()).collect();
        return (!copies.is_empty()).then_some((cuts, copies));
    }
    partition(groups, total, limit, false)
}

// For limit >= 3, any fresh span of at least two pictures can be
// partitioned into twos and threes. The same three-piece bound applies:
// split any longer sequence after two pieces and both sides are feasible.
fn partition(groups: &[Group], total: u64, limit: u32, bridge: bool) -> Option<(Cuts, Vec<CopyRun>)> {
    if limit < 2 || groups.last()?.end != total || groups.iter().all(|g| g.copy.is_none()) {
        return None;
    }
    if bridge && limit == 2 {
        // Only one possible grid. Odd-length fresh spans are legal only
        // at the tail, even when they cover many discarded source groups.
        if total > 2 * 65_536 {
            return None;
        }
        let cuts = Cuts::linked((2..total).step_by(2).chain([total]).collect(), total, limit)?;
        let copies: Vec<_> = groups
            .iter()
            .filter_map(|g| g.copy.as_ref())
            .filter(|c| c.at.is_multiple_of(2) && (c.source.len() == 2 || (c.source.len() == 1 && c.at + 1 == total)))
            .cloned()
            .collect();
        return (!copies.is_empty()).then_some((cuts, copies));
    }
    let limit64 = u64::from(limit);
    // Best (copied pictures, cuts, previous prefix length) for each prefix.
    let mut best = vec![None; groups.len() + 1];
    best[0] = Some((0u64, 0usize, 0usize));
    for n in 1..=groups.len() {
        let end = groups[n - 1].end;
        for start in n.saturating_sub(3)..n {
            let Some((copied, cuts, _)) = best[start] else { continue };
            let len = end.checked_sub(if start == 0 { 0 } else { groups[start - 1].end })?;
            if len == 0 || (!bridge && len > limit64) || (len == 1 && end != total) {
                continue;
            }
            let saved = if start + 1 == n && len <= limit64 && groups[start].copy.is_some() { len } else { 0 };
            best[n] = best[n].max(Some((copied + saved, cuts + 1, start)));
        }
    }
    let mut ends = Vec::new();
    let mut copies = Vec::new();
    let mut n = groups.len();
    while n > 0 {
        let (_, _, start) = best[n]?;
        let end = groups[n - 1].end;
        let begin = if start == 0 { 0 } else { groups[start - 1].end };
        let len = end - begin;
        let count = len.div_ceil(limit64);
        if count > 65_536 - ends.len() as u64 {
            return None;
        }
        // Balance only fresh spans. A copied group always stays intact.
        for i in (1..=count).rev() {
            ends.push(begin + i * (len / count) + i.min(len % count));
        }
        if count == 1
            && start + 1 == n
            && let Some(copy) = &groups[start].copy
        {
            copies.push(copy.clone());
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

#[derive(Clone)]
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
    /// the count alone would also accept a repeat or permutation of groups,
    /// and a trimmed group beside a replacement shot fills the same length.
    pub(crate) fn try_copy(&self, cx: &Cx<'_>, st: &mut State<'_>) -> Result<Option<Report>> {
        if self.clips.len() != 1 || crate::wants_audio(cx.job) {
            return Ok(None);
        }
        let Some(clip) = self.clips.values().next() else { return Ok(None) };
        let movie = &clip.source;
        if movie.frames != st.total
            || self.copies.iter().map(|run| run.source.len() as u64).sum::<u64>() != st.total
            || self.copies.iter().any(|run| run.at != run.source.start as u64)
        {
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
    fn overlapping_titles_follow_sample_times_even_in_a_trim() {
        let mut plan = groups(&[3, 4, 2, 3]);
        let time = |i: u64| Tick(100 + 10 * i as i64);
        mark_overlays(&mut plan, vec![Tick(180)..Tick(190), Tick(151)..Tick(171), Tick(130)..Tick(160), Tick(101)..Tick(109)], 12, time);
        assert!(plan.iter().filter_map(|g| g.copy.as_ref().map(|c| c.at)).eq([0, 9]));
    }

    #[test]
    fn joining_one_frame_keeps_the_most_complete_source_pictures() {
        // A greedy forward join would discard the larger group.
        let (_, copies) = stitch(&groups(&[2, 1, 5]), 8, 6).unwrap();
        assert_eq!(copies.len(), 1);
        assert_eq!(copies[0].at, 3);
        // Joining the center to both singletons saves both outer groups.
        let (_, copies) = stitch(&groups(&[5, 1, 2, 1, 5]), 14, 5).unwrap();
        assert!(copies.iter().map(|run| run.at).eq([0, 9]));
        // Neither neighbor fits. Never introduce a new cut inside a GOP.
        assert!(stitch(&groups(&[5, 1, 5, 2]), 13, 5).is_none());
    }

    #[test]
    fn bridge_matches_frame_by_frame_oracle() {
        // Independent reference: start a fresh group at any picture, or
        // take an entire donor at its exact position. No three-piece bound.
        for limit in 2..=6usize {
            for code in 0..limit.pow(6) {
                let lengths: [usize; 6] = std::array::from_fn(|i| 1 + code / limit.pow(i as u32) % limit);
                let mut input = groups(&lengths);
                if code % 2 == 0 {
                    input[2].copy = None;
                }
                let total = lengths.iter().sum::<usize>();
                let mut best = vec![None; total + 1];
                best[0] = Some(0usize);
                for at in 0..total {
                    let Some(saved) = best[at] else { continue };
                    for end in at + 1..=(at + limit).min(total) {
                        if end == at + 1 && end != total {
                            continue;
                        }
                        let donor = input.iter().any(|g| g.end == end as u64 && g.copy.as_ref().is_some_and(|c| c.at == at as u64));
                        best[end] = best[end].max(Some(saved + if donor { end - at } else { 0 }));
                    }
                }
                let plan = partition(&input, total as u64, limit as u32, true);
                let copied = plan.map_or(0, |(cuts, runs)| {
                    for run in &runs {
                        let end = run.at + run.source.len() as u64;
                        for i in run.at + 1..=end {
                            assert_eq!(Cuts::finished(Some(&cuts), i, total as u64, limit as u64), i == end);
                        }
                        assert!(run.at == 0 || Cuts::finished(Some(&cuts), run.at, total as u64, limit as u64));
                    }
                    runs.iter().map(|c| c.source.len()).sum::<usize>()
                });
                assert_eq!(copied, best[total].unwrap(), "{lengths:?}, limit {limit}");
            }
        }
    }
}
