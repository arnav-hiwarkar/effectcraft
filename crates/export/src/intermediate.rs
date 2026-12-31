//! Opt-in whole-movie and frame-range reuse. Only a completed export can mint an intermediate.
//! Keep its exact settings alongside its bytes: a MOV cannot tell us, for example,
//! the working depth of the composition that produced it.

pub(crate) mod avc;

use std::collections::BTreeSet;
use std::io::Write;
use std::ops::Range;
use std::sync::atomic::Ordering;
use std::sync::{Arc, OnceLock};

use craft_media::isobmff::{self, Brand, Mp4Writer, SampleEntry, TrackConfig, TrackKind, WriteSample, WriterOptions};
use effectcraft_project::{Comp, ItemId, ItemKind, Layer, LayerSource, Project, ProjectSettings, build};
use effectcraft_time::{FrameRate, Tick};

use crate::pipeline::Stage;
use crate::render_queue::{Channels, OutputFormat, OutputModule, RenderLog, RenderSettings, TimeSpan};
use crate::{Cx, ExportError, Job, Progress, Report, Result, State, io};

/// Keep byte ranges, not decoded frames or the demuxer's seek tables.
/// Every cut shares this index, never a previous job's selected ranges.
struct SampleIndex {
    entry: SampleEntry,
    timescale: u32,
    duration: u32,
    payloads: Vec<Range<usize>>,
}

/// A video-only ProRes MOV and the recipe used to make it. The host owns its
/// lifetime and can share the bytes with its media pool without a second copy.
#[derive(Clone)]
pub struct ProResIntermediate(Arc<Movie>);

struct Movie {
    movie: Arc<[u8]>,
    index: OnceLock<Option<SampleIndex>>,
    output: OutputModule,
    settings: RenderSettings,
    project: ProjectSettings,
    nested_switches: bool,
    size: (u32, u32),
    rate: FrameRate,
    frames: u64,
}

enum Capture<'a> {
    ProRes,
    AvcCuts(&'a [Tick]),
    #[cfg(feature = "sealed-track")]
    SealedAvc,
}

impl ProResIntermediate {
    /// Render into memory instead of writing the job's path. Choose the Proxy
    /// profile for an offline intermediate. The byte limit covers the encoded
    /// file, excluding allocator overhead and conversion to shared storage.
    pub async fn render(job: Job<'_>, limit: u64, progress: &mut dyn FnMut(&Progress) -> bool) -> Result<Self> {
        if job.output.format != OutputFormat::ProRes || crate::wants_audio(&job) || job.sink.is_some() {
            return Err(ExportError::Unsupported("An intermediate requires a video-only ProRes job without another sink".into()));
        }
        Movie::capture(job, limit, Capture::ProRes, progress).await.map(|(movie, _)| Self(Arc::new(movie)))
    }

    pub fn bytes(&self) -> Arc<[u8]> {
        self.0.movie.clone()
    }

    /// Export an imported intermediate. A strict job with an untouched source
    /// and identical output can preserve the original compressed samples of
    /// the entire movie, a frame-aligned range or straight cuts across
    /// independently verified imports of that same movie.
    /// Any miss uses the ordinary export pipeline. The timing receipt identifies
    /// passthrough separately from an encode or a disk-cache hit.
    pub async fn export(&self, job: &Job<'_>, progress: &mut dyn FnMut(&Progress) -> bool) -> Result<Report> {
        crate::export_with_setup(
            job,
            progress,
            crate::kept::RateReuse::Whole,
            false,
            Default::default(),
            |cx| cx.intermediate = Some(Box::new(self.clone())),
            |_| {},
        )
        .await
    }

    pub(crate) fn try_copy(&self, cx: &Cx<'_>, comp: &Comp, st: &mut State<'_>) -> Result<Option<Report>> {
        self.0.try_copy(cx, comp, st)
    }
}

