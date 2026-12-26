//! Opt-in whole-movie and frame-range reuse. Only a completed export can mint an intermediate.
//! Keep its exact settings alongside its bytes: a MOV cannot tell us, for example,
//! the working depth of the composition that produced it.

use std::io::Write;
use std::ops::Range;
use std::sync::atomic::Ordering;
use std::sync::{Arc, OnceLock};

use craft_media::isobmff::{self, Brand, Mp4Writer, Sample, TrackConfig, TrackKind, WriteSample, WriterOptions};
use effectcraft_project::{Comp, ItemKind, LayerSource, Project, ProjectSettings, build};
use effectcraft_time::{FrameRate, Tick};

use crate::pipeline::Stage;
use crate::render_queue::{Channels, OutputFormat, OutputModule, RenderLog, RenderSettings, TimeSpan};
use crate::{Cx, ExportError, Job, Progress, Report, Result, State, io};

/// A video-only ProRes MOV and the recipe used to make it. The host owns its
/// lifetime and can share the bytes with its media pool without a second copy.
#[derive(Clone)]
pub struct ProResIntermediate {
    movie: Arc<[u8]>,
    output: OutputModule,
    settings: RenderSettings,
    project: ProjectSettings,
    nested_switches: bool,
    size: (u32, u32),
    rate: FrameRate,
    frames: u64,
}

impl ProResIntermediate {
    /// Render into memory instead of writing the job's path. Choose the Proxy
    /// profile for an offline intermediate. The byte limit covers the encoded
    /// file, excluding allocator overhead and conversion to shared storage.
    pub async fn render(job: Job<'_>, limit: u64, progress: &mut dyn FnMut(&Progress) -> bool) -> Result<Self> {
        if job.output.format != OutputFormat::ProRes || crate::wants_audio(&job) || job.sink.is_some() {
            return Err(ExportError::Unsupported("An intermediate requires a video-only ProRes job without another sink".into()));
        }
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
        let report = crate::export_async(&capture, progress).await?;
        let movie = movie.get().filter(|m| m.len() as u64 == report.bytes).ok_or_else(|| io("Missing intermediate movie"))?;
        Ok(Self {
            movie: movie.clone(),
            output: capture.output.clone(),
            settings: capture.settings.clone(),
            project: capture.project.settings.clone(),
            nested_switches: capture.nested_switches,
            size: (report.width, report.height),
            rate,
            frames: report.frames,
        })
    }

    pub fn bytes(&self) -> Arc<[u8]> {
        self.movie.clone()
    }

    /// Export an imported intermediate. A strict job with an untouched source
    /// and identical output can preserve the original compressed samples of
    /// the entire movie or a frame-aligned work area or custom span.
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

