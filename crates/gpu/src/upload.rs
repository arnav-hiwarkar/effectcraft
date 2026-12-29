//! Footage uploads (#3333): each decoded footage picture uploads once and its texture is shared
//! by every layer and effect input that shows it ([`Pictures`]), and large uploads copy through
//! staging buffers that are kept mapped and reused ([`Staging`]) instead of one that
//! `Queue::write_texture` allocates and frees per upload.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError, Weak};

use effectcraft_color::{ColorSpace, Conversion};
use effectcraft_raster::Image;
use effectcraft_render::disk_cache::Frame8;

use crate::context::{Enc, GpuContext, GpuImage};

/// Bytes of picture textures kept after their frame (a sequence's next frame takes the oldest
/// one's texture back from the pool), at most a quarter of the context's upload budget. The
/// newest picture is always kept, whatever its size.
pub(crate) const PICTURE_BUDGET: usize = 256 << 20;

/// Uploads from this size go through [`Staging`]; smaller ones through `Queue::write_texture`.
const STAGING_MIN: u64 = 1 << 20;

/// Bytes of staging buffers that may exist at once (mapped and ready, or in flight).
const STAGING_BUDGET: u64 = 192 << 20;

impl GpuContext {
    /// Raw UNORM samples must go through the 8 bpc quantizer before any
    /// mixing, either explicitly or inside the movie packer.
    pub(crate) fn upload_movie_texture(&self, frame: &Frame8) -> Option<GpuImage> {
        let (width, height) = (frame.width, frame.height);
        let row = width.checked_mul(4)?;
        if !self.fits(width, height) || (row as usize).checked_mul(height as usize)? != frame.rgba.len() || !self.has_kernel("quantize") {
            return None;
        }
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("decoded movie levels"),
            size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        self.write_texture(&texture, &frame.rgba, row);
        self.transfers.count(true, frame.rgba.len());
        Some(GpuImage::new(texture, width, height))
    }
}

impl Enc<'_> {
    /// An earlier draw of this exact picture can also feed the movie
    /// packer. Its expansion is already recorded in this encoder.
    pub(crate) fn cached_levels(&self, frame: &Arc<effectcraft_render::disk_cache::Frame8>) -> Option<GpuImage> {
        let (key, texture) = self.byte_source.as_ref()?;
        Arc::ptr_eq(&key.upgrade()?, frame).then(|| texture.clone())
    }

    /// Upload the media pool's premultiplied levels without materialising
    /// an RGBA32F frame on the host. The existing 8 bpc shader recovers
    /// integer codes from UNORM and multiplies by the same rounded reciprocal
    /// as expand_u8. An sRGB texture would decode the colour a second time.
    pub(crate) fn upload_levels(&mut self, frame: &Arc<effectcraft_render::disk_cache::Frame8>) -> Option<GpuImage> {
        if let Some(texture) = self.cached_levels(frame) {
            return Some(texture);
        }
        self.byte_source = None;
        let levels = self.g.upload_movie_texture(frame)?;
        let img = crate::ops::quantize(self, &levels, 255.0);
        // A private source cannot be requested again. Bound the one retained
        // texture as for shared float pictures, charging its expanded size.
        if Arc::strong_count(frame) > 1 && frame.rgba.len().saturating_mul(4) <= PICTURE_BUDGET.min(self.g.upload_budget() / 4) {
            self.byte_source = Some((Arc::downgrade(frame), img.clone()));
        }
        Some(img)
    }
}

struct Picture {
    img: Weak<Image>,
    tex: GpuImage,
    bytes: usize,
    last_use: u64,
}

/// The exact operations applied to the decoded pixels. Keep the float bits of the matrix and of
/// the HLG tone map (its weights and exponent) so different conversions of the same frame have
/// separate cache entries.
#[derive(Clone, Copy, Eq, Hash, PartialEq)]
struct PictureConversion {
    decode: Option<ColorSpace>,
    hlg_ootf: Option<([u32; 3], u32)>,
    matrix: Option<[[u32; 3]; 3]>,
    encode: Option<ColorSpace>,
}

