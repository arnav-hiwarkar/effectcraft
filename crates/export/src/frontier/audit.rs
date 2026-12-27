//! Reopen a finalized private preview. Only actual compressed sample sizes
//! and decoded, displayed pictures can satisfy the publication limits.
mod inputs;

use std::fs::File;

use craft_media::isobmff::{CodecConfig, ColorInfo, Track, TrackKind, open};
use craft_video::h264::decode::{Decoder, Picture};
use effectcraft_raster::yuv::Planes;

use self::inputs::{Inputs, Prefix};
use super::ranked::Floor;
use super::{Pictures, Run, Status, invalid};
use crate::plan::ExportPlan;
use crate::shot::{Budget, GopCap};
use crate::{Job, Report};

/// Additional requirements for ranked previews. The caller must establish
/// the permissible peak from viewing tests. A code difference is not a JND.
#[derive(Clone, Copy)]
pub struct Audit<'a> {
    /// Upper bound for the exact input cache. An incomplete cache vetoes a preview.
    pub cache_bytes: usize,
    /// One absolute code-value ceiling per shot, applied to every Y, Cb and Cr
    /// sample. Zero demands exact reproduction. No implicit masking credit.
    pub max_error: &'a [u8],
}

/// Measurements in the same order as the caller's shot floors.
#[derive(Debug, Default, Clone, Copy)]
pub struct Observation {
    pub video_bits: u64,
    /// Unweighted sum of squared differences over all three 8-bit planes.
    pub loss: u64,
    pub peak_error: u8,
}

/// Never leaves the ranked request that owns the immutable reference cache.
#[derive(Default)]
pub(super) struct History {
    peaks: Vec<[u8; 3]>,
    inputs: Option<Inputs>,
    pub retain: bool,
}

/// Kept only inside one shared calibration loop, with a single immutable
/// Pictures instance and a fixed one-shot-per-GOP partition. Unlike ranked
/// upgrades, a different trial is allowed to be worse on any picture.
#[derive(Default)]
pub(super) struct TrialCache {
    inputs: Option<Inputs>,
    pub hits: usize,
}

pub(super) struct TrialAudit<'a> {
    pub cache: &'a mut TrialCache,
    pub last: Option<&'a [Observation]>,
    pub retain: bool,
}

pub(super) struct Review<'a> {
    pub floors: &'a [Floor],
    pub groups: &'a [GopCap],
    pub budget: Budget,
    pub limits: &'a [u8],
    pub previous: Option<&'a [Observation]>,
    pub history: Option<&'a mut History>,
    pub trial: Option<TrialAudit<'a>>,
}

fn reject(reason: &str) -> Status {
    Status::Failed(invalid(reason))
}

fn no_improvement() -> Status {
    reject("decoded preview has no measured improvement")
}

fn failed(error: impl std::fmt::Display) -> Status {
    Status::Failed(crate::io(error))
}

// An inherited measurement still requires complete output planes. Padding
// beyond the last visible sample is immaterial, just as in plane().
fn complete(width: u32, height: u32, stride: usize, len: usize) -> bool {
    let w = width as usize;
    w > 0 && stride >= w && height.checked_sub(1).is_some_and(|last| {
        (last as usize).checked_mul(stride).and_then(|start| start.checked_add(w)).is_some_and(|end| end <= len)
    })
}

impl Observation {
    fn plane(&mut self, source: &[u8], decoded: &[u8], width: usize, stride: usize, limit: u8) -> Result<u8, Status> {
        if width == 0 || stride < width || source.is_empty() || !source.len().is_multiple_of(width) {
            return Err(reject("invalid preview plane geometry"));
        }
        let mut plane_peak = 0;
        for (row, original) in source.chunks_exact(width).enumerate() {
            let actual = row.checked_mul(stride).and_then(|offset| decoded.get(offset..)?.get(..width)).ok_or_else(|| reject("short decoded preview plane"))?;
            // Equality covers every visible code, including a partial final
            // span. Neither a held source nor an earlier decode proves a hit.
            for (left, right) in original.chunks(256).zip(actual.chunks(256)) {
                if left == right {
                    continue;
                }
                // At most 256 * 255² fits in u32. Keep the two reductions
                // local so the compiler can vectorize the dense case.
                let mut peak = 0;
                let mut loss = 0_u32;
                for (&a, &b) in left.iter().zip(right) {
                    let error = a.abs_diff(b);
                    peak = peak.max(error);
                    loss += u32::from(error).pow(2);
                }
                if peak > limit {
                    return Err(reject("preview exceeds the shot's peak sample error"));
                }
                plane_peak = plane_peak.max(peak);
                self.loss += u64::from(loss);
            }
        }
        self.peak_error = self.peak_error.max(plane_peak);
        Ok(plane_peak)
    }

