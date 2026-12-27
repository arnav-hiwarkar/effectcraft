//! Kvazaar trial admission and continuous input. The child still reads
//! every plane for every submitted picture, including exact repeats.

use super::{BGroups, ExportError, HardwareRequest, HevcOrder, Limits, Packet, Provider, Request, Samples, Stream, Trial};

pub(super) fn uses_planar_pipe(provider: Provider) -> bool {
    matches!(
        provider,
        Provider::KvazaarHevcFast
            | Provider::KvazaarHevcScreen
            | Provider::KvazaarHevcIntra
            | Provider::KvazaarHevcFixed(_)
            | Provider::KvazaarHevcB8
            | Provider::KvazaarHevcWpp
            | Provider::KvazaarHevcTiles
    )
}

/// The disposable trial has its own pipe. A returned allocation has
/// only ever contained this bar on grey, never a live picture. Clear
/// the whole sweep so we need no assumption about which tick returned.
pub(super) fn trial_luma(y: &mut Vec<u8>, width: usize, pixels: usize, index: u32) {
    let recycled = y.len() == pixels;
    if !recycled {
        y.clear();
        y.resize(pixels, 96);
    }
    let edge = (index as usize * 4) % 48;
    for row in y.chunks_exact_mut(width) {
        if recycled {
            // Last possible start is 44. Validated width is at least 64.
            row[..52].fill(96);
        }
        row[edge..][..8].fill(200);
    }
}

/// These trials need the actual converted samples for admission. Keep
/// only the first fixed-QP IDR or the running B-picture order proof.
pub(super) struct Probe {
    request: Request,
    movie: HardwareRequest,
    samples: Samples,
    config: Vec<u8>,
    next: u32,
    order: Option<HevcOrder>,
    extra: Option<u32>,
    first_idr: Option<Vec<u8>>,
}

impl Probe {
    pub(super) fn new(request: Request, movie: &HardwareRequest) -> Option<Self> {
        if request.provider != Provider::KvazaarHevcB8 && request.provider.fixed_qp().is_none() {
            return None;
        }
        Some(Self {
            request,
            movie: *movie,
            samples: Samples::new(request.provider),
            config: Vec::new(),
            next: 0,
            order: None,
            extra: None,
            first_idr: None,
        })
    }

    pub(super) fn push(&mut self, packet: Packet) -> Result<(), String> {
        if packet.index != self.next || self.next >= self.request.frames {
            return Err("unexpected Kvazaar trial packet ordinal".into());
        }
        let (data, key) = self.samples.convert_hevc(&packet.bytes)?;
        drop(packet);
        if self.next == 0 {
            if !key {
                return Err("missing initial Kvazaar trial IDR".into());
            }
            let [vps, sps, pps] = &self.samples.sets;
            self.config = self.movie.hevc_configuration(vps, sps, pps)?;
            if self.request.provider == Provider::KvazaarHevcB8 {
                let trial = HardwareRequest { frames: u64::from(self.request.frames), keyint: self.request.keyint, ..self.movie };
                self.order = Some(HevcOrder::new(&trial, &self.config)?);
            }
        }
        if let Some(order) = &mut self.order {
            if key && self.next != 0 {
                observe_reset(&mut self.extra, self.request.period(), self.next)?;
            }
            order.packet(data)?;
        } else {
            self.movie.validate_intra_qp(&self.config, &data)?;
            self.first_idr.get_or_insert(data);
        }
        self.next += 1;
        Ok(())
    }

    /// Only called after the worker confirms all writes, EOF and clean exit.
    pub(super) fn finish(self) -> Result<Trial, String> {
        if self.next == 0 || self.next != self.request.frames {
            return Err("incomplete Kvazaar trial".into());
        }
        let groups = if let Some(order) = self.order {
            order.complete()?;
            let Some(extra) = self.extra.filter(|_| order.saw_reordered_b()) else {
                return Err("the trial did not show reordered B pictures and a closed IDR boundary".into());
            };
            let interval = Request { keyint: self.movie.keyint, ..self.request }.period() + extra;
            // A short movie can end before the first reset. Its presentation
            // range must still be checked against its own length from zero.
            let movie = HardwareRequest { keyint: interval, ..self.movie };
            Some(BGroups { order: HevcOrder::new(&movie, &self.config)?, interval })
        } else {
            None
        };
        Ok(Trial {
            config: self.config,
            coded_width: self.movie.width,
            frames: self.next as usize,
            samples: self.samples,
            groups,
            probe: self.first_idr,
            offline: None,
        })
    }
}

