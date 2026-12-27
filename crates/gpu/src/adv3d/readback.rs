//! Native colour and depth share one mapping when both fit the staging
//! budget. Decode straight into the final vectors while the view is live.

use effectcraft_raster::Image;

use super::{BIG, Enc, GpuImage, Target, half_to_f32};
use crate::context::STAGING_BUDGET;
use crate::readback::Layout;

fn pair_size(first: u64, second: u64, limit: u64) -> Option<u64> {
    first.checked_add(second).filter(|&size| size <= limit.min(STAGING_BUDGET))
}

/// Resolved depth is a tight storage buffer, one f32 per RGBA32F pixel.
/// Its allocation can include a minimum-size tail even on a one-pixel run.
pub(super) fn resolved(e: &mut Enc, img: &GpuImage, depth: &wgpu::Buffer) -> Option<(Image, Vec<f32>)> {
    let (width, height) = (img.width, img.height);
    let rect = [0, 0, width, height];
    let c = e.download_layout(img, rect)?;
    let depth_len = c.len / 4;
    let depth_size = depth_len as u64;
    if depth_size > depth.size() {
        return None;
    }
    let read_depth = |bytes: &[u8]| {
        pixels(bytes, c.row as usize / 4, width, height, |word| {
            let z = f32::from_le_bytes(*word);
            if z >= BIG * 0.5 { f32::INFINITY } else { z }
        })
    };
    let Some(size) = pair_size(c.size, depth_size, e.g.device.limits().max_buffer_size) else {
        let image = e.download(img)?;
        let z = e.read_staged(depth_size, depth_len, 1, |enc, buf| enc.copy_buffer_to_buffer(depth, 0, buf, 0, depth_size), read_depth)?;
        return Some((image, z));
    };
    let result = e.read_staged(
        size,
        c.len.checked_add(depth_len)?,
        2,
        |enc, buf| {
            c.copy_texture(enc, &img.texture, rect, buf, 0);
            enc.copy_buffer_to_buffer(depth, 0, buf, c.size, depth_size);
        },
        |view| {
            let (cb, zb) = view.split_at_checked(c.size as usize).ok_or("short resolved colour map")?;
            let data = crate::readback::rows(cb, c.row as usize, c.stride as usize, height as usize)?;
            Ok((Image { width, height, data }, read_depth(zb)?))
        },
    )?;
    e.g.transfers.float_downloaded(&c);
    Some(result)
}

pub(super) fn raster(e: &mut Enc, color: &wgpu::Texture, depth: &wgpu::Texture, w: u32, h: u32) -> Option<Target> {
    let limit = e.g.device.limits().max_buffer_size;
    let c = Layout::new(w, h, 8, limit).ok()?;
    let z = Layout::new(w, h, 4, limit).ok()?;
    let Some(size) = pair_size(c.size, z.size, limit) else {
        // Legal individual textures need not fit a single staging buffer.
        let cb = e.read_texture(color, w, h, 8)?;
        let zb = e.read_texture(depth, w, h, 4)?;
        return tight(w, h, &cb, &zb);
    };
    let rect = [0, 0, w, h];
    e.read_staged(
        size,
        c.len.checked_add(z.len)?,
        2,
        |enc, buf| {
            c.copy_texture(enc, color, rect, buf, 0);
            // The complete pitched colour span ends on a copy-row boundary.
            z.copy_texture(enc, depth, rect, buf, c.size);
        },
        |view| {
            let (cb, zb) = view.split_at_checked(c.size as usize).ok_or("short raster colour map")?;
            decode(w, h, cb, c.stride as usize, zb, z.stride as usize)
        },
    )
}

/// Deferred completions and the oversized fallback already own tight rows.
pub(super) fn tight(w: u32, h: u32, cb: &[u8], zb: &[u8]) -> Option<Target> {
    decode(w, h, cb, w.checked_mul(8)? as usize, zb, w.checked_mul(4)? as usize).ok()
}

fn decode(width: u32, height: u32, cb: &[u8], color_pitch: usize, zb: &[u8], depth_pitch: usize) -> Result<Target, String> {
    let color = pixels(cb, color_pitch, width, height, |c: &[u8; 8]| {
        [0, 1, 2, 3].map(|k| half_to_f32(u16::from_le_bytes([c[2 * k], c[2 * k + 1]])))
    })?;
    let depth = pixels(zb, depth_pitch, width, height, |c| {
        let z = f32::from_le_bytes(*c);
        if z < 0.0 { f32::INFINITY } else { z }
    })?;
    Ok(Target { width, height, color, depth })
}

