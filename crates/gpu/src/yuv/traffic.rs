//! Logical traffic at the GPU movie boundary. Count submitted commands even
//! when the caller subsequently abandons the map. A failed submission or a
//! driver-internal copy cannot be inferred from a successful host read.

use std::sync::PoisonError;

use super::YuvPipe;

/// A producer path on one GPU context. A map is an address span. Staging
/// and host copy payloads count one side each, even for partial updates.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PackedPathTraffic {
    pub frames: u64,
    pub pixels: u64,
    pub texture_reads: u64,
    pub storage_writes: u64,
    pub staging_payload: u64,
    pub map_bytes: u64,
    pub host_payload: u64,
}

impl PackedPathTraffic {
    /// Logical bytes read and written by explicit copies. Never add map spans.
    pub fn copy_bytes(&self) -> u128 {
        2 * (u128::from(self.staging_payload) + u128::from(self.host_payload))
    }

    pub fn bytes_per_pixel(&self) -> Option<f64> {
        let bytes = u128::from(self.texture_reads) + u128::from(self.storage_writes) + self.copy_bytes();
        (self.pixels != 0).then_some(bytes as f64 / self.pixels as f64)
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) enum Path {
    Planar,
    ResizedPlanar,
    #[cfg(not(target_arch = "wasm32"))]
    Surface,
    #[cfg(not(target_arch = "wasm32"))]
    TemporarySurface,
    #[cfg(not(target_arch = "wasm32"))]
    DeviceSurface,
    Rgba,
    Vp9Alpha,
    Master422,
    Master444,
}

/// Cumulative byte counts for packed movie conversions on one context.
/// Command bytes reflect submitted work, not measured memory bus traffic.
/// Excludes local compute consumers, driver internals and downstream encoders.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PackedTraffic {
    pub submissions: u64,
    /// Full output pixels of submitted frames, including their clean regions.
    pub submitted_pixels: u64,
    /// Pixels reused without a packing dispatch or staging copy.
    pub held_pixels: u64,
    /// Logical bytes from BGRA8, RGBA8 or RGBA32F taps including repeated mean-colour edges and transparent filter taps.
    /// Counts each filter contribution even when neighbouring samples reuse a loaded texel.
    pub texture_reads: u64,
    /// Includes padding and any intermediate BGRA render attachment writes.
    pub storage_writes: u64,
    pub padding: u64,
    /// Explicit storage-to-staging copy, each direction separately.
    pub staging_reads: u64,
    pub staging_writes: u64,
    /// Address range requested for mapping, including abandoned maps.
    /// Do not count this as another copy.
    pub map_bytes: u64,
    /// Maps queued, including holds and maps abandoned before consumption.
    pub map_requests: u64,
    /// Mapped views reached by the host copier or surface lease consumer.
    pub acquired_views: u64,
    /// Summed consumer time from asking for a queued view to obtaining it.
    /// Includes polling and view creation, excludes earlier overlap and host copying.
    pub view_wait_ns: u64,
    /// Active bytes read from the mapping and written into owned host planes.
    pub host_reads: u64,
    pub host_writes: u64,
    /// Summed elapsed time allocating and copying owned planes. Excludes
    /// waiting for the map and can overlap other frames or downstream work.
    pub host_copy_ns: u64,
    /// Completed tight mappings handed to the consumer. No owned host
    /// plane copy. A held picture may be submitted more than once.
    pub leased_bytes: u64,
    pub leased_frames: u64,
    /// Completed semiplanar copies from temporary slots. These bytes
    /// are already included in both host_reads and host_writes.
    pub copied_surface_bytes: u64,
    pub copied_surface_frames: u64,
    /// Disjoint subsets of the totals. The requested route includes
    /// abandoned maps, even when no picture reaches the encoder.
    pub planar: PackedPathTraffic,
    pub resized_planar: PackedPathTraffic,
    pub surface: PackedPathTraffic,
    pub temporary_surface: PackedPathTraffic,
    /// Same-device semiplanar producer only, including abandoned tickets.
    pub device_surface: PackedPathTraffic,
    pub rgba: PackedPathTraffic,
    pub vp9_alpha: PackedPathTraffic,
    pub master_422: PackedPathTraffic,
    pub master_444: PackedPathTraffic,
}

impl PackedTraffic {
    fn path(&mut self, path: Path) -> &mut PackedPathTraffic {
        match path {
            Path::Planar => &mut self.planar,
            Path::ResizedPlanar => &mut self.resized_planar,
            #[cfg(not(target_arch = "wasm32"))]
            Path::Surface => &mut self.surface,
            #[cfg(not(target_arch = "wasm32"))]
            Path::TemporarySurface => &mut self.temporary_surface,
            #[cfg(not(target_arch = "wasm32"))]
            Path::DeviceSurface => &mut self.device_surface,
            Path::Rgba => &mut self.rgba,
            Path::Vp9Alpha => &mut self.vp9_alpha,
            Path::Master422 => &mut self.master_422,
            Path::Master444 => &mut self.master_444,
        }
    }

