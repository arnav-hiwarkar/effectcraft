use std::error::Error;

pub fn verify(bytes: &[u8], total: u64, endpoint: u16) -> Result<(), Box<dyn Error>> {
    let mut options = gif::DecodeOptions::new();
    options.set_color_output(gif::ColorOutput::RGBA);
    let mut decoder = options.read_info(bytes)?;
    if (decoder.width(), decoder.height()) != (640, 360) {
        return Err("wrong GIF dimensions".into());
    }
    let mut elapsed = 0;
    for index in 1..=total {
        let frame = decoder.read_next_frame()?.ok_or("missing GIF frame")?;
        // The generated scene moves a red 48px square linearly over ten seconds.
        // Allow one pixel of rasterisation error. Adjacent frames move over four.
        if (frame.left, frame.top, frame.width, frame.height) != (0, 0, 640, 360) {
            return Err("expected full GIF frame".into());
        }
        let expected = 32.0 + (f64::from(endpoint) - 32.0) * (index - 1) as f64 / 120.0;
        let mut red = 0;
        for (i, rgba) in frame.buffer.chunks_exact(4).enumerate() {
            if rgba[0] > 200 && rgba[1] < 50 && rgba[2] < 50 && rgba[3] == 255 {
                if ((i % 640) as f64 + 0.5 - expected).abs() > 25.0 || !(156..204).contains(&(i / 640)) {
                    return Err(format!("misplaced square at GIF frame {index}").into());
                }
                red += 1;
            }
        }
        if red < 46 * 48 {
            return Err(format!("missing square at GIF frame {index}").into());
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
            let mut encoder = gif::Encoder::new(&mut bytes, 640, 360, &[0, 0, 0, 255, 0, 0])?;
            for (i, &delay) in delays.iter().enumerate() {
                let left = if frozen { 8 } else { 8 + (i * 544 + 60) / 120 };
                let mut pixels = vec![0; 640 * 360];
                for row in pixels.chunks_exact_mut(640).skip(156).take(48) {
                    row[left..left + 48].fill(1);
                }
                encoder.write_frame(&gif::Frame { width: 640, height: 360, delay, buffer: pixels.into(), ..Default::default() })?;
            }
        }
        Ok(bytes)
    }

    #[test]
    fn rejects_missing_extra_or_retimed_frames_even_with_same_duration() -> Result<(), Box<dyn Error>> {
        verify(&fixture(&[8, 9, 8], false)?, 3, 576)?;
        assert!(verify(&fixture(&[8, 9, 8], true)?, 3, 576).is_err());
        for delays in [&[8, 9][..], &[8, 9, 8, 8], &[9, 8, 8]] {
            assert!(verify(&fixture(delays, false)?, 3, 576).is_err());
        }
        Ok(())
    }
}
