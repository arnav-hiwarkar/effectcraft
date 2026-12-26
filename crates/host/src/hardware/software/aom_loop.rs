//! Explicit realtime-10 loop recipe. A closed seed, then zero or more
//! byte-proven repeats, then at most one continuous fresh tail. Never join
//! a predicted picture from one process to a prefix from another.

use super::*;

const INPUT_BYTES: usize = 24 << 20;
const PACKET_BYTES: usize = 8 << 20;

type Result<T> = std::result::Result<T, ExportError>;
type Encoder<'a> = Box<dyn HardwareJob + 'a>;
type Restart<'a> = Box<dyn FnOnce(u32) -> Result<Encoder<'a>> + Send + 'a>;

pub(super) fn validate(request: Request) -> std::result::Result<(), String> {
    if !(2..=300).contains(&request.keyint) || request.frames / request.keyint < 2 {
        return Err("libaom loop needs at least two complete groups of 2 to 300 pictures".into());
    }
    Ok(())
}

pub(super) fn wrap<'a>(job: Job<'a>, request: Request, program: PathBuf, sha256: [u8; 32]) -> Encoder<'a> {
    let stop = job.stop;
    let config = job.config.clone();
    let description = job.description.clone();
    let restart: Restart<'a> = Box::new(move |frames| {
        let stream = Stream::start(Request { frames, ..request }, program, sha256).map_err(Failure::Io)?;
        Ok(Box::new(Job {
            stream,
            config,
            stop,
            description,
            den: i64::from(request.fps_den),
            samples: Samples::new(request.provider),
            groups: None,
            rejected: false,
        }))
    });
    Box::new(Replay::new(Box::new(job), request, stop, restart))
}

// Adjacent holds share one picture. No digest, scene hint or sampled
// comparison can authorize replay. Storage is private to this export.
struct Seed {
    pictures: Vec<Arc<I420>>,
    packets: Vec<HardwarePacket>,
    raw_left: usize,
    coded_left: usize,
}

impl Seed {
    fn new(r: Request) -> Self {
        let target = u64::from(r.target_kbps) * 125 * u64::from(r.keyint) * u64::from(r.fps_den) / u64::from(r.fps_num);
        Self { pictures: Vec::new(), packets: Vec::new(), raw_left: INPUT_BYTES, coded_left: target.min(PACKET_BYTES as u64) as usize }
    }

    fn remember(&mut self, y: &[u8], u: &[u8], v: &[u8]) -> bool {
        let picture = match self.pictures.last() {
            Some(last) if same(last, y, u, v) => Arc::clone(last),
            _ => {
                let Some(left) = self.raw_left.checked_sub(y.len() + u.len() + v.len()) else { return false };
                self.raw_left = left;
                Arc::new(I420 { pts: 0, y: y.to_vec(), u: u.to_vec(), v: v.to_vec() })
            }
        };
        self.pictures.push(picture);
        true
    }

    fn capture(&mut self, packets: &[HardwarePacket], den: u32) -> bool {
        for packet in packets {
            let at = self.packets.len() as i64 * i64::from(den);
            if (at == 0 && !packet.key) || packet.pts != at || packet.dts != at || packet.data.is_empty() {
                return false;
            }
            let Some(left) = self.coded_left.checked_sub(packet.data.len()) else { return false };
            self.coded_left = left;
            self.packets.push(packet.clone());
        }
        true
    }
}

fn same(frame: &I420, y: &[u8], u: &[u8], v: &[u8]) -> bool {
    frame.y == y && frame.u == u && frame.v == v
}

struct Replay<'a> {
    active: Encoder<'a>,
    restart: Option<Restart<'a>>,
    request: Request,
    stop: Option<&'a AtomicBool>,
    seed: Option<Seed>,
    submitted: u32,
    tail_at: Option<u32>,
    ready: Vec<HardwarePacket>,
    repeated: u32,
    ended: bool,
}

impl<'a> Replay<'a> {
    fn new(active: Encoder<'a>, request: Request, stop: Option<&'a AtomicBool>, restart: Restart<'a>) -> Self {
        Self {
            active,
            restart: Some(restart),
            request,
            stop,
            seed: Some(Seed::new(request)),
            submitted: 0,
            tail_at: None,
            ready: Vec::new(),
            repeated: 0,
            ended: false,
        }
    }

    fn check(&self) -> Result<()> {
        if self.ended {
            return Err(ExportError::Encode("libaom loop session already ended".into()));
        }
        if self.stop.is_some_and(|stop| stop.load(Ordering::Relaxed)) {
            return Err(ExportError::Cancelled);
        }
        Ok(())
    }

