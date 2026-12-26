use super::{Result, invalid};

pub(super) fn next_nal<'a>(rest: &mut &'a [u8]) -> Result<&'a [u8]> {
    let zeros = rest.iter().take_while(|&&b| b == 0).count();
    if zeros < 2 || rest.get(zeros) != Some(&1) {
        return Err(invalid("missing Annex B prefix"));
    }
    let body = &rest[zeros + 1..];
    let end = body.windows(3).position(|w| w == [0, 0, 1]).unwrap_or(body.len());
    *rest = &body[end..];
    let len = body[..end].iter().rposition(|&b| b != 0).map_or(0, |n| n + 1);
    Ok(&body[..len])
}

// Only bounded prefixes are needed, even for multi-megabyte slices.
pub(super) struct Bits {
    buf: Vec<u8>,
    at: usize,
}

impl Bits {
    pub(super) fn new(src: &[u8]) -> Self {
        let mut buf = Vec::new();
        let mut zeros = 0;
        for &b in src.iter().take(256) {
            if zeros == 2 && b == 3 {
                zeros = 0;
                continue;
            }
            buf.push(b);
            zeros = if b == 0 { zeros + 1 } else { 0 };
        }
        Self { buf, at: 0 }
    }

    pub(super) fn get(&mut self, n: usize) -> Result<u32> {
        let mut value = 0;
        for _ in 0..n {
            let byte = self.buf.get(self.at / 8).ok_or_else(|| invalid("short bitstream header"))?;
            value = (value << 1) | u32::from((byte >> (7 - self.at % 8)) & 1);
            self.at += 1;
        }
        Ok(value)
    }

    pub(super) fn ue(&mut self) -> Result<u32> {
        let mut n = 0;
        while self.get(1)? == 0 {
            n += 1;
            if n > 30 {
                return Err(invalid("oversized bitstream field"));
            }
        }
        Ok((1 << n) - 1 + self.get(n)?)
    }
}