    fn compare(&mut self, source: &Planes<u8>, actual: &Picture, limit: u8) -> Result<[u8; 3], Status> {
        let w = actual.width as usize;
        Ok([
            self.plane(&source.y, &actual.y, w, actual.y_stride, limit)?,
            self.plane(&source.u, &actual.u, w.div_ceil(2), actual.uv_stride, limit)?,
            self.plane(&source.v, &actual.v, w.div_ceil(2), actual.uv_stride, limit)?,
        ])
    }
}

impl Review<'_> {
    // Only a complete decoder transcript can inherit a trial's drain.
    // Keep current sample accounting and reapply current limits even then.
    fn repeat_trial(&self, observations: &mut [Observation]) -> Result<(), Status> {
        let last = self.trial.as_ref().and_then(|trial| trial.last).ok_or_else(|| reject("missing calibration evidence"))?;
        if last.len() != observations.len() || last.len() != self.groups.len() || last.len() != self.floors.len() || last.len() != self.limits.len() {
            return Err(reject("incomplete calibration evidence"));
        }
        let mut start = 0;
        for (i, (prior, current)) in last.iter().zip(observations.iter_mut()).enumerate() {
            let end = self.groups[i].end;
            if self.floors[i].frames != (start..end) || prior.video_bits != current.video_bits || prior.peak_error > self.limits[i] {
                return Err(reject("inconsistent calibration evidence"));
            }
            current.loss = prior.loss;
            current.peak_error = prior.peak_error;
            start = end;
        }
        self.accept(observations)
    }

    fn retain_inputs(&mut self, recording: Option<Inputs>) {
        if let Some(trial) = &mut self.trial {
            if trial.retain {
                trial.cache.inputs = recording;
            }
        } else if let Some(history) = &mut self.history
            && history.retain
        {
            history.inputs = recording;
        }
    }

    fn record_peaks(&mut self, displayed: u64, actual: [u8; 3]) -> Result<(), Status> {
        let Some(history) = &mut self.history else {
            return if self.previous.is_none() { Ok(()) } else { Err(reject("missing preview peak history")) };
        };
        if self.previous.is_none() {
            history.peaks.push(actual);
            return Ok(());
        }
        // Each displayed index is visited once, including delayed pictures at
        // flush. Any failure ends the run, so the old slot can be reused now.
        let prior = history.peaks.get_mut(displayed as usize).ok_or_else(|| reject("missing preview picture peaks"))?;
        if actual.iter().zip(prior.iter()).any(|(new, old)| new > old) {
            return Err(reject("decoded preview increases a picture's luma or chroma peak error"));
        }
        *prior = actual;
        Ok(())
    }

    // The decoder received exactly the same calls from zero on the same
    // immutable references. Require the entire shot to have been returned.
    // The current sample table still supplies its rate, never the old table.
    fn reuse_shot(&self, shot: usize, frame: u64, prefix: &Prefix, actual: &mut Observation) -> Result<bool, Status> {
        let floor = self.floors.get(shot).ok_or_else(|| reject("missing shot floor"))?;
        if floor.frames.end > prefix.displayed {
            return Ok(false);
        }
        let prior = self.previous.and_then(|v| v.get(shot)).ok_or_else(|| reject("missing prior shot"))?;
        let peaks = self.history.as_ref().and_then(|h| h.peaks.get(frame as usize)).ok_or_else(|| reject("missing prior picture peaks"))?;
        if peaks.iter().any(|&peak| peak > self.limits[shot] || peak > prior.peak_error) {
            return Err(reject("inconsistent prior preview peaks"));
        }
        actual.loss = prior.loss;
        actual.peak_error = prior.peak_error;
        Ok(true)
    }

    // Loss and peak can only rise as more pictures arrive. Equality can
    // still pass when a different shot improves, so defer that decision.
    fn check_prefix(&self, index: usize, actual: &Observation) -> Result<bool, Status> {
        let floor = self.floors.get(index).ok_or_else(|| reject("missing shot floor"))?;
        let previous = self.previous.and_then(|p| p.get(index));
        let baseline = previous.map_or(floor.missing_loss, |p| p.loss);
        if actual.loss > floor.max_loss || actual.loss > baseline || previous.is_some_and(|p| actual.peak_error > p.peak_error) {
            return Err(reject("decoded preview regresses a shot or exceeds its floor"));
        }
        Ok(actual.loss < baseline)
    }

    fn accept(&self, observations: &[Observation]) -> Result<(), Status> {
        if observations.len() != self.floors.len() || self.previous.is_some_and(|old| old.len() != observations.len()) {
            return Err(reject("missing shot measurements"));
        }
        let mut better = false;
        for (index, actual) in observations.iter().enumerate() {
            better |= self.check_prefix(index, actual)?;
        }
        if !better {
            return Err(no_improvement());
        }
        Ok(())
    }

    // Check every group against the already parsed sample table before
    // opening the decoder. A late oversized packet can veto the entire pass.
    fn payloads(&self, track: &Track, step: i64, run: &Run<'_>, job: &Job<'_>) -> Result<Vec<Observation>, Status> {
        let mut observations = vec![Observation::default(); self.floors.len()];
        let mut total = 0_u64;
        let mut start = 0_u64;
        let mut shot = 0_usize;
        for group in self.groups {
            run.remaining(job)?;
            let mut bits = 0_u64;
            for i in start..group.end {
                let sample = track.samples.get(i as usize).ok_or_else(|| reject("missing preview sample"))?;
                let pts = sample.pts.checked_add(track.edit_offset).ok_or_else(|| reject("invalid preview timestamp"))?;
                if sample.size == 0
                    || sample.description_index != 1
                    || sample.is_sync != (i == start)
                    || sample.dts != i as i64 * step
                    || i64::from(sample.duration) != step
                    || !(start as i64 * step..group.end as i64 * step).contains(&pts)
                {
                    return Err(reject("preview samples diverge from the planned GOPs"));
                }
                // At most 65,536 samples, each with a u32 byte count.
                bits += u64::from(sample.size) * 8;
            }
            total += bits;
            if bits > group.max_bits || total > self.budget.max_bits {
                return Err(reject("staged preview exceeds the group or movie bit budget"));
            }
            let observation = observations.get_mut(shot).ok_or_else(|| reject("extra preview group"))?;
            observation.video_bits += bits;
            start = group.end;
            if start == self.floors[shot].frames.end {
                shot += 1;
            }
        }
        if start != track.samples.len() as u64 || shot != self.floors.len() {
            return Err(reject("incomplete preview groups"));
        }
        Ok(observations)
    }

    pub(super) fn inspect(mut self, run: &Run<'_>, job: &Job<'_>, report: &Report, pictures: &Pictures) -> Result<Vec<Observation>, Status> {
        if !pictures.ready() || report.audio || self.limits.len() != self.floors.len() {
            return Err(reject("preview requires complete reference pictures, shot limits and video only"));
        }
        let encode_us = report.timing.encode_seconds.map(|s| (s * 1_000_000.0).ceil());
        if !encode_us.is_some_and(|us| us.is_finite() && us >= 0.0 && us <= self.budget.max_encode_us as f64) {
            return Err(reject("missing or over-budget preview encode time"));
        }
        let rate = ExportPlan::compile(job).map_err(Status::Failed)?.rate();
        let file = File::open(job.path).map_err(failed)?;
        let movie = open(&file).map_err(failed)?;
        let [track] = movie.tracks.as_slice() else { return Err(reject("expected one preview track")) };
        let [entry] = track.entries.as_slice() else { return Err(reject("expected one preview description")) };
        let CodecConfig::Avc(config) = &entry.codec else { return Err(reject("expected H.264 preview")) };
        let (w, h) = (report.width, report.height);
        let codes = crate::encode::output_codes(&job.project.settings, job.output.channels);
        let color = ColorInfo::Nclx { primaries: codes.primaries.into(), transfer: codes.transfer.into(), matrix: codes.matrix.into(), full_range: false };
        if track.kind != TrackKind::Video
            || track.samples.len() as u64 != report.frames
            || (track.width, track.height) != (w, h)
            || !entry.video.as_ref().is_some_and(|v| (u32::from(v.width), u32::from(v.height)) == (w, h) && v.color.as_ref() == Some(&color))
            || i64::from(track.timescale) != rate.num
            || movie.timescale != track.timescale
            || movie.duration != report.frames * rate.den as u64
            || track.tkhd_duration != movie.duration
        {
            return Err(reject("preview track does not match the output plan"));
        }

        let edits_ok = match track.edits.as_slice() {
            [] => track.edit_offset == 0,
            [edit] => edit.media_rate == 0x10000 && edit.media_time >= 0 && edit.segment_duration == movie.duration && track.edit_offset == -edit.media_time,
            _ => false,
        };
        if !edits_ok {
            return Err(reject("unexpected preview edit list"));
        }

        let mut observations = self.payloads(track, rate.den, run, job)?;
        if let Some(history) = &mut self.history {
            if self.previous.is_none() {
                history.peaks.try_reserve_exact(track.samples.len()).map_err(failed)?;
            } else if history.peaks.len() != track.samples.len() {
                return Err(reject("incomplete preview peak history"));
            }
        }
        let avcc = config.to_bytes();
        let mut prefix = Prefix::default();
        let mut recording = None;
        let (prior, retain) = if let Some(trial) = &mut self.trial {
            if self.previous.is_some() || self.history.is_some() {
                return Err(reject("mixed calibration and ranked audit"));
            }
            (trial.cache.inputs.take().filter(|_| trial.last.is_some()), trial.retain)
        } else if let Some(history) = &mut self.history {
            (history.inputs.take().filter(|_| self.previous.is_some()), history.retain)
        } else {
            (None, false)
        };
        if prior.is_some() || retain {
            // payloads checked the timestamp addition and every GOP before
            // this comparison. Same-size samples alone are insufficient.
            let calls = track.samples.iter().map(|sample| (sample.size, sample.pts + track.edit_offset));
            let prior = prior.and_then(|p| p.trim(&avcc, calls));
            if let Some(mut prior) = prior {
                prefix = prior.replace(|i| {
                    run.remaining(job)?;
                    movie.read_sample(&file, 0, i).map_err(failed)
                })?;
                run.remaining(job)?;
                if prefix.calls == track.samples.len() {
                    if self.trial.is_some() {
                        self.repeat_trial(&mut observations)?;
                        run.remaining(job)?;
                        if let Some(trial) = &mut self.trial {
                            trial.cache.hits += 1;
                        }
                        self.retain_inputs(Some(prior));
                        return Ok(observations);
                    }
                    // The preceding publication was decoded through flush.
                    // Identical calls cannot pass accept's strict gain test.
                    return Err(no_improvement());
                }
                // A changed independent trial measures every picture anew.
                if self.trial.is_some() {
                    prefix = Prefix::default();
                }
                recording = Some(prior);
            } else if retain {
                recording = Inputs::new(&avcc, track, pictures.spare);
            }
        }
        let mut decoder = Decoder::with_threads(1);
        decoder.set_memory_budget(256 << 20);
        decoder.set_max_picture_luma_samples(u64::from(w.div_ceil(16)) * u64::from(h.div_ceil(16)) * 256);
        decoder.configure_avcc(&avcc).map_err(failed)?;
        let mut displayed = 0_u64;
        let mut display_shot = 0_usize;
        let mut consume = |picture: Picture| -> Result<(), Status> {
            run.remaining(job)?;
            if picture.pts != displayed as i64 * rate.den
                || picture.draft
                || (picture.width, picture.height) != (w, h)
                || (picture.chroma_width, picture.chroma_height) != (w.div_ceil(2), h.div_ceil(2))
                || picture.color.full_range
                || (picture.color.primaries, picture.color.transfer, picture.color.matrix) != (codes.primaries, codes.transfer, codes.matrix)
                || picture.key != (displayed == 0 || self.groups.binary_search_by_key(&displayed, |cap| cap.end).is_ok())
            {
                return Err(reject("unexpected decoded preview order, format or keyframe"));
            }
            let shot = observations.get_mut(display_shot).ok_or_else(|| reject("extra decoded picture"))?;
            if self.reuse_shot(display_shot, displayed, &prefix, shot)? {
                if !complete(w, h, picture.y_stride, picture.y.len())
                    || !complete(picture.chroma_width, picture.chroma_height, picture.uv_stride, picture.u.len().min(picture.v.len()))
                {
                    return Err(reject("short decoded preview plane"));
                }
            } else {
                let source = pictures.reference(displayed).ok_or_else(|| reject("missing preview reference"))?;
                let peaks = shot.compare(source, &picture, self.limits[display_shot])?;
                self.record_peaks(displayed, peaks)?;
            }
            self.check_prefix(display_shot, shot)?;
            displayed += 1;
            if displayed == self.floors[display_shot].frames.end {
                display_shot += 1;
            }
            Ok(())
        };

        // Only the portion read during comparison is already buffered.
        // Appending the streamed tail must never advance this boundary.
        let buffered = recording.as_ref().map_or(0, Inputs::len);
        let mut offset = 0_usize;
        for (i, sample) in track.samples.iter().enumerate() {
            run.remaining(job)?;
            // The immutable sample table and edit offset were checked above.
            let pts = sample.pts + track.edit_offset;
            let owned;
            let bytes = if i < buffered {
                let inputs = recording.as_ref().ok_or_else(|| reject("missing buffered preview input"))?;
                let end = offset.checked_add(sample.size as usize).ok_or_else(|| reject("preview sample size overflow"))?;
                let bytes = inputs.bytes().get(offset..end).ok_or_else(|| reject("short buffered preview sample"))?;
                offset = end;
                bytes
            } else {
                owned = movie.read_sample(&file, 0, i).map_err(failed)?;
                if owned.len() != sample.size as usize {
                    return Err(reject("short preview access unit"));
                }
                if let Some(inputs) = &mut recording
                    && inputs.can_append(i, owned.len())
                {
                    inputs.record(pts, &owned)?;
                }
                owned.as_slice()
            };
            let decoded = decoder.decode(bytes, pts).map_err(failed)?;
            if let Some(inputs) = &mut recording
                && i < inputs.len()
            {
                inputs.emitted(i, decoded.len(), &prefix)?;
            }
            for picture in decoded {
                consume(picture)?;
            }
        }
        // Flush can return delayed pictures alongside a deferred error.
        // Preserve that failure even if a tail picture would also veto the
        // upgrade or a stop arrives while the decoder drains.
        let tail = decoder.flush();
        if let Some(error) = decoder.take_error() {
            return Err(failed(error));
        }
        for picture in tail {
            consume(picture)?;
        }
        run.remaining(job)?;
        if displayed != report.frames || display_shot != self.floors.len() {
            return Err(reject("incomplete preview decode"));
        }
        self.accept(&observations)?;
        self.retain_inputs(recording);
        Ok(observations)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jnd::Class;

    #[test]
    fn padding_is_ignored_but_one_bad_chroma_sample_vetoes_the_shot() {
        let mut sample = Observation::default();
        let reference = [128; 4];
        let mut chroma = [128, 128, 255, 128, 128];
        assert!(sample.plane(&reference, &chroma, 2, 3, 0).is_ok());
        assert!(complete(2, 2, 3, chroma.len()));
        assert!(!complete(2, 2, 3, chroma.len() - 1));
        assert!(!complete(2, 2, usize::MAX, chroma.len()));
        chroma[4] += 1;
        assert!(sample.plane(&reference, &chroma, 2, 3, 0).is_err());
        assert!(sample.plane(&reference, &chroma[..4], 2, 3, 1).is_err());
    }

    #[test]
    fn sparse_and_dense_audit_match_scalar_across_span_edges_and_padding() {
        for width in [255, 256, 257, 513, 1920] {
            let stride = width + 7;
            let source: Vec<_> = (0..width * 3).map(|i| (i * 29) as u8).collect();
            let mut decoded = vec![255; 2 * stride + width];
            for (row, original) in source.chunks_exact(width).enumerate() {
                decoded[row * stride..row * stride + width].copy_from_slice(original);
            }
            let last = decoded.len() - 1;
            decoded[last] ^= 1;
            let mut sparse = Observation::default();
            assert!(sparse.plane(&source, &decoded, width, stride, 0).is_err());
            sparse.plane(&source, &decoded, width, stride, 1).unwrap();
            assert_eq!((sparse.loss, sparse.peak_error), (1, 1));

            decoded.fill(0);
            let mut dense = sparse;
            dense.plane(&source, &decoded, width, stride, 255).unwrap();
            assert_eq!(dense.loss, sparse.loss + source.iter().map(|&v| u64::from(v).pow(2)).sum::<u64>());
            assert_eq!(dense.peak_error, *source.iter().max().unwrap());
            assert!(dense.plane(&source, &decoded[..last], width, stride, 255).is_err());
        }
    }

    #[test]
    fn independent_trials_only_inherit_complete_matching_group_measurements() {
        let floors = [0, 1].map(|i| Floor { frames: 2 * i..2 * i + 2, class: Class::Background, max_loss: 150, missing_loss: 200 });
        let groups = [2, 4].map(|end| GopCap { end, max_bits: 512 });
        let last = [Observation { loss: 1, peak_error: 1, video_bits: 64 }, Observation { loss: 50, peak_error: 7, video_bits: 96 }];
        let mut cache = TrialCache::default();
        let mut review = Review {
            floors: &floors,
            groups: &groups,
            budget: Budget { max_bits: 1024, max_encode_us: 1000 },
            limits: &[1, 8],
            previous: None,
            history: None,
            trial: Some(TrialAudit { cache: &mut cache, last: Some(&last), retain: false }),
        };
        let mut current = last.map(|old| Observation { video_bits: old.video_bits, ..Default::default() });
        review.repeat_trial(&mut current).unwrap();
        assert_eq!(current.map(|v| (v.loss, v.peak_error)), last.map(|v| (v.loss, v.peak_error)));
        current[1].loss += 1;
        assert!(review.accept(&current).is_ok());
        assert!(review.record_peaks(3, [0, 8, 0]).is_ok());
        current[1].video_bits += 8;
        assert!(review.repeat_trial(&mut current).is_err());
        assert!(review.repeat_trial(&mut current[..1]).is_err());
        current = last;
        review.limits = &[1, 6];
        assert!(review.repeat_trial(&mut current).is_err());
        let moved = [1, 4].map(|end| GopCap { end, max_bits: 512 });
        review.groups = &moved;
        review.limits = &[1, 8];
        assert!(review.repeat_trial(&mut current).is_err());
    }

    #[test]
    fn lower_shot_loss_and_peak_cannot_hide_a_new_flash_or_chroma_error() {
        let floors = [Floor { frames: 0..2, class: Class::Background, max_loss: 500, missing_loss: 1000 }];
        let budget = Budget { max_bits: 256, max_encode_us: 1000 };
        let mut previous = [Observation::default()];
        let old = previous[0].plane(&[128, 128], &[140, 140], 2, 2, 12).unwrap();
        let mut candidate = [Observation::default()];
        let new = candidate[0].plane(&[128], &[138], 1, 1, 12).unwrap();
        let mut history = History::default();
        let mut review = Review { floors: &floors, groups: &[], budget, limits: &[12], previous: None, history: Some(&mut history), trial: None };
        review.record_peaks(0, [old, 0, 0]).unwrap();
        review.record_peaks(1, [0; 3]).unwrap();
        review.previous = Some(&previous);
        // Both shot-wide tests pass. Moving the error in time or between
        // planes must still veto the upgrade, even on the last picture.
        assert!(review.accept(&candidate).is_ok());
        assert!(review.record_peaks(1, [new, 0, 0]).is_err());
        assert!(review.record_peaks(1, [0, 0, new]).is_err());
        assert!(review.record_peaks(0, [0, new, 0]).is_err());
        review.record_peaks(0, [new, 0, 0]).unwrap();
        review.record_peaks(1, [0; 3]).unwrap();
        // A third pass must beat the latest publication, even if it would
        // have matched the first.
        assert!(review.record_peaks(0, [old, 0, 0]).is_err());
    }

    #[test]
    fn shot_prefix_can_veto_a_regression_but_cannot_require_an_early_improvement() {
        let floors = [0, 1].map(|i| Floor { frames: 2 * i..2 * i + 2, class: Class::Background, max_loss: 25, missing_loss: 100 });
        let previous = [Observation { loss: 20, peak_error: 4, video_bits: 64 }; 2];
        let budget = Budget { max_bits: 256, max_encode_us: 1000 };
        let review = Review { floors: &floors, groups: &[], budget, limits: &[8, 8], previous: Some(&previous), history: None, trial: None };
        assert!(review.check_prefix(0, &previous[0]).is_ok());
        assert!(review.accept(&previous).is_err());
        let mut candidate = previous;
        candidate[1].loss -= 1;
        assert!(review.accept(&candidate).is_ok());
        candidate[0].loss += 1;
        assert!(review.check_prefix(0, &candidate[0]).is_err());
        let first = Review { previous: None, ..review };
        assert!(first.check_prefix(0, &candidate[0]).is_ok());
        candidate[0].loss = floors[0].max_loss + 1;
        assert!(first.check_prefix(0, &candidate[0]).is_err());
    }

    #[test]
    fn only_fully_returned_shots_inherit_loss_and_the_next_picture_still_has_a_chroma_veto() {
        let floors = [0, 1].map(|i| Floor { frames: 2 * i..2 * i + 2, class: Class::Background, max_loss: 150, missing_loss: 200 });
        let previous = [Observation { loss: 40, peak_error: 5, video_bits: 200 }; 2];
        let mut history = History { peaks: vec![[5, 0, 0]; 4], ..Default::default() };
        let budget = Budget { max_bits: 1000, max_encode_us: 1000 };
        let mut review = Review { floors: &floors, groups: &[], budget, limits: &[5, 5], previous: Some(&previous), history: Some(&mut history), trial: None };
        let prefix = Prefix { calls: 4, displayed: 3 };
        let mut observations = [Observation { video_bits: 180, ..Default::default() }; 2];
        assert!(review.reuse_shot(0, 0, &prefix, &mut observations[0]).unwrap());
        assert!(review.reuse_shot(0, 1, &prefix, &mut observations[0]).unwrap());
        assert_eq!(observations[0].loss, previous[0].loss);
        assert!(observations[0].video_bits < previous[0].video_bits);
        assert!(!review.reuse_shot(1, 2, &prefix, &mut observations[1]).unwrap());
        assert!(review.record_peaks(2, [0, 1, 0]).is_err());
        assert!(review.record_peaks(3, [0, 0, 1]).is_err());
    }

    #[test]
    fn better_average_cannot_buy_a_local_regression() {
        let floors = [0, 1].map(|start| Floor { frames: start..start + 1, class: Class::Background, max_loss: 90, missing_loss: 100 });
        let previous = [Observation { loss: 30, peak_error: 3, video_bits: 64 }; 2];
        let budget = Budget { max_bits: 256, max_encode_us: 1000 };
        let review = Review { floors: &floors, groups: &[], budget, limits: &[8, 8], previous: Some(&previous), history: None, trial: None };
        let mut candidate = previous;
        candidate[0].loss /= 2;
        assert!(review.accept(&candidate).is_ok());
        candidate[1].peak_error += 1;
        assert!(review.accept(&candidate).is_err());
        candidate[1] = previous[1];
        candidate[1].loss += 1;
        assert!(review.accept(&candidate).is_err());
    }
}
