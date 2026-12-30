use std::error::Error;

pub fn verify(bytes: &[u8], total: u64) -> Result<(), Box<dyn Error>> {
    let mut options = gif::DecodeOptions::new();
    options.set_color_output(gif::ColorOutput::RGBA);
    let mut decoder = options.read_info(bytes)?;
    if (decoder.width(), decoder.height()) != (640, 360) {
        return Err("wrong GIF dimensions".into());
    }
    let mut elapsed = 0;
    for index in 1..=total {
        let frame = decoder.read_next_frame()?.ok_or("missing GIF frame")?;
        if (frame.left, frame.top, frame.width, frame.height) != (0, 0, 640, 360) {
            return Err("expected full GIF frame".into());
        }
        // At 12 fps this square advances 544/120 = 68/15 pixels per frame.
        // Each fifteenth of a covered edge pixel contributes exactly 17 red levels.
        // Check the background too, even if the control shares the same renderer bug.
        let offset = (index - 1) as usize * 68;
        let left = 8 + offset / 15;
        let edge = (offset % 15) as u8 * 17;
        for (i, rgba) in frame.buffer.chunks_exact(4).enumerate() {
            let x = i % 640;
            let red = if !(156..204).contains(&(i / 640)) {
                0
            } else if x == left {
                255 - edge
            } else if x == left + 48 {
                edge
            } else if (left + 1..left + 48).contains(&x) {
                255
            } else {
                0
            };
            if rgba != [red, 0, 0, 255] {
                return Err(format!("wrong pixel at GIF frame {index}, x={x}, y={}", i / 640).into());
            }
        }
        elapsed += u64::from(frame.delay);
        if elapsed != (100 * index + 6) / 12 {
            return Err("incorrect GIF timing".into());
        }
    }
    if decoder.read_next_frame()?.is_some() {
        return Err("extra GIF frame".into());
    }
    eprintln!("decoded={total} duration_cs={elapsed} bytes={} parity=exact", bytes.len());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(delays: &[u16], frozen: bool) -> Result<Vec<u8>, Box<dyn Error>> {
        let mut bytes = Vec::new();
        {
            let palette: Vec<_> = (0..=15).flat_map(|i| [17 * i, 0, 0]).collect();
            let mut encoder = gif::Encoder::new(&mut bytes, 640, 360, &palette)?;
            for (i, &delay) in delays.iter().enumerate() {
                let left = 8.0 + if frozen { 0.0 } else { i as f64 * 544.0 / 120.0 };
                let mut pixels = vec![0; 640 * 360];
                for row in pixels.chunks_exact_mut(640).skip(156).take(48) {
                    for (x, value) in row.iter_mut().enumerate() {
                        let coverage = (left + 48.0).min(x as f64 + 1.0) - left.max(x as f64);
                        *value = (coverage.max(0.0) * 15.0).round() as u8;
                    }
                }
                encoder.write_frame(&gif::Frame { width: 640, height: 360, delay, buffer: pixels.into(), ..Default::default() })?;
            }
        }
        Ok(bytes)
    }

    #[test]
    fn rejects_missing_extra_or_retimed_frames_even_with_same_duration() -> Result<(), Box<dyn Error>> {
        verify(&fixture(&[8, 9, 8], false)?, 3)?;
        assert!(verify(&fixture(&[8, 9, 8], true)?, 3).is_err());
        let mut wrong_background = fixture(&[8, 9, 8], false)?;
        // The first global palette entry starts after the logical screen descriptor.
        wrong_background[13] = 1;
        assert!(verify(&wrong_background, 3).is_err());
        for delays in [&[8, 9][..], &[8, 9, 8, 8], &[9, 8, 8]] {
            assert!(verify(&fixture(delays, false)?, 3).is_err());
        }
        Ok(())
    }
}
