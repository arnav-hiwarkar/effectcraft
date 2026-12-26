//! A MOV sample entry alone cannot confirm the chroma or alpha of a reused frame.
use std::sync::atomic::{AtomicU64, Ordering};

use effectcraft_project::BitDepth;
use effectcraft_project::render_queue::{Channels, OutputFormat, OutputModule};

use super::Cx;
use crate::{ExportError, Result};

#[derive(Default)]
pub(super) struct Master {
    checked: AtomicU64,
}

impl Cx<'_> {
    /// Both cached and fresh samples cross this boundary before muxing.
    pub(crate) fn verify_master(&self, data: &[u8], size: (u32, u32)) -> Result<()> {
        if self.output.format == OutputFormat::ProRes {
            verify(data, size, self.output)?;
            self.master.checked.fetch_add(1, Ordering::Relaxed);
        }
        Ok(())
    }

    pub(super) fn master_description(&self) -> String {
        let om = self.job.output;
        let profile = om.effective_prores_profile();
        let grid = if profile.is_4444() { "4:4:4" } else { "4:2:2" };
        let alpha = match om.channels {
            Channels::Rgb => "no alpha",
            Channels::Alpha => "matte only, no alpha channel",
            Channels::Rgba => "16-bit alpha coding",
        };
        let storage = format!("{}, {grid}, {}-bit colour, {alpha}", profile.label(), om.output_bits());
        if self.passed_through.get().is_some() {
            return storage;
        }
        // A 4444 bitstream can originate in the byte path. Alpha coding
        // precision is distinct from the precision of the source samples.
        let input = if self.project.settings.bit_depth == BitDepth::Bpc8 {
            "RGBA8 source, 10-bit encoder input"
        } else if profile.is_4444() {
            "12-bit encoder input"
        } else {
            "10-bit encoder input"
        };
        let checked = self.master.checked.load(Ordering::Relaxed);
        format!("{storage}, {input}, {checked} sample headers checked")
    }
}

fn verify(data: &[u8], size: (u32, u32), om: &OutputModule) -> Result<()> {
    // SMPTE RDD 36 §5.1.1, Tables 1 and 7. The colour depth itself
    // is not signalled here. Check the frame, not the MOV fourcc.
    let (_, _, end) = craft_video::prores::FrameHeader::parse(data).map_err(|_| ExportError::Encode("Invalid ProRes frame header".into()))?;
    let Some(h) = data.first_chunk::<26>() else { return Err(ExportError::Encode("Short ProRes frame header".into())) };
    let dimensions = (u32::from(u16::from_be_bytes([h[16], h[17]])), u32::from(u16::from_be_bytes([h[18], h[19]])));
    let chroma = if om.effective_prores_profile().is_4444() { 3 } else { 2 };
    let alpha = if om.channels == Channels::Rgba { 2 } else { 0 };
    if end != data.len() || dimensions != size || h[20] >> 6 != chroma || h[25] & 15 != alpha {
        return Err(ExportError::Encode("ProRes sample size, dimensions, chroma or alpha disagree with the output module".into()));
    }
    Ok(())
}
