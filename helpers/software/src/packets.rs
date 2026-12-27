use std::io::{self, BufRead};

use crate::{Packet, Picture, Request};

mod av1;
pub use av1::{Av1Grid, read_reordered_ivf};
mod hevc;

pub(super) const MAX_PACKET: usize = 16 * 1024 * 1024;

fn malformed(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

pub(super) fn read(request: Request, stream: impl BufRead, mut consume: impl FnMut(Packet) -> io::Result<()>) -> io::Result<()> {
    let mut index = 0;
    let mut emit = |picture, bytes| {
        if index >= request.frames {
            return Err(malformed("more packets than input pictures"));
        }
        if index == 0 && !matches!(picture, Picture::Av1ShownKey | Picture::HevcIdr) {
            return Err(malformed("stream must start with a key picture"));
        }
        if request.provider.is_hevc() && request.keyint == 1 && picture != Picture::HevcIdr {
            return Err(malformed("all-intra HEVC requires an IDR in every access unit"));
        }
        if request.provider == crate::Provider::KvazaarHevcScreen && (picture == Picture::HevcIdr) != index.is_multiple_of(request.keyint) {
            return Err(malformed("HEVC screen segment missed or shifted its IDR boundary"));
        }
        let grid_pts = u64::from(index) * u64::from(request.fps_den);
        consume(Packet { index, grid_pts, picture, bytes })?;
        index += 1;
        Ok(())
    };
    if request.provider.is_hevc() {
        hevc::annex_b(stream, &mut emit)?;
    } else if matches!(request.provider, crate::Provider::SvtAv1Offline(_)) {
        let Request { width, height, fps_num, fps_den, frames, keyint, .. } = request;
        read_reordered_ivf(Av1Grid { width, height, fps_num, fps_den, frames, keyint }, stream, &mut emit)?;
    } else {
        av1::ivf(request, stream, &mut emit)?;
    }
    if index != request.frames {
        return Err(malformed("missing output pictures"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Provider;

    #[test]
    fn reject_a_predicted_picture_after_an_independent_first_frame() {
        let request = Request {
            provider: Provider::KvazaarHevcIntra,
            width: 128,
            height: 80,
            frames: 2,
            keyint: 1,
            threads: 2,
            target_kbps: 1000,
            fps_num: 30,
            fps_den: 1,
        };
        // Synthetic one-layer NAL headers for the framing parser.
        let unit = |kinds: &[u8]| kinds.iter().flat_map(|&kind| [0, 0, 1, kind << 1, 1, 0x80]).collect::<Vec<_>>();
        let idr = unit(&[35, 32, 33, 34, 19]);
        let good = [idr.clone(), idr.clone()].concat();
        read(request, good.as_slice(), |_| Ok(())).unwrap();
        let mixed = [idr, unit(&[35, 1])].concat();
        let mut taken = 0;
        assert!(
            read(request, mixed.as_slice(), |_| {
                taken += 1;
                Ok(())
            })
            .is_err()
        );
        assert_eq!(taken, 1);
        let inter = Request { provider: Provider::KvazaarHevcFast, keyint: 2, ..request };
        read(inter, mixed.as_slice(), |_| Ok(())).unwrap();
    }

    #[test]
    fn screen_requires_a_complete_refresh_exactly_at_each_splice() {
        let request = Request {
            provider: Provider::KvazaarHevcScreen,
            width: 128,
            height: 80,
            frames: 5,
            keyint: 2,
            threads: 2,
            target_kbps: 1000,
            fps_num: 30,
            fps_den: 1,
        };
        let unit = |kinds: &[u8]| kinds.iter().flat_map(|&kind| [0, 0, 1, kind << 1, 1, 0x80]).collect::<Vec<_>>();
        let idr = unit(&[35, 32, 33, 34, 20]);
        let trail = unit(&[35, 1]);
        let accept = |second: &[u8], third: &[u8]| {
            let stream = [idr.as_slice(), second, third, &trail, &idr].concat();
            read(request, stream.as_slice(), |_| Ok(())).is_ok()
        };
        assert!(accept(&trail, &idr));
        assert!(!accept(&idr, &idr));
        assert!(!accept(&trail, &trail));
        assert!(!accept(&trail, &unit(&[35, 19])));
        assert!(!accept(&trail, &unit(&[35, 32, 33, 34, 21])));
    }
}