impl From<Conversion> for PictureConversion {
    fn from(Conversion { decode, hlg_ootf, matrix, encode }: Conversion) -> Self {
        Self {
            decode,
            hlg_ootf: hlg_ootf.map(|o| (o.weights().map(f32::to_bits), o.exponent().to_bits())),
            matrix: matrix.map(|m| m.map(|row| row.map(f32::to_bits))),
            encode,
        }
    }
}

type PictureKey = (usize, Option<PictureConversion>);

fn picture_key(img: &Arc<Image>, conversion: Option<Conversion>) -> PictureKey {
    (Arc::as_ptr(img) as usize, conversion.map(PictureConversion::from))
}

/// Uploaded footage pictures by decoded frame identity (its `Arc`) and colour conversion. The
/// source serves one `Arc` per (file, frame, size, colour curve) while it keeps the frame, and
/// a new one when the file changed, so the same `Arc` means the same pixels. The `Weak` keeps
/// the allocation, so a key cannot be reused by another picture while its entry exists.
#[derive(Default)]
pub(crate) struct Pictures {
    map: HashMap<PictureKey, Picture>,
    /// One immutable queue upload for a held movie tail. Float pictures
    /// have priority over this slot and their byte total excludes it.
    movie: Option<(Weak<Frame8>, GpuImage)>,
    bytes: usize,
    clock: u64,
}

impl Pictures {
    pub(crate) fn movie(&mut self, frame: &Arc<Frame8>) -> Option<GpuImage> {
        let (key, image) = self.movie.as_ref()?;
        if key.upgrade().is_some_and(|held| Arc::ptr_eq(&held, frame)) {
            return Some(image.clone());
        }
        // Give back the previous slot before allocating a replacement.
        self.movie = None;
        None
    }

    pub(crate) fn keep_movie(&mut self, frame: &Arc<Frame8>, image: &GpuImage, budget: usize) {
        self.movie = (Arc::strong_count(frame) > 1 && frame.rgba.len() <= budget.saturating_sub(self.bytes)).then(|| (Arc::downgrade(frame), image.clone()));
    }

    /// The texture of `img` in the requested colour space if it is still kept.
    pub(crate) fn get(&mut self, img: &Arc<Image>, conversion: Option<Conversion>) -> Option<GpuImage> {
        self.clock += 1;
        let now = self.clock;
        let e = self.map.get_mut(&picture_key(img, conversion))?;
        if !e.img.upgrade().is_some_and(|i| Arc::ptr_eq(&i, img)) {
            return None;
        }
        e.last_use = now;
        Some(e.tex.clone())
    }

    /// Keep `tex`, the upload of `img` after applying `conversion`. Freed source pictures go at once
    /// (nothing can ask for them again), then the least recently used over [`PICTURE_BUDGET`],
    /// never `img` itself. A dropped texture goes back to the pool once no open encoder can
    /// still read it.
    pub(crate) fn insert(&mut self, img: &Arc<Image>, conversion: Option<Conversion>, tex: GpuImage, budget: usize) {
        let key = picture_key(img, conversion);
        let bytes = img.data.len().saturating_mul(16);
        self.clock += 1;
        let entry = Picture { img: Arc::downgrade(img), tex, bytes, last_use: self.clock };
        if let Some(old) = self.map.insert(key, entry) {
            self.bytes = self.bytes.saturating_sub(old.bytes);
        }
        self.bytes = self.bytes.saturating_add(bytes);
        let dead: Vec<_> = self.map.iter().filter(|(_, e)| e.img.strong_count() == 0).map(|(k, _)| *k).collect();
        for k in dead {
            if let Some(e) = self.map.remove(&k) {
                self.bytes = self.bytes.saturating_sub(e.bytes);
            }
        }
        while self.bytes > budget {
            let Some(k) = self.map.iter().filter(|(k, _)| **k != key).min_by_key(|(_, e)| e.last_use).map(|(k, _)| *k) else { break };
            if let Some(e) = self.map.remove(&k) {
                self.bytes = self.bytes.saturating_sub(e.bytes);
            }
        }
        self.trim_movie(budget);
    }

