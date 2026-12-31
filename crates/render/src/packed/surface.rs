//! Contract for a future encoder import. The platform owns the resource and
//! synchronisation objects. IDs are scoped to one device generation.
//!
//! * Metal needs IOSurface-backed planes and a shared-event completion value.
//! * DX12 needs shareable plane resources and a shared fence on the adapter
//!   used by NVENC, QSV or AMF.
//! * VAAPI needs DMA-BUF objects, offsets, modifiers and explicit sync fences.
//! * Vulkan Video needs compatible image usage, layouts, queue-family ownership
//!   transfers and semaphore values.
//!
//! Those details belong in the platform payload. Import must wait for producer
//! completion. The pool must wait for consumer completion before recycling.
//! Missing support or failed validation sends the frame to the packed fallback.

use effectcraft_project::render_queue::AlphaMode;

use super::plan::{Chroma, Matrix, Range};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Nv12,
    P010,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Device {
    pub adapter: u64,
    pub generation: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fence {
    pub timeline: u64,
    pub value: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Spec {
    pub format: Format,
    pub width: u32,
    pub height: u32,
    pub depth: u8,
    pub matrix: Matrix,
    pub range: Range,
    pub chroma: Chroma,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Descriptor {
    pub device: Device,
    /// Unique per checkout, including when reusing the same surface.
    pub lease: u64,
    pub spec: Spec,
    /// Per-plane row pitches in bytes, in Y, UV order.
    pub pitches: [u64; 2],
    pub ready: Fence,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fallback {
    ImportUnavailable,
    WrongAdapter,
    DeviceLost,
    StaleLease,
    Dimensions,
    Pitch,
    Format,
    Colour,
    Synchronisation,
}

/// Exact layout required by a packed consumer, in bytes.
#[derive(Clone, Copy, Debug)]
pub struct Handoff {
    pub spec: Spec,
    pub alpha: Option<AlphaMode>,
    /// Y and UV row strides, including any padding.
    pub strides: [u64; 2],
    /// Required row alignment on both planes. Use one for byte alignment.
    pub row_alignment: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HandoffDecline {
    Alpha,
    Alignment,
    Stride,
    Surface(Fallback),
}

impl Descriptor {
    /// Report the first obstacle to a zero-copy handoff when
    /// EFFECTCRAFT_PACKED_HANDOFF_CENSUS=1. A match covers the descriptor
    /// and row layout only. Import and fence checks still belong to the backend.
    pub fn handoff_census(&self, device: Device, live: u64, target: Handoff) -> Option<Result<(), HandoffDecline>> {
        std::env::var_os("EFFECTCRAFT_PACKED_HANDOFF_CENSUS").is_some_and(|v| v == "1").then(|| self.check_handoff(device, live, target))
    }

    fn check_handoff(&self, device: Device, live: u64, target: Handoff) -> Result<(), HandoffDecline> {
        if target.alpha.is_some() {
            return Err(HandoffDecline::Alpha);
        }
        self.validate(device, live, target.spec).map_err(|reason| match reason {
            Fallback::Pitch => HandoffDecline::Stride,
            other => HandoffDecline::Surface(other),
        })?;
        if target.row_alignment == 0 || self.pitches.iter().any(|pitch| !pitch.is_multiple_of(target.row_alignment)) {
            return Err(HandoffDecline::Alignment);
        }
        if self.pitches != target.strides {
            return Err(HandoffDecline::Stride);
        }
        Ok(())
    }

    /// Compare against the live session and the pool's current checkout ID.
    pub fn validate(&self, device: Device, live: u64, expected: Spec) -> Result<(), Fallback> {
        let s = self.spec;
        if self.device.adapter != device.adapter {
            return Err(Fallback::WrongAdapter);
        }
        if self.device.generation != device.generation {
            return Err(Fallback::DeviceLost);
        }
        if self.lease != live {
            return Err(Fallback::StaleLease);
        }
        if s.width == 0 || s.height == 0 || (s.width | s.height) & 1 != 0 || (s.width, s.height) != (expected.width, expected.height) {
            return Err(Fallback::Dimensions);
        }
        if !matches!((s.format, s.depth), (Format::Nv12, 8) | (Format::P010, 10)) || (s.format, s.depth) != (expected.format, expected.depth) {
            return Err(Fallback::Format);
        }
        if (s.matrix, s.range, s.chroma) != (expected.matrix, expected.range, expected.chroma)
            || (s.matrix, s.range, s.chroma) != (Matrix::Bt709, Range::Limited, Chroma::Centre420)
        {
            return Err(Fallback::Colour);
        }
        let bytes = if s.format == Format::P010 { 2 } else { 1 };
        for (pitch, rows) in self.pitches.into_iter().zip([s.height, s.height / 2]) {
            if pitch < u64::from(s.width) * bytes || !pitch.is_multiple_of(bytes) || pitch.checked_mul(u64::from(rows)).is_none() {
                return Err(Fallback::Pitch);
            }
        }
        Ok(())
    }
}

/// An abandoned import has no safe reuse fence. Retire its storage until
/// platform teardown or an explicit device drain proves all access finished.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Release {
    Retire,
    After(Fence),
}

type Return<T> = Box<dyn FnOnce(T, Release) + Send>;

/// Single owner, including across asynchronous encoder submission. Dropping
/// on error or cancellation returns the payload exactly once for retirement.
pub struct Lease<T> {
    descriptor: Descriptor,
    owned: Option<(T, Return<T>)>,
}

impl<T> Lease<T> {
    pub fn new(descriptor: Descriptor, payload: T, release: impl FnOnce(T, Release) + Send + 'static) -> Self {
        Self { descriptor, owned: Some((payload, Box::new(release))) }
    }

    pub fn borrow(&self, device: Device, live: u64, expected: Spec) -> Result<(&T, &Descriptor), Fallback> {
        self.descriptor.validate(device, live, expected)?;
        let (payload, _) = self.owned.as_ref().ok_or(Fallback::StaleLease)?;
        Ok((payload, &self.descriptor))
    }

    pub fn complete(mut self, device: Device, live: u64, done: Fence) -> Result<(), Fallback> {
        self.descriptor.validate(device, live, self.descriptor.spec)?;
        if done.timeline == self.descriptor.ready.timeline && done.value <= self.descriptor.ready.value {
            return Err(Fallback::Synchronisation);
        }
        let (payload, release) = self.owned.take().ok_or(Fallback::StaleLease)?;
        release(payload, Release::After(done));
        Ok(())
    }
}

impl<T> Drop for Lease<T> {
    fn drop(&mut self) {
        if let Some((payload, release)) = self.owned.take() {
            release(payload, Release::Retire);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn surface() -> Descriptor {
        Descriptor {
            device: Device { adapter: 7, generation: 2 },
            lease: 12,
            spec: Spec { format: Format::P010, width: 130, height: 64, depth: 10, matrix: Matrix::Bt709, range: Range::Limited, chroma: Chroma::Centre420 },
            pitches: [512, 512],
            ready: Fence { timeline: 8, value: 9 },
        }
    }

    #[test]
    fn refuse_incompatible_planes_and_sessions() {
        let d = surface();
        let validate = |s: Descriptor| s.validate(d.device, d.lease, d.spec);
        assert!(validate(d).is_ok());
        for pitches in [[128, 512], [512, 130], [511, 512], [u64::MAX - 1, 512]] {
            assert_eq!(validate(Descriptor { pitches, ..d }), Err(Fallback::Pitch));
        }
        assert_eq!(validate(Descriptor { spec: Spec { width: 129, ..d.spec }, ..d }), Err(Fallback::Dimensions));
        assert_eq!(validate(Descriptor { spec: Spec { depth: 8, ..d.spec }, ..d }), Err(Fallback::Format));
        assert_eq!(validate(Descriptor { spec: Spec { range: Range::Full, ..d.spec }, ..d }), Err(Fallback::Colour));
        assert_eq!(d.validate(Device { adapter: 6, ..d.device }, d.lease, d.spec), Err(Fallback::WrongAdapter));
        assert_eq!(d.validate(Device { generation: 3, ..d.device }, d.lease, d.spec), Err(Fallback::DeviceLost));
        assert_eq!(d.validate(d.device, d.lease + 1, d.spec), Err(Fallback::StaleLease));
    }

    #[test]
    fn handoff_census_requires_exact_opt_in() {
        const FLAG: &str = "EFFECTCRAFT_PACKED_HANDOFF_CENSUS";
        const CHILD: &str = "EFFECTCRAFT_TEST_HANDOFF_EXPECT_ENABLED";
        if let Ok(expected) = std::env::var(CHILD) {
            let enabled = expected == "yes";
            let d = surface();
            let census = |src: Descriptor| {
                let target = Handoff { spec: src.spec, alpha: None, strides: src.pitches, row_alignment: 256 };
                src.handoff_census(d.device, d.lease, target)
            };
            assert_eq!(census(d), enabled.then_some(Ok(())));
            // Matching, aligned UV stride, but one step beyond the plane size limit.
            let uv = u64::MAX / u64::from(d.spec.height / 2) + 1;
            assert_eq!(census(Descriptor { pitches: [d.pitches[0], uv], ..d }), enabled.then_some(Err(HandoffDecline::Stride)));
            eprintln!("checked handoff census");
            return;
        }

        // Isolate the flag from concurrently running tests.
        for value in [None, Some("0"), Some("true"), Some("1 "), Some("1")] {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child.args(["--exact", "packed::surface::tests::handoff_census_requires_exact_opt_in", "--nocapture"]);
            child.env(CHILD, if value == Some("1") { "yes" } else { "no" }).env_remove(FLAG);
            if let Some(value) = value {
                child.env(FLAG, value);
            }
            let output = child.output().unwrap();
            let log = String::from_utf8_lossy(&output.stderr);
            assert!(output.status.success() && log.contains("checked handoff census"), "{value:?}: {log}");
        }
    }

    #[test]
    fn handoff_requires_exact_strides_and_alignment_on_both_planes() {
        let d = surface();
        let target = Handoff { spec: d.spec, alpha: None, strides: d.pitches, row_alignment: 256 };
        let check = |src: Descriptor, dst| src.check_handoff(d.device, d.lease, dst);
        assert!(check(d, target).is_ok());
        assert_eq!(check(d, Handoff { row_alignment: 0, ..target }), Err(HandoffDecline::Alignment));
        for pitches in [[512, 514], [514, 512]] {
            assert_eq!(check(Descriptor { pitches, ..d }, Handoff { strides: pitches, ..target }), Err(HandoffDecline::Alignment));
        }
        for pitches in [[512, 768], [768, 512]] {
            assert_eq!(check(Descriptor { pitches, ..d }, target), Err(HandoffDecline::Stride));
        }
        // Even matching strides cannot fit a 130-pixel P010 row in 256 bytes.
        let pitches = [512, 256];
        assert_eq!(check(Descriptor { pitches, ..d }, Handoff { strides: pitches, ..target }), Err(HandoffDecline::Stride));
    }

    #[test]
    fn handoff_preserves_alpha_format_and_checkout_identity() {
        let d = surface();
        let target = Handoff { spec: d.spec, alpha: None, strides: d.pitches, row_alignment: 1 };
        for alpha in [AlphaMode::Straight, AlphaMode::Premultiplied] {
            assert_eq!(d.check_handoff(d.device, d.lease, Handoff { alpha: Some(alpha), ..target }), Err(HandoffDecline::Alpha));
        }
        let nv12 = Spec { format: Format::Nv12, depth: 8, ..d.spec };
        assert_eq!(d.check_handoff(d.device, d.lease, Handoff { spec: nv12, ..target }), Err(HandoffDecline::Surface(Fallback::Format)));
        let src = Descriptor { spec: nv12, pitches: [130, 130], ..d };
        assert!(src.check_handoff(d.device, d.lease, Handoff { spec: nv12, strides: src.pitches, ..target }).is_ok());
        assert_eq!(d.check_handoff(d.device, d.lease + 1, target), Err(HandoffDecline::Surface(Fallback::StaleLease)));
    }

    #[test]
    fn only_a_completed_import_returns_a_reuse_fence() {
        let d = surface();
        let (tx, rx) = std::sync::mpsc::channel();
        let lease = |id| {
            let tx = tx.clone();
            Lease::new(d, id, move |id, how| tx.send((id, how)).unwrap())
        };
        drop(lease(1));
        assert_eq!(lease(2).complete(d.device, d.lease, d.ready), Err(Fallback::Synchronisation));
        let done = Fence { value: d.ready.value + 1, ..d.ready };
        assert_eq!(lease(3).complete(d.device, d.lease + 1, done), Err(Fallback::StaleLease));
        let last = lease(4);
        assert_eq!(*last.borrow(d.device, d.lease, d.spec).unwrap().0, 4);
        last.complete(d.device, d.lease, done).unwrap();
        assert_eq!(rx.try_iter().collect::<Vec<_>>(), [(1, Release::Retire), (2, Release::Retire), (3, Release::Retire), (4, Release::After(done))]);
    }
}