    fn record(&mut self, y: &[u8], u: &[u8], v: &[u8]) -> Result<()> {
        self.active.submit(y, u, v)?;
        let last = self.submitted + 1 == self.request.keyint;
        let fresh = if last { self.active.finish()? } else { self.active.take_packets()? };
        if let Some(seed) = &mut self.seed
            && (!seed.remember(y, u, v)
                || !seed.capture(&fresh, self.request.fps_den)
                || (last && seed.packets.len() != self.request.keyint as usize))
        {
            log::debug!(target: "effectcraft_host", "libaom seed outside input, packet or bitrate budget, encoding the rest fresh");
            self.seed = None;
        }
        self.ready.extend(fresh);
        Ok(())
    }

    // The caller has not seen any packets for this group. Re-submit its
    // matched prefix to the new process before handing it the changed frame.
    fn start_tail(&mut self, start: u32) -> Result<()> {
        let restart = self.restart.take().ok_or_else(|| ExportError::Encode("libaom tail already started".into()))?;
        self.active = restart(self.request.frames - start)?;
        self.tail_at = Some(start);
        let seed = self.seed.take();
        let mut bytes = 0;
        for i in 0..self.submitted - start {
            self.check()?;
            let frame = seed.as_ref().and_then(|s| s.pictures.get(i as usize)).ok_or_else(|| ExportError::Encode("missing libaom loop prefix".into()))?;
            self.active.submit(&frame.y, &frame.u, &frame.v)?;
            let packets = self.active.take_packets()?;
            for packet in &packets {
                bytes += packet.data.len();
                if bytes > PACKET_BYTES {
                    return Err(ExportError::Encode("libaom rebuilt prefix exceeds packet budget".into()));
                }
            }
            self.append(start, packets);
        }
        Ok(())
    }

    fn append(&mut self, start: u32, packets: Vec<HardwarePacket>) {
        let offset = i64::from(start) * i64::from(self.request.fps_den);
        self.ready.extend(packets.into_iter().map(|mut p| {
            p.pts += offset;
            p.dts += offset;
            p
        }));
    }

    fn next(&mut self, y: &[u8], u: &[u8], v: &[u8]) -> Result<()> {
        let period = self.request.keyint;
        if self.submitted < period {
            return self.record(y, u, v);
        }
        let index = self.submitted % period;
        let start = self.submitted - index;
        if let Some(seed) = &self.seed
            && self.request.frames - start >= period
            && seed.pictures.get(index as usize).is_some_and(|frame| same(frame, y, u, v))
        {
            if index + 1 == period {
                self.append(start, seed.packets.clone());
                self.repeated += period;
            }
            return Ok(());
        }
        if self.tail_at.is_none() {
            self.start_tail(start)?;
        }
        self.active.submit(y, u, v)?;
        let packets = self.active.take_packets()?;
        self.append(self.tail_at.unwrap_or(start), packets);
        Ok(())
    }
}

impl HardwareJob for Replay<'_> {
    fn description(&self) -> String {
        self.active.description()
    }

    fn on_hardware(&self) -> bool {
        false
    }

    fn codec_config(&self) -> &[u8] {
        self.active.codec_config()
    }

    fn submit(&mut self, y: &[u8], u: &[u8], v: &[u8]) -> Result<()> {
        self.check()?;
        let pixels = (self.request.width * self.request.height) as usize;
        if self.submitted >= self.request.frames || (y.len(), u.len(), v.len()) != (pixels, pixels / 4, pixels / 4) {
            return Err(ExportError::Encode("unexpected libaom loop input".into()));
        }
        if let Err(error) = self.next(y, u, v) {
            // A failed drain or prefix rebuild must not leave a partial
            // batch available through take_packets, even on caller retry.
            self.ended = true;
            self.ready.clear();
            return Err(error);
        }
        self.submitted += 1;
        Ok(())
    }

    fn take_packets(&mut self) -> Result<Vec<HardwarePacket>> {
        self.check()?;
        Ok(std::mem::take(&mut self.ready))
    }

    fn finish(&mut self) -> Result<Vec<HardwarePacket>> {
        self.check()?;
        self.ended = true;
        if self.submitted != self.request.frames {
            return Err(ExportError::Encode("libaom loop ended before the requested frame count".into()));
        }
        if let Some(start) = self.tail_at {
            let packets = self.active.finish()?;
            self.append(start, packets);
        }
        log::info!(target: "effectcraft_host", "libaom loop replayed {} of {} pictures", self.repeated, self.submitted);
        Ok(std::mem::take(&mut self.ready))
    }

    fn reject(&mut self, why: &str) {
        self.ended = true;
        self.active.reject(why);
    }
}

#[cfg(test)]
mod tests;
