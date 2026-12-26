//! The video helper messages of `docs/video-helper-protocol.md`, one JSON object per line.
//! Movie pictures and packets live in [`Region`]s of the exchange file.
//! The optional HEVC fixed-QP open reply includes three bounded disposable probe samples.

use serde::{Deserialize, Serialize};

pub use crate::protocol::{HELPER_ARG, MAGIC};

pub const VIDEO_VERSION: u32 = 1;

pub const MAX_LINE: usize = 1 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Region {
    pub offset: u64,
    pub len: u64,
}

impl Region {
    pub fn end(&self) -> Option<u64> {
        self.offset.checked_add(self.len)
    }
}

/// The memory for one frame in flight: the picture goes in `in`, the helper writes packets to `out`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Slot {
    #[serde(rename = "in")]
    pub input: Region,
    pub out: Region,
}

/// `offset` is from the start of the file, `size` is in samples, `stride` is in bytes per row.
/// `len` is `stride × size[1]` bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Plane {
    pub offset: u64,
    pub stride: u32,
    pub size: [u32; 2],
    pub len: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ColourRange {
    Limited,
    Full,
}

/// [H.273](https://www.itu.int/rec/T-REC-H.273) code points, given once per job.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Colour {
    pub primaries: u32,
    pub transfer: u32,
    pub matrix: u32,
    pub range: ColourRange,
}

/// Strings in [`EncodeCaps`], so that one codec we don't know doesn't make a `hello` unreadable.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Codec {
    H264,
    Hevc,
}

/// Tight Y followed by interleaved UV. P010 words are little-endian with six low zero bits.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SurfaceLayout {
    Nv12,
    P010le,
}

impl SurfaceLayout {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Nv12 => "nv12",
            Self::P010le => "p010le",
        }
    }
}

/// Tightly packed Y, U, V in one input slot. Offsets here are relative to its start.
#[derive(Clone, Copy)]
pub(super) struct PictureLayout {
    pub bit_depth: u8,
    pub len: u64,
    planes: [Plane; 3],
}

impl PictureLayout {
    pub fn new(codec: Codec, profile: &str, width: u32, height: u32) -> Result<Self, String> {
        if width == 0 || height == 0 || !width.is_multiple_of(2) || !height.is_multiple_of(2) {
            return Err(format!("{width}×{height} is not an even size"));
        }
        let (bit_depth, bytes) = match (codec, profile) {
            (Codec::Hevc, "main10") => (10, 2),
            (Codec::H264, "main10") => return Err("the main10 profile requires HEVC".into()),
            _ => (8, 1),
        };
        let stride = width.checked_mul(bytes).ok_or("the picture stride is too large")?;
        let luma = u64::from(stride) * u64::from(height);
        let len = luma.checked_add(luma / 2).ok_or("the picture is too large")?;
        let y = Plane { offset: 0, stride, size: [width, height], len: luma };
        let u = Plane { offset: luma, stride: stride / 2, size: [width / 2, height / 2], len: luma / 4 };
        let v = Plane { offset: luma + u.len, ..u };
        Ok(Self { bit_depth, len, planes: [y, u, v] })
    }

    pub fn samples(&self) -> [u64; 3] {
        self.planes.map(|p| u64::from(p.size[0]) * u64::from(p.size[1]))
    }

    pub fn surface_layout(&self) -> SurfaceLayout {
        if self.bit_depth == 10 { SurfaceLayout::P010le } else { SurfaceLayout::Nv12 }
    }

    pub fn at(&self, input: Region) -> Option<[Plane; 3]> {
        input.end()?;
        if self.len > input.len {
            return None;
        }
        Some(self.planes.map(|p| Plane { offset: input.offset + p.offset, ..p }))
    }
}

fn default_depth() -> u8 {
    8
}

fn is_default_depth(depth: &u8) -> bool {
    *depth == default_depth()
}

// Derived struct deserializers can also accept positional arrays. Require
// named units for NVENC controls while preserving absent v1 extensions.
pub(super) fn nvenc_object<'de, D, T>(d: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    struct Object<T>(std::marker::PhantomData<T>);
    impl<'de, T: Deserialize<'de>> serde::de::Visitor<'de> for Object<T> {
        type Value = Option<T>;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a named NVENC object")
        }

        fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
            Ok(None)
        }

        fn visit_map<A: serde::de::MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
            T::deserialize(serde::de::value::MapAccessDeserializer::new(map)).map(Some)
        }
    }
    d.deserialize_any(Object(std::marker::PhantomData))
}

