//! Job-local payloads for complete, certified returning VP9 groups. The
//! planner indexes fresh pictures only. Translate those offsets to timeline
//! groups once, before a storage miss can turn a planned hit into fresh work.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use effectcraft_project::Comp;
use effectcraft_project::render_queue::ReplayMiss;
use effectcraft_render::memory::MemoryHolder;
use effectcraft_time::FrameRate;

use super::Tracks;
use crate::kept::Part;
use crate::pipeline::period::{self, Hit};
use crate::reuse::Reservation;
use crate::webm::{Frame, frame_ms};
use crate::{Cx, ExportError, JobRenderer, Result};

const LIMIT: usize = 16 << 20;

#[derive(Default)]
struct Group {
    source: Option<usize>,
    last_use: usize,
    packets: Vec<Option<Frame>>,
}

pub(in crate::webm) struct Cycles {
    groups: Vec<Group>,
    keyint: usize,
    alpha: bool,
    room: usize,
    end: u64,
    selected: Option<usize>,
    _reservation: Arc<dyn MemoryHolder>,
}

impl Cycles {
    pub(in crate::webm) fn new(job: &Cx<'_>, comp: &Comp, total: u64, tracks: &Tracks) -> Option<Self> {
        if !job.splice_replay
            || tracks.color.target_kbps.is_some()
            || tracks.screen
            || job.sink.is_some()
            || job.deferred()
            || job.options.kept.is_some()
            || job.options.staged_timeline
            || job.options.hardware.is_some()
            || !job.options.strict_footage
            || job.output.resize.enabled
            || job.output.crop.enabled
            || (tracks.color.width, tracks.color.height) != (comp.width, comp.height)
        {
            return None;
        }
        let interval = tracks.color.keyframe_interval;
        let budget = job.options.cache_budget;
        let bytes = budget.unwrap_or(LIMIT).min(LIMIT);
        let reservation = Reservation::admit(bytes, budget)?;
        let hits = period::plan(job, comp, total, interval, true, bytes)?;
        let room = bytes.checked_sub(hits.capacity().checked_mul(size_of::<Hit>())?)?;
        let keyint = interval as usize;
        let count = usize::try_from(total).ok()?.checked_div(keyint)?;
        let (groups, room) = schedule(&hits, keyint, count, room)?;
        job.plan_replay(hits.len() as u64 * u64::from(interval));
        Some(Self { groups, keyint, alpha: tracks.alpha.is_some(), room, end: 0, selected: None, _reservation: reservation })
    }

    // Limit both the speculative parallel scheduler and serial lookahead.
    // Even when capture failed, restart fresh on the same closed boundary.
    pub(in crate::webm) fn section(&mut self, job: &Cx<'_>, i: u64, part: &mut Part<'_>) -> Result<bool> {
        if job.options.stop.is_some_and(|stop| stop.load(Ordering::Relaxed)) {
            return Err(ExportError::Cancelled);
        }
        if i == self.end {
            let k = self.keyint as u64;
            let ordinal = (i / k) as usize;
            self.selected = self.groups.get(ordinal).and_then(|g| g.source).filter(|&source| {
                if !job.sound() || job.choice().is_none_or(|c| c.renderer != JobRenderer::Cpu) {
                    let _ = job.replay_miss.set(ReplayMiss::RenderState);
                    return false;
                }
                if self.groups[source].packets.len() != self.keyint {
                    let _ = job.replay_miss.set(ReplayMiss::GroupUnavailable);
                    return false;
                }
                true
            });
            self.end = if self.selected.is_some() {
                i + k
            } else {
                self.groups.iter().enumerate().skip(ordinal + 1).find(|(_, g)| g.source.is_some()).map_or(part.end, |(n, _)| n as u64 * k)
            };
            part.start = i;
            part.fresh = self.selected.is_none();
        }
        part.end = self.end;
        Ok(self.selected.is_some())
    }

    pub(in crate::webm) fn capture(&mut self, job: &Cx<'_>, start: u64, frames: &[Frame]) {
        for (index, frame) in (start as usize..).zip(frames) {
            let Some(group) = self.groups.get_mut(index / self.keyint) else { break };
            if group.last_use == 0 {
                continue;
            }
            if let Err(miss) = group.append(index % self.keyint, self.alpha, frame, &mut self.room) {
                let _ = job.replay_miss.set(miss);
                group.last_use = 0;
                group.release(&mut self.room);
            }
        }
    }

    pub(in crate::webm) fn replay(&mut self, rate: FrameRate, range: std::ops::Range<u64>) -> Result<Vec<Frame>> {
        let invalid = || ExportError::Encode("incomplete VP9 cycle".into());
        let source = self.selected.ok_or_else(invalid)?;
        let group = &mut self.groups[source];
        let final_use = group.last_use == range.start as usize / self.keyint;
        let finished = range.end == self.end;
        let mut frames = Vec::with_capacity((range.end - range.start) as usize);
        for i in range {
            let packet = group.packets.get_mut(i as usize % self.keyint).ok_or_else(invalid)?;
            // Transfer the final occurrence to the ordinary cluster window.
            // Keep slot indices stable until all its batches have been read.
            let mut frame = if final_use {
                let owned = packet.take().ok_or_else(invalid)?;
                self.room += payload(&owned);
                owned
            } else {
                packet.clone().ok_or_else(invalid)?
            };
            frame.ms = frame_ms(rate, i);
            frame.prev_ms = Some(frame_ms(rate, i - 1));
            frames.push(frame);
        }
        if final_use && finished {
            group.release(&mut self.room);
        }
        Ok(frames)
    }
}