    pub(crate) fn trim_movie(&mut self, budget: usize) {
        if let Some((key, _)) = &self.movie
            && key.upgrade().is_none_or(|frame| frame.rgba.len() > budget.saturating_sub(self.bytes))
        {
            self.movie = None;
        }
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.map.len() + usize::from(self.movie.is_some())
    }

    pub(crate) fn clear(&mut self) {
        self.map.clear();
        self.movie = None;
        self.bytes = 0;
    }
}

/// Per-context counters for EFFECTCRAFT_GPU_UPLOAD_PLAN=1. Only reusable upload buffers
/// are reserved. Queue writes include small uploads and cold misses, and may overlap a
/// reservation. Their driver-owned staging is outside this budget.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UploadPlanStats {
    pub compound_declines: u64,
    pub reservations: u64,
    pub reservation_declines: u64,
    pub queue_writes: u64,
    /// Ready, mapping or in flight, including retired generations.
    pub reserved_bytes: u64,
    pub peak_reserved_bytes: u64,
    /// Subset still awaiting completion after a purge.
    pub retired_bytes: u64,
}

#[derive(Default)]
struct StagingState {
    /// Buffers mapped for writing and not in use, each mapped whole.
    ready: Vec<wgpu::Buffer>,
    stats: UploadPlanStats,
    /// Raised by [`Staging::clear`]: a buffer of an earlier generation is dropped when its
    /// mapping completes.
    generation: u64,
    /// Uploads copied through a staging buffer (diagnostics, tests).
    copies: u64,
}

impl StagingState {
    fn reserve(&mut self, need: u64, limits: Option<&wgpu::Limits>) -> bool {
        if limits.is_some_and(|l| need > l.max_buffer_size || need > STAGING_BUDGET) {
            self.stats.reservation_declines += 1;
            return false;
        }
        // Ready buffers too small for this upload can make room. Never wait for a callback.
        while self.stats.reserved_bytes.saturating_add(need) > STAGING_BUDGET {
            let Some(b) = self.ready.pop() else {
                if limits.is_some() {
                    self.stats.reservation_declines += 1;
                }
                return false;
            };
            self.stats.reserved_bytes = self.stats.reserved_bytes.saturating_sub(b.size());
        }
        self.stats.reserved_bytes += need;
        if limits.is_some() {
            self.stats.reservations += 1;
            self.stats.peak_reserved_bytes = self.stats.peak_reserved_bytes.max(self.stats.reserved_bytes);
        }
        true
    }

    fn release(&mut self, generation: u64, size: u64) {
        if self.generation != generation {
            if self.stats.retired_bytes == 0 {
                return; // Planning off: clear already forgot this generation.
            }
            self.stats.retired_bytes = self.stats.retired_bytes.saturating_sub(size);
        }
        self.stats.reserved_bytes = self.stats.reserved_bytes.saturating_sub(size);
    }
}

/// Reused upload staging buffers (`MAP_WRITE | COPY_SRC`). A buffer is written while mapped,
/// unmapped, copied into the texture by a command buffer submitted at once, and mapped again
/// when that submission is done (`CommandEncoder::map_buffer_on_submit`; the callback runs when
/// the device is polled, as every frame does). A new buffer is mapped asynchronously too (never
/// `mapped_at_creation`, which fails hard on drivers that report a failed allocation as an
/// internal error, #591), so the upload that made it, and any upload while no ready buffer fits
/// or the budget is spent, goes through `Queue::write_texture` instead.
#[derive(Default)]
pub(crate) struct Staging {
    /// Device limits captured once when upload planning is enabled.
    pub(crate) limits: Option<wgpu::Limits>,
    state: Arc<Mutex<StagingState>>,
}