impl Movie {
    async fn capture(job: Job<'_>, limit: u64, kind: Capture<'_>, progress: &mut dyn FnMut(&Progress) -> bool) -> Result<(Self, Report)> {
        let rate = job.settings.rate(job.project.comp(job.comp).ok_or(ExportError::NoComp)?);
        let movie = Arc::new(OnceLock::new());
        let captured = movie.clone();
        let sink = move |_: &str, bytes: Vec<u8>| {
            let _ = captured.set(Arc::<[u8]>::from(bytes));
        };
        let mut capture = Job { sink: Some(&sink), ..job };
        capture.options.strict_footage = true;
        capture.options.strict_sink_budget = Some(limit.min(capture.options.strict_sink_budget.unwrap_or(limit)));
        capture.options.log = RenderLog::ErrorsOnly;
        capture.options.kept = None;
        capture.options.storage = None;
        let report = match kind {
            Capture::AvcCuts(times) => crate::export_cut_groups_async(&capture, times, progress).await?,
            Capture::ProRes => crate::export_async(&capture, progress).await?,
            #[cfg(feature = "sealed-track")]
            Capture::SealedAvc => {
                crate::export_with_setup(&capture, progress, crate::kept::RateReuse::Whole, false, Default::default(), |cx| cx.sealing_avc = true, |_| {})
                    .await?
            }
        };
        let movie = movie.get().filter(|m| m.len() as u64 == report.bytes).ok_or_else(|| io("Missing intermediate movie"))?;
        let source = Self {
            movie: movie.clone(),
            index: OnceLock::new(),
            output: capture.output.clone(),
            settings: capture.settings.clone(),
            project: capture.project.settings.clone(),
            nested_switches: capture.nested_switches,
            size: (report.width, report.height),
            rate,
            frames: report.frames,
        };
        Ok((source, report))
    }

    fn matches_picture(&self, footage: &effectcraft_project::Footage) -> bool {
        // With full chroma there is no subsampling grid to align at odd edges.
        // Keep the existing even-size restriction for 4:2:2.
        let (w, h) = self.size;
        let full = self.output.format == OutputFormat::ProRes && self.output.effective_prores_profile().is_4444();
        match self.output.channels {
            Channels::Rgb => full || (w.is_multiple_of(2) && h.is_multiple_of(2)),
            Channels::Rgba => {
                // The importer treats alpha as straight. Passing a black-matted
                // capture through would skip the interpretation on re-export.
                full && self.output.alpha_mode == crate::render_queue::AlphaMode::Straight && footage.alpha == effectcraft_project::AlphaMode::Straight
            }
            // A stored matte is an opaque greyscale picture. Extracting its
            // alpha again would produce white, not the original matte.
            Channels::Alpha => false,
        }
    }

    fn matches_recipe(&self, job: &Job<'_>) -> bool {
        self.matches_video_recipe(job, job.output)
    }

    fn matches_video_recipe(&self, job: &Job<'_>, output: &OutputModule) -> bool {
        job.options.strict_footage
            && !job.options.staged_timeline
            && job.options.hardware.is_none()
            && job.options.log != RenderLog::PlusPerFrameInfo
            && *output == self.output
            && *job.settings == (RenderSettings { time_span: job.settings.time_span, ..self.settings.clone() })
            && job.project.settings == self.project
            && job.nested_switches == self.nested_switches
            && self.project.working_space.is_none()
            && self.project.output_space.is_none()
            && !self.output.crop.enabled
            && !self.output.resize.enabled
            && matches!(self.settings.time_span, TimeSpan::WorkArea | TimeSpan::LengthOfComp)
            && self.settings == (RenderSettings { time_span: self.settings.time_span, ..Default::default() })
            && job.project.item(job.comp).is_some_and(|item| item.proxy.is_none())
    }

    fn matches_item(&self, job: &Job<'_>, item: ItemId) -> bool {
        let Some(source) = job.project.item(item).filter(|i| i.proxy.is_none()) else { return false };
        let ItemKind::Footage(f) = &source.kind else { return false };
        if (f.width, f.height) != self.size
            || !self.matches_picture(f)
            || f.frame_rate != self.rate
            || f.duration != self.rate.tick_of(self.frames as i64)
            || f.has_audio
            || !f.has_video
            || f.pixel_aspect != 1.0
            || f.tone_map_hdr
            || f.missing
            || f.duration <= Tick::ZERO
        {
            return false;
        }
        job.footage.matches_movie(item, f, &self.movie)
    }