fn pixels<const N: usize, T>(view: &[u8], pitch: usize, w: u32, h: u32, convert: impl Fn(&[u8; N]) -> T) -> Result<Vec<T>, String> {
    let (w, h) = (w as usize, h as usize);
    let row = w.checked_mul(N).ok_or("3D readback row overflow")?;
    if row == 0 || h == 0 || row > pitch || pitch.checked_mul(h) != Some(view.len()) {
        return Err("invalid 3D readback span".into());
    }
    let mut out = Vec::new();
    out.try_reserve_exact(w * h).map_err(|e| format!("allocating 3D readback: {e}"))?;
    for line in view.chunks_exact(pitch) {
        out.extend(line[..row].as_chunks::<N>().0.iter().map(&convert));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolved_pairs_pitched_float_pixels_with_only_the_active_depth_words() {
        let Some(g) = crate::tests::gpu() else { return };
        let ctx = g.context();
        for (w, h) in [(1, 1), (37, 3)] {
            let mut image = Image::new(w, h);
            let mut bytes = Vec::new();
            let mut expected = Vec::new();
            for (i, pixel) in image.data.iter_mut().enumerate() {
                *pixel = [i as f32, 0.25, -0.5, 0.75];
                let z = if i % 3 == 0 { BIG } else { i as f32 - 2.0 };
                bytes.extend_from_slice(&z.to_le_bytes());
                expected.push(if i % 3 == 0 { f32::INFINITY } else { z });
            }
            bytes.resize(bytes.len().max(16), 0xff);
            let src = ctx.upload_image(&image).unwrap();
            let depth = ctx.buffer_init(None, &bytes, wgpu::BufferUsages::COPY_SRC);
            let mut enc = Enc::new(ctx);
            let before = ctx.transfer_stats();
            assert!(enc.without_downloads(|e| resolved(e, &src, &depth)).is_none());
            let (actual, z) = resolved(&mut enc, &src, &depth).unwrap();
            assert_eq!(actual, image);
            assert_eq!(z, expected);
            let after = ctx.transfer_stats();
            let layout = Layout::new(w, h, 16, u64::MAX).unwrap();
            assert_eq!(after.readbacks - before.readbacks, 1);
            assert_eq!(after.readback_bytes - before.readback_bytes, layout.len as u64 + u64::from(w * h) * 4);
            assert_eq!(after.float_payload - before.float_payload, layout.len as u64);
            assert_eq!(after.float_map_bytes - before.float_map_bytes, layout.size);
        }
    }

    #[test]
    fn short_depth_buffer_declines_before_downloading_colour() {
        let Some(g) = crate::tests::gpu() else { return };
        let ctx = g.context();
        let src = ctx.upload_image(&Image::new(3, 2)).unwrap();
        let short = ctx.buffer_init(None, &[0; 20], wgpu::BufferUsages::COPY_SRC);
        let before = ctx.transfer_stats();
        assert!(resolved(&mut Enc::new(ctx), &src, &short).is_none());
        assert_eq!(ctx.transfer_stats(), before);
        assert!(ctx.check_health().is_ok());
    }

    #[test]
    fn raster_ignores_independent_pitch_padding_and_rejects_truncated_depth() {
        let (w, h) = (37u32, 3u32);
        let c = Layout::new(w, h, 8, u64::MAX).unwrap();
        let z = Layout::new(w, h, 4, u64::MAX).unwrap();
        let mut cb = vec![0xff; c.size as usize];
        let mut zb = vec![0xff; z.size as usize];
        for y in 0..h as usize {
            for x in 0..w as usize {
                let i = y * c.stride as usize + x * 8;
                let j = y * z.stride as usize + x * 4;
                let channel = (x + y) % 4;
                cb[i..i + 8].fill(0);
                cb[i + channel * 2..i + channel * 2 + 2].copy_from_slice(&0x3c00u16.to_le_bytes());
                zb[j..j + 4].copy_from_slice(&(x as f32 - y as f32).to_le_bytes());
            }
        }
        let read = |depth: &[u8]| decode(w, h, &cb, c.stride as usize, depth, z.stride as usize);
        let frame = read(&zb).unwrap();
        for (i, (color, depth)) in frame.color.iter().zip(&frame.depth).enumerate() {
            let (x, y) = (i % w as usize, i / w as usize);
            assert_eq!(color[(x + y) % 4], 1.0);
            assert_eq!(*depth, if x < y { f32::INFINITY } else { (x - y) as f32 });
        }
        assert!(read(&zb[..zb.len() - 1]).is_err());
        assert!(tight(w, h, &cb, &zb).is_none());
        assert!(pair_size(c.size, z.size, c.size + z.size - 1).is_none());
        assert!(pair_size(c.size, z.size, c.size + z.size).is_some());
    }
}
