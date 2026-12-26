//! EFFECTCRAFT_H264_TRACE=1 at startup, for untimed captures only. One row per
//! request under the decoder lock. No file identity, frame data or error text.
//! Intersect the half-open packet ranges with earlier ranges for the same
//! decoder to count replay exactly, even across skips and reordered pictures.
//! Never infer a feed from the requested picture or a global counter delta.

use std::io::{self, Write};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use super::{CachedFrame, CodecId, MediaError, PacketVideoState, TrackDecoder};

const LIMIT: u64 = 4096;
static ROWS: AtomicU64 = AtomicU64::new(0);

#[derive(Default)]
pub(super) struct Trace {
    decoder: u64,
    cursor: usize,
    retained: usize,
    picture: Option<(&'static str, i64, bool)>,
    pub(super) reset: Option<(usize, bool, [bool; 5])>,
    pub(super) emitted: usize,
    pub(super) trimmed: u64,
}

impl Trace {
    pub(super) fn open(decoder: &TrackDecoder) -> Option<Box<Self>> {
        static ENABLED: OnceLock<bool> = OnceLock::new();
        static NEXT: AtomicU64 = AtomicU64::new(1);
        if decoder.codec() != CodecId::H264
            || !*ENABLED.get_or_init(|| std::env::var("EFFECTCRAFT_H264_TRACE").as_deref() == Ok("1"))
            || ROWS.load(Ordering::Relaxed) > LIMIT
        {
            return None;
        }
        Some(Box::new(Self { decoder: NEXT.fetch_add(1, Ordering::Relaxed), ..Self::default() }))
    }

    pub(super) fn picture(&mut self, tier: &'static str, frame: &CachedFrame) {
        self.picture = Some((tier, frame.pts, frame.draft));
    }

    /// Return false to stop tracing this decoder. A failed write must never fail a read.
    pub(super) fn record(&mut self, state: &PacketVideoState, target: usize, pts: i64, sync: usize, draft: bool, error: Option<&MediaError>) -> bool {
        let row = ROWS.fetch_add(1, Ordering::Relaxed);
        if row >= LIMIT {
            if row == LIMIT {
                let _ = writeln!(io::stderr().lock(), "H264_TRACE truncated");
            }
            return false;
        }

        // Only a reset can split a request's successful feeds. The outgoing
        // warmer runs before it, then the requested prefix starts at sync.
        let (warm_end, reset, [failed, mode, passed, back, jump]) = self.reset.unwrap_or((self.cursor, false, [false; 5]));
        let start = if reset { sync } else { warm_end };
        let outcome = match self.picture {
            Some((tier, actual_pts, actual_draft)) => format!("{tier} actual_pts={actual_pts} actual_draft={actual_draft}"),
            None if matches!(error, Some(MediaError::Cancelled)) => "cancelled".into(),
            None => "error".into(),
        };
        let retained = state.decoded.len() + state.warm.frames.len();
        // Moving a picture to the warm block is not an eviction.
        let evicted = (self.retained + self.emitted).saturating_sub(retained);
        let written = writeln!(
            io::stderr().lock(),
            "H264_TRACE row={row} decoder={} target={target} pts={pts} sync={sync} draft={draft} outcome={outcome} \
             reset={reset} failed={failed} mode={mode} passed={passed} back={back} jump={jump} \
             warm={}..{warm_end} feed={start}..{} emitted={} evicted={evicted} trimmed={} retained={retained}",
            self.decoder, self.cursor, state.next_decode_idx, self.emitted, self.trimmed
        );
        *self = Self { decoder: self.decoder, cursor: state.next_decode_idx, retained, ..Self::default() };
        written.is_ok()
    }
}
