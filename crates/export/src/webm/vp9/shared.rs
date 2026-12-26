//! Skip even input preparation on an immutable renderer hold. The identity
//! establishes the input. It never establishes a VP9 reference on its own.

use std::sync::{Arc, Weak};

use effectcraft_raster::yuv::Frame420;
use effectcraft_time::FrameRate;

use super::{Lane, PACKET_LIMIT, Picture, Tracks};
use crate::Result;
use crate::credits::{self, Permit, Stage};
use crate::encode::Pixels;
use crate::webm::{Frame, frame_ms};

enum Source {
    Planar(Weak<Frame420>),
    Serial(Weak<Pixels>),
}

impl Source {
    fn new(px: &Pixels, serial: Option<&Arc<Pixels>>) -> Option<Self> {
        match px {
            Pixels::Held420(p) => Some(Self::Planar(Arc::downgrade(p))),
            Pixels::Yuv420(..) | Pixels::Rgba(_) | Pixels::Vp9Alpha(..) => {
                serial.filter(|p| std::ptr::eq(Arc::as_ptr(p), px)).map(|p| Self::Serial(Arc::downgrade(p)))
            }
            _ => None,
        }
    }

    fn same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Planar(a), Self::Planar(b)) => a.ptr_eq(b),
            (Self::Serial(a), Self::Serial(b)) => a.ptr_eq(b),
            _ => false,
        }
    }
}

struct Packets {
    color: Vec<u8>,
    alpha: Option<Vec<u8>>,
}

impl Packets {
    fn timed(&self, rate: FrameRate, k: u64) -> Frame {
        Frame {
            ms: frame_ms(rate, k),
            track: 1,
            key: false,
            prev_ms: Some(frame_ms(rate, k - 1)),
            data: self.color.clone(),
            alpha: self.alpha.clone(),
            discard_ns: 0,
        }
    }
}

enum Proof {
    Cold,
    Probe { packets: Packets, last: (Picture, Option<Picture>), permit: Permit },
    Stable { packets: Packets, _permit: Permit },
    Declined,
}

pub(in crate::webm) struct Shared {
    previous: Option<Source>,
    proof: Proof,
    scratch: usize,
    acquire: fn(usize) -> Option<Permit>,
    skipped: bool,
    hits: u64,
}

impl Shared {
    pub(in crate::webm) fn new(tracks: &Tracks) -> Option<Self> {
        let cfg = &tracks.color;
        if cfg.keyframe_interval < 4 || cfg.target_kbps.is_some() || tracks.screen {
            return None;
        }
        Lane::scratch(cfg)?;
        Some(Self {
            previous: None,
            proof: Proof::Cold,
            scratch: tracks.scratch(true),
            acquire: |bytes| credits::try_acquire(Stage::Encode, bytes),
            skipped: false,
            hits: 0,
        })
    }

    pub(in crate::webm) fn encode(
        &mut self,
        lanes: (&mut Lane, &mut Option<Lane>),
        source: (&Pixels, Option<&Arc<Pixels>>),
        k: u64,
        rate: FrameRate,
        submit: impl FnOnce(&mut Lane, &mut Option<Lane>) -> Result<Frame>,
    ) -> Result<Frame> {
        let (color, alpha) = lanes;
        let interval = u64::from(color.encoder.config().keyframe_interval);
        let offset = k % interval;
        let current = Source::new(source.0, source.1);
        let repeated = self.previous.as_ref().zip(current.as_ref()).is_some_and(|(a, b)| a.same(b));
        self.previous = current;
        if offset == 0 || !repeated {
            self.proof = Proof::Cold;
        }
        if offset == 0 && self.skipped {
            // The physical since-key counters lag the display clock. A fresh
            // fixed-quality encoder has exactly the scheduled key state.
            for lane in std::iter::once(&mut *color).chain(alpha.iter_mut()) {
                lane.encoder = craft_video::vp9::Vp9Encoder::new(lane.encoder.config().clone());
            }
            self.skipped = false;
        }
        if let Proof::Stable { packets, .. } = &self.proof {
            self.skipped = true;
            self.hits += 1;
            return Ok(packets.timed(rate, k));
        }
        let frame = submit(color, alpha)?;
        if repeated && offset > 0 && offset + 1 < interval && !matches!(self.proof, Proof::Declined) {
            self.observe(color, alpha.as_ref(), &frame);
        }
        Ok(frame)
    }

    // One attempt per uninterrupted allocation run per group. A refusal,
    // changed packet or differing LAST stops all further copies for this run.
    fn observe(&mut self, color: &Lane, alpha: Option<&Lane>, frame: &Frame) {
        let prior = std::mem::replace(&mut self.proof, Proof::Declined);
        let eligible = |bytes: &[u8]| bytes.len() <= PACKET_LIMIT && bytes.starts_with(&[0x87, 0x01]);
        if frame.key || !eligible(&frame.data) || !frame.alpha.as_deref().is_none_or(eligible) {
            return;
        }
        let last = || {
            let yuv = color.encoder.reconstruction()?;
            let matte = match alpha {
                Some(lane) => Some(lane.encoder.reconstruction()?),
                None => None,
            };
            Some((yuv, matte))
        };
        match prior {
            Proof::Cold => {
                if let Some(permit) = (self.acquire)(self.scratch)
                    && let Some(last) = last()
                {
                    let packets = Packets { color: frame.data.clone(), alpha: frame.alpha.clone() };
                    self.proof = Proof::Probe { packets, last, permit };
                }
            }
            Proof::Probe { packets, last: before, mut permit } => {
                if packets.color == frame.data && packets.alpha == frame.alpha && last().is_some_and(|after| after == before) {
                    drop(before);
                    permit.shrink_to(Stage::Encode, packets.color.capacity() + packets.alpha.as_ref().map_or(0, Vec::capacity));
                    self.proof = Proof::Stable { packets, _permit: permit };
                }
            }
            _ => {}
        }
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        if self.hits > 0 {
            log::debug!(target: "effectcraft_export", "VP9 shared input replayed_pairs={}", self.hits);
        }
    }
}