/// `bytes_per_row` of a staging copy: rows padded to `COPY_BYTES_PER_ROW_ALIGNMENT`.
pub(crate) fn padded_row(bytes_per_row: u32) -> u64 {
    let row = u64::from(bytes_per_row);
    let a = u64::from(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
    row.div_ceil(a) * a
}

impl Staging {
    pub(crate) fn new(limits: Option<wgpu::Limits>) -> Self {
        Self { limits, ..Default::default() }
    }

    pub(crate) fn stats(&self) -> Option<UploadPlanStats> {
        self.limits.is_some().then(|| self.lock().stats)
    }

    pub(crate) fn decline_compound(&self) {
        self.lock().stats.compound_declines += 1;
    }

    pub(crate) fn queue_write(&self) {
        if self.limits.is_some() {
            self.lock().stats.queue_writes += 1;
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, StagingState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Bytes of staging buffers that exist (see [`STAGING_BUDGET`]).
    pub(crate) fn bytes(&self) -> u64 {
        self.lock().stats.reserved_bytes
    }

    /// Uploads copied through a staging buffer so far.
    #[cfg(test)]
    pub(crate) fn copies(&self) -> u64 {
        self.lock().copies
    }

    /// Forget every staging buffer (after a failed frame, #1319): those in flight are dropped
    /// when their mapping completes.
    pub(crate) fn clear(&self) {
        let mut s = self.lock();
        // A checkout may even be between reserve and map_async. Reclaim only ready
        // buffers here. Each outstanding generation releases its own bytes exactly once.
        let retained = if self.limits.is_some() { s.stats.reserved_bytes - s.ready.iter().map(wgpu::Buffer::size).sum::<u64>() } else { 0 };
        s.ready.clear();
        s.stats.reserved_bytes = retained;
        s.stats.retired_bytes = retained;
        s.generation = s.generation.wrapping_add(1);
    }

    /// The callback of a write mapping of `buffer`: once mapped it is ready for the next
    /// upload only if it still belongs to the current generation.
    fn on_mapped(&self, buffer: &wgpu::Buffer, generation: u64) -> impl FnOnce(Result<(), wgpu::BufferAsyncError>) + wgpu::WasmNotSend + 'static {
        let state = Arc::downgrade(&self.state);
        let buffer = buffer.clone();
        move |res: Result<(), wgpu::BufferAsyncError>| {
            let Some(state) = state.upgrade() else { return };
            let mut s = state.lock().unwrap_or_else(PoisonError::into_inner);
            if s.generation == generation && res.is_ok() {
                s.ready.push(buffer);
            } else {
                s.release(generation, buffer.size());
            }
        }
    }

    /// Copy tightly packed rows into `texture` through a ready staging buffer, recorded and
    /// submitted at once: before anything an open encoder records later, as
    /// `Queue::write_texture` would. `false`: not done (small, no ready buffer fits, or the
    /// mapping failed); the caller writes it through the queue. Starts mapping a new buffer for
    /// later uploads when none fits and the budget allows.
    pub(crate) fn write(&self, device: &wgpu::Device, queue: &wgpu::Queue, texture: &wgpu::Texture, src: &[u8], bytes_per_row: u32) -> bool {
        let h = texture.height();
        let row = bytes_per_row as usize;
        let stride = padded_row(bytes_per_row);
        let (Some(need), Ok(stride32)) = (stride.checked_mul(u64::from(h)), u32::try_from(stride)) else { return false };
        if need < STAGING_MIN || row.checked_mul(h as usize) != Some(src.len()) {
            return false;
        }
        let (buffer, generation) = {
            let mut s = self.lock();
            let generation = s.generation;
            // The smallest ready buffer that holds it.
            let best = s.ready.iter().enumerate().filter(|(_, b)| b.size() >= need).min_by_key(|(_, b)| b.size()).map(|(i, _)| i);
            match best {
                Some(i) => (Some(s.ready.swap_remove(i)), generation),
                None => {
                    if s.reserve(need, self.limits.as_ref()) {
                        drop(s);
                        let b = device.create_buffer(&wgpu::BufferDescriptor {
                            label: Some("upload staging"),
                            size: need,
                            usage: wgpu::BufferUsages::MAP_WRITE | wgpu::BufferUsages::COPY_SRC,
                            mapped_at_creation: false,
                        });
                        let done = self.on_mapped(&b, generation);
                        b.map_async(wgpu::MapMode::Write, .., done);
                    }
                    (None, generation)
                }
            }
        };
        let Some(buffer) = buffer else { return false };
        self.lock().copies += 1;
        {
            let Ok(mut view) = buffer.get_mapped_range_mut(..need) else {
                // Not mapped after all: give it up (its bytes too).
                self.lock().release(generation, buffer.size());
                return false;
            };
            let stride = stride as usize;
            if stride == row {
                view.slice(..src.len()).copy_from_slice(src);
            } else {
                for (y, line) in src.chunks_exact(row).enumerate() {
                    let at = y * stride;
                    view.slice(at..at + row).copy_from_slice(line);
                }
            }
        }
        buffer.unmap();
        let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("upload") });
        enc.copy_buffer_to_texture(
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(stride32), rows_per_image: Some(h) },
            },
            wgpu::TexelCopyTextureInfo { texture, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            texture.size(),
        );
        let done = self.on_mapped(&buffer, generation);
        enc.map_buffer_on_submit(&buffer, wgpu::MapMode::Write, .., done);
        queue.submit([enc.finish()]);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::{STAGING_BUDGET, Staging, padded_row};

    #[test]
    fn staging_purges_keep_pending_reservations_until_each_callback_retires() {
        let staging = Staging::new(Some(wgpu::Limits::default()));
        let first = STAGING_BUDGET * 2 / 3;
        let second = STAGING_BUDGET - first;
        let reserve = |size| {
            let mut state = staging.lock();
            state.reserve(size, staging.limits.as_ref()).then_some(state.generation)
        };
        let a = reserve(first).unwrap();
        staging.clear();
        assert!(reserve(first).is_none());
        let b = reserve(second).unwrap();
        staging.clear();
        let full = staging.stats().unwrap();
        assert_eq!(full.retired_bytes, first + second);
        assert_eq!(full.peak_reserved_bytes, full.retired_bytes);
        assert!(full.reservation_declines > 0);

        // A newer callback can retire first. Its replacement must survive the old callback.
        staging.lock().release(b, second);
        let c = reserve(second).unwrap();
        staging.lock().release(a, first);
        let remaining = staging.stats().unwrap();
        assert_eq!(remaining.reserved_bytes, second);
        assert_eq!(remaining.retired_bytes, 0);
        assert!(remaining.reservations > full.reservations);
        staging.lock().release(c, second);
        assert_eq!(staging.bytes(), 0);
    }

    #[test]
    fn staging_rejects_a_buffer_larger_than_the_device_allows() {
        let limits = wgpu::Limits { max_buffer_size: STAGING_BUDGET / 2, ..Default::default() };
        let mut state = super::StagingState::default();
        assert!(!state.reserve(limits.max_buffer_size + 1, Some(&limits)));
        assert!(state.reserve(limits.max_buffer_size, Some(&limits)));
        assert_eq!(state.stats.reserved_bytes, limits.max_buffer_size);
    }

    #[test]
    fn staging_without_planning_forgets_purged_buffers_immediately() {
        let staging = Staging::new(None);
        let mut state = staging.lock();
        assert!(state.reserve(STAGING_BUDGET, staging.limits.as_ref()));
        let stale = state.generation;
        drop(state);
        staging.clear();
        let mut state = staging.lock();
        assert!(state.reserve(STAGING_BUDGET, staging.limits.as_ref()));
        state.release(stale, STAGING_BUDGET);
        assert!(!state.reserve(1, staging.limits.as_ref()));
    }

    #[test]
    fn staging_rows_are_padded_to_the_copy_alignment() {
        assert_eq!(padded_row(1920 * 16), 30720);
        assert_eq!(padded_row(97 * 16), 1792);
        assert_eq!(padded_row(16 * 16), 256);
        assert_eq!(padded_row(16), 256);
    }
}