// The eleven-picture B8 trial must have exactly one reset after index
// zero. Kvazaar can count the initial IDR separately from the period.
fn observe_reset(extra: &mut Option<u32>, period: u32, index: u32) -> Result<(), String> {
    let offset = index.checked_sub(period).filter(|&n| n <= 1 && extra.is_none()).ok_or("unexpected Kvazaar trial IDR cadence")?;
    *extra = Some(offset);
    Ok(())
}

pub(super) fn submit(stream: &mut Stream, limits: Limits<'_>, planes: [&[u8]; 3]) -> Result<(), ExportError> {
    limits.check()?;
    let pixels = stream.pixels;
    if planes.map(<[u8]>::len) != [pixels, pixels / 4, pixels / 4] {
        return Err(ExportError::Encode("incorrect Kvazaar I420 plane lengths".into()));
    }
    // The writer's credit returns the only trustworthy baseline. It can
    // be older than the previous tick, or empty after a shared upload.
    Ok(stream.submit(limits, |slot| {
        for (src, dst) in planes.into_iter().zip([&mut slot.y, &mut slot.u, &mut slot.v]) {
            refresh(src, dst);
        }
    })?)
}

// Keep comparisons bounded on moving imagery. Two consecutive changed
// blocks switch just this plane to a bulk copy. Return bytes overwritten.
const BLOCK: usize = 4096;

