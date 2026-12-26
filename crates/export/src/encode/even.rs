//! Groups of pictures that each get the same share of a movie's bitrate.
//!
//! One continuous controller lets every group inherit what the ones before it
//! spent, so an edit changes the packets of all that follow. Here each aligned
//! group has an encoder of its own at the movie's nominal bitrate. Its packets
//! depend only on its pictures and the settings: they can be made beside those of
//! other groups, or taken from an earlier export, and stay what a new export writes.
//! A quiet group cannot lend what it saves to a busy one. That is the cost.

use effectcraft_project::BitDepth;
use effectcraft_project::render_queue::{OutputFormat, OutputModule, RateControlMode};

use super::{Input, Packet, Pixels, SampleEntry, VideoEncoder, priors};
use crate::Result;

/// Whether the format's encoder can find its quantiser anew in each group. HEVC's starts
/// from a guess by bitrate alone, which cost quality at every restart, so it is left out.
pub(super) fn takes(om: &OutputModule, keyint: u32) -> bool {
    match om.format {
        // (two IDR pictures in a row need different ids, which separate encoders cannot agree on)
        OutputFormat::H264 => keyint >= 2,
        OutputFormat::Av1 => keyint >= 1 && om.codec.rate_control == RateControlMode::Bitrate,
        _ => false,
    }
}

pub(super) type Make<'a> = Box<dyn Fn() -> Result<Box<dyn VideoEncoder + 'a>> + Send + 'a>;

pub(super) struct EvenGroups<'a> {
    make: Make<'a>,
    now: Box<dyn VideoEncoder + 'a>,
    interval: u64,
    /// The end of the run in the movie. The group it cuts short is whole there.
    end: u64,
    /// `now` has given up all its pictures. It still describes the track.
    spent: bool,
}

impl<'a> EvenGroups<'a> {
    pub(super) fn new(make: Make<'a>, interval: u32, end: u64) -> Result<Self> {
        Ok(Self { now: make()?, make, interval: u64::from(interval).max(1), end, spent: false })
    }

    /// Drain at the last picture of a group, not at the first of the next: a run that stops
    /// here for a kept group then writes its samples in the same order as one that goes on.
    fn picture(&mut self, index: u64, encode: impl FnOnce(&mut dyn VideoEncoder) -> Result<Vec<Packet>>) -> Result<Vec<Packet>> {
        if self.spent {
            self.now = (self.make)()?;
            self.spent = false;
        }
        let mut packets = encode(self.now.as_mut())?;
        let next = index + 1;
        if next.is_multiple_of(self.interval) || next == self.end {
            packets.extend(self.now.flush()?);
            self.spent = true;
        }
        Ok(packets)
    }
}

impl VideoEncoder for EvenGroups<'_> {
    fn shorten_unstarted(&mut self, end: u64) -> bool {
        // The encoder created to describe the track knows only its own
        // interval. Keep its worker pool when the first replay cuts the run.
        if self.spent || end == 0 || end > self.end || !end.is_multiple_of(self.interval) {
            return false;
        }
        self.end = end;
        true
    }

    fn sample_entry(&self) -> SampleEntry {
        self.now.sample_entry()
    }
    fn input(&self, depth: BitDepth) -> Input {
        self.now.input(depth)
    }
    fn encode(&mut self, pixels: &Pixels, index: u64) -> Result<Vec<Packet>> {
        self.picture(index, |encoder| encoder.encode(pixels, index))
    }
    fn encode_with_priors(&mut self, pixels: &Pixels, index: u64, hints: Option<&priors::Priors>) -> Result<Vec<Packet>> {
        self.picture(index, |encoder| encoder.encode_with_priors(pixels, index, hints))
    }
    fn flush(&mut self) -> Result<Vec<Packet>> {
        if self.spent {
            return Ok(Vec::new());
        }
        self.spent = true;
        self.now.flush()
    }
    fn media_start(&self) -> Option<i64> {
        self.now.media_start()
    }
}
