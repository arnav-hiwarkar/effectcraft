//! What the movie reader sends and what it checks on return.
//!
//! The input is little-endian: [`MAGIC`], then eight `u32` (codec, bits, width, height, pictures,
//! skip, step, parameter sets), then each parameter set and each picture as a `u32` length and its
//! bytes. The writer is `crates/media/src/craft_source/hardware/native.rs`. Both sides test the
//! same example bytes.

pub const MAGIC: &[u8; 8] = b"ECVTDEC1";
/// The reader admits 16 MiB of pictures. The rest is framing and parameter sets.
pub const INPUT_LIMIT: usize = 17 << 20;
const MAX_FRAMES: usize = 120;
// Only a contiguous suffix may be downloaded for an extended IDR seek.
const MAX_SEEK_INPUTS: usize = 512;
const MAX_SEEK_OUTPUTS: usize = 16;
const MAX_SET: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Codec {
    Avc,
    Hevc,
}

/// One run of pictures in decoding order, which is also presentation order. It starts at an IDR.
#[derive(Debug, PartialEq, Eq)]
pub struct Job<'a> {
    pub codec: Codec,
    pub ten: bool,
    pub width: usize,
    pub height: usize,
    /// Pictures before this ordinal only build references.
    skip: usize,
    /// From `skip` on, every `step`-th picture is returned.
    step: usize,
    pub sets: Vec<&'a [u8]>,
    pub samples: Vec<&'a [u8]>,
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn number(&mut self) -> Result<usize, String> {
        let (head, rest) = self.0.split_first_chunk::<4>().ok_or("truncated input")?;
        self.0 = rest;
        Ok(u32::from_le_bytes(*head) as usize)
    }

    fn bytes(&mut self) -> Result<&'a [u8], String> {
        let len = self.number()?;
        let (head, rest) = self.0.split_at_checked(len).ok_or("truncated input")?;
        self.0 = rest;
        if head.is_empty() { Err("empty input unit".into()) } else { Ok(head) }
    }
}

impl<'a> Job<'a> {
    pub fn parse(input: &'a [u8]) -> Result<Self, String> {
        if input.len() > INPUT_LIMIT {
            return Err("oversized input".into());
        }
        let mut r = Reader(input.strip_prefix(MAGIC).ok_or("unknown input")?);
        let (codec, sets) = match r.number()? {
            0 => (Codec::Avc, 2),
            1 => (Codec::Hevc, 3),
            _ => return Err("unknown codec".into()),
        };
        let ten = match (codec, r.number()?) {
            (_, 8) => false,
            (Codec::Hevc, 10) => true,
            _ => return Err("unsupported depth".into()),
        };
        let (width, height, frames, skip, step) = (r.number()?, r.number()?, r.number()?, r.number()?, r.number()?);
        if !(2..=4096).contains(&width) || !(2..=2160).contains(&height) || (width | height) & 1 != 0 {
            return Err("unsupported picture size".into());
        }
        if !(1..=MAX_SEEK_INPUTS).contains(&frames) || skip >= frames || step == 0 || r.number()? != sets {
            return Err("unsupported run".into());
        }
        if frames > MAX_FRAMES && (step != 1 || frames - skip > MAX_SEEK_OUTPUTS) {
            return Err("extended seek must download a bounded suffix".into());
        }
        let sets = (0..sets).map(|_| r.bytes()).collect::<Result<Vec<_>, _>>()?;
        if sets.iter().any(|s| s.len() > MAX_SET) {
            return Err("oversized parameter set".into());
        }
        let samples = (0..frames).map(|_| r.bytes()).collect::<Result<Vec<_>, _>>()?;
        if !r.0.is_empty() {
            return Err("unexpected input after the last picture".into());
        }
        Ok(Self { codec, ten, width, height, skip, step, sets, samples })
    }

    /// Whether the reader wants the pixels of picture `ordinal`.
    pub fn wants(&self, ordinal: usize) -> bool {
        ordinal.checked_sub(self.skip).is_some_and(|n| n.is_multiple_of(self.step))
    }

    /// Bytes of one row of either plane.
    pub fn row(&self) -> usize {
        self.width * if self.ten { 2 } else { 1 }
    }

    /// Bytes of one packed picture.
    pub fn picture(&self) -> usize {
        self.row() * self.height * 3 / 2
    }

    /// The receipt's head. The reader requires the hardware line first and each other line once.
    pub fn receipt(&self) -> String {
        format!("#hardware 0: videotoolbox\n#tb 0: 1/25\n#codec_id 0: rawvideo\n#dimensions 0: {}x{}\n#sar 0: 1/1\n", self.width, self.height)
    }

    /// Bind the picture's place in the run to its bytes: stream, dts, pts, duration, size, checksum.
    pub fn receipt_line(&self, ordinal: usize, picture: &[u8]) -> Result<String, String> {
        if picture.len() != self.picture() {
            return Err("incomplete picture".into());
        }
        Ok(format!("0,{ordinal},{ordinal},1,{},0x{:08x}\n", picture.len(), checksum(picture)))
    }
}

