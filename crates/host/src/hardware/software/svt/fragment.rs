//! Continue a split SVT1 reply without waiting for the producer in
//! take_packets. Only one reply can be partial on this ordered socket.

use std::io::{self, Read};
use std::time::Instant;

use super::{Peer, Ring, STALL, SVT_READ_AHEAD, bad, check_wire_len, start_packet};

// Opportunistic work per collection. A credit wait or drain can always
// complete the remainder, with the same absolute deadline.
pub(super) const POLL_BYTES: usize = 4 * SVT_READ_AHEAD;

pub(super) struct Fragment {
    pub by: Instant,
    may_release: bool,
    room: usize,
    header: [u8; 14],
    have: usize,
    data: Vec<u8>,
    received: usize,
}

impl Fragment {
    pub fn new(ring: &Ring, room: usize) -> Self {
        Self { by: Instant::now() + STALL, may_release: ring.awaiting_release(), room, header: [0; 14], have: 0, data: Vec::new(), received: 0 }
    }

    fn word(&self, i: usize) -> u32 {
        let offset = i * 4;
        u32::from_le_bytes(std::array::from_fn(|n| self.header[offset + n]))
    }

    pub fn header(&self) -> (u32, u32) {
        (self.word(0), self.word(1))
    }

    pub fn payload(self) -> Vec<u8> {
        self.data
    }

    pub fn poll(&mut self, peer: &mut Peer<'_>, ring: &Ring, budget: &mut usize) -> io::Result<bool> {
        // The peer has one owner. Restore blocking mode before any command,
        // further credit wait or drain, including on errors and cancellation.
        peer.wire.get_ref().set_nonblocking(true)?;
        let result = self.advance(peer, ring, Some(budget));
        peer.wire.get_ref().set_nonblocking(false)?;
        result
    }

    pub fn complete(&mut self, peer: &mut Peer<'_>, ring: &Ring) -> io::Result<()> {
        self.advance(peer, ring, None).map(drop)
    }

    fn advance(&mut self, peer: &mut Peer<'_>, ring: &Ring, mut budget: Option<&mut usize>) -> io::Result<bool> {
        loop {
            peer.check(self.by)?;
            let (target, count) = if self.have < 8 {
                (&mut self.header[self.have..8], &mut self.have)
            } else if self.word(0) != 1 {
                // A later dispatch must never authorize a release whose
                // prefix arrived before that slot was handed to the child.
                if self.word(0) == 0 && !self.may_release {
                    return Err(bad("unsolicited fragmented SVT release"));
                }
                return Ok(true);
            } else if self.have < 12 {
                (&mut self.header[self.have..12], &mut self.have)
            } else if self.have < 14 {
                ring.check_packet(self.word(1))?;
                check_wire_len(self.word(2) as usize, self.room)?;
                (&mut self.header[self.have..], &mut self.have)
            } else {
                if self.data.is_empty() {
                    (self.data, self.received) = start_packet(self.word(2) as usize, [self.header[12], self.header[13]], self.room)?;
                }
                if self.received == self.data.len() {
                    return Ok(true);
                }
                (&mut self.data[self.received..], &mut self.received)
            };
            let n = if let Some(left) = budget.as_deref_mut() {
                if *left == 0 {
                    return Ok(false);
                }
                let len = target.len().min(*left);
                match peer.wire.read(&mut target[..len]) {
                    Ok(n) => {
                        *left -= n;
                        n
                    }
                    Err(e) if super::retryable(&e) => return Ok(false),
                    Err(e) => return Err(e),
                }
            } else {
                peer.read(target, self.by)?
            };
            if n == 0 {
                return Err(bad("SVT helper closed during a fragmented reply"));
            }
            *count += n;
        }
    }
}

#[cfg(test)]
mod tests;
