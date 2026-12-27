//! Explicit static delivery. The pinned AV1 process sees one closed group.
//! Its first two slots are identical and never overwritten. After a clean
//! drain, the host still requires a proven input at every output time.

use std::os::unix::fs::FileExt;

use effectcraft_export::{credits, resources};

use super::*;

const MAX_GROUP: u64 = 8 << 20;
type Result<T> = std::result::Result<T, ExportError>;

fn target_bytes(r: Request, frames: u32) -> u64 {
    u64::from(r.target_kbps) * 125 * u64::from(frames) * u64::from(r.fps_den) / u64::from(r.fps_num)
}

fn movie_fits(r: Request, seed: &[HardwarePacket]) -> bool {
    let whole = u64::from(r.frames / r.keyint);
    let tail = (r.frames % r.keyint) as usize;
    let bytes: u64 = seed.iter().enumerate().map(|(i, p)| p.data.len() as u64 * (whole + u64::from(i < tail))).sum();
    bytes <= target_bytes(r, r.frames)
}

pub(super) struct Plan {
    request: Request,
    remaining: usize,
    _grant: Option<resources::Grant>,
}

impl Plan {
    pub(super) fn reserve(r: Request) -> std::result::Result<Self, HardwareRefusal> {
        // Software::request has already bounded rate, group length and frame count.
        let target = target_bytes(r, r.keyint);
        let remaining = target.min(MAX_GROUP) as usize;
        let grant = if resources::enabled() || credits::enabled() {
            // The host separately reserves the two raw slots. Allow for the
            // stored group and one outgoing batch, including a delayed drain.
            let bytes = 2 * (remaining + r.keyint as usize * size_of::<HardwarePacket>());
            Some(resources::try_acquire(0, bytes, 0).ok_or_else(|| HardwareRefusal::Declined("insufficient memory for shared AV1 static group".into()))?)
        } else {
            None
        };
        Ok(Self { request: r, remaining, _grant: grant })
    }

    pub(super) fn start<'a>(self, mut job: Job<'a>) -> Hold<'a> {
        if !job.ffmpeg {
            job.seed_room = Some(self.remaining);
        }
        Hold { plan: self, job, submitted: 0, seed: Vec::new(), ready: Vec::new(), ended: false }
    }
}

pub(super) struct Hold<'a> {
    plan: Plan,
    job: Job<'a>,
    submitted: u32,
    seed: Vec<HardwarePacket>,
    ready: Vec<HardwarePacket>,
    ended: bool,
}

fn invalid(reason: &str) -> ExportError {
    ExportError::Encode(format!("Shared AV1 static group: {reason}"))
}