fn payload(frame: &Frame) -> usize {
    frame.data.len().saturating_add(frame.alpha.as_ref().map_or(0, Vec::len))
}

impl Group {
    fn append(&mut self, offset: usize, alpha: bool, frame: &Frame, room: &mut usize) -> std::result::Result<(), ReplayMiss> {
        // The pinned profile-0 encoder emits a key or a shown error-resilient
        // inter refreshing LAST. Reject any other packet before replay.
        let valid = |data: &[u8]| if offset == 0 { data.starts_with(&[0x82, 0x49, 0x83, 0x42]) } else { data.starts_with(&[0x87, 0x01]) };
        if self.packets.len() != offset
            || frame.track != 1
            || frame.key != (offset == 0)
            || frame.alpha.is_some() != alpha
            || !valid(&frame.data)
            || !frame.alpha.as_deref().is_none_or(valid)
        {
            return Err(ReplayMiss::Capture);
        }
        *room = room.checked_sub(payload(frame)).ok_or(ReplayMiss::Storage)?;
        self.packets.push(Some(frame.clone()));
        Ok(())
    }

    fn release(&mut self, room: &mut usize) {
        for frame in self.packets.drain(..).flatten() {
            *room += payload(&frame);
        }
    }
}

fn schedule(hits: &[Hit], keyint: usize, count: usize, mut room: usize) -> Option<(Vec<Group>, usize)> {
    if keyint == 0 || count.checked_mul(size_of::<Group>() + size_of::<usize>())? > room {
        return None;
    }
    let mut groups = Vec::new();
    groups.try_reserve_exact(count).ok()?;
    groups.resize_with(count, Group::default);
    let mut fresh = Vec::new();
    fresh.try_reserve_exact(count).ok()?;
    room = room.checked_sub(groups.capacity() * size_of::<Group>() + fresh.capacity() * size_of::<usize>())?;
    let mut pending = hits.iter().peekable();
    for ordinal in 0..count {
        if pending.peek().is_some_and(|hit| hit.at == (ordinal * keyint) as u64) {
            let hit = pending.next()?;
            if !hit.source.is_multiple_of(keyint) || hit.captured != fresh.len() * keyint {
                return None;
            }
            let source: usize = *fresh.get(hit.source / keyint)?;
            groups[ordinal].source = Some(source);
            groups[source].last_use = ordinal;
        } else {
            fresh.push(ordinal);
        }
    }
    if pending.next().is_some() {
        return None;
    }
    for group in groups.iter_mut().filter(|g| g.last_use != 0) {
        if keyint.checked_mul(size_of::<Option<Frame>>())? > room {
            return None;
        }
        group.packets.try_reserve_exact(keyint).ok()?;
        room = room.checked_sub(group.packets.capacity() * size_of::<Option<Frame>>())?;
    }
    Some((groups, room))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refusal_of_an_early_group_cannot_shift_the_next_source() {
        // A A B A B. Even when the second A is rendered afresh, the
        // final B must still use timeline group 2, never group 1.
        let hits = [Hit { at: 3, source: 0, captured: 3 }, Hit { at: 9, source: 0, captured: 6 }, Hit { at: 12, source: 3, captured: 6 }];
        let (mut groups, _) = schedule(&hits, 3, 5, 1 << 16).unwrap();
        let mut key = Frame {
            ms: 0,
            track: 1,
            key: true,
            prev_ms: None,
            data: vec![0x82, 0x49, 0x83, 0x42, 1],
            alpha: None,
            discard_ns: 0,
        };
        let mut room = key.data.len() - 1;
        assert_eq!(groups[0].append(0, false, &key, &mut room), Err(ReplayMiss::Storage));
        assert!(groups[0].packets.is_empty());
        assert_eq!(groups[4].source, Some(2));
        assert_eq!(groups[2].last_use, 4);
        let mut room = 128;
        assert_eq!(groups[2].append(0, true, &key, &mut room), Err(ReplayMiss::Capture));
        key.alpha = Some(key.data.clone());
        groups[2].append(0, true, &key, &mut room).unwrap();
        key.key = false;
        key.data = vec![0x87, 0x01, 2];
        assert_eq!(groups[2].append(1, true, &key, &mut room), Err(ReplayMiss::Capture));
        key.alpha = Some(key.data.clone());
        assert_eq!(groups[2].append(2, true, &key, &mut room), Err(ReplayMiss::Capture));
        groups[2].release(&mut room);
        assert_eq!(room, 128);
        assert!(schedule(&[Hit { at: 3, source: 3, captured: 3 }], 3, 5, 1 << 16).is_none());
    }
}
