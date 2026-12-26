//! Lossless PNG effort is independent of JPEG quality and EXR's explicit codec.
//! Resolve once per job, before looking up any previously compressed files.

use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::{ExtendedColorType, ImageEncoder};

use crate::{ExportError, OutputFormat, Result};

#[derive(Clone, Copy, Default)]
pub(crate) enum Png {
    #[default]
    Fast,
    Level(u8),
}

impl Png {
    pub fn for_format(format: OutputFormat) -> Result<Self> {
        if format != OutputFormat::PngSequence || cfg!(target_arch = "wasm32") {
            return Ok(Self::Fast);
        }
        match std::env::var_os("EFFECTCRAFT_PNG_LEVEL") {
            None => Ok(Self::Fast),
            Some(v) => Self::parse(v.to_str().unwrap_or_default()),
        }
    }

    fn parse(value: &str) -> Result<Self> {
        match value.as_bytes() {
            [n @ b'0'..=b'9'] => Ok(Self::Level(n - b'0')),
            _ => Err(ExportError::Unsupported("EFFECTCRAFT_PNG_LEVEL must be a digit from 0 to 9".into())),
        }
    }

    /// Keep default disk hits. An override must never pick up a differently compressed file.
    pub fn description(self) -> String {
        match self {
            Self::Fast => String::new(),
            Self::Level(n) => format!("PNG lossless level {n}"),
        }
    }

    pub fn write(self, file: impl std::io::Write, data: &[u8], w: u32, h: u32, ct: ExtendedColorType) -> Result<()> {
        let encoder = match self {
            Self::Fast => PngEncoder::new(file),
            // Filtering stored blocks costs time but cannot reduce their size.
            Self::Level(0) => PngEncoder::new_with_quality(file, CompressionType::Uncompressed, FilterType::NoFilter),
            Self::Level(n) => PngEncoder::new_with_quality(file, CompressionType::Level(n), FilterType::Adaptive),
        };
        encoder.write_image(data, w, h, ct).map_err(|e| ExportError::Encode(e.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn png_effort_preserves_odd_rgba16_and_rejects_out_of_range_levels() -> std::result::Result<(), Box<dyn std::error::Error>> {
        let (w, h) = (67, 33);
        let samples: Vec<u16> = (0..w * h).flat_map(|i| [(i % w) as u16, 65535, 32769, (i * 29) as u16]).collect();
        let data: Vec<u8> = samples.iter().flat_map(|v| v.to_ne_bytes()).collect();
        let encode = |level: &str| -> Result<Vec<u8>> {
            let mut buf = Vec::new();
            Png::parse(level)?.write(&mut buf, &data, w, h, ExtendedColorType::Rgba16)?;
            Ok(buf)
        };
        let stored = encode("0")?;
        for level in ["0", "1", "9"] {
            let bytes = encode(level)?;
            let decoded = image::load_from_memory(&bytes)?.into_rgba16();
            assert_eq!(decoded.dimensions(), (w, h));
            assert_eq!(decoded.into_raw(), samples);
            if level != "0" {
                assert!(bytes.len() < stored.len());
            }
        }
        for bad in ["", "-1", "10", "fast"] {
            assert!(encode(bad).is_err());
        }
        Ok(())
    }
}
