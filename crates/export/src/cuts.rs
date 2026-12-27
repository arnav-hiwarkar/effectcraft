//! Editorial cuts in comp time become exclusive ends in output picture order.
//! The dispatcher and every independent encoder share this exact partition.
use std::sync::Arc;

use effectcraft_time::Tick;

use crate::render_queue::{FieldRender, OutputFormat};
use crate::{ExportError, Fanout, Job, Report, Result, export_with_setup, kept};

#[derive(Clone)]
pub(crate) struct Cuts(Arc<[u64]>);

impl Cuts {
    fn new(job: &Job<'_>, cuts: &[Tick]) -> Result<Self> {
        let reject = |why: &str| ExportError::Unsupported(why.to_owned());
        if job.output.format != OutputFormat::H264 || job.options.hardware.is_some() || job.settings.field_render != FieldRender::Off {
            return Err(reject("Cut groups require progressive software H.264"));
        }
        let comp = job.project.comp(job.comp).ok_or(ExportError::NoComp)?;
        let settings = job.settings;
        let rate = settings.rate(comp);
        let total = settings.frame_count(comp);
        let limit = u64::from(job.output.keyint(rate.as_f64()));
        if total == 0 || limit < 2 || cuts.len() as u64 > (total - 1) / 2 {
            return Err(reject("Supply interior cuts with at least two pictures before each cut"));
        }
        let mut ends = Vec::new();
        ends.try_reserve_exact(cuts.len() + 1).map_err(|_| reject("Too many cuts"))?;
        let mut previous = 0;
        for &cut in cuts {
            // Lower bound in the actual output sampling clock, including
            // custom span offsets and fractional frame rates.
            let (mut lo, mut hi) = (previous, total);
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                if settings.frame_time(comp, mid) < cut {
                    lo = mid + 1;
                } else {
                    hi = mid;
                }
            }
            // A new encoder cannot coordinate adjacent IDR identifiers.
            // The final group may contain a single picture.
            if lo == total || lo - previous < 2 {
                return Err(reject("Cuts must be ordered, interior and at least two output pictures apart"));
            }
            ends.push(lo);
            previous = lo;
        }
        ends.push(total);
        if ends[0] > limit || ends.windows(2).any(|pair| pair[1] - pair[0] > limit) {
            return Err(reject("Increase the keyframe interval to cover the longest shot"));
        }
        Ok(Self(ends.into()))
    }

    // The linker has already intersected closed source groups with
    // the timeline. Never invent an IDR inside a copied group.
    pub(crate) fn linked(ends: Vec<u64>, total: u64, limit: u32) -> Option<Self> {
        let mut start = 0;
        for &end in &ends {
            let len = end.checked_sub(start)?;
            if len == 0 || len > u64::from(limit) || (len == 1 && end != total) {
                return None;
            }
            start = end;
        }
        (start == total && total > 0 && limit >= 2).then(|| Self(ends.into()))
    }

    /// Dispatch must release a worker on exactly the picture that flushes
    /// its encoder, including when a legacy run stops at a replay seam.
    pub(crate) fn finished(plan: Option<&Self>, next: u64, end: u64, interval: u64) -> bool {
        next == end
            || match plan {
                Some(cuts) => cuts.0.binary_search(&next).is_ok(),
                None => next.is_multiple_of(interval),
            }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn after(&self, picture: u64) -> Option<u64> {
        self.0.get(self.0.partition_point(|&end| end <= picture)).copied()
    }

    pub(crate) fn groups(&self) -> usize {
        self.0.len()
    }
}

/// Export progressive software H.264 with one closed group per shot. Supply
/// strictly increasing interior cut times in composition time, or an empty
/// slice for one shot within the keyframe interval. Each cut starts
/// on the first output picture at or after that time. Each nonfinal shot
/// needs at least two pictures and all shots must fit the keyframe interval.
/// Invalid partitions fail before opening the output. Each shot gets a fresh
/// bitrate controller, so quality and size can differ from continuous export.
/// Audio is continuous. This path bypasses packet replay and disk histories.
pub async fn export_cut_groups_async(job: &Job<'_>, cuts: &[Tick], progress: &mut dyn FnMut(&crate::Progress) -> bool) -> Result<Report> {
    let plan = Cuts::new(job, cuts)?;
    export_with_setup(job, progress, kept::RateReuse::Whole, true, Fanout::default(), |cx| cx.cut_groups = Some(plan), |_| {}).await
}
