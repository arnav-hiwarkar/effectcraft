//! Fixed-aperture check for the external AV1 movie subset. SequenceHeader
//! validates the sequence. Here we retain only the bit widths and switches
//! needed to locate frame_size and render_size (AV1 §§5.5, 5.9).

struct Bits<'a>(&'a [u8], usize);

impl Bits<'_> {
    fn read(&mut self, n: u32) -> Result<u32, String> {
        let mut value = 0;
        for _ in 0..n {
            let byte = self.0.get(self.1 / 8).ok_or("truncated AV1 geometry")?;
            value = (value << 1) | u32::from((byte >> (7 - self.1 % 8)) & 1);
            self.1 += 1;
        }
        Ok(value)
    }

    fn flag(&mut self) -> Result<bool, String> {
        Ok(self.read(1)? != 0)
    }
}

/// The upscaled raster is the requested crop after output resize. Only
/// the horizontal coding grid changes. Never align it to a chroma cell.
pub(in crate::hardware) fn coded_width(width: u32, denom: u8) -> Result<u32, String> {
    if !(8..=16).contains(&denom) || !(1..=65536).contains(&width) {
        return Err("invalid AV1 width or super-resolution denominator".into());
    }
    let d = u32::from(denom);
    Ok((width * 8 + d / 2) / d)
}

pub(in crate::hardware) struct Geometry {
    size: (u32, u32),
    denom: u8,
    width_bits: u32,
    height_bits: u32,
    order: u32,
    id: u32,
    delta: u32,
    screen: Option<bool>,
    choose_integer: bool,
}

impl Geometry {
    pub(in crate::hardware) fn new(sequence: &[u8], size: (u32, u32), denom: u8) -> Result<Self, String> {
        let (_, payload) = super::next(&mut &sequence[..])?;
        let mut b = Bits(payload, 0);
        if b.read(6)? != 0 {
            return Err("expected AV1 Main movie without timing fields".into());
        }
        let delay = b.flag()?;
        let points = b.read(5)? + 1;
        for _ in 0..points {
            b.read(12)?;
            if b.read(5)? > 7 {
                b.read(1)?;
            }
            if delay && b.flag()? {
                b.read(4)?;
            }
        }
        let width_bits = b.read(4)? + 1;
        let height_bits = b.read(4)? + 1;
        let maximum = (b.read(width_bits)? + 1, b.read(height_bits)? + 1);
        if maximum != size {
            return Err("AV1 sequence maximum differs from the requested output".into());
        }
        let (id, delta) = if b.flag()? {
            let delta = b.read(4)? + 2;
            (delta + b.read(3)? + 1, delta)
        } else {
            (0, 0)
        };
        b.read(7)?; // superblock size, two intra tools and four inter tools
        let hints = b.flag()?;
        if hints {
            b.read(2)?;
        }
        let screen = if b.flag()? { None } else { Some(b.flag()?) };
        let choose_integer = screen != Some(false) && b.flag()?;
        if screen != Some(false) && !choose_integer {
            b.read(1)?;
        }
        let order = if hints { b.read(3)? + 1 } else { 0 };
        if b.flag()? != (denom != 8) {
            return Err("AV1 super-resolution signaling differs from the recipe".into());
        }
        coded_width(size.0, denom)?;
        Ok(Self { size, denom, width_bits, height_bits, order, id, delta, screen, choose_integer })
    }

    pub(in crate::hardware) fn sample(&self, mut sample: &[u8]) -> Result<(), String> {
        while !sample.is_empty() {
            let (kind, payload) = super::next(&mut sample)?;
            if matches!(kind, 3 | 6) {
                return self.frame(&mut Bits(payload, 0));
            }
        }
        Err("missing AV1 frame geometry".into())
    }

    fn frame(&self, b: &mut Bits<'_>) -> Result<(), String> {
        let key = match b.read(4)? {
            1 => true,
            3 => false,
            _ => return Err("expected one shown AV1 key or inter frame".into()),
        };
        let resilient = key || b.flag()?;
        b.read(1)?; // disable_cdf_update
        let screen = match self.screen {
            Some(value) => value,
            None => b.flag()?,
        };
        if screen && self.choose_integer {
            b.read(1)?;
        }
        b.read(self.id)?;
        let explicit = b.flag()?;
        b.read(self.order)?;
        let inherited = !key && self.references(b, resilient, explicit)?;
        let size = if explicit && !inherited { (b.read(self.width_bits)? + 1, b.read(self.height_bits)? + 1) } else { self.size };
        if size != self.size {
            return Err(format!("AV1 frame aperture {size:?} differs from requested {:?}", self.size));
        }
        let denom = if self.denom != 8 && b.flag()? { 9 + b.read(3)? as u8 } else { 8 };
        if denom != self.denom {
            return Err(format!("AV1 frame denominator {denom} differs from requested {}", self.denom));
        }
        // AV1 infers render width from UpscaledWidth, never FrameWidth.
        if !inherited && b.flag()? && (b.read(16)? + 1, b.read(16)? + 1) != self.size {
            return Err("AV1 render dimensions differ from the requested output".into());
        }
        Ok(())
    }

