use std::collections::VecDeque;
use std::fs::File;
use std::io;
use std::sync::atomic::AtomicBool;

use crate::{DrainReceipt, I420, Install, Packet, Request, invalid, packets, process, run};

/// Borrowed for one producer call. Overwrite every sample, including on reuse.
/// Tight, planar, progressive limited-range BT.709, eight bits per sample.
pub struct PlanesMut<'a> {
    pub y: &'a mut [u8],
    pub u: &'a mut [u8],
    pub v: &'a mut [u8],
}

#[derive(Debug)]
pub struct RingUsage {
    pub slots: usize,
    /// Sum of allocated Y, U and V vector capacities across all slots.
    pub capacity_bytes: usize,
    /// Successful submissions using a slot that had already been written.
    pub reuses: u32,
}

/// A successful live pipe trial for the exact prefix and recipe in `trial`.
/// Neither a settings readback nor a guarantee for a longer stream.
#[derive(Debug)]
pub struct CapabilityReceipt {
    pub trial: DrainReceipt,
    pub picture_window: u32,
    pub max_packet_bytes: usize,
}

fn plane(len: usize) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(len).map_err(io::Error::other)?;
    bytes.resize(len, 0);
    Ok(bytes)
}

pub(super) struct Slots {
    pub free: VecDeque<I420>,
    pub usage: Option<RingUsage>,
}

impl Slots {
    // The original owned source gets one writer credit and no prefetch.
    pub fn owned() -> Self {
        Self {
            free: VecDeque::from([I420::default()]),
            usage: None,
        }
    }

    pub(super) fn reusable(request: Request, budget: usize) -> io::Result<Self> {
        // Request validation bounds all arithmetic even on 32-bit targets.
        let pixels = (request.width * request.height) as usize;
        let slots = request.frames.min(2) as usize;
        if slots * (pixels + pixels / 2) > budget {
            return Err(invalid("I420 slots exceed input byte budget"));
        }
        let mut free = VecDeque::with_capacity(slots);
        let mut capacity_bytes = 0;
        for _ in 0..slots {
            let frame = I420 {
                pts: 0,
                y: plane(pixels)?,
                u: plane(pixels / 4)?,
                v: plane(pixels / 4)?,
            };
            capacity_bytes += frame.y.capacity() + frame.u.capacity() + frame.v.capacity();
            if capacity_bytes > budget {
                return Err(invalid("I420 capacities exceed input byte budget"));
            }
            free.push_back(frame);
        }
        Ok(Self {
            free,
            usage: Some(RingUsage {
                slots,
                capacity_bytes,
                reuses: 0,
            }),
        })
    }
}

/// Fill up to two reusable pictures in place. Return the actual producer PTS
/// in 1/fps_num units. The next fill may run before the previous write ends.
/// Callbacks run serially on the caller thread and must not await each other.
/// Stage privately and discard all packets on any error, as with [crate::encode].
pub fn encode_into(
    request: Request,
    install: Install<'_>,
    sha256: impl FnOnce(&mut File) -> io::Result<[u8; 32]>,
    cancelled: &AtomicBool,
    input_budget_bytes: usize,
    mut fill: impl FnMut(u32, PlanesMut<'_>) -> io::Result<u64>,
    consume: impl FnMut(Packet) -> io::Result<()>,
) -> io::Result<DrainReceipt> {
    request.validate()?;
    process::check_cancel(cancelled)?;
    let slots = Slots::reusable(request, input_budget_bytes)?;
    run(
        request,
        install,
        sha256,
        cancelled,
        slots,
        |index, frame| {
            frame.pts = fill(
                index,
                PlanesMut {
                    y: &mut frame.y,
                    u: &mut frame.u,
                    v: &mut frame.v,
                },
            )?;
            Ok(())
        },
        consume,
    )
}

/// Run the pinned CLI on a caller-supplied prefix, discarding parsed packets.
/// One more picture than the window forces output before stdin closes on
/// sufficiently long requests. Use a replayable source or skip this extra job.
pub fn probe(
    mut request: Request,
    install: Install<'_>,
    sha256: impl FnOnce(&mut File) -> io::Result<[u8; 32]>,
    cancelled: &AtomicBool,
    input_budget_bytes: usize,
    fill: impl FnMut(u32, PlanesMut<'_>) -> io::Result<u64>,
) -> io::Result<CapabilityReceipt> {
    request.validate()?;
    request.frames = request.frames.min(process::WINDOW + 1);
    let trial = encode_into(
        request,
        install,
        sha256,
        cancelled,
        input_budget_bytes,
        fill,
        |_| Ok(()),
    )?;
    Ok(CapabilityReceipt {
        trial,
        picture_window: process::WINDOW,
        max_packet_bytes: packets::MAX_PACKET,
    })
}