    fn matches_picture(&self, footage: &effectcraft_project::Footage) -> bool {
        // With full chroma there is no subsampling grid to align at odd edges.
        // Keep the existing even-size restriction for 4:2:2.
        let (w, h) = self.size;
        let full = self.output.effective_prores_profile().is_4444();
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

    fn matches(&self, job: &Job<'_>, comp: &Comp) -> bool {
        if !job.options.strict_footage
            || job.options.staged_timeline
            || job.options.hardware.is_some()
            || job.options.log == RenderLog::PlusPerFrameInfo
            || *job.output != self.output
            || *job.settings != (RenderSettings { time_span: job.settings.time_span, ..self.settings.clone() })
            || job.project.settings != self.project
            || job.nested_switches != self.nested_switches
            || self.project.working_space.is_some()
            || self.project.output_space.is_some()
            || self.output.crop.enabled
            || self.output.resize.enabled
            || !matches!(self.settings.time_span, TimeSpan::WorkArea | TimeSpan::LengthOfComp)
            || self.settings != (RenderSettings { time_span: self.settings.time_span, ..Default::default() })
            || comp.layers.len() != 1
            || job.project.item(job.comp).is_none_or(|item| item.proxy.is_some())
        {
            return false;
        }
        let layer = &comp.layers[0];
        let LayerSource::Footage { item } = layer.source else { return false };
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
        // Build the exact identity layer, including the entire property tree.
        // Unknown additions, expressions and animation all cause a miss. Only
        // accept the builder's original contiguous IDs and leave ample room
        // for its allocations even when the file contains extreme IDs.
        if layer.id.0 > u64::MAX / 2 {
            return false;
        }
        let mut expected = Comp::new(self.size.0, self.size.1, self.rate, f.duration);
        let mut project = Project { next_id: layer.id.0, ..Default::default() };
        let mut plain = build::layer(&mut project, &expected, &layer.name, layer.source.clone(), self.size, None);
        plain.label = source.label;
        expected.layers.push(plain);
        // The work area selects samples but cannot alter this plain layer.
        expected.work_area = comp.work_area;
        *comp == expected && job.footage.matches_movie(item, f, &self.movie)
    }

    fn payload(&self, sample: &Sample) -> Option<&[u8]> {
        let start = usize::try_from(sample.offset).ok()?;
        self.movie.get(start..start.checked_add(sample.size as usize)?)
    }

    // Only our own progressive, constant-rate output can reach here. Check the
    // actual table before opening a destination so an unexpected edit, delay
    // or sample description change falls back to ordinary rendering.
    fn remux(&self, cx: &Cx<'_>, path: &str, range: Range<usize>) -> Result<Option<u64>> {
        let Ok(movie) = isobmff::open(self.movie.as_ref()) else { return Ok(None) };
        let [track] = movie.tracks.as_slice() else { return Ok(None) };
        let [entry] = track.entries.as_slice() else { return Ok(None) };
        let Some(samples) = track.samples.get(range.clone()) else { return Ok(None) };
        if track.kind != TrackKind::Video
            || !track.edits.is_empty()
            || i64::from(track.timescale) != self.rate.num
            || track.samples.len() as u64 != self.frames
            || range.zip(samples).any(|(index, s)| {
                !s.is_sync
                    || s.description_index != 1
                    || s.size == 0
                    || i64::from(s.duration) != self.rate.den
                    || s.pts != s.dts
                    || (index as i64).checked_mul(self.rate.den) != Some(s.dts)
                    || self.payload(s).is_none()
            })
        {
            return Ok(None);
        }

        // The source movie clock may fit its total duration but round the
        // shorter cut. The native track clock represents every frame exactly.
        let mut opts = WriterOptions::new(Brand::Mov);
        opts.movie_timescale = track.timescale;
        let mut file = cx.create(path)?;
        let mut mux = Mp4Writer::new(&mut file, opts).map_err(io)?;
        let video = mux.add_track(TrackConfig::new(entry.clone(), track.timescale)).map_err(io)?;
        for sample in samples {
            if stopped(cx) {
                return Err(ExportError::Cancelled);
            }
            let data = self.payload(sample).ok_or_else(|| io("Missing intermediate sample"))?;
            mux.write_sample(video, WriteSample { data, duration: sample.duration, composition_offset: 0, is_sync: true }).map_err(io)?;
        }
        mux.finish().map_err(io)?;
        file.finish().map(Some)
    }

    pub(crate) fn try_copy(&self, cx: &Cx<'_>, comp: &Comp, st: &mut State<'_>) -> Result<Option<Report>> {
        // A zero-length or sub-frame span can still plan one output frame.
        // Require both boundaries to map exactly to retained sample indices.
        let Ok(first) = u64::try_from(cx.settings.first_frame(comp)) else { return Ok(None) };
        let Some(end) = first.checked_add(st.total).filter(|&end| end <= self.frames) else { return Ok(None) };
        if cx.settings.span(comp) != (cx.settings.frame_time(comp, 0), cx.settings.frame_time(comp, st.total)) || !self.matches(cx.job, comp) {
            return Ok(None);
        }
        let (w, h) = self.size;
        let path = cx.place_stream(w, h, st.total, self.rate.as_f64(), false);
        let whole = st.total == self.frames;
        let bytes = cx.timed(Stage::Write, || {
            if !whole {
                let (Ok(start), Ok(end)) = (usize::try_from(first), usize::try_from(end)) else { return Ok(None) };
                return self.remux(cx, &path, start..end);
            }
            let mut file = cx.create(&path)?;
            file.check_size(self.movie.len() as u64)?;
            for part in self.movie.chunks(1 << 20) {
                if stopped(cx) {
                    return Err(ExportError::Cancelled);
                }
                file.write_all(part).map_err(io)?;
            }
            file.finish().map(Some)
        })?;
        let Some(bytes) = bytes else { return Ok(None) };
        st.advance(st.total)?;
        if stopped(cx) {
            return Err(ExportError::Cancelled);
        }
        if !self.matches(cx.job, comp) {
            return Err(io("Source changed while copying the intermediate"));
        }
        let _ = cx.passed_through.set(if whole { "original MOV bytes" } else { "remuxed original samples" });
        Ok(Some(Report { path, bytes, ..Default::default() }))
    }
}

fn stopped(cx: &Cx<'_>) -> bool {
    cx.options.stop.is_some_and(|flag| flag.load(Ordering::Relaxed))
}
