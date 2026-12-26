use std::io::{self, BufRead};

use crate::{Packet, Picture, Provider, Request};

mod av1;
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
        let grid_pts = u64::from(index) * u64::from(request.fps_den);
        consume(Packet { index, grid_pts, picture, bytes })?;
        index += 1;
        Ok(())
    };
    match request.provider {
        Provider::SvtAv1P10 | Provider::SvtAv1P10Grain8 | Provider::AomAv1Realtime8 | Provider::AomAv1Realtime10 | Provider::AomAv1Good6 => {
            av1::ivf(request, stream, &mut emit)?
        }
        Provider::KvazaarHevcFast | Provider::KvazaarHevcB8 | Provider::KvazaarHevcWpp | Provider::KvazaarHevcTiles => hevc::annex_b(stream, &mut emit)?,
    }
    if index != request.frames {
        return Err(malformed("missing output pictures"));
    }
    Ok(())
}
