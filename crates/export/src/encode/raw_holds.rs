//! Fold only contiguous raw samples already shared by Repeats. A new
//! allocation ends the exposure even if it happens to contain equal bytes.

use effectcraft_render::memory::MemoryHolder;

use super::{Arc, Cx, FieldRender, FrameRate, OutputFormat, Packet, PacketRun, Result, Video, WriteSample, independent_sample, vfr};
use crate::reuse::Reservation;

#[derive(Default)]
pub(super) struct Holds {
    tick: u32,
    limit: u8,
    budget: Option<usize>,
    pending: Option<(Arc<Packet>, u8)>,
    reservation: Option<Arc<dyn MemoryHolder>>,
    pub(super) saved: u64,
}

impl Holds {
    pub(super) fn new(job: &Cx<'_>, rate: FrameRate) -> Self {
        if job.raw_mov_vfr.is_none()
            || job.output.format != OutputFormat::Uncompressed
            || job.settings.field_render != FieldRender::Off
            || !job.options.strict_footage
            || job.sink.is_some()
            || job.frame_times.is_some()
        {
            return Self::default();
        }
        // movie_clock has checked both positive components fit u32.
        let tick = rate.den as u32;
        let limit = (2 * rate.num / rate.den).min(120).min(i64::from(u32::MAX / tick)) as u8;
        Self { tick, limit, budget: job.options.cache_budget, ..Self::default() }
    }

    // One packet may outlive the window that owns it. Reserve its actual
    // capacity on first use. A refused reservation leaves subsequent runs CFR.
    fn admit(&mut self, packet: &Packet) -> bool {
        let bytes = packet.data.capacity();
        if self.reservation.is_none() {
            self.reservation = Reservation::admit(bytes, self.budget);
            if self.reservation.is_none() {
                self.limit = 0;
            }
        }
        self.reservation.as_ref().is_some_and(|r| bytes <= r.bytes())
    }

    pub(super) fn write(&mut self, run: &PacketRun, taken: u64, mut emit: impl FnMut(Video<'_>) -> Result<()>) -> Result<()> {
        if self.limit >= 4
            && let PacketRun::Held(packet, count) = run
            && independent_sample(run.packets())
            && !packet.data.is_empty()
            && self.admit(packet)
        {
            if self.pending.as_ref().is_some_and(|(prior, _)| !Arc::ptr_eq(prior, packet)) {
                self.flush(&mut emit)?;
            }
            let mut left = *count;
            while left > 0 {
                // Commit the known one-tick leading edge immediately. In
                // particular, PCM need not precede the very first picture.
                if self.pending.is_none() {
                    emit(Video::Encoded(run.packets(), taken))?;
                }
                let (_, length) = self.pending.get_or_insert_with(|| (Arc::clone(packet), 0));
                let add = left.min(usize::from(self.limit - *length));
                *length += add as u8;
                left -= add;
                if *length == self.limit {
                    self.flush(&mut emit)?;
                }
            }
            return Ok(());
        }
        self.flush(&mut emit)?;
        run.samples().try_for_each(|ps| emit(Video::Encoded(ps, taken)))
    }

    pub(super) fn flush(&mut self, mut emit: impl FnMut(Video<'_>) -> Result<()>) -> Result<()> {
        if let Some((packet, length)) = self.pending.take() {
            // One-tick edges keep the native cadence as the median duration
            // on reimport. The group bound also protects the stts delta.
            // The first span was emitted when this group opened.
            for frames in vfr::spans(u32::from(length)).into_iter().skip(1).filter(|&n| n > 0) {
                let duration = frames * self.tick;
                emit(Video::Ready(WriteSample { data: &packet.data, duration, composition_offset: 0, is_sync: true }))?;
                self.saved += u64::from(frames - 1);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