/// Positive NVENC HEVC target quality with a separate peak. No average
/// bitrate is implied and zero (automatic) is never a target.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NvencCq {
    pub quality: u8,
    pub peak_kbps: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EncodeOpen {
    pub job: u64,
    pub device: String,
    pub codec: Codec,
    pub width: u32,
    pub height: u32,
    pub rate: [u32; 2],
    pub bitrate_kbps: u32,
    /// HEVC fixed luma QP requires separate advertisement and probe samples.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hevc_cqp: Option<u8>,
    #[serde(default, deserialize_with = "nvenc_object", skip_serializing_if = "Option::is_none")]
    pub nvenc_cq: Option<NvencCq>,
    /// Experimental VT quality replaces bitrate. A quality job puts zero in bitrate_kbps.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vt_quality_permille: Option<u16>,
    pub profile: String,
    /// Original v1 requests omit this field. Planar Main10 uses low-aligned little-endian u16 samples.
    #[serde(default = "default_depth", skip_serializing_if = "is_default_depth")]
    pub bit_depth: u8,
    pub keyint: u32,
    pub colour: Colour,
    pub slots: Vec<Slot>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op")]
pub enum VideoRequest {
    #[serde(rename = "hello")]
    Hello { version: u32, frames: String, video: u32 },
    #[serde(rename = "encode.open")]
    EncodeOpen(EncodeOpen),
    #[serde(rename = "encode.frame")]
    EncodeFrame { job: u64, frame: u64, slot: u32, planes: [Plane; 3] },
    #[serde(rename = "encode.surface")]
    EncodeSurface { job: u64, frame: u64, slot: u32, layout: SurfaceLayout },
    /// Same immutable source as the immediately preceding surface. Only the output slot is used.
    #[serde(rename = "encode.repeat_surface")]
    RepeatSurface { job: u64, frame: u64, slot: u32, previous: u64 },
    /// Sorted byte ranges relative to the start of the current input slot.
    #[serde(rename = "encode.surface_patch")]
    SurfacePatch { job: u64, frame: u64, slot: u32, previous: u64, spans: Vec<[u32; 2]> },
    #[serde(rename = "encode.flush")]
    EncodeFlush { job: u64, out: Region },
    #[serde(rename = "encode.close")]
    EncodeClose { job: u64 },
    #[serde(rename = "cancel")]
    Cancel { job: u64 },
    #[serde(rename = "shutdown")]
    Shutdown,
}

/// `offset` is counted from the start of the region the reply uses; `pts` and `dts` are in units
/// of 1 / `rate[0]` seconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PacketRef {
    pub offset: u64,
    pub len: u64,
    pub pts: i64,
    pub dts: i64,
    pub key: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    Unsupported,
    DeviceLost,
    OutOfMemory,
    /// The encoder's output for a frame does not fit the `out` region it was given.
    PacketTooLarge,
    Encoder,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EncodeCaps {
    pub codec: String,
    #[serde(default)]
    pub profiles: Vec<String>,
    #[serde(default)]
    pub bit_depths: Vec<u32>,
    pub min_size: [u32; 2],
    pub max_size: [u32; 2],
    #[serde(default)]
    pub rate_control: Vec<String>,
    /// Optional per-picture layouts. Unknown formats leave planar input usable.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub surface_formats: Vec<String>,
    /// Only applies to layouts in this same capability entry.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub repeat_surface: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Device {
    pub id: String,
    pub name: String,
    pub api: String,
    pub driver: String,
    #[serde(default)]
    pub encode: Vec<EncodeCaps>,
    #[serde(default)]
    pub decode: Vec<serde_json::Value>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VideoHello {
    pub version: u32,
    pub app_min: String,
    pub devices: Vec<Device>,
}

/// An `op` or error code this build does not know does not parse, which is a protocol break.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op")]
pub enum VideoReply {
    #[serde(rename = "hello")]
    Hello {
        version: u32,
        name: String,
        #[serde(default)]
        helper_version: String,
        #[serde(default)]
        loads: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        video: Option<VideoHello>,
    },
    /// `codec_config` is the base64 `avcC` (H.264) or `hvcC` (HEVC) record. `delay` is how many
    /// frames the encoder can hold back, `reorder` how many frames early a packet's `dts` is
    /// (left out: the same as `delay`). `hardware` is true only when the encoder's own API said so
    /// for this job, not when a device was merely asked for.
    #[serde(rename = "encode.opened")]
    EncodeOpened {
        job: u64,
        codec_config: String,
        delay: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reorder: Option<u32>,
        #[serde(default)]
        hardware: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        vt_quality_permille: Option<u16>,
    },
    /// `frame` is `null` for the batch that answers `encode.flush`.
    #[serde(rename = "encode.packets")]
    EncodePackets { job: u64, frame: Option<u64>, packets: Vec<PacketRef> },
    #[serde(rename = "encode.flushed")]
    EncodeFlushed { job: u64 },
    #[serde(rename = "cancelled")]
    Cancelled { job: u64 },
    #[serde(rename = "error")]
    Error {
        job: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        frame: Option<u64>,
        code: ErrorCode,
        #[serde(default)]
        message: String,
    },
}

pub fn request_line(r: &VideoRequest) -> Result<String, String> {
    let line = serde_json::to_string(r).map(|s| format!("{s}\n")).map_err(|e| e.to_string())?;
    if line.len() > MAX_LINE {
        return Err(format!("a request of {} bytes does not fit a control line", line.len()));
    }
    Ok(line)
}

/// `None` for a line without [`MAGIC`]: the helper's own output, ignored.
pub fn parse_reply(line: &str) -> Option<Result<VideoReply, String>> {
    parse_with_json(line).map(|parsed| parsed.map(|(reply, _)| reply))
}

/// A bounded read can also end at EOF or the byte limit. Never treat a
/// fragment as a complete reply or start a new record inside an oversized
/// line. The driver can write arbitrary text before the protocol marker.
pub(super) fn parse_stdout(bytes: &[u8]) -> Option<Result<(VideoReply, &str), String>> {
    if bytes.len() > MAX_LINE {
        return Some(Err("video helper reply exceeded the stdout line limit".into()));
    }
    let line = match std::str::from_utf8(bytes) {
        Ok(line) => line,
        Err(_) => {
            let at = bytes.windows(MAGIC.len()).position(|part| part == MAGIC.as_bytes())?;
            let Ok(line) = std::str::from_utf8(&bytes[at..]) else {
                return Some(Err("video helper reply is not UTF-8".into()));
            };
            line
        }
    };
    if !line.ends_with('\n') && line.contains(MAGIC) {
        return Some(Err("video helper reply ended before its newline".into()));
    }
    parse_with_json(line)
}

/// Keep the original object available for opt-in provider extensions without
/// changing the v1 message constructors or reserializing away unknown fields.
fn parse_with_json(line: &str) -> Option<Result<(VideoReply, &str), String>> {
    let at = line.find(MAGIC)?;
    if line.len() > MAX_LINE {
        return Some(Err(format!("a reply line of {} bytes is longer than the {MAX_LINE} allowed", line.len())));
    }
    let json = line.get(at + MAGIC.len()..)?.trim_end();
    Some(serde_json::from_str(json).map(|reply| (reply, json)).map_err(|e| format!("bad reply from the video helper: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reply(json: &str) -> VideoReply {
        parse_reply(&format!("{MAGIC}{json}")).unwrap().unwrap()
    }

    #[test]
    fn picture_layout_refuses_unrepresentable_byte_strides_lengths_and_offsets() {
        let wide = u32::MAX - 1;
        assert!(PictureLayout::new(Codec::Hevc, "main10", wide, 2).is_err());
        assert!(PictureLayout::new(Codec::Hevc, "main10", wide / 2 - 1, wide).is_err());
        let picture = PictureLayout::new(Codec::Hevc, "main10", 130, 66).unwrap();
        let last = u64::MAX - picture.len;
        assert!(picture.at(Region { offset: last, len: picture.len }).is_some());
        assert!(picture.at(Region { offset: last + 1, len: picture.len }).is_none());
    }

    /// The examples on `docs/video-helper-protocol.md` must parse: the page is the contract.
    #[test]
    fn the_documented_messages_parse() {
        let VideoReply::Hello { video: Some(v), .. } = reply(
            r#"{"op":"hello","version":1,"name":"Hardware video","helper_version":"0.1.0","loads":[],
            "video":{"version":1,"app_min":"0.25.0","devices":[
              {"id":"nvenc:0","name":"NVIDIA GeForce RTX 3090","api":"nvenc","driver":"NVIDIA 570.86",
               "encode":[{"codec":"h264","profiles":["high"],"bit_depths":[8],"min_size":[64,64],
                          "max_size":[4096,4096],"rate_control":["bitrate"]}],"decode":[]}]}}"#,
        ) else {
            panic!("not a video hello");
        };
        assert_eq!(v.devices.first().map(|d| d.id.as_str()), Some("nvenc:0"));

        assert!(matches!(reply(r#"{"op":"encode.opened","job":1,"codec_config":"AQID","delay":2}"#), VideoReply::EncodeOpened { job: 1, delay: 2, .. }));
        let VideoReply::EncodePackets { frame: None, packets, .. } =
            reply(r#"{"op":"encode.packets","job":1,"frame":null,"packets":[{"offset":0,"len":9,"pts":0,"dts":-2,"key":true}]}"#)
        else {
            panic!("not a flush batch");
        };
        assert_eq!(packets.first().map(|p| p.dts), Some(-2));
        assert!(matches!(
            reply(r#"{"op":"error","job":1,"frame":3,"code":"packet_too_large","message":"x"}"#),
            VideoReply::Error { frame: Some(3), code: ErrorCode::PacketTooLarge, .. }
        ));
    }

    /// Requests carry the spec's field names, in particular `in` for a slot's picture region and
    /// the three plane descriptors on every frame.
    #[test]
    fn requests_use_the_documented_field_names() {
        let slot = Slot { input: Region { offset: 0, len: 3_110_400 }, out: Region { offset: 3_110_400, len: 1 << 20 } };
        let open = VideoRequest::EncodeOpen(EncodeOpen {
            job: 1,
            device: "nvenc:0".into(),
            codec: Codec::H264,
            width: 1920,
            height: 1080,
            rate: [30, 1],
            bitrate_kbps: 15_000,
            hevc_cqp: None,
            nvenc_cq: None,
            vt_quality_permille: None,
            profile: "high".into(),
            bit_depth: 8,
            keyint: 60,
            colour: Colour { primaries: 1, transfer: 1, matrix: 1, range: ColourRange::Limited },
            slots: vec![slot],
        });
        let line = request_line(&open).unwrap();
        assert!(!line.contains("bit_depth"));
        for part in [r#""op":"encode.open""#, r#""codec":"h264""#, r#""range":"limited""#, r#""in":{"offset":0,"len":3110400}"#] {
            assert!(line.contains(part), "{part} missing from {line}");
        }
        let plane = Plane { offset: 0, stride: 1920, size: [1920, 1080], len: 2_073_600 };
        let frame = request_line(&VideoRequest::EncodeFrame { job: 1, frame: 0, slot: 0, planes: [plane; 3] }).unwrap();
        assert_eq!(frame.matches(r#""stride":1920"#).count(), 3);
        // Requests round-trip.
        assert_eq!(serde_json::from_str::<VideoRequest>(line.trim_end()).unwrap(), open);
    }

    #[test]
    fn mutated_probe_lines_cannot_repair_a_truncated_or_corrupt_reply() {
        let json = r#"{"op":"encode.opened","job":7,"codec_config":"AQID","delay":1,"hardware":true,"extra":"text"}"#;
        let seed = format!("{MAGIC}{json}\r\n").into_bytes();
        let good = [b"driver \xff".as_slice(), &seed].concat();
        assert!(matches!(parse_stdout(&good), Some(Ok((VideoReply::EncodeOpened { job: 7, .. }, _)))));
        assert!(parse_stdout(b"driver \xff\n").is_none());

        for end in MAGIC.len()..seed.len() {
            assert!(matches!(parse_stdout(&seed[..end]), Some(Err(_))), "cut at {end}");
        }
        for index in MAGIC.len()..seed.len() - 2 {
            let mut corrupt = seed.clone();
            corrupt[index] = 0xff;
            assert!(matches!(parse_stdout(&corrupt), Some(Err(_))), "byte {index}");
        }
        let mut padded = vec![b' '; MAX_LINE - seed.len()];
        padded.extend_from_slice(&seed);
        assert!(matches!(parse_stdout(&padded), Some(Ok(_))));
        padded.insert(0, b' ');
        assert!(matches!(parse_stdout(&padded), Some(Err(_))));
    }

    #[test]
    fn other_output_is_ignored_and_oversized_or_unknown_lines_are_errors() {
        assert!(parse_reply("driver chatter").is_none());
        assert!(parse_reply(&format!("loading...{MAGIC}{{\"op\":\"encode.flushed\",\"job\":4}}")).unwrap().is_ok());
        // An op or error code from another version does not parse (EffectCraft then stops the helper).
        assert!(parse_reply(&format!("{MAGIC}{{\"op\":\"encode.rewind\",\"job\":1}}")).unwrap().is_err());
        assert!(parse_reply(&format!("{MAGIC}{{\"op\":\"error\",\"job\":1,\"code\":\"sulking\"}}")).unwrap().is_err());
        let long = format!("{MAGIC}{{\"op\":\"cancelled\",\"job\":1,\"pad\":\"{}\"}}", "x".repeat(MAX_LINE));
        assert!(parse_reply(&long).unwrap().is_err());
    }
}