fn refresh(src: &[u8], dst: &mut Vec<u8>) -> usize {
    if src.len() != dst.len() {
        src.clone_into(dst);
        return src.len();
    }
    let mut written = 0;
    let mut dirty = false;
    for (index, chunk) in src.chunks(BLOCK).enumerate() {
        let start = index * BLOCK;
        let end = start + chunk.len();
        if chunk == &dst[start..end] {
            dirty = false;
        } else if dirty {
            dst[start..].copy_from_slice(&src[start..]);
            return written + src.len() - start;
        } else {
            dst[start..end].copy_from_slice(chunk);
            written += chunk.len();
            dirty = true;
        }
    }
    written
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hardware::software::{HardwareJob, I420, InputPicture, Job, Session, Upload, channel, holds, sync_channel};
    use std::io;
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    #[test]
    fn b8_trial_does_not_accept_an_extra_reset_before_or_after_the_expected_one() {
        for index in [8, 9] {
            let mut extra = None;
            observe_reset(&mut extra, 8, index).unwrap();
            assert_eq!(extra.map(|offset| 8 + offset), Some(index));
            assert!(observe_reset(&mut extra, 8, index + 1).is_err());
        }
        // Checking only the last key would miss the early IDR at four.
        for index in [4, 7, 10] {
            assert!(observe_reset(&mut None, 8, index).is_err());
        }
    }

    #[test]
    fn delayed_packets_require_input_close_and_the_worker_exit_after_the_last_packet() {
        for fail in [false, true] {
            let (frames, next) = sync_channel(2);
            let (_recycle, idle) = sync_channel(2);
            let (done, packets) = channel();
            let worker = std::thread::spawn(move || {
                assert!(matches!(next.recv_timeout(std::time::Duration::from_secs(5)), Err(std::sync::mpsc::RecvTimeoutError::Disconnected)));
                for index in 0..2 {
                    use effectcraft_software::Picture;
                    let picture = if index == 0 { Picture::HevcIdr } else { Picture::HevcTrail };
                    done.send(Packet { index, grid_pts: u64::from(index), picture, bytes: vec![1] }).unwrap();
                }
                if fail { Err(io::ErrorKind::BrokenPipe.into()) } else { Ok(None) }
            });
            let mut stream = Stream {
                pixels: 4096,
                queued: true,
                frames: Some(frames),
                idle,
                packets,
                worker: Some(worker),
                pressure: None,
                cancel: Arc::new(AtomicBool::new(false)),
            };
            let limits = Limits { stop: None, by: None };
            for index in 0..2 {
                assert_eq!(stream.drain_next(limits).unwrap().unwrap().index, index);
            }
            let end = stream.drain_next(limits);
            if fail {
                assert!(end.is_err());
            } else {
                assert!(end.unwrap().is_none());
            }
        }
    }

    #[test]
    fn fixed_trial_retains_the_first_idr_but_checks_the_last_one_too() {
        use craft_video::hevc::{Encoder, EncoderConfig, Frame, RateControl};
        use effectcraft_export::HardwareCodec;

        let movie = HardwareRequest {
            codec: HardwareCodec::Hevc,
            bit_depth: 8,
            quality: Some(70),
            frames: 2,
            width: 64,
            height: 64,
            rate: [30, 1],
            bitrate_kbps: 1000,
            keyint: 1,
            primaries: 1,
            transfer: 1,
            matrix: 1,
        };
        let qp = movie.hevc_cqp().unwrap();
        let request = Request {
            provider: Provider::KvazaarHevcFixed(qp),
            width: movie.width,
            height: movie.height,
            frames: 2,
            fps_num: 30,
            fps_den: 1,
            target_kbps: 0,
            keyint: 1,
            threads: 1,
        };
        let encode = |index, qp| {
            let mut config = EncoderConfig::new(64, 64, 30, 1);
            config.rate = RateControl::ConstantQp(qp);
            (config.colour_primaries, config.transfer_characteristics, config.matrix_coeffs) = (1, 1, 1);
            let mut enc = Encoder::new(config).unwrap();
            let config = craft_media::isobmff::HevcConfig::parse(&enc.hvcc()).unwrap();
            let mut bytes = vec![0, 0, 0, 1, 0x46, 1, 0x50];
            for set in [config.vps(), config.sps(), config.pps()].concat() {
                bytes.extend_from_slice(&[0, 0, 0, 1]);
                bytes.extend_from_slice(set);
            }
            let y = [if index == 0 { 64 } else { 160 }; 4096];
            let sample = enc.encode(&Frame { y: &y, u: &[128; 1024], v: &[128; 1024], y_stride: 64, uv_stride: 32 }).unwrap();
            let mut rest = sample.data.as_slice();
            while let Some((len, tail)) = rest.split_first_chunk::<4>() {
                let (nal, tail) = tail.split_at(u32::from_be_bytes(*len) as usize);
                bytes.extend_from_slice(&[0, 0, 1]);
                bytes.extend_from_slice(nal);
                rest = tail;
            }
            (Packet { index, grid_pts: u64::from(index), picture: effectcraft_software::Picture::HevcIdr, bytes }, sample.data)
        };
        let mut good = Probe::new(request, &movie).unwrap();
        let (first, expected) = encode(0, qp);
        good.push(first).unwrap();
        good.push(encode(1, qp).0).unwrap();
        assert_eq!(good.finish().unwrap().probe, Some(expected));
        let mut bad = Probe::new(request, &movie).unwrap();
        bad.push(encode(0, qp).0).unwrap();
        assert!(bad.push(encode(1, qp + 1).0).is_err());
        assert!(bad.finish().is_err());
    }

    #[test]
    fn returned_trial_planes_match_fresh_bars_across_overlap_and_wrap() {
        for width in [64, 130, 3840] {
            let pixels = width * 64;
            let mut slots = [Vec::new(), Vec::new()];
            for (index, slot) in [(0, 0), (1, 1), (2, 0), (3, 0), (10, 1), (11, 0), (12, 0), (13, 1)] {
                trial_luma(&mut slots[slot], width, pixels, index);
                let mut expected = vec![96; pixels];
                for row in expected.chunks_exact_mut(width) {
                    row[(index as usize * 4) % 48..][..8].fill(200);
                }
                assert_eq!(slots[slot], expected);
            }
        }
    }

    #[test]
    fn static_chroma_costs_no_staging_writes_and_an_isolated_edit_preserves_other_blocks() {
        let mut src = vec![128; BLOCK * 4 + 3];
        let mut slot = Vec::new();
        assert_eq!(refresh(&src, &mut slot), src.len());
        assert_eq!(refresh(&src, &mut slot), 0);
        src[BLOCK - 1] ^= 1;
        *src.last_mut().unwrap() ^= 1;
        assert!(refresh(&src, &mut slot) < src.len());
        assert_eq!(slot, src);
        src[BLOCK] ^= 1;
        src[2 * BLOCK] ^= 1;
        *src.last_mut().unwrap() ^= 1;
        refresh(&src, &mut slot);
        assert_eq!(slot, src);
    }

    #[test]
    fn rotating_slots_use_their_own_chroma_and_always_queue_a_complete_picture() {
        let (frames, next) = sync_channel(2);
        let (recycle, idle) = sync_channel(2);
        let (_done, packets) = channel();
        let mut stream = Stream {
            pixels: 128 * 128,
            queued: false,
            frames: Some(frames),
            idle,
            packets,
            worker: None,
            pressure: None,
            cancel: Arc::new(AtomicBool::new(false)),
        };
        let limits = Limits { stop: None, by: None };
        for _ in 0..2 {
            recycle.send(I420::default()).unwrap();
        }
        let mut y = vec![32; stream.pixels];
        let mut u = vec![96; stream.pixels / 4];
        let mut v = vec![128; stream.pixels / 4];
        assert!(submit(&mut stream, limits, [&y, &u, &v[1..]]).is_err());
        for i in 0..9 {
            if i < 6 {
                y.fill(32 + i);
            }
            // A change followed by a hold must reach both rotating slots.
            if i == 3 {
                *u.last_mut().unwrap() += 1;
            }
            if i == 6 {
                v[0] += 1;
            }
            let planes = [y.as_slice(), u.as_slice(), v.as_slice()];
            submit(&mut stream, limits, planes).unwrap();
            let upload: Upload = next.try_recv().unwrap();
            assert_eq!(upload.view().unwrap().planes, planes);
            recycle.send(upload.recycle()).unwrap();
        }
    }

    #[test]
    fn worker_failure_cannot_turn_into_an_empty_successful_drain_on_retry() {
        for queued in [false, true] {
            let (frames, _next) = sync_channel(2);
            let (recycle, idle) = sync_channel(2);
            drop(recycle);
            let (done, packets) = channel();
            let worker = std::thread::spawn(move || {
                if queued {
                    // Output is provisional even if it beats the last write.
                    done.send(Packet { index: 0, grid_pts: 0, picture: effectcraft_software::Picture::HevcIdr, bytes: vec![1] }).unwrap();
                }
                Err(io::Error::new(io::ErrorKind::BrokenPipe, "interrupted encoder write"))
            });
            let stream = Stream {
                pixels: 4096,
                queued,
                frames: Some(frames),
                idle,
                packets,
                worker: Some(worker),
                pressure: None,
                cancel: Arc::new(AtomicBool::new(false)),
            };
            let mut job = Job {
                offline: None,
                stream: Session::Running(holds::Session::Pipe { stream, first: 0, den: 1, reused: 0 }),
                quality: None,
                config: Vec::new(),
                stop: None,
                description: String::new(),
                den: 1,
                samples: Samples::new(Provider::KvazaarHevcFast),
                groups: None,
                probe: None,
                rejected: false,
            };
            let first = if queued { job.finish().map(drop) } else { job.submit(&[96; 4096], &[128; 1024], &[128; 1024]) };
            assert!(matches!(first, Err(ExportError::Encode(why)) if why.contains("interrupted encoder write")));
            assert_eq!(job.no_input_dispatched(), !queued);
            assert!(job.take_packets().is_err());
            assert!(job.finish().is_err());
        }
    }
}