    fn plain_footage(&self, job: &Job<'_>, comp: &Comp) -> bool {
        let mut expected = Comp::new(self.size.0, self.size.1, self.rate, comp.duration);
        expected.work_area = comp.work_area;
        // Rebuild each layer against the same empty comp. Only timing
        // and display names may differ. Check all switches, IDs,
        // effects, expressions and any future additions to the layer model.
        let mut project = Project::default();
        for layer in &comp.layers {
            let LayerSource::Footage { item } = layer.source else { return false };
            let Some(source) = job.project.item(item) else { return false };
            if layer.id.0 > u64::MAX / 2 {
                return false;
            }
            project.next_id = layer.id.0;
            let mut plain = build::layer(&mut project, &expected, &layer.name, layer.source.clone(), self.size, None);
            // build::layer uniquifies the layer name after naming the root
            // group. Repeated clips can therefore have different display names.
            plain.props.name.clone_from(&layer.props.name);
            plain.label = source.label;
            plain.start_time = layer.start_time;
            plain.in_point = layer.in_point;
            plain.out_point = layer.out_point;
            if *layer != plain {
                return false;
            }
        }
        expected.layers = comp.layers.clone();
        *comp == expected
    }

    fn frame(&self, t: Tick) -> Option<usize> {
        let index = self.rate.frame_at(t);
        usize::try_from(index).ok().filter(|_| self.rate.tick_of(index) == t)
    }

    fn source_range(&self, layer: &Layer, start: Tick, end: Tick) -> Option<Range<usize>> {
        // With fractional ticks per frame, subtracting a rounded offset
        // could cross a sample boundary somewhere inside the cut.
        let offset = layer.start_time;
        if offset != Tick::ZERO && (self.rate.frame_duration() != self.rate.tick_of(1) || self.rate.snap(offset) != offset) {
            return None;
        }
        let source = |t: Tick| self.frame(Tick(t.0.checked_sub(offset.0)?));
        // Refuse any layer that relies on clamping or looping at either end,
        // even if the output work area happens to hide the overrun.
        source(layer.in_point)?;
        if source(layer.out_point)? as u64 > self.frames {
            return None;
        }
        Some(source(start)?..source(end)?)
    }

    fn cuts(&self, comp: &Comp, span: (Tick, Tick), total: u64) -> Option<Vec<Range<usize>>> {
        let mut cuts: Vec<Range<usize>> = Vec::new();
        self.visit_cuts(comp, span, total, |layer, start, stop| {
            let range = self.source_range(layer, start, stop)?;
            if let Some(last) = cuts.last_mut()
                && last.end == range.start
            {
                last.end = range.end;
            } else {
                cuts.push(range);
            }
            Some(())
        })?;
        Some(cuts)
    }

    fn visit_cuts(&self, comp: &Comp, span: (Tick, Tick), total: u64, mut visit: impl FnMut(&Layer, Tick, Tick) -> Option<()>) -> Option<()> {
        let (mut cursor, end) = span;
        let frames = self.frame(end)?.checked_sub(self.frame(cursor)?)?;
        if frames == 0 || frames as u64 != total {
            return None;
        }
        let mut layers: Vec<_> = comp.layers.iter().collect();
        layers.sort_unstable_by_key(|layer| layer.in_point);
        for layer in layers {
            let start = layer.in_point.max(span.0);
            let stop = layer.out_point.min(end);
            if start >= stop {
                continue;
            }
            // Exactly one picture must cover every instant. Sorting by
            // timeline position makes stack order irrelevant for hard cuts.
            if start != cursor {
                return None;
            }
            visit(layer, start, stop)?;
            cursor = stop;
        }
        (cursor == end).then_some(())
    }

    // A full copy needs no index. On the first cut validate the complete
    // track once, before opening a destination. Only this handle's immutable
    // MOV supplies the offsets. The provider must still confirm every export.
    fn sample_index(&self) -> Option<SampleIndex> {
        let movie = isobmff::open(self.movie.as_ref()).ok()?;
        let [track] = movie.tracks.as_slice() else { return None };
        let [entry] = track.entries.as_slice() else { return None };
        if track.kind != TrackKind::Video || !track.edits.is_empty() || i64::from(track.timescale) != self.rate.num || track.samples.len() as u64 != self.frames
        {
            return None;
        }
        let duration = u32::try_from(self.rate.den).ok()?;
        let mut payloads = Vec::with_capacity(track.samples.len());
        for (index, sample) in track.samples.iter().enumerate() {
            if !sample.is_sync
                || sample.description_index != 1
                || sample.duration != duration
                || sample.pts != sample.dts
                || (index as i64).checked_mul(self.rate.den)? != sample.dts
            {
                return None;
            }
            let start = usize::try_from(sample.offset).ok()?;
            let end = start.checked_add(sample.size as usize)?;
            if start == end || end > self.movie.len() {
                return None;
            }
            payloads.push(start..end);
        }
        Some(SampleIndex { entry: entry.clone(), timescale: track.timescale, duration, payloads })
    }

