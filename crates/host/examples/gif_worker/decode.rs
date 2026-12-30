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

    // Tiny patches on the trial's logical screen keep the timing fixture cheap.
    fn fixture(delays: &[u16]) -> Result<Vec<u8>, Box<dyn Error>> {
        let mut bytes = Vec::new();
        {
            let mut encoder = gif::Encoder::new(&mut bytes, 640, 360, &[0, 0, 0, 255, 0, 0])?;
            for &delay in delays {
                encoder.write_frame(&gif::Frame { width: 1, height: 1, delay, buffer: vec![1].into(), ..Default::default() })?;
            }
        }
        Ok(bytes)
    }

    #[test]
    fn rejects_missing_extra_or_retimed_frames_even_with_same_duration() -> Result<(), Box<dyn Error>> {
        verify(&fixture(&[8, 9, 8])?, 3)?;
        for delays in [&[8, 9][..], &[8, 9, 8, 8], &[9, 8, 8]] {
            assert!(verify(&fixture(delays)?, 3).is_err());
        }
        Ok(())
    }
}