impl Hold<'_> {
    fn active(&mut self) -> Result<()> {
        if self.ended {
            return Err(invalid("session ended"));
        }
        if self.job.peer.stop.is_some_and(|s| s.load(Ordering::Relaxed)) {
            // Cancellation can arrive between a successful submission and
            // collecting its packets, even after the seed helper has exited.
            if !self.job.ffmpeg {
                self.reject("cancelled SVT static delivery");
            }
            return Err(ExportError::Cancelled);
        }
        Ok(())
    }

    // Ordinary uploads may be a fresh allocation. Compare every byte with
    // slot zero, including chroma, without retaining another raw picture.
    fn compare(&mut self, planes: [&[u8]; 3]) -> Result<()> {
        let r = self.plan.request;
        let n = (r.width * r.height) as usize;
        if planes.map(<[u8]>::len) != [n, n / 4, n / 4] {
            return Err(invalid("incorrect plane lengths"));
        }
        let mut scratch = [0u8; 16384];
        let mut offset = 0;
        for plane in planes {
            for bytes in plane.chunks(scratch.len()) {
                self.active()?;
                let stored = &mut scratch[..bytes.len()];
                self.job.ring.file.read_exact_at(stored, offset).map_err(|e| invalid(&e.to_string()))?;
                if stored != bytes {
                    return Err(invalid("input changed after static preflight"));
                }
                offset += bytes.len() as u64;
            }
        }
        Ok(())
    }

    fn capture(&mut self, packets: Vec<HardwarePacket>) -> Result<()> {
        for packet in &packets {
            let index = self.seed.len();
            let time = index as i64 * self.job.den;
            if index > self.submitted as usize || packet.key != (index == 0) || packet.pts != time || packet.dts != time {
                return Err(invalid("unexpected seed timestamp or sync point"));
            }
            self.plan.remaining = self.plan.remaining.checked_sub(packet.data.len()).ok_or_else(|| invalid("group exceeds payload budget"))?;
            self.seed.push(packet.clone());
        }
        // The next receive batch is limited to the newly debited balance.
        if !self.job.ffmpeg {
            self.job.seed_room = Some(self.plan.remaining);
        }
        // Keep the original batch allocation. Only a same-submit drain
        // following an earlier nonempty batch needs to append packets.
        if self.ready.is_empty() {
            self.ready = packets;
        } else {
            self.ready.extend(packets);
        }
        Ok(())
    }

    fn replay(&mut self, i: u32) -> Result<()> {
        let r = self.plan.request;
        let position = i % r.keyint;
        let count = if self.job.ffmpeg { 1 } else { position % ring::WINDOW + 1 };
        // Each earlier submission in this batch has already passed the
        // picture proof. Delay allocation until a window, group or movie
        // boundary. A batch never contains a key after its first sample.
        let last = i + 1 == r.frames;
        if !self.job.ffmpeg && !last && count < ring::WINDOW && position + 1 < r.keyint {
            return Ok(());
        }
        let first = i + 1 - count;
        if last && count == r.keyint {
            // The complete final group fits one batch. No packet or vector
            // in the seed has a later use, so transfer it as a unit.
            self.ready = std::mem::take(&mut self.seed);
            for (offset, packet) in self.ready.iter_mut().enumerate() {
                packet.pts = (i64::from(first) + offset as i64) * self.job.den;
                packet.dts = packet.pts;
            }
            return Ok(());
        }
        self.ready.reserve_exact(count as usize);
        for ordinal in first..=i {
            let seed = self.seed.get_mut((ordinal % r.keyint) as usize).ok_or_else(|| invalid("missing seed packet"))?;
            // A short final prefix can still need the key after the last
            // full group, while other payloads are already on their last use.
            let data = if !self.job.ffmpeg && r.frames - ordinal <= r.keyint {
                std::mem::take(&mut seed.data)
            } else {
                seed.data.clone()
            };
            let pts = i64::from(ordinal) * self.job.den;
            self.ready.push(HardwarePacket { data, pts, dts: pts, key: seed.key });
        }
        Ok(())
    }

    fn next(&mut self, input: Input<'_>) -> Result<()> {
        self.active()?;
        let r = self.plan.request;
        let i = self.submitted;
        if i >= r.frames || !self.ready.is_empty() {
            return Err(invalid("extra picture or uncollected packets"));
        }
        match input {
            Input::Upload(planes) => {
                if i != 0 {
                    self.compare(planes)?;
                }
                if i < 2 {
                    self.job.submit(planes[0], planes[1], planes[2])?;
                }
            }
            // Once the helper exits the physical slots remain immutable.
            // Keep checking the logical generation on every later rotation.
            Input::Retained(source) if i.checked_sub(2).map(u64::from) == Some(source) => {}
            Input::Retained(_) => return Err(invalid("stale planar generation")),
        }
        if i < r.keyint {
            if i == 2 && !self.job.ffmpeg {
                // Both uploads are proven identical. The SVT1 child can
                // queue reads without waiting for writable slot credit.
                self.job.ring.freeze_pair().map_err(|e| invalid(&e.to_string()))?;
            }
            if i >= 2 {
                self.job.repeat_planar(u64::from(i - 2))?;
            }
            let fresh = self.job.take_packets()?;
            self.capture(fresh)?;
            if i + 1 == r.keyint {
                // Require the final release, every packet, EOS, EOF and exit.
                let rest = self.job.finish()?;
                self.capture(rest)?;
                if self.seed.len() != r.keyint as usize {
                    return Err(invalid("incomplete seed"));
                }
                // The last partial group starts with a key. Even if the
                // seed fits, repeating that prefix can exceed the movie's
                // overall target. Check before replaying a single sample.
                if !movie_fits(r, &self.seed) {
                    return Err(invalid("replayed movie exceeds payload budget"));
                }
            }
        } else {
            self.replay(i)?;
        }
        self.submitted += 1;
        Ok(())
    }

    fn accept(&mut self, input: Input<'_>) -> Result<()> {
        if let Err(e) = self.next(input) {
            if !self.ended {
                self.reject("invalid static submission");
            }
            return Err(e);
        }
        Ok(())
    }
}

enum Input<'a> {
    Upload([&'a [u8]; 3]),
    Retained(u64),
}

impl HardwareJob for Hold<'_> {
    fn description(&self) -> String {
        format!("{}, static delivery, repeated closed groups, rate history resets, quality may change", self.job.description)
    }

    fn on_hardware(&self) -> bool {
        false
    }

    fn no_input_dispatched(&self) -> bool {
        // FAV1 only imports a slot after the first command. Delegate even
        // on a partial write so an uncertain dispatch can never be retried.
        self.submitted == 0 && self.job.no_input_dispatched()
    }

    fn codec_config(&self) -> &[u8] {
        self.job.codec_config()
    }

    fn reorder(&self) -> u32 {
        0
    }

    fn replayed_groups(&self) -> Option<u32> {
        Some((self.submitted / self.plan.request.keyint).saturating_sub(1))
    }

    fn av1_card_period(&self) -> Option<u32> {
        Some(self.plan.request.keyint)
    }

    fn retains_planar_pair(&self) -> bool {
        true
    }

    fn repeat_planar(&mut self, source: u64) -> Result<bool> {
        self.accept(Input::Retained(source))?;
        Ok(true)
    }

    // Three empty spans mean the exporter already compared every byte with
    // the exact i−2 occupant. Avoid reading the same picture again from tmpfs.
    // Declining a nonempty patch asks for full input, never a partial write.
    fn patch_planar(&mut self, source: u64, changes: [(usize, &[u8]); 3]) -> Result<bool> {
        self.active()?;
        if changes.iter().any(|(_, bytes)| !bytes.is_empty()) {
            return Ok(false);
        }
        self.repeat_planar(source)
    }

    fn submit(&mut self, y: &[u8], u: &[u8], v: &[u8]) -> Result<()> {
        self.accept(Input::Upload([y, u, v]))
    }

    fn take_packets(&mut self) -> Result<Vec<HardwarePacket>> {
        self.active()?;
        Ok(std::mem::take(&mut self.ready))
    }

    fn finish(&mut self) -> Result<Vec<HardwarePacket>> {
        self.active()?;
        self.ended = true;
        if self.submitted != self.plan.request.frames || !self.job.ended {
            self.job.reject("incomplete static movie");
            return Err(invalid("incomplete static movie"));
        }
        Ok(std::mem::take(&mut self.ready))
    }

    fn reject(&mut self, why: &str) {
        self.ended = true;
        self.ready.clear();
        self.job.reject(why);
    }
}

#[cfg(test)]
mod tests;