    fn acquired(&mut self, wait: std::time::Duration) {
        self.acquired_views = self.acquired_views.saturating_add(1);
        self.view_wait_ns = self.view_wait_ns.saturating_add(u64::try_from(wait.as_nanos()).unwrap_or(u64::MAX));
    }

    /// Explicit copy traffic on the producer side only. Count both ends
    /// of each copy. A map or lease is an address range, never a copy.
    pub fn copy_bytes(&self) -> u128 {
        [self.staging_reads, self.staging_writes, self.host_reads, self.host_writes].into_iter().map(u128::from).sum()
    }

    /// From final RGBA texture loads through packed output delivery.
    /// The denominator includes abandoned submissions. Excludes helper I/O.
    pub fn bytes_per_pixel(&self) -> Option<f64> {
        let bytes = u128::from(self.texture_reads) + u128::from(self.storage_writes) + self.copy_bytes();
        let pixels = u128::from(self.submitted_pixels) + u128::from(self.held_pixels);
        (pixels != 0).then_some(bytes as f64 / pixels as f64)
    }
}

impl crate::GpuContext {
    /// A snapshot across all jobs using this context. Does not create a pipe.
    pub fn packed_movie_traffic(&self) -> PackedTraffic {
        self.yuv.get().and_then(|p| p.as_ref().ok()).map_or_else(PackedTraffic::default, |p| *p.traffic.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

impl YuvPipe {
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn device_packed(&self, layout: super::Layout, bytes: u64, extra: Option<&super::Composite>) {
        let pixels = u64::from(layout.w) * u64::from(layout.h);
        let reads = extra.map_or(pixels * 16, super::Composite::read_bytes);
        self.submitted(Path::DeviceSurface, bytes, bytes, reads, pixels, 0);
    }

    pub(super) fn submitted(&self, path: Path, size: u64, active: u64, read_bytes: u64, pixels: u64, staged: u64) {
        let mut t = self.traffic.lock().unwrap_or_else(PoisonError::into_inner);
        t.submissions = t.submissions.saturating_add(1);
        t.submitted_pixels = t.submitted_pixels.saturating_add(pixels);
        t.texture_reads = t.texture_reads.saturating_add(read_bytes);
        t.storage_writes = t.storage_writes.saturating_add(size);
        t.padding = t.padding.saturating_add(size - active);
        t.staging_reads = t.staging_reads.saturating_add(staged);
        t.staging_writes = t.staging_writes.saturating_add(staged);
        let route = t.path(path);
        route.frames = route.frames.saturating_add(1);
        route.pixels = route.pixels.saturating_add(pixels);
        route.texture_reads = route.texture_reads.saturating_add(read_bytes);
        route.storage_writes = route.storage_writes.saturating_add(size);
        route.staging_payload = route.staging_payload.saturating_add(staged);
    }

    pub(super) fn held(&self, path: Path, pixels: u64) {
        let mut t = self.traffic.lock().unwrap_or_else(PoisonError::into_inner);
        t.held_pixels = t.held_pixels.saturating_add(pixels);
        let route = t.path(path);
        route.frames = route.frames.saturating_add(1);
        route.pixels = route.pixels.saturating_add(pixels);
    }

    pub(super) fn map_requested(&self, path: Path, size: u64) {
        let mut t = self.traffic.lock().unwrap_or_else(PoisonError::into_inner);
        t.map_requests = t.map_requests.saturating_add(1);
        t.map_bytes = t.map_bytes.saturating_add(size);
        let route = t.path(path);
        route.map_bytes = route.map_bytes.saturating_add(size);
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn leased(&self, size: u64, wait: std::time::Duration) {
        let mut t = self.traffic.lock().unwrap_or_else(PoisonError::into_inner);
        t.leased_bytes = t.leased_bytes.saturating_add(size);
        t.acquired(wait);
        t.leased_frames = t.leased_frames.saturating_add(1);
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn copied_surface(&self, size: u64) {
        let mut t = self.traffic.lock().unwrap_or_else(PoisonError::into_inner);
        t.copied_surface_bytes = t.copied_surface_bytes.saturating_add(size);
        t.copied_surface_frames = t.copied_surface_frames.saturating_add(1);
    }

    pub(super) fn copied(&self, path: Path, size: u64, elapsed: std::time::Duration, wait: std::time::Duration) {
        let mut t = self.traffic.lock().unwrap_or_else(PoisonError::into_inner);
        t.host_copy_ns = t.host_copy_ns.saturating_add(u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX));
        t.acquired(wait);
        t.host_reads = t.host_reads.saturating_add(size);
        t.host_writes = t.host_writes.saturating_add(size);
        let route = t.path(path);
        route.host_payload = route.host_payload.saturating_add(size);
    }
}