    fn references(&self, b: &mut Bits<'_>, resilient: bool, explicit: bool) -> Result<bool, String> {
        if !resilient {
            b.read(3)?; // primary_ref_frame
        }
        b.read(8)?; // refresh_frame_flags
        if resilient {
            for _ in 0..8 {
                b.read(self.order)?;
            }
        }
        let short = self.order != 0 && b.flag()?;
        if short {
            b.read(6)?;
        }
        for _ in 0..7 {
            if !short {
                b.read(3)?;
            }
            b.read(self.delta)?;
        }
        // Every accepted reference has the same aperture and render size.
        // A found reference still has its own superres_params on this frame.
        if explicit && !resilient {
            for _ in 0..7 {
                if b.flag()? {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn width_rounds_once_even_when_half_the_odd_width_is_a_tie() {
        for w in [1, 127, 641, 1919, 3841, 65535] {
            for d in 8..=16 {
                let nearest = (f64::from(w) * 8.0 / f64::from(d)).round() as u32;
                assert_eq!(coded_width(w, d).unwrap(), nearest);
            }
        }
        assert!(coded_width(641, 7).is_err() && coded_width(641, 17).is_err());
    }

    // Original synthetic Main-profile syntax prefixes. These test the geometry
    // boundary only. There is no compressed tile data or decoder claim here.
    fn unit(kind: u8, fields: &[(u32, u32)]) -> Vec<u8> {
        let mut data = vec![(kind << 3) | 2, 0];
        let mut bit = 0;
        for &(n, value) in fields {
            for i in (0..n).rev() {
                if bit == 0 {
                    data.push(0);
                }
                *data.last_mut().unwrap() |= (((value >> i) & 1) as u8) << (7 - bit);
                bit = (bit + 1) % 8;
            }
        }
        data[1] = (data.len() - 2) as u8;
        data
    }

    #[test]
    fn an_odd_aperture_is_neither_the_coding_grid_nor_a_render_hint() {
        // Non-still Main, one operating point, 10 and 9 bits for the two
        // dimensions, no IDs, hints or screen tools, super-resolution on.
        let sequence = unit(1, &[(24, 0), (5, 4), (4, 9), (4, 8), (10, 640), (9, 358), (11, 0), (1, 1), (10, 0), (1, 1)]);
        let g = Geometry::new(&sequence, (641, 359), 12).unwrap();
        let key = unit(6, &[(4, 1), (2, 0), (1, 1), (3, 3), (1, 0)]);
        assert!(g.sample(&key).is_ok());
        assert!(Geometry::new(&sequence, (640, 359), 12).is_err());
        assert!(Geometry::new(&sequence, (641, 359), 8).is_err());
        let size = |w: u32, h: u32| unit(6, &[(4, 1), (2, 1), (10, w - 1), (9, h - 1), (1, 1), (3, 3), (1, 0)]);
        assert!(g.sample(&size(641, 359)).is_ok());
        assert!(g.sample(&size(640, 359)).is_err());
        let hint = |w: u32| unit(6, &[(4, 1), (2, 0), (1, 1), (3, 3), (1, 1), (16, w - 1), (16, 358)]);
        assert!(g.sample(&hint(641)).is_ok());
        assert!(g.sample(&hint(coded_width(641, 12).unwrap())).is_err());
        // INTER_FRAME with size inherited from the first reference. The
        // denominator is still signalled on this picture.
        let inter = |coded| unit(6, &[(4, 3), (3, 1), (3, 0), (8, 1), (21, 0), (1, 1), (1, 1), (3, coded)]);
        assert!(g.sample(&inter(3)).is_ok());
        assert!(g.sample(&inter(4)).is_err());

        let request = super::super::tests::request(641, 359);
        let first = [sequence, key].concat();
        let predicted = inter(3);
        let trial = [first.as_slice(), predicted.as_slice()];
        let (config, coded) = request.av1_trial(trial.into_iter(), false, Some(12)).unwrap();
        assert_eq!(coded, 427);
        assert!(request.validate_configuration(&config, 0).is_err());
        assert!(request.av1_trial(trial.into_iter(), false, Some(13)).is_err());

        let (_, headers) = crate::hardware::sample_entry(&config, &request, false, 12).unwrap();
        let mut readback = crate::hardware::Readback::default();
        headers.validate(&first, &mut readback, None).unwrap();
        headers.validate(&predicted, &mut readback, None).unwrap();
        assert!(headers.validate(&inter(4), &mut readback, None).is_err());
        assert!(g.sample(&unit(6, &[(4, 1), (2, 0), (1, 0)])).is_err());
        assert!(g.sample(&unit(6, &[(4, 1), (2, 0), (1, 1)])).is_err());
    }
}