/// Adler-32 with both sums starting at zero, as the reader computes it.
fn checksum(bytes: &[u8]) -> u32 {
    let (mut a, mut b) = (0u32, 0u32);
    // The longest run of 0xff for which `b` cannot overflow (as in RFC 1950's Adler-32).
    for part in bytes.chunks(5552) {
        for &byte in part {
            a += u32::from(byte);
            b += a;
        }
        a %= 65521;
        b %= 65521;
    }
    (b << 16) | a
}

/// Append `rows` rows of `row` bytes from a plane with `stride` bytes per row.
pub fn pack(out: &mut Vec<u8>, plane: &[u8], stride: usize, row: usize, rows: usize) -> Result<(), String> {
    if row == 0 || stride < row {
        return Err("decoded plane is narrower than the picture".into());
    }
    let mut lines = plane.chunks(stride);
    for _ in 0..rows {
        out.extend_from_slice(lines.next().and_then(|line| line.get(..row)).ok_or("decoded plane is shorter than the picture")?);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{Codec, Job, checksum, pack};

    /// The same bytes as `EXAMPLE` in the reader's `native.rs`: HEVC Main10, 4x2, two pictures of
    /// which the second is wanted.
    const EXAMPLE: &[u8] = b"ECVTDEC1\
        \x01\0\0\0\x0a\0\0\0\x04\0\0\0\x02\0\0\0\x02\0\0\0\x01\0\0\0\x01\0\0\0\x03\0\0\0\
        \x01\0\0\0v\x02\0\0\0ss\x01\0\0\0p\
        \x03\0\0\0idr\x01\0\0\0n";

    #[test]
    fn reads_what_the_movie_reader_writes_and_nothing_else() {
        let job = Job::parse(EXAMPLE).unwrap();
        assert!(job.codec == Codec::Hevc && job.ten);
        assert_eq!((job.width, job.height, job.picture()), (4, 2, 24));
        assert_eq!(job.sets, [&b"v"[..], b"ss", b"p"]);
        assert_eq!(job.samples, [&b"idr"[..], b"n"]);
        assert!(!job.wants(0) && job.wants(1));
        for len in 0..EXAMPLE.len() {
            assert!(Job::parse(&EXAMPLE[..len]).is_err(), "accepted {len} bytes");
        }
        assert!(Job::parse(&[EXAMPLE, &b"x"[..]].concat()).is_err());
        // Ten-bit H.264, an odd width, no pictures, only preroll, no step.
        for (at, value) in [(8, 0), (16, 3), (24, 0), (28, 2), (32, 0)] {
            let mut bad = EXAMPLE.to_vec();
            bad[at] = value;
            assert!(Job::parse(&bad).is_err(), "accepted {value} at {at}");
        }
    }

    #[test]
    fn extended_preroll_preserves_ordinals_and_cannot_expand_downloads() {
        let run = |frames: u32, skip: u32, step: u32| {
            let mut bytes = EXAMPLE.to_vec();
            bytes[24..28].copy_from_slice(&frames.to_le_bytes());
            bytes[28..32].copy_from_slice(&skip.to_le_bytes());
            bytes[32..36].copy_from_slice(&step.to_le_bytes());
            for _ in 2..frames {
                bytes.extend_from_slice(&[1, 0, 0, 0, b'n']);
            }
            bytes
        };
        let input = run(512, 496, 1);
        let job = Job::parse(&input).unwrap();
        assert_eq!((0..job.samples.len()).filter(|&i| job.wants(i)).collect::<Vec<_>>(), (496..512).collect::<Vec<_>>());
        assert!(job.receipt_line(511, &[0; 24]).unwrap().starts_with("0,511,511,1,"));
        for bad in [run(513, 512, 1), run(121, 104, 1), run(121, 120, 2)] {
            assert!(Job::parse(&bad).is_err());
        }
    }

    #[test]
    fn a_receipt_names_the_original_ordinal_and_refuses_a_short_picture() {
        let job = Job::parse(EXAMPLE).unwrap();
        let picture: Vec<u8> = (1..=24).collect();
        let line = job.receipt_line(1, &picture).unwrap();
        assert!(line.starts_with("0,1,1,1,24,0x"));
        assert!(job.receipt().starts_with("#hardware 0: videotoolbox\n"));
        assert!(job.receipt_line(1, &picture[1..]).is_err());
        // The reader's own test vector for these six bytes.
        assert_eq!(checksum(&[1, 2, 3, 4, 5, 6]), 0x0038_0015);
        // A long run of the largest byte must not overflow either sum.
        let (mut a, mut b) = (0u64, 0u64);
        for _ in 0..20_000 {
            a = (a + 255) % 65521;
            b = (b + a) % 65521;
        }
        assert_eq!(u64::from(checksum(&[255; 20_000])), (b << 16) | a);
    }

    #[test]
    fn packing_drops_row_padding_but_never_invents_a_row() {
        let mut out = Vec::new();
        // The last row of a mapped plane may end without its padding.
        pack(&mut out, b"ab..cd", 4, 2, 2).unwrap();
        assert_eq!(out, b"abcd");
        assert!(pack(&mut out, b"ab..c", 4, 2, 2).is_err());
        assert!(pack(&mut out, b"abcd", 1, 2, 2).is_err());
    }
}
