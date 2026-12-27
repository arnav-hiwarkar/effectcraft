//! Refresh only the changed parts of a continuous Kvazaar upload. The
//! child still reads every plane for every picture, including exact holds.

use super::{ExportError, Limits, Provider, Stream};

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
    use crate::hardware::software::{I420, InputPicture, Upload, channel, sync_channel};
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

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
}