    fn remux(&self, cx: &Cx<'_>, path: &str, cuts: &[Range<usize>]) -> Result<Option<u64>> {
        let Some(index) = self.index.get_or_init(|| self.sample_index()) else { return Ok(None) };
        if cuts.iter().any(|cut| index.payloads.get(cut.clone()).is_none()) {
            return Ok(None);
        }

        // The source movie clock may fit its total duration but round the
        // shorter cut. The native track clock represents every frame exactly.
        let mut opts = WriterOptions::new(Brand::Mov);
        opts.movie_timescale = index.timescale;
        let mut file = cx.create(path)?;
        let mut mux = Mp4Writer::new(&mut file, opts).map_err(io)?;
        let video = mux.add_track(TrackConfig::new(index.entry.clone(), index.timescale)).map_err(io)?;
        for sample in cuts.iter().flat_map(|cut| &index.payloads[cut.clone()]) {
            if stopped(cx) {
                return Err(ExportError::Cancelled);
            }
            let data = self.movie.get(sample.clone()).ok_or_else(|| io("Missing intermediate sample"))?;
            mux.write_sample(video, WriteSample { data, duration: index.duration, composition_offset: 0, is_sync: true }).map_err(io)?;
        }
        mux.finish().map_err(io)?;
        file.finish().map(Some)
    }

    fn copy_file(&self, cx: &Cx<'_>, path: &str) -> Result<u64> {
        let mut file = cx.create(path)?;
        file.check_size(self.movie.len() as u64)?;
        for part in self.movie.chunks(1 << 20) {
            if stopped(cx) {
                return Err(ExportError::Cancelled);
            }
            file.write_all(part).map_err(io)?;
        }
        file.finish()
    }

    pub(crate) fn try_copy(&self, cx: &Cx<'_>, comp: &Comp, st: &mut State<'_>) -> Result<Option<Report>> {
        if !self.matches_recipe(cx.job) || !self.plain_footage(cx.job, comp) {
            return Ok(None);
        }
        let Some(cuts) = self.cuts(comp, cx.settings.span(comp), st.total) else { return Ok(None) };
        // Coalescing adjacent samples can erase an import boundary. Keep
        // every item's proof separate even when the paths are identical.
        let mut sources = BTreeSet::new();
        for layer in &comp.layers {
            let LayerSource::Footage { item } = layer.source else { return Ok(None) };
            sources.insert(item);
        }
        let unchanged = || sources.iter().all(|&item| self.matches_item(cx.job, item));
        if !unchanged() {
            return Ok(None);
        }
        let (w, h) = self.size;
        let path = cx.place_stream(w, h, st.total, self.rate.as_f64(), false);
        let whole = matches!(cuts.as_slice(), [range] if range.start == 0 && range.end as u64 == self.frames);
        let bytes = cx.timed(Stage::Write, || {
            if !whole {
                return self.remux(cx, &path, &cuts);
            }
            self.copy_file(cx, &path).map(Some)
        })?;
        let Some(bytes) = bytes else { return Ok(None) };
        st.advance(st.total)?;
        if stopped(cx) {
            return Err(ExportError::Cancelled);
        }
        if !unchanged() {
            return Err(io("Source changed while copying the intermediate"));
        }
        let _ = cx.passed_through.set(if whole { "original MOV bytes" } else { "remuxed original samples" });
        Ok(Some(Report { path, bytes, ..Default::default() }))
    }
}

fn stopped(cx: &Cx<'_>) -> bool {
    cx.options.stop.is_some_and(|flag| flag.load(Ordering::Relaxed))
}
